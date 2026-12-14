//! 物理硬盘：容量、已用空间与 I/O。
//!
//! 已用空间的归属：每个挂载的本地文件系统先解析到所在块设备，再沿着
//! 「分区 → 整盘」和 `slaves`（dm / md / LVM）链找到它占用的所有盘，
//! 已用空间计入链上每一块盘；跨多块盘的设备按各底层设备容量比例分摊。
//! 因此物理盘（如 sda）与虚拟盘（如 dm-0）都有自己的已用值，
//! 主机合计时只统计物理盘即可避免重复。
//!
//! 未挂载的分区、swap 分区计为未使用。ZFS 等不经过块设备的文件系统暂不统计。

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;

use super::util::*;
use crate::device::{DiskProbe, Sink, set_str};
use crate::error::Result;
use crate::model::DiskSample;

const CLASS_BLOCK: &str = "/sys/class/block";

struct BlockInfo {
    name: Box<[u8]>,
    include: bool,
    is_virtual: bool,
    total: u64,
    model: String,
}

struct Mount {
    c_path: CString,
    /// 该文件系统占用的盘及分摊比例。
    owners: Vec<(String, f64)>,
}

pub struct LinuxDisk {
    diskstats: ProcFile,
    mounts_file: ProcFile,
    mounts: Vec<Mount>,
    mounts_loaded: bool,
    blocks: Vec<BlockInfo>,
    /// 本轮每块盘的已用字节数（复用缓冲区）。
    used: Vec<(String, f64)>,
}

impl LinuxDisk {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            diskstats: ProcFile::open("/proc/diskstats")?,
            mounts_file: ProcFile::open("/proc/self/mounts")?,
            mounts: Vec::new(),
            mounts_loaded: false,
            blocks: Vec::new(),
            used: Vec::new(),
        })
    }

    /// 挂载表变化时内核会对 /proc/self/mounts 触发 POLLPRI，
    /// 因此只在真正变化时重新解析，平时每轮只花一次非阻塞 poll。
    fn mounts_changed(&self) -> bool {
        let mut p = libc::pollfd {
            fd: self.mounts_file.raw_fd(),
            events: libc::POLLPRI,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut p, 1, 0) };
        r > 0 && p.revents & (libc::POLLERR | libc::POLLPRI) != 0
    }

    fn reload_mounts(&mut self) -> io::Result<()> {
        let data = self.mounts_file.read()?;
        self.mounts.clear();
        let mut seen_devices: Vec<String> = Vec::new();
        let mut seen_blocks: Vec<String> = Vec::new();
        for line in lines(data) {
            let mut f = fields(line);
            let (Some(dev), Some(mp)) = (f.next(), f.next()) else {
                continue;
            };
            // 只统计本地块设备；跳过伪文件系统与网络文件系统（statvfs 可能阻塞）。
            if !dev.starts_with(b"/dev/") || dev.starts_with(b"/dev/loop") {
                continue;
            }
            let device = unescape(dev);
            let mount_point = unescape(mp);
            // 同一设备的多个挂载点（bind mount、btrfs 子卷）只统计一次。
            if seen_devices.contains(&device) {
                continue;
            }
            seen_devices.push(device.clone());
            let Some(block) = block_name_of(&device, Path::new(&mount_point)) else {
                continue;
            };
            if seen_blocks.contains(&block) {
                continue;
            }
            let mut owners = Vec::new();
            resolve_owners(Path::new(CLASS_BLOCK), &block, 1.0, 0, &mut owners);
            seen_blocks.push(block);
            let Ok(c_path) = CString::new(mount_point) else {
                continue;
            };
            self.mounts.push(Mount { c_path, owners });
        }
        self.mounts_loaded = true;
        Ok(())
    }
}

