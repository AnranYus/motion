// 主机详情抽屉：指标块、历史折线图、系统信息。
//
// 打开时先用总览里已有的摘要渲染（指标块立即可见），同时拉取明细与历史；
// 拉取期间折线图和系统信息显示骨架，到达后原地填充。

import { $, el, fmtPct, fmtNum, fmtBytes, fmtRate, fmtDuration, fmtDate } from "../util.js";
import { state, STATUS_TEXT, LEVEL_TEXT, HISTORY_LIMIT, levelOf, now, fmtAgo, scheduleRender } from "../state.js";
import { fetchAgent, fetchMetrics, removeAgent } from "../api.js";
import { lineChart } from "../charts.js";
import { openDrawer, closeDrawer } from "./drawer.js";

// 详情视图私有状态：避免破坏 state.js 单向数据流，同时用 openSeq 隔离开关竞态
let detail = null;
let extras = {};
let openSeq = 0;
let extrasBusySeq = 0;
let lastRenderedRaw = null;
let lastRenderedExtras = null;
let lastRenderedAdmin = null;

function resetDetail() {
  openSeq++;
  detail = null;
  extras = {};
  extrasBusySeq = 0;
  lastRenderedRaw = null;
  lastRenderedExtras = null;
  lastRenderedAdmin = null;
}

// /agents/{id} 的系统信息、每块 GPU 与硬盘明细
function extrasOf(d) {
  const sys = d.system ?? {};
  const gpus = d.gpus ?? [];
  return {
    kernel: sys.kernel_version || null,
    arch: sys.arch || null,
    cpuModel: sys.cpu?.brand || null,
    cores: sys.cpu?.logical_cores ?? null,
    memTotal: d.latest?.memory_total ?? sys.memory_total ?? null,
    diskTotal: d.latest?.disk_total ?? null,
    bootTime: sys.boot_time_s || null,
    probeVersion: d.agent_version || null,
    ips: d.ips ?? [],
    gpus: gpus.map((g) => ({ name: g.name, memTotal: g.memory_total ?? null })),
    gpuNow: gpus.map((g) => ({ usage: g.utilization ?? null, memUsed: g.memory_used ?? null, temp: g.temperature ?? null, suspended: !!g.suspended })),
    disks: (d.disks ?? []).filter((x) => !x.is_virtual),
  };
}

// /metrics 的列式数据 → 图表用的点
function historyOf(m, memTotal) {
  return m.t.map((ts, i) => ({
    ts,
    cpu: m.cpu[i],
    mem: m.memory_used[i] != null && memTotal ? Math.round((m.memory_used[i] / memTotal) * 1000) / 10 : null,
    rx: m.net_rx_bps[i],
    tx: m.net_tx_bps[i],
    gpu: m.gpu[i],
  }));
}

export async function openDetail(id) {
  const s = state.byId.get(id);
  if (!s) return;
  const seq = ++openSeq;
  extras = {};
  extrasBusySeq = 0;
  detail = { ...s, history: [], loading: true };
  openDrawer({ kind: "detail", id }, { onClose: resetDetail });
  renderDetail();
  try {
    const [d, m] = await Promise.all([fetchAgent(id), fetchMetrics(id, now() - HISTORY_LIMIT * state.interval, HISTORY_LIMIT)]);
    if (seq !== openSeq) return;
    extras = extrasOf(d);
    const history = historyOf(m, extras.memTotal);
    // 历史查询与推送之间可能已经到了更新的点
    const cur = state.byId.get(id)?.latest;
    if (cur && (!history.length || cur.ts > history.at(-1).ts)) history.push(cur);
    detail = { ...(state.byId.get(id) ?? s), ...extras, history, loading: false };
  } catch {
    // 拿不到历史时保留摘要，后续推送会继续补点
    if (seq !== openSeq) return;
    detail = { ...detail, loading: false };
  }
  renderDetail();
}

// 抽屉打开期间，每次该主机上报后刷新一次明细（GPU 温度、每块硬盘用量）
export async function refreshExtras(id) {
  const seq = openSeq;
  if (state.drawer?.kind !== "detail" || state.drawer.id !== id || detail?.loading || extrasBusySeq === seq) return;
  extrasBusySeq = seq;
  try {
    const d = await fetchAgent(id);
    if (seq === openSeq) {
      extras = extrasOf(d);
      scheduleRender();
    }
  } catch {
  } finally {
    if (extrasBusySeq === seq) extrasBusySeq = 0;
  }
}

// 每次渲染时仅当当前查看主机的数据或权限变化时才重绘，避免其他主机上报打断文本选中
export function syncDetail() {
  if (state.drawer?.kind !== "detail" || !detail) return;
  const id = state.drawer.id;
  const s = state.byId.get(id);
  if (!s) return closeDrawer();
  const raw = state.raw.get(id);
  if (raw === lastRenderedRaw && extras === lastRenderedExtras && state.admin === lastRenderedAdmin) return;
  const h = detail.history;
  if (!detail.loading && s.latest && (!h.length || s.latest.ts > h.at(-1).ts)) {
    h.push(s.latest);
    if (h.length > HISTORY_LIMIT) h.splice(0, h.length - HISTORY_LIMIT);
  }
  detail = { ...s, ...extras, history: h, loading: detail.loading };
  renderDetail();
}

