//! 查询接口、SSE 事件与公开字段裁剪（前端 → server）。

use serde::{Deserialize, Serialize};

use crate::ingest::Report;
use crate::metrics::{DiskMetrics, GpuMetrics, ProcessMetrics, SystemInfo, Totals};
use crate::{AgentId, round1};

/// `GET /api/v1/health`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    pub status: String,
    pub api_version: u32,
    /// 以下字段仅管理员可见。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<usize>,
}

/// `GET /api/v1/auth/session`：当前访问者的身份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub admin: bool,
    /// 通过 OAuth 登录时为登录账号的邮箱；用 admin token 访问时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// server 是否配置了 OAuth 登录（未配置时前端不显示登录入口）。
    pub login_available: bool,
    /// agent 上报令牌（`--agent-token`）。仅管理员可见，服务端未配置时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_token: Option<String>,
}

/// 告警阈值（百分比）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub warning: f32,
    pub critical: f32,
}

/// 状态判定阈值。GPU 不参与判定：训练、渲染时跑满是正常负载。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Thresholds {
    pub cpu: Level,
    pub memory: Level,
    /// 按最满的那块物理硬盘判定。
    pub disk: Level,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            cpu: Level {
                warning: 75.0,
                critical: 90.0,
            },
            memory: Level {
                warning: 80.0,
                critical: 90.0,
            },
            disk: Level {
                warning: 85.0,
                critical: 95.0,
            },
        }
    }
}

impl Thresholds {
    /// 对在线主机的最新指标判定状态（`Online` / `Warning` / `Critical`）。
    pub fn evaluate(&self, m: &SummaryMetrics) -> AgentStatus {
        let mut status = AgentStatus::Online;
        for (v, level) in [
            (m.cpu, self.cpu),
            (m.memory, self.memory),
            (m.disk, self.disk),
        ] {
            let Some(v) = v else { continue };
            if v >= level.critical {
                return AgentStatus::Critical;
            }
            if v >= level.warning {
                status = AgentStatus::Warning;
            }
        }
        status
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentStatus {
    /// 在线且各项指标低于告警阈值。
    #[default]
    Online,
    Warning,
    Critical,
    /// 超过 `offline_after_ms` 未上报。
    Offline,
}

/// 主机卡片、列表行所需的最新指标。百分比由 server 计算，与状态判定使用同一套口径。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SummaryMetrics {
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f32>,
    /// 内存占用率（已用 ÷ 总量）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_total: Option<u64>,
    /// 最满的那块物理硬盘的占用率。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<f32>,
    /// 所有物理硬盘的已用与容量合计。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_total: Option<u64>,
    /// 所有 GPU 的平均占用率（挂起的计为 0）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_average: Option<[f32; 3]>,
    /// 物理网卡合计。
    pub rx_bps: u64,
    pub tx_bps: u64,
}

impl SummaryMetrics {
    pub fn from_report(report: &Report, totals: &Totals) -> Self {
        Self {
            timestamp_ms: report.timestamp_ms,
            cpu: totals.cpu.map(round1),
            memory: totals.memory.map(round1),
            memory_used: report.memory.map(|m| m.used),
            memory_total: report.memory.map(|m| m.total),
            disk: totals.disk.map(round1),
            disk_used: totals.disk_used,
            disk_total: totals.disk_total,
            gpu: totals.gpu.map(round1),
            load_average: report.cpu.as_ref().and_then(|c| c.load_average),
            rx_bps: totals.rx_bps,
            tx_bps: totals.tx_bps,
        }
    }
}

/// 卡片迷你图：最近约 2 分钟的点，最新的在末尾。离线断档处插入 null，前端据此断开线段。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Spark {
    pub cpu: Vec<Option<f32>>,
    /// 没有 GPU 的主机为空数组。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpu: Vec<Option<f32>>,
}

