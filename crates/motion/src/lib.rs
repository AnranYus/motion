//! motion —— 跨平台、低开销的系统资源监控核心库。
//!
//! 分层：
//! - [`model`]：纯数据结构。[`System`] 描述当前系统（静态信息），各类 `*Sample` 描述一次采样的原始计数器。
//! - [`device`]：抽象接口。[`Device`] 由各平台实现，按资源拆分为若干 `*Probe` trait。
//! - [`monitor`]：平台无关的调度层。双缓冲保存相邻两次采样，按需计算速率/占用率。
//! - [`gpu`]：跨平台的厂商 GPU 采集后端（如 NVML）。
//! - [`platform`]：各平台的 `Device` 实现，编译期按 `target_os` 选择，零动态分发。
//! - [`tree`]：零额外节点分配的 CSR 进程树。
//! - [`error`]：统一错误类型。
//!
//! 性能约定（所有平台实现必须遵守）：
//! 1. 平台层只上报**原始累计计数器**与瞬时量，不做差分、不做格式化。
//! 2. 采样写入调用方提供的缓冲区（`&mut T` / [`Sink`]），稳态下零堆分配。
//! 3. 可长期复用的句柄（文件、查询句柄）在 `open` 时打开并保持，避免每轮重复打开。
//! 4. 只采集 [`Refresh`] 中请求的部分，各部分可以用不同频率刷新。

#[macro_use]
mod flags;

pub mod device;
pub mod error;
pub mod gpu;
pub mod model;
pub mod monitor;
pub mod platform;
pub mod tree;

pub use device::{
    CpuProbe, Device, DiskProbe, GpuProbe, MemoryProbe, NetworkProbe, Never, ProcessProbe, Reset,
    Sink,
};
pub use error::{Error, Result};
pub use model::*;
pub use monitor::{DiskView, Monitor, NetworkView, ProcessView, RefreshReport};
pub use platform::{PlatformDevice, interface_addresses};
pub use tree::ProcessTree;

/// 打开当前平台的设备并包装为 [`Monitor`]。
pub fn open() -> Result<Monitor<PlatformDevice>> {
    Ok(Monitor::new(platform::open_device()?))
}
