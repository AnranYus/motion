// 主机详情抽屉：指标块、历史折线图、系统信息。
//
// 打开时先用总览里已有的摘要渲染（指标块立即可见），同时拉取明细与历史；
// 拉取期间折线图和系统信息显示骨架，到达后原地填充。

import { $, el, fmtPct, fmtNum, fmtBytes, fmtRate, fmtDuration, fmtDate } from "../util.js";
import { state, STATUS_TEXT, LEVEL_TEXT, HISTORY_LIMIT, levelOf, now, fmtAgo, scheduleRender } from "../state.js";
import { fetchAgent, fetchMetrics, removeAgent } from "../api.js";
import { lineChart } from "../charts.js";
import { openDrawer, closeDrawer } from "./drawer.js";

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
  state.extras = {};
  state.detail = { ...s, history: [], loading: true };
  openDrawer(id);
  renderDetail();
  try {
    const [d, m] = await Promise.all([fetchAgent(id), fetchMetrics(id, now() - HISTORY_LIMIT * state.interval, HISTORY_LIMIT)]);
    if (state.drawer !== id) return;
    state.extras = extrasOf(d);
    const history = historyOf(m, state.extras.memTotal);
    // 历史查询与推送之间可能已经到了更新的点
    const cur = state.byId.get(id)?.latest;
    if (cur && (!history.length || cur.ts > history.at(-1).ts)) history.push(cur);
    state.detail = { ...(state.byId.get(id) ?? s), ...state.extras, history, loading: false };
  } catch {
    // 拿不到历史时保留摘要，后续推送会继续补点
    if (state.drawer !== id) return;
    state.detail = { ...state.detail, loading: false };
  }
  renderDetail();
}

// 抽屉打开期间，每次该主机上报后刷新一次明细（GPU 温度、每块硬盘用量）
let extrasBusy = false;
export async function refreshExtras(id) {
  if (extrasBusy || state.detail?.loading) return;
  extrasBusy = true;
  try {
    const d = await fetchAgent(id);
    if (state.drawer === id) {
      state.extras = extrasOf(d);
      scheduleRender();
    }
  } catch {
  } finally {
    extrasBusy = false;
  }
}

// 每次渲染时把最新上报并入抽屉
export function syncDetail() {
  const id = state.drawer;
  if (!id || id === "connect" || !state.detail) return;
  const s = state.byId.get(id);
  if (!s) return closeDrawer();
  const h = state.detail.history;
  if (!state.detail.loading && s.latest && (!h.length || s.latest.ts > h.at(-1).ts)) {
    h.push(s.latest);
    if (h.length > HISTORY_LIMIT) h.splice(0, h.length - HISTORY_LIMIT);
  }
  state.detail = { ...s, ...state.extras, history: h, loading: state.detail.loading };
  renderDetail();
}

// 显卡指标块的副标题
function gpuSub(s) {
  const now = s.gpuNow ?? [];
  const used = now.reduce((a, g) => a + (g.memUsed ?? 0), 0);
  const total = (s.gpus ?? []).reduce((a, g) => a + (g.memTotal ?? 0), 0);
  if (total && now.some((g) => g.memUsed != null)) return `显存 ${fmtBytes(used, 0)} / ${fmtBytes(total, 0)}`;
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
  const s = state.detail;
  if (!s) return;
  const p = s.latest ?? {};
  const loading = !!s.loading;
  $("#detailView").setAttribute("aria-busy", String(loading));
  const head = $("#drawerHead");
  head.dataset.status = s.status;
  $("#drawerTitle").textContent = s.name;
  $("#drawerPill").textContent = STATUS_TEXT[s.status];

  // 标签
  $("#dTags").replaceChildren(...(s.tags ?? []).map((t) => el("span", { class: "tag", textContent: t, style: "background: var(--panel)" })));
  $("#dTags").hidden = !s.tags?.length;

  // 指标块
  const tile = (label, value, unit, sub, level = "ok") =>
    el(
      "div",
      { class: "tile", "data-level": level, "data-level-text": LEVEL_TEXT[level] ?? "" },
      el("span", { class: "tile__label", textContent: label }),
      el("span", { class: "tile__value" }, value, unit ? el("small", { textContent: unit }) : null),
      // sub 为 null 表示依赖的明细还没到
      sub == null
        ? el("span", { class: "tile__sub" }, el("i", { class: "skel skel--sub", "aria-hidden": "true" }))
        : el("span", { class: "tile__sub num", textContent: sub }),
    );
  const num1 = (v) => (v == null ? "—" : v.toFixed(1));
  const hasGpu = s.gpus?.length > 0;
  $("#dTiles").replaceChildren(
    ...[
    tile("CPU", num1(p.cpu), p.cpu != null ? "%" : "", s.cores ? `${s.cores} 核` : loading ? null : "—", levelOf("cpu", p.cpu)),
    tile("内存", num1(p.mem), p.mem != null ? "%" : "", `${fmtBytes(p.memUsed)} / ${fmtBytes(p.memTotal ?? s.memTotal)}`, levelOf("mem", p.mem)),
    tile("磁盘", num1(p.disk), p.disk != null ? "%" : "", diskSub(s, p), levelOf("disk", p.disk)),
    tile("负载", fmtNum(p.load1), "", p.load5 != null ? `5m ${fmtNum(p.load5)} · 15m ${fmtNum(p.load15)}` : "1 分钟平均"),
    hasGpu ? tile("GPU", num1(p.gpu), p.gpu != null ? "%" : "", loading ? null : gpuSub(s)) : null,
    ].filter(Boolean),
  );

  // 图表
  const h = s.history;
  const times = h.map((x) => x.ts);
  const pctFmt = (v) => fmtPct(v, 1);
  for (const c of ["#chartCpu", "#chartMem", "#chartNet", "#chartGpu"]) $(`${c} .chart__plot`).toggleAttribute("data-skel", loading);
  lineChart($("#chartCpu"), { times, max: 100, fmt: pctFmt, tick: (v) => `${v}%`, area: true, loading, series: [{ name: "CPU", color: "var(--series-mono)", values: h.map((x) => x.cpu) }] });
  lineChart($("#chartMem"), { times, max: 100, fmt: pctFmt, tick: (v) => `${v}%`, area: true, loading, series: [{ name: "内存", color: "var(--series-mono)", values: h.map((x) => x.mem) }] });
  lineChart($("#chartNet"), {
    times,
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
    lineChart($("#chartGpu"), { times, max: 100, fmt: pctFmt, tick: (v) => `${v}%`, area: true, loading, series: [{ name: "GPU", color: "var(--series-mono)", values: h.map((x) => x.gpu) }] });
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

  $("#dFoot").textContent =
    s.status === "offline"
      ? `最后上报于 ${fmtDate(s.lastSeen)}（${fmtAgo(s.lastSeen)}）`
      : loading
        ? `最后上报 ${fmtAgo(s.lastSeen)}`
        : `最后上报 ${fmtAgo(s.lastSeen)} · 保留最近 ${h.length} 个采样点`;
  $("#dRemove").hidden = !state.admin || s.status !== "offline";
}

export function bindDetail() {
  $("#dRemove").addEventListener("click", async () => {
    const id = state.drawer;
    if (!id || !confirm(`确定移除 ${state.detail?.name ?? id}？它的历史数据会一并删除；探针再次上报时会重新出现。`)) return;
    const err = await removeAgent(id);
    if (err) alert(err);
    else closeDrawer();
  });
}
