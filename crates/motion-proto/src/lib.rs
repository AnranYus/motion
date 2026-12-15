//! motion agent ↔ server 的线协议（API v1）。
//!
//! 只包含数据结构与口径计算，不依赖采集库与平台代码；agent 与 server 共用。
//! 接口语义与交互流程见仓库根目录 `docs/api.md`。
//!
//! 模块划分：
//! - [`ingest`]：agent → server 的注册与上报请求/响应。
//! - [`metrics`]：系统、硬件、资源指标模型与主机级汇总口径（[`Totals`]）。
//! - [`query`]：前端查询、SSE 事件、认证会话与公开裁剪（`redact()`）。
//! - [`error`]：统一错误响应体与错误码常量。
//!
//! 约定：
//! - 编码为 JSON；agent 上报可使用 `Content-Encoding: gzip`。
//! - Unix 毫秒时间字段以 `_ms` 结尾；秒级时间/时长字段以 `_s` 结尾。
//! - 速率一律为 bytes/s，百分比为 0–100（单进程 CPU 可超过 100，与 top 一致）。
//! - 可选数据用 `Option` / 空数组表示，序列化时省略以减小体积。

pub mod error;
pub mod ingest;
pub mod metrics;
pub mod query;

pub use error::{ErrorBody, ErrorDetail, error_code};
pub use ingest::{AgentConfig, Hello, HelloAck, Report, ReportAck, VersionedConfig};
pub use metrics::{
    CpuInfo, CpuMetrics, DiskMetrics, GpuMetrics, GpuVendor, MemoryMetrics, NetworkMetrics,
    ProcessMetrics, ProcessState, SystemInfo, Totals,
};
pub use query::{
    AgentDetail, AgentStatus, AgentSummary, Health, Level, MetricSeries, Overview, ProcessList,
    Redact, Removed, Session, Spark, SummaryMetrics, Thresholds, Wall, WallRow,
};

pub const API_VERSION: u32 = 1;
pub const API_PREFIX: &str = "/api/v1";
/// 物理网卡未上报链路速率时，用于归一化网络压力的默认参考带宽（Mbps）。
pub const DEFAULT_NET_SPEED_MBPS: u32 = 1_000;

/// agent 标识：1–64 个字符，仅允许 `[A-Za-z0-9._-]`。由 agent 首次启动时生成并持久化。
pub type AgentId = String;

pub fn is_valid_agent_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}

pub fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_id_validation() {
        assert!(is_valid_agent_id("host-01.prod_a"));
        assert!(!is_valid_agent_id(""));
        assert!(!is_valid_agent_id("a/b"));
        assert!(!is_valid_agent_id(&"x".repeat(65)));
    }
}
