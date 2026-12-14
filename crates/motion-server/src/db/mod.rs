//! SQLite 持久化。
//!
//! - **写**：唯一的写线程独占一个连接，从有界通道接收写请求，每秒（或攒满一批）
//!   在一个事务里提交。请求处理路径只做非阻塞 `try_send`，永远不等磁盘。
//! - **读**：独立的只读连接；WAL 模式下读写互不阻塞。
//! - **分层保留**：原始点保留 `raw_retention`；写线程每 5 分钟把原始点聚合为
//!   5 分钟均值（`metrics_5m`），保留 `rollup_retention`，并清理过期数据。
//! - **离线时段**：`outages` 记录每段未上报的时间，供压力墙计算离线时长与在线率。
//! - **登录会话**：`sessions` 只保存会话令牌的 SHA-256，数据库泄露也无法冒用会话。

mod query;
mod schema;
mod writer;

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Duration;

use motion_proto::MetricSeries;
use rusqlite::{Connection, OpenFlags};

use crate::clock::now_ms;
use schema::{SCHEMA, open_conn};
use writer::{Write, writer_loop};

pub use rusqlite::Error as DbError;

pub const ROLLUP_MS: u64 = 5 * 60 * 1000;
const CHANNEL_CAPACITY: usize = 100_000;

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
    tx: Mutex<Option<SyncSender<Write>>>,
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
        let w = open_conn(path, OpenFlags::default())?;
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

        let reader = open_conn(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let (tx, rx) = mpsc::sync_channel(CHANNEL_CAPACITY);
        let writer = std::thread::Builder::new()
            .name("motion-db-writer".into())
            .spawn(move || writer_loop(w, rx, retention))
            .expect("spawn db writer");

        Ok((
            Self {
                tx: Mutex::new(Some(tx)),
                reader: Mutex::new(reader),
                writer: Mutex::new(Some(writer)),
                retention,
                dropped: AtomicU64::new(0),
            },
            agents,
            sessions,
        ))
    }

    fn send(&self, w: Write) {
        let guard = self.tx.lock().unwrap();
        let Some(tx) = guard.as_ref() else { return };
        match tx.try_send(w) {
            Ok(()) => {}
            // 磁盘跟不上时丢弃而不是阻塞请求；按 2 的幂次打印，避免刷屏。
            Err(TrySendError::Full(_)) => {
                let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::warn!("db write queue full, {n} writes dropped so far");
                }
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    pub fn save_agent(&self, record: AgentRecord) {
        self.send(Write::Agent(Box::new(record)));
    }

    pub fn save_point(&self, agent: i64, seen_ms: u64, point: Point) {
        self.send(Write::Point {
            agent,
            seen_ms,
            point,
        });
    }

    pub fn save_outage(&self, agent: i64, start_ms: u64, end_ms: u64) {
        self.send(Write::Outage {
            agent,
            start_ms,
            end_ms,
        });
    }

    pub fn delete_agent(&self, agent: i64) {
        self.send(Write::Delete(agent));
    }

    pub fn save_session(&self, s: SessionRecord) {
        self.send(Write::Session(s));
    }

    pub fn delete_session(&self, token_hash: String) {
        self.send(Write::DeleteSession(token_hash));
    }

    /// 等待此前排队的写入全部提交。
    pub fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        self.send(Write::Flush(tx));
        let _ = rx.recv_timeout(Duration::from_secs(30));
    }

    /// 提交剩余写入并结束写线程。
    pub fn close(&self) {
        self.tx.lock().unwrap().take();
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

        let w = open_conn(&dir.path().join("t.db"), OpenFlags::default()).unwrap();
        maintenance(&w, retention, now).unwrap();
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
    }

    #[test]
    fn wall_combines_rollup_and_raw() {
        let dir = tempfile::tempdir().unwrap();
        let retention = Retention {
            raw: Duration::from_secs(48 * 3600),
            rollup: Duration::from_secs(86400 * 30),
        };
        let (db, _, _) = Db::open(&dir.path().join("t.db"), retention).unwrap();
        db.save_agent(agent(1));
        let bucket = 3 * ROLLUP_MS; // 15 分钟
        let start = 1000 * bucket;
        // 第 0 格：三个 5 分钟桶，压力 10/20/90 → 已聚合；第 2 格：尚未聚合的原始点。
        for (k, p) in [10.0, 20.0, 90.0].into_iter().enumerate() {
            db.save_point(1, 0, point(start + k as u64 * ROLLUP_MS + 1000, p));
        }
        db.save_point(1, 0, point(start + 2 * bucket + 1000, 40.0));
        db.save_point(1, 0, point(start + 2 * bucket + 6000, 60.0));
        db.save_outage(1, start + bucket + 60_000, start + bucket + 120_000);
        db.flush();
        let w = open_conn(&dir.path().join("t.db"), OpenFlags::default()).unwrap();
        // 以第 1 格起点为「现在」做一次聚合：第 0 格进入 5 分钟表，第 2 格仍是原始数据。
        maintenance(&w, retention, start + bucket).unwrap();

        let rows = db.wall(&[1], start, bucket, 3).unwrap();
        assert_eq!(rows[0].pressure, [Some(40.0), None, Some(50.0)]);
        assert_eq!(rows[0].peak, [Some(90.0), None, Some(60.0)]);
        assert_eq!(
            rows[0].outages,
            [(start + bucket + 60_000, start + bucket + 120_000)]
        );
    }
}
