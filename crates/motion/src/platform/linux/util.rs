//! procfs/sysfs 读取与零分配解析工具。

use std::ffi::c_char;
use std::fs::File;
use std::io;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::fs::FileExt;
use std::path::Path;

/// 长期打开的 procfs/sysfs 文件。每次 `read` 用 pread(offset=0) 读取最新内容，
/// 省去每轮 open/close，缓冲区复用。
pub struct ProcFile {
    file: File,
    buf: Vec<u8>,
}

impl ProcFile {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            file: File::open(path)?,
            buf: Vec::new(),
        })
    }

    pub fn read(&mut self) -> io::Result<&[u8]> {
        let n = read_all_at(&self.file, &mut self.buf)?;
        Ok(&self.buf[..n])
    }

    pub fn read_u64(&mut self) -> io::Result<u64> {
        self.read().map(|b| parse_u64(b.trim_ascii()))
    }

    pub fn read_i64(&mut self) -> io::Result<i64> {
        self.read().map(|b| parse_i64(b.trim_ascii()))
    }

    pub fn raw_fd(&self) -> RawFd {
        use std::os::fd::AsRawFd;
        self.file.as_raw_fd()
    }
}

/// 从偏移 0 读完整个文件到 `buf`，返回长度。
///
/// procfs（seq_file）与 sysfs 在一次 read 中会尽量填满缓冲区，因此短读即视为 EOF，
/// 每个文件通常只需一次系统调用。
pub fn read_all_at(file: &File, buf: &mut Vec<u8>) -> io::Result<usize> {
    if buf.is_empty() {
        buf.resize(4096, 0);
    }
    let mut len = 0;
    loop {
        if len == buf.len() {
            buf.resize(buf.len() * 2, 0);
        }
        let want = buf.len() - len;
        match file.read_at(&mut buf[len..], len as u64) {
            Ok(n) => {
                len += n;
                if n < want {
                    return Ok(len);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// 相对目录 fd 打开文件。`path` 必须以 NUL 结尾。
pub fn open_at(dir: RawFd, path: &[u8]) -> io::Result<File> {
    debug_assert_eq!(path.last(), Some(&0));
    let fd = unsafe {
        libc::openat(
            dir,
            path.as_ptr() as *const c_char,
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOCTTY,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

/// 初始化阶段使用的便捷读取（允许分配）。
pub fn read_string(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
}

pub fn lines(b: &[u8]) -> impl Iterator<Item = &[u8]> {
    b.split(|&c| c == b'\n').filter(|l| !l.is_empty())
}

pub fn fields(b: &[u8]) -> impl Iterator<Item = &[u8]> {
    b.split(|c| c.is_ascii_whitespace())
        .filter(|f| !f.is_empty())
}

/// 解析前导十进制数字，遇到非数字停止。
pub fn parse_u64(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &c in b {
        if !c.is_ascii_digit() {
            break;
        }
        v = v.wrapping_mul(10).wrapping_add((c - b'0') as u64);
    }
    v
}

pub fn parse_i64(b: &[u8]) -> i64 {
    match b.split_first() {
        Some((b'-', rest)) => -(parse_u64(rest) as i64),
        _ => parse_u64(b) as i64,
    }
}

pub fn parse_f32(b: &[u8]) -> Option<f32> {
    std::str::from_utf8(b).ok()?.parse().ok()
}

/// 原地覆写字符串（字节可能不是合法 UTF-8，例如进程名）。
pub fn set_bytes(dst: &mut String, src: &[u8]) {
    crate::device::set_str(dst, &String::from_utf8_lossy(src));
}

pub fn sysconf(name: libc::c_int) -> Option<u64> {
    let v = unsafe { libc::sysconf(name) };
    (v > 0).then_some(v as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numbers() {
        assert_eq!(parse_u64(b"12345 kB"), 12345);
        assert_eq!(parse_i64(b"-42"), -42);
        assert_eq!(
            fields(b"  a  bb\tc ").collect::<Vec<_>>(),
            [&b"a"[..], b"bb", b"c"]
        );
    }
}
