use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::util::*;
use crate::device::{NetworkProbe, Sink};
use crate::error::Result;
use crate::model::NetworkSample;

struct NetMeta {
    name: Box<[u8]>,
    is_virtual: bool,
    speed: Option<SysfsAttr>,
    seen: bool,
}

pub struct LinuxNetwork {
    dev: ProcFile,
    /// 活跃接口缓存（虚拟性判定 + 物理网卡 speed 文件句柄），每轮裁剪已消失的接口。
    meta: Vec<NetMeta>,
}

impl LinuxNetwork {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            dev: ProcFile::open("/proc/net/dev")?,
            meta: Vec::new(),
        })
    }
}

impl NetworkProbe for LinuxNetwork {
    fn sample(&mut self, out: &mut Sink<'_, NetworkSample>) -> Result<()> {
        let data = self.dev.read()?;
        for m in &mut self.meta {
            m.seen = false;
        }
        // 前两行是表头。
        for line in lines(data).skip(2) {
            let Some(colon) = line.iter().position(|&c| c == b':') else {
                continue;
            };
            let name = line[..colon].trim_ascii();
            // rx: bytes packets errs drop fifo frame compressed multicast | tx: bytes packets errs ...
            let v: [u64; 11] = parse_u64_fields(fields(&line[colon + 1..]));
            let is_loopback = name == b"lo";

            let idx = match self.meta.iter().position(|m| &*m.name == name) {
                Some(i) => i,
                None => {
                    let sys = Path::new("/sys/class/net").join(OsStr::from_bytes(name));
                    let is_virtual = !sys.join("device").exists();
                    let speed = (!is_loopback && !is_virtual)
                        .then(|| SysfsAttr::open(sys.join("speed")).ok())
                        .flatten();
                    self.meta.push(NetMeta {
                        name: name.into(),
                        is_virtual,
                        speed,
                        seen: true,
                    });
                    self.meta.len() - 1
                }
            };
            let m = &mut self.meta[idx];
            m.seen = true;
            // 内核对未协商/未知速率的网卡返回 -1（或 EINVAL / u32::MAX），仅接受正的有限值。
            let speed_mbps = m
                .speed
                .as_ref()
                .and_then(SysfsAttr::read_i64)
                .filter(|&s| s > 0 && s < u32::MAX as i64)
                .map(|s| s as u32);

            let n = out.push();
            set_bytes(&mut n.name, name);
            n.is_loopback = is_loopback;
            n.is_virtual = m.is_virtual;
            n.speed_mbps = speed_mbps;
            n.rx_bytes = v[0];
            n.rx_packets = v[1];
            n.rx_errors = v[2];
            n.tx_bytes = v[8];
            n.tx_packets = v[9];
            n.tx_errors = v[10];
        }
        self.meta.retain(|m| m.seen);
        Ok(())
    }
}
