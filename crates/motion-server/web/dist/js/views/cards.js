// 卡片视图。卡片节点按主机复用，只在顺序变化时移动，避免重播入场动画。

import { $, $$, el, fmtPct, fmtNum, fmtRate } from "../util.js";
import { state, STATUS_TEXT, levelOf, seenText } from "../state.js";
import { drawSpark, sparkSeries } from "../charts.js";
import { openDetail } from "./detail.js";

const SKELETON_CARDS = 4;
const cards = new Map(); // 主机 id → 卡片

export function renderGrid(list) {
  const grid = $("#grid");
  // 总览还没到：保留占位卡（index.html 已铺好；从列表视图切回来时补上），数据到达时整体替换
  if (list == null) {
    if (!$(".card--skel", grid)) {
      const t = $("#cardSkelTpl").content.firstElementChild;
      grid.replaceChildren(...Array.from({ length: SKELETON_CARDS }, () => t.cloneNode(true)));
    }
    return;
  }
  const ids = new Set(list.map((s) => s.id));
  for (const [id, card] of cards) {
    if (!state.byId.has(id)) {
      card.remove();
      cards.delete(id);
    } else if (!ids.has(id)) card.remove();
  }
  const desired = list.map((s) => {
    let card = cards.get(s.id);
    if (!card) cards.set(s.id, (card = createCard(s.id)));
    updateCard(card, s);
    return card;
  });
  const current = [...grid.children];
  if (current.length !== desired.length || current.some((c, i) => c !== desired[i])) grid.replaceChildren(...desired);
}

const template = () => $("#cardTpl").content.firstElementChild.cloneNode(true);

function createCard(id) {
  const card = template();
  card.dataset.id = id;
  card.addEventListener("animationend", (e) => {
    if (e.target === card) card.dataset.entered = "";
  });
  card.addEventListener("click", () => openDetail(id));
  card.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      openDetail(id);
    }
  });
  return card;
}

function updateCard(card, s) {
  const p = s.latest ?? {};
  card.dataset.status = s.status;
  card.setAttribute("aria-label", `${s.name}，${STATUS_TEXT[s.status]}，打开详情`);

  $(".card__name", card).textContent = s.name;
  $(".card__meta", card).textContent = [s.os, s.ip].filter(Boolean).join(" · ");
  $(".pill", card).textContent = STATUS_TEXT[s.status];

  for (const m of $$(".meter", card)) {
    // 只有上报了显卡的机器才显示 GPU 条
    if (m.dataset.key === "gpu") m.hidden = !s.gpus.length;
    const v = p[m.dataset.key];
    m.dataset.level = levelOf(m.dataset.key, v);
    m.style.setProperty("--v", `${v ?? 0}%`);
    $(".meter__value", m).textContent = fmtPct(v);
  }

  $(".spark__load", card).textContent = p.load1 != null ? `负载 ${fmtNum(p.load1)}` : "";
  // 有显卡时标题换成图例：实线 CPU、虚线 GPU
  const gpu = s.sparkGpu ? "1" : "";
  if (card.dataset.gpu !== gpu) {
    card.dataset.gpu = gpu;
    $(".spark__title", card).replaceChildren(
      ...(gpu
        ? [el("i", { class: "spark__key" }), "CPU", el("i", { class: "spark__key spark__key--dash" }), "GPU 近 2 分钟"]
        : ["CPU 近 2 分钟"]),
    );
  }
  drawSpark($(".spark svg", card), sparkSeries(s));

  $(".card__net", card).textContent = `↓ ${fmtRate(p.rx)}  ↑ ${fmtRate(p.tx)}`;
  $(".card__seen", card).textContent = seenText(s);
}

// “x 秒前”每秒刷新
export function tickCards() {
  for (const [id, card] of cards) {
    const s = state.byId.get(id);
    if (s) $(".card__seen", card).textContent = seenText(s);
  }
}

// 迷你图按像素绘制，尺寸变化后重画
export function redrawSparks() {
  for (const [id, card] of cards) {
    const s = state.byId.get(id);
    if (s) drawSpark($(".spark svg", card), sparkSeries(s));
  }
}
