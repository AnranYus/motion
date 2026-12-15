//! 系统静态信息与各类资源指标模型。

use serde::{Deserialize, Serialize};

use crate::is_false;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemInfo {
    pub hostname: String,
    pub os_name: String,
    #[serde(default)]
    pub os_version: String,
    /// 仅管理员可见（可据此判断已知漏洞）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kernel_version: String,
    pub arch: String,
    /// 开机时刻（Unix 秒）。
    #[serde(default)]
    pub boot_time_s: u64,
    pub cpu: CpuInfo,
    pub memory_total: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuInfo {
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub brand: String,
    pub logical_cores: u32,
    pub physical_cores: u32,
    #[serde(default = "one")]
    pub packages: u32,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuMetrics {
    /// 总占用率。
    pub usage: f32,
    /// 每个逻辑核的占用率。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cores: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frequency_mhz: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_average: Option<[f32; 3]>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryMetrics {
    pub total: u64,
    pub used: u64,
    pub available: u64,
    #[serde(default)]
    pub cached: u64,
    #[serde(default)]
    pub swap_total: u64,
    #[serde(default)]
    pub swap_used: u64,
}

/// 一块硬盘（整盘）：容量、已用空间与 I/O。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskMetrics {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// 虚拟设备（dm/md/zram 等）；它的已用空间同时计入底层物理盘，主机合计时排除。
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_virtual: bool,
    /// 设备容量。
    pub total: u64,
    /// 盘上已挂载文件系统占用的空间；未挂载的分区计为未使用。
    pub used: u64,
    pub read_bps: u64,
    pub write_bps: u64,
    pub busy_percent: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkMetrics {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_loopback: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_virtual: bool,
    /// 网卡物理链路速率（Mbps），虚拟网卡或驱动未暴露时省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mbps: Option<u32>,
    pub rx_bps: u64,
    pub tx_bps: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuVendor {
    Amd,
    Nvidia,
    Intel,
    Apple,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuMetrics {
    pub name: String,
    #[serde(default)]
    pub vendor: GpuVendor,
    /// 处于 runtime suspend，此时其余指标缺省。
    #[serde(default, skip_serializing_if = "is_false")]
    pub suspended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_mw: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    Running,
    Sleeping,
    DiskSleep,
    Stopped,
    Zombie,
    Idle,
    Dead,
    #[default]
    #[serde(other)]
    Unknown,
}

/// 进程按 `ppid` 即可在前端还原进程树。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProcessMetrics {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmdline: Option<String>,
    #[serde(default)]
    pub state: ProcessState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    pub threads: u32,
    pub cpu_percent: f32,
    pub memory_rss: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_read_bps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_write_bps: Option<u64>,
}

/// 由一次上报计算的主机级合计。server 的卡片、状态、历史与压力墙都使用这套口径。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
    pub cpu: Option<f32>,
    pub memory: Option<f32>,
    /// 最满的物理硬盘占用率。
    pub disk: Option<f32>,
    pub disk_used: Option<u64>,
    pub disk_total: Option<u64>,
    /// 最繁忙的物理硬盘 I/O 利用率（0–100）。
    pub disk_io: Option<f32>,
    /// 最繁忙的物理网卡带宽利用率（0–100）。
    pub network: Option<f32>,
    pub gpu: Option<f32>,
    /// 物理网卡合计（不含 loopback 与虚拟接口）。
    pub rx_bps: u64,
    pub tx_bps: u64,
    /// 物理硬盘合计。
    pub disk_read_bps: u64,
    pub disk_write_bps: u64,
}

impl Totals {
    /// 综合压力（0–100）：`0.5 × 加权均值 + 0.5 × 单项最高值`。
    ///
    /// 权重：CPU 35%、内存 25%、磁盘 I/O 20%、网络 20%；缺失维度按剩余权重重归一化。
    /// 既避免常驻内存占用锁死压力墙，也让任意单维打满清晰凸显。
    pub fn pressure(&self) -> Option<f32> {
        let mut w_sum = 0.0f32;
        let mut v_sum = 0.0f32;
        let mut peak = 0.0f32;
        for (val, w) in [
            (self.cpu, 0.35),
            (self.memory, 0.25),
            (self.disk_io, 0.20),
            (self.network, 0.20),
        ] {
            if let Some(v) = val.filter(|v| v.is_finite()) {
                let v = v.clamp(0.0, 100.0);
                w_sum += w;
                v_sum += v * w;
                peak = peak.max(v);
            }
        }
        (w_sum > 0.0).then(|| (0.5 * (v_sum / w_sum) + 0.5 * peak).clamp(0.0, 100.0))
    }
}

pub(crate) fn pct(used: u64, total: u64) -> Option<f32> {
    (total > 0).then(|| ((used as f64 / total as f64) * 100.0).min(100.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_enum_values_are_tolerated() {
        let g: GpuMetrics = serde_json::from_str(r#"{"name":"x","vendor":"qualcomm"}"#).unwrap();
        assert_eq!(g.vendor, GpuVendor::Unknown);
    }
}
