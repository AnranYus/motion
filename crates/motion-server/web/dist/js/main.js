// 服务器状态看板 — 前端入口（原生 JS 模块，无依赖），内嵌在 motion-server 中。
//
// 数据流：api.js 收数据 → state.js 整理 → 下面的 render() 按区块分发给各视图。
// 三路数据并行加载，各区块在自己的数据到达前显示骨架：
//   GET /auth/session → 顶栏操作、仅管理员可见的列
//   SSE /stream       → 在线数、筛选计数、卡片 / 列表、压力墙的行
//   GET /wall         → 压力墙的格子（之后每分钟刷新一次）

import * as api from "./api.js";
import { state, rebuild, setRenderer, renderNow, scheduleRender, applySnapshot, applyAgent, applyRemoved, applyWall, applySession } from "./state.js";
import { renderTopbar, bindTopbar, showLoginError } from "./views/topbar.js";
import { renderWall, bindWall } from "./views/wall.js";
import { renderFleet, bindFleet, resizeFleet } from "./views/fleet.js";
import { bindDrawer } from "./views/drawer.js";
import { syncDetail, refreshExtras, renderDetail, bindDetail } from "./views/detail.js";

const WALL_REFRESH_MS = 60_000;

function render() {
  rebuild();
  renderTopbar();
  renderWall();
  renderFleet();
  syncDetail();
}
setRenderer(render);

// ---------- 数据 ----------

// 压力墙每 15 分钟才平移一格，按分钟拉取即可，不放进实时推送
let wallTimer = null;
async function loadWall() {
  clearTimeout(wallTimer);
  try {
    applyWall(await api.fetchWall());
    scheduleRender();
  } catch {
    // 下次定时再试
  }
  wallTimer = setTimeout(loadWall, WALL_REFRESH_MS);
}
// 新接入的主机还不在压力墙里，稍后补拉一次
let wallSoon = null;
const loadWallSoon = () => (wallSoon ??= setTimeout(() => ((wallSoon = null), loadWall()), 2000));

async function loadSession() {
  let s = null;
  try {
    s = await api.fetchSession();
  } catch {
    // 拿不到身份时按公开访问处理
  }
  applySession(s);
  renderNow();
}

function openStream() {
  api.openStream({
    snapshot(o) {
      applySnapshot(o);
      renderNow();
    },
    agent(a) {
      if (applyAgent(a)) loadWallSoon();
      if (state.drawer === a.id) refreshExtras(a.id);
      scheduleRender();
    },
    removed(id) {
      applyRemoved(id);
      scheduleRender();
    },
  });
}

// ---------- 启动 ----------

bindTopbar();
bindWall();
bindFleet();
bindDrawer();
bindDetail();

// 尺寸变化时重画（迷你图与折线图按像素绘制）
let resizeTimer;
window.addEventListener("resize", () => {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => {
    resizeFleet();
    if (state.detail) renderDetail();
  }, 150);
});

showLoginError();
render(); // 先画骨架
loadSession();
openStream();
loadWall();
