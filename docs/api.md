# motion API v1

数据结构的权威定义在 `crates/motion-proto/src/`（`ingest` / `metrics` / `query` / `error`），本文档说明交互流程与语义。

## 约定

| 项目 | 约定 |
|---|---|
| 前缀 | `/api/v1` |
| 编码 | JSON；请求体可 `Content-Encoding: gzip`，响应按 `Accept-Encoding` 压缩（SSE 除外） |
| 时间 | Unix 毫秒以 `_ms` 结尾；秒级时间或时长以 `_s` 结尾 |
| 单位 | 字节；速率为 bytes/s（`*_bps`）；百分比 0–100 |
| 可选字段 | 缺失或为空时省略；客户端需容忍未知字段与未知枚举值 |
| 请求体上限 | 解压后 8 MiB，超出返回 413 `payload_too_large` |
| agent id | 1–64 个字符 `[A-Za-z0-9._-]`；motion-agent 首次启动时生成 UUIDv7 并持久化。id 出现在公开接口中，因此不含任何主机信息 |

## 访问控制

只有两级：**公开**与**管理员**。agent 上报使用独立的机器凭据，不属于这两级。

| 身份 | 凭据 | 说明 |
|---|---|---|
| 公开 | 无 | 任何人都能看到主机状态、指标、压力墙与历史 |
| 管理员 | OAuth 登录后的会话 Cookie | 浏览器使用，见下文「登录」 |
| 管理员 | `Authorization: Bearer <admin token>`（`--admin-token`） | 供脚本调用 |
| agent | `Authorization: Bearer <agent token>`（`--agent-token`） | 只能调用上报接口；未配置时上报不鉴权 |

**既没有配置 OAuth 也没有配置 admin token 时，没有人是管理员**，只能访问公开数据。

### 哪些信息公开

查询接口按访问者身份裁剪字段：同一个接口，管理员得到完整数据，公开访问时下表中「仅管理员」的字段不出现。裁剪规则统一实现在 `motion-proto` 各类型的 `redact()` 中。

| 数据 | 公开 | 理由 |
|---|---|---|
| 显示名称、主机名、标签、状态 | ✓ | 状态页的基本内容 |
| CPU / 内存 / 磁盘 / GPU 占用、负载、网络速率、迷你图、压力墙、历史曲线 | ✓ | 状态页核心 |
| 系统名与版本、架构、CPU 型号与核数、内存、GPU 与硬盘型号及容量 | ✓ | 粒度粗，风险低 |
| 运行时长、首次接入、最后上报 | ✓ | — |
| IP 地址（`ip`、`ips`、`remote_addr`） | 仅管理员 | 暴露网络结构 |
| 内核版本、agent 版本 | 仅管理员 | 可据此判断已知漏洞 |
| 原始上报（`report`：网卡名等明细） | 仅管理员 | 公开层只给整理过的字段 |
| 进程列表 | 仅管理员 | 命令行常含密码、token |
| 上报令牌（`agent_token`） | 仅管理员 | 防止未授权主机伪造上报 |
| 删除主机 | 仅管理员 | 写操作 |

## 接口一览

| 方法 | 路径 | 身份 | 说明 |
|---|---|---|---|
| GET | `/health` | 公开 | 健康检查；版本、运行时长、主机数仅管理员可见 |
| GET | `/agents` | 公开 | 总览：所有主机的摘要、阈值、server 时间 |
| GET | `/stream` | 公开 | SSE：总览快照 + 增量变化 |
| GET | `/wall` | 公开 | 压力墙：过去 24 小时 × 15 分钟 |
| GET | `/agents/{id}` | 公开 | 主机详情：摘要 + 系统与硬件信息 |
| GET | `/agents/{id}/metrics` | 公开 | 历史时间序列 |
| GET | `/agents/{id}/processes` | 管理员 | 最近一次进程列表（默认不采集，见下文） |
| DELETE | `/agents/{id}` | 管理员 | 删除主机及其全部数据 |
| GET | `/auth/session` | 公开 | 当前身份 |
| GET | `/auth/login` | 公开 | 跳转到 OAuth 提供方登录 |
| GET | `/auth/callback` | 公开 | OAuth 回调 |
| POST | `/auth/logout` | 公开 | 退出登录 |
| PUT | `/agents/{id}` | agent | 注册 / 重新注册（Hello） |
| POST | `/agents/{id}/reports` | agent | 周期上报 |

