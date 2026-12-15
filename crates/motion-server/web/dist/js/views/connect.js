// 接入说明（仅管理员可见的入口打开）。

import { $, el } from "../util.js";
import { state } from "../state.js";
import { API } from "../api.js";
import { openDrawer } from "./drawer.js";

// 仅含常见安全字符时直接输出，否则用单引号转义，避免令牌里的特殊字符破坏命令
const shQuote = (s) => (/^[A-Za-z0-9._:@%+=,/-]+$/.test(s) ? s : `'${s.replaceAll("'", "'\\''")}'`);
const copyTimers = new WeakMap();

export function renderConnect() {
  const origin = location.origin;
  const token = state.agentToken;
  const hasToken = token != null;
  const code = (text) => el("code", { textContent: text });

  $("#drawerTitle").textContent = "接入探针";
  $("#tokenBox").hidden = !hasToken;
  $("#agentToken").textContent = hasToken ? token : "";
  $("#tokenHint").replaceChildren(
    ...(hasToken
      ? ["仅管理员可见，已自动填入下方命令，也可用作 ", code("MOTION_AGENT_TOKEN"), "。"]
      : ["服务端未设置 ", code("--agent-token"), "，上报接口当前不鉴权，接入时无需令牌。"]),
  );
  $("#runHint").textContent = "名称默认取主机名，标签可用逗号分隔。";

  $("#cmdCopy").textContent = `scp motion-agent user@your-server:/usr/local/bin/`;
  const runLines = [
    `motion-agent`,
    `  --server ${origin}`,
    ...(hasToken ? [`  --token ${shQuote(token)}`] : []),
    `  --name web-01 --tags prod,东京`,
  ];
  $("#cmdRun").textContent = runLines.join(" \\\n");

  const authHeader = hasToken ? `  -H ${shQuote(`Authorization: Bearer ${token}`)} \\\n` : "";
  $("#cmdCurl").textContent = `# 1. 注册（返回上报间隔与配置版本）
curl -X PUT ${origin}${API}/agents/web-01 \\
${authHeader}  -H 'Content-Type: application/json' \\
  -d '{
    "agent_version": "curl", "name": "web-01", "tags": ["prod"],
    "system": { "hostname": "web-01", "os_name": "Ubuntu", "os_version": "24.04", "arch": "x86_64",
                "cpu": { "logical_cores": 8, "physical_cores": 4 }, "memory_total": 17179869184 }
  }'

# 2. 定时上报（seq 每次加 1）
curl -X POST ${origin}${API}/agents/web-01/reports \\
${authHeader}  -H 'Content-Type: application/json' \\
  -d '{
    "seq": 1, "timestamp_ms": '"$(date +%s000)"', "config_version": 0,
    "cpu": { "usage": 37.5, "load_average": [0.8, 0.7, 0.6] },
    "memory": { "total": 17179869184, "used": 8589934592, "available": 8589934592 },
    "disks": [ { "name": "sda", "total": 214748364800, "used": 96636764160, "read_bps": 0, "write_bps": 0, "busy_percent": 0 } ],
    "networks": [ { "name": "eth0", "rx_bps": 1048576, "tx_bps": 262144 } ]
  }'`;
  const t = state.thresholds;
  $("#ruleText").textContent =
    `超过 ${state.offlineAfter / 1000} 秒未上报判为离线。` +
    `CPU ≥ ${t.cpu.warning}%、内存 ≥ ${t.mem.warning}%、磁盘 ≥ ${t.disk.warning}% 为告警；` +
    `CPU ≥ ${t.cpu.critical}%、内存 ≥ ${t.mem.critical}%、磁盘 ≥ ${t.disk.critical}% 为严重。` +
    `磁盘按最满的那块物理硬盘计算；GPU 只做展示，不参与判定。`;
}

export function openConnect() {
  renderConnect();
  openDrawer({ kind: "connect" });
}

export function bindConnect() {
  $("#connectView").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-copy]");
    if (!b) return;
    const target = document.getElementById(b.dataset.copy);
    if (!target) return;
    try {
      await navigator.clipboard.writeText(target.textContent);
      b.textContent = "已复制";
    } catch {
      b.textContent = "复制失败";
    }
    clearTimeout(copyTimers.get(b));
    copyTimers.set(
      b,
      setTimeout(() => (b.textContent = "复制"), 1500),
    );
  });
}
