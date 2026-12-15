//! 静态系统信息，仅在打开设备时读取一次。

use std::collections::HashSet;

use super::util::*;
use crate::model::{CpuInfo, System};

pub fn collect() -> System {
    let mut sys = System {
        arch: std::env::consts::ARCH,
        hostname: read_string("/proc/sys/kernel/hostname").unwrap_or_default(),
        kernel_version: read_string("/proc/sys/kernel/osrelease").unwrap_or_default(),
        page_size: sysconf(libc::_SC_PAGESIZE).unwrap_or(4096),
        os_name: "Linux".to_owned(),
        ..Default::default()
    };

    if let Ok(os) = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
    {
        for (k, v) in kv_lines(&os) {
            match k {
                "NAME" => sys.os_name = v.to_owned(),
                "VERSION_ID" => sys.os_version = v.to_owned(),
                "BUILD_ID" if sys.os_version.is_empty() => sys.os_version = v.to_owned(),
                _ => {}
            }
        }
    } else if let Ok(v) = std::fs::read_to_string("/etc.defaults/VERSION")
        .or_else(|_| std::fs::read_to_string("/etc/VERSION"))
        && let Some((name, version)) = parse_dsm_version(&v)
    {
        // 群晖 DSM 没有 os-release，版本写在 /etc.defaults/VERSION。
        sys.os_name = name;
        sys.os_version = version;
    }

    if let Ok(stat) = std::fs::read("/proc/stat")
        && let Some(v) = lines(&stat).find_map(|l| l.strip_prefix(b"btime "))
    {
        sys.boot_time_s = parse_u64(v);
    }

    if let Ok(mem) = std::fs::read("/proc/meminfo")
        && let Some(v) = lines(&mem).find_map(|l| l.strip_prefix(b"MemTotal:"))
    {
        sys.memory_total = parse_u64(v.trim_ascii_start()) * 1024;
    }

    sys.cpu = cpu_info();
    sys
}

fn cpu_info() -> CpuInfo {
    let mut info = CpuInfo::default();
    let text = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let mut cores = HashSet::new();
    let mut packages = HashSet::new();
    let mut physical_id = "0";

    for line in text.lines() {
        if line.trim().is_empty() {
            physical_id = "0";
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "processor" => info.logical_cores += 1,
            "vendor_id" | "CPU implementer" if info.vendor.is_empty() => info.vendor = v.to_owned(),
            "model name" | "Hardware" | "Model" if info.brand.is_empty() => {
                info.brand = v.to_owned()
            }
            "physical id" => {
                physical_id = v;
                packages.insert(v);
            }
            "core id" => {
                cores.insert((physical_id, v));
            }
            _ => {}
        }
    }

    if info.logical_cores == 0 {
        info.logical_cores = sysconf(libc::_SC_NPROCESSORS_CONF).unwrap_or(1) as u32;
    }
    // ARM 等平台 cpuinfo 不含拓扑信息时退化为逻辑核数。
    info.physical_cores = if cores.is_empty() {
        info.logical_cores
    } else {
        cores.len() as u32
    };
    info.packages = packages.len().max(1) as u32;
    info
}

/// 解析 `key="value"` / `key='value'` 格式行（用于 os-release 与 DSM VERSION）。
fn kv_lines(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|line| {
        let (k, v) = line.split_once('=')?;
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(v);
        Some((k.trim(), v))
    })
}

/// 群晖 DSM 的版本文件（`key="value"` 每行一项）→ ("Synology DSM", "7.3.2-86009")。
fn parse_dsm_version(text: &str) -> Option<(String, String)> {
    let mut product = None;
    let mut build = None;
    for (k, v) in kv_lines(text) {
        match k {
            "productversion" => product = Some(v),
            "buildnumber" => build = Some(v),
            _ => {}
        }
    }
    let product = product.filter(|p| !p.is_empty())?;
    let version = match build.filter(|b| !b.is_empty()) {
        Some(b) => format!("{product}-{b}"),
        None => product.to_owned(),
    };
    Some(("Synology DSM".to_owned(), version))
}

#[cfg(test)]
mod tests {
    use super::parse_dsm_version;

    #[test]
    fn dsm_version() {
        let text = "majorversion=\"7\"\nminorversion=\"3\"\nproductversion=\"7.3.2\"\nbuildnumber=\"86009\"\nunique=\"synology_epyc7002_sa6400\"\n";
        assert_eq!(
            parse_dsm_version(text),
            Some(("Synology DSM".into(), "7.3.2-86009".into()))
        );
        assert_eq!(
            parse_dsm_version("productversion=\"7.2\"\n"),
            Some(("Synology DSM".into(), "7.2".into()))
        );
        assert_eq!(parse_dsm_version("unrelated=1\n"), None);
    }
}
