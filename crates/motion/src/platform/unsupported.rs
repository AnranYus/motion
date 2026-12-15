//! 尚未实现的平台的占位后端：能编译、能运行，所有资源报告为不支持。
//! 新平台实现时，可以先逐个把 `type X = Never` 替换为真实 probe。

use crate::device::*;
use crate::error::Result;
use crate::model::{InterfaceAddr, Refresh, System};

pub struct UnsupportedDevice {
    system: System,
    gpus: Vec<Box<dyn GpuProbe>>,
}

impl UnsupportedDevice {
    pub fn open() -> Result<Self> {
        let system = System {
            os_name: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH,
            ..Default::default()
        };
        #[allow(unused_mut)]
        let mut gpus: Vec<Box<dyn GpuProbe>> = Vec::new();
        // NVML 不依赖平台后端，Windows 上可以先行使用。
        #[cfg(windows)]
        if let Some(nvml) = crate::gpu::Nvml::open() {
            gpus.push(Box::new(nvml));
        }
        Ok(Self { system, gpus })
    }
}

impl Device for UnsupportedDevice {
    type Cpu = Never;
    type Memory = Never;
    type Disk = Never;
    type Network = Never;
    type Process = Never;

    fn system(&self) -> &System {
        &self.system
    }
    fn capabilities(&self) -> Refresh {
        if self.gpus.is_empty() {
            Refresh::empty()
        } else {
            Refresh::GPUS
        }
    }
    fn interface_addresses(&self) -> Vec<InterfaceAddr> {
        crate::platform::interface_addresses()
    }
    fn cpu(&mut self) -> Option<&mut Never> {
        None
    }
    fn memory(&mut self) -> Option<&mut Never> {
        None
    }
    fn disk(&mut self) -> Option<&mut Never> {
        None
    }
    fn network(&mut self) -> Option<&mut Never> {
        None
    }
    fn process(&mut self) -> Option<&mut Never> {
        None
    }
    fn gpus(&mut self) -> &mut [Box<dyn GpuProbe>] {
        &mut self.gpus
    }
    fn register_gpu(&mut self, probe: Box<dyn GpuProbe>) {
        self.gpus.push(probe);
    }
}
