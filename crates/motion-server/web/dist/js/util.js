// DOM 与格式化工具：不依赖任何状态，各模块共用。

export const $ = (sel, root = document) => root.querySelector(sel);
export const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

const SVG_NS = "http://www.w3.org/2000/svg";

export function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") node.className = v;
    else if (k === "style") node.style.cssText = v;
    else if (k.startsWith("data-") || k.startsWith("aria-")) node.setAttribute(k, v);
    else node[k] = v;
  }
  node.append(...children.filter((c) => c != null));
  return node;
}

export function svg(tag, attrs = {}) {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  return node;
}

// 重新播放一次 CSS 动画（连续触发时从头开始）
export function replay(node, cls) {
  node.classList.remove(cls);
  void node.offsetWidth;
  node.classList.add(cls);
}

// ---------- 本地偏好（仅便利用途，读写失败也能正常工作） ----------
export function load(k) {
  try {
    return localStorage.getItem(`motion:${k}`);
  } catch {
    return null;
  }
}
export function save(k, v) {
  try {
    localStorage.setItem(`motion:${k}`, v);
  } catch {}
}

// ---------- 格式化 ----------
export const fmtPct = (v, d = 0) => (v == null ? "—" : `${v.toFixed(d)}%`);
export const fmtNum = (v, d = 2) => (v == null ? "—" : v.toFixed(d));

export function fmtBytes(b, d = 1) {
  if (b == null) return "—";
  const u = ["B", "KB", "MB", "GB", "TB", "PB"];
  let i = 0;
  while (b >= 1024 && i < u.length - 1) {
    b /= 1024;
    i++;
  }
  return `${b.toFixed(i === 0 ? 0 : b >= 100 ? 0 : d)} ${u[i]}`;
}
export const fmtRate = (b) => (b == null ? "—" : `${fmtBytes(b)}/s`);

export function fmtDuration(sec) {
  if (sec == null) return "—";
  const d = Math.floor(sec / 86400);
  const h = Math.floor((sec % 86400) / 3600);
  const m = Math.floor((sec % 3600) / 60);
  if (d) return `${d} 天 ${h} 小时`;
  if (h) return `${h} 小时 ${m} 分`;
  return `${m} 分钟`;
}

export function fmtSpan(sec) {
  if (sec < 60) return `${sec} 秒`;
  const m = Math.round(sec / 60);
  return m >= 60 ? `${Math.floor(m / 60)} 小时 ${m % 60} 分` : `${m} 分钟`;
}

export const fmtClock = (ts) =>
  new Date(ts).toLocaleTimeString("zh-CN", { hour12: false, hour: "2-digit", minute: "2-digit", second: "2-digit" });
export const fmtDate = (ts) =>
  new Date(ts).toLocaleString("zh-CN", { hour12: false, month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });

export const collator = new Intl.Collator("zh-CN", { numeric: true });