/// 一台主机的摘要：`GET /api/v1/agents` 的列表项，也是 SSE `agent` 事件的内容。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSummary {
    pub id: AgentId,
    /// 显示名称：agent `--name`，缺省为主机名。
    pub name: String,
    pub hostname: String,
    /// 系统名与版本，如 "Ubuntu 24.04"。
    pub os: String,
    /// 主要 IP：agent 上报的第一个地址，没有时为连接的来源地址。仅管理员可见。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// GPU 型号（每块一项），用于卡片显示与搜索。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpu_names: Vec<String>,
    pub status: AgentStatus,
    pub registered_ms: u64,
    pub last_seen_ms: u64,
    /// server 重启后、收到第一次上报前为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<SummaryMetrics>,
    pub spark: Spark,
}

/// `GET /api/v1/agents`，也是 SSE `snapshot` 事件的内容。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    /// server 当前时间，前端据此校正本地时钟偏差。
    pub now_ms: u64,
    pub report_interval_ms: u32,
    /// 超过该时长未上报判为离线。
    pub offline_after_ms: u64,
    pub thresholds: Thresholds,
    /// 按名称排序。
    pub agents: Vec<AgentSummary>,
}

/// SSE `removed` 事件：主机被删除。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removed {
    pub id: AgentId,
}

/// `GET /api/v1/agents/{id}`：摘要 + 系统与硬件信息；管理员另有网络地址、版本与原始上报。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentDetail {
    #[serde(flatten)]
    pub summary: AgentSummary,
    /// 公开时不含 `kernel_version`。
    pub system: SystemInfo,
    /// 最近一次上报中每块 GPU 的状态。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpus: Vec<GpuMetrics>,
    /// 最近一次上报中每块硬盘的容量与用量（含虚拟盘，以 `is_virtual` 区分）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disks: Vec<DiskMetrics>,
    /// 仅管理员可见。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    /// agent 上报的全部网卡地址。仅管理员可见。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ips: Vec<String>,
    /// 最近一次连接的来源地址。仅管理员可见。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_addr: Option<String>,
    /// 最近一次完整上报（每张网卡等原始明细；不含进程）。仅管理员可见。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Report>,
}

/// `GET /api/v1/wall`：压力墙。每台主机一行，过去 `buckets × bucket_ms`（默认 24 小时 × 15 分钟）。
///
/// 压力由 CPU、内存、磁盘 I/O 与网络按混合模型综合计算（见 [`Totals::pressure`]）；GPU 跑满是常态，不计入。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wall {
    /// 第一格的起点。第 i 格覆盖 `[start_ms + i*bucket_ms, start_ms + (i+1)*bucket_ms)`，最后一格包含「现在」。
    pub start_ms: u64,
    pub bucket_ms: u64,
    pub buckets: usize,
    /// 与 `/agents` 同序。
    pub agents: Vec<WallRow>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WallRow {
    pub id: AgentId,
    /// 每格平均压力（0–100 取整）；该格没有任何上报时为 null。
    pub pressure: Vec<Option<u8>>,
    /// 每格峰值压力。
    pub peak: Vec<Option<u8>>,
    /// 每格离线秒数。`pressure` 为 null 且离线 0 秒表示「无记录」（主机接入之前）。
    pub offline_s: Vec<u32>,
    /// 窗口内的在线率（%），只计算主机接入以来的时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime: Option<f32>,
}

/// `GET /api/v1/agents/{id}/processes`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessList {
    /// 进程列表的采集时刻；尚未收到过进程数据时为 `None`。
    pub timestamp_ms: Option<u64>,
    pub processes: Vec<ProcessMetrics>,
}