## 登录

管理员通过 OpenID Connect 登录，不由 server 自己管理密码。凡是支持 OIDC 的提供方都可以接入，比如 Google、Microsoft、GitLab、Keycloak、Authentik。GitHub 不支持 OIDC 登录，暂不支持。

```
motion-server \
  --oidc-issuer https://accounts.google.com \
  --oidc-client-id <client id> \
  --oidc-client-secret <client secret> \
  --public-url https://monitor.example.com \
  --admin-email alice@example.com,bob@example.com
```

| 参数 | 环境变量 | 说明 |
|---|---|---|
| `--oidc-issuer` | `MOTION_OIDC_ISSUER` | 提供方地址，必须是 https；server 从 `<issuer>/.well-known/openid-configuration` 读取端点 |
| `--oidc-client-id` / `--oidc-client-secret` | `MOTION_OIDC_CLIENT_ID` / `MOTION_OIDC_CLIENT_SECRET` | 在提供方后台创建「Web 应用」类型的 OAuth 客户端后获得 |
| `--public-url` | `MOTION_PUBLIC_URL` | 浏览器访问 server 的外部地址。在提供方后台登记的回调地址必须是 `<public-url>/api/v1/auth/callback`（启动日志会打印出来） |
| `--admin-email` | `MOTION_ADMIN_EMAILS` | 管理员邮箱白名单，逗号分隔，不区分大小写 |
| `--session-days` | — | 会话有效天数，默认 7 |

> Google 只接受 https 的回调地址（`http://localhost` 除外），所以 server 需要通过 https 域名访问，一般在前面放一个反向代理（Caddy、nginx）来提供 TLS。

### 流程

1. 前端跳转到 `GET /auth/login?return_to=<站内路径>`。server 生成 state、nonce 与 PKCE 参数，把 state 写入 `motion_login` Cookie（`SameSite=Lax`，10 分钟），然后跳转到提供方的授权页。
2. 提供方跳回 `GET /auth/callback?code=&state=`。server 依次完成：
   - 核对 state 与浏览器 Cookie 是否一致（防止登录 CSRF）。
   - 用授权码和 PKCE verifier 换取 ID Token。
   - 校验签发方、受众、过期时间、nonce，以及 `email_verified`。
3. 邮箱在白名单中：创建会话，设置 `motion_session` Cookie（`HttpOnly; SameSite=Strict`，经 https 访问时加 `Secure`），然后跳回 `return_to`。`return_to` 只允许站内路径，防止被用来跳转到外部网站。
4. 否则跳回 `/?login_error=<原因>`，不创建会话：

| 原因 | 含义 |
|---|---|
| `forbidden` | 登录成功，但邮箱不在管理员白名单中 |
| `denied` | 用户在提供方取消了授权 |
| `invalid` | state 缺失、过期、已用过，或与浏览器不符 |
| `failed` | 提供方返回错误，或 ID Token 校验失败 |

- ID Token 是 server 通过 TLS 直接从提供方的 token 端点取得的，按 OIDC Core 3.1.3.7 可以凭 TLS 确认来源，因此不校验 JWT 签名。
- 会话令牌是 256 位随机数，数据库里只保存它的 SHA-256。server 重启不会让管理员掉线。
- `POST /auth/logout` 删除会话。以该会话打开的 SSE 连接会在下一个事件时断开，浏览器重连后得到公开数据。

### GET `/auth/session`

```json
{ "admin": true, "email": "alice@example.com", "login_available": true, "agent_token": "…" }
```

- `email` 只在通过 OAuth 登录时出现，用 admin token 访问时没有。
- `login_available` 表示 server 是否配置了 OAuth，前端据此决定是否显示登录入口。
- `agent_token` 仅在管理员访问且 server 配置了 `--agent-token` 时出现，供前端接入说明展示；响应带 `Cache-Control: no-store`。

## 上报：agent → server

