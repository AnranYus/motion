use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use motion_proto::{AgentConfig, Thresholds};
use motion_server::auth::{Oidc, OidcConfig};
use motion_server::db::Retention;
use motion_server::store::StoreConfig;
use motion_server::{AppState, app, spawn_background_tasks};

#[derive(Parser, Debug)]
#[command(version, about = "motion 监控服务端")]
struct Args {
    /// 监听地址。
    #[arg(long, env = "MOTION_LISTEN", default_value = "127.0.0.1:9800")]
    listen: SocketAddr,

    /// agent 上报所需的 Bearer token；不设置则上报接口不鉴权。
    #[arg(long, env = "MOTION_AGENT_TOKEN", hide_env_values = true)]
    agent_token: Option<String>,

    /// 供脚本调用管理员接口的 Bearer token（浏览器请用 OAuth 登录）。
    #[arg(long, env = "MOTION_ADMIN_TOKEN", hide_env_values = true)]
    admin_token: Option<String>,

    /// OAuth / OpenID Connect 提供方，如 https://accounts.google.com。设置后启用管理员登录。
    #[arg(long, env = "MOTION_OIDC_ISSUER")]
    oidc_issuer: Option<String>,

    #[arg(long, env = "MOTION_OIDC_CLIENT_ID")]
    oidc_client_id: Option<String>,

    #[arg(long, env = "MOTION_OIDC_CLIENT_SECRET", hide_env_values = true)]
    oidc_client_secret: Option<String>,

    /// 浏览器访问 server 的外部地址，用于拼 OAuth 回调地址 `<public-url>/api/v1/auth/callback`。
    #[arg(long, env = "MOTION_PUBLIC_URL")]
    public_url: Option<String>,

    /// 管理员邮箱白名单，逗号分隔。只有这些账号登录后获得管理员身份。
    #[arg(long, env = "MOTION_ADMIN_EMAILS", value_delimiter = ',')]
    admin_email: Vec<String>,

    /// 登录会话有效天数。
    #[arg(long, default_value_t = 7)]
    session_days: u64,

    /// 部署在反向代理后面时，携带真实客户端地址的请求头，如 X-Real-IP。
    /// 只采信来自本机回环地址（即反向代理）的连接。
    #[arg(long, env = "MOTION_CLIENT_IP_HEADER")]
    client_ip_header: Option<axum::http::HeaderName>,

    /// SQLite 数据库文件路径。
    #[arg(long, env = "MOTION_DB", default_value = "motion.db")]
    db: PathBuf,

    /// 原始指标（每次上报一个点）保留小时数。
    #[arg(long, default_value_t = StoreConfig::DEFAULT_RAW_RETENTION_HOURS)]
    raw_retention_hours: u64,

    /// 5 分钟聚合指标保留天数。
    #[arg(long, default_value_t = StoreConfig::DEFAULT_ROLLUP_RETENTION_DAYS)]
    rollup_retention_days: u64,

    #[arg(long, default_value_t = StoreConfig::DEFAULT_MAX_AGENTS)]
    max_agents: usize,

    /// 超过该小时数未上报的主机及其数据将被删除。
    #[arg(long, default_value_t = StoreConfig::DEFAULT_AGENT_RETENTION_HOURS)]
    agent_retention_hours: u64,

    /// agent 上报间隔（毫秒）。连续 3 次未上报（再加 5 秒）判为离线。
    #[arg(long, default_value_t = AgentConfig::DEFAULT.report_interval_ms)]
    report_interval_ms: u32,

    /// 进程列表采集间隔（毫秒），0 表示不采集。
    #[arg(long, default_value_t = AgentConfig::DEFAULT.process_interval_ms)]
    process_interval_ms: u32,

    /// 只上报资源占用最高的前 N 个进程，0 表示全部。
    #[arg(long, default_value_t = AgentConfig::DEFAULT.process_limit)]
    process_limit: u32,

    /// 网卡未上报物理速率时，用于计算压力墙网络占比的参考带宽（Mbps）；0 表示跳过未知速率网卡。
    #[arg(long, env = "MOTION_NET_SPEED_MBPS", default_value_t = StoreConfig::DEFAULT_NET_SPEED_MBPS)]
    net_speed_mbps: u32,

    /// tokio 工作线程数。
    #[arg(long, default_value_t = 2)]
    worker_threads: usize,
}

fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt().with_target(false).init();
    let args = Args::parse();

    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(args.worker_threads.max(1))
        .enable_all()
        .build()?
        .block_on(run(args))
}

async fn run(args: Args) -> std::io::Result<()> {
    let agent_token = args.agent_token.filter(|t| !t.is_empty());
    let admin_token = args.admin_token.filter(|t| !t.is_empty());
    let cfg = StoreConfig {
        agent: AgentConfig {
            report_interval_ms: args.report_interval_ms.max(500),
            process_interval_ms: args.process_interval_ms,
            process_limit: args.process_limit,
        },
        thresholds: Thresholds::default(),
        max_agents: args.max_agents,
        agent_retention: Duration::from_secs(args.agent_retention_hours * 3600),
        metrics_retention: Retention {
            raw: Duration::from_secs(args.raw_retention_hours * 3600),
            rollup: Duration::from_secs(args.rollup_retention_days * 24 * 3600),
        },
        net_speed_mbps: args.net_speed_mbps,
    };

    if !args.listen.ip().is_loopback() && agent_token.is_none() {
        tracing::warn!(
            "listening on {} without --agent-token: anyone can submit reports",
            args.listen
        );
    }

    let oidc = match (
        args.oidc_issuer,
        args.oidc_client_id,
        args.oidc_client_secret,
        args.public_url,
    ) {
        (None, None, None, _) => None,
        (Some(issuer), Some(client_id), Some(client_secret), Some(public_url)) => {
            let cfg = OidcConfig {
                issuer,
                client_id,
                client_secret,
                public_url,
                admin_emails: args.admin_email,
                session_ttl: Duration::from_secs(args.session_days.max(1) * 86400),
            };
            let oidc = Oidc::new(cfg).map_err(std::io::Error::other)?;
            tracing::info!(
                "administrator login enabled, callback URL: {}",
                oidc.redirect_uri()
            );
            Some(oidc)
        }
        _ => {
            return Err(std::io::Error::other(
                "OAuth login needs all of --oidc-issuer, --oidc-client-id, --oidc-client-secret and --public-url",
            ));
        }
    };
    if oidc.is_none() && admin_token.is_none() {
        tracing::warn!("no administrator credential configured: only public data is accessible");
    }

    let state = Arc::new(
        AppState::open(cfg, &args.db)
            .map_err(std::io::Error::other)?
            .with_agent_token(agent_token)
            .with_admin_token(admin_token)
            .with_oidc(oidc)
            .with_client_ip_header(args.client_ip_header),
    );

    spawn_background_tasks(state.clone());

    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    tracing::info!("motion-server listening on http://{}", args.listen);
    let shutdown_state = state.clone();
    let state_for_close = state.clone();
    // 记录连接来源地址：agent 没有上报网卡 IP 时用它兜底。
    axum::serve(
        listener,
        app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        // 结束所有 SSE 长连接与后台任务，否则优雅退出会一直等它们断开。
        let _ = shutdown_state.shutdown.send(true);
    })
    .await?;
    // 提交尚未落盘的写入。
    state_for_close.close();
    Ok(())
}

/// SIGINT（Ctrl+C）或 SIGTERM（systemd / docker stop / kill 的默认信号）。
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
    tracing::info!("shutting down, flushing pending writes");
}
