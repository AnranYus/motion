//! procfs/sysfs 读取与零分配解析工具。

use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, RawFd};
use std::os::unix::fs::FileExt;
use std::path::Path;

/// 长期打开的多行 procfs 文件（如 `/proc/stat`、`/proc/self/mounts`）。
/// 每次 `read` 用 pread 从偏移 0 读至 EOF，缓冲区复用。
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

    pub fn raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

/// 轻量单值 sysfs 属性文件：无堆缓冲，使用 64 字节栈数组读取单个整数值。
pub struct SysfsAttr {
    file: File,
}

impl SysfsAttr {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            file: File::open(path)?,
        })
    }

    fn read_bytes<'a>(&self, buf: &'a mut [u8; 64]) -> Option<&'a [u8]> {
        loop {
            match self.file.read_at(buf, 0) {
                Ok(n) => return Some(buf[..n].trim_ascii()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    pub fn read_u64(&self) -> Option<u64> {
        let mut buf = [0u8; 64];
        try_parse_u64(self.read_bytes(&mut buf)?)
    }

    pub fn read_i64(&self) -> Option<i64> {
        let mut buf = [0u8; 64];
        try_parse_i64(self.read_bytes(&mut buf)?)
    }
}

/// 从偏移 0 读完整个文件到 `buf`，返回长度。
///
/// Linux procfs `seq_file` 每次读取最多填满一个 4 KiB 内部页并在行边界处短读，
/// 因此必须循环读取直至返回 `Ok(0)`（真正 EOF），不能把短读误判为 EOF。
pub fn read_all_at(file: &File, buf: &mut Vec<u8>) -> io::Result<usize> {
    if buf.is_empty() {
        buf.resize(4096, 0);
    }
    let mut len = 0;
    loop {
        if len == buf.len() {
            buf.resize(buf.len() * 2, 0);
        }
        match file.read_at(&mut buf[len..], len as u64) {
            Ok(0) => return Ok(len),
            Ok(n) => len += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// 相对目录 fd 打开文件。
pub fn open_at(dir: BorrowedFd<'_>, path: &CStr) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            path.as_ptr(),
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

/// 解析前导十进制数字，遇到非数字停止（用于 procfs 表中已知为数字的列）。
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

/// 将迭代器中的前 `N` 个字段解析为 `u64`（不足补 0）。
pub fn parse_u64_fields<'a, const N: usize>(it: impl Iterator<Item = &'a [u8]>) -> [u64; N] {
    let mut v = [0u64; N];
    for (slot, x) in v.iter_mut().zip(it) {
        *slot = parse_u64(x);
    }
    v
}

/// 严格解析整段无符号十进制整数：至少一位数字、不含非法字符、无溢出。
pub fn try_parse_u64(b: &[u8]) -> Option<u64> {
    if b.is_empty() {
        return None;
    }
    let mut v = 0u64;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((c - b'0') as u64)?;
    }
    Some(v)
}

/// 严格解析整段有符号十进制整数，正确处理 `i64::MIN` 且无溢出。
pub fn try_parse_i64(b: &[u8]) -> Option<i64> {
    std::str::from_utf8(b).ok()?.parse::<i64>().ok()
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
        assert_eq!(try_parse_u64(b"12345"), Some(12345));
        assert_eq!(try_parse_u64(b""), None);
        assert_eq!(try_parse_u64(b"N/A"), None);
        assert_eq!(try_parse_i64(b"-42"), Some(-42));
        assert_eq!(try_parse_i64(b"-9223372036854775808"), Some(i64::MIN));
        assert_eq!(try_parse_i64(b""), None);
        assert_eq!(
            fields(b"  a  bb\tc ").collect::<Vec<_>>(),
            [&b"a"[..], b"bb", b"c"]
        );
    }

    #[test]
    fn read_all_at_reads_multi_page_proc_file() {
        let dir = std::env::temp_dir().join(format!("motion-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big");
        let payload: Vec<u8> = (0..10_000).map(|i| b'a' + (i % 26) as u8).collect();
        std::fs::write(&path, &payload).unwrap();
        let f = File::open(&path).unwrap();
        let mut buf = Vec::new();
        let n = read_all_at(&f, &mut buf).unwrap();
        assert_eq!(n, payload.len());
        assert_eq!(&buf[..n], &payload[..]);

        // 真实 /proc/self/mounts（通常超过 4 KiB 且每次 pread 会短读）也应读全。
        if let Ok(expected) = std::fs::read("/proc/self/mounts")
            && let Ok(mut pf) = ProcFile::open("/proc/self/mounts")
        {
            let got = pf.read().unwrap();
            // 内容可能微调，但绝不应在 ~4096 字节处被截断。
            assert!(
                got.len() + 512 >= expected.len(),
                "got {} vs expected {}",
                got.len(),
                expected.len()
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sysfs_attr_rejects_empty_and_garbage() {
        let dir = std::env::temp_dir().join(format!("motion-sysfs-attr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("val");
        std::fs::write(&path, "42000\n").unwrap();
        let attr = SysfsAttr::open(&path).unwrap();
        assert_eq!(attr.read_u64(), Some(42000));
        assert_eq!(attr.read_i64(), Some(42000));
        std::fs::write(&path, "-1\n").unwrap();
        assert_eq!(attr.read_u64(), None);
        assert_eq!(attr.read_i64(), Some(-1));
        std::fs::write(&path, "").unwrap();
        assert_eq!(attr.read_u64(), None);
        assert_eq!(attr.read_i64(), None);
        std::fs::write(&path, "N/A\n").unwrap();
        assert_eq!(attr.read_u64(), None);
        assert_eq!(attr.read_i64(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
