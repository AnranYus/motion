//! 进程采集。
//!
//! - 用 getdents64 直接扫描 /proc，避免 `read_dir` 每个条目一次堆分配；
//! - 用 openat 相对 /proc 目录 fd 打开 `<pid>/stat`，省去绝对路径解析；
//! - 默认每个进程只读一个文件（stat），cmdline/uid/io 按需开启。

use std::ffi::CStr;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::MetadataExt;

use super::util::*;
use crate::device::{ProcessProbe, Sink};
use crate::error::Result;
use crate::model::{ProcessFields, ProcessSample, ProcessState};

struct ProcReader {
    proc_dir: File,
    path: Vec<u8>,
    buf: Vec<u8>,
}

impl ProcReader {
    /// 打开 `/proc/<pid>/<leaf>` 并整读到 `self.buf`。
    fn read(&mut self, pid: u32, leaf: &[u8]) -> io::Result<(File, usize)> {
        self.path.clear();
        let _ = write!(self.path, "{pid}/");
        self.path.extend_from_slice(leaf);
        self.path.push(0);
        let cpath = CStr::from_bytes_with_nul(&self.path)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid proc path"))?;
        let f = open_at(self.proc_dir.as_fd(), cpath)?;
        let n = read_all_at(&f, &mut self.buf)?;
        Ok((f, n))
    }
}

pub struct LinuxProcesses {
    reader: ProcReader,
    dents: Vec<u8>,
    pids: Vec<u32>,
    ns_per_tick: u64,
    page_size: u64,
}

impl LinuxProcesses {
    pub fn open(page_size: u64) -> io::Result<Self> {
        let clk_tck = sysconf(libc::_SC_CLK_TCK).unwrap_or(100);
        Ok(Self {
            reader: ProcReader {
                proc_dir: File::open("/proc")?,
                path: Vec::with_capacity(32),
                buf: vec![0; 1024],
            },
            dents: vec![0; 32 * 1024],
            pids: Vec::with_capacity(512),
            ns_per_tick: 1_000_000_000 / clk_tck,
            page_size,
        })
    }

    fn scan_pids(&mut self) -> io::Result<()> {
        self.pids.clear();
        let fd = self.reader.proc_dir.as_raw_fd();
        if unsafe { libc::lseek(fd, 0, libc::SEEK_SET) } < 0 {
            return Err(io::Error::last_os_error());
        }
        loop {
            let n = unsafe {
                libc::syscall(
                    libc::SYS_getdents64,
                    fd,
                    self.dents.as_mut_ptr(),
                    self.dents.len(),
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            if n == 0 {
                return Ok(());
            }
            // struct linux_dirent64 { u64 d_ino; i64 d_off; u16 d_reclen; u8 d_type; char d_name[]; }
            let buf = &self.dents[..n as usize];
            let mut off = 0;
            while off + 19 <= buf.len() {
                let reclen = u16::from_ne_bytes([buf[off + 16], buf[off + 17]]) as usize;
                if reclen == 0 {
                    break;
                }
                if buf[off + 18] == libc::DT_DIR {
                    let name = &buf[off + 19..off + reclen];
                    let name = &name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())];
                    if !name.is_empty() && name.iter().all(u8::is_ascii_digit) {
                        self.pids.push(parse_u64(name) as u32);
                    }
                }
                off += reclen;
            }
        }
    }
}

