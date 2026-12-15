//! motion-agent：周期采集本机指标并上报给 motion-server。
//!
//! 节能设计：
//! - 上报间隔与是否采集进程由 server 统一配置并随握手/响应下发（默认 5 秒、不采集进程）；
//! - 单线程、无异步运行时，两次上报之间整个进程处于睡眠状态；
//! - Linux 上放宽定时器精度（timer slack），让内核把唤醒与其他事件合并；
//! - 连接复用，请求体 gzip 压缩。

/// 统一日志宏，供本 crate 所有模块共用。
macro_rules! info {
    ($($t:tt)*) => {
        eprintln!("[motion-agent] {}", format_args!($($t)*))
    };
}

mod agent;
mod client;
mod convert;
mod id;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use agent::Agent;
use clap::Parser;
use client::Client;
use motion::{ProcessFields, Refresh};
use motion_proto::Hello;

#[derive(Parser, Debug)]
#[command(version, about = "motion 采集端")]
struct Args {
    /// server 地址，如 http://10.0.0.1:9800。
    #[arg(long, env = "MOTION_SERVER")]
    server: String,

    /// 上报用的 Bearer token（对应 server 的 --agent-token）。
    #[arg(long, env = "MOTION_AGENT_TOKEN", hide_env_values = true)]
    token: Option<String>,

    /// agent id 的保存位置。
    #[arg(long, env = "MOTION_AGENT_ID_FILE")]
    id_file: Option<PathBuf>,

    /// 直接指定 agent id（不读写 id 文件）。
    #[arg(long, env = "MOTION_AGENT_ID")]
    id: Option<String>,

    /// 显示名称，缺省为主机名。
    #[arg(long, env = "MOTION_AGENT_NAME")]
    name: Option<String>,

    /// 标签，逗号分隔，如 `prod,东京`。
    #[arg(long, env = "MOTION_AGENT_TAGS", value_delimiter = ',')]
    tags: Vec<String>,

    /// server 不可达时最多缓存的上报条数（不含进程列表，每条约 1-2 KB）。
    #[arg(long, default_value_t = 360)]
    buffer: usize,

    /// 不采集进程命令行（每个进程少读一个文件）。
    #[arg(long)]
    no_cmdline: bool,

    /// 采集进程磁盘 I/O（通常需要 root 权限才能读取其他用户的进程）。
    #[arg(long)]
    process_io: bool,

    /// HTTP 请求超时（秒）。
    #[arg(long, default_value_t = 10)]
    timeout_s: u64,

    /// 打印每次上报的详细信息。
    #[arg(short, long)]
    verbose: bool,
}

/// 网卡地址的检查间隔；变化时重新 Hello 通知 server。
const IP_CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// 允许内核把定时器唤醒推迟最多 50 ms，与其他唤醒合并，减少 CPU 从低功耗状态退出的次数。
fn relax_timers() {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_TIMERSLACK, 50_000_000 as libc::c_ulong);
    }
}

fn resolve_id(args: &Args) -> String {
    match args.id.clone() {
        Some(id) if motion_proto::is_valid_agent_id(&id) => id,
        Some(id) => {
            info!("invalid --id {id:?}: must be 1-64 chars of [A-Za-z0-9._-]");
            std::process::exit(2);
        }
        None => {
            let path = args.id_file.clone().unwrap_or_else(id::default_path);
            match id::load_or_create(&path) {
                Ok(id) => id,
                Err(e) => {
                    info!(
                        "cannot load or create agent id at {}: {e} (use --id-file or --id)",
                        path.display()
                    );
                    std::process::exit(1);
                }
            }
        }
    }
}

fn main() {
    let args = Args::parse();
    relax_timers();

    let mut monitor = match motion::open() {
        Ok(m) => m,
        Err(e) => {
            info!("cannot open system monitor: {e}");
            std::process::exit(1);
        }
    };
    let mut fields = ProcessFields::USER;
    if !args.no_cmdline {
        fields |= ProcessFields::CMDLINE;
    }
    if args.process_io {
        fields |= ProcessFields::IO;
    }
    monitor.set_process_fields(fields);

    let id = resolve_id(&args);
    info!(
        "agent {id} → {} (capabilities {:?})",
        args.server,
        monitor.capabilities()
    );

    let base = Refresh::CPU | Refresh::MEMORY | Refresh::DISKS | Refresh::NETWORKS | Refresh::GPUS;
    // 先采样一次作为差分基准，并读取初始网卡地址（依赖 NETWORKS 刷新结果过滤虚拟网卡）。
    monitor.refresh(base);

    let hello = Hello {
        agent_version: env!("CARGO_PKG_VERSION").into(),
        name: args.name.clone().filter(|n| !n.trim().is_empty()),
        tags: args
            .tags
            .iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect(),
        ips: convert::local_ips(&monitor),
        system: convert::system_info(monitor.system()),
    };
    let client = Client::new(
        &args.server,
        args.token.as_deref().filter(|t| !t.is_empty()),
        Duration::from_secs(args.timeout_s),
    );
    let mut agent = Agent::new(id, hello, client, args.buffer, args.verbose);

    // 立即注册以尽早拿到 server 下发的配置。
    let mut last_ip_check = Instant::now();
    agent.flush();
    let mut next_tick = Instant::now() + agent.interval().min(Duration::from_secs(1));

    loop {
        if let Some(d) = next_tick.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
        let tick = Instant::now();

        // 按理想调度时刻 next_tick 判定进程采样，避免 50 ms timer slack 导致采样间隔翻倍。
        let (refresh_procs, send_procs) = agent.plan_processes(next_tick);
        let what = if refresh_procs {
            base | Refresh::PROCESSES
        } else {
            base
        };
        let result = monitor.refresh(what);
        if args.verbose {
            for (what, e) in &result.errors {
                info!("collect {what:?} failed: {e}");
            }
        }
        if tick.duration_since(last_ip_check) >= IP_CHECK_INTERVAL {
            last_ip_check = tick;
            let ips = convert::local_ips(&monitor);
            if agent.update_ips(ips.clone()) {
                info!("addresses changed to {ips:?}, re-registering");
            }
        }
        let report = convert::report(&monitor, send_procs.then_some(agent.config().process_limit));
        agent.enqueue(report);
        agent.flush();

        // 按（可能刚被 server 更新的）间隔安排下一轮。以上一个截止时间为基准而不是实际醒来时间，
        // timer slack 带来的延迟不会逐轮累积；落后太多（如系统休眠后）则从现在重新开始。
        next_tick += agent.interval();
        if next_tick < tick {
            next_tick = tick + agent.interval();
        }
    }
}
