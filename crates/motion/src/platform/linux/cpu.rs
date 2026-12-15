use std::fs;
use std::io;

use super::util::*;
use crate::device::CpuProbe;
use crate::error::Result;
use crate::model::{CpuSample, CpuTimes};

pub struct LinuxCpu {
    stat: ProcFile,
    loadavg: Option<ProcFile>,
    freq: Vec<Option<SysfsAttr>>,
    temperature: Option<SysfsAttr>,
}

impl LinuxCpu {
    pub fn open() -> io::Result<Self> {
        // 按已配置 CPU 槽位数打开频率文件，避免某核离线时与 /proc/stat 的 cpuN 编号错位。
        let slots = sysconf(libc::_SC_NPROCESSORS_CONF).unwrap_or(1) as u32;
        let freq: Vec<_> = (0..slots)
            .map(|i| {
                SysfsAttr::open(format!(
                    "/sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq"
                ))
                .ok()
            })
            .collect();
        let has_freq = freq.iter().any(Option::is_some);
        Ok(Self {
            stat: ProcFile::open("/proc/stat")?,
            loadavg: ProcFile::open("/proc/loadavg").ok(),
            freq: if has_freq { freq } else { Vec::new() },
            temperature: find_cpu_temperature(),
        })
    }
}

impl CpuProbe for LinuxCpu {
    fn sample(&mut self, out: &mut CpuSample) -> Result<()> {
        let data = self.stat.read()?;
        out.cores.fill(CpuTimes::default());

        for line in lines(data) {
            if let Some(rest) = line.strip_prefix(b"cpu") {
                // "cpu  ..." 为总计，"cpuN ..." 为逻辑核 N。
                let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
                let t = parse_times(&rest[digits..]);
                if digits == 0 {
                    out.total = t;
                } else {
                    let idx = parse_u64(&rest[..digits]) as usize;
                    if idx >= out.cores.len() {
                        out.cores.resize(idx + 1, CpuTimes::default());
                    }
                    out.cores[idx] = t;
                }
            } else if let Some(v) = line.strip_prefix(b"ctxt ") {
                out.context_switches = parse_u64(v);
            } else if let Some(v) = line.strip_prefix(b"intr ") {
                out.interrupts = parse_u64(v);
            } else if let Some(v) = line.strip_prefix(b"procs_running ") {
                out.processes_running = parse_u64(v) as u32;
            }
        }

        out.load_average = self.loadavg.as_mut().and_then(|f| {
            let mut it = fields(f.read().ok()?);
            Some([
                parse_f32(it.next()?)?,
                parse_f32(it.next()?)?,
                parse_f32(it.next()?)?,
            ])
        });

        out.frequency_mhz.resize(self.freq.len(), 0);
        for (mhz, f) in out.frequency_mhz.iter_mut().zip(&self.freq) {
            *mhz = f
                .as_ref()
                .and_then(SysfsAttr::read_u64)
                .map_or(0, |khz| (khz / 1000) as u32);
        }

        out.temperature = self
            .temperature
            .as_ref()
            .and_then(SysfsAttr::read_i64)
            .map(|milli| milli as f32 / 1000.0);
        Ok(())
    }
}

/// 在 hwmon / thermal_zone 中寻找 CPU 封装温度传感器。
fn find_cpu_temperature() -> Option<SysfsAttr> {
    const HWMON: &[&str] = &[
        "coretemp",
        "k10temp",
        "zenpower",
        "cpu_thermal",
        "soc_thermal",
    ];
    const ZONES: &[&str] = &["x86_pkg_temp", "cpu-thermal", "cpu_thermal", "soc-thermal"];

    let find = |dir: &str, name_file: &str, names: &[&str], input: &str| -> Option<SysfsAttr> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .collect();
        entries.sort();
        entries.iter().find_map(|p: &std::path::PathBuf| {
            let name = read_string(p.join(name_file))?;
            names
                .contains(&name.as_str())
                .then(|| SysfsAttr::open(p.join(input)).ok())?
        })
    };

    find("/sys/class/hwmon", "name", HWMON, "temp1_input")
        .or_else(|| find("/sys/class/thermal", "type", ZONES, "temp"))
}

fn parse_times(b: &[u8]) -> CpuTimes {
    let [user, nice, system, idle, iowait, irq, softirq, steal] = parse_u64_fields(fields(b));
    CpuTimes {
        user,
        nice,
        system,
        idle,
        iowait,
        irq,
        softirq,
        steal,
    }
}
