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

// 统一的点击与键盘（Enter / Space）激活事件
export function onActivate(node, fn) {
  node.addEventListener("click", fn);
  node.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      fn();
    }
  });
}

// 按 liveIds 裁剪节点缓存（用于隐藏视图或空状态防内存泄漏）
export function pruneCache(cache, liveIds) {
  for (const [id, node] of cache) {
    if (!liveIds.has(id)) {
      node.remove();
      cache.delete(id);
    }
  }
}

// 按 id 复用 DOM 列表节点：仅在成员或顺序变化时调用 replaceChildren，保留焦点与入场动画状态
export function reconcile(container, cache, items, { create, update, prefix = [], liveIds = null }) {
  const active = new Set(items.map((x) => x.id));
  for (const [id, node] of cache) {
    if (liveIds && !liveIds.has(id)) {
      node.remove();
      cache.delete(id);
    } else if (!active.has(id)) {
      node.remove();
    }
  }
  const desired = items.map((item) => {
    let node = cache.get(item.id);
    if (!node) cache.set(item.id, (node = create(item.id)));
    update(node, item);
    return node;
  });
  const target = prefix.length ? [...prefix, ...desired] : desired;
  const current = [...container.children];
  if (current.length !== target.length || current.some((c, i) => c !== target[i])) {
    container.replaceChildren(...target);
  }
  return desired;
}

// 公共浮层提示（折线图十字准线 & 压力墙悬停共用），靠右自动翻转避免溢出
export function showTooltip(tip, { title, rows, x, y = null, containerWidth, offset = 12, flipRatio = 0.6 }) {
  tip.replaceChildren(
    el("div", { class: "tooltip__time", textContent: title }),
    ...rows.map((r) =>
      el(
        "div",
        { class: "tooltip__row" },
        r.color ? el("i", { style: `--k: ${r.color}` }) : null,
        el("b", { textContent: r.value }),
        r.label ? el("span", { textContent: r.label }) : null,
      ),
    ),
  );
  tip.hidden = false;
  tip.style.left = `${x}px`;
  if (y != null) tip.style.top = `${y}px`;
  const tw = tip.offsetWidth || 0;
  const flip = tw > 0 ? x + tw + offset > containerWidth : x > containerWidth * flipRatio;
  tip.style.setProperty("--tx", flip ? `calc(-100% - ${offset}px)` : `${offset}px`);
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
  sec = Math.max(0, sec);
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
