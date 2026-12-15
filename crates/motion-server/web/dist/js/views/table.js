// 列表视图。行节点按主机 ID 复用，避免 SSE 推送时丢失焦点与文本选区；IP 列只对管理员显示。

import { $, $$, el, fmtPct, fmtNum, fmtRate, onActivate, reconcile, pruneCache } from "../util.js";
import { state, STATUS_TEXT, levelOf, fmtAgo } from "../state.js";
import { openDetail } from "./detail.js";

const SKELETON_ROWS = 4;
const rows = new Map(); // 主机 id → tr

export function pruneTable() {
  pruneCache(rows, state.byId);
}

export function renderTable(list) {
  $("#ipHead").hidden = !state.admin;
  const body = $("#tableBody");
  // 总览还没到：按表头列数放占位行，每格一个占位块
  if (list == null) {
    const cols = $$("#tableView thead th").filter((th) => !th.hidden).length;
    return body.replaceChildren(
      ...Array.from({ length: SKELETON_ROWS }, () =>
        el("tr", { class: "row--skel", "aria-hidden": "true" }, ...Array.from({ length: cols }, () => el("td", {}, el("i", { class: "skel skel--cell" })))),
      ),
    );
  }
  reconcile(body, rows, list, {
    create: createRow,
    update: updateRow,
    liveIds: state.byId,
  });
}

function createRow(id) {
  const tr = el(
    "tr",
    { tabIndex: 0 },
    el("td", { class: "name" }),
    el("td", {}, el("span", { class: "pill" })),
    el("td", { class: "r" }), // cpu
    el("td", { class: "r" }), // mem
    el("td", { class: "r" }), // disk
    el("td", { class: "r" }), // gpu
    el("td", { class: "r" }), // load
    el("td", { class: "r" }), // rx
    el("td", { class: "r" }), // tx
    el("td", {}), // ip (admin only)
    el("td", { class: "r" }), // seen
  );
  tr.dataset.id = id;
  onActivate(tr, () => openDetail(id));
  return tr;
}

function setMetric(td, text, level = "ok") {
  td.textContent = text;
  if (level && level !== "ok") td.dataset.level = level;
  else delete td.dataset.level;
}

function updateRow(tr, s) {
  const p = s.latest ?? {};
  const tds = tr.children;
  tr.dataset.status = s.status;
  tds[0].textContent = s.name;
  tds[1].firstElementChild.textContent = STATUS_TEXT[s.status];
  setMetric(tds[2], fmtPct(p.cpu, 1), levelOf("cpu", p.cpu));
  setMetric(tds[3], fmtPct(p.mem, 1), levelOf("mem", p.mem));
  setMetric(tds[4], fmtPct(p.disk, 1), levelOf("disk", p.disk));
  tds[5].textContent = fmtPct(p.gpu, 1);
  tds[6].textContent = fmtNum(p.load1);
  tds[7].textContent = fmtRate(p.rx);
  tds[8].textContent = fmtRate(p.tx);
  tds[9].hidden = !state.admin;
  tds[9].textContent = state.admin ? (s.ip ?? "—") : "";
  tds[10].textContent = fmtAgo(s.lastSeen);
}

// “x 秒前”每秒刷新（仅更新已挂载的列表行）
export function tickTable() {
  for (const [id, tr] of rows) {
    if (!tr.isConnected) continue;
    const s = state.byId.get(id);
    if (s) tr.children[10].textContent = fmtAgo(s.lastSeen);
  }
}
