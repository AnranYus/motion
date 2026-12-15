// 卡片视图。卡片节点按主机复用，先挂载 DOM 再批量绘制迷你图以避免 clientWidth === 0 与重排抖动。

import { $, $$, el, fmtPct, fmtNum, fmtRate, onActivate, reconcile, pruneCache } from "../util.js";
import { state, STATUS_TEXT, levelOf, seenText } from "../state.js";
import { drawSpark, sparkSeries } from "../charts.js";
import { openDetail } from "./detail.js";

const SKELETON_CARDS = 4;
const cards = new Map(); // 主机 id → 卡片
const sparkStamp = new WeakMap(); // svg → { cpu, gpu, w, interval }

export function pruneCards() {
  pruneCache(cards, state.byId);
}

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
  // 第一遍：挂载并更新文本/进度条（不读 clientWidth，避免交替读写触发重排）
  reconcile(grid, cards, list, {
    create: createCard,
    update: updateCard,
    liveIds: state.byId,
  });
  // 第二遍：节点已在文档中，批量读取真实宽度并仅重绘数据或尺寸变化的迷你图
  const intervalMs = state.interval;
  for (const s of list) {
    const card = cards.get(s.id);
    if (card) drawCardSpark(card, s, intervalMs, false);
  }
}

const template = () => $("#cardTpl").content.firstElementChild.cloneNode(true);

function createCard(id) {
  const card = template();
  card.dataset.id = id;
  card.addEventListener("animationend", (e) => {
    if (e.target === card) card.dataset.entered = "";
  });
  onActivate(card, () => openDetail(id));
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

  $(".card__net", card).textContent = `↓ ${fmtRate(p.rx)}  ↑ ${fmtRate(p.tx)}`;
  $(".card__seen", card).textContent = seenText(s);
}

function drawCardSpark(card, s, intervalMs, force) {
  const node = $(".spark svg", card);
  const w = node.clientWidth || 0;
  const prev = sparkStamp.get(node);
  if (!force && prev && prev.cpu === s.spark && prev.gpu === s.sparkGpu && prev.w === w && prev.interval === intervalMs) return;
  sparkStamp.set(node, { cpu: s.spark, gpu: s.sparkGpu, w, interval: intervalMs });
  drawSpark(node, sparkSeries(s), { intervalMs });
}

// “x 秒前”每秒刷新（仅更新已挂载的卡片）
export function tickCards() {
  for (const [id, card] of cards) {
    if (!card.isConnected) continue;
    const s = state.byId.get(id);
    if (s) $(".card__seen", card).textContent = seenText(s);
  }
}

// 迷你图按像素绘制，尺寸变化后重画
export function redrawSparks() {
  const intervalMs = state.interval;
  for (const [id, card] of cards) {
    if (!card.isConnected) continue;
    const s = state.byId.get(id);
    if (s) drawCardSpark(card, s, intervalMs, true);
  }
}
