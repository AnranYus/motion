//! 平台无关的数据模型。
//!
//! 约定：
//! - 字节数一律为 bytes，时间一律为纳秒（除非字段名另有说明）。
//! - `*Sample` 中的计数器是**单调累计值**，速率由 [`crate::Monitor`] 对相邻两次采样做差得到。
//! - 平台不支持的字段用 `Option::None` 或空 `Vec` 表示，而不是 0。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

flags! {
    /// 选择本轮要刷新的资源。不同资源可以用不同频率刷新（如 CPU 1s、进程 3s）。
    pub struct Refresh: u32 {
        const CPU         = 1 << 0;
        const MEMORY      = 1 << 1;
        const DISKS       = 1 << 2;
        const NETWORKS    = 1 << 3;
        const GPUS        = 1 << 4;
        const PROCESSES   = 1 << 5;
    }
}

flags! {
    /// 进程采集的可选字段。基础字段（pid/ppid/name/状态/CPU 时间/内存）总是采集；
    /// 以下字段每个进程需要额外的系统调用，按需开启。
    pub struct ProcessFields: u32 {
        /// 完整命令行。
        const CMDLINE = 1 << 0;
        /// 所属用户 uid。
        const USER    = 1 << 1;
        /// 累计磁盘 I/O（通常需要权限才能读取他人进程）。
        const IO      = 1 << 2;
    }
}

// ---------------------------------------------------------------------------
// System：当前运行系统的静态信息，打开设备时采集一次。
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct System {
    /// 发行版/系统名，如 "Arch Linux"、"macOS"、"Windows 11 Pro"。
    pub os_name: String,
    pub os_version: String,
    pub kernel_version: String,
    pub hostname: String,
    /// 编译目标架构，如 "x86_64"、"aarch64"。
    pub arch: &'static str,
    /// 启动时刻（Unix 秒）。
    pub boot_time_s: u64,
    pub cpu: CpuInfo,
    pub memory_total: u64,
    pub page_size: u64,
}

impl System {
    pub fn uptime(&self) -> Duration {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Duration::from_secs(now.saturating_sub(self.boot_time_s))
    }
}

#[derive(Debug, Clone, Default)]
pub struct CpuInfo {
    pub vendor: String,
    pub brand: String,
    pub logical_cores: u32,
    pub physical_cores: u32,
    pub packages: u32,
}

// ---------------------------------------------------------------------------
// CPU
// ---------------------------------------------------------------------------

/// CPU 累计时间片。单位由平台决定（只用于求比例），跨采样必须一致。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuTimes {
    pub fn idle_all(&self) -> u64 {
        self.idle + self.iowait
    }
    pub fn busy(&self) -> u64 {
        self.user + self.nice + self.system + self.irq + self.softirq + self.steal
    }
    pub fn total(&self) -> u64 {
        self.busy() + self.idle_all()
    }
    /// 相对 `prev` 的占用率 0.0..=100.0；无变化时返回 0。
    pub fn usage_since(&self, prev: &CpuTimes) -> f32 {
        // 部分内核上 iowait 会回退，用饱和减法避免溢出。
        let total = self.total().saturating_sub(prev.total());
        if total == 0 {
            return 0.0;
        }
        let busy = self.busy().saturating_sub(prev.busy());
        (busy as f64 * 100.0 / total as f64).min(100.0) as f32
    }
}

#[derive(Debug, Clone, Default)]
pub struct CpuSample {
    pub total: CpuTimes,
    /// 按逻辑核编号索引；离线核为全零。
    pub cores: Vec<CpuTimes>,
    /// 每个逻辑核当前频率（MHz），不支持时为空。
    pub frequency_mhz: Vec<u32>,
    /// CPU 封装温度（℃）。
    pub temperature: Option<f32>,
    /// 1/5/15 分钟平均负载（Windows 无此概念）。
    pub load_average: Option<[f32; 3]>,
    pub context_switches: u64,
    pub interrupts: u64,
    pub processes_running: u32,
}

