//! 平台无关的调度层：双缓冲 + 差分计算。
//!
//! 每种资源各自保存「上一次 / 本次」两份采样，刷新时交换缓冲区并原地覆写，
//! 稳态零分配。各资源独立计时，因此可以用不同频率刷新而不影响速率计算。

use std::mem;
use std::time::Instant;

use crate::device::*;
use crate::error::{Error, Result};
use crate::model::*;
use crate::tree::ProcessTree;

struct Series<T> {
    prev: T,
    cur: T,
    prev_at: Option<Instant>,
    cur_at: Option<Instant>,
}

impl<T: Default> Default for Series<T> {
    fn default() -> Self {
        Self {
            prev: T::default(),
            cur: T::default(),
            prev_at: None,
            cur_at: None,
        }
    }
}

impl<T> Series<T> {
    fn update(&mut self, f: impl FnOnce(&mut T) -> Result<()>) -> Result<()> {
        mem::swap(&mut self.prev, &mut self.cur);
        let now = Instant::now();
        match f(&mut self.cur) {
            Ok(()) => {
                self.prev_at = self.cur_at;
                self.cur_at = Some(now);
                Ok(())
            }
            Err(e) => {
                // 换回上一次的有效数据；被部分覆写的旧缓冲区作废，下一轮之前不计算速率。
                mem::swap(&mut self.prev, &mut self.cur);
                self.prev_at = None;
                Err(e)
            }
        }
    }

    fn current(&self) -> Option<&T> {
        self.cur_at.map(|_| &self.cur)
    }

    /// `(本次, 上一次, 间隔秒数)`
    fn pair(&self) -> Option<(&T, &T, f64)> {
        let dt = self.cur_at?.duration_since(self.prev_at?).as_secs_f64();
        (dt > 0.0).then_some((&self.cur, &self.prev, dt))
    }
}

impl<T: Reset> Series<T> {
    fn update_reset(&mut self, f: impl FnOnce(&mut T) -> Result<()>) -> Result<()> {
        self.update(|slot| {
            slot.reset();
            f(slot)
        })
    }
}

impl<T> Series<Vec<T>> {
    /// 遍历当前列表并与上一轮按名称匹配：产出 `(当前项, Option<(上一轮项, 间隔秒数)>)`。
    fn iter_matched(&self, key: fn(&T) -> &str) -> impl Iterator<Item = (&T, Option<(&T, f64)>)> {
        let pair = self.pair();
        let cur = self.current().map_or(&[][..], |v| v.as_slice());
        cur.iter().enumerate().map(move |(i, s)| {
            let prev =
                pair.and_then(|(_, prev, dt)| match_by_name(prev, i, key(s), key).map(|p| (p, dt)));
            (s, prev)
        })
    }
}
/// 一次刷新的结果。
#[derive(Debug, Default)]
pub struct RefreshReport {
    pub updated: Refresh,
    /// 出错的资源及原因（正常情况下为空，不分配内存）。
    pub errors: Vec<(Refresh, Error)>,
}

impl RefreshReport {
    fn record(&mut self, what: Refresh, r: Result<()>) {
        match r {
            Ok(()) => self.updated |= what,
            Err(e) => self.errors.push((what, e)),
        }
    }
}

pub struct Monitor<D: Device> {
    device: D,
    process_fields: ProcessFields,
    cpu: Series<CpuSample>,
    memory: Series<MemorySample>,
    disks: Series<Vec<DiskSample>>,
    networks: Series<Vec<NetworkSample>>,
    gpus: Series<Vec<GpuSample>>,
    processes: Series<Vec<ProcessSample>>,
    tree: ProcessTree,
}

impl<D: Device> Monitor<D> {
    pub fn new(device: D) -> Self {
        Self {
            device,
            process_fields: ProcessFields::empty(),
            cpu: Series::default(),
            memory: Series::default(),
            disks: Series::default(),
            networks: Series::default(),
            gpus: Series::default(),
            processes: Series::default(),
            tree: ProcessTree::default(),
        }
    }

    pub fn system(&self) -> &System {
        self.device.system()
    }

    pub fn capabilities(&self) -> Refresh {
        self.device.capabilities()
    }

