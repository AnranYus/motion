//! 单台主机的内存状态、字段清洗与视图构造。

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use motion_proto::*;

use super::{AgentDetailView, ProcessListView, Shared, StoreConfig};
use crate::db::AgentRecord;

const MAX_TAGS: usize = 8;
const MAX_TAG_CHARS: usize = 32;
const MAX_NAME_CHARS: usize = 64;
const MAX_IPS: usize = 16;

#[derive(Debug, Clone, Copy)]
pub(super) struct SparkPoint {
    pub t: u64,
    pub cpu: Option<f32>,
    pub gpu: Option<f32>,
}

pub(super) struct Agent {
    /// 数据库中的整数主键，指标表用它代替字符串 id 以节省空间。
    pub key: i64,
    pub agent_version: String,
    pub name: Option<String>,
    pub tags: Vec<String>,
    pub ips: Vec<String>,
    pub remote_addr: Option<String>,
    pub system: SystemInfo,
    pub registered_ms: u64,
    /// 最近一次收到消息的单调时钟时刻；重启恢复且距今已超过系统运行时长或离线阈值时为 `None`。
    pub last_seen: Option<Instant>,
    pub last_seen_ms: u64,
    pub last_seq: Option<u64>,
    pub latest: Option<Arc<Report>>,
    pub metrics: Option<SummaryMetrics>,
    pub spark: VecDeque<SparkPoint>,
    pub processes: Option<(u64, Arc<[ProcessMetrics]>)>,
    /// 最近一次广播出去的状态，用于发现「转为离线」。
    pub status: AgentStatus,
    /// 已被 `remove()`/`gc()` 删除；在途并发写入持锁后据此放弃，避免孤儿数据与主键冲突。
    pub removed: bool,
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

impl Agent {
    pub fn new(key: i64, now: Option<Instant>, now_ms: u64) -> Self {
        Self {
            key,
            agent_version: String::new(),
            name: None,
            tags: Vec::new(),
            ips: Vec::new(),
            remote_addr: None,
            system: SystemInfo::default(),
            registered_ms: now_ms,
            last_seen: now,
            last_seen_ms: now_ms,
            last_seq: None,
            latest: None,
            metrics: None,
            spark: VecDeque::new(),
            processes: None,
            status: AgentStatus::Online,
            removed: false,
        }
    }

    pub fn from_record(s: AgentRecord, cfg: &StoreConfig, now: Instant, now_ms: u64) -> Self {
        // 用墙钟时间差还原单调时钟：若已超过离线阈值或系统刚重启导致单调时钟下溢，
        // 明确置为 None（离线），避免把陈旧离线主机误判为在线或重置保留期。
        let ago_ms = now_ms.saturating_sub(s.last_seen_ms);
        let last_seen = (ago_ms <= cfg.offline_after_ms())
            .then(|| now.checked_sub(Duration::from_millis(ago_ms)))
            .flatten();
        let mut a = Self::new(s.key, last_seen, s.last_seen_ms);
        a.agent_version = s.agent_version;
        a.name = s.name;
        a.tags = s.tags;
        a.ips = s.ips;
        a.remote_addr = s.remote_addr;
        a.system = serde_json::from_str(&s.system_json).unwrap_or_default();
        a.registered_ms = s.registered_ms;
        a.status = AgentStatus::Offline;
        a
    }

    pub fn apply_hello(&mut self, hello: Hello, remote: Option<IpAddr>) {
        self.agent_version = truncate_chars(&hello.agent_version, 32);
        self.name = hello
            .name
            .map(|n| truncate_chars(n.trim(), MAX_NAME_CHARS))
            .filter(|n| !n.is_empty());
        self.tags.clear();
        for t in hello.tags {
            let t = truncate_chars(t.trim(), MAX_TAG_CHARS);
            if !t.is_empty() && !self.tags.contains(&t) && self.tags.len() < MAX_TAGS {
                self.tags.push(t);
            }
        }
        self.ips = hello
            .ips
            .into_iter()
            .filter(|ip| ip.parse::<IpAddr>().is_ok())
            .take(MAX_IPS)
            .collect();
        if let Some(r) = remote {
            self.remote_addr = Some(r.to_canonical().to_string());
        }
        self.system = hello.system;
        // agent 重启：序号状态重置；历史在数据库中，图表保持连续。
        self.last_seq = None;
    }

    pub fn apply_report(&mut self, mut report: Report, summary: SummaryMetrics, max_spark: usize) {
        if let Some(p) = report.processes.take()
            && self
                .processes
                .as_ref()
                .is_none_or(|(t, _)| *t <= report.timestamp_ms)
        {
            self.processes = Some((report.timestamp_ms, Arc::from(p)));
        }
        // 断线补发的旧上报只写入历史，不覆盖更新的卡片数据。
        if self
            .latest
            .as_ref()
            .is_none_or(|l| l.timestamp_ms <= report.timestamp_ms)
        {
            self.spark.push_back(SparkPoint {
                t: report.timestamp_ms,
                cpu: summary.cpu,
                gpu: summary.gpu,
            });
            self.metrics = Some(summary);
            // 断点会占位，多留一些余量。
            while self.spark.len() > max_spark * 2 {
                self.spark.pop_front();
            }
            self.latest = Some(Arc::new(report));
        }
    }