impl ProcessProbe for LinuxProcesses {
    fn sample(&mut self, fields: ProcessFields, out: &mut Sink<'_, ProcessSample>) -> Result<()> {
        self.scan_pids()?;

        for &pid in &self.pids {
            // 进程可能在扫描后退出，任何读取失败都静默跳过。
            let Ok((stat_file, n)) = self.reader.read(pid, b"stat") else {
                continue;
            };
            let p = out.push();
            if !parse_stat(&self.reader.buf[..n], p, self.ns_per_tick, self.page_size) {
                out.pop();
                continue;
            }

            if fields.contains(ProcessFields::USER) {
                // /proc/<pid> 下的文件属主即进程的有效 uid，对已打开的 fd 做 fstat 即可。
                p.uid = stat_file.metadata().ok().map(|m| m.uid());
            }
            drop(stat_file);

            if fields.contains(ProcessFields::CMDLINE)
                && let Ok((_, n)) = self.reader.read(pid, b"cmdline")
            {
                // 参数以 NUL 分隔；去掉结尾 NUL 后替换为空格。内核线程的 cmdline 为空。
                let raw = &mut self.reader.buf[..n];
                let end = raw.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1);
                for c in &mut raw[..end] {
                    if *c == 0 {
                        *c = b' ';
                    }
                }
                p.cmdline.push_str(&String::from_utf8_lossy(&raw[..end]));
            }

            if fields.contains(ProcessFields::IO)
                && let Ok((_, n)) = self.reader.read(pid, b"io")
            {
                for line in lines(&self.reader.buf[..n]) {
                    if let Some(v) = line.strip_prefix(b"read_bytes: ") {
                        p.io_read_bytes = Some(parse_u64(v));
                    } else if let Some(v) = line.strip_prefix(b"write_bytes: ") {
                        p.io_write_bytes = Some(parse_u64(v));
                    }
                }
            }
        }
        Ok(())
    }
}

/// 解析 `/proc/<pid>/stat`：`pid (comm) state ppid ...`。comm 可能含空格和括号，以最后一个 `)` 为界。
fn parse_stat(data: &[u8], p: &mut ProcessSample, ns_per_tick: u64, page_size: u64) -> bool {
    let (Some(open), Some(close)) = (
        data.iter().position(|&c| c == b'('),
        data.iter().rposition(|&c| c == b')'),
    ) else {
        return false;
    };
    if close < open {
        return false;
    }

    let mut f = [&b""[..]; 22];
    let mut count = 0;
    for (slot, x) in f.iter_mut().zip(fields(&data[close + 1..])) {
        *slot = x;
        count += 1;
    }
    if count < 22 {
        return false;
    }

    p.pid = parse_u64(data[..open].trim_ascii()) as u32;
    set_bytes(&mut p.name, &data[open + 1..close]);
    // 相对 `)` 之后的字段下标：0 state, 1 ppid, 11 utime, 12 stime,
    // 17 num_threads, 19 starttime, 20 vsize, 21 rss(pages)
    p.state = match f[0].first() {
        Some(b'R') => ProcessState::Running,
        Some(b'S') => ProcessState::Sleeping,
        Some(b'D') => ProcessState::DiskSleep,
        Some(b'T' | b't') => ProcessState::Stopped,
        Some(b'Z') => ProcessState::Zombie,
        Some(b'I') => ProcessState::Idle,
        Some(b'X' | b'x') => ProcessState::Dead,
        _ => ProcessState::Unknown,
    };
    p.ppid = parse_u64(f[1]) as u32;
    p.user_time = parse_u64(f[11]) * ns_per_tick;
    p.system_time = parse_u64(f[12]) * ns_per_tick;
    p.threads = parse_u64(f[17]) as u32;
    p.start_time = parse_u64(f[19]) * ns_per_tick;
    p.memory_virtual = parse_u64(f[20]);
    p.memory_rss = parse_u64(f[21]) * page_size;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stat_with_tricky_comm() {
        let line = b"4242 (my (evil) proc) S 1 4242 4242 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 3 0 12345 104857600 2560 18446744073709551615";
        let mut p = ProcessSample::default();
        assert!(parse_stat(line, &mut p, 10_000_000, 4096));
        assert_eq!(p.pid, 4242);
        assert_eq!(p.ppid, 1);
        assert_eq!(p.name, "my (evil) proc");
        assert_eq!(p.state, ProcessState::Sleeping);
        assert_eq!(p.user_time, 2_500_000_000);
        assert_eq!(p.system_time, 500_000_000);
        assert_eq!(p.threads, 3);
        assert_eq!(p.memory_rss, 2560 * 4096);
    }
}
