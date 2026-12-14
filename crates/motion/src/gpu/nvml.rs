//! NVIDIA NVML 后端（Linux / Windows 通用）。
//!
//! - 运行时加载 `libnvidia-ml.so.1` / `nvml.dll`，没有 NVIDIA 驱动时 `open` 返回 `None`；
//!   可用环境变量 `MOTION_NVML_LIB` 指定库路径。
//! - 每轮采集前检查 PCI runtime suspend，挂起时不调用 NVML，避免唤醒独显。
//! - 某项指标返回 `NOT_SUPPORTED` 后永久跳过，不再为它发起驱动调用（每次调用都是一次 ioctl）。

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

use super::dylib::Library;
use super::runtime_pm::RuntimePm;
use crate::device::{GpuProbe, Sink, set_str};
use crate::error::Result;
use crate::model::{GpuSample, GpuVendor};

type Ret = c_int;
type Dev = *mut c_void;

const SUCCESS: Ret = 0;
const ERROR_NOT_SUPPORTED: Ret = 3;
const ERROR_GPU_IS_LOST: Ret = 15;
const TEMPERATURE_GPU: c_int = 0;
const DEVICE_NAME_BUFFER_SIZE: usize = 96;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}

/// nvmlPciInfo_t（v3）。
#[repr(C)]
struct PciInfo {
    bus_id_legacy: [c_char; 16],
    domain: c_uint,
    bus: c_uint,
    device: c_uint,
    pci_device_id: c_uint,
    pci_sub_system_id: c_uint,
    bus_id: [c_char; 32],
}

struct Api {
    shutdown: unsafe extern "C" fn() -> Ret,
    utilization: unsafe extern "C" fn(Dev, *mut Utilization) -> Ret,
    memory: unsafe extern "C" fn(Dev, *mut Memory) -> Ret,
    temperature: unsafe extern "C" fn(Dev, c_int, *mut c_uint) -> Ret,
    power: unsafe extern "C" fn(Dev, *mut c_uint) -> Ret,
}

struct Gpu {
    handle: Dev,
    name: String,
    pm: RuntimePm,
    lost: bool,
    has_utilization: bool,
    has_memory: bool,
    has_temperature: bool,
    has_power: bool,
    /// 显存总量不变，挂起期间继续上报最近一次的值。
    memory_total: Option<u64>,
}

pub struct Nvml {
    api: Api,
    gpus: Vec<Gpu>,
    // 必须最后析构：Drop 中先 nvmlShutdown，再卸载库。
    _lib: Library,
}

// NVML 是线程安全的，设备句柄是不透明指针。
unsafe impl Send for Nvml {}

impl Nvml {
    /// 加载并初始化 NVML。库不存在、初始化失败或没有设备时返回 `None`。
    pub fn open() -> Option<Self> {
        let lib = Library::open_first(candidates())?;
        unsafe {
            let init: unsafe extern "C" fn() -> Ret = lib.sym(c"nvmlInit_v2")?;
            let count_fn: unsafe extern "C" fn(*mut c_uint) -> Ret =
                lib.sym(c"nvmlDeviceGetCount_v2")?;
            let handle_fn: unsafe extern "C" fn(c_uint, *mut Dev) -> Ret =
                lib.sym(c"nvmlDeviceGetHandleByIndex_v2")?;
            let name_fn: unsafe extern "C" fn(Dev, *mut c_char, c_uint) -> Ret =
                lib.sym(c"nvmlDeviceGetName")?;
            let pci_fn: Option<unsafe extern "C" fn(Dev, *mut PciInfo) -> Ret> =
                lib.sym(c"nvmlDeviceGetPciInfo_v3");
            let api = Api {
                shutdown: lib.sym(c"nvmlShutdown")?,
                utilization: lib.sym(c"nvmlDeviceGetUtilizationRates")?,
                memory: lib.sym(c"nvmlDeviceGetMemoryInfo")?,
                temperature: lib.sym(c"nvmlDeviceGetTemperature")?,
                power: lib.sym(c"nvmlDeviceGetPowerUsage")?,
            };

            if init() != SUCCESS {
                return None;
            }
            // 从这里开始由 Drop 负责 nvmlShutdown。
            let mut nvml = Nvml {
                api,
                gpus: Vec::new(),
                _lib: lib,
            };

            let mut count = 0;
            if count_fn(&mut count) != SUCCESS {
                return None;
            }
            for i in 0..count {
                let mut handle = std::ptr::null_mut();
                if handle_fn(i, &mut handle) != SUCCESS {
                    continue;
                }
                let mut buf = [0 as c_char; DEVICE_NAME_BUFFER_SIZE];
                let name = if name_fn(handle, buf.as_mut_ptr(), buf.len() as c_uint) == SUCCESS {
                    CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
                } else {
                    format!("NVIDIA GPU {i}")
                };
                let pm = pci_fn
                    .and_then(|f| {
                        let mut info: PciInfo = std::mem::zeroed();
                        (f(handle, &mut info) == SUCCESS)
                            .then(|| RuntimePm::for_pci(info.domain, info.bus, info.device, 0))
                    })
                    .unwrap_or_else(RuntimePm::none);
                nvml.gpus.push(Gpu {
                    handle,
                    name,
                    pm,
                    lost: false,
                    has_utilization: true,
                    has_memory: true,
                    has_temperature: true,
                    has_power: true,
                    memory_total: None,
                });
            }
            (!nvml.gpus.is_empty()).then_some(nvml)
        }
    }

