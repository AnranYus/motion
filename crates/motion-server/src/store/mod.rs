//! 主机状态存储：内存中保存易变数据（最近一次上报、卡片摘要、迷你图、进程列表），
//! 历史指标、离线时段与主机注册信息持久化到 SQLite（见 [`crate::db`]）。
//!
//! 锁粒度：全局 `RwLock` 只保护主机表本身（增删时写锁），每个主机有自己的 `Mutex`，
//! 不同主机的上报互不阻塞。锁内不做磁盘 I/O；大对象通过 [`Shared`]（`Arc`）共享后在锁外序列化。
//!
//! 状态变化（上报、注册、删除、转为离线）通过 [`Event`] 广播给 SSE 订阅者。

mod agent;

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use motion_proto::*;
use serde::{Serialize, Serializer};
use tokio::sync::broadcast;

use crate::clock::now_ms;
use crate::db::{AgentRecord, Db, DbError, Point, Retention};
use agent::Agent;

pub const WALL_BUCKET_MS: u64 = 15 * 60 * 1000;
pub const WALL_BUCKETS: usize = 96;
/// 卡片迷你图覆盖的时长。
const SPARK_SPAN_MS: u64 = 120_000;
const WALL_CACHE_TTL: Duration = Duration::from_secs(15);

/// 服务端锁外零克隆序列化包装：不依赖 `serde/rc`，将 `Arc<T>` 直接按 `&T` 序列化。
#[derive(Debug)]
pub struct Shared<T: ?Sized>(pub Arc<T>);

impl<T: ?Sized> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: ?Sized + Serialize> Serialize for Shared<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        (*self.0).serialize(s)
    }
}

/// `GET /api/v1/agents/{id}` 的锁外序列化视图（线格式与 [`AgentDetail`] 完全一致）。
#[derive(Debug, Clone, Serialize)]
pub struct AgentDetailView {
    #[serde(flatten)]
    pub detail: AgentDetail,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<Shared<Report>>,
}

impl Redact for AgentDetailView {
    fn redact(&mut self) {
        self.detail.redact();
        self.report = None;
    }
}

/// `GET /api/v1/agents/{id}/processes` 的锁外序列化视图（线格式与 [`ProcessList`] 完全一致）。
#[derive(Debug, Clone, Serialize)]
pub struct ProcessListView {
    pub timestamp_ms: Option<u64>,
    pub processes: Shared<[ProcessMetrics]>,
}

#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// 下发给所有 agent 的采集策略。
    pub agent: AgentConfig,
    pub thresholds: Thresholds,
    pub max_agents: usize,
    /// 超过该时长未上报的主机会被清理。
    pub agent_retention: Duration,
    pub metrics_retention: Retention,
    /// 网卡未上报物理速率时，用于归一化压力墙网络占比的参考带宽（Mbps）。
    pub net_speed_mbps: u32,
}

impl StoreConfig {
    pub const DEFAULT_RAW_RETENTION_HOURS: u64 = 48;
    pub const DEFAULT_ROLLUP_RETENTION_DAYS: u64 = 90;
    pub const DEFAULT_MAX_AGENTS: usize = 10_000;
    pub const DEFAULT_AGENT_RETENTION_HOURS: u64 = 168;
    pub const DEFAULT_NET_SPEED_MBPS: u32 = DEFAULT_NET_SPEED_MBPS;

    /// 连续 3 次未上报（再加 5 秒网络余量）判为离线。
    pub fn offline_after_ms(&self) -> u64 {
        self.agent.report_interval_ms as u64 * 3 + 5_000
    }

