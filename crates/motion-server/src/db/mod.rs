//! SQLite 持久化。
//!
//! - **写**：唯一的写线程独占一个连接，从保序队列接收写请求，每秒（或攒满一批）
//!   在一个事务里提交。高吞吐指标点有界非阻塞（满时丢弃），关键控制操作（主机增删、
//!   会话增删、离线记录与 Flush）永不丢弃。
//! - **读**：独立的只读连接；WAL 模式下读写互不阻塞。
//! - **分层保留**：原始点保留 `raw_retention`；写线程每 5 分钟把原始点聚合为
//!   5 分钟均值（`metrics_5m`），保留 `rollup_retention`，并清理过期数据。
//! - **离线时段**：`outages` 记录每段未上报的时间，供压力墙计算离线时长与在线率。
//! - **登录会话**：`sessions` 只保存会话令牌的 SHA-256，数据库泄露也无法冒用会话。

mod query;
mod schema;
mod writer;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use motion_proto::MetricSeries;
use rusqlite::Connection;

use crate::clock::now_ms;
use schema::{SCHEMA, open_reader, open_writer};
use writer::{Write, WriteQueue, writer_loop};

pub use rusqlite::Error as DbError;

pub const ROLLUP_MS: u64 = 5 * 60 * 1000;
const MAX_PENDING_POINTS: usize = 100_000;

/// 一个历史点。`None` 写入为 SQL NULL。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub t: u64,
    pub cpu: Option<f32>,
    pub gpu: Option<f32>,
    pub memory_used: Option<u64>,
    pub swap_used: Option<u64>,
    pub pressure: Option<f32>,
    pub net_rx: u64,
    pub net_tx: u64,
    pub disk_read: u64,
    pub disk_write: u64,
}

/// 写入/恢复用的主机注册信息。
#[derive(Debug, Clone, Default)]
pub struct AgentRecord {
    pub key: i64,
    pub id: String,
    pub agent_version: String,
    pub name: Option<String>,
    pub tags: Vec<String>,
    pub ips: Vec<String>,
    pub remote_addr: Option<String>,
    pub system_json: String,
    pub registered_ms: u64,
    pub last_seen_ms: u64,
}

/// 管理员登录会话。
#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub token_hash: String,
    pub email: String,
    pub created_ms: u64,
    pub expires_ms: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub raw: Duration,
    pub rollup: Duration,
}

/// 压力墙的一行（未叠加正在进行的离线）。
#[derive(Debug, Default)]
pub struct WallData {
    pub pressure: Vec<Option<f32>>,
    pub peak: Vec<Option<f32>>,
    /// 与窗口相交的离线时段 `(start_ms, end_ms)`。
    pub outages: Vec<(u64, u64)>,
}

pub struct Db {
    queue: Arc<(Mutex<WriteQueue>, Condvar)>,
    reader: Mutex<Connection>,
    writer: Mutex<Option<JoinHandle<()>>>,
    retention: Retention,
    dropped: AtomicU64,
}

