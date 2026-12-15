//! motion 采集结果 → motion-proto 上报结构。
//!
//! 浮点值保留 1 位小数：`12.3` 比 `12.345678` 少一半字节，而监控场景不需要更高精度。

use motion::{Device, InterfaceAddr, Monitor};
use motion_proto::{self as proto, round1};

fn bps(x: Option<f64>) -> u64 {
    x.map_or(0, |v| v.round() as u64)
}

pub fn system_info(s: &motion::System) -> proto::SystemInfo {
    proto::SystemInfo {
        hostname: s.hostname.clone(),
        os_name: s.os_name.clone(),
        os_version: s.os_version.clone(),
        kernel_version: s.kernel_version.clone(),
        arch: s.arch.to_owned(),
        boot_time_s: s.boot_time_s,
        cpu: proto::CpuInfo {
            vendor: s.cpu.vendor.clone(),
            brand: s.cpu.brand.clone(),
            logical_cores: s.cpu.logical_cores,
            physical_cores: s.cpu.physical_cores,
            packages: s.cpu.packages,
        },
        memory_total: s.memory_total,
    }
}

/// 用 Monitor 当前的采样构造一次上报。`processes` 为 `None` 时不附带进程列表。
pub fn report<D: Device>(m: &Monitor<D>, processes: Option<u32>) -> proto::Report {
    let cpu = m.cpu_usage().map(|usage| {
        let sample = m.cpu();
        proto::CpuMetrics {
            usage: round1(usage),
            cores: m.core_usage().map(round1).collect(),
            frequency_mhz: sample.map(|c| c.frequency_mhz.clone()).unwrap_or_default(),
            temperature: sample.and_then(|c| c.temperature).map(round1),
            load_average: sample
                .and_then(|c| c.load_average)
                .map(|l| l.map(|v| (v * 100.0).round() / 100.0)),
        }
    });

    let memory = m.memory().map(|mem| proto::MemoryMetrics {
        total: mem.total,
        used: mem.used(),
        available: mem.available,
        cached: mem.cached,
        swap_total: mem.swap_total,
        swap_used: mem.swap_used(),
    });

    let disks = m
        .disks()
        .map(|d| proto::DiskMetrics {
            name: d.sample.name.clone(),
            model: d.sample.model.clone(),
            is_virtual: d.sample.is_virtual,
            total: d.sample.total,
            used: d.sample.used,
            read_bps: bps(d.read_rate),
            write_bps: bps(d.write_rate),
            busy_percent: round1(d.busy_percent.unwrap_or(0.0)),
        })
        .collect();

    let networks = m
        .networks()
        .map(|n| proto::NetworkMetrics {
            name: n.sample.name.clone(),
            is_loopback: n.sample.is_loopback,
            is_virtual: n.sample.is_virtual,
            speed_mbps: n.sample.speed_mbps,
            rx_bps: bps(n.rx_rate),
            tx_bps: bps(n.tx_rate),
        })
        .collect();

    let gpus = m
        .gpus()
        .iter()
        .map(|g| proto::GpuMetrics {
            name: g.name.clone(),
            vendor: match g.vendor {
                motion::GpuVendor::Amd => proto::GpuVendor::Amd,
                motion::GpuVendor::Nvidia => proto::GpuVendor::Nvidia,
                motion::GpuVendor::Intel => proto::GpuVendor::Intel,
                motion::GpuVendor::Apple => proto::GpuVendor::Apple,
                motion::GpuVendor::Unknown => proto::GpuVendor::Unknown,
            },
            suspended: g.suspended,
            utilization: g.utilization.map(round1),
            memory_used: g.memory_used,
            memory_total: g.memory_total,
            temperature: g.temperature.map(round1),
            power_mw: g.power_mw,
        })
        .collect();

    proto::Report {
        cpu,
        memory,
        disks,
        networks,
        gpus,
        processes: processes.map(|limit| process_list(m, limit)),
        ..Default::default()
    }
}