/// 挂载项对应的块设备名（如 `sda2`、`dm-0`）。
fn block_name_of(device: &str, mount_point: &Path) -> Option<String> {
    // 挂载源本身是块设备节点时，按它的设备号查 /sys/dev/block。不依赖节点名：
    // 有的系统（如群晖 DSM）的 /dev/mapper/x 是真实设备节点而非指向 /dev/dm-N 的链接。
    if let Ok(m) = fs::metadata(device)
        && m.file_type().is_block_device()
        && let Some(name) = sys_block_name(m.rdev())
    {
        return Some(name);
    }
    // /dev/mapper/x、/dev/disk/by-uuid/... 通常是指向 /dev/<name> 的符号链接。
    if let Ok(p) = fs::canonicalize(device)
        && let Some(name) = p.file_name().and_then(|n| n.to_str())
        && Path::new(CLASS_BLOCK).join(name).exists()
    {
        return Some(name.to_owned());
    }
    // 兜底（如 /dev/root）：用挂载点所在文件系统的设备号。
    // btrfs 等的 st_dev 是匿名设备号，查不到时返回 None。
    sys_block_name(fs::metadata(mount_point).ok()?.dev())
}

/// 设备号 → /sys/dev/block/<major>:<minor> 指向的块设备名。
fn sys_block_name(dev: u64) -> Option<String> {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    let p = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")).ok()?;
    p.file_name().and_then(|n| n.to_str()).map(str::to_owned)
}

/// 递归找出块设备 `name` 占用的盘：分区归属其父盘；整盘计入自身，并按容量比例继续追溯 `slaves`。
fn resolve_owners(
    class_block: &Path,
    name: &str,
    weight: f64,
    depth: u8,
    out: &mut Vec<(String, f64)>,
) {
    if depth > 8 {
        return;
    }
    let Ok(real) = fs::canonicalize(class_block.join(name)) else {
        return;
    };
    if real.join("partition").exists() {
        if let Some(parent) = real
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
        {
            resolve_owners(class_block, parent, weight, depth + 1, out);
        }
        return;
    }
    match out.iter_mut().find(|(n, _)| n == name) {
        Some(e) => e.1 += weight,
        None => out.push((name.to_owned(), weight)),
    }
    let Ok(entries) = fs::read_dir(real.join("slaves")) else {
        return;
    };
    let slaves: Vec<(String, u64)> = entries
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_str()?.to_owned();
            let size = read_string(class_block.join(&n).join("size"))?
                .parse()
                .ok()?;
            Some((n, size))
        })
        .collect();
    let sum: u64 = slaves.iter().map(|s| s.1).sum();
    for (n, size) in &slaves {
        let share = if sum > 0 {
            *size as f64 / sum as f64
        } else {
            1.0 / slaves.len() as f64
        };
        resolve_owners(class_block, n, weight * share, depth + 1, out);
    }
}

fn block_info<'a>(blocks: &'a mut Vec<BlockInfo>, name: &[u8]) -> &'a BlockInfo {
    if let Some(i) = blocks.iter().position(|b| &*b.name == name) {
        return &blocks[i];
    }
    let sys = Path::new("/sys/block").join(std::ffi::OsStr::from_bytes(name));
    // 只统计整盘（/sys/block 下的条目），分区不单独列出。
    let include = sys.exists() && !name.starts_with(b"loop") && !name.starts_with(b"ram");
    let is_virtual = !sys.join("device").exists();
    // size 以 512 字节扇区为单位，与设备的逻辑扇区大小无关。
    let total = read_string(sys.join("size"))
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
        * 512;
    let model = read_string(sys.join("device/model")).unwrap_or_default();
    blocks.push(BlockInfo {
        name: name.into(),
        include,
        is_virtual,
        total,
        model,
    });
    blocks.last().unwrap()
}

impl DiskProbe for LinuxDisk {
    fn sample(&mut self, out: &mut Sink<'_, DiskSample>) -> Result<()> {
        if !self.mounts_loaded || self.mounts_changed() {
            self.reload_mounts()?;
        }

        self.used.clear();
        for m in &self.mounts {
            let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statvfs(m.c_path.as_ptr(), &mut st) } != 0 {
                continue;
            }
            let used = (st.f_blocks as u64).saturating_sub(st.f_bfree as u64) * st.f_frsize as u64;
            for (disk, w) in &m.owners {
                match self.used.iter_mut().find(|(n, _)| n == disk) {
                    Some(e) => e.1 += used as f64 * w,
                    None => self.used.push((disk.clone(), used as f64 * w)),
                }
            }
        }

