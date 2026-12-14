// 压力墙：全部服务器一览，不受筛选和搜索影响。每台一行，过去 24 小时，每格 15 分钟，颜色越深压力越大。
//
// 加载顺序：总览没到时保留 index.html 里的占位行；总览到了而压力墙数据没到时，
// 行（名称、状态）已是真的，格子区域和在线率仍是占位块。

import { $, el, fmtClock, fmtSpan } from "../util.js";
import { state } from "../state.js";
import { openDetail } from "./detail.js";

const BUCKETS = 96;

// 5 档灰阶，分界与告警阈值大致对齐：<25 / <50 / <75 / <90 / ≥90
const wallLevel = (v) => (v >= 90 ? 4 : v >= 75 ? 3 : v >= 50 ? 2 : v >= 25 ? 1 : 0);

const rows = new Map(); // 主机 id → 行
let axisKey = null;
let stickToNow = true;

export function renderWall() {
  const section = $("#overview");
  const loading = !state.ready.snapshot;
  // 确定没有任何服务器时整块不显示，交给下方的空状态引导接入
  section.hidden = !loading && state.servers.length === 0;
  section.setAttribute("aria-busy", String(loading || !state.ready.wall));
  if (section.hidden) return;

  if (loading) return;

  const wall = $("#wall");
  const head = $(".wall__row--head", wall);
  for (const [id, row] of rows) {
    if (!state.byId.has(id)) {
      row.remove();
      rows.delete(id);
    }
  }
  const list = state.servers.map((s) => {
    let row = rows.get(s.id);
    if (!row) rows.set(s.id, (row = createRow(s.id)));
    updateRow(row, s);
    return row;
  });
  const current = [...wall.children].slice(1);
  if (current.length !== list.length || current.some((r, i) => r !== list[i])) wall.replaceChildren(head, ...list);

  renderAxis(state.servers[0]?.wall);
  // 窄屏上压力墙可横向滚动，首次有数据时停在“现在”
  if (stickToNow && state.ready.wall) {
    $("#wallScroll").scrollLeft = 1e6;
    stickToNow = false;
  }
}

function createRow(id) {
  const cells = el("span", { class: "wall__cells" });
  for (let i = 0; i < BUCKETS; i++) cells.append(el("i", { "data-i": i }));
  const row = el(
    "div",
    { class: "wall__row", role: "listitem" },
    el("span", { class: "wall__name" }, el("i", { class: "wall__dot" }), el("span")),
    cells,
    el("span", { class: "wall__up num" }),
  );
  row.dataset.id = id;
  row.tabIndex = 0;
  row.addEventListener("click", () => openDetail(id));
  row.addEventListener("keydown", (e) => e.key === "Enter" && openDetail(id));
  return row;
}

function updateRow(row, s) {
  const w = s.wall;
  row.dataset.status = s.status;
  $(".wall__name span", row).textContent = s.name;
  // 压力墙数据还没到：名称和状态已知，格子区域与在线率显示占位块
  $(".wall__cells", row).classList.toggle("is-loading", !w);
  row._wall = w;
  row._name = s.name;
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

  const cells = $(".wall__cells", row).children;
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
  ticks.append(el("span", { class: "r", style: `grid-area: 1 / ${n - 7} / 2 / span 8`, textContent: "现在" }));
  axis.replaceChildren(el("span"), ticks, el("span"));
}

// 悬停格子：时间段 + 平均 / 峰值压力 + 离线时长
export function bindWall() {
  const tip = $("#wallTip");
  $("#wall").addEventListener("pointermove", (e) => {
    const cell = e.target.closest(".wall__cells i");
    const row = cell?.closest(".wall__row");
    if (!cell || !row?._wall) {
      tip.hidden = true;
      return;
    }
    const w = row._wall;
    const i = Number(cell.dataset.i);
    const t = w.start + i * w.bucket;
    const v = w.p[i];
    const lines = [];
    if (v != null) lines.push(["平均压力", `${v}%`], ["峰值", `${w.pk[i]}%`]);
    if (w.down[i] > 0) lines.push(["离线", fmtSpan(w.down[i])]);
    if (!lines.length) lines.push(["", "无记录"]);
    tip.replaceChildren(
      el("div", { class: "tooltip__time", textContent: `${row._name} · ${fmtClock(t).slice(0, 5)}–${fmtClock(t + w.bucket).slice(0, 5)}` }),
      ...lines.map(([k, val]) => el("div", { class: "tooltip__row" }, el("b", { textContent: val }), k ? el("span", { textContent: k }) : null)),
    );
    tip.hidden = false;
    const wrap = $("#overview").getBoundingClientRect();
    const r = cell.getBoundingClientRect();
    const x = r.left + r.width / 2 - wrap.left;
    tip.style.left = `${x}px`;
    tip.style.top = `${r.bottom - wrap.top + 8}px`;
    // 靠右时翻到左边，避免溢出
    tip.style.setProperty("--tx", x > wrap.width * 0.7 ? "calc(-100% + 8px)" : "-8px");
  });
  $("#wall").addEventListener("pointerleave", () => (tip.hidden = true));
  $("#wallScroll").addEventListener("scroll", () => (tip.hidden = true));
}