fn json_list(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

impl Db {
    pub fn open(
        path: &Path,
        retention: Retention,
    ) -> rusqlite::Result<(Self, Vec<AgentRecord>, Vec<SessionRecord>)> {
        let w = open_writer(path)?;
        w.execute_batch(SCHEMA)?;

        let agents = {
            let mut st = w.prepare(
                "SELECT key, id, agent_version, name, tags, ips, remote_addr, system,
                        registered_ms, last_seen_ms FROM agents",
            )?;
            st.query_map([], |r| {
                Ok(AgentRecord {
                    key: r.get(0)?,
                    id: r.get(1)?,
                    agent_version: r.get(2)?,
                    name: r.get(3)?,
                    tags: json_list(&r.get::<_, String>(4)?),
                    ips: json_list(&r.get::<_, String>(5)?),
                    remote_addr: r.get(6)?,
                    system_json: r.get(7)?,
                    registered_ms: r.get::<_, i64>(8)? as u64,
                    last_seen_ms: r.get::<_, i64>(9)? as u64,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let sessions = w
            .prepare("SELECT token_hash, email, created_ms, expires_ms FROM sessions WHERE expires_ms > ?1")?
            .query_map([now_ms() as i64], |r| {
                Ok(SessionRecord {
                    token_hash: r.get(0)?,
                    email: r.get(1)?,
                    created_ms: r.get::<_, i64>(2)? as u64,
                    expires_ms: r.get::<_, i64>(3)? as u64,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let reader = open_reader(path)?;
        let queue = Arc::new((
            Mutex::new(WriteQueue {
                items: VecDeque::with_capacity(1024),
                pending_points: 0,
                flush_pending: false,
                closed: false,
            }),
            Condvar::new(),
        ));
        let q_writer = queue.clone();
        let writer = std::thread::Builder::new()
            .name("motion-db-writer".into())
            .spawn(move || writer_loop(w, q_writer, retention))
            .expect("spawn db writer");

        Ok((
            Self {
                queue,
                reader: Mutex::new(reader),
                writer: Mutex::new(Some(writer)),
                retention,
                dropped: AtomicU64::new(0),
            },
            agents,
            sessions,
        ))
    }

    /// 推送控制类写入（主机、离线、删除、会话、Flush），严格保序且绝不因指标洪峰丢弃。
    fn send_ctrl(&self, w: Write) {
        let (lock, cvar) = &*self.queue;
        let mut q = lock.lock().unwrap();
        if q.closed {
            return;
        }
        let wake = matches!(w, Write::Flush(_)) || q.items.is_empty();
        if matches!(w, Write::Flush(_)) {
            q.flush_pending = true;
        }
        q.items.push_back(w);
        if wake {
            cvar.notify_one();
        }
    }

    pub fn save_agent(&self, record: AgentRecord) {
        self.send_ctrl(Write::Agent(Box::new(record)));
    }

    pub fn save_point(&self, agent: i64, seen_ms: u64, point: Point) {
        let (lock, cvar) = &*self.queue;
        let mut q = lock.lock().unwrap();
        if q.closed {
            return;
        }
        if q.pending_points >= MAX_PENDING_POINTS {
            drop(q);
            // 磁盘跟不上时仅丢弃高吞吐指标点而不是阻塞请求；按 2 的幂次打印，避免刷屏。
            let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!("db point queue full, {n} metric points dropped so far");
            }
            return;
        }
        let wake = q.items.is_empty();
        q.pending_points += 1;
        q.items.push_back(Write::Point {
            agent,
            seen_ms,
            point,
        });
        if wake {
            cvar.notify_one();
        }
    }

    pub fn save_outage(&self, agent: i64, start_ms: u64, end_ms: u64) {
        self.send_ctrl(Write::Outage {
            agent,
            start_ms,
            end_ms,
        });
    }

    pub fn delete_agent(&self, agent: i64) {
        self.send_ctrl(Write::Delete(agent));
    }

    pub fn save_session(&self, s: SessionRecord) {
        self.send_ctrl(Write::Session(s));
    }

    pub fn delete_session(&self, token_hash: String) {
        self.send_ctrl(Write::DeleteSession(token_hash));
    }

    /// 等待此前排队的写入全部提交。
    pub fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        self.send_ctrl(Write::Flush(tx));
        let _ = rx.recv_timeout(Duration::from_secs(30));
    }

    /// 提交剩余写入并结束写线程。
    pub fn close(&self) {
        {
            let (lock, cvar) = &*self.queue;
            let mut q = lock.lock().unwrap();
            q.closed = true;
            cvar.notify_one();
        }
        if let Some(h) = self.writer.lock().unwrap().take() {
            let _ = h.join();
        }
    }

    pub fn metrics(
        &self,
        agent: i64,
        since_ms: u64,
        now_ms: u64,
        max_points: usize,
    ) -> rusqlite::Result<MetricSeries> {
        let conn = self.reader.lock().unwrap();
        query::query_metrics(&conn, self.retention, agent, since_ms, now_ms, max_points)
    }

    pub fn wall(
        &self,
        agents: &[i64],
        start_ms: u64,
        bucket_ms: u64,
        n: usize,
    ) -> rusqlite::Result<Vec<WallData>> {
        let conn = self.reader.lock().unwrap();
        query::query_wall(&conn, agents, start_ms, bucket_ms, n)
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer::maintenance;

    fn point(t: u64, cpu: f32) -> Point {
        Point {
            t,
            cpu: Some(cpu),
            pressure: Some(cpu),
            ..Default::default()
        }
    }

    fn agent(key: i64) -> AgentRecord {
        AgentRecord {
            key,
            id: format!("a{key}"),
            system_json: "{}".into(),
            ..Default::default()
        }
    }

    #[test]
    fn rollup_and_cross_boundary_query() {
        let dir = tempfile::tempdir().unwrap();
        let retention = Retention {
            raw: Duration::from_secs(3600),
            rollup: Duration::from_secs(86400 * 30),
        };
        let (db, _, _) = Db::open(&dir.path().join("t.db"), retention).unwrap();
        db.save_agent(agent(1));

        let now = 100 * ROLLUP_MS;
        // 3 小时前的两个点落在同一个 5 分钟桶内，原始数据会在维护时被清理。
        let old = now - 3 * 3_600_000;
        db.save_point(1, now, point(old, 10.0));
        db.save_point(1, now, point(old + 60_000, 20.0));
        db.save_point(1, now, point(now - 1000, 90.0));
        db.flush();

        let mut w = open_writer(&dir.path().join("t.db")).unwrap();
        maintenance(&mut w, retention, now).unwrap();
        let raw: i64 = w
            .query_row("SELECT count(*) FROM metrics_raw", [], |r| r.get(0))
            .unwrap();
        assert_eq!(raw, 1, "old raw points pruned");

        let m = db.metrics(1, 0, now, 1000).unwrap();
        assert_eq!(m.cpu, [Some(15.0), Some(90.0)], "rollup avg + raw point");
        assert_eq!(
            db.metrics(1, now - 5000, now, 1000).unwrap().cpu,
            [Some(90.0)]
        );
        assert!(db.metrics(2, 0, now, 1000).unwrap().t.is_empty());
        // 极大 since_ms 不应回绕为负数。
        assert!(db.metrics(1, u64::MAX, now, 1000).unwrap().t.is_empty());
        // 再次以非 5 分钟整点时间运行维护（raw_retention = 1h），不破坏边界桶。
        maintenance(&mut w, retention, now + 60_000).unwrap();
        let m2 = db.metrics(1, 0, now + 60_000, 1000).unwrap();
        assert_eq!(m2.cpu, [Some(15.0), Some(90.0)]);
    }

    #[test]
    fn wall_combines_rollup_and_raw_without_granularity_bias() {
        let dir = tempfile::tempdir().unwrap();
        let retention = Retention {
            raw: Duration::from_secs(48 * 3600),
            rollup: Duration::from_secs(86400 * 30),
        };
        let (db, _, _) = Db::open(&dir.path().join("t.db"), retention).unwrap();
        db.save_agent(agent(1));
        let bucket = 3 * ROLLUP_MS; // 15 分钟
        let start = 1000 * bucket;
        // 第 0 格：前两个 5m 桶在 metrics_5m（90, 90），第三个 5m 桶是 40 条 5s 原始点（10）。
        // 正确 5m 预聚合平均应为 (90 + 90 + 10) / 3 ≈ 63.33，而不是按条数拉低到 ~13.8。
        db.save_point(1, 0, point(start + 1000, 90.0));
        db.save_point(1, 0, point(start + ROLLUP_MS + 1000, 90.0));
        for k in 0..40 {
            db.save_point(1, 0, point(start + 2 * ROLLUP_MS + k * 5_000, 10.0));
        }
        db.save_outage(1, start + bucket + 60_000, start + bucket + 120_000);
        db.flush();
        let mut w = open_writer(&dir.path().join("t.db")).unwrap();
        // 水位推进到第 0 格的第 2 个 5m 桶末尾：前两个 5m 桶已聚合，第 3 个仍在 metrics_raw。
        maintenance(&mut w, retention, start + 2 * ROLLUP_MS).unwrap();

        let rows = db.wall(&[1], start, bucket, 3).unwrap();
        let p0 = rows[0].pressure[0].unwrap();
        assert!(
            (p0 - 63.33).abs() < 0.2,
            "expected ~63.33 without 5m/5s weighting bias, got {p0}"
        );
        assert_eq!(rows[0].peak[0], Some(90.0));
        assert_eq!(rows[0].pressure[1], None);
        assert_eq!(
            rows[0].outages,
            [(start + bucket + 60_000, start + bucket + 120_000)]
        );
    }

    #[test]
    fn metrics_respects_max_points_even_when_agent_clock_is_ahead() {
        let dir = tempfile::tempdir().unwrap();
        let retention = Retention {
            raw: Duration::from_secs(48 * 3600),
            rollup: Duration::from_secs(86400 * 30),
        };
        let (db, _, _) = Db::open(&dir.path().join("t.db"), retention).unwrap();
        db.save_agent(agent(1));
        let now = 1_000_000_000u64;
        // 写入 50 个时钟超前于 now 的点，限制 max_points = 5。
        for i in 0..50 {
            db.save_point(1, now, point(now + 60_000 + i * 1000, 50.0));
        }
        db.flush();
        let m = db.metrics(1, 0, now, 5).unwrap();
        assert!(m.t.len() <= 6, "got {} points for max_points=5", m.t.len());
    }
}
