// 抽屉外壳：打开 / 关闭、焦点归还。具体内容与清理逻辑由各视图（detail.js / connect.js）自己管理。

import { $, $$ } from "../util.js";
import { state } from "../state.js";

let lastFocus = null;
let focusTimer = null;
let activeOnClose = null;

// descriptor: { kind: "connect" } | { kind: "detail", id }
export function openDrawer(descriptor, { onClose = null } = {}) {
  const drawer = $("#drawer");
  if (!drawer.hasAttribute("data-open")) lastFocus = document.activeElement;
  else if (activeOnClose && activeOnClose !== onClose) activeOnClose();
  clearTimeout(focusTimer);
  activeOnClose = onClose;
  state.drawer = descriptor;

  const isHost = descriptor.kind === "detail";
  drawer.setAttribute("data-open", "");
  drawer.setAttribute("aria-hidden", "false");
  $("#detailView").hidden = !isHost;
  $("#connectView").hidden = isHost;
  $("#drawerBeacon").hidden = !isHost;
  $("#drawerPill").hidden = !isHost;
  if (!isHost) delete $("#drawerHead").dataset.status;

  focusTimer = setTimeout(() => {
    focusTimer = null;
    if (state.drawer) $(".close", drawer)?.focus({ preventScroll: true });
  }, 300);
}

export function closeDrawer() {
  clearTimeout(focusTimer);
  focusTimer = null;
  const drawer = $("#drawer");
  drawer.removeAttribute("data-open");
  drawer.setAttribute("aria-hidden", "true");
  state.drawer = null;
  const cleanup = activeOnClose;
  activeOnClose = null;
  cleanup?.();
  lastFocus?.focus?.({ preventScroll: true });
}

export function bindDrawer() {
  for (const c of $$("[data-close]")) c.addEventListener("click", closeDrawer);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && state.drawer) closeDrawer();
  });
}
