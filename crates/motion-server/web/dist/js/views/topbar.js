// 应用栏（全局操作：接入探针、登录 / 账号）与概况（在线数）。登录结果提示也在这里。

import { $, replay } from "../util.js";
import { state } from "../state.js";
import { loginUrl, logout } from "../api.js";
import { openConnect } from "./connect.js";

const LOGIN_ERRORS = {
  forbidden: "这个账号没有管理员权限。",
  denied: "已取消登录。",
  invalid: "登录已过期或无效，请重新登录。",
  failed: "登录失败，请稍后再试。",
};

let lastAlive = null;
let noticeTimer = null;

export function renderTopbar() {
  const loading = !state.ready.snapshot;
  $("#hero").setAttribute("aria-busy", String(loading));
  $("#heroSkel").hidden = !loading;
  $("#heroValue").hidden = loading;
  $("#heroTotalText").hidden = loading;
  if (!loading) {
    const c = state.counts;
    const alive = c.all - c.offline;
    const value = $("#heroValue");
    if (lastAlive !== null && lastAlive !== alive) replay(value, "is-bump");
    lastAlive = alive;
    value.textContent = alive;
    $("#heroTotal").textContent = c.all;
    document.title = c.critical ? `(${c.critical} 严重) 服务器状态` : "服务器状态";
  }
  renderActions();
}

// 身份确定之前只显示占位块，避免先出现“登录”再变成账号
function renderActions() {
  const known = state.ready.session;
  $("#actionsSkel").hidden = known;
  if (!known) return;
  $("#connectBtn").hidden = !state.admin;
  // 用 admin token 访问（脚本场景）时没有邮箱，也就没有可退出的会话
  $("#account").hidden = !state.admin || !state.email;
  $("#accountEmail").textContent = state.email ?? "";
  const login = $("#loginBtn");
  login.hidden = state.admin || !state.loginAvailable;
  login.href = loginUrl(location.pathname + location.search);
}

// 登录回调失败时会跳回首页并带上原因；提示后从地址栏去掉
export function showLoginError() {
  const params = new URLSearchParams(location.search);
  const err = params.get("login_error");
  if (!err) return;
  showNotice(LOGIN_ERRORS[err] ?? LOGIN_ERRORS.failed);
  params.delete("login_error");
  const q = params.toString();
  history.replaceState(null, "", location.pathname + (q ? `?${q}` : "") + location.hash);
}

export function showNotice(text) {
  const n = $("#notice");
  n.textContent = text;
  n.hidden = false;
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => (n.hidden = true), 8000);
}

export function hideNotice() {
  clearTimeout(noticeTimer);
  noticeTimer = null;
  $("#notice").hidden = true;
}

export function bindTopbar() {
  $("#notice").addEventListener("click", hideNotice);
  $("#connectBtn").addEventListener("click", openConnect);
  $("#logoutBtn").addEventListener("click", async () => {
    await logout();
    location.reload();
  });
}