```
agent                                   server
  │ PUT /agents/{id}  Hello               │
  │──────────────────────────────────────▶│ 创建/更新主机，重置序号去重状态
  │◀──────────────────────────────────────│ HelloAck {server_time_ms, config: {version, …}}
  │                                       │
  │ 每 config.report_interval_ms（默认 5 s）：
  │ POST /agents/{id}/reports  Report      │
  │──────────────────────────────────────▶│
  │◀──────────────────────────────────────│ ReportAck {}            配置未变
  │◀──────────────────────────────────────│ ReportAck {config:{…}}  配置已变 → 立即采用
  │                                       │
  │ 收到 404 unknown_agent（主机被删除）  │
  │──── 重新 PUT Hello，然后继续上报 ────▶│
```

### PUT `/agents/{id}`：Hello

```json
{
  "agent_version": "0.1.0",
  "name": "web-01",
  "tags": ["prod", "东京"],
  "ips": ["10.0.1.10", "2001:db8::10"],
  "system": {
    "hostname": "ip-10-0-1-10", "os_name": "Ubuntu", "os_version": "24.04",
    "kernel_version": "6.8.0", "arch": "x86_64", "boot_time_s": 1795800000,
    "cpu": { "vendor": "GenuineIntel", "brand": "Intel Xeon Gold 6338", "logical_cores": 8, "physical_cores": 4, "packages": 1 },
    "memory_total": 17179869184
  }
}
```

- `name` 是显示名称，缺省时用主机名。
- `tags` 最多保留 8 个，每个最长 32 字符，重复的会合并。
- `ips` 是本机网卡地址：已排除 loopback、链路本地地址和虚拟网卡，IPv4 在前。地址变化时 agent 会重新发送 Hello。
- server 还会记录连接的来源地址。agent 没有上报 IP 时，摘要里的 `ip` 用来源地址兜底。

响应：

```json
{
  "server_time_ms": 1795939839734,
  "config": {
    "version": 4218923410123456,
    "report_interval_ms": 5000,
    "process_interval_ms": 0,
    "process_limit": 0
  }
}
```

agent 以 `server_time_ms - 本地时间` 作为时钟偏差，校正之后所有上报的 `timestamp_ms`。

采集策略由 server 启动参数统一配置，与前端是否在查看无关：

| 参数 | 默认 | 说明 |
|---|---|---|
| `--report-interval-ms` | 5000 | 上报间隔 |
| `--process-interval-ms` | 0 | 进程列表采集间隔，0 表示不采集 |
| `--process-limit` | 0 | 只上报资源占用最高的前 N 个进程，0 表示全部 |

`config.version` 是配置内容的确定性指纹（FNV-1a，53 位非零整数），与 `ReportAck.config` 格式完全一致。server 换了参数重启后指纹会变，agent 在下一次上报的响应中收到新配置。

### POST `/agents/{id}/reports`：Report

```json
{
  "seq": 42,
  "timestamp_ms": 1795939840000,
  "config_version": 4218923410123456,
  "cpu": { "usage": 12.5, "cores": [10.0, 15.0], "frequency_mhz": [3800, 4100], "temperature": 52.0, "load_average": [0.3, 0.2, 0.1] },
  "memory": { "total": 16729006080, "used": 1181116006, "available": 15547890074, "cached": 9000000000, "swap_total": 4294967296, "swap_used": 0 },
  "disks": [
    { "name": "nvme0n1", "model": "Samsung SSD 990 PRO 2TB", "total": 2000398934016, "used": 412316860416, "read_bps": 1036185, "write_bps": 4096, "busy_percent": 0.5 },
    { "name": "dm-0", "is_virtual": true, "total": 536870912000, "used": 120259084288, "read_bps": 0, "write_bps": 0, "busy_percent": 0.0 }
  ],
  "networks": [ { "name": "eth0", "speed_mbps": 1000, "rx_bps": 3686, "tx_bps": 197 }, { "name": "lo", "is_loopback": true, "rx_bps": 0, "tx_bps": 0 } ],
  "gpus": [ { "name": "NVIDIA GeForce RTX 4080", "vendor": "nvidia", "utilization": 30.0, "memory_used": 2147483648, "memory_total": 17179869184, "temperature": 55.0, "power_mw": 85000 } ]
}
```

