// 列表视图。IP 列只对管理员显示。

import { $, el, fmtPct, fmtNum, fmtRate } from "../util.js";
import { state, STATUS_TEXT, levelOf, fmtAgo } from "../state.js";
import { openDetail } from "./detail.js";

const SKELETON_ROWS = 4;

export function renderTable(list) {
  $("#ipHead").hidden = !state.admin;
  const body = $("#tableBody");
  // 总览还没到：按表头列数放占位行，每格一个占位块
  if (list == null) {
    const cols = [...document.querySelectorAll("#tableView thead th")].filter((th) => !th.hidden).length;
    return body.replaceChildren(
      ...Array.from({ length: SKELETON_ROWS }, () =>
        el("tr", { class: "row--skel", "aria-hidden": "true" }, ...Array.from({ length: cols }, () => el("td", {}, el("i", { class: "skel skel--cell" })))),
      ),
    );
  }
  body.replaceChildren(...list.map(row));
}

function row(s) {
  const p = s.latest ?? {};
  const cell = (text, cls = "", level) => {
    const td = el("td", { class: cls, textContent: text });
    if (level && level !== "ok") td.dataset.level = level;
    return td;
  };
  const status = el("td", {}, el("span", { class: "pill", textContent: STATUS_TEXT[s.status], style: "background: var(--surface)" }));
  const tr = el(
    "tr",
    { "data-status": s.status, tabIndex: 0 },
    cell(s.name, "name"),
    status,
    cell(fmtPct(p.cpu, 1), "r", levelOf("cpu", p.cpu)),
    cell(fmtPct(p.mem, 1), "r", levelOf("mem", p.mem)),
    cell(fmtPct(p.disk, 1), "r", levelOf("disk", p.disk)),
    cell(fmtPct(p.gpu, 1), "r"),
    cell(fmtNum(p.load1), "r"),
    cell(fmtRate(p.rx), "r"),
    cell(fmtRate(p.tx), "r"),
    state.admin ? cell(s.ip ?? "—") : null,
    cell(fmtAgo(s.lastSeen), "r"),
  );
  tr.addEventListener("click", () => openDetail(s.id));
  tr.addEventListener("keydown", (e) => e.key === "Enter" && openDetail(s.id));
  return tr;
}
