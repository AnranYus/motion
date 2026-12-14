// 接入说明（仅管理员可见的入口打开）。

import { $ } from "../util.js";
import { state } from "../state.js";
import { API } from "../api.js";
import { openDrawer } from "./drawer.js";

export function openConnect() {
  const origin = location.origin;
  $("#drawerTitle").textContent = "接入探针";
  $("#cmdCopy").textContent = `scp motion-agent user@your-server:/usr/local/bin/`;
  $("#cmdRun").textContent = `motion-agent \\\n  --server ${origin} \\\n  --token <agent-token> \\\n  --name web-01 --tags prod,东京`;
  $("#cmdCurl").textContent = `# 1. 注册（返回上报间隔与配置版本）
curl -X PUT ${origin}${API}/agents/web-01 \\
  -H 'Authorization: Bearer <agent-token>' \\
  -H 'Content-Type: application/json' \\
  -d '{
    "agent_version": "curl", "name": "web-01", "tags": ["prod"],
    "system": { "hostname": "web-01", "os_name": "Ubuntu", "os_version": "24.04", "arch": "x86_64",
                "cpu": { "logical_cores": 8, "physical_cores": 4 }, "memory_total": 17179869184 }
  }'

# 2. 定时上报（seq 每次加 1）
curl -X POST ${origin}${API}/agents/web-01/reports \\
  -H 'Authorization: Bearer <agent-token>' \\
  -H 'Content-Type: application/json' \\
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
  openDrawer("connect");
}