- 上报的是 **agent 算好的速率/占用率**，不是累计计数器；丢一次上报不影响后续数据。
- **硬盘**按整盘上报（不含分区）：
  - `total` 是设备容量。
  - `used` 是盘上已挂载的文件系统占用的空间；未挂载的分区、swap 分区计为未使用。
  - 对 LVM / RAID / dm-crypt 这类虚拟设备，文件系统的占用会同时计入虚拟盘（`is_virtual`）和底层物理盘；跨多块盘时按容量比例分摊。主机合计时只统计物理盘。
- `seq` 在 agent 进程生命周期内单调递增。server 收到 Hello 时重置去重状态；之后序号不大于上次已接收值的上报会被忽略，但仍返回 200，因此超时后可以直接重试。
- 断线期间缓冲的上报会在恢复后按顺序补发：它们写入历史，但不覆盖更新的卡片数据。
- `processes` 只在 `config.process_interval_ms > 0` 时出现。
- 枚举取值：`vendor` 为 `amd | nvidia | intel | apple | unknown`；进程 `state` 为 `running | sleeping | disk_sleep | stopped | zombie | idle | dead | unknown`。

## 状态判定

| 状态 | 条件 |
|---|---|
| `offline` | 超过 `offline_after_ms`（= 3 × 上报间隔 + 5 s，默认 20 s）未上报 |
| `critical` | CPU ≥ 90%、内存 ≥ 90%、最满的物理硬盘 ≥ 95%，任一满足 |
| `warning` | CPU ≥ 75%、内存 ≥ 80%、最满的物理硬盘 ≥ 85%，任一满足 |
| `online` | 其余 |

GPU 不参与判定：训练、渲染时跑满是正常负载。阈值随 `/agents` 和 `snapshot` 一起下发，前端用它给指标条着色，与服务端判定保持一致。

## 查询：前端 → server

### GET `/agents`：总览

```json
{
  "now_ms": 1795939840500,
  "report_interval_ms": 5000,
  "offline_after_ms": 20000,
  "thresholds": {
    "cpu": { "warning": 75.0, "critical": 90.0 },
    "memory": { "warning": 80.0, "critical": 90.0 },
    "disk": { "warning": 85.0, "critical": 95.0 }
  },
  "agents": [
    {
      "id": "0196f1d2-6c1e-7a3b-9f2e-4b8c1d0e5a77",
      "name": "web-01",
      "hostname": "ip-10-0-1-10",
      "os": "Ubuntu 24.04",
      "ip": "10.0.1.10",
      "tags": ["prod", "东京"],
      "gpu_names": ["NVIDIA L40S"],
      "status": "warning",
      "registered_ms": 1795800000000,
      "last_seen_ms": 1795939840000,
      "latest": {
        "timestamp_ms": 1795939840000,
        "cpu": 80.0, "memory": 40.0, "memory_used": 6871947673, "memory_total": 17179869184,
        "disk": 90.0, "disk_used": 1932735283200, "disk_total": 4000000000000,
        "gpu": 92.0, "load_average": [0.8, 0.7, 0.6],
        "rx_bps": 1048576, "tx_bps": 262144
      },
      "spark": { "cpu": [37.5, 38.1, null, 40.2], "gpu": [92.0, 91.0, null, 93.0] }
    }
  ]
}
```

| 字段 | 说明 |
|---|---|
| `now_ms` | server 当前时间，前端据此校正本地时钟偏差 |
| `agents` | 按 `name` 排序 |
| `latest` | server 重启后、收到第一次上报之前不存在 |
| `latest.memory` | 内存占用率 |
| `latest.disk` | **最满的那块物理硬盘**的占用率，状态判定与指标条都用它 |
| `latest.disk_used` / `disk_total` | 所有物理硬盘合计 |
| `latest.gpu` | 所有 GPU 的平均占用率，挂起的 GPU 计为 0 |
| `latest.rx_bps` / `tx_bps` | 物理网卡合计（不含 loopback 与虚拟接口） |
| `spark` | 最近 2 分钟的点（默认每 5 秒一个），最新的在末尾。两点间隔超过离线阈值时插入 `null` 表示断档。没有 GPU 的主机不含 `gpu` |

### GET `/stream`：SSE

| 事件 | 时机 | 内容 |
|---|---|---|
| `snapshot` | 连接建立时；连接落后太多时补发 | 与 `GET /agents` 相同 |
| `agent` | 主机注册、上报，或状态变化（server 每 2 秒检查一次是否转为离线） | 一个 `AgentSummary` |
| `removed` | 主机被删除，或超过保留期被清理 | `{"id": "..."}` |