    pub fn interface_addresses(&self) -> Vec<InterfaceAddr> {
        self.device.interface_addresses()
    }

    pub fn device(&self) -> &D {
        &self.device
    }

    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    pub fn register_gpu(&mut self, probe: Box<dyn GpuProbe>) {
        self.device.register_gpu(probe);
    }

    pub fn set_process_fields(&mut self, fields: ProcessFields) {
        self.process_fields = fields;
    }

    /// 刷新指定资源。单个资源失败不影响其他资源。
    pub fn refresh(&mut self, what: Refresh) -> RefreshReport {
        let mut report = RefreshReport::default();
        let dev = &mut self.device;

        if what.contains(Refresh::CPU)
            && let Some(p) = dev.cpu()
        {
            report.record(Refresh::CPU, self.cpu.update_reset(|o| p.sample(o)));
        }
        if what.contains(Refresh::MEMORY)
            && let Some(p) = dev.memory()
        {
            report.record(Refresh::MEMORY, self.memory.update_reset(|o| p.sample(o)));
        }
        if what.contains(Refresh::DISKS)
            && let Some(p) = dev.disk()
        {
            let r = self.disks.update(|v| p.sample(&mut Sink::new(v)));
            report.record(Refresh::DISKS, r);
        }
        if what.contains(Refresh::NETWORKS)
            && let Some(p) = dev.network()
        {
            let r = self.networks.update(|v| p.sample(&mut Sink::new(v)));
            report.record(Refresh::NETWORKS, r);
        }
        if what.contains(Refresh::GPUS) {
            let probes = dev.gpus();
            if !probes.is_empty() {
                let mut errs = Vec::new();
                let mut ok_count = 0usize;
                let r = self.gpus.update(|v| {
                    let mut sink = Sink::new(v);
                    for g in probes.iter_mut() {
                        let mark = sink.len();
                        // 一个厂商后端失败不影响其他 GPU，并回滚该后端中途写入的不完整条目。
                        match g.sample(&mut sink) {
                            Ok(()) => ok_count += 1,
                            Err(e) => {
                                sink.truncate(mark);
                                errs.push(e);
                            }
                        }
                    }
                    if ok_count == 0 && !errs.is_empty() {
                        return Err(errs.remove(0));
                    }
                    Ok(())
                });
                report.record(Refresh::GPUS, r);
                for e in errs {
                    report.errors.push((Refresh::GPUS, e));
                }
            }
        }
        if what.contains(Refresh::PROCESSES)
            && let Some(p) = dev.process()
        {
            let fields = self.process_fields;
            let r = self.processes.update(|v| {
                p.sample(fields, &mut Sink::new(v))?;
                if !v.is_sorted_by_key(|p| p.pid) {
                    v.sort_unstable_by_key(|p| p.pid);
                }
                Ok(())
            });
            if r.is_ok() {
                self.tree.rebuild(&self.processes.cur);
            }
            report.record(Refresh::PROCESSES, r);
        }
        report
    }

    // ----------------------------- CPU -----------------------------

    pub fn cpu(&self) -> Option<&CpuSample> {
        self.cpu.current()
    }

    /// 总 CPU 占用率（%），需至少两次刷新。
    pub fn cpu_usage(&self) -> Option<f32> {
        let (cur, prev, _) = self.cpu.pair()?;
        Some(cur.total.usage_since(&prev.total))
    }

