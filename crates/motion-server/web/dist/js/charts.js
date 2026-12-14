// 卡片迷你图与详情折线图。纯绘制，数据由调用方传入。

import { $, el, svg, fmtClock } from "./util.js";
import { state } from "./state.js";

// 卡片迷你图的系列：CPU 实线带浅色面积；有显卡时叠一条 GPU 虚线，端点用空心圆
export const sparkSeries = (s) => [{ values: s.spark }, s.sparkGpu ? { values: s.sparkGpu, dash: true } : null].filter(Boolean);

export function drawSpark(node, series) {
  const w = node.clientWidth || 250;
  const h = 40;
  node.setAttribute("viewBox", `0 0 ${w} ${h}`);
  const pad = 5;
  // 右对齐：最新点永远在最右侧，步长按服务端 2 分钟窗口点数自适应
  const slots = Math.max(2, ...series.map((s) => s.values.length), Math.round(120_000 / (state.interval || 5000)) + 1);
  const step = (w - pad * 2) / (slots - 1);
  const y = (v) => pad + (1 - v / 100) * (h - pad * 2);

  const layers = [];
  const marks = [];
  for (const { values, dash } of series) {
    const n = values.length;
    if (n < 2) continue;
    const xr = (i) => w - pad - (n - 1 - i) * step;
    // null 表示离线断档：断开线段
    const runs = [];
    let run = null;
    values.forEach((v, i) => {
      if (v == null) return (run = null);
      if (!run) runs.push((run = []));
      run.push(i);
    });
    let d = "";
    let area = "";
    for (const r of runs) {
      const seg = r.map((i, k) => `${k ? "L" : "M"}${xr(i).toFixed(1)},${y(values[i]).toFixed(1)}`).join("");
      d += seg;
      if (r.length > 1) area += `${seg}L${xr(r.at(-1)).toFixed(1)},${h - pad}L${xr(r[0]).toFixed(1)},${h - pad}Z`;
    }
    if (!dash) layers.unshift(svg("path", { d: area, fill: "var(--series-mono)", "fill-opacity": 0.1 }));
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

export function lineChart(root, opts) {
  const plot = $(".chart__plot", root);
  const w = plot.clientWidth || 520;
  const h = plot.clientHeight || 150;
  const m = { top: 8, right: opts.endLabels ? 44 : 10, bottom: 20, left: 48 };
  const iw = w - m.left - m.right;
  const ih = h - m.top - m.bottom;
  const { times, series } = opts;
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
  for (const ser of series) {
    let d = "";
    const runs = [];
    let run = null;
    ser.values.forEach((v, i) => {
      const gap = i > 0 && times[i] - times[i - 1] > state.offlineAfter;
      if (v == null || gap) run = null;
      if (v == null) return;
      if (!run) runs.push((run = []));
      run.push(i);
    });
    for (const r of runs) {
      const seg = r.map((i, k) => `${k ? "L" : "M"}${x(times[i]).toFixed(1)},${y(ser.values[i]).toFixed(1)}`).join("");
      d += seg;
      if (opts.area && r.length > 1) {
        s.append(svg("path", { d: `${seg}L${x(times[r.at(-1)])},${y(0)}L${x(times[r[0]])},${y(0)}Z`, fill: ser.color, "fill-opacity": 0.1 }));
      }
    }
    if (!d) continue;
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

  let tip = $(".tooltip", plot);
  if (!tip) {
    tip = el("div", { class: "tooltip", hidden: true });
    plot.append(tip);
  }
  plot.replaceChildren(s, tip);

  const show = (i) => {
    if (n === 0 || i == null) return hide();
    i = Math.max(0, Math.min(n - 1, i));
    plot._idx = i;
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
    tip.replaceChildren(
      el("div", { class: "tooltip__time", textContent: fmtClock(times[i]) }),
      ...series.map((ser) =>
        el("div", { class: "tooltip__row" }, el("i", { style: `--k: ${ser.color}` }), el("b", { textContent: opts.fmt(ser.values[i]) }), el("span", { textContent: ser.name })),
      ),
    );
    tip.hidden = false;
    const flip = cx > w * 0.6;
    tip.style.left = `${cx}px`;
    tip.style.setProperty("--tx", flip ? "calc(-100% - 12px)" : "12px");
  };
  const hide = () => {
    plot._idx = null;
    cross.setAttribute("visibility", "hidden");
    tip.hidden = true;
  };
  const nearest = (clientX) => {
    const r = plot.getBoundingClientRect();
    const px = ((clientX - r.left) / r.width) * w;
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

  plot.onpointermove = (e) => show(nearest(e.clientX));
  plot.onpointerleave = hide;
  plot.onblur = hide;
  plot.onkeydown = (e) => {
    if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
      e.preventDefault();
      const cur = plot._idx ?? n - 1;
      show(cur + (e.key === "ArrowLeft" ? -1 : 1));
    } else if (e.key === "Escape") hide();
  };
  plot.onfocus = () => show(n - 1);

  // 数据刷新时保持悬停的位置（最新点则跟随最新）
  if (plot._idx != null) show(plot._idx >= n - 2 ? n - 1 : plot._idx);
}