- 前端收到 `agent` 事件后，按 `id` 替换卡片数据。打开的详情抽屉可以把 `latest` 作为新的点追加到图表上。
- 每 15 秒发一次心跳注释，防止中间代理断开空闲连接。"x 秒前"这类显示由前端用 `now_ms` 校正后的本地时钟自行刷新。
- server 优雅退出时会主动结束所有 SSE 连接，浏览器的 `EventSource` 会自动重连。

### GET `/wall`：压力墙

```json
{
  "start_ms": 1795854600000,
  "bucket_ms": 900000,
  "buckets": 96,
  "agents": [
    { "id": "0196f1d2-6c1e-7a3b-9f2e-4b8c1d0e5a77", "pressure": [null, 12, 15, …], "peak": [null, 30, 41, …], "offline_s": [0, 0, 120, …], "uptime": 99.86 }
  ]
}
```

- 每台主机一行，与 `/agents` 同序。第 i 格覆盖 `[start_ms + i × bucket_ms, start_ms + (i+1) × bucket_ms)`，最后一格包含"现在"。
- **压力**由 **CPU（35%）、内存（25%）、磁盘 I/O（20%）、网络（20%）** 四维按混合模型综合计算：`0.5 × 加权均值 + 0.5 × 单项最高值`（缺失维度按其余权重重归一化；GPU 跑满是常态，不计入）：
  - 磁盘 I/O 取物理硬盘中最高的 `busy_percent`（0–100%）。
  - 网络取物理非回环网卡中最高的 `max(rx_bps, tx_bps) / (speed_mbps × 125_000) × 100`；网卡未上报 `speed_mbps` 时回退服务端 `--net-speed-mbps`（环境变量 `MOTION_NET_SPEED_MBPS`，默认 `1000` Mbps；设为 `0` 表示忽略未知速率网卡）。
  - `pressure` 是每格的平均值，`peak` 是峰值，都是 0–100 的整数。
- `offline_s` 是每格的离线秒数，当前正在进行的离线也计入。
  - `pressure` 为 null 且 `offline_s` 为 0 表示"无记录"（主机接入之前）。
- `uptime` 是窗口内的在线率（%），只计算主机接入以来的时间。
- 结果缓存 15 秒；前端建议每分钟拉取一次，无需放进实时推送。
- server 停机期间所有主机都会被记为离线：server 无法区分"主机宕机"和"server 收不到上报"。

### GET `/agents/{id}`：主机详情

返回 `AgentSummary` 的全部字段（与 `/agents` 中的一项相同），另加：

| 字段 | 公开 | 说明 |
|---|---|---|
| `system` | ✓ | Hello 中的 `SystemInfo`：架构、CPU 型号与核数、总内存、开机时间（运行时长 = now − `boot_time_s`）。`kernel_version` 仅管理员可见 |
| `gpus` | ✓ | 最近一次上报中每块 GPU 的占用、显存、温度、功耗（摘要中的 `gpu_names` 仅含型号列表） |
| `disks` | ✓ | 最近一次上报中每块硬盘的型号、容量与已用空间（含虚拟盘，以 `is_virtual` 区分） |
| `agent_version` | 仅管理员 | agent 版本 |
| `ips` | 仅管理员 | agent 上报的全部网卡地址 |
| `remote_addr` | 仅管理员 | 最近一次连接（Hello 或 Report）的来源地址 |
| `report` | 仅管理员 | 最近一次完整上报 |

### GET `/agents/{id}/metrics?since_ms=&max_points=`

| 参数 | 默认 | 说明 |
|---|---|---|
| `since_ms` | 0 | 只返回该时刻及之后的点 |
| `max_points` | 600 | 1–5000；从第一个点到现在等分为不超过 `max_points` 个时间桶，桶内求平均，时间戳取桶内最后一个点 |

列式返回，各数组等长，可以直接用于图表：

```json
{
  "t": [1795939835000, 1795939840000], "cpu": [12.5, 80.0], "memory_used": [6871947673, 6871947673], "swap_used": [0, 0],
  "net_rx_bps": [100, 100], "net_tx_bps": [10, 10], "disk_read_bps": [0, 0], "disk_write_bps": [0, 0],
  "gpu": [null, null]
}
```