    pub fn display_name(&self, id: &str) -> String {
        self.name
            .clone()
            .or_else(|| (!self.system.hostname.is_empty()).then(|| self.system.hostname.clone()))
            .unwrap_or_else(|| id.to_owned())
    }

    pub fn record(&self, id: &str) -> AgentRecord {
        AgentRecord {
            key: self.key,
            id: id.to_owned(),
            agent_version: self.agent_version.clone(),
            name: self.name.clone(),
            tags: self.tags.clone(),
            ips: self.ips.clone(),
            remote_addr: self.remote_addr.clone(),
            system_json: serde_json::to_string(&self.system).unwrap_or_default(),
            registered_ms: self.registered_ms,
            last_seen_ms: self.last_seen_ms,
        }
    }

    pub fn is_online(&self, cfg: &StoreConfig, now: Instant) -> bool {
        self.last_seen.is_some_and(|t| {
            now.saturating_duration_since(t) <= Duration::from_millis(cfg.offline_after_ms())
        })
    }

    pub fn status(&self, cfg: &StoreConfig, now: Instant) -> AgentStatus {
        if !self.is_online(cfg, now) {
            return AgentStatus::Offline;
        }
        match &self.metrics {
            Some(m) => cfg.thresholds.evaluate(m),
            None => AgentStatus::Online,
        }
    }

    pub fn spark(&self, cfg: &StoreConfig) -> Spark {
        let n = cfg.spark_points();
        let gap = cfg.offline_after_ms();
        let has_gpu = self.latest.as_ref().is_some_and(|r| !r.gpus.is_empty());
        let mut s = Spark::default();
        let mut prev: Option<u64> = None;
        for p in &self.spark {
            // 两点间隔超过离线阈值时插入断点。
            if prev.is_some_and(|t| p.t.saturating_sub(t) > gap) {
                s.cpu.push(None);
                if has_gpu {
                    s.gpu.push(None);
                }
            }
            s.cpu.push(p.cpu);
            if has_gpu {
                s.gpu.push(p.gpu);
            }
            prev = Some(p.t);
        }
        let skip = s.cpu.len().saturating_sub(n);
        s.cpu.drain(..skip);
        s.gpu.drain(..s.gpu.len().saturating_sub(n));
        s
    }

    pub fn summary(&self, id: &str, cfg: &StoreConfig, now: Instant) -> AgentSummary {
        let sys = &self.system;
        let os = if sys.os_version.is_empty() || sys.os_name.contains(&sys.os_version) {
            sys.os_name.clone()
        } else {
            format!("{} {}", sys.os_name, sys.os_version)
        };
        AgentSummary {
            id: id.to_owned(),
            name: self.display_name(id),
            hostname: sys.hostname.clone(),
            os,
            ip: self
                .ips
                .first()
                .cloned()
                .or_else(|| self.remote_addr.clone()),
            tags: self.tags.clone(),
            gpu_names: self
                .latest
                .as_ref()
                .map(|r| r.gpus.iter().map(|g| g.name.clone()).collect())
                .unwrap_or_default(),
            status: self.status(cfg, now),
            registered_ms: self.registered_ms,
            last_seen_ms: self.last_seen_ms,
            latest: self.metrics.clone(),
            spark: self.spark(cfg),
        }
    }

    pub fn detail(&self, id: &str, cfg: &StoreConfig, now: Instant) -> AgentDetailView {
        AgentDetailView {
            detail: AgentDetail {
                summary: self.summary(id, cfg, now),
                system: self.system.clone(),
                gpus: self
                    .latest
                    .as_ref()
                    .map(|r| r.gpus.clone())
                    .unwrap_or_default(),
                disks: self
                    .latest
                    .as_ref()
                    .map(|r| r.disks.clone())
                    .unwrap_or_default(),
                agent_version: Some(self.agent_version.clone()).filter(|v| !v.is_empty()),
                ips: self.ips.clone(),
                remote_addr: self.remote_addr.clone(),
                report: None,
            },
            report: self.latest.clone().map(Shared),
        }
    }

    pub fn process_list(&self) -> ProcessListView {
        match &self.processes {
            Some((t, p)) => ProcessListView {
                timestamp_ms: Some(*t),
                processes: Shared(p.clone()),
            },
            None => ProcessListView {
                timestamp_ms: None,
                processes: Shared(Arc::from([])),
            },
        }
    }
}
