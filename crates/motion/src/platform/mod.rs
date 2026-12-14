//! 平台实现，编译期选择。
//!
//! | 资源   | Linux                         | macOS（待实现）                              | Windows（待实现）                                  |
//! |--------|-------------------------------|----------------------------------------------|----------------------------------------------------|
//! | CPU    | /proc/stat, cpufreq, hwmon    | host_processor_info, sysctl                  | NtQuerySystemInformation(ProcessorPerformance)     |
//! | 内存   | /proc/meminfo                 | host_statistics64(HOST_VM_INFO64)            | GlobalMemoryStatusEx                               |
//! | 磁盘   | /proc/diskstats, statvfs      | IOKit IOBlockStorageDriver, getfsstat        | IOCTL_DISK_PERFORMANCE, GetDiskFreeSpaceExW        |
//! | 网络   | /proc/net/dev                 | getifaddrs(AF_LINK) / sysctl NET_RT_IFLIST2  | GetIfTable2                                        |
//! | GPU    | DRM sysfs (amdgpu)；NVML 插件 | IOKit IOAccelerator PerformanceStatistics    | D3DKMTQueryStatistics；NVML 插件                   |
//! | 进程   | getdents64 + openat /proc     | proc_listallpids + proc_pidinfo              | NtQuerySystemInformation(SystemProcessInformation) |
//!
//! 共同原则：句柄在 open 时获取并复用；一次系统调用拿到尽量多的数据
//! （例如 Windows 一次 NtQuerySystemInformation 即可得到所有进程，
//! 而不是逐进程 OpenProcess）。

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::LinuxDevice as PlatformDevice;

#[cfg(not(target_os = "linux"))]
mod unsupported;
#[cfg(not(target_os = "linux"))]
pub use unsupported::UnsupportedDevice as PlatformDevice;

#[cfg(unix)]
mod ifaddrs;

/// 本机所有网卡地址（含 loopback 与链路本地地址，由调用方过滤）。
pub fn interface_addresses() -> Vec<crate::model::InterfaceAddr> {
    #[cfg(unix)]
    return ifaddrs::interface_addresses();
    #[cfg(not(unix))]
    Vec::new()
}

pub fn open_device() -> crate::Result<PlatformDevice> {
    PlatformDevice::open()
}