fn process_list<D: Device>(m: &Monitor<D>, limit: u32) -> Vec<proto::ProcessMetrics> {
    let mut views: Vec<_> = m.processes().collect();
    if limit > 0 && views.len() > limit as usize {
        // 只保留资源占用最高的进程：先按 CPU，再按内存。
        views.sort_unstable_by(|a, b| {
            b.cpu_percent
                .unwrap_or(0.0)
                .total_cmp(&a.cpu_percent.unwrap_or(0.0))
                .then(b.sample.memory_rss.cmp(&a.sample.memory_rss))
        });
        views.truncate(limit as usize);
        views.sort_unstable_by_key(|v| v.sample.pid);
    }
    views
        .into_iter()
        .map(|v| {
            let p = v.sample;
            proto::ProcessMetrics {
                pid: p.pid,
                ppid: p.ppid,
                name: p.name.clone(),
                cmdline: (!p.cmdline.is_empty()).then(|| p.cmdline.clone()),
                state: match p.state {
                    motion::ProcessState::Running => proto::ProcessState::Running,
                    motion::ProcessState::Sleeping => proto::ProcessState::Sleeping,
                    motion::ProcessState::DiskSleep => proto::ProcessState::DiskSleep,
                    motion::ProcessState::Stopped => proto::ProcessState::Stopped,
                    motion::ProcessState::Zombie => proto::ProcessState::Zombie,
                    motion::ProcessState::Idle => proto::ProcessState::Idle,
                    motion::ProcessState::Dead => proto::ProcessState::Dead,
                    motion::ProcessState::Unknown => proto::ProcessState::Unknown,
                },
                uid: p.uid,
                threads: p.threads,
                cpu_percent: round1(v.cpu_percent.unwrap_or(0.0)),
                memory_rss: p.memory_rss,
                io_read_bps: v.io_read_rate.map(|r| r.round() as u64),
                io_write_bps: v.io_write_rate.map(|r| r.round() as u64),
            }
        })
        .collect()
}

/// 上报给 server 的本机地址：排除 loopback、链路本地、未指定地址与虚拟网卡（docker0、veth 等），
/// IPv4 在前，同族内保持网卡顺序并保序去重。
pub fn local_ips<D: Device>(m: &Monitor<D>) -> Vec<String> {
    let virtual_ifaces: Vec<&str> = m
        .networks()
        .filter(|n| n.sample.is_virtual || n.sample.is_loopback)
        .map(|n| n.sample.name.as_str())
        .collect();
    filter_local_ips(&m.interface_addresses(), &virtual_ifaces)
}

fn filter_local_ips(addrs: &[InterfaceAddr], virtual_ifaces: &[&str]) -> Vec<String> {
    let mut filtered: Vec<std::net::IpAddr> = Vec::new();
    for a in addrs {
        // Linux 别名接口（如 docker0:1）按主接口名匹配。
        let base_iface = a.interface.split(':').next().unwrap_or(&a.interface);
        if virtual_ifaces.contains(&base_iface) {
            continue;
        }
        let ip = a.addr;
        let ok = !ip.is_loopback()
            && !ip.is_unspecified()
            && match ip {
                std::net::IpAddr::V4(v4) => !v4.is_link_local(),
                std::net::IpAddr::V6(v6) => !v6.is_unicast_link_local(),
            };
        if ok && !filtered.contains(&ip) {
            filtered.push(ip);
        }
    }
    filtered.sort_by_key(|ip| ip.is_ipv6());
    filtered.into_iter().map(|ip| ip.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_local_ips_dedups_non_adjacent_and_filters_alias_virtual() {
        let mk = |iface: &str, ip: &str| InterfaceAddr {
            interface: iface.into(),
            addr: ip.parse().unwrap(),
        };
        let addrs = [
            mk("lo", "127.0.0.1"),
            mk("docker0:1", "172.17.0.1"),
            mk("eth0", "2001:db8::1"),
            mk("eth0", "10.0.0.1"),
            mk("eth1", "10.0.0.2"),
            mk("eth2", "10.0.0.1"), // 非相邻重复
            mk("eth0", "fe80::1"),
            mk("eth0", "169.254.1.1"),
        ];
        assert_eq!(
            filter_local_ips(&addrs, &["lo", "docker0"]),
            ["10.0.0.1", "10.0.0.2", "2001:db8::1"]
        );
    }
}
