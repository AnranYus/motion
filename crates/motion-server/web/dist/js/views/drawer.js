// 抽屉外壳：打开 / 关闭、焦点归还。内容由 detail.js（主机详情）与 connect.js（接入说明）填充。

import { $, $$ } from "../util.js";
import { state } from "../state.js";

let lastFocus = null;

// mode: "connect" 或主机 id
export function openDrawer(mode) {
  const drawer = $("#drawer");
  if (!drawer.hasAttribute("data-open")) lastFocus = document.activeElement;
  state.drawer = mode;
  drawer.setAttribute("data-open", "");
  drawer.setAttribute("aria-hidden", "false");
  $("#detailView").hidden = mode === "connect";
  $("#connectView").hidden = mode !== "connect";
  const isHost = mode !== "connect";
  $("#drawerBeacon").hidden = !isHost;
  $("#drawerPill").hidden = !isHost;
  setTimeout(() => $(".close", drawer).focus({ preventScroll: true }), 300);
}

export function closeDrawer() {
  const drawer = $("#drawer");
  drawer.removeAttribute("data-open");
  drawer.setAttribute("aria-hidden", "true");
  state.drawer = null;
  state.detail = null;
  lastFocus?.focus?.({ preventScroll: true });
}

export function bindDrawer() {
  for (const c of $$("[data-close]")) c.addEventListener("click", closeDrawer);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && state.drawer && !e.target.closest?.(".chart__plot")) closeDrawer();
  });
  // 代码块的复制按钮
  document.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-copy]");
    if (!b) return;
    try {
      await navigator.clipboard.writeText($(`#${b.dataset.copy}`).textContent);
      b.textContent = "已复制";
    } catch {
      b.textContent = "复制失败";
    }
    setTimeout(() => (b.textContent = "复制"), 1500);
  });
}
