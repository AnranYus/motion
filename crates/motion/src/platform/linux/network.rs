use std::io;
use std::path::Path;

use super::util::*;
use crate::device::{NetworkProbe, Sink};
use crate::error::Result;
use crate::model::NetworkSample;

pub struct LinuxNetwork {
    dev: ProcFile,
    /// 接口名 -> 是否虚拟接口（首次出现时查询 sysfs 一次）。
    virtual_cache: Vec<(Box<[u8]>, bool)>,
}

impl LinuxNetwork {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            dev: ProcFile::open("/proc/net/dev")?,
            virtual_cache: Vec::new(),
        })
    }
}

impl NetworkProbe for LinuxNetwork {
    fn sample(&mut self, out: &mut Sink<'_, NetworkSample>) -> Result<()> {
        let data = self.dev.read()?;
        // 前两行是表头。
        for line in lines(data).skip(2) {
            let Some(colon) = line.iter().position(|&c| c == b':') else {
                continue;
            };
            let name = line[..colon].trim_ascii();
            // rx: bytes packets errs drop fifo frame compressed multicast | tx: bytes packets errs ...
            let mut v = [0u64; 11];
            for (slot, x) in v.iter_mut().zip(fields(&line[colon + 1..])) {
                *slot = parse_u64(x);
            }

            let is_virtual = match self.virtual_cache.iter().find(|(n, _)| &**n == name) {
                Some(&(_, v)) => v,
                None => {
                    let p = Path::new("/sys/class/net")
                        .join(&*String::from_utf8_lossy(name))
                        .join("device");
                    let v = !p.exists();
                    self.virtual_cache.push((name.into(), v));
                    v
                }
            };

            let n = out.push();
            set_bytes(&mut n.name, name);
            n.is_loopback = name == b"lo";
            n.is_virtual = is_virtual;
            n.rx_bytes = v[0];
            n.rx_packets = v[1];
            n.rx_errors = v[2];
            n.tx_bytes = v[8];
            n.tx_packets = v[9];
            n.tx_errors = v[10];
        }
        Ok(())
    }
}