    /// 每个逻辑核的占用率（%）。
    pub fn core_usage(&self) -> impl Iterator<Item = f32> + '_ {
        self.cpu.pair().into_iter().flat_map(|(cur, prev, _)| {
            cur.cores
                .iter()
                .enumerate()
                .map(|(i, c)| prev.cores.get(i).map_or(0.0, |p| c.usage_since(p)))
        })
    }

    // ---------------------------- 内存 ----------------------------

    pub fn memory(&self) -> Option<&MemorySample> {
        self.memory.current()
    }

    // ---------------------------- 磁盘 ----------------------------

    pub fn disks(&self) -> impl Iterator<Item = DiskView<'_>> + '_ {
        self.disks
            .iter_matched(|d| d.name.as_str())
            .map(|(s, prev)| DiskView {
                sample: s,
                read_rate: prev.map(|(p, dt)| rate(s.read_bytes, p.read_bytes, dt)),
                write_rate: prev.map(|(p, dt)| rate(s.write_bytes, p.write_bytes, dt)),
                busy_percent: prev
                    .map(|(p, dt)| (rate(s.busy_ms, p.busy_ms, dt) / 10.0).min(100.0) as f32),
            })
    }

    // ---------------------------- 网络 ----------------------------

    pub fn networks(&self) -> impl Iterator<Item = NetworkView<'_>> + '_ {
        self.networks
            .iter_matched(|n| n.name.as_str())
            .map(|(s, prev)| NetworkView {
                sample: s,
                rx_rate: prev.map(|(p, dt)| rate(s.rx_bytes, p.rx_bytes, dt)),
                tx_rate: prev.map(|(p, dt)| rate(s.tx_bytes, p.tx_bytes, dt)),
            })
    }

    // ----------------------------- GPU -----------------------------

    pub fn gpus(&self) -> &[GpuSample] {
        self.gpus.current().map_or(&[], |v| v.as_slice())
    }

    // ---------------------------- 进程 ----------------------------

    /// 按 pid 升序的原始进程列表；下标与 [`Self::process_tree`] 对应。
    pub fn process_list(&self) -> &[ProcessSample] {
        self.processes.current().map_or(&[], |v| v.as_slice())
    }

    pub fn process_tree(&self) -> &ProcessTree {
        &self.tree
    }

    /// 带 CPU 占用率与 I/O 速率的进程视图，O(n) 归并匹配上一轮采样。
    pub fn processes(&self) -> impl Iterator<Item = ProcessView<'_>> + '_ {
        let (prev, dt) = match self.processes.pair() {
            Some((_, prev, dt)) => (prev.as_slice(), Some(dt)),
            None => (&[][..], None),
        };
        let mut j = 0;
        self.process_list().iter().map(move |s| {
            while j < prev.len() && prev[j].pid < s.pid {
                j += 1;
            }
            let p = prev
                .get(j)
                .filter(|p| p.pid == s.pid && p.start_time == s.start_time);
            ProcessView::new(s, p, dt)
        })
    }

    /// 按下标获取单个进程视图（配合进程树使用），O(log n)。
    pub fn process(&self, idx: usize) -> Option<ProcessView<'_>> {
        let s = self.process_list().get(idx)?;
        let (p, dt) = match self.processes.pair() {
            Some((_, prev, dt)) => (
                prev.binary_search_by_key(&s.pid, |p| p.pid)
                    .ok()
                    .map(|j| &prev[j])
                    .filter(|p| p.start_time == s.start_time),
                Some(dt),
            ),
            None => (None, None),
        };
        Some(ProcessView::new(s, p, dt))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DiskView<'a> {
    pub sample: &'a DiskSample,
    /// bytes/s
    pub read_rate: Option<f64>,
    pub write_rate: Option<f64>,
    pub busy_percent: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
pub struct NetworkView<'a> {
    pub sample: &'a NetworkSample,
    /// bytes/s
    pub rx_rate: Option<f64>,
    pub tx_rate: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct ProcessView<'a> {
    pub sample: &'a ProcessSample,
    /// 相对单个逻辑核的占用率（多线程进程可超过 100%，与 top 一致）。
    pub cpu_percent: Option<f32>,
    pub io_read_rate: Option<f64>,
    pub io_write_rate: Option<f64>,
}

impl<'a> ProcessView<'a> {
    fn new(s: &'a ProcessSample, prev: Option<&ProcessSample>, dt: Option<f64>) -> Self {
        let Some((p, dt)) = prev.zip(dt) else {
            return Self {
                sample: s,
                cpu_percent: None,
                io_read_rate: None,
                io_write_rate: None,
            };
        };
        let cpu = s.cpu_time().saturating_sub(p.cpu_time()) as f64 / (dt * 1e9) * 100.0;
        let io = |a: Option<u64>, b: Option<u64>| a.zip(b).map(|(a, b)| rate(a, b, dt));
        Self {
            sample: s,
            cpu_percent: Some(cpu as f32),
            io_read_rate: io(s.io_read_bytes, p.io_read_bytes),
            io_write_rate: io(s.io_write_bytes, p.io_write_bytes),
        }
    }
}

