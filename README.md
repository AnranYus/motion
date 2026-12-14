# motion

低开销的跨平台服务器资源监控套件，包含原生系统采集库、轻量单线程探针、带 SQLite 持久化的聚合服务端与零依赖内嵌 Web 看板。

## Workspace 结构

| Crate | 职责 |
|---|---|
| [`crates/motion`](crates/motion) | 系统资源监控核心库。双缓冲差分计算、稳态零堆分配、静态分发平台 `Device`（当前已实现 Linux + 可插拔 NVML / DRM GPU），附带 CSR 进程树。 |
| [`crates/motion-proto`](crates/motion-proto) | agent 与 server 共用的 API v1 线协议（`ingest` / `metrics` / `query` / `error`）、主机级指标汇总口径与公开字段脱敏规则。 |
| [`crates/motion-agent`](crates/motion-agent) | 单线程采集端。无异步运行时、连接复用、gzip 压缩上报、断线环形缓冲与指数退避重试，Linux 下启用 timer slack 降低唤醒频率。 |
| [`crates/motion-server`](crates/motion-server) | 监控服务端。提供 `/api/v1/*` HTTP/SSE 接口、SQLite WAL 异步批量持久化与 5 分钟历史聚合、OIDC 管理员登录，并内嵌静态 Web 看板（`web/dist`）。 |

完整 HTTP / SSE 协议规范见 [`docs/api.md`](docs/api.md)。

## 快速开始

### 本地运行

```bash
# 1. 启动服务端（默认监听 127.0.0.1:9800，数据库 ./motion.db）
cargo run -p motion-server -- \
  --agent-token dev-agent-token \
  --admin-token dev-admin-token

# 2. 另开终端启动探针
cargo run -p motion-agent -- \
  --server http://127.0.0.1:9800 \
  --token dev-agent-token \
  --name local-dev --tags dev
```

打开 `http://127.0.0.1:9800` 即可查看实时状态、24 小时压力墙与历史曲线。

### 本地体验采集核心库

```bash
cargo run --release -p motion --example top
cargo run --release -p motion --example bench
```

### 管理员登录（OIDC）

浏览器访问默认只看到公开脱敏数据；通过 OIDC 登录（Google、Microsoft、GitLab、Keycloak、Authentik 等）可查看 IP、内核版本、原始上报并执行删除主机等管理操作：

```bash
motion-server \
  --oidc-issuer https://accounts.google.com \
  --oidc-client-id <client-id> \
  --oidc-client-secret <client-secret> \
  --public-url https://monitor.example.com \
  --admin-email alice@example.com
```

### systemd 部署

```bash
sudo ./deploy/install.sh                        # 本机安装 server + agent
sudo ./deploy/install.sh agent URL AGENT_TOKEN  # 仅安装 agent 上报到远程 server
```

## 开发与验证

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
