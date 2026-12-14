//! PCI 运行时电源状态检测。
//!
//! 笔记本独显（NVIDIA Optimus / AMD PowerXpress）空闲时会进入 runtime suspend（D3cold）。
//! 此时任何驱动查询（NVML 调用、读取 amdgpu 的 sysfs 属性）都会把 GPU 唤醒，
//! 监控软件本身就成了耗电源头。读取 `power/runtime_status` 不会唤醒设备，
//! 因此每轮采集前先检查它，挂起时跳过查询。

#[cfg(target_os = "linux")]
use std::{fs::File, os::unix::fs::FileExt, path::Path};

pub struct RuntimePm {
    #[cfg(target_os = "linux")]
    status: Option<File>,
}

impl RuntimePm {
    /// 不支持检测（非 Linux 或无对应文件）时，`is_suspended` 永远返回 false。
    pub fn none() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            status: None,
        }
    }

    /// `device_dir` 为 sysfs 中的设备目录，如 `/sys/bus/pci/devices/0000:01:00.0`。
    #[cfg(target_os = "linux")]
    pub fn for_device(device_dir: &Path) -> Self {
        Self {
            status: File::open(device_dir.join("power/runtime_status")).ok(),
        }
    }

    pub fn for_pci(domain: u32, bus: u32, device: u32, function: u32) -> Self {
        #[cfg(target_os = "linux")]
        {
            let addr =
                format!("/sys/bus/pci/devices/{domain:04x}:{bus:02x}:{device:02x}.{function:x}");
            Self::for_device(Path::new(&addr))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (domain, bus, device, function);
            Self::none()
        }
    }

    pub fn is_suspended(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(f) = &self.status {
            let mut buf = [0u8; 16];
            // 只把明确的 "suspended" 视为挂起；"suspending"/"resuming" 照常查询。
            return f
                .read_at(&mut buf, 0)
                .is_ok_and(|n| buf[..n].starts_with(b"suspended"));
        }
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn detects_suspended() {
        let dir = std::env::temp_dir().join(format!("motion-rpm-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("power")).unwrap();
        let status = dir.join("power/runtime_status");
        std::fs::write(&status, "suspended\n").unwrap();
        let mut pm = RuntimePm::for_device(&dir);
        assert!(pm.is_suspended());
        // 同一文件句柄重读能看到新状态。
        std::fs::write(&status, "active\n").unwrap();
        assert!(!pm.is_suspended());
        assert!(!RuntimePm::for_device(Path::new("/nonexistent")).is_suspended());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
