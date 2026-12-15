// 卡片迷你图与详情折线图。纯绘制模块：不依赖全局 state，数据与参数全部由调用方传入。

import { $, el, svg, fmtClock, showTooltip } from "./util.js";

// 卡片迷你图的系列：CPU 实线带浅色面积；有显卡时叠一条 GPU 虚线，端点用空心圆
export const sparkSeries = (s) => [{ values: s.spark }, s.sparkGpu ? { values: s.sparkGpu, dash: true } : null].filter(Boolean);

// 将含断档（null 或时间跨度过大）的数值序列拆分为折线与面积 SVG path
function buildSeriesPaths(values, xAt, yAt, baselineY, isGap = () => false) {
  const runs = [];
  let run = null;
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (v == null || isGap(i)) run = null;
    if (v == null) continue;
    if (!run) runs.push((run = []));
    run.push(i);
  }
  const base = baselineY.toFixed(1);
  let d = "";
  let area = "";
  for (const r of runs) {
    const seg = r.map((i, k) => `${k ? "L" : "M"}${xAt(i).toFixed(1)},${yAt(values[i]).toFixed(1)}`).join("");
    d += seg;
    if (r.length > 1) area += `${seg}L${xAt(r.at(-1)).toFixed(1)},${base}L${xAt(r[0]).toFixed(1)},${base}Z`;
  }
  return { d, area };
}

export function drawSpark(node, series, { intervalMs = 5000 } = {}) {
  const w = node.clientWidth || 250;
  const h = 40;
  node.setAttribute("viewBox", `0 0 ${w} ${h}`);
  const pad = 5;
  // 右对齐：最新点永远在最右侧，步长按服务端 2 分钟窗口点数自适应
  const slots = Math.max(2, ...series.map((s) => s.values.length), Math.round(120_000 / (intervalMs || 5000)) + 1);
  const step = (w - pad * 2) / (slots - 1);
  const y = (v) => pad + (1 - v / 100) * (h - pad * 2);

  const layers = [];
  const marks = [];
  for (const { values, dash } of series) {
    const n = values.length;
    if (n < 2) continue;
    const xr = (i) => w - pad - (n - 1 - i) * step;
    const { d, area } = buildSeriesPaths(values, xr, y, h - pad);
    if (!d) continue;
    if (!dash && area) layers.unshift(svg("path", { d: area, fill: "var(--series-mono)", "fill-opacity": 0.1 }));
    layers.push(
      svg("path", {
        d,
        fill: "none",
        stroke: "var(--series-mono)",
        "stroke-width": 2,
        "stroke-linejoin": "round",
        // 虚线用平头，圆头会把间隙吃掉
        "stroke-linecap": dash ? "butt" : "round",
        ...(dash ? { "stroke-dasharray": "4 3" } : {}),
      }),
    );
    const last = values[n - 1];
    if (last != null) {
      marks.push(
        dash
          ? svg("circle", { cx: xr(n - 1), cy: y(last), r: 3.5, fill: "var(--panel)", stroke: "var(--series-mono)", "stroke-width": 2 })
          : svg("circle", { cx: xr(n - 1), cy: y(last), r: 4, fill: "var(--series-mono)", stroke: "var(--panel)", "stroke-width": 2 }),
      );
    }
  }
  if (!layers.length) return node.replaceChildren();
  node.replaceChildren(svg("line", { x1: pad, x2: w - pad, y1: h - pad, y2: h - pad, stroke: "var(--axis)", "stroke-width": 1 }), ...layers, ...marks);
}

// ---------- 折线图：2px 线、发丝网格、十字准线 + 提示 ----------
function niceMax(v) {
  if (!v || v <= 0) return 1024;
  const exp = 1024 ** Math.floor(Math.log(v) / Math.log(1024));
  const n = v / exp;
  const step = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000].find((s) => s >= n) ?? 1024;
  return step * exp;
}

