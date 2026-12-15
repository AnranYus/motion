//! 上报接口（agent → server）。

use serde::{Deserialize, Serialize};

use crate::DEFAULT_NET_SPEED_MBPS;
use crate::metrics::{
    CpuMetrics, DiskMetrics, GpuMetrics, MemoryMetrics, NetworkMetrics, ProcessMetrics, SystemInfo,
    Totals, pct,
};
use crate::query::SummaryMetrics;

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
    pub const DEFAULT: Self = Self {
        report_interval_ms: 5_000,
        process_interval_ms: 0,
        process_limit: 0,
    };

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

impl Default for AgentConfig {
    fn default() -> Self {
        Self::DEFAULT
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
    /// 使用默认网络参考带宽（[`DEFAULT_NET_SPEED_MBPS`]）计算主机级合计。
    pub fn totals(&self) -> Totals {
        self.totals_with_net_speed(DEFAULT_NET_SPEED_MBPS)
    }

    /// 计算主机级合计。`fallback_net_mbps` 为网卡未上报物理速率时的参考带宽（Mbps），0 表示跳过未知速率网卡。
    pub fn totals_with_net_speed(&self, fallback_net_mbps: u32) -> Totals {
        let mut rx_bps = 0u64;
        let mut tx_bps = 0u64;
        let mut network: Option<f32> = None;
        for n in self
            .networks
            .iter()
            .filter(|n| !n.is_loopback && !n.is_virtual)
        {
            rx_bps = rx_bps.saturating_add(n.rx_bps);
            tx_bps = tx_bps.saturating_add(n.tx_bps);
            let mbps = n.speed_mbps.filter(|&s| s > 0).unwrap_or(fallback_net_mbps);
            if mbps > 0 {
                // 全双工链路：取收发中较高一侧相对链路带宽（1 Mbps = 125_000 B/s）的占比。
                let cap_bps = mbps as f64 * 125_000.0;
                let util =
                    ((n.rx_bps.max(n.tx_bps) as f64 / cap_bps) * 100.0).clamp(0.0, 100.0) as f32;
                network = Some(network.map_or(util, |cur| cur.max(util)));
            }
        }

        let mut disk: Option<f32> = None;
        let mut disk_used = 0u64;
        let mut disk_total = 0u64;
        let mut has_disk_cap = false;
        let mut disk_io: Option<f32> = None;
        let mut disk_read_bps = 0u64;
        let mut disk_write_bps = 0u64;
        for d in self.disks.iter().filter(|d| !d.is_virtual) {
            if d.total > 0 {
                has_disk_cap = true;
                disk_used = disk_used.saturating_add(d.used);
                disk_total = disk_total.saturating_add(d.total);
                if let Some(p) = pct(d.used, d.total) {
                    disk = Some(disk.map_or(p, |cur| cur.max(p)));
                }
            }
            if d.busy_percent.is_finite() {
                let busy = d.busy_percent.clamp(0.0, 100.0);
                disk_io = Some(disk_io.map_or(busy, |cur| cur.max(busy)));
            }
            disk_read_bps = disk_read_bps.saturating_add(d.read_bps);
            disk_write_bps = disk_write_bps.saturating_add(d.write_bps);
        }

        let (gpu_sum, gpu_n) = self
            .gpus
            .iter()
            .filter_map(|g| g.utilization.or(g.suspended.then_some(0.0)))
            .fold((0.0f32, 0u32), |(s, n), u| (s + u, n + 1));

        Totals {
            cpu: self.cpu.as_ref().map(|c| c.usage),
            memory: self.memory.and_then(|m| pct(m.used, m.total)),
            disk,
            disk_used: has_disk_cap.then_some(disk_used),
            disk_total: has_disk_cap.then_some(disk_total),
            disk_io,
            network,
            gpu: (gpu_n > 0).then(|| gpu_sum / gpu_n as f32),
            rx_bps,
            tx_bps,
            disk_read_bps,
            disk_write_bps,
        }
    }

    /// 一次性计算主机合计与卡片摘要，避免调用方手工配对 `(Report, Totals)`。
    pub fn summarize_with_net_speed(&self, fallback_net_mbps: u32) -> (Totals, SummaryMetrics) {
        let totals = self.totals_with_net_speed(fallback_net_mbps);
        let summary = SummaryMetrics::from_report(self, &totals);
        (totals, summary)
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
        assert_eq!(t.disk_io, Some(0.0));
        // cpu=30(w0.35), mem=60(w0.25), io=0(w0.20), net≈0(w0.20)
        // wavg = 25.5, peak = 60.0 -> 0.5*25.5 + 0.5*60 = 42.75
        assert!((t.pressure().unwrap() - 42.75).abs() < 0.01);
    }

    #[test]
    fn pressure_combines_four_dimensions_and_respects_nic_speed() {
        // 1. 仅内存 60%、其余低载：不再锁死在 60%
        let idle_mem = Totals {
            cpu: Some(5.0),
            memory: Some(60.0),
            disk_io: Some(1.0),
            network: Some(1.0),
            ..Default::default()
        };
        assert!((idle_mem.pressure().unwrap() - 38.575).abs() < 0.05);

        // 2. 磁盘 I/O 打满 100% 时明显拉高压力
        let io_hot = Totals {
            cpu: Some(15.0),
            memory: Some(50.0),
            disk_io: Some(100.0),
            network: Some(2.0),
            ..Default::default()
        };
        assert!((io_hot.pressure().unwrap() - 69.075).abs() < 0.05);

        // 3. 四项均为 x 时恒等于 x；缺省维度自动重归一化
        let same = Totals {
            cpu: Some(50.0),
            memory: Some(50.0),
            disk_io: Some(50.0),
            network: Some(50.0),
            ..Default::default()
        };
        assert!((same.pressure().unwrap() - 50.0).abs() < 0.01);
        let only_cpu = Totals {
            cpu: Some(80.0),
            ..Default::default()
        };
        assert!((only_cpu.pressure().unwrap() - 80.0).abs() < 0.01);
        assert_eq!(Totals::default().pressure(), None);

        // 4. 网卡物理速率 vs 兜底参考带宽
        let r = Report {
            networks: vec![
                NetworkMetrics {
                    name: "eth0".into(),
                    speed_mbps: Some(100), // 100 Mbps = 12_500_000 B/s
                    rx_bps: 10_000_000,    // 80%
                    tx_bps: 1_000_000,
                    ..Default::default()
                },
                NetworkMetrics {
                    name: "eth1".into(),
                    speed_mbps: None,
                    rx_bps: 62_500_000, // 50% of 1000 Mbps fallback
                    tx_bps: 0,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!((r.totals_with_net_speed(1000).network.unwrap() - 80.0).abs() < 0.01);
        // fallback = 0 时仅统计已知速率网卡
        assert!((r.totals_with_net_speed(0).network.unwrap() - 80.0).abs() < 0.01);
        // 仅未知速率网卡且 fallback = 0 -> network 为 None
        let r_unknown = Report {
            networks: vec![NetworkMetrics {
                name: "eth1".into(),
                speed_mbps: None,
                rx_bps: 62_500_000,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(r_unknown.totals_with_net_speed(0).network, None);
        assert!((r_unknown.totals_with_net_speed(1000).network.unwrap() - 50.0).abs() < 0.01);
    }

    #[test]
    fn totals_saturates_extreme_u64_without_panic() {
        let r = Report {
            disks: vec![
                DiskMetrics {
                    name: "sda".into(),
                    total: u64::MAX,
                    used: u64::MAX,
                    read_bps: u64::MAX,
                    write_bps: u64::MAX,
                    busy_percent: 50.0,
                    ..Default::default()
                },
                DiskMetrics {
                    name: "sdb".into(),
                    total: u64::MAX,
                    used: u64::MAX,
                    read_bps: u64::MAX,
                    write_bps: u64::MAX,
                    busy_percent: 80.0,
                    ..Default::default()
                },
            ],
            networks: vec![
                NetworkMetrics {
                    name: "eth0".into(),
                    rx_bps: u64::MAX,
                    tx_bps: u64::MAX,
                    ..Default::default()
                },
                NetworkMetrics {
                    name: "eth1".into(),
                    rx_bps: u64::MAX,
                    tx_bps: u64::MAX,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let t = r.totals();
        assert_eq!(t.disk_total, Some(u64::MAX));
        assert_eq!(t.disk_read_bps, u64::MAX);
        assert_eq!(t.rx_bps, u64::MAX);
        assert_eq!(t.disk_io, Some(80.0));
    }
}
