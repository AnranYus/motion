mod cpu;
mod disk;
mod gpu;
mod memory;
mod network;
mod process;
mod system;
mod util;

pub use cpu::LinuxCpu;
pub use disk::LinuxDisk;
pub use memory::LinuxMemory;
pub use network::LinuxNetwork;
pub use process::LinuxProcesses;

use crate::device::{Device, GpuProbe};
use crate::error::Result;
use crate::model::{InterfaceAddr, Refresh, System};

pub struct LinuxDevice {
    system: System,
    cpu: Option<LinuxCpu>,
    memory: Option<LinuxMemory>,
    disk: Option<LinuxDisk>,
    network: Option<LinuxNetwork>,
    process: Option<LinuxProcesses>,
    gpus: Vec<Box<dyn GpuProbe>>,
}

impl LinuxDevice {
    /// 打开所有可用的 probe。单个资源不可用（如容器内无 /sys）时降级为 `None`，不会失败。
    pub fn open() -> Result<Self> {
        let system = system::collect();
        let mut gpus: Vec<Box<dyn GpuProbe>> = Vec::new();
        let nvml = crate::gpu::Nvml::open();
        let has_nvml = nvml.is_some();
        if let Some(nvml) = nvml {
            gpus.push(Box::new(nvml));
        }
        if let Some(drm) = gpu::DrmGpus::discover(has_nvml) {
            gpus.push(Box::new(drm));
        }
        Ok(Self {
            cpu: LinuxCpu::open().ok(),
            memory: LinuxMemory::open().ok(),
            disk: LinuxDisk::open().ok(),
            network: LinuxNetwork::open().ok(),
            process: LinuxProcesses::open(system.page_size).ok(),
            gpus,
            system,
        })
    }
}

impl Device for LinuxDevice {
    type Cpu = LinuxCpu;
    type Memory = LinuxMemory;
    type Disk = LinuxDisk;
    type Network = LinuxNetwork;
    type Process = LinuxProcesses;

    fn system(&self) -> &System {
        &self.system
    }
    fn capabilities(&self) -> Refresh {
        let mut c = Refresh::empty();
        if self.cpu.is_some() {
            c |= Refresh::CPU;
        }
        if self.memory.is_some() {
            c |= Refresh::MEMORY;
        }
        if self.disk.is_some() {
            c |= Refresh::DISKS;
        }
        if self.network.is_some() {
            c |= Refresh::NETWORKS;
        }
        if self.process.is_some() {
            c |= Refresh::PROCESSES;
        }
        if !self.gpus.is_empty() {
            c |= Refresh::GPUS;
        }
        c
    }
    fn interface_addresses(&self) -> Vec<InterfaceAddr> {
        crate::platform::interface_addresses()
    }
    fn cpu(&mut self) -> Option<&mut LinuxCpu> {
        self.cpu.as_mut()
    }
    fn memory(&mut self) -> Option<&mut LinuxMemory> {
        self.memory.as_mut()
    }
    fn disk(&mut self) -> Option<&mut LinuxDisk> {
        self.disk.as_mut()
    }
    fn network(&mut self) -> Option<&mut LinuxNetwork> {
        self.network.as_mut()
    }
    fn process(&mut self) -> Option<&mut LinuxProcesses> {
        self.process.as_mut()
    }
    fn gpus(&mut self) -> &mut [Box<dyn GpuProbe>] {
        &mut self.gpus
    }
    fn register_gpu(&mut self, probe: Box<dyn GpuProbe>) {
        self.gpus.push(probe);
    }
}