/// `GET /api/v1/agents/{id}/metrics`：列式时间序列，便于前端直接喂给图表。
/// 所有数组等长，第 i 个元素对应时刻 `t[i]`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricSeries {
    pub t: Vec<u64>,
    /// 某次上报缺少该项时为 null。
    pub cpu: Vec<Option<f32>>,
    pub memory_used: Vec<Option<u64>>,
    pub swap_used: Vec<Option<u64>>,
    /// 物理网卡合计（不含 loopback 与虚拟接口）。
    pub net_rx_bps: Vec<u64>,
    pub net_tx_bps: Vec<u64>,
    /// 物理磁盘合计（不含虚拟块设备）。
    pub disk_read_bps: Vec<u64>,
    pub disk_write_bps: Vec<u64>,
    /// 所有 GPU 的平均占用率；无 GPU 时为 null。
    pub gpu: Vec<Option<f32>>,
}

// ---------------------------------------------------------------------------
// 公开裁剪：去掉仅管理员可见的字段
// ---------------------------------------------------------------------------

/// 公开视图脱敏接口：清除仅管理员可见的字段。
pub trait Redact {
    fn redact(&mut self);
}

impl Redact for SystemInfo {
    fn redact(&mut self) {
        self.kernel_version.clear();
    }
}

impl Redact for AgentSummary {
    fn redact(&mut self) {
        self.ip = None;
    }
}

impl Redact for Overview {
    fn redact(&mut self) {
        self.agents.iter_mut().for_each(Redact::redact);
    }
}

impl Redact for AgentDetail {
    fn redact(&mut self) {
        self.summary.redact();
        self.system.redact();
        self.agent_version = None;
        self.ips.clear();
        self.remote_addr = None;
        self.report = None;
    }
}

impl Redact for Health {
    fn redact(&mut self) {
        self.version = None;
        self.uptime_s = None;
        self.agents = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::GpuVendor;

    #[test]
    fn agent_detail_round_trips_without_key_collision() {
        let detail = AgentDetail {
            summary: AgentSummary {
                id: "a1".into(),
                name: "web-01".into(),
                hostname: "h1".into(),
                os: "Ubuntu 24.04".into(),
                ip: Some("10.0.0.1".into()),
                tags: vec!["prod".into()],
                gpu_names: vec!["NVIDIA L40S".into()],
                status: AgentStatus::Online,
                registered_ms: 1000,
                last_seen_ms: 2000,
                latest: None,
                spark: Spark::default(),
            },
            system: SystemInfo {
                hostname: "h1".into(),
                os_name: "Ubuntu".into(),
                kernel_version: "6.8.0".into(),
                arch: "x86_64".into(),
                boot_time_s: 1_700_000_000,
                ..Default::default()
            },
            gpus: vec![GpuMetrics {
                name: "NVIDIA L40S".into(),
                vendor: GpuVendor::Nvidia,
                utilization: Some(88.0),
                ..Default::default()
            }],
            disks: vec![],
            agent_version: Some("0.1.0".into()),
            ips: vec!["10.0.0.1".into()],
            remote_addr: Some("10.0.0.1".into()),
            report: Some(Report::default()),
        };

        let json = serde_json::to_string(&detail).unwrap();
        let decoded: AgentDetail = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, detail);

        let mut redacted = decoded;
        redacted.redact();
        assert!(redacted.summary.ip.is_none());
        assert!(redacted.system.kernel_version.is_empty());
        assert!(redacted.agent_version.is_none());
        assert!(redacted.ips.is_empty());
        assert!(redacted.remote_addr.is_none());
        assert!(redacted.report.is_none());
    }

    #[test]
    fn thresholds_evaluate_status() {
        let t = Thresholds::default();
        let m = |cpu, memory, disk| SummaryMetrics {
            cpu,
            memory,
            disk,
            ..Default::default()
        };
        assert_eq!(
            t.evaluate(&m(Some(50.0), Some(60.0), Some(70.0))),
            AgentStatus::Online
        );
        assert_eq!(
            t.evaluate(&m(Some(75.0), Some(60.0), Some(70.0))),
            AgentStatus::Warning
        );
        assert_eq!(
            t.evaluate(&m(Some(10.0), Some(60.0), Some(95.0))),
            AgentStatus::Critical
        );
    }
}