export function resizeDetail() {
  if (detail) renderDetail();
}

export function tickDetail() {
  if (!detail) return;
  const s = detail;
  $("#dFoot").textContent =
    s.status === "offline"
      ? `最后上报于 ${fmtDate(s.lastSeen)}（${fmtAgo(s.lastSeen)}）`
      : s.loading
        ? `最后上报 ${fmtAgo(s.lastSeen)}`
        : `最后上报 ${fmtAgo(s.lastSeen)} · 保留最近 ${s.history.length} 个采样点`;
}

// 显卡指标块的副标题
function gpuSub(s) {
  const cur = s.gpuNow ?? [];
  const used = cur.reduce((a, g) => a + (g.memUsed ?? 0), 0);
  const total = (s.gpus ?? []).reduce((a, g) => a + (g.memTotal ?? 0), 0);
  if (total && cur.some((g) => g.memUsed != null)) return `显存 ${fmtBytes(used, 0)} / ${fmtBytes(total, 0)}`;
  return s.gpus?.length > 1 ? `${s.gpus.length} 块` : "—";
}

const gpuTemp = (s) => (s.gpuNow ?? []).reduce((a, g) => (g.temp != null && (a == null || g.temp > a) ? g.temp : a), null);

// 系统信息里每块卡一行：型号 + 显存；多卡时附上各自的当前利用率和温度
function gpuInfo(s) {
  const list = s.gpus ?? [];
  return list.map((g, i) => {
    const cur = s.gpuNow?.[i];
    const parts = [
      g.name,
      g.memTotal ? `${fmtBytes(g.memTotal, 0)} 显存` : null,
      cur?.suspended ? "休眠" : null,
      list.length > 1 && cur?.usage != null ? fmtPct(cur.usage) : null,
      list.length > 1 && cur?.temp != null ? `${cur.temp}°C` : null,
    ];
    return [list.length > 1 ? `显卡 ${i + 1}` : "显卡", parts.filter(Boolean).join(" · ")];
  });
}

// 磁盘指标块的副标题：单盘给出用量，多盘指出最满的那块（百分比与状态判定都按它算）
function diskSub(s, p) {
  const disks = (s.disks ?? []).filter((d) => d.total > 0);
  if (disks.length > 1) {
    const full = disks.reduce((a, d) => (d.used / d.total > a.used / a.total ? d : a));
    return `${disks.length} 块 · 最满 ${full.name}`;
  }
  return `${fmtBytes(p.diskUsed)} / ${fmtBytes(p.diskTotal ?? s.diskTotal)}`;
}

// 系统信息里每块物理硬盘一行
function diskInfo(s) {
  const list = s.disks ?? [];
  return list.map((d, i) => [
    list.length > 1 ? `硬盘 ${i + 1}` : "硬盘",
    [
      d.model || d.name,
      `${fmtBytes(d.used)} / ${fmtBytes(d.total)}`,
      d.total > 0 ? fmtPct((d.used / d.total) * 100, 1) : "—",
    ].join(" · "),
  ]);
}

