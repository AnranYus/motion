//! 按厂商划分、与操作系统无关的 GPU 后端。
//!
//! 平台的 `Device` 在 open 时自动注册可用的后端；也可以手动
//! `if let Some(nvml) = Nvml::open() { monitor.register_gpu(Box::new(nvml)); }`。

#[cfg(any(target_os = "linux", windows))]
pub(crate) mod dylib;
#[cfg(any(target_os = "linux", windows))]
mod nvml;
#[cfg(any(target_os = "linux", windows))]
pub(crate) mod runtime_pm;

#[cfg(any(target_os = "linux", windows))]
pub use nvml::Nvml;
