//! 主机状态存储：内存中保存易变数据（最近一次上报、卡片摘要、迷你图、进程列表），
//! 历史指标、离线时段与主机注册信息持久化到 SQLite（见 [`crate::db`]）。
//!
//! 锁粒度：全局 `RwLock` 只保护主机表本身（增删时写锁），每个主机有自己的 `Mutex`，
//! 不同主机的上报互不阻塞。锁内不做磁盘 I/O；大对象通过 `Arc` 共享后在锁外序列化。
//!
//! 状态变化（上报、注册、删除、转为离线）通过 [`Event`] 广播给 SSE 订阅者。

mod agent;

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use motion_proto::*;
use serde::Serialize;
use tokio::sync::broadcast;

use crate::clock::now_ms;
use crate::db::{AgentRecord, Db, DbError, Point, Retention};
use agent::Agent;

pub const WALL_BUCKET_MS: u64 = 15 * 60 * 1000;
pub const WALL_BUCKETS: usize = 96;
/// 卡片迷你图覆盖的时长。
const SPARK_SPAN_MS: u64 = 120_000;
const WALL_CACHE_TTL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// 下发给所有 agent 的采集策略。
    pub agent: AgentConfig,
    pub thresholds: Thresholds,
    pub max_agents: usize,
    /// 超过该时长未上报的主机会被清理。
    pub agent_retention: Duration,
    pub metrics_retention: Retention,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            agent: AgentConfig {
                report_interval_ms: 5_000,
                process_interval_ms: 0,
                process_limit: 0,
            },
            thresholds: Thresholds::default(),
            max_agents: 10_000,
            agent_retention: Duration::from_secs(7 * 24 * 3600),
            metrics_retention: Retention {
                raw: Duration::from_secs(48 * 3600),
                rollup: Duration::from_secs(90 * 24 * 3600),
            },
        }
    }
}

impl StoreConfig {
    /// 连续 3 次未上报（再加 5 秒网络余量）判为离线。
    pub fn offline_after_ms(&self) -> u64 {
        self.agent.report_interval_ms as u64 * 3 + 5_000
    }

