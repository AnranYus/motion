//! 基于 DRM sysfs 的通用 GPU 采集（amdgpu 提供最完整的数据，i915/xe 仅提供部分）。
//!
//! NVIDIA 专有驱动不在 sysfs 暴露这些数据，由 [`crate::gpu::Nvml`] 负责；
//! NVML 可用时这里跳过 NVIDIA 卡，避免重复。

use std::fs;
use std::path::Path;

use super::util::*;
use crate::device::{GpuProbe, Sink, set_str};
use crate::error::Result;
use crate::gpu::runtime_pm::RuntimePm;
use crate::model::{GpuSample, GpuVendor};

struct Card {
    name: String,
    vendor: GpuVendor,
    pm: RuntimePm,
    busy: Option<ProcFile>,
    vram_used: Option<ProcFile>,
    vram_total: Option<u64>,
    temperature: Option<ProcFile>,
    power: Option<ProcFile>,
}

impl Card {
    fn has_metrics(&self) -> bool {
        self.busy.is_some()
            || self.vram_used.is_some()
            || self.vram_total.is_some()
            || self.temperature.is_some()
            || self.power.is_some()
    }
}

pub struct DrmGpus {
    cards: Vec<Card>,
}

impl DrmGpus {
    /// 没有发现任何 GPU 时返回 `None`。
    pub fn discover(skip_nvidia: bool) -> Option<Self> {
        let mut paths: Vec<_> = fs::read_dir("/sys/class/drm")
            .ok()?
            .flatten()
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n.strip_prefix("card")
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()))
            })
            .map(|e| e.path())
            .collect();
        paths.sort();

        let cards: Vec<_> = paths
            .iter()
            .map(|p| open_card(p))
            .filter(|c| !(skip_nvidia && c.vendor == GpuVendor::Nvidia))
            // 没有任何可采集指标的卡（bochs、virtio-gpu 等虚拟显示适配器）不算 GPU。
            .filter(Card::has_metrics)
            .collect();
        (!cards.is_empty()).then_some(Self { cards })
    }
}

fn open_card(card: &Path) -> Card {
    let dev = card.join("device");
    let vendor = match read_string(dev.join("vendor")).as_deref() {
        Some("0x1002") => GpuVendor::Amd,
        Some("0x10de") => GpuVendor::Nvidia,
        Some("0x8086") => GpuVendor::Intel,
        _ => GpuVendor::Unknown,
    };
    let driver = fs::read_link(dev.join("driver"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "unknown".into());
    let card_name = card.file_name().unwrap_or_default().to_string_lossy();
    let pci = read_string(dev.join("uevent")).and_then(|u| {
        u.lines()
            .find_map(|l| l.strip_prefix("PCI_ID=").map(str::to_owned))
    });
    let name = match pci {
        Some(id) => format!("{card_name} ({driver} {id})"),
        None => format!("{card_name} ({driver})"),
    };

    let hwmon = fs::read_dir(dev.join("hwmon"))
        .ok()
        .and_then(|mut d| d.next())
        .and_then(|e| e.ok())
        .map(|e| e.path());

    Card {
        name,
        vendor,
        pm: RuntimePm::for_device(&dev),
        busy: ProcFile::open(dev.join("gpu_busy_percent")).ok(),
        vram_used: ProcFile::open(dev.join("mem_info_vram_used")).ok(),
        vram_total: read_string(dev.join("mem_info_vram_total")).and_then(|s| s.parse().ok()),
        temperature: hwmon
            .as_ref()
            .and_then(|h| ProcFile::open(h.join("temp1_input")).ok()),
        power: hwmon.as_ref().and_then(|h| {
            ProcFile::open(h.join("power1_average"))
                .or_else(|_| ProcFile::open(h.join("power1_input")))
                .ok()
        }),
    }
}

impl GpuProbe for DrmGpus {
    fn sample(&mut self, out: &mut Sink<'_, GpuSample>) -> Result<()> {
        for c in &mut self.cards {
            let g = out.push();
            set_str(&mut g.name, &c.name);
            g.vendor = c.vendor;
            g.memory_total = c.vram_total;
            // 读取 amdgpu 的 sysfs 属性会唤醒挂起的设备，挂起时跳过。
            g.suspended = c.pm.is_suspended();
            if g.suspended {
                (g.utilization, g.memory_used, g.temperature, g.power_mw) =
                    (None, None, None, None);
                continue;
            }
            g.utilization = c
                .busy
                .as_mut()
                .and_then(|f| f.read_u64().ok())
                .map(|v| v as f32);
            g.memory_used = c.vram_used.as_mut().and_then(|f| f.read_u64().ok());
            g.temperature = c
                .temperature
                .as_mut()
                .and_then(|f| f.read_i64().ok())
                .map(|m| m as f32 / 1000.0);
            // hwmon 功耗单位为微瓦。
            g.power_mw = c
                .power
                .as_mut()
                .and_then(|f| f.read_u64().ok())
                .map(|uw| (uw / 1000) as u32);
        }
        Ok(())
    }
}
