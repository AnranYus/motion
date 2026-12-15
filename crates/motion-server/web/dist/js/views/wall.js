// 压力墙：全部服务器一览，不受筛选和搜索影响。每台一行，过去 24 小时，每格 15 分钟，
// 压力综合 CPU、内存、磁盘 I/O 与网络负载计算，颜色越深压力越大。
//
// 加载顺序：总览没到时保留 index.html 里的占位行；总览到了而压力墙数据没到时，
// 行（名称、状态）已是真的，格子区域和在线率仍是占位块。

import { $, el, fmtClock, fmtSpan, onActivate, reconcile, pruneCache, showTooltip } from "../util.js";
import { state } from "../state.js";
import { openDetail } from "./detail.js";

const DEFAULT_BUCKETS = 96;

// 5 档灰阶，分界与告警阈值大致对齐：<25 / <50 / <75 / <90 / ≥90
const wallLevel = (v) => (v >= 90 ? 4 : v >= 75 ? 3 : v >= 50 ? 2 : v >= 25 ? 1 : 0);

const rows = new Map(); // 主机 id → 行
let axisKey = null;
let stickToNow = true;

const bucketCount = () => state.wall?.buckets ?? DEFAULT_BUCKETS;

export function renderWall() {
  const section = $("#overview");
  const loading = !state.ready.snapshot;
  // 确定没有任何服务器时整块不显示，先清理已删行缓存避免内存泄漏
  section.hidden = !loading && state.servers.length === 0;
  section.setAttribute("aria-busy", String(loading || !state.ready.wall));
  if (section.hidden) {
    pruneCache(rows, state.byId);
    return;
  }

  if (loading) return;

  const buckets = bucketCount();
  section.style.setProperty("--wall-buckets", String(buckets));

  const wall = $("#wall");
  const head = $(".wall__row--head", wall);
  reconcile(wall, rows, state.servers, {
    create: createRow,
    update: updateRow,
    prefix: [head],
    liveIds: state.byId,
  });

  renderAxis(state.servers[0]?.wall);
  // 窄屏上压力墙可横向滚动，首次有数据时停在“现在”
  if (stickToNow && state.ready.wall) {
    $("#wallScroll").scrollLeft = 1e6;
    stickToNow = false;
  }
}

function ensureCells(container, n) {
  if (container.children.length === n) return container.children;
  container.replaceChildren(...Array.from({ length: n }, (_, i) => el("i", { "data-i": i })));
  return container.children;
}

function createRow(id) {
  const cells = el("span", { class: "wall__cells" });
  ensureCells(cells, bucketCount());
  const row = el(
    "div",
    { class: "wall__row", role: "listitem" },
    el("span", { class: "wall__name" }, el("i", { class: "wall__dot" }), el("span")),
    cells,
    el("span", { class: "wall__up num" }),
  );
  row.dataset.id = id;
  row.tabIndex = 0;
  onActivate(row, () => openDetail(id));
  return row;
}

function updateRow(row, s) {
  const w = s.wall;
  row.dataset.status = s.status;
  $(".wall__name span", row).textContent = s.name;
  // 压力墙数据还没到：名称和状态已知，格子区域与在线率显示占位块
  const cellsWrap = $(".wall__cells", row);
  cellsWrap.classList.toggle("is-loading", !w);
  const upEl = $(".wall__up", row);
  if (!w) {
    upEl.replaceChildren(el("i", { class: "skel skel--up", "aria-hidden": "true" }));
    row.setAttribute("aria-label", `${s.name}，压力记录加载中，打开详情`);
    return;
  }

  const up = w.up == null ? "—" : `${Number.isInteger(w.up) ? w.up : w.up.toFixed(1)}%`;
  upEl.textContent = up;
  // 在线率低于 99% 时加粗提示
  upEl.classList.toggle("is-dip", w.up != null && w.up < 99);
  const offCount = w.p.filter((v, i) => v == null && w.down[i] > 0).length;
  row.setAttribute("aria-label", `${s.name}，过去 24 小时在线率 ${up}${offCount ? `，${offCount} 格离线` : ""}，打开详情`);

  const cells = ensureCells(cellsWrap, w.p.length);
  for (let i = 0; i < cells.length; i++) {
    const v = w.p[i];
    const l = v != null ? String(wallLevel(v)) : w.down[i] > 0 ? "off" : "none";
    if (cells[i].dataset.l !== l) cells[i].dataset.l = l;
  }
}

// 时间轴：每 6 小时一个整点刻度，最右侧标“现在”。格子每 15 分钟才平移一次，所以按起点缓存
function renderAxis(w) {
  const axis = $("#wallAxis");
  if (!w) {
    axisKey = null;
    return axis.replaceChildren();
  }
  const key = `${w.start}:${w.p.length}`;
  if (key === axisKey) return;
  axisKey = key;
  const n = w.p.length;
  const ticks = el("span", { class: "wall__cells wall__ticks" });
  // 离“现在”太近的整点刻度不画，免得两段文字挤在一起；全部固定在第一行
  for (let i = 0; i < n - 18; i++) {
    const d = new Date(w.start + i * w.bucket);
    if (d.getMinutes() === 0 && d.getHours() % 6 === 0) {
      ticks.append(el("span", { style: `grid-area: 1 / ${i + 1} / 2 / span 10`, textContent: `${String(d.getHours()).padStart(2, "0")}:00` }));
    }
  }
  ticks.append(el("span", { class: "r", style: `grid-area: 1 / ${Math.max(1, n - 7)} / 2 / span 8`, textContent: "现在" }));
  axis.replaceChildren(el("span"), ticks, el("span"));
}

// 悬停格子：时间段 + 平均 / 峰值压力 + 离线时长
export function bindWall() {
  const tip = $("#wallTip");
  $("#wall").addEventListener("pointermove", (e) => {
    const cell = e.target.closest(".wall__cells i");
    const row = cell?.closest(".wall__row");
    const s = row ? state.byId.get(row.dataset.id) : null;
    const w = s?.wall;
    if (!cell || !w) {
      tip.hidden = true;
      return;
    }
    const i = Number(cell.dataset.i);
    const t = w.start + i * w.bucket;
    const v = w.p[i];
    const items = [];
    if (v != null) items.push({ value: `${v}%`, label: "平均压力" }, { value: `${w.pk[i]}%`, label: "峰值" });
    if (w.down[i] > 0) items.push({ value: fmtSpan(w.down[i]), label: "离线" });
    if (!items.length) items.push({ value: "无记录" });

    const wrap = $("#overview").getBoundingClientRect();
    const r = cell.getBoundingClientRect();
    showTooltip(tip, {
      title: `${s.name} · ${fmtClock(t).slice(0, 5)}–${fmtClock(t + w.bucket).slice(0, 5)}`,
      rows: items,
      x: r.left + r.width / 2 - wrap.left,
      y: r.bottom - wrap.top + 8,
      containerWidth: wrap.width,
      offset: 8,
      flipRatio: 0.7,
    });
  });
  $("#wall").addEventListener("pointerleave", () => (tip.hidden = true));
  $("#wallScroll").addEventListener("scroll", () => (tip.hidden = true));
}
