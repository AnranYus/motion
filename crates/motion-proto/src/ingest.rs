//! 上报接口（agent → server）。

use serde::{Deserialize, Serialize};

use crate::metrics::{
    CpuMetrics, DiskMetrics, GpuMetrics, MemoryMetrics, NetworkMetrics, ProcessMetrics, SystemInfo,
    Totals, pct,
};

/// `PUT /api/v1/agents/{id}`：注册/重新注册。agent 启动时、或上报收到 `unknown_agent` 时调用。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub agent_version: String,
    /// 显示名称（agent `--name`），缺省时使用主机名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 标签（agent `--tags`），用于前端筛选与搜索。server 最多保留 8 个，每个最长 32 字符。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 本机网卡地址（不含 loopback、链路本地与虚拟网卡），IPv4 在前。
    /// 地址变化时 agent 会重新发送 Hello。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ips: Vec<String>,
    pub system: SystemInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAck {
    pub server_time_ms: u64,
    pub config: VersionedConfig,
}

/// server 下发给 agent 的采集策略，由 server 启动参数统一配置（默认每 5 秒上报一次、不采集进程）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfig {
    /// 上报间隔。
    pub report_interval_ms: u32,
    /// 进程列表采集间隔，0 表示不采集。
    pub process_interval_ms: u32,
    /// 只上报资源占用最高的前 N 个进程，0 表示全部。
    pub process_limit: u32,
}

impl AgentConfig {
    /// 确定性配置指纹（FNV-1a，截断到 53 位非零整数以兼容 JS 精确表示）。
    /// 跨 Rust 版本与平台稳定；0 保留给未同步配置的客户端。
    pub fn version(&self) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0100_0000_01b3;
        const MAX_SAFE_INT: u64 = (1u64 << 53) - 1;

        let mut h = FNV_OFFSET;
        for field in [
            self.report_interval_ms,
            self.process_interval_ms,
            self.process_limit,
        ] {
            for b in field.to_le_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(FNV_PRIME);
            }
        }
        (h & MAX_SAFE_INT).max(1)
    }

    pub fn versioned(&self) -> VersionedConfig {
        VersionedConfig {
            version: self.version(),
            config: *self,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionedConfig {
    pub version: u64,
    #[serde(flatten)]
    pub config: AgentConfig,
}

/// `POST /api/v1/agents/{id}/reports`：一次周期上报。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// 在 agent 进程生命周期内单调递增。server 收到 Hello 时重置去重状态；
    /// 之后不大于上次已接收值的序号会被忽略，因此可以安全重试。
    pub seq: u64,
    pub timestamp_ms: u64,
    /// agent 当前生效的配置版本；与 server 不一致时，响应中会带上新配置。
    pub config_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<CpuMetrics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryMetrics>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disks: Vec<DiskMetrics>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub networks: Vec<NetworkMetrics>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpus: Vec<GpuMetrics>,
    /// 仅在本轮采集了进程时出现；server 保留最近一次的进程列表。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<Vec<ProcessMetrics>>,
}

impl Report {
    pub fn totals(&self) -> Totals {
        let nets = self
            .networks
            .iter()
            .filter(|n| !n.is_loopback && !n.is_virtual);
        let disks: Vec<&DiskMetrics> = self
            .disks
            .iter()
            .filter(|d| !d.is_virtual && d.total > 0)
            .collect();
        let (gpu_sum, gpu_n) = self
            .gpus
            .iter()
            .filter_map(|g| g.utilization.or(g.suspended.then_some(0.0)))
            .fold((0.0f32, 0u32), |(s, n), u| (s + u, n + 1));
        Totals {
            cpu: self.cpu.as_ref().map(|c| c.usage),
            memory: self.memory.and_then(|m| pct(m.used, m.total)),
            disk: disks
                .iter()
                .filter_map(|d| pct(d.used, d.total))
                .reduce(f32::max),
            disk_used: (!disks.is_empty()).then(|| disks.iter().map(|d| d.used).sum()),
            disk_total: (!disks.is_empty()).then(|| disks.iter().map(|d| d.total).sum()),
            gpu: (gpu_n > 0).then(|| gpu_sum / gpu_n as f32),
            rx_bps: nets.clone().map(|n| n.rx_bps).sum(),
            tx_bps: nets.map(|n| n.tx_bps).sum(),
            disk_read_bps: disks.iter().map(|d| d.read_bps).sum(),
            disk_write_bps: disks.iter().map(|d| d.write_bps).sum(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportAck {
    /// 仅当配置变化时出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<VersionedConfig>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_omits_empty_fields() {
        let r = Report {
            seq: 1,
            timestamp_ms: 2,
            config_version: 3,
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"seq":1,"timestamp_ms":2,"config_version":3}"#
        );
    }

    #[test]
    fn config_version_is_deterministic_and_js_safe() {
        let a = AgentConfig {
            report_interval_ms: 5_000,
            process_interval_ms: 0,
            process_limit: 0,
        };
        let b = AgentConfig {
            report_interval_ms: 2_000,
            process_interval_ms: 0,
            process_limit: 0,
        };
        assert_eq!(a.version(), a.version());
        assert_ne!(a.version(), b.version());
        assert!(a.version() > 0 && a.version() < (1u64 << 53));
    }

    #[test]
    fn totals_use_physical_devices_and_fullest_disk() {
        let r = Report {
            cpu: Some(CpuMetrics {
                usage: 30.0,
                ..Default::default()
            }),
            memory: Some(MemoryMetrics {
                total: 100,
                used: 60,
                ..Default::default()
            }),
            disks: vec![
                DiskMetrics {
                    name: "sda".into(),
                    total: 1000,
                    used: 900,
                    read_bps: 5,
                    ..Default::default()
                },
                DiskMetrics {
                    name: "sdb".into(),
                    total: 3000,
                    used: 300,
                    read_bps: 7,
                    ..Default::default()
                },
                DiskMetrics {
                    name: "dm-0".into(),
                    is_virtual: true,
                    total: 500,
                    used: 500,
                    read_bps: 99,
                    ..Default::default()
                },
            ],
            networks: vec![
                NetworkMetrics {
                    name: "eth0".into(),
                    rx_bps: 10,
                    tx_bps: 1,
                    ..Default::default()
                },
                NetworkMetrics {
                    name: "lo".into(),
                    is_loopback: true,
                    rx_bps: 99,
                    tx_bps: 99,
                    ..Default::default()
                },
                NetworkMetrics {
                    name: "docker0".into(),
                    is_virtual: true,
                    rx_bps: 99,
                    tx_bps: 99,
                    ..Default::default()
                },
            ],
            gpus: vec![
                GpuMetrics {
                    utilization: Some(80.0),
                    ..Default::default()
                },
                GpuMetrics {
                    suspended: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let t = r.totals();
        assert_eq!(t.disk, Some(90.0));
        assert_eq!((t.disk_used, t.disk_total), (Some(1200), Some(4000)));
        assert_eq!((t.rx_bps, t.tx_bps, t.disk_read_bps), (10, 1, 12));
        assert_eq!(t.gpu, Some(40.0));
        assert_eq!(t.pressure(), Some(60.0));
    }
}
