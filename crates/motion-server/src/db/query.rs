//! SQLite 只读查询：时间序列与压力墙。

use motion_proto::MetricSeries;
use rusqlite::{Connection, OptionalExtension, params};

use super::{Retention, WallData};

/// 查询时间序列，按 `max_points` 个等宽时间桶求平均。
///
/// 原始数据保留期之前的部分取自 5 分钟聚合表，之后的部分取自原始表，
/// 因此跨越保留期边界的查询（如 `since_ms=0`）也能返回完整历史。
pub(super) fn query_metrics(
    conn: &Connection,
    retention: Retention,
    agent: i64,
    since_ms: u64,
    now_ms: u64,
    max_points: usize,
) -> rusqlite::Result<MetricSeries> {
    const POINTS: &str = "
        WITH pts AS (
            SELECT t, cpu, gpu, mem, swap, net_rx, net_tx, disk_r, disk_w
            FROM metrics_5m WHERE agent = ?1 AND t >= ?2 AND t < ?3
            UNION ALL
            SELECT t, cpu, gpu, mem, swap, net_rx, net_tx, disk_r, disk_w
            FROM metrics_raw WHERE agent = ?1 AND t >= max(?2, ?3)
        )";
    let raw_cutoff = now_ms.saturating_sub(retention.raw.as_millis() as u64) as i64;
    let since = since_ms as i64;

    // 从实际存在的第一个点开始划分桶，避免 since_ms=0 时桶宽按 1970 年起算。
    let first: Option<i64> = conn
        .prepare_cached(&format!("{POINTS} SELECT min(t) FROM pts"))?
        .query_row(params![agent, since, raw_cutoff], |r| r.get(0))?;
    let Some(start) = first else {
        return Ok(MetricSeries::default());
    };
    let span = now_ms.saturating_sub(start as u64).max(1);
    let width = span.div_ceil(max_points.max(1) as u64).max(1) as i64;

    let mut st = conn.prepare_cached(&format!(
        "{POINTS}
         SELECT max(t), avg(cpu), avg(gpu), avg(mem), avg(swap),
                avg(net_rx), avg(net_tx), avg(disk_r), avg(disk_w)
         FROM pts GROUP BY (t - ?4) / ?5 ORDER BY 1"
    ))?;
    let mut rows = st.query(params![agent, since, raw_cutoff, start, width])?;
    let mut s = MetricSeries::default();
    while let Some(r) = rows.next()? {
        s.t.push(r.get::<_, i64>(0)? as u64);
        s.cpu.push(r.get::<_, Option<f64>>(1)?.map(|v| v as f32));
        s.gpu.push(r.get::<_, Option<f64>>(2)?.map(|v| v as f32));
        s.memory_used
            .push(r.get::<_, Option<f64>>(3)?.map(|v| v as u64));
        s.swap_used
            .push(r.get::<_, Option<f64>>(4)?.map(|v| v as u64));
        s.net_rx_bps.push(r.get::<_, f64>(5)? as u64);
        s.net_tx_bps.push(r.get::<_, f64>(6)? as u64);
        s.disk_read_bps.push(r.get::<_, f64>(7)? as u64);
        s.disk_write_bps.push(r.get::<_, f64>(8)? as u64);
    }
    Ok(s)
}

/// 压力墙数据：`agents` 中每台主机在 `[start, start + n*bucket)` 内每格的平均/峰值压力与离线时段。
///
/// 已聚合的部分读 5 分钟表（3 行一格），尚未聚合的最近数据读原始表；每台主机一次主键范围查询。
pub(super) fn query_wall(
    conn: &Connection,
    agents: &[i64],
    start_ms: u64,
    bucket_ms: u64,
    n: usize,
) -> rusqlite::Result<Vec<WallData>> {
    let watermark: i64 = conn
        .query_row("SELECT value FROM meta WHERE key = 'rollup_wm'", [], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(0);
    let mut cells = conn.prepare_cached(
        "WITH pts AS (
            SELECT t, pressure AS p, pressure_max AS pk FROM metrics_5m
            WHERE agent = ?1 AND t >= ?2 AND t < ?3
            UNION ALL
            SELECT t, pressure, pressure FROM metrics_raw
            WHERE agent = ?1 AND t >= max(?2, ?3)
         )
         SELECT (t - ?2) / ?4, avg(p), max(pk) FROM pts WHERE p IS NOT NULL GROUP BY 1",
    )?;
    let mut outages = conn
        .prepare_cached("SELECT start_ms, end_ms FROM outages WHERE agent = ?1 AND end_ms > ?2")?;

    let mut out = Vec::with_capacity(agents.len());
    for &agent in agents {
        let mut w = WallData {
            pressure: vec![None; n],
            peak: vec![None; n],
            outages: Vec::new(),
        };
        let mut rows = cells.query(params![agent, start_ms as i64, watermark, bucket_ms as i64])?;
        while let Some(r) = rows.next()? {
            let i = r.get::<_, i64>(0)? as usize;
            if i < n {
                w.pressure[i] = r.get::<_, Option<f64>>(1)?.map(|v| v as f32);
                w.peak[i] = r.get::<_, Option<f64>>(2)?.map(|v| v as f32);
            }
        }
        let mut rows = outages.query(params![agent, start_ms as i64])?;
        while let Some(r) = rows.next()? {
            w.outages
                .push((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64));
        }
        out.push(w);
    }
    Ok(out)
}
