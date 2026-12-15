//! SQLite 表结构与连接初始化参数。

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS agents (
    key           INTEGER PRIMARY KEY,
    id            TEXT NOT NULL UNIQUE,
    agent_version TEXT NOT NULL,
    name          TEXT,
    tags          TEXT NOT NULL,  -- JSON 数组
    ips           TEXT NOT NULL,  -- JSON 数组
    remote_addr   TEXT,
    system        TEXT NOT NULL,  -- SystemInfo JSON
    registered_ms INTEGER NOT NULL,
    last_seen_ms  INTEGER NOT NULL
);

-- 指标表以 (agent, t) 为主键聚簇存储，按主机+时间范围查询只扫描连续的页。
CREATE TABLE IF NOT EXISTS metrics_raw (
    agent INTEGER NOT NULL,
    t     INTEGER NOT NULL,
    cpu REAL, gpu REAL, mem INTEGER, swap INTEGER, pressure REAL,
    net_rx INTEGER NOT NULL, net_tx INTEGER NOT NULL,
    disk_r INTEGER NOT NULL, disk_w INTEGER NOT NULL,
    PRIMARY KEY (agent, t)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS metrics_5m (
    agent INTEGER NOT NULL,
    t     INTEGER NOT NULL,  -- 桶起点
    cpu REAL, gpu REAL, mem INTEGER, swap INTEGER, pressure REAL, pressure_max REAL,
    net_rx INTEGER NOT NULL, net_tx INTEGER NOT NULL,
    disk_r INTEGER NOT NULL, disk_w INTEGER NOT NULL,
    PRIMARY KEY (agent, t)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY,
    email      TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS outages (
    agent    INTEGER NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms   INTEGER NOT NULL,
    PRIMARY KEY (agent, start_ms)
) WITHOUT ROWID;
";

pub fn open_writer(path: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open_with_flags(path, OpenFlags::default())?;
    c.busy_timeout(Duration::from_secs(5))?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    c.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(c)
}

pub fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.busy_timeout(Duration::from_secs(5))?;
    Ok(c)
}
