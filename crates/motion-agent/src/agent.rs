//! 采集端状态机：握手注册、时钟校正、进程采样调度、断线缓冲与指数退避重试。

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use motion_proto::{AgentConfig, Hello, HelloAck, Report};

use crate::client::{SendError, Transport};

/// 与 server 握手之前使用的保守配置。
const BOOT_CONFIG: AgentConfig = AgentConfig {
    report_interval_ms: 5_000,
    process_interval_ms: 0,
    process_limit: 0,
};
const MIN_INTERVAL: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

macro_rules! log_info {
    ($($t:tt)*) => {
        eprintln!("[motion-agent] {}", format_args!($($t)*))
    };
}

pub struct Agent<T: Transport> {
    id: String,
    hello: Hello,
    transport: T,
    verbose: bool,
    buffer: usize,

    registered: bool,
    config: AgentConfig,
    config_version: u64,
    /// server 时钟 - 本地时钟。
    clock_offset_ms: i64,
    seq: u64,
    pending: VecDeque<Report>,
    next_attempt: Instant,
    backoff: Duration,
    /// 当前是否处于连续失败中（只在状态变化时打印日志）。
    failing: bool,
    last_processes: Option<Instant>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl<T: Transport> Agent<T> {
    pub fn new(id: String, hello: Hello, transport: T, buffer: usize, verbose: bool) -> Self {
        Self {
            id,
            hello,
            transport,
            verbose,
            buffer: buffer.max(1),
            registered: false,
            config: BOOT_CONFIG,
            config_version: 0,
            clock_offset_ms: 0,
            seq: 0,
            pending: VecDeque::new(),
            next_attempt: Instant::now(),
            backoff: Duration::from_secs(1),
            failing: false,
            last_processes: None,
        }
    }

    pub fn config(&self) -> AgentConfig {
        self.config
    }

    pub fn interval(&self) -> Duration {
        Duration::from_millis(self.config.report_interval_ms as u64).max(MIN_INTERVAL)
    }

    /// 更新本机网卡地址；若发生变化则标记重新注册。
    pub fn update_ips(&mut self, ips: Vec<String>) -> bool {
        if ips == self.hello.ips {
            return false;
        }
        self.hello.ips = ips;
        self.registered = false;
        true
    }

    fn apply_hello(&mut self, ack: HelloAck, sent_ms: i64) {
        // 假设往返对称，用请求中点估计本地时间。
        let mid = (sent_ms + now_ms()) / 2;
        self.clock_offset_ms = ack.server_time_ms as i64 - mid;
        self.config = ack.config.config;
        self.config_version = ack.config.version;
        self.registered = true;
        log_info!(
            "registered as {} (clock offset {} ms, report every {} ms)",
            self.id,
            self.clock_offset_ms,
            self.config.report_interval_ms
        );
    }

    fn register(&mut self) -> Result<(), SendError> {
        let sent = now_ms();
        let ack = self.transport.hello(&self.id, &self.hello)?;
        self.apply_hello(ack, sent);
        Ok(())
    }

    /// 决定本轮是否采集进程。返回 (是否刷新进程, 是否随本次上报发送)。
    ///
    /// 距上次进程采样太久（或从未采样）时，本轮只刷新不发送：进程 CPU 占用率需要两次
    /// 相邻采样才能算出，下一轮再发送，避免上报一组 0% 或跨度过长的平均值。
    pub fn plan_processes(&mut self, now: Instant) -> (bool, bool) {
        if self.config.process_interval_ms == 0 {
            return (false, false);
        }
        let every = Duration::from_millis(self.config.process_interval_ms as u64);
        let since = self
            .last_processes
            .map(|t| now.saturating_duration_since(t));
        if since.is_some_and(|d| d < every) {
            return (false, false);
        }
        let fresh = since.is_some_and(|d| d <= every * 2 + self.interval());
        // 不新鲜时把上次采样时间回拨一个周期，让下一轮必定再次采样。
        self.last_processes = Some(if fresh {
            now
        } else {
            now.checked_sub(every).unwrap_or(now)
        });
        (true, fresh)
    }

    pub fn enqueue(&mut self, mut report: Report) {
        report.seq = self.seq;
        self.seq += 1;
        report.timestamp_ms = (now_ms() + self.clock_offset_ms).max(0) as u64;
        self.pending.push_back(report);
        while self.pending.len() > self.buffer {
            self.pending.pop_front();
        }
    }

    fn fail(&mut self, e: &SendError) {
        if !self.failing {
            log_info!("{e}; buffering reports and retrying with backoff");
            self.failing = true;
        }
        // 进程列表很大且很快过期，缓冲期间只保留指标。
        for r in &mut self.pending {
            r.processes = None;
        }
        self.next_attempt = Instant::now() + self.backoff;
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
    }

    fn succeed(&mut self) {
        if self.failing {
            log_info!("connection to server restored");
            self.failing = false;
        }
        self.backoff = Duration::from_secs(1);
    }

    /// 依次发送缓冲中的上报，遇到可重试错误时停下等待退避。
    pub fn flush(&mut self) {
        if Instant::now() < self.next_attempt {
            return;
        }
        if !self.registered
            && let Err(e) = self.register()
        {
            return self.fail(&e);
        }
        let mut rehello = false;
        while let Some(r) = self.pending.front_mut() {
            // 缓冲中的旧上报带的是旧版本号，统一改为当前版本，避免收到重复的配置。
            r.config_version = self.config_version;
            match self.transport.report(&self.id, r) {
                Ok(ack) => {
                    self.succeed();
                    let r = self.pending.pop_front().unwrap();
                    if self.verbose {
                        log_info!(
                            "sent seq {} (cpu {:?}%, {} processes)",
                            r.seq,
                            r.cpu.as_ref().map(|c| c.usage),
                            r.processes.as_ref().map_or(0, Vec::len)
                        );
                    }
                    if let Some(c) = ack.config {
                        log_info!(
                            "config v{}: report every {} ms, processes every {} ms",
                            c.version,
                            c.config.report_interval_ms,
                            c.config.process_interval_ms
                        );
                        self.config = c.config;
                        self.config_version = c.version;
                    }
                }
                // server 重启或删除了本机：重新注册后重发，每轮最多一次。
                Err(SendError::UnknownAgent) if !rehello => {
                    rehello = true;
                    self.registered = false;
                    if let Err(e) = self.register() {
                        return self.fail(&e);
                    }
                }
                Err(SendError::Rejected(m)) => {
                    log_info!("dropping report seq {}: {m}", r.seq);
                    self.pending.pop_front();
                }
                Err(e) => return self.fail(&e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use motion_proto::{ProcessMetrics, ReportAck, SystemInfo};

    struct MockTransport {
        hellos: VecDeque<Result<HelloAck, SendError>>,
        reports: VecDeque<Result<ReportAck, SendError>>,
        sent_hellos: usize,
        sent_reports: Vec<Report>,
    }

    impl MockTransport {
        fn new() -> Self {
            Self {
                hellos: VecDeque::new(),
                reports: VecDeque::new(),
                sent_hellos: 0,
                sent_reports: Vec::new(),
            }
        }
    }

    impl Transport for MockTransport {
        fn hello(&mut self, _id: &str, _hello: &Hello) -> Result<HelloAck, SendError> {
            self.sent_hellos += 1;
            self.hellos.pop_front().unwrap_or_else(|| {
                Ok(HelloAck {
                    server_time_ms: now_ms() as u64,
                    config: BOOT_CONFIG.versioned(),
                })
            })
        }

        fn report(&mut self, _id: &str, report: &Report) -> Result<ReportAck, SendError> {
            self.sent_reports.push(report.clone());
            self.reports
                .pop_front()
                .unwrap_or(Ok(ReportAck { config: None }))
        }
    }

    fn hello() -> Hello {
        Hello {
            agent_version: "0.1.0".into(),
            name: None,
            tags: vec![],
            ips: vec![],
            system: SystemInfo::default(),
        }
    }

    #[test]
    fn re_registers_on_unknown_agent_and_applies_config_update() {
        let mut t = MockTransport::new();
        let next_cfg = AgentConfig {
            report_interval_ms: 2_000,
            process_interval_ms: 10_000,
            process_limit: 50,
        }
        .versioned();
        t.reports.push_back(Err(SendError::UnknownAgent));
        t.reports.push_back(Ok(ReportAck {
            config: Some(next_cfg),
        }));

        let mut agent = Agent::new("a1".into(), hello(), t, 10, false);
        agent.enqueue(Report::default());
        agent.flush();

        assert_eq!(agent.transport.sent_hellos, 2);
        assert_eq!(agent.transport.sent_reports.len(), 2);
        assert!(agent.pending.is_empty());
        assert_eq!(agent.config(), next_cfg.config);
        assert_eq!(agent.config_version, next_cfg.version);
    }

    #[test]
    fn buffers_strips_processes_on_failure_and_drops_rejected() {
        let mut t = MockTransport::new();
        t.reports.push_back(Err(SendError::Retry("offline".into())));
        t.reports.push_back(Err(SendError::Rejected("bad".into())));
        t.reports.push_back(Ok(ReportAck { config: None }));

        let mut agent = Agent::new("a1".into(), hello(), t, 2, false);
        agent.enqueue(Report {
            processes: Some(vec![ProcessMetrics::default()]),
            ..Default::default()
        });
        agent.enqueue(Report::default());
        agent.enqueue(Report::default()); // 超过 buffer=2，丢弃 seq=0
        assert_eq!(agent.pending.len(), 2);
        assert_eq!(agent.pending.front().unwrap().seq, 1);

        // 第一次 flush：触发退避，清除缓冲中的进程列表。
        agent.flush();
        assert_eq!(agent.pending.len(), 2);
        assert!(agent.pending.iter().all(|r| r.processes.is_none()));

        // 跳过退避时间再次 flush：seq=1 被拒绝丢弃，seq=2 成功发送。
        agent.next_attempt = Instant::now();
        agent.flush();
        assert!(agent.pending.is_empty());
        assert!(!agent.failing);
    }

    #[test]
    fn plan_processes_warms_up_before_sending() {
        let mut agent = Agent::new("a1".into(), hello(), MockTransport::new(), 10, false);
        let t0 = Instant::now();
        // 默认不采集进程
        assert_eq!(agent.plan_processes(t0), (false, false));

        agent.config.process_interval_ms = 5_000;
        // 首次采集只刷新作为差分基准，不发送
        assert_eq!(agent.plan_processes(t0), (true, false));
        // 下一轮（5 秒后）发送
        assert_eq!(
            agent.plan_processes(t0 + Duration::from_secs(5)),
            (true, true)
        );
        // 间隔未到不采集
        assert_eq!(
            agent.plan_processes(t0 + Duration::from_secs(7)),
            (false, false)
        );
    }
}