fn rate(cur: u64, prev: u64, dt: f64) -> f64 {
    cur.saturating_sub(prev) as f64 / dt
}

/// 设备列表通常顺序稳定：先按相同下标匹配，失败再线性查找。
fn match_by_name<'a, T>(
    prev: &'a [T],
    i: usize,
    name: &str,
    key: impl Fn(&T) -> &str,
) -> Option<&'a T> {
    prev.get(i)
        .filter(|p| key(p) == name)
        .or_else(|| prev.iter().find(|p| key(p) == name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct MockCpu {
        step: u64,
        fail: bool,
    }
    impl CpuProbe for MockCpu {
        fn sample(&mut self, out: &mut CpuSample) -> Result<()> {
            if self.fail {
                return Err(Error::Parse("mock cpu error"));
            }
            self.step += 1;
            out.total = CpuTimes {
                user: self.step * 25,
                idle: self.step * 75,
                ..Default::default()
            };
            out.cores = vec![out.total];
            Ok(())
        }
    }

    struct MockProcs {
        step: u64,
    }
    impl ProcessProbe for MockProcs {
        fn sample(
            &mut self,
            _fields: ProcessFields,
            out: &mut Sink<'_, ProcessSample>,
        ) -> Result<()> {
            self.step += 1;
            let p1 = out.push();
            *p1 = ProcessSample {
                pid: 10,
                ppid: 1,
                name: "worker".into(),
                user_time: self.step * 500_000_000,
                start_time: 100,
                ..Default::default()
            };
            // pid 20 在第二次采样时复用（start_time 变化）
            let p2 = out.push();
            *p2 = ProcessSample {
                pid: 20,
                ppid: 1,
                name: "reused".into(),
                user_time: self.step * 100_000_000,
                start_time: self.step * 1000,
                ..Default::default()
            };
            Ok(())
        }
    }

    struct MockGpu {
        name: &'static str,
        fail: bool,
    }
    impl GpuProbe for MockGpu {
        fn sample(&mut self, out: &mut Sink<'_, GpuSample>) -> Result<()> {
            if self.fail {
                return Err(Error::Unsupported("mock gpu failure"));
            }
            let g = out.push();
            *g = GpuSample {
                name: self.name.into(),
                vendor: GpuVendor::Nvidia,
                utilization: Some(50.0),
                ..Default::default()
            };
            Ok(())
        }
    }

    struct MockDevice {
        system: System,
        cpu: MockCpu,
        procs: MockProcs,
        gpus: Vec<Box<dyn GpuProbe>>,
    }

    impl Device for MockDevice {
        type Cpu = MockCpu;
        type Memory = Never;
        type Disk = Never;
        type Network = Never;
        type Process = MockProcs;

        fn system(&self) -> &System {
            &self.system
        }
        fn capabilities(&self) -> Refresh {
            let mut c = Refresh::CPU | Refresh::PROCESSES;
            if !self.gpus.is_empty() {
                c |= Refresh::GPUS;
            }
            c
        }
        fn cpu(&mut self) -> Option<&mut MockCpu> {
            Some(&mut self.cpu)
        }
        fn memory(&mut self) -> Option<&mut Never> {
            None
        }
        fn disk(&mut self) -> Option<&mut Never> {
            None
        }
        fn network(&mut self) -> Option<&mut Never> {
            None
        }
        fn process(&mut self) -> Option<&mut MockProcs> {
            Some(&mut self.procs)
        }
        fn gpus(&mut self) -> &mut [Box<dyn GpuProbe>] {
            &mut self.gpus
        }
        fn register_gpu(&mut self, probe: Box<dyn GpuProbe>) {
            self.gpus.push(probe);
        }
    }

    fn mock_monitor() -> Monitor<MockDevice> {
        Monitor::new(MockDevice {
            system: System::default(),
            cpu: MockCpu {
                step: 0,
                fail: false,
            },
            procs: MockProcs { step: 0 },
            gpus: Vec::new(),
        })
    }

    #[test]
    fn computes_cpu_and_handles_error_rollback() {
        let mut m = mock_monitor();
        assert_eq!(m.capabilities(), Refresh::CPU | Refresh::PROCESSES);
        assert!(m.cpu_usage().is_none());

        m.refresh(Refresh::CPU);
        assert!(m.cpu_usage().is_none(), "needs two samples");

        std::thread::sleep(Duration::from_millis(2));
        m.refresh(Refresh::CPU);
        assert!((m.cpu_usage().unwrap() - 25.0).abs() < 0.01);

        // 出错后保留上一次采样，且不再给出失效的速率。
        m.device_mut().cpu.fail = true;
        let rep = m.refresh(Refresh::CPU);
        assert!(!rep.updated.contains(Refresh::CPU));
        assert_eq!(rep.errors.len(), 1);
        assert!(m.cpu().is_some());
        assert!(m.cpu_usage().is_none());
    }

    #[test]
    fn detects_pid_reuse_in_process_views() {
        let mut m = mock_monitor();
        m.refresh(Refresh::PROCESSES);
        std::thread::sleep(Duration::from_millis(5));
        m.refresh(Refresh::PROCESSES);

        let views: Vec<_> = m.processes().collect();
        assert_eq!(views.len(), 2);
        assert!(views[0].cpu_percent.is_some());
        assert!(
            views[1].cpu_percent.is_none(),
            "different start_time means PID was reused"
        );
    }

    #[test]
    fn gpu_failure_preserves_previous_sample() {
        let mut m = mock_monitor();
        m.register_gpu(Box::new(MockGpu {
            name: "GPU0",
            fail: false,
        }));
        let r = m.refresh(Refresh::GPUS);
        assert!(r.updated.contains(Refresh::GPUS));
        assert_eq!(m.gpus().len(), 1);

        // 全部 GPU probe 失败时，回滚并保留旧样本。
        m.device_mut().gpus = vec![Box::new(MockGpu {
            name: "GPU0",
            fail: true,
        })];
        let r = m.refresh(Refresh::GPUS);
        assert!(!r.updated.contains(Refresh::GPUS));
        assert_eq!(r.errors.len(), 1);
        assert_eq!(m.gpus().len(), 1);
        assert_eq!(m.gpus()[0].name, "GPU0");
    }

    #[test]
    fn gpu_partial_failure_rolls_back_and_reports_all_errors() {
        struct PartialFailGpu;
        impl GpuProbe for PartialFailGpu {
            fn sample(&mut self, out: &mut Sink<'_, GpuSample>) -> Result<()> {
                let g = out.push();
                g.name.push_str("partial-garbage");
                Err(Error::Parse("mid-sample fail"))
            }
        }

        let mut m = mock_monitor();
        // 直接通过 device_mut 注册也能立即反映在 capabilities() 中。
        m.device_mut().register_gpu(Box::new(MockGpu {
            name: "GPU0",
            fail: false,
        }));
        m.device_mut().register_gpu(Box::new(PartialFailGpu));
        m.device_mut().register_gpu(Box::new(MockGpu {
            name: "GPU2",
            fail: true,
        }));
        assert!(m.capabilities().contains(Refresh::GPUS));

        let r = m.refresh(Refresh::GPUS);
        assert!(r.updated.contains(Refresh::GPUS));
        assert_eq!(r.errors.len(), 2, "all failing probes must report errors");
        assert_eq!(m.gpus().len(), 1, "partial writes must be rolled back");
        assert_eq!(m.gpus()[0].name, "GPU0");
    }

    #[test]
    fn sink_resets_reused_slots_preserving_capacity() {
        let mut buf: Vec<GpuSample> = Vec::new();
        {
            let mut sink = Sink::new(&mut buf);
            let g = sink.push();
            g.name.push_str("long-gpu-name-for-capacity");
            g.temperature = Some(77.0);
            g.suspended = true;
        }
        let cap = buf[0].name.capacity();
        {
            let mut sink = Sink::new(&mut buf);
            let g = sink.push();
            assert!(g.name.is_empty());
            assert_eq!(g.name.capacity(), cap);
            assert!(g.temperature.is_none());
            assert!(!g.suspended);
        }
    }
}
