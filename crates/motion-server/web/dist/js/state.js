// 全局状态与派生数据。接口数据只在这里整理成渲染用的形状，视图模块只读 state。

import { collator, load } from "./util.js";

export const STATUS_TEXT = { online: "正常", warning: "告警", critical: "严重", offline: "离线" };
export const LEVEL_TEXT = { warning: "偏高", critical: "过高" };
export const HISTORY_LIMIT = 300;

export const state = {
  // 加载进度：三路数据各自到达，未到达的部分显示骨架
  ready: { session: false, snapshot: false, wall: false },

  // 来自 SSE 总览
  raw: new Map(), // id → 接口返回的 AgentSummary
  thresholds: { cpu: { warning: 75, critical: 90 }, mem: { warning: 80, critical: 90 }, disk: { warning: 85, critical: 95 } },
  offlineAfter: 20000,
  interval: 5000,
  skew: 0, // 服务端时间 - 本地时间

  // 来自 GET /wall
  wall: null,
  wallRows: new Map(),

  // 访问者身份
  admin: false,
  email: null,
  loginAvailable: false,
  agentToken: null,

  // 由 raw + wall 派生，见 rebuild()
  servers: [],
  byId: new Map(),
  counts: { all: 0, online: 0, warning: 0, critical: 0, offline: 0 },

  // 界面状态
  filter: "all",
  query: "",
  view: load("view") === "table" ? "table" : "grid",
  drawer: null, // null | { kind: "connect" } | { kind: "detail", id }
};

export const now = () => Date.now() + state.skew;

export function fmtAgo(ts) {
  const s = Math.max(0, Math.round((now() - ts) / 1000));
  if (s < 5) return "刚刚";
  if (s < 60) return `${s} 秒前`;
  if (s < 3600) return `${Math.floor(s / 60)} 分钟前`;
  if (s < 86400) return `${Math.floor(s / 3600)} 小时前`;
  return `${Math.floor(s / 86400)} 天前`;
}

export const seenText = (s) => (s.status === "offline" ? `离线 · ${fmtAgo(s.lastSeen)}` : fmtAgo(s.lastSeen));

export function levelOf(key, v) {
  const t = state.thresholds[key];
  if (v == null || !t) return "ok";
  return v >= t.critical ? "critical" : v >= t.warning ? "warning" : "ok";
}

// ---------- 接口数据 → 状态 ----------

export function applySnapshot(o) {
  state.skew = o.now_ms - Date.now();
  const t = o.thresholds;
  state.thresholds = { cpu: t.cpu, mem: t.memory, disk: t.disk };
  state.offlineAfter = o.offline_after_ms;
  state.interval = o.report_interval_ms;
  state.raw = new Map(o.agents.map((a) => [a.id, a]));
  state.ready.snapshot = true;
}

// 返回是否为新接入的主机
export function applyAgent(a) {
  const isNew = !state.raw.has(a.id);
  state.raw.set(a.id, a);
  return isNew;
}

export const applyRemoved = (id) => state.raw.delete(id);

export function applyWall(w) {
  state.wall = w;
  state.wallRows = new Map(w.agents.map((r) => [r.id, r]));
  state.ready.wall = true;
}

export function applySession(s) {
  state.admin = !!s?.admin;
  state.email = s?.email ?? null;
  state.loginAvailable = !!s?.login_available;
  state.agentToken = s?.agent_token ?? null;
  state.ready.session = true;
}

// 接口的压力墙行 → 渲染用的 { start, bucket, p, pk, down, up }；新主机还没有行时用空行占位
function wallOf(id) {
  const w = state.wall;
  if (!w) return null;
  const r = state.wallRows.get(id);
  const n = w.buckets;
  return {
    start: w.start_ms,
    bucket: w.bucket_ms,
    p: r?.pressure ?? Array(n).fill(null),
    pk: r?.peak ?? Array(n).fill(null),
    down: r?.offline_s ?? Array(n).fill(0),
    up: r?.uptime ?? null,
  };
}

// AgentSummary → 卡片、表格、筛选使用的形状
function normalize(a) {
  const l = a.latest;
  const la = l?.load_average ?? [];
  return {
    id: a.id,
    name: a.name,
    hostname: a.hostname,
    os: a.os,
    ip: a.ip ?? null,
    tags: a.tags ?? [],
    status: a.status,
    lastSeen: a.last_seen_ms,
    firstSeen: a.registered_ms,
    gpus: (a.gpu_names ?? []).map((name) => ({ name })),
    latest: l
      ? {
          ts: l.timestamp_ms,
          cpu: l.cpu ?? null,
          mem: l.memory ?? null,
          disk: l.disk ?? null,
          gpu: l.gpu ?? null,
          load1: la[0] ?? null,
          load5: la[1] ?? null,
          load15: la[2] ?? null,
          rx: l.rx_bps,
          tx: l.tx_bps,
          memUsed: l.memory_used ?? null,
          memTotal: l.memory_total ?? null,
          diskUsed: l.disk_used ?? null,
          diskTotal: l.disk_total ?? null,
        }
      : null,
    spark: a.spark?.cpu ?? [],
    sparkGpu: a.spark?.gpu?.length ? a.spark.gpu : null,
    wall: wallOf(a.id),
  };
}

// 每次渲染前由 raw + wall 重建派生列表与统计计数
export function rebuild() {
  state.servers = [...state.raw.values()].map(normalize).sort((a, b) => collator.compare(a.name, b.name));
  state.byId = new Map(state.servers.map((s) => [s.id, s]));
  const c = { all: state.servers.length, online: 0, warning: 0, critical: 0, offline: 0 };
  for (const s of state.servers) c[s.status]++;
  state.counts = c;
}

export function visibleServers() {
  const q = state.query.trim().toLowerCase();
  return state.servers.filter((s) => {
    if (state.filter !== "all" && s.status !== state.filter) return false;
    if (!q) return true;
    return [s.name, s.hostname, s.id, s.ip, s.os, ...s.tags, ...s.gpus.map((g) => g.name)].some((f) => f?.toLowerCase().includes(q));
  });
}

// ---------- 渲染调度 ----------
// 每台主机每 5 秒推一次，主机多时合并成每 250ms 最多重绘一次。渲染函数由 main.js 注册。
let renderer = () => {};
let renderTimer = null;
export const setRenderer = (fn) => (renderer = fn);
export const renderNow = () => {
  clearTimeout(renderTimer);
  renderTimer = null;
  renderer();
};
export const scheduleRender = () => (renderTimer ??= setTimeout(renderNow, 250));