export function renderDetail() {
  const s = detail;
  if (!s) return;
  lastRenderedRaw = state.raw.get(s.id) ?? null;
  lastRenderedExtras = extras;
  lastRenderedAdmin = state.admin;

  const p = s.latest ?? {};
  const loading = !!s.loading;
  $("#detailView").setAttribute("aria-busy", String(loading));
  const head = $("#drawerHead");
  head.dataset.status = s.status;
  $("#drawerTitle").textContent = s.name;
  $("#drawerPill").textContent = STATUS_TEXT[s.status];

  // 标签
  $("#dTags").replaceChildren(...(s.tags ?? []).map((t) => el("span", { class: "tag", textContent: t })));
  $("#dTags").hidden = !s.tags?.length;

  // 指标块：data-level-text 放在 .tile__label 上，供 .tile__label::after 的 attr() 读取
  const tile = (label, value, unit, sub, level = "ok") =>
    el(
      "div",
      { class: "tile", "data-level": level },
      el("span", { class: "tile__label", "data-level-text": LEVEL_TEXT[level] ?? "", textContent: label }),
      el("span", { class: "tile__value" }, value, unit ? el("small", { textContent: unit }) : null),
      // sub 为 null 表示依赖的明细还没到
      sub == null
        ? el("span", { class: "tile__sub" }, el("i", { class: "skel skel--sub", "aria-hidden": "true" }))
        : el("span", { class: "tile__sub num", textContent: sub }),
    );
  const hasGpu = s.gpus?.length > 0;
  $("#dTiles").replaceChildren(
    ...[
      tile("CPU", fmtNum(p.cpu, 1), p.cpu != null ? "%" : "", s.cores ? `${s.cores} 核` : loading ? null : "—", levelOf("cpu", p.cpu)),
      tile("内存", fmtNum(p.mem, 1), p.mem != null ? "%" : "", `${fmtBytes(p.memUsed)} / ${fmtBytes(p.memTotal ?? s.memTotal)}`, levelOf("mem", p.mem)),
      tile("磁盘", fmtNum(p.disk, 1), p.disk != null ? "%" : "", diskSub(s, p), levelOf("disk", p.disk)),
      tile("负载", fmtNum(p.load1), "", p.load5 != null ? `5m ${fmtNum(p.load5)} · 15m ${fmtNum(p.load15)}` : "1 分钟平均"),
      hasGpu ? tile("GPU", fmtNum(p.gpu, 1), p.gpu != null ? "%" : "", loading ? null : gpuSub(s)) : null,
    ].filter(Boolean),
  );

  // 图表
  const h = s.history;
  const times = h.map((x) => x.ts);
  const pctFmt = (v) => fmtPct(v, 1);
  const gapMs = state.offlineAfter;
  for (const c of ["#chartCpu", "#chartMem", "#chartNet", "#chartGpu"]) $(`${c} .chart__plot`).toggleAttribute("data-skel", loading);
  lineChart($("#chartCpu"), { times, gapMs, max: 100, fmt: pctFmt, tick: (v) => `${v}%`, area: true, loading, series: [{ name: "CPU", color: "var(--series-mono)", values: h.map((x) => x.cpu) }] });
  lineChart($("#chartMem"), { times, gapMs, max: 100, fmt: pctFmt, tick: (v) => `${v}%`, area: true, loading, series: [{ name: "内存", color: "var(--series-mono)", values: h.map((x) => x.mem) }] });
  lineChart($("#chartNet"), {
    times,
    gapMs,
    fmt: fmtRate,
    tick: (v) => fmtBytes(v, 0),
    endLabels: true,
    loading,
    series: [
      { name: "下行", color: "var(--series-rx)", values: h.map((x) => x.rx) },
      { name: "上行", color: "var(--series-tx)", values: h.map((x) => x.tx) },
    ],
  });
  $("#chartGpu").hidden = !hasGpu;
  if (hasGpu) {
    lineChart($("#chartGpu"), { times, gapMs, max: 100, fmt: pctFmt, tick: (v) => `${v}%`, area: true, loading, series: [{ name: "GPU", color: "var(--series-mono)", values: h.map((x) => x.gpu) }] });
    $("#chartGpu .chart__title").textContent = s.gpus.length > 1 ? `GPU 使用率（${s.gpus.length} 块平均）` : "GPU 使用率";
    const temp = gpuTemp(s);
    $("#chartGpu .chart__now").textContent = [`当前 ${fmtPct(p.gpu, 1)}`, temp != null ? `${temp}°C` : null].filter(Boolean).join(" · ");
  }
  $("#chartCpu .chart__now").textContent = `当前 ${fmtPct(p.cpu, 1)}`;
  $("#chartMem .chart__now").textContent = `当前 ${fmtPct(p.mem, 1)}`;

  // 系统信息：明细未到时，来自明细的几项显示占位
  const info = [
    ["系统", s.os],
    state.admin ? ["内核", s.kernel] : null,
    ["架构", s.arch],
    ["CPU 型号", s.cpuModel],
    ...gpuInfo(s),
    ...(loading ? [["硬盘", null]] : diskInfo(s)),
    state.admin ? ["IP", s.ips?.length ? s.ips.join(" · ") : s.ip] : null,
    ["运行时长", s.bootTime ? fmtDuration(Math.round(now() / 1000 - s.bootTime)) : null],
    ["首次接入", fmtDate(s.firstSeen)],
    state.admin ? ["探针版本", s.probeVersion] : null,
  ].filter(Boolean);
  $("#dInfo").replaceChildren(
    ...info.map(([k, v]) =>
      el(
        "div",
        {},
        el("dt", { textContent: k }),
        loading && v == null
          ? el("dd", {}, el("i", { class: "skel skel--dd", "aria-hidden": "true" }))
          : el("dd", { textContent: v ?? "—", title: v ?? "" }),
      ),
    ),
  );

  tickDetail();
  $("#dRemove").hidden = !state.admin || s.status !== "offline";
}

export function bindDetail() {
  const btn = $("#dRemove");
  btn.addEventListener("click", async () => {
    if (btn.disabled || state.drawer?.kind !== "detail") return;
    const id = state.drawer.id;
    if (!confirm(`确定移除 ${detail?.name ?? id}？它的历史数据会一并删除；探针再次上报时会重新出现。`)) return;
    btn.disabled = true;
    try {
      const err = await removeAgent(id);
      if (err) alert(err);
      else if (state.drawer?.kind === "detail" && state.drawer.id === id) closeDrawer();
    } finally {
      btn.disabled = false;
    }
  });
}