    pub fn device_count(&self) -> usize {
        self.gpus.len()
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe { (self.api.shutdown)() };
    }
}

impl GpuProbe for Nvml {
    fn sample(&mut self, out: &mut Sink<'_, GpuSample>) -> Result<()> {
        let api = &self.api;
        for g in &mut self.gpus {
            let s = out.push();
            set_str(&mut s.name, &g.name);
            s.vendor = GpuVendor::Nvidia;
            s.suspended = g.pm.is_suspended();
            s.memory_total = g.memory_total;
            (s.utilization, s.memory_used, s.temperature, s.power_mw) = (None, None, None, None);
            if s.suspended || g.lost {
                continue;
            }

            let h = g.handle;
            let lost = &mut g.lost;
            s.utilization = query(&mut g.has_utilization, lost, |v: *mut Utilization| unsafe {
                (api.utilization)(h, v)
            })
            .map(|u| u.gpu as f32);
            if let Some(m) = query(&mut g.has_memory, lost, |v: *mut Memory| unsafe {
                (api.memory)(h, v)
            }) {
                s.memory_used = Some(m.used);
                s.memory_total = Some(m.total);
                g.memory_total = Some(m.total);
            }
            s.temperature = query(&mut g.has_temperature, lost, |v: *mut c_uint| unsafe {
                (api.temperature)(h, TEMPERATURE_GPU, v)
            })
            .map(|t| t as f32);
            s.power_mw = query(&mut g.has_power, lost, |v: *mut c_uint| unsafe {
                (api.power)(h, v)
            });
        }
        Ok(())
    }
}

/// 调用一项 NVML 查询，并维护「是否支持」「设备是否丢失」状态。
fn query<T: Default>(
    enabled: &mut bool,
    lost: &mut bool,
    f: impl FnOnce(*mut T) -> Ret,
) -> Option<T> {
    if !*enabled || *lost {
        return None;
    }
    let mut v = T::default();
    match f(&mut v) {
        SUCCESS => Some(v),
        ERROR_NOT_SUPPORTED => {
            *enabled = false;
            None
        }
        ERROR_GPU_IS_LOST => {
            *lost = true;
            None
        }
        _ => None,
    }
}

fn candidates() -> Vec<String> {
    let mut v: Vec<String> = std::env::var("MOTION_NVML_LIB").ok().into_iter().collect();
    #[cfg(target_os = "linux")]
    v.extend(["libnvidia-ml.so.1".into(), "libnvidia-ml.so".into()]);
    #[cfg(windows)]
    {
        // 新版驱动将 nvml.dll 安装在 System32；旧版位于 NVSMI 目录。
        v.push("nvml.dll".into());
        if let Ok(pf) = std::env::var("ProgramW6432").or_else(|_| std::env::var("ProgramFiles")) {
            v.push(format!(r"{pf}\NVIDIA Corporation\NVSMI\nvml.dll"));
        }
    }
    v
}