- 网络、磁盘 I/O 只汇总物理网卡和物理盘。内存占用率 = `memory_used` ÷ 摘要中的 `memory_total`。
- 某次上报缺少 `cpu` 或 `memory` 时，对应位置为 `null`。

### GET `/agents/{id}/processes`

```json
{ "timestamp_ms": 1795939840000, "processes": [ … ] }
```

默认不采集进程（`--process-interval-ms 0`），此时 `timestamp_ms` 为 `null`、`processes` 为空。前端可按 `ppid` 还原进程树。

### DELETE `/agents/{id}`

成功返回 204，并推送 SSE `removed` 事件。agent 若仍在运行，下次上报会收到 `unknown_agent` 并重新注册。

## 错误

所有错误的响应体统一为：

```json
{ "error": { "code": "unknown_agent", "message": "agent is not registered; send PUT /api/v1/agents/{id} first" } }
```

| HTTP | code | 含义 / 客户端处理 |
|---|---|---|
| 400 | `bad_request` | JSON 格式或字段错误 |
| 400 | `invalid_agent_id` | 路径中的 `{id}` 不符合规则（适用于所有 `/agents/{id}...` 接口） |
| 401 | `unauthorized` | 需要管理员身份，或 agent token 缺失/错误 |
| 404 | `unknown_agent` | 主机未注册；**agent 应重新 Hello** |
| 404 | `not_found` | 接口不存在 |
| 413 | `payload_too_large` | 请求体解压后超过 8 MiB |
| 500 | `internal` | 数据库查询失败 |
| 503 | `too_many_agents` | 达到 `--max-agents` 上限 |

## 存储与容量

**主机注册信息、历史指标与离线时段**持久化在 SQLite（`--db`，默认 `./motion.db`，WAL 模式），server 重启后保留。
卡片摘要、迷你图、最近一次完整上报和进程列表只保存在内存中，重启后在下一次上报时恢复。

| 数据 | 粒度 | 保留 | 参数 |
|---|---|---|---|
| 原始指标 | 每次上报一个点 | 48 小时 | `--raw-retention-hours` |
| 聚合指标 | 5 分钟均值与压力峰值 | 90 天 | `--rollup-retention-days` |
| 离线时段 | 每段一行 | 同聚合指标 | — |
| 主机 | — | 最后上报后 168 小时 | `--agent-retention-hours` |

- `/metrics` 与 `/wall` 会自动拼接两层数据：已聚合的部分读聚合表，其余读原始表。
- 写入在独立线程中每秒批量提交一次，请求处理不等待磁盘。因此查询看到的数据最多晚约 1 秒。
- 收到 SIGINT 或 SIGTERM 时，server 会先结束 SSE 连接、提交未落盘的写入，再退出。
- 写入队列积压到 10 万条时会丢弃新写入并告警，而不会阻塞上报。
- 磁盘占用：每个原始点约 40–60 字节；每台主机（5 秒一个点）每天约 1 MB。

## agent 行为（motion-agent）

```
motion-agent --server http://server:9800 --token <agent-token> --name web-01 --tags prod,东京
```

| 行为 | 说明 |
|---|---|
| agent id | 首次启动生成 UUIDv7。root 运行时保存在 `/var/lib/motion-agent/id`，否则在 `~/.local/state/motion-agent/id`；也可用 `--id` 或 `--id-file` 指定 |
| 名称与标签 | `--name`、`--tags`（逗号分隔），也可用环境变量 `MOTION_AGENT_NAME`、`MOTION_AGENT_TAGS` |
| 网卡地址 | 启动时读取，之后每 60 秒检查一次，变化时重新 Hello |
| 采集节奏 | 按 server 下发的间隔执行，按截止时间调度，不累积误差 |
| 断线 | 缓存最多 `--buffer` 条上报（默认 360，即 30 分钟），以 1 s 起、最长 30 s 的指数退避重试 |
| `unknown_agent` | 自动重新 Hello 后重发 |
| 其他 4xx | 丢弃该条上报（重试无意义） |
| 资源占用 | 单线程，常驻内存约 5 MB；Linux 上设置 50 ms timer slack，便于内核合并唤醒 |
