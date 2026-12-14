use std::io;

use super::util::*;
use crate::device::MemoryProbe;
use crate::error::Result;
use crate::model::MemorySample;

pub struct LinuxMemory {
    meminfo: ProcFile,
}

impl LinuxMemory {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            meminfo: ProcFile::open("/proc/meminfo")?,
        })
    }
}

impl MemoryProbe for LinuxMemory {
    fn sample(&mut self, out: &mut MemorySample) -> Result<()> {
        let data = self.meminfo.read()?;
        let mut available = None;
        for line in lines(data) {
            let Some(colon) = line.iter().position(|&c| c == b':') else {
                continue;
            };
            let v = parse_u64(line[colon + 1..].trim_ascii_start()) * 1024;
            match &line[..colon] {
                b"MemTotal" => out.total = v,
                b"MemFree" => out.free = v,
                b"MemAvailable" => available = Some(v),
                b"Buffers" => out.buffers = v,
                b"Cached" => out.cached = v,
                b"SwapTotal" => out.swap_total = v,
                b"SwapFree" => out.swap_free = v,
                _ => {}
            }
        }
        // 3.14 之前的内核没有 MemAvailable。
        out.available = available.unwrap_or(out.free + out.buffers + out.cached);
        Ok(())
    }
}
