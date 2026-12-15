//! SQLite 只读查询：时间序列与压力墙。

use motion_proto::MetricSeries;
use rusqlite::{Connection, OptionalExtension, params};

use super::{ROLLUP_MS, Retention, WallData};

const BOUNDS_SQL: &str = "
    SELECT min(t_min), max(t_max) FROM (
        SELECT min(t) AS t_min, max(t) AS t_max
        FROM metrics_5m WHERE agent = ?1 AND t >= ?2 AND t < ?3
        UNION ALL
        SELECT min(t) AS t_min, max(t) AS t_max
        FROM metrics_raw WHERE agent = ?1 AND t >= max(?2, ?3)
    )";

/// 细粒度降采样（桶宽 < 5m）：直接拼接已聚合历史与原始点，保留最近 48 小时的 5 秒分辨率。
const METRICS_FINE_SQL: &str = "
    WITH pts AS (
        SELECT t, cpu, gpu, mem, swap, net_rx, net_tx, disk_r, disk_w
        FROM metrics_5m WHERE agent = ?1 AND t >= ?2 AND t < ?3
        UNION ALL
        SELECT t, cpu, gpu, mem, swap, net_rx, net_tx, disk_r, disk_w
        FROM metrics_raw WHERE agent = ?1 AND t >= max(?2, ?3)
    )
    SELECT max(t), avg(cpu), avg(gpu), avg(mem), avg(swap),
           avg(net_rx), avg(net_tx), avg(disk_r), avg(disk_w)
    FROM pts GROUP BY (t - ?4) / ?5 ORDER BY 1";

/// 粗粒度降采样（桶宽 >= 5m）：先将原始表按 5 分钟预聚合后再与 5 分钟表合并，避免 5m/5s 权重失真。
const METRICS_COARSE_SQL: &str = "
    WITH raw_5m AS (
        SELECT max(t) AS t, avg(cpu) AS cpu, avg(gpu) AS gpu, avg(mem) AS mem,
               avg(swap) AS swap, avg(net_rx) AS net_rx, avg(net_tx) AS net_tx,
               avg(disk_r) AS disk_r, avg(disk_w) AS disk_w
        FROM metrics_raw WHERE agent = ?1 AND t >= max(?2, ?3)
        GROUP BY t / ?6
    ),
    pts AS (
        SELECT t, cpu, gpu, mem, swap, net_rx, net_tx, disk_r, disk_w
        FROM metrics_5m WHERE agent = ?1 AND t >= ?2 AND t < ?3
        UNION ALL
        SELECT t, cpu, gpu, mem, swap, net_rx, net_tx, disk_r, disk_w FROM raw_5m
    )
    SELECT max(t), avg(cpu), avg(gpu), avg(mem), avg(swap),
           avg(net_rx), avg(net_tx), avg(disk_r), avg(disk_w)
    FROM pts GROUP BY (t - ?4) / ?5 ORDER BY 1";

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
    // 对齐到 5 分钟桶边界，与 maintenance() 的清理边界完全一致，避免边界桶重复计数。
    let raw_cutoff =
        ((now_ms.saturating_sub(retention.raw.as_millis() as u64)) / ROLLUP_MS * ROLLUP_MS) as i64;
    let since = since_ms.min(i64::MAX as u64) as i64;

    // 一次主键索引极值查询同时拿到首尾时间戳，兼顾 since_ms=0 与 agent 时钟超前场景。
    let (first, last): (Option<i64>, Option<i64>) = conn
        .prepare_cached(BOUNDS_SQL)?
        .query_row(params![agent, since, raw_cutoff], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let (Some(start), Some(end)) = (first, last) else {
        return Ok(MetricSeries::default());
    };
    let span = now_ms.max(end as u64).saturating_sub(start as u64).max(1);
    let width = span.div_ceil(max_points.max(1) as u64).max(1);

    let mut s = MetricSeries::default();
    let collect = |mut rows: rusqlite::Rows<'_>, s: &mut MetricSeries| -> rusqlite::Result<()> {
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
        Ok(())
    };

    if width >= ROLLUP_MS {
        let mut st = conn.prepare_cached(METRICS_COARSE_SQL)?;
        let rows = st.query(params![
            agent,
            since,
            raw_cutoff,
            start,
            width as i64,
            ROLLUP_MS as i64
        ])?;
        collect(rows, &mut s)?;
    } else {
        let mut st = conn.prepare_cached(METRICS_FINE_SQL)?;
        let rows = st.query(params![agent, since, raw_cutoff, start, width as i64])?;
        collect(rows, &mut s)?;
    }
    Ok(s)
}

/// 压力墙数据：`agents` 中每台主机在 `[start, start + n*bucket)` 内每格的平均/峰值压力与离线时段。
///
/// 已聚合的部分读 5 分钟表（3 行一格），尚未聚合的最近原始数据先按 5 分钟预聚合再合并，
/// 避免单格内 5m 行与 5s 原始行以 1:1 权重拉偏平均值；每台主机一次主键范围查询。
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
        "WITH raw_5m AS (
            SELECT (t / ?5) * ?5 AS t, avg(pressure) AS p, max(pressure) AS pk
            FROM metrics_raw
            WHERE agent = ?1 AND t >= max(?2, ?3)
            GROUP BY t / ?5
         ),
         pts AS (
            SELECT t, pressure AS p, pressure_max AS pk FROM metrics_5m
            WHERE agent = ?1 AND t >= ?2 AND t < ?3
            UNION ALL
            SELECT t, p, pk FROM raw_5m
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
        let mut rows = cells.query(params![
            agent,
            start_ms as i64,
            watermark,
            bucket_ms as i64,
            ROLLUP_MS as i64
        ])?;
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