// ---------------------------------------------------------------------------
// 内存
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct MemorySample {
    pub total: u64,
    /// 可供新程序使用的内存（含可回收缓存）。
    pub available: u64,
    pub free: u64,
    pub cached: u64,
    pub buffers: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

impl MemorySample {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }
    pub fn swap_used(&self) -> u64 {
        self.swap_total.saturating_sub(self.swap_free)
    }
}

// ---------------------------------------------------------------------------
// 硬盘
// ---------------------------------------------------------------------------

/// 一块硬盘（整盘，不含分区）：容量、已用空间与 I/O 累计计数。
#[derive(Debug, Clone, Default)]
pub struct DiskSample {
    pub name: String,
    /// 设备型号，取不到时为空。
    pub model: String,
    /// 虚拟设备（dm/md/zram 等）。它的已用空间同时计入底层物理盘，主机合计时应排除。
    pub is_virtual: bool,
    /// 设备容量。
    pub total: u64,
    /// 盘上已挂载文件系统占用的空间；未挂载的分区计为未使用。
    pub used: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub read_ops: u64,
    pub write_ops: u64,
    /// 设备处于忙碌状态的累计毫秒数，用于计算利用率。
    pub busy_ms: u64,
}

// ---------------------------------------------------------------------------
// 网络
// ---------------------------------------------------------------------------

/// 网卡上的一个 IP 地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceAddr {
    pub interface: String,
    pub addr: std::net::IpAddr,
}

#[derive(Debug, Clone, Default)]
pub struct NetworkSample {
    pub name: String,
    pub is_loopback: bool,
    /// 无物理设备的接口（bridge/veth/tun 等）。
    pub is_virtual: bool,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

// ---------------------------------------------------------------------------
// GPU
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuVendor {
    Amd,
    Nvidia,
    Intel,
    Apple,
    #[default]
    Unknown,
}

/// GPU 的瞬时状态。GPU 驱动通常直接给出占用率，因此这里是瞬时量而非累计量。
#[derive(Debug, Clone, Default)]
pub struct GpuSample {
    pub name: String,
    pub vendor: GpuVendor,
    pub utilization: Option<f32>,
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
    pub temperature: Option<f32>,
    /// 功耗（毫瓦）。
    pub power_mw: Option<u32>,
    /// GPU 处于 runtime suspend（如笔记本独显空闲断电）。此时为避免唤醒设备不做查询，
    /// 各指标为 `None`（`memory_total` 除外），可视为占用率 0、功耗接近 0。
    pub suspended: bool,
}

// ---------------------------------------------------------------------------
// 进程
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProcessState {
    Running,
    Sleeping,
    /// 不可中断睡眠（通常在等 I/O）。
    DiskSleep,
    Stopped,
    Zombie,
    Idle,
    Dead,
    #[default]
    Unknown,
}

/// 单个进程的一次采样。列表按 `pid` 升序排列，进程树见 [`crate::ProcessTree`]。
#[derive(Debug, Clone, Default)]
pub struct ProcessSample {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    /// 仅当请求 [`ProcessFields::CMDLINE`] 时填充。
    pub cmdline: String,
    pub state: ProcessState,
    pub uid: Option<u32>,
    pub threads: u32,
    /// 累计用户态 CPU 时间（ns）。
    pub user_time: u64,
    /// 累计内核态 CPU 时间（ns）。
    pub system_time: u64,
    /// 启动时刻（自开机以来 ns），与 pid 一起唯一标识进程，用于识别 pid 复用。
    pub start_time: u64,
    pub memory_rss: u64,
    pub memory_virtual: u64,
    pub io_read_bytes: Option<u64>,
    pub io_write_bytes: Option<u64>,
}

impl ProcessSample {
    pub fn cpu_time(&self) -> u64 {
        self.user_time + self.system_time
    }
}