// 每个图表容器的交互态保存在 WeakMap，避免 DOM expando 与每次重绘重绑监听器
const plotMeta = new WeakMap();

function bindPlotOnce(plot) {
  let meta = plotMeta.get(plot);
  if (meta) return meta;
  meta = { ts: null, followTail: false, show: () => {}, hide: () => {}, nearest: () => 0, curIndex: () => null, len: 0 };
  plotMeta.set(plot, meta);

  plot.addEventListener("pointermove", (e) => meta.show(meta.nearest(e.clientX)));
  plot.addEventListener("pointerleave", () => meta.hide());
  plot.addEventListener("blur", () => meta.hide());
  plot.addEventListener("focus", () => meta.show(meta.len - 1));
  plot.addEventListener("keydown", (e) => {
    if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
      e.preventDefault();
      const cur = meta.curIndex() ?? meta.len - 1;
      meta.show(cur + (e.key === "ArrowLeft" ? -1 : 1));
    } else if (e.key === "Escape" && meta.ts != null) {
      // 仅在提示层处于打开态时拦截首次 Esc；再按一次 Esc 正常冒泡关闭抽屉
      e.stopPropagation();
      meta.hide();
    }
  });
  return meta;
}

export function lineChart(root, opts) {
  const plot = $(".chart__plot", root);
  const meta = bindPlotOnce(plot);
  const w = plot.clientWidth || 520;
  const h = plot.clientHeight || 150;
  const m = { top: 8, right: opts.endLabels ? 44 : 10, bottom: 20, left: 48 };
  const iw = w - m.left - m.right;
  const ih = h - m.top - m.bottom;
  const { times, series } = opts;
  const gapMs = opts.gapMs ?? 20_000;
  const n = times.length;

  const max = opts.max ?? niceMax(Math.max(0, ...series.flatMap((s) => s.values.filter((v) => v != null))));
  const t0 = times[0] ?? 0;
  const t1 = times[n - 1] ?? 1;
  const x = (t) => m.left + (n < 2 ? iw : ((t - t0) / (t1 - t0 || 1)) * iw);
  const y = (v) => m.top + (1 - Math.min(v, max) / max) * ih;

  const s = svg("svg", { viewBox: `0 0 ${w} ${h}`, role: "img", "aria-label": series.map((x) => x.name).join("、") });

  // 网格与刻度
  for (const f of [0, 0.5, 1]) {
    const v = max * f;
    const yy = y(v);
    s.append(svg("line", { x1: m.left, x2: m.left + iw, y1: yy, y2: yy, stroke: f === 0 ? "var(--axis)" : "var(--line)", "stroke-width": 1 }));
    const t = svg("text", { x: m.left - 8, y: yy + 3, "text-anchor": "end", class: "axis-text" });
    t.textContent = opts.tick(v);
    s.append(t);
  }
  if (n >= 2) {
    for (const [tt, anchor] of [[t0, "start"], [t1, "end"]]) {
      const t = svg("text", { x: x(tt), y: h - 4, "text-anchor": anchor, class: "axis-text" });
      t.textContent = fmtClock(tt);
      s.append(t);
    }
  }

  // 历史还在加载时由骨架占位，不显示提示文字
  if (n === 0 && !opts.loading) {
    const t = svg("text", { x: m.left + iw / 2, y: m.top + ih / 2, "text-anchor": "middle", class: "axis-text" });
    t.textContent = "等待数据…";
    s.append(t);
  }

  // 线：遇到空值或离线断档（两点间隔超过离线阈值）时断开，不把空白“连”起来
  const ends = [];
  const isGap = (i) => i > 0 && times[i] - times[i - 1] > gapMs;
  for (const ser of series) {
    const { d, area } = buildSeriesPaths(ser.values, (i) => x(times[i]), y, y(0), isGap);
    if (!d) continue;
    if (opts.area && area) {
      s.append(svg("path", { d: area, fill: ser.color, "fill-opacity": 0.1 }));
    }
    s.append(svg("path", { d, fill: "none", stroke: ser.color, "stroke-width": 2, "stroke-linejoin": "round", "stroke-linecap": "round" }));
    const li = ser.values.findLastIndex((v) => v != null);
    if (li >= 0) {
      const cx = x(times[li]);
      const cy = y(ser.values[li]);
      s.append(svg("circle", { cx, cy, r: 4, fill: ser.color, stroke: "var(--surface)", "stroke-width": 2 }));
      ends.push({ name: ser.name, cx, cy });
    }
  }

  // 端点直接标注；挤在一起就交给图例
  if (opts.endLabels && ends.length > 1) {
    const sorted = [...ends].sort((a, b) => a.cy - b.cy);
    const apart = sorted.every((e, i) => i === 0 || e.cy - sorted[i - 1].cy >= 13);
    if (apart) {
      for (const e of ends) {
        const t = svg("text", { x: e.cx + 8, y: e.cy + 4, class: "end-label" });
        t.textContent = e.name;
        s.append(t);
      }
    }
  }

  // 十字准线层
  const cross = svg("g", { visibility: "hidden" });
  const vline = svg("line", { y1: m.top, y2: m.top + ih, stroke: "var(--ink-3)", "stroke-width": 1 });
  cross.append(vline);
  const dots = series.map((ser) => {
    const c = svg("circle", { r: 4, fill: ser.color, stroke: "var(--surface)", "stroke-width": 2 });
    cross.append(c);
    return c;
  });
  s.append(cross);

  const tip = $(".tooltip", plot) ?? el("div", { class: "tooltip", hidden: true });
  plot.replaceChildren(s, tip);

  const hide = () => {
    meta.ts = null;
    meta.followTail = false;
    cross.setAttribute("visibility", "hidden");
    tip.hidden = true;
  };
  const show = (i) => {
    if (n === 0 || i == null) return hide();
    i = Math.max(0, Math.min(n - 1, i));
    meta.ts = times[i];
    meta.followTail = i === n - 1;
    const cx = x(times[i]);
    vline.setAttribute("x1", cx);
    vline.setAttribute("x2", cx);
    series.forEach((ser, k) => {
      const v = ser.values[i];
      dots[k].setAttribute("visibility", v == null ? "hidden" : "visible");
      if (v != null) {
        dots[k].setAttribute("cx", cx);
        dots[k].setAttribute("cy", y(v));
      }
    });
    cross.setAttribute("visibility", "visible");
    showTooltip(tip, {
      title: fmtClock(times[i]),
      rows: series.map((ser) => ({ color: ser.color, value: opts.fmt(ser.values[i]), label: ser.name })),
      x: cx,
      containerWidth: w,
      offset: 12,
      flipRatio: 0.6,
    });
  };
  const nearest = (clientX) => {
    const r = plot.getBoundingClientRect();
    const px = ((clientX - r.left) / (r.width || 1)) * w;
    let best = 0;
    let bd = Infinity;
    for (let i = 0; i < n; i++) {
      const dd = Math.abs(x(times[i]) - px);
      if (dd < bd) {
        bd = dd;
        best = i;
      }
    }
    return best;
  };

  meta.len = n;
  meta.show = show;
  meta.hide = hide;
  meta.nearest = nearest;
  meta.curIndex = () => {
    if (meta.ts == null || n === 0) return null;
    const exact = times.indexOf(meta.ts);
    if (exact >= 0) return exact;
    return meta.followTail ? n - 1 : null;
  };

  // 数据刷新时按时间戳保持悬停位置（若原本停在最新点则跟随最新点）
  if (meta.ts != null) {
    const idx = meta.followTail ? n - 1 : times.indexOf(meta.ts);
    if (idx >= 0) show(idx);
    else hide();
  }
}
