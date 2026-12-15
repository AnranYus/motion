// 服务器状态看板 — 前端入口（原生 JS 模块，无依赖），内嵌在 motion-server 中。
//
// 数据流：api.js 收数据 → state.js 整理 → 下面的 render() 按区块分发给各视图。
// 三路数据并行加载，各区块在自己的数据到达前显示骨架：
//   GET /auth/session → 顶栏操作、仅管理员可见的列、接入令牌
//   SSE /stream       → 在线数、筛选计数、卡片 / 列表、压力墙的行
//   GET /wall         → 压力墙的格子（之后每分钟刷新一次）

import * as api from "./api.js";
import { state, rebuild, setRenderer, renderNow, scheduleRender, applySnapshot, applyAgent, applyRemoved, applyWall, applySession } from "./state.js";
import { renderTopbar, bindTopbar, showLoginError, showNotice, hideNotice } from "./views/topbar.js";
import { renderWall, bindWall } from "./views/wall.js";
import { renderFleet, bindFleet, resizeFleet } from "./views/fleet.js";
import { bindDrawer } from "./views/drawer.js";
import { bindConnect, renderConnect } from "./views/connect.js";
import { syncDetail, refreshExtras, resizeDetail, bindDetail } from "./views/detail.js";

const WALL_REFRESH_MS = 60_000;

function render() {
  rebuild();
  renderTopbar();
  renderWall();
  renderFleet();
  syncDetail();
  if (state.drawer?.kind === "connect") renderConnect();
}
setRenderer(render);

// ---------- 数据 ----------

// 压力墙每 15 分钟才平移一格，按分钟拉取即可，不放进实时推送；用代际序号避免并发旧响应覆盖新数据
let wallTimer = null;
let wallReqSeq = 0;
async function loadWall() {
  clearTimeout(wallTimer);
  const seq = ++wallReqSeq;
  try {
    const w = await api.fetchWall();
    if (seq === wallReqSeq) {
      applyWall(w);
      scheduleRender();
    }
  } catch {
    // 下次定时再试
  }
  if (seq === wallReqSeq) wallTimer = setTimeout(loadWall, WALL_REFRESH_MS);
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

let streamNotice = false;
function openStream() {
  api.openStream({
    snapshot(o) {
      const reconnected = state.ready.snapshot;
      applySnapshot(o);
      if (streamNotice) {
        streamNotice = false;
        hideNotice();
      }
      renderNow();
      // SSE 重连（含会话登出/过期后服务端主动断开重连）时重新同步身份与令牌
      if (reconnected) loadSession();
    },
    agent(a) {
      if (applyAgent(a)) loadWallSoon();
      if (state.drawer?.kind === "detail" && state.drawer.id === a.id) refreshExtras(a.id);
      scheduleRender();
    },
    removed(id) {
      applyRemoved(id);
      scheduleRender();
    },
    error() {
      if (!streamNotice) {
        streamNotice = true;
        showNotice("实时连接中断，正在尝试重连…");
      }
    },
  });
}

// ---------- 启动 ----------

bindTopbar();
bindWall();
bindFleet();
bindDrawer();
bindConnect();
bindDetail();

// 尺寸变化时重画（迷你图与折线图按像素绘制）
let resizeTimer;
window.addEventListener("resize", () => {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => {
    resizeFleet();
    resizeDetail();
  }, 150);
});

showLoginError();
render(); // 先画骨架
loadSession();
openStream();
loadWall();
