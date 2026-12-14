//! 后台写线程：批量事务提交与 5 分钟聚合 / 过期清理维护。

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, params};

use super::{AgentRecord, Point, ROLLUP_MS, Retention, SessionRecord};
use crate::clock::now_ms;

const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const MAX_BATCH: usize = 10_000;

pub(super) enum Write {
    Agent(Box<AgentRecord>),
    Point {
        agent: i64,
        seen_ms: u64,
        point: Point,
    },
    Outage {
        agent: i64,
        start_ms: u64,
        end_ms: u64,
    },
    Delete(i64),
    Session(SessionRecord),
    DeleteSession(String),
    /// 提交已排队的写入后应答（测试与优雅退出用）。
    Flush(mpsc::Sender<()>),
}

pub(super) fn writer_loop(mut conn: Connection, rx: Receiver<Write>, retention: Retention) {
    let mut batch: Vec<Write> = Vec::with_capacity(1024);
    let mut last_flush = Instant::now();
    // 启动 10 秒后做第一次维护（不阻塞启动），之后每 5 分钟一次。
    let mut next_maintenance = Instant::now() + Duration::from_secs(10);

    loop {
        let wait = FLUSH_INTERVAL.saturating_sub(last_flush.elapsed());
        let closed = match rx.recv_timeout(wait) {
            Ok(w) => {
                batch.push(w);
                // 把已到达的写请求一次取完。
                while batch.len() < MAX_BATCH {
                    match rx.try_recv() {
                        Ok(w) => batch.push(w),
                        Err(_) => break,
                    }
                }
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => true,
        };

        let has_flush = batch.iter().any(|w| matches!(w, Write::Flush(_)));
        if closed || has_flush || batch.len() >= MAX_BATCH || last_flush.elapsed() >= FLUSH_INTERVAL
        {
            if !batch.is_empty()
                && let Err(e) = commit(&mut conn, &mut batch)
            {
                tracing::error!("db commit failed: {e}");
            }
            last_flush = Instant::now();
        }

        if Instant::now() >= next_maintenance {
            if let Err(e) = maintenance(&conn, retention, now_ms()) {
                tracing::error!("db maintenance failed: {e}");
            }
            next_maintenance = Instant::now() + Duration::from_millis(ROLLUP_MS);
        }

        if closed {
            return;
        }
    }
}

fn commit(conn: &mut Connection, batch: &mut Vec<Write>) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    let mut acks = Vec::new();
    {
        let mut upsert_agent = tx.prepare_cached(
            "INSERT INTO agents (key, id, agent_version, name, tags, ips, remote_addr, system,
                                 registered_ms, last_seen_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(key) DO UPDATE SET
                agent_version = excluded.agent_version, name = excluded.name, tags = excluded.tags,
                ips = excluded.ips, remote_addr = excluded.remote_addr, system = excluded.system,
                last_seen_ms = excluded.last_seen_ms",
        )?;
        let mut insert_point = tx.prepare_cached(
            "INSERT OR REPLACE INTO metrics_raw
             (agent, t, cpu, gpu, mem, swap, pressure, net_rx, net_tx, disk_r, disk_w)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        let mut insert_outage = tx.prepare_cached(
            "INSERT OR REPLACE INTO outages (agent, start_ms, end_ms) VALUES (?1, ?2, ?3)",
        )?;
        // 每个 agent 在一批内只更新一次 last_seen。
        let mut seen: Vec<(i64, u64)> = Vec::new();

        for w in batch.drain(..) {
            match w {
                Write::Agent(a) => {
                    upsert_agent.execute(params![
                        a.key,
                        a.id,
                        a.agent_version,
                        a.name,
                        serde_json::to_string(&a.tags).unwrap_or_default(),
                        serde_json::to_string(&a.ips).unwrap_or_default(),
                        a.remote_addr,
                        a.system_json,
                        a.registered_ms as i64,
                        a.last_seen_ms as i64
                    ])?;
                }
                Write::Point {
                    agent,
                    seen_ms,
                    point: p,
                } => {
                    insert_point.execute(params![
                        agent,
                        p.t as i64,
                        p.cpu,
                        p.gpu,
                        p.memory_used.map(|v| v as i64),
                        p.swap_used.map(|v| v as i64),
                        p.pressure,
                        p.net_rx as i64,
                        p.net_tx as i64,
                        p.disk_read as i64,
                        p.disk_write as i64,
                    ])?;
                    match seen.iter_mut().find(|(a, _)| *a == agent) {
                        Some(e) => e.1 = e.1.max(seen_ms),
                        None => seen.push((agent, seen_ms)),
                    }
                }
                Write::Outage {
                    agent,
                    start_ms,
                    end_ms,
                } => {
                    insert_outage.execute(params![agent, start_ms as i64, end_ms as i64])?;
                }
                Write::Delete(agent) => {
                    seen.retain(|(a, _)| *a != agent);
                    tx.execute("DELETE FROM agents WHERE key = ?1", [agent])?;
                    for table in ["metrics_raw", "metrics_5m", "outages"] {
                        tx.execute(&format!("DELETE FROM {table} WHERE agent = ?1"), [agent])?;
                    }
                }
                Write::Session(r) => {
                    tx.prepare_cached(
                        "INSERT OR REPLACE INTO sessions (token_hash, email, created_ms, expires_ms)
                         VALUES (?1, ?2, ?3, ?4)",
                    )?
                    .execute(params![
                        r.token_hash,
                        r.email,
                        r.created_ms as i64,
                        r.expires_ms as i64
                    ])?;
                }
                Write::DeleteSession(h) => {
                    tx.prepare_cached("DELETE FROM sessions WHERE token_hash = ?1")?
                        .execute([h])?;
                }
                Write::Flush(ack) => acks.push(ack),
            }
        }

        let mut touch = tx.prepare_cached("UPDATE agents SET last_seen_ms = ?2 WHERE key = ?1")?;
        for (agent, ms) in seen {
            touch.execute(params![agent, ms as i64])?;
        }
    }
    tx.commit()?;
    for a in acks {
        let _ = a.send(());
    }
    Ok(())
}

/// 聚合最近的原始点到 5 分钟桶并清理过期数据。
///
/// 每次重算最近 1 小时的桶：agent 断线重连后补发的旧数据也能进入聚合。
pub(crate) fn maintenance(
    conn: &Connection,
    retention: Retention,
    now_ms: u64,
) -> rusqlite::Result<()> {
    let watermark: u64 = conn
        .query_row("SELECT value FROM meta WHERE key = 'rollup_wm'", [], |r| {
            r.get::<_, i64>(0)
        })
        .optional()?
        .unwrap_or(0) as u64;
    let from = (watermark.saturating_sub(3_600_000) / ROLLUP_MS) * ROLLUP_MS;
    // 只聚合已经结束的桶。
    let to = (now_ms / ROLLUP_MS) * ROLLUP_MS;

    let raw_cutoff = now_ms.saturating_sub(retention.raw.as_millis() as u64) as i64;
    let rollup_cutoff = now_ms.saturating_sub(retention.rollup.as_millis() as u64) as i64;

    // 逐个 agent 执行：每条语句都是主键 (agent, t) 上的范围扫描，而不是全表扫描。
    let agents: Vec<i64> = conn
        .prepare_cached("SELECT key FROM agents")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut rollup = conn.prepare_cached(
        "INSERT OR REPLACE INTO metrics_5m
         SELECT agent, (t / ?4) * ?4, avg(cpu), avg(gpu), avg(mem), avg(swap), avg(pressure), max(pressure),
                avg(net_rx), avg(net_tx), avg(disk_r), avg(disk_w)
         FROM metrics_raw WHERE agent = ?1 AND t >= ?2 AND t < ?3
         GROUP BY t / ?4",
    )?;
    let mut prune_raw =
        conn.prepare_cached("DELETE FROM metrics_raw WHERE agent = ?1 AND t < ?2")?;
    let mut prune_5m = conn.prepare_cached("DELETE FROM metrics_5m WHERE agent = ?1 AND t < ?2")?;
    let mut prune_outages =
        conn.prepare_cached("DELETE FROM outages WHERE agent = ?1 AND end_ms < ?2")?;
    conn.execute_batch("BEGIN")?;
    let result = (|| {
        for &a in &agents {
            rollup.execute(params![a, from as i64, to as i64, ROLLUP_MS as i64])?;
            prune_raw.execute(params![a, raw_cutoff])?;
            prune_5m.execute(params![a, rollup_cutoff])?;
            prune_outages.execute(params![a, rollup_cutoff])?;
        }
        conn.execute(
            "DELETE FROM sessions WHERE expires_ms < ?1",
            [now_ms as i64],
        )?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('rollup_wm', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [to as i64],
        )?;
        Ok(())
    })();
    conn.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
    result
}
