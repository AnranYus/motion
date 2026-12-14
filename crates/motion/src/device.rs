//! 抽象接口：每个平台实现一个 [`Device`]。
//!
//! `Device` 按资源拆分为若干 `*Probe`，并通过关联类型暴露，调用全部静态分发。
//! GPU 例外：GPU 的采集方式取决于厂商（NVML、amdgpu sysfs、IOKit、D3DKMT……）
//! 而不只是操作系统，因此以 `Box<dyn GpuProbe>` 列表的形式可插拔注册。

use crate::error::Result;
use crate::model::*;

pub trait CpuProbe {
    fn sample(&mut self, out: &mut CpuSample) -> Result<()>;
}

pub trait MemoryProbe {
    fn sample(&mut self, out: &mut MemorySample) -> Result<()>;
}

pub trait DiskProbe {
    /// 每块硬盘的容量、已用空间与 I/O 计数。实现方不得访问网络文件系统（可能阻塞）。
    fn sample(&mut self, out: &mut Sink<'_, DiskSample>) -> Result<()>;
}

pub trait NetworkProbe {
    fn sample(&mut self, out: &mut Sink<'_, NetworkSample>) -> Result<()>;
}

pub trait GpuProbe: Send {
    /// 追加本 probe 管理的所有 GPU。
    fn sample(&mut self, out: &mut Sink<'_, GpuSample>) -> Result<()>;
}

pub trait ProcessProbe {
    /// 枚举全部进程。输出最好按 pid 升序（Monitor 会检查并在必要时排序）。
    /// 采集期间消失的进程应静默跳过。
    fn sample(&mut self, fields: ProcessFields, out: &mut Sink<'_, ProcessSample>) -> Result<()>;
}

/// 从设备上获取资源信息的统一入口。
///
/// 返回 `None` 表示该平台/机器不支持此资源（例如容器内没有 GPU），
/// 调用方据此降级，而不是每轮都得到一个错误。
pub trait Device {
    type Cpu: CpuProbe;
    type Memory: MemoryProbe;
    type Disk: DiskProbe;
    type Network: NetworkProbe;
    type Process: ProcessProbe;

    /// 当前运行系统的静态信息。
    fn system(&self) -> &System;

    fn cpu(&mut self) -> Option<&mut Self::Cpu>;
    fn memory(&mut self) -> Option<&mut Self::Memory>;
    fn disk(&mut self) -> Option<&mut Self::Disk>;
    fn network(&mut self) -> Option<&mut Self::Network>;
    fn process(&mut self) -> Option<&mut Self::Process>;
    fn gpus(&mut self) -> &mut [Box<dyn GpuProbe>];

    /// 注册额外的 GPU 采集器（如跨平台的 NVML 后端）。
    fn register_gpu(&mut self, probe: Box<dyn GpuProbe>);

    /// 本设备实际可提供的资源。
    fn capabilities(&mut self) -> Refresh {
        let mut c = Refresh::empty();
        if self.cpu().is_some() {
            c |= Refresh::CPU;
        }
        if self.memory().is_some() {
            c |= Refresh::MEMORY;
        }
        if self.disk().is_some() {
            c |= Refresh::DISKS;
        }
        if self.network().is_some() {
            c |= Refresh::NETWORKS;
        }
        if self.process().is_some() {
            c |= Refresh::PROCESSES;
        }
        if !self.gpus().is_empty() {
            c |= Refresh::GPUS;
        }
        c
    }
}

/// 不可实例化的类型，用作平台不支持某资源时的关联类型。
pub enum Never {}

impl CpuProbe for Never {
    fn sample(&mut self, _: &mut CpuSample) -> Result<()> {
        match *self {}
    }
}
impl MemoryProbe for Never {
    fn sample(&mut self, _: &mut MemorySample) -> Result<()> {
        match *self {}
    }
}
impl DiskProbe for Never {
    fn sample(&mut self, _: &mut Sink<'_, DiskSample>) -> Result<()> {
        match *self {}
    }
}
impl NetworkProbe for Never {
    fn sample(&mut self, _: &mut Sink<'_, NetworkSample>) -> Result<()> {
        match *self {}
    }
}
impl ProcessProbe for Never {
    fn sample(&mut self, _: ProcessFields, _: &mut Sink<'_, ProcessSample>) -> Result<()> {
        match *self {}
    }
}

/// 复用上一轮内存的输出缓冲区。
///
/// [`Sink::push`] 优先返回已有元素（其中是**旧数据**），只在容量不足时才分配新元素；
/// 结束时（drop）截断多余元素。实现方必须覆写返回元素的**每一个字段**，
/// 字符串用 [`set_str`] 原地覆写以复用其缓冲区。
pub struct Sink<'a, T: Default> {
    vec: &'a mut Vec<T>,
    len: usize,
}

impl<'a, T: Default> Sink<'a, T> {
    pub fn new(vec: &'a mut Vec<T>) -> Self {
        Self { vec, len: 0 }
    }

    pub fn push(&mut self) -> &mut T {
        if self.len == self.vec.len() {
            self.vec.push(T::default());
        }
        self.len += 1;
        &mut self.vec[self.len - 1]
    }

    /// 撤销最近一次 `push`（例如进程在读取途中退出）。
    pub fn pop(&mut self) {
        self.len = self.len.saturating_sub(1);
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<T: Default> Drop for Sink<'_, T> {
    fn drop(&mut self) {
        self.vec.truncate(self.len);
    }
}

/// 原地覆写字符串，内容相同时不做任何写入。
pub fn set_str(dst: &mut String, src: &str) {
    if dst != src {
        dst.clear();
        dst.push_str(src);
    }
}