    pub(super) fn spark_points(&self) -> usize {
        (SPARK_SPAN_MS / self.agent.report_interval_ms.max(1) as u64) as usize + 1
    }
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            agent: AgentConfig::DEFAULT,
            thresholds: Thresholds::default(),
            max_agents: Self::DEFAULT_MAX_AGENTS,
            agent_retention: Duration::from_secs(Self::DEFAULT_AGENT_RETENTION_HOURS * 3600),
            metrics_retention: Retention {
                raw: Duration::from_secs(Self::DEFAULT_RAW_RETENTION_HOURS * 3600),
                rollup: Duration::from_secs(Self::DEFAULT_ROLLUP_RETENTION_DAYS * 24 * 3600),
            },
            net_speed_mbps: Self::DEFAULT_NET_SPEED_MBPS,
        }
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
    wall_cache: Mutex<Option<(u64, Instant, Arc<Wall>)>>,
    wall_gen: AtomicU64,
    /// 合并并发的压力墙缓存重建请求，避免缓存失效时惊群压垮 SQLite 读连接。
    wall_build: Mutex<()>,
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
            agents.insert(
                id,
                Arc::new(Mutex::new(Agent::from_record(s, &cfg, now, now_ms))),
            );
        }
        Self {
            cfg,
            agents: RwLock::new(agents),
            next_key: AtomicI64::new(max_key + 1),
            db,
            started: now,
            events: broadcast::channel(1024).0,
            wall_cache: Mutex::new(None),
            wall_gen: AtomicU64::new(0),
            wall_build: Mutex::new(()),
        }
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
        self.wall_gen.fetch_add(1, Ordering::AcqRel);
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
        a.last_seen = Some(now);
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
        loop {
            if let Some(entry) = self.get(id) {
                let mut a = entry.lock().unwrap();
                if a.removed {
                    // 并发删除刚刚完成，重试进入新建分支。
                    continue;
                }
                self.touch(&mut a, now, now_ms);
                a.apply_hello(hello, remote);
                a.status = a.status(&self.cfg, now);
                self.db.save_agent(a.record(id));
                let summary = a.summary(id, &self.cfg, now);
                drop(a);
                self.broadcast_agent(&summary);
                return Ok(HelloAck {
                    server_time_ms: now_ms,
                    config: self.cfg.agent.versioned(),
                });
            }

            // 新建主机：先完成初始化再插入全局表，避免并发读取到空白主机。
            let mut map = self.agents.write().unwrap();
            if let Some(existing) = map.get(id).cloned() {
                drop(map);
                let mut a = existing.lock().unwrap();
                if a.removed {
                    continue;
                }
                self.touch(&mut a, now, now_ms);
                a.apply_hello(hello, remote);
                a.status = a.status(&self.cfg, now);
                self.db.save_agent(a.record(id));
                let summary = a.summary(id, &self.cfg, now);
                drop(a);
                self.broadcast_agent(&summary);
                return Ok(HelloAck {
                    server_time_ms: now_ms,
                    config: self.cfg.agent.versioned(),
                });
            }
            if map.len() >= self.cfg.max_agents {
                return Err(StoreError::TooManyAgents);
            }
            let key = self.next_key.fetch_add(1, Ordering::Relaxed);
            let mut fresh = Agent::new(key, Some(now), now_ms);
            fresh.apply_hello(hello, remote);
            fresh.status = fresh.status(&self.cfg, now);
            self.db.save_agent(fresh.record(id));
            let summary = fresh.summary(id, &self.cfg, now);
            map.insert(id.to_owned(), Arc::new(Mutex::new(fresh)));
            drop(map);
            self.invalidate_wall_cache();
            self.broadcast_agent(&summary);
            return Ok(HelloAck {
                server_time_ms: now_ms,
                config: self.cfg.agent.versioned(),
            });
        }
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
        if a.removed {
            return Err(StoreError::UnknownAgent);
        }
        let prev_status = a.status;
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
            let (t, metrics) = report.summarize_with_net_speed(self.cfg.net_speed_mbps);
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
            a.apply_report(report, metrics, self.cfg.spark_points());
        }
        a.status = a.status(&self.cfg, now);
        // 即使序号重复，只要状态发生恢复（例如 Offline → Online）也必须广播。
        let summary =
            (!duplicate || a.status != prev_status).then(|| a.summary(id, &self.cfg, now));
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

    pub fn detail(&self, id: &str) -> Option<AgentDetailView> {
        let entry = self.get(id)?;
        let a = entry.lock().unwrap();
        (!a.removed).then(|| a.detail(id, &self.cfg, Instant::now()))
    }

    pub fn processes(&self, id: &str) -> Option<ProcessListView> {
        let entry = self.get(id)?;
        let a = entry.lock().unwrap();
        (!a.removed).then(|| a.process_list())
    }

    /// 从数据库读取历史，阻塞调用（异步上下文中应放到 `spawn_blocking`）。
    pub fn metrics(
        &self,
        id: &str,
        since_ms: u64,
        max_points: usize,
    ) -> Option<Result<MetricSeries, DbError>> {
        let key = {
            let entry = self.get(id)?;
            let a = entry.lock().unwrap();
            if a.removed {
                return None;
            }
            a.key
        };
        Some(self.db.metrics(key, since_ms, now_ms(), max_points))
    }

    /// 压力墙。结果缓存 15 秒：除最后一格外每 15 分钟才变化一次，不必每个请求都查库。
    /// 阻塞调用（异步上下文中应放到 `spawn_blocking`）。
    pub fn wall(&self) -> Result<Arc<Wall>, DbError> {
        if let Some(w) = self.cached_wall() {
            return Ok(w);
        }
        // 串行化缓存未命中时的重建，避免并发请求同时全量扫描 SQLite。
        let _build = self.wall_build.lock().unwrap();
        if let Some(w) = self.cached_wall() {
            return Ok(w);
        }
        let epoch = self.wall_gen.load(Ordering::Acquire);
        let wall = Arc::new(self.compute_wall(now_ms())?);
        let mut cache = self.wall_cache.lock().unwrap();
        if self.wall_gen.load(Ordering::Acquire) == epoch {
            *cache = Some((epoch, Instant::now(), wall.clone()));
        }
        Ok(wall)
    }

    fn cached_wall(&self) -> Option<Arc<Wall>> {
        let epoch = self.wall_gen.load(Ordering::Acquire);
        let guard = self.wall_cache.lock().unwrap();
        match &*guard {
            Some((g, at, w)) if *g == epoch && at.elapsed() < WALL_CACHE_TTL => Some(w.clone()),
            _ => None,
        }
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
                let outages = merge_intervals(d.outages);
                let overlap = |from: u64, to: u64| -> u64 {
                    outages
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
        if let Some(entry) = &removed {
            let mut a = entry.lock().unwrap();
            a.removed = true;
            let key = a.key;
            self.db.delete_agent(key);
            drop(a);
            self.invalidate_wall_cache();
            self.broadcast_removed(id);
        }
        removed.is_some()
    }

    /// 清理超过保留期限未上报的主机，返回清理数量。
    pub fn gc(&self) -> usize {
        let now_ms = now_ms();
        let retention_ms = self.cfg.agent_retention.as_millis() as u64;
        let mut removed = Vec::new();
        self.agents.write().unwrap().retain(|id, entry| {
            let mut a = entry.lock().unwrap();
            let keep = now_ms.saturating_sub(a.last_seen_ms) < retention_ms;
            if !keep {
                a.removed = true;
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

/// 合并重叠的离线时间区间，防止主机在查询瞬间恢复上线导致离线时长被重复累加。
fn merge_intervals(mut intervals: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    intervals.retain(|&(s, e)| e > s);
    intervals.sort_unstable_by_key(|&(s, e)| (s, e));
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(intervals.len());
    for (s, e) in intervals {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestStore {
        store: Store,
        db: Arc<Db>,
        _dir: tempfile::TempDir,
    }

    impl TestStore {
        fn open(cfg: StoreConfig) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (db, stored, _) =
                Db::open(&dir.path().join("t.db"), cfg.metrics_retention).unwrap();
            let db = Arc::new(db);
            let store = Store::from_db(cfg, db.clone(), stored);
            Self {
                store,
                db,
                _dir: dir,
            }
        }
    }

    fn open_at(cfg: StoreConfig, path: &std::path::Path) -> (Store, Arc<Db>) {
        let (db, stored, _) = Db::open(path, cfg.metrics_retention).unwrap();
        let db = Arc::new(db);
        (Store::from_db(cfg, db.clone(), stored), db)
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
        let ts = TestStore::open(StoreConfig::default());
        assert_eq!(
            ts.store.report("a", report(0, 1, 1.0), None).unwrap_err(),
            StoreError::UnknownAgent
        );
        ts.store.hello("a", hello(), None).unwrap();
        assert!(ts.store.report("a", report(0, 1, 1.0), None).is_ok());
    }

    #[test]
    fn duplicates_are_ignored_but_recovery_broadcasts() {
        let ts = TestStore::open(StoreConfig::default());
        let base = now_ms() - 10_000;
        ts.store.hello("a", hello(), None).unwrap();
        for i in 0..5 {
            ts.store
                .report("a", report(i, base + i * 1000, i as f32), None)
                .unwrap();
        }
        // 模拟进入离线状态后重试同一 seq=4：指标不重复入库，但状态恢复必须广播。
        {
            let entry = ts.store.get("a").unwrap();
            let mut a = entry.lock().unwrap();
            a.status = AgentStatus::Offline;
            a.last_seen = None;
        }
        let mut rx = ts.store.subscribe();
        ts.store
            .report("a", report(4, base + 9000, 99.0), None)
            .unwrap();
        let ev = rx.try_recv().expect("recovery must broadcast SSE event");
        assert_eq!(ev.name, "agent");
        ts.store.flush();
        let m = ts.store.metrics("a", 0, 100).unwrap().unwrap();
        assert_eq!(
            m.cpu,
            [Some(0.0), Some(1.0), Some(2.0), Some(3.0), Some(4.0)]
        );
    }

    #[test]
    fn status_follows_thresholds() {
        let ts = TestStore::open(StoreConfig::default());
        let s = &ts.store;
        s.hello("a", hello(), None).unwrap();
        let status = || s.overview().agents[0].status;
        assert_eq!(status(), AgentStatus::Online);
        s.report("a", report(0, 1, 80.0), None).unwrap();
        assert_eq!(status(), AgentStatus::Warning);
        let mut r = report(1, 2, 10.0);
        r.disks = vec![DiskMetrics {
            name: "sda".into(),
            total: 100,
            used: 96,
            ..Default::default()
        }];
        s.report("a", r, None).unwrap();
        assert_eq!(status(), AgentStatus::Critical, "fullest disk ≥ 95%");
    }

    #[test]
    fn summary_has_display_fields_and_spark() {
        let ts = TestStore::open(StoreConfig::default());
        let s = &ts.store;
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
        assert_eq!(detail.detail.remote_addr.as_deref(), Some("192.168.1.9"));
        assert!(detail.report.is_some());
    }

    #[test]
    fn state_survives_restart_and_stale_agent_stays_offline_for_gc() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let base = now_ms() - 5_000;
        {
            let (s, db) = open_at(StoreConfig::default(), &path);
            let mut h = hello();
            h.tags = vec!["db".into()];
            s.hello("a", h, None).unwrap();
            s.hello("b", hello(), None).unwrap();
            s.report("a", report(0, base, 42.0), None).unwrap();
            // 伪造 b 为 10 天前最后上报，重启后必须仍是离线且能被 gc 清理（即使宿主机刚开机）。
            {
                let b = s.get("b").unwrap();
                let mut b = b.lock().unwrap();
                b.last_seen_ms = now_ms() - 10 * 86_400_000;
                db.save_agent(b.record("b"));
            }
            db.close();
        }
        let (s, db) = open_at(StoreConfig::default(), &path);
        assert_eq!(s.len(), 2);
        assert_eq!(s.metrics("a", 0, 10).unwrap().unwrap().cpu, [Some(42.0)]);
        assert_eq!(s.overview().agents[0].tags, ["db"]);
        assert_eq!(
            s.overview()
                .agents
                .iter()
                .find(|a| a.id == "b")
                .unwrap()
                .status,
            AgentStatus::Offline
        );
        assert_eq!(s.gc(), 1, "10-day stale agent must expire on gc");
        s.hello("c", hello(), None).unwrap();
        let keys: Vec<i64> = ["a", "c"]
            .iter()
            .map(|id| s.get(id).unwrap().lock().unwrap().key)
            .collect();
        assert_eq!(keys, [1, 3], "new agents never reuse keys");
        db.close();
    }

    #[test]
    fn remove_deletes_history_broadcasts_and_invalidates_wall_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        {
            let (s, db) = open_at(StoreConfig::default(), &path);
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
            db.close();
        }
        let (s, db) = open_at(StoreConfig::default(), &path);
        assert_eq!(s.len(), 0);
        db.close();
    }

    #[test]
    fn stale_backfilled_report_does_not_overwrite_newer_processes() {
        let ts = TestStore::open(StoreConfig::default());
        let now = now_ms();
        ts.store.hello("a", hello(), None).unwrap();
        let mut newer = report(1, now, 10.0);
        newer.processes = Some(vec![ProcessMetrics {
            pid: 99,
            name: "new".into(),
            ..Default::default()
        }]);
        ts.store.report("a", newer, None).unwrap();
        let mut older = report(2, now - 60_000, 10.0);
        older.processes = Some(vec![ProcessMetrics {
            pid: 1,
            name: "old".into(),
            ..Default::default()
        }]);
        ts.store.report("a", older, None).unwrap();
        let list = ts.store.processes("a").unwrap();
        assert_eq!(list.timestamp_ms, Some(now));
        assert_eq!(list.processes.0[0].pid, 99);
    }

    #[test]
    fn config_is_sent_when_version_differs() {
        let ts = TestStore::open(StoreConfig::default());
        let s = &ts.store;
        let ack = s.hello("a", hello(), None).unwrap();
        assert_eq!(ack.config.config.report_interval_ms, 5000);
        let mut r = report(0, 1, 0.0);
        r.config_version = ack.config.version;
        assert!(s.report("a", r, None).unwrap().config.is_none());
        let stale = s.report("a", report(1, 2, 0.0), None).unwrap();
        assert_eq!(stale.config.unwrap().version, ack.config.version);
    }

    #[test]
    fn wall_tracks_offline_merges_overlaps_and_uptime() {
        let ts = TestStore::open(StoreConfig::default());
        let s = &ts.store;
        let now = now_ms();
        s.hello("a", hello(), None).unwrap();
        {
            // 模拟：接入于 2 小时前，最后一次上报在 30 分钟前（当前离线），且数据库里已有重叠记录。
            let a = s.get("a").unwrap();
            let mut a = a.lock().unwrap();
            a.registered_ms = now - 2 * 3_600_000;
            a.last_seen_ms = now - 30 * 60_000;
            a.last_seen = None;
            ts.db
                .save_outage(a.key, now - 30 * 60_000, now - 10 * 60_000);
        }
        ts.db.flush();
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
