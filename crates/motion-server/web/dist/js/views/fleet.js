// 服务器列表区：工具栏（筛选、搜索、视图切换）+ 内容（卡片 / 列表 / 空状态）。

import { $, $$, save, replay } from "../util.js";
import { state, visibleServers } from "../state.js";
import { renderGrid, tickCards, redrawSparks, pruneCards } from "./cards.js";
import { renderTable, tickTable, pruneTable } from "./table.js";
import { openConnect } from "./connect.js";
import { tickDetail } from "./detail.js";

export function renderFleet() {
  const loading = !state.ready.snapshot;
  $("#fleet").setAttribute("aria-busy", String(loading));

  // 筛选计数：总览到达前保留 index.html 里的占位块
  if (!loading) {
    const c = state.counts;
    for (const node of $$("[data-count]")) node.textContent = c[node.dataset.count];
  }

  // 灰幕扫入途中不刷新内容，等盖满后由 wipe() 统一换
  if (!wipeHold) renderContent();
}

function renderContent() {
  const loading = !state.ready.snapshot;
  const list = loading ? null : visibleServers();
  const isEmpty = !loading && list.length === 0;

  const empty = $("#empty");
  empty.hidden = !isEmpty;
  if (isEmpty) {
    const none = state.servers.length === 0;
    $("#emptyTitle").textContent = none ? "还没有探针上报" : "没有符合条件的服务器";
    $("#emptyText").textContent = none ? "在服务器上运行探针，几秒后这里就会出现它的卡片。" : "换个筛选条件或搜索词试试。";
    $("#emptyConnect").hidden = !none || !state.admin;
  }

  $("#grid").hidden = state.view !== "grid" || isEmpty;
  $("#tableView").hidden = state.view !== "table" || isEmpty;
  if (isEmpty) {
    pruneCards();
    pruneTable();
    return;
  }
  if (state.view === "grid") {
    pruneTable();
    renderGrid(list);
  } else {
    pruneCards();
    renderTable(list);
  }
}

// ---------- 切换内容的灰幕：与开幕同款，压缩到约 0.75s ----------
const WIPE_COVER_MS = 380; // 深灰层盖满的时刻，与 CSS 中的延迟对应
const reduceMotion = matchMedia("(prefers-reduced-motion: reduce)");
let wipeHold = false;
let wipeTimer = null;

function wipe() {
  const w = $("#wipe");
  if (reduceMotion.matches || !state.ready.snapshot) return renderContent();
  clearTimeout(wipeTimer);
  replay(w, "is-on");
  wipeHold = true;
  wipeTimer = setTimeout(() => {
    wipeHold = false;
    renderContent();
  }, WIPE_COVER_MS);
}

// 视图开关的滑块：对齐到当前选中的按钮
function moveSeg() {
  const seg = $(".seg");
  const b = $("[aria-pressed=true]", seg);
  seg.style.setProperty("--x", `${b.offsetLeft}px`);
  seg.style.setProperty("--w", `${b.offsetWidth}px`);
}

function setView(v, animate = true) {
  v = v === "table" ? "table" : "grid";
  if (animate && v === state.view) return;
  state.view = v;
  save("view", v);
  for (const b of $$("[data-view]")) b.setAttribute("aria-pressed", String(b.dataset.view === v));
  moveSeg();
  animate ? wipe() : renderContent();
}

export function bindFleet() {
  $("#filters").addEventListener("click", (e) => {
    const b = e.target.closest("[data-filter]");
    if (!b || b.dataset.filter === state.filter) return;
    state.filter = b.dataset.filter;
    for (const c of $$("[data-filter]")) c.setAttribute("aria-pressed", String(c === b));
    wipe();
  });

  $("#search").addEventListener("input", (e) => {
    state.query = e.target.value;
    renderContent();
  });

  for (const b of $$("[data-view]")) b.addEventListener("click", () => setView(b.dataset.view));
  $("#emptyConnect").addEventListener("click", openConnect);
  $("#wipe").addEventListener("animationend", (e) => {
    if (e.pseudoElement === "::before" && e.animationName === "curtain-out") e.currentTarget.classList.remove("is-on");
  });

  setView(state.view, false);
  // 字体加载完按钮宽度会变，重新对齐后再打开滑块的过渡，避免首屏滑动
  document.fonts.ready.then(() => {
    moveSeg();
    requestAnimationFrame(() => ($(".seg").dataset.ready = ""));
  });
  setInterval(() => {
    if (document.hidden) return;
    if (state.view === "grid") tickCards();
    else tickTable();
    tickDetail();
  }, 1000);
}

export function resizeFleet() {
  if (state.view === "grid") redrawSparks();
  moveSeg();
}
