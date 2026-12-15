//! 采集端状态机：握手注册、时钟校正、进程采样调度、断线缓冲与指数退避重试。

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use motion_proto::{AgentConfig, Hello, HelloAck, Report, VersionedConfig};

use crate::client::{SendError, Transport};

const MIN_INTERVAL: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    Retry,
    Unauthorized,
    UnknownAgent,
    Rejected,
}

impl From<&SendError> for FailureKind {
    fn from(e: &SendError) -> Self {
        match e {
            SendError::Retry(_) => Self::Retry,
            SendError::Unauthorized => Self::Unauthorized,
            SendError::UnknownAgent => Self::UnknownAgent,
            SendError::Rejected(_) => Self::Rejected,
        }
    }
}

/// 进程采样调度状态机：显式区分冷启动预热与稳态周期，避免回拨 Instant 造成开机初期下溢。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcSchedule {
    Idle,
    Warmup(Instant),
    Ready(Instant),
}

pub struct Agent<T: Transport> {
    id: String,
    hello: Hello,
    transport: T,
    verbose: bool,
    buffer: usize,

    registered: bool,
    config: VersionedConfig,
    /// `Some(server_ms - local_ms)` 表示已完成首次握手时钟校准；`None` 表示尚未校准。
    clock_offset_ms: Option<i64>,
    seq: u64,
    pending: VecDeque<Report>,
    next_attempt: Instant,
    backoff: Duration,
    /// 最近一次失败类别（状态变化或错误类别切换时打印日志）。
    last_failure: Option<FailureKind>,
    proc_schedule: ProcSchedule,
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
            config: VersionedConfig {
                version: 0,
                config: AgentConfig::DEFAULT,
            },
            clock_offset_ms: None,
            seq: 0,
            pending: VecDeque::new(),
            next_attempt: Instant::now(),
            backoff: Duration::from_secs(1),
            last_failure: None,
            proc_schedule: ProcSchedule::Idle,
        }
    }

    pub fn config(&self) -> AgentConfig {
        self.config.config
    }

    pub fn interval(&self) -> Duration {
        Duration::from_millis(self.config.config.report_interval_ms as u64).max(MIN_INTERVAL)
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
        let offset = ack.server_time_ms as i64 - mid;
        // 首次拿到服务端时钟偏移时，回补校准此前未注册阶段缓冲的本地时间戳。
        if self.clock_offset_ms.is_none() {
            for r in &mut self.pending {
                r.timestamp_ms = (r.timestamp_ms as i64 + offset).max(0) as u64;
            }
        }
        self.clock_offset_ms = Some(offset);
        self.config = ack.config;
        self.registered = true;
        info!(
            "registered as {} (clock offset {} ms, report every {} ms)",
            self.id, offset, self.config.config.report_interval_ms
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
    /// - 断线退避或存在未发积压期间不采集进程，避免白扫 `/proc` 与撑爆缓冲内存；
    /// - 首次或距上次采样过久时先刷新一轮作为差分基准，下一轮再发送。
    pub fn plan_processes(&mut self, deadline: Instant) -> (bool, bool) {
        let every_ms = self.config.config.process_interval_ms;
        if every_ms == 0 || self.last_failure.is_some() || !self.pending.is_empty() {
            self.proc_schedule = ProcSchedule::Idle;
            return (false, false);
        }
        let every = Duration::from_millis(every_ms as u64);
        let max_stale = every * 2 + self.interval();
        match self.proc_schedule {
            ProcSchedule::Idle => {
                self.proc_schedule = ProcSchedule::Warmup(deadline);
                (true, false)
            }
            ProcSchedule::Warmup(t) => {
                if deadline.saturating_duration_since(t) <= max_stale {
                    self.proc_schedule = ProcSchedule::Ready(deadline);
                    (true, true)
                } else {
                    self.proc_schedule = ProcSchedule::Warmup(deadline);
                    (true, false)
                }
            }
            ProcSchedule::Ready(t) => {
                let since = deadline.saturating_duration_since(t);
                if since < every {
                    return (false, false);
                }
                if since <= max_stale {
                    self.proc_schedule = ProcSchedule::Ready(deadline);
                    (true, true)
                } else {
                    self.proc_schedule = ProcSchedule::Warmup(deadline);
                    (true, false)
                }
            }
        }
    }

    pub fn enqueue(&mut self, mut report: Report) {
        report.seq = self.seq;
        self.seq += 1;
        report.timestamp_ms = (now_ms() + self.clock_offset_ms.unwrap_or(0)).max(0) as u64;
        // 队列中旧条目的进程列表已经过时，推入新条目时统一剥离，保证缓冲只保留指标。
        for old in &mut self.pending {
            old.processes = None;
        }
        if self.last_failure.is_some() {
            report.processes = None;
        }
        self.pending.push_back(report);
        while self.pending.len() > self.buffer {
            self.pending.pop_front();
        }
    }

    fn fail(&mut self, e: &SendError) {
        let kind = FailureKind::from(e);
        if self.last_failure != Some(kind) {
            info!("{e}; buffering reports and retrying with backoff");
            self.last_failure = Some(kind);
        }
        // 进程列表很大且很快过期，缓冲期间只保留指标。
        for r in &mut self.pending {
            r.processes = None;
        }
        self.proc_schedule = ProcSchedule::Idle;
        self.next_attempt = Instant::now() + self.backoff;
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
    }

    fn succeed(&mut self) {
        if self.last_failure.take().is_some() {
            info!("connection to server restored");
        }
        self.backoff = Duration::from_secs(1);
    }

    /// 依次发送缓冲中的上报，遇到可重试错误时停下等待退避。
    pub fn flush(&mut self) {
        if Instant::now() < self.next_attempt {
            return;
        }
        if !self.registered {
            match self.register() {
                Ok(()) => self.succeed(),
                Err(e) => return self.fail(&e),
            }
        }
        let mut rehello = false;
        while let Some(r) = self.pending.front_mut() {
            // 缓冲中的旧上报带的是旧版本号，统一改为当前版本，避免收到重复的配置。
            r.config_version = self.config.version;
            match self.transport.report(&self.id, r) {
                Ok(ack) => {
                    self.succeed();
                    let r = self.pending.pop_front().unwrap();
                    if self.verbose {
                        info!(
                            "sent seq {} (cpu {:?}%, {} processes)",
                            r.seq,
                            r.cpu.as_ref().map(|c| c.usage),
                            r.processes.as_ref().map_or(0, Vec::len)
                        );
                    }
                    if let Some(c) = ack.config {
                        info!(
                            "config v{}: report every {} ms, processes every {} ms",
                            c.version, c.config.report_interval_ms, c.config.process_interval_ms
                        );
                        self.config = c;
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
                    // server 已明确响应，链路恢复正常；仅丢弃本条畸形数据。
                    let seq = r.seq;
                    self.succeed();
                    info!("dropping report seq {seq}: {m}");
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
                    config: AgentConfig::DEFAULT.versioned(),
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
        assert_eq!(agent.config.version, next_cfg.version);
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

        // 退避期间不采集进程，且新入队也不保留进程。
        agent.config.config.process_interval_ms = 5_000;
        assert_eq!(agent.plan_processes(Instant::now()), (false, false));

        // 跳过退避时间再次 flush：seq=1 被拒绝丢弃，seq=2 成功发送。
        agent.next_attempt = Instant::now();
        agent.flush();
        assert!(agent.pending.is_empty());
        assert!(agent.last_failure.is_none());
    }

    #[test]
    fn calibrates_pre_registration_buffered_timestamps() {
        let mut t = MockTransport::new();
        // 首次握手失败，随后恢复且服务端时钟落后本地 10 分钟。
        let skew_ms = -600_000i64;
        t.hellos.push_back(Err(SendError::Retry("booting".into())));
        t.hellos.push_back(Ok(HelloAck {
            server_time_ms: (now_ms() + skew_ms).max(0) as u64,
            config: AgentConfig::DEFAULT.versioned(),
        }));

        let mut agent = Agent::new("a1".into(), hello(), t, 10, false);
        agent.flush(); // 失败，未注册
        agent.enqueue(Report::default()); // 此时时间戳未校准
        let raw_ts = agent.pending[0].timestamp_ms;

        agent.next_attempt = Instant::now();
        agent.flush(); // 注册成功并回补平移，随后发出
        assert_eq!(agent.transport.sent_reports.len(), 1);
        let sent_ts = agent.transport.sent_reports[0].timestamp_ms;
        let diff = sent_ts as i64 - raw_ts as i64;
        assert!(
            (diff - skew_ms).abs() < 2_000,
            "expected pre-reg timestamp shifted by ~{skew_ms}ms, got {diff}ms"
        );
    }

    #[test]
    fn failure_kind_tracks_transitions_including_unauthorized() {
        let mut t = MockTransport::new();
        t.hellos.push_back(Err(SendError::Retry("down".into())));
        t.hellos.push_back(Err(SendError::Unauthorized));

        let mut agent = Agent::new("a1".into(), hello(), t, 10, false);
        agent.flush();
        assert_eq!(agent.last_failure, Some(FailureKind::Retry));
        agent.next_attempt = Instant::now();
        agent.flush();
        assert_eq!(agent.last_failure, Some(FailureKind::Unauthorized));
    }

    #[test]
    fn plan_processes_warms_up_before_sending() {
        let mut agent = Agent::new("a1".into(), hello(), MockTransport::new(), 10, false);
        let t0 = Instant::now();
        // 默认不采集进程
        assert_eq!(agent.plan_processes(t0), (false, false));

        agent.config.config.process_interval_ms = 5_000;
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
        // 间隔到达再次发送
        assert_eq!(
            agent.plan_processes(t0 + Duration::from_secs(10)),
            (true, true)
        );
        // 长时间休眠后重新预热
        assert_eq!(
            agent.plan_processes(t0 + Duration::from_secs(600)),
            (true, false)
        );
    }
}