        let data = self.diskstats.read()?;
        for line in lines(data) {
            let mut f = fields(line);
            let (Some(_), Some(_), Some(name)) = (f.next(), f.next(), f.next()) else {
                continue;
            };
            let info = block_info(&mut self.blocks, name);
            if !info.include {
                continue;
            }
            // reads, reads_merged, sectors_read, ms_read, writes, writes_merged,
            // sectors_written, ms_write, in_flight, io_ticks_ms ...
            let mut v = [0u64; 10];
            for (slot, x) in v.iter_mut().zip(f) {
                *slot = parse_u64(x);
            }
            let used = self
                .used
                .iter()
                .find(|(n, _)| n.as_bytes() == name)
                .map_or(0, |(_, u)| *u as u64);
            let d = out.push();
            set_bytes(&mut d.name, name);
            set_str(&mut d.model, &info.model);
            d.is_virtual = info.is_virtual;
            d.total = info.total;
            d.used = used.min(info.total);
            d.read_ops = v[0];
            d.read_bytes = v[2] * 512; // diskstats 扇区固定为 512 字节
            d.write_ops = v[4];
            d.write_bytes = v[6] * 512;
            d.busy_ms = v[9];
        }
        Ok(())
    }
}

/// 解码 /proc/mounts 中的八进制转义（如 `\040` 表示空格）。
fn unescape(b: &[u8]) -> String {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn unescapes_mount_paths() {
        assert_eq!(unescape(br"/mnt/my\040disk"), "/mnt/my disk");
        assert_eq!(unescape(br"/a\"), "/a\\");
    }

    /// 在临时目录里搭一个迷你 sysfs：
    /// sda(1000) → sda1, sda2；sdb(1000) → sdb1；dm-0 由 sda2(300) + sdb1(100) 组成（LVM）。
    #[test]
    fn resolves_partitions_and_lvm() {
        let root = std::env::temp_dir().join(format!("motion-sysfs-{}", std::process::id()));
        let devices = root.join("devices");
        let class = root.join("class_block");
        fs::create_dir_all(&class).unwrap();
        let mk = |path: &Path, name: &str, size: u64, part: bool| {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("size"), size.to_string()).unwrap();
            if part {
                fs::write(path.join("partition"), "1").unwrap();
            }
            symlink(path, class.join(name)).unwrap();
        };
        let sda = devices.join("pci/block/sda");
        let sdb = devices.join("pci/block/sdb");
        let dm = devices.join("virtual/block/dm-0");
        mk(&sda, "sda", 1000, false);
        mk(&sda.join("sda1"), "sda1", 100, true);
        mk(&sda.join("sda2"), "sda2", 300, true);
        mk(&sdb, "sdb", 1000, false);
        mk(&sdb.join("sdb1"), "sdb1", 100, true);
        mk(&dm, "dm-0", 400, false);
        fs::create_dir_all(dm.join("slaves")).unwrap();
        symlink(sda.join("sda2"), dm.join("slaves/sda2")).unwrap();
        symlink(sdb.join("sdb1"), dm.join("slaves/sdb1")).unwrap();

        let mut out = Vec::new();
        resolve_owners(&class, "sda1", 1.0, 0, &mut out);
        assert_eq!(out, [("sda".to_owned(), 1.0)]);

        out.clear();
        resolve_owners(&class, "dm-0", 1.0, 0, &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0)); // readdir 顺序不固定
        assert_eq!(
            out,
            [
                ("dm-0".to_owned(), 1.0),
                ("sda".to_owned(), 0.75),
                ("sdb".to_owned(), 0.25)
            ]
        );

        fs::remove_dir_all(root).unwrap();
    }
}