    pub(super) fn spark_points(&self) -> usize {
        (SPARK_SPAN_MS / self.agent.report_interval_ms.max(1) as u64) as usize + 1
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum StoreError {
    UnknownAgent,
    TooManyAgents,
}

/// 广播给 SSE 订阅者的事件。管理员版与公开版各预先序列化一次，所有连接共享。
#[derive(Debug, Clone)]
pub struct Event {
    pub name: &'static str,
    pub admin: Arc<str>,
    pub public: Arc<str>,
}

pub struct Store {
    cfg: StoreConfig,
    agents: RwLock<HashMap<AgentId, Arc<Mutex<Agent>>>>,
    next_key: AtomicI64,
    db: Arc<Db>,
    started: Instant,
    events: broadcast::Sender<Event>,
    wall_cache: Mutex<Option<(Instant, Arc<Wall>)>>,
}

impl Store {
    /// 使用已打开的 [`Db`] 与恢复出的主机记录构造 [`Store`]。
    pub fn from_db(cfg: StoreConfig, db: Arc<Db>, stored: Vec<AgentRecord>) -> Self {
        let now = Instant::now();
        let now_ms = now_ms();
        let mut max_key = 0;
        let mut agents = HashMap::with_capacity(stored.len());
        for s in stored {
            max_key = max_key.max(s.key);
            let id = s.id.clone();
            agents.insert(id, Arc::new(Mutex::new(Agent::from_record(s, now, now_ms))));
        }
        Self {
            cfg,
            agents: RwLock::new(agents),
            next_key: AtomicI64::new(max_key + 1),
            db,
            started: now,
            events: broadcast::channel(1024).0,
            wall_cache: Mutex::new(None),
        }
    }

    /// 便捷入口：打开 SQLite 并创建独立 [`Store`]（测试或不需要会话存储的场景）。
    pub fn open(cfg: StoreConfig, db_path: &Path) -> Result<Self, DbError> {
        let (db, stored, _) = Db::open(db_path, cfg.metrics_retention)?;
        let n = stored.len();
        let store = Self::from_db(cfg, Arc::new(db), stored);
        tracing::info!("loaded {n} agents from {}", db_path.display());
        Ok(store)
    }

    /// 提交所有待写入数据并关闭写线程（优雅退出时调用）。
    pub fn close(&self) {
        self.db.close();
    }

    /// 等待已排队的写入提交完成。
    pub fn flush(&self) {
        self.db.flush();
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    fn get(&self, id: &str) -> Option<Arc<Mutex<Agent>>> {
        self.agents.read().unwrap().get(id).cloned()
    }

    pub fn len(&self) -> usize {
        self.agents.read().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    fn invalidate_wall_cache(&self) {
        *self.wall_cache.lock().unwrap() = None;
    }

    fn send_event(&self, name: &'static str, admin: &impl Serialize, public: &impl Serialize) {
        let (Ok(admin), Ok(public)) = (serde_json::to_string(admin), serde_json::to_string(public))
        else {
            return;
        };
        let _ = self.events.send(Event {
            name,
            admin: admin.into(),
            public: public.into(),
        });
    }

    fn broadcast_agent(&self, s: &AgentSummary) {
        // 没有订阅者时不序列化。
        if self.events.receiver_count() == 0 {
            return;
        }
        let mut public = s.clone();
        public.redact();
        self.send_event("agent", s, &public);
    }

    fn broadcast_removed(&self, id: &str) {
        if self.events.receiver_count() > 0 {
            let r = Removed { id: id.to_owned() };
            self.send_event("removed", &r, &r);
        }
    }

    /// 记录一次来自 agent 的联系；距上次超过离线阈值时把中间这段记为离线。
    fn touch(&self, a: &mut Agent, now: Instant, now_ms: u64) {
        if now_ms.saturating_sub(a.last_seen_ms) > self.cfg.offline_after_ms() {
            self.db.save_outage(a.key, a.last_seen_ms, now_ms);
        }
        a.last_seen = now;
        a.last_seen_ms = now_ms;
    }

    // ------------------------------ 上报 ------------------------------

    pub fn hello(
        &self,
        id: &str,
        hello: Hello,
        remote: Option<IpAddr>,
    ) -> Result<HelloAck, StoreError> {
        let now = Instant::now();
        let now_ms = now_ms();
        let mut created = false;
        let entry = match self.get(id) {
            Some(a) => a,
            None => {
                let mut map = self.agents.write().unwrap();
                if !map.contains_key(id) && map.len() >= self.cfg.max_agents {
                    return Err(StoreError::TooManyAgents);
                }
                map.entry(id.to_owned())
                    .or_insert_with(|| {
                        created = true;
                        let key = self.next_key.fetch_add(1, Ordering::Relaxed);
                        Arc::new(Mutex::new(Agent::new(key, now, now_ms)))
                    })
                    .clone()
            }
        };

        let mut a = entry.lock().unwrap();
        self.touch(&mut a, now, now_ms);
        a.apply_hello(hello, remote);
        a.status = a.status(&self.cfg, now);
        self.db.save_agent(a.record(id));
        let summary = a.summary(id, &self.cfg, now);
        drop(a);
        if created {
            self.invalidate_wall_cache();
        }
        self.broadcast_agent(&summary);
        Ok(HelloAck {
            server_time_ms: now_ms,
            config: self.cfg.agent.versioned(),
        })
    }

    pub fn report(
        &self,
        id: &str,
        report: Report,
        remote: Option<IpAddr>,
    ) -> Result<ReportAck, StoreError> {
        let entry = self.get(id).ok_or(StoreError::UnknownAgent)?;
        let agent_config_version = report.config_version;
        let now = Instant::now();
        let now_ms = now_ms();
        let mut a = entry.lock().unwrap();
        self.touch(&mut a, now, now_ms);
        if let Some(r) = remote {
            let addr = r.to_canonical().to_string();
            if a.remote_addr.as_deref() != Some(addr.as_str()) {
                a.remote_addr = Some(addr);
                self.db.save_agent(a.record(id));
            }
        }

        let duplicate = a.last_seq.is_some_and(|last| report.seq <= last);
        if !duplicate {
            a.last_seq = Some(report.seq);
            let t = report.totals();
            self.db.save_point(
                a.key,
                now_ms,
                Point {
                    t: report.timestamp_ms,
                    cpu: t.cpu,
                    gpu: t.gpu,
                    memory_used: report.memory.map(|m| m.used),
                    swap_used: report.memory.map(|m| m.swap_used),
                    pressure: t.pressure(),
                    net_rx: t.rx_bps,
                    net_tx: t.tx_bps,
                    disk_read: t.disk_read_bps,
                    disk_write: t.disk_write_bps,
                },
            );
            a.apply_report(report, &t, self.cfg.spark_points());
        }
        a.status = a.status(&self.cfg, now);
        let summary = (!duplicate).then(|| a.summary(id, &self.cfg, now));
        drop(a);
        if let Some(s) = summary {
            self.broadcast_agent(&s);
        }

        let current = self.cfg.agent.versioned();
        let config = (agent_config_version != current.version).then_some(current);
        Ok(ReportAck { config })
    }

    /// 找出自上次检查以来转为离线（或恢复）的主机并广播。由后台任务每隔几秒调用一次。
    pub fn check_status(&self) {
        let now = Instant::now();
        let changed: Vec<AgentSummary> = {
            let map = self.agents.read().unwrap();
            map.iter()
                .filter_map(|(id, a)| {
                    let mut a = a.lock().unwrap();
                    let status = a.status(&self.cfg, now);
                    (status != a.status).then(|| {
                        a.status = status;
                        a.summary(id, &self.cfg, now)
                    })
                })
                .collect()
        };
        for s in &changed {
            self.broadcast_agent(s);
        }
    }

    // ------------------------------ 查询 ------------------------------

    fn sorted<T>(&self, f: impl Fn(&str, &Agent) -> T) -> Vec<(String, T)> {
        let map = self.agents.read().unwrap();
        let mut rows: Vec<(String, String, T)> = map
            .iter()
            .map(|(id, a)| {
                let a = a.lock().unwrap();
                (a.display_name(id), id.clone(), f(id, &a))
            })
            .collect();
        drop(map);
        rows.sort_by(|x, y| x.0.cmp(&y.0).then_with(|| x.1.cmp(&y.1)));
        rows.into_iter().map(|(_, id, v)| (id, v)).collect()
    }

    pub fn overview(&self) -> Overview {
        let now = Instant::now();
        Overview {
            now_ms: now_ms(),
            report_interval_ms: self.cfg.agent.report_interval_ms,
            offline_after_ms: self.cfg.offline_after_ms(),
            thresholds: self.cfg.thresholds,
            agents: self
                .sorted(|id, a| a.summary(id, &self.cfg, now))
                .into_iter()
                .map(|(_, s)| s)
                .collect(),
        }
    }

    pub fn detail(&self, id: &str) -> Option<AgentDetail> {
        let entry = self.get(id)?;
        let a = entry.lock().unwrap();
        Some(a.detail(id, &self.cfg, Instant::now()))
    }

    pub fn processes(&self, id: &str) -> Option<ProcessList> {
        let entry = self.get(id)?;
        let a = entry.lock().unwrap();
        Some(a.process_list())
    }

    /// 从数据库读取历史，阻塞调用（异步上下文中应放到 `spawn_blocking`）。
    pub fn metrics(
        &self,
        id: &str,
        since_ms: u64,
        max_points: usize,
    ) -> Option<Result<MetricSeries, DbError>> {
        let key = self.get(id)?.lock().unwrap().key;
        Some(self.db.metrics(key, since_ms, now_ms(), max_points))
    }

    /// 压力墙。结果缓存 15 秒：除最后一格外每 15 分钟才变化一次，不必每个请求都查库。
    /// 阻塞调用（异步上下文中应放到 `spawn_blocking`）。
    pub fn wall(&self) -> Result<Arc<Wall>, DbError> {
        if let Some((at, w)) = &*self.wall_cache.lock().unwrap()
            && at.elapsed() < WALL_CACHE_TTL
        {
            return Ok(w.clone());
        }
        let wall = Arc::new(self.compute_wall(now_ms())?);
        *self.wall_cache.lock().unwrap() = Some((Instant::now(), wall.clone()));
        Ok(wall)
    }

    fn compute_wall(&self, now_ms: u64) -> Result<Wall, DbError> {
        let (bucket, n) = (WALL_BUCKET_MS, WALL_BUCKETS);
        let start = (now_ms / bucket) * bucket - (n as u64 - 1) * bucket;
        let now = Instant::now();
        // (key, registered_ms, 正在进行的离线起点)
        let rows = self.sorted(|_, a| {
            (
                a.key,
                a.registered_ms,
                (!a.is_online(&self.cfg, now)).then_some(a.last_seen_ms),
            )
        });
        let keys: Vec<i64> = rows.iter().map(|(_, r)| r.0).collect();
        let data = self.db.wall(&keys, start, bucket, n)?;

        let agents = rows
            .into_iter()
            .zip(data)
            .map(|((id, (_, registered_ms, offline_since)), mut d)| {
                if let Some(since) = offline_since {
                    d.outages.push((since, now_ms));
                }
                let overlap = |from: u64, to: u64| -> u64 {
                    d.outages
                        .iter()
                        .map(|&(s, e)| e.min(to).saturating_sub(s.max(from)))
                        .sum()
                };
                let offline_s = (0..n)
                    .map(|i| {
                        let from = start + i as u64 * bucket;
                        (overlap(from, (from + bucket).min(now_ms)) / 1000) as u32
                    })
                    .collect();
                let tracked_from = start.max(registered_ms);
                let tracked = now_ms.saturating_sub(tracked_from);
                let uptime = (tracked > 0).then(|| {
                    let up = 1.0 - overlap(tracked_from, now_ms) as f64 / tracked as f64;
                    ((up.max(0.0) * 10_000.0).round() / 100.0) as f32
                });
                let byte = |v: Option<f32>| v.map(|v| v.round().clamp(0.0, 100.0) as u8);
                WallRow {
                    id,
                    pressure: d.pressure.into_iter().map(byte).collect(),
                    peak: d.peak.into_iter().map(byte).collect(),
                    offline_s,
                    uptime,
                }
            })
            .collect();
        Ok(Wall {
            start_ms: start,
            bucket_ms: bucket,
            buckets: n,
            agents,
        })
    }

    pub fn remove(&self, id: &str) -> bool {
        let removed = self.agents.write().unwrap().remove(id);
        if let Some(a) = &removed {
            self.db.delete_agent(a.lock().unwrap().key);
            self.invalidate_wall_cache();
            self.broadcast_removed(id);
        }
        removed.is_some()
    }

    /// 清理超过保留期限未上报的主机，返回清理数量。
    pub fn gc(&self) -> usize {
        let now = Instant::now();
        let mut removed = Vec::new();
        self.agents.write().unwrap().retain(|id, a| {
            let a = a.lock().unwrap();
            let keep = now.saturating_duration_since(a.last_seen) < self.cfg.agent_retention;
            if !keep {
                self.db.delete_agent(a.key);
                removed.push(id.clone());
            }
            keep
        });
        if !removed.is_empty() {
            self.invalidate_wall_cache();
            for id in &removed {
                self.broadcast_removed(id);
            }
        }
        removed.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(cfg: StoreConfig) -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Store::open(cfg, &dir.path().join("t.db")).unwrap(), dir)
    }

    fn hello() -> Hello {
        Hello {
            agent_version: "test".into(),
            name: None,
            tags: vec![],
            ips: vec![],
            system: SystemInfo {
                hostname: "h1".into(),
                memory_total: 100,
                ..Default::default()
            },
        }
    }

    fn report(seq: u64, t: u64, cpu: f32) -> Report {
        Report {
            seq,
            timestamp_ms: t,
            cpu: Some(CpuMetrics {
                usage: cpu,
                ..Default::default()
            }),
            memory: Some(MemoryMetrics {
                total: 100,
                used: 20,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn report_requires_hello() {
        let (s, _d) = store(StoreConfig::default());
        assert_eq!(
            s.report("a", report(0, 1, 1.0), None).unwrap_err(),
            StoreError::UnknownAgent
        );
        s.hello("a", hello(), None).unwrap();
        assert!(s.report("a", report(0, 1, 1.0), None).is_ok());
    }

    #[test]
    fn duplicates_are_ignored() {
        let (s, _d) = store(StoreConfig::default());
        let base = now_ms() - 10_000;
        s.hello("a", hello(), None).unwrap();
        for i in 0..5 {
            s.report("a", report(i, base + i * 1000, i as f32), None)
                .unwrap();
        }
        s.report("a", report(4, base + 9000, 99.0), None).unwrap(); // 重试的重复包
        s.flush();
        let m = s.metrics("a", 0, 100).unwrap().unwrap();
        assert_eq!(
            m.cpu,
            [Some(0.0), Some(1.0), Some(2.0), Some(3.0), Some(4.0)]
        );
    }

    #[test]
    fn status_follows_thresholds() {
        let (s, _d) = store(StoreConfig::default());
        s.hello("a", hello(), None).unwrap();
        let status = |s: &Store| s.overview().agents[0].status;
        assert_eq!(status(&s), AgentStatus::Online);
        s.report("a", report(0, 1, 80.0), None).unwrap();
        assert_eq!(status(&s), AgentStatus::Warning);
        let mut r = report(1, 2, 10.0);
        r.disks = vec![DiskMetrics {
            name: "sda".into(),
            total: 100,
            used: 96,
            ..Default::default()
        }];
        s.report("a", r, None).unwrap();
        assert_eq!(status(&s), AgentStatus::Critical, "fullest disk ≥ 95%");
    }

    #[test]
    fn summary_has_display_fields_and_spark() {
        let (s, _d) = store(StoreConfig::default());
        let mut h = hello();
        h.name = Some("  web-01  ".into());
        h.tags = vec!["prod".into(), "prod".into(), " ".into(), "东京".into()];
        h.ips = vec!["10.0.0.5".into(), "not-an-ip".into()];
        s.hello("a", h, Some("192.168.1.9".parse().unwrap()))
            .unwrap();
        let base = now_ms() - 60_000;
        // 3 个点，第 2、3 个之间断开 40 秒（> 20 秒离线阈值）。
        for (i, t) in [0, 5_000, 45_000].into_iter().enumerate() {
            s.report("a", report(i as u64, base + t, 10.0 * (i + 1) as f32), None)
                .unwrap();
        }
        let a = &s.overview().agents[0];
        assert_eq!(
            (a.name.as_str(), a.ip.as_deref()),
            ("web-01", Some("10.0.0.5"))
        );
        assert_eq!(a.tags, ["prod", "东京"]);
        assert_eq!(a.spark.cpu, [Some(10.0), Some(20.0), None, Some(30.0)]);
        assert!(a.spark.gpu.is_empty());
        assert_eq!(a.latest.as_ref().unwrap().memory, Some(20.0));
        let detail = s.detail("a").unwrap();
        assert_eq!(detail.remote_addr.as_deref(), Some("192.168.1.9"));
        assert!(detail.report.is_some());
    }

    #[test]
    fn state_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let base = now_ms() - 5_000;
        {
            let s = Store::open(StoreConfig::default(), &path).unwrap();
            let mut h = hello();
            h.tags = vec!["db".into()];
            s.hello("a", h, None).unwrap();
            s.hello("b", hello(), None).unwrap();
            s.report("a", report(0, base, 42.0), None).unwrap();
            s.close();
        }
        let s = Store::open(StoreConfig::default(), &path).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s.metrics("a", 0, 10).unwrap().unwrap().cpu, [Some(42.0)]);
        assert_eq!(s.overview().agents[0].tags, ["db"]);
        s.hello("c", hello(), None).unwrap();
        let keys: Vec<i64> = ["a", "b", "c"]
            .iter()
            .map(|id| s.get(id).unwrap().lock().unwrap().key)
            .collect();
        assert_eq!(keys, [1, 2, 3], "new agents never reuse keys");
    }

    #[test]
    fn remove_deletes_history_broadcasts_and_invalidates_wall_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        {
            let s = Store::open(StoreConfig::default(), &path).unwrap();
            let mut rx = s.subscribe();
            s.hello("a", hello(), None).unwrap();
            assert_eq!(s.wall().unwrap().agents.len(), 1);
            s.report("a", report(0, now_ms(), 1.0), None).unwrap();
            assert!(s.remove("a"));
            // 墙缓存必须立即失效。
            assert!(s.wall().unwrap().agents.is_empty());
            let names: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
                .map(|e| e.name)
                .collect();
            assert_eq!(names, ["agent", "agent", "removed"]);
            s.close();
        }
        let s = Store::open(StoreConfig::default(), &path).unwrap();
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn config_is_sent_when_version_differs() {
        let (s, _d) = store(StoreConfig::default());
        let ack = s.hello("a", hello(), None).unwrap();
        assert_eq!(ack.config.config.report_interval_ms, 5000);
        let mut r = report(0, 1, 0.0);
        r.config_version = ack.config.version;
        assert!(s.report("a", r, None).unwrap().config.is_none());
        let stale = s.report("a", report(1, 2, 0.0), None).unwrap();
        assert_eq!(stale.config.unwrap().version, ack.config.version);
    }

    #[test]
    fn wall_tracks_offline_and_uptime() {
        let (s, _d) = store(StoreConfig::default());
        let now = now_ms();
        s.hello("a", hello(), None).unwrap();
        {
            // 模拟：接入于 2 小时前，最后一次上报在 30 分钟前（当前离线）。
            let a = s.get("a").unwrap();
            let mut a = a.lock().unwrap();
            a.registered_ms = now - 2 * 3_600_000;
            a.last_seen_ms = now - 30 * 60_000;
            a.last_seen = Instant::now() - Duration::from_secs(30 * 60);
        }
        let w = s.compute_wall(now).unwrap();
        let row = &w.agents[0];
        assert_eq!(row.offline_s.len(), WALL_BUCKETS);
        let off: u32 = row.offline_s.iter().sum();
        assert!((1795..=1805).contains(&off), "≈30 min offline, got {off}s");
        let up = row.uptime.unwrap();
        assert!((74.5..=75.5).contains(&up), "uptime {up}");
        // 接入之前的格子：无记录。
        assert_eq!((row.pressure[0], row.offline_s[0]), (None, 0));
    }
}
