#!/bin/sh
# 在本机安装 motion-server 与 motion-agent（systemd）。需要 root。
#
#   ./deploy/install.sh                 # server + agent
#   ./deploy/install.sh agent URL TOKEN # 只装 agent，上报到已有的 server
#
# 在 Release 压缩包目录中运行会直接使用预编译二进制；在源码目录中运行会自动调用 cargo 编译。
# 环境变量：MOTION_LISTEN（server 监听地址，默认 0.0.0.0:9800）、
#           MOTION_AGENT_NAME、MOTION_AGENT_TAGS（agent 显示名称与标签）。
set -eu
cd "$(dirname "$0")/.."
MODE=${1:-all}

[ "$(id -u)" = 0 ] || { printf '需要 root 运行\n' >&2; exit 1; }

case "$MODE" in
  all|agent) ;;
  *) printf '用法: %s [all | agent URL TOKEN]\n' "$0" >&2; exit 2 ;;
esac

# 从 .env 文件读取指定键，剥去首尾空白与成对单/双引号。
read_env() {
  awk -v k="$1" '
    $0 ~ "^[[:space:]]*" k "=" {
      sub("^[[:space:]]*" k "=", "")
      sub(/[[:space:]]*$/, "")
      if (length($0) >= 2 &&
          ((substr($0, 1, 1) == "\"" && substr($0, length($0), 1) == "\"") ||
           (substr($0, 1, 1) == "\047" && substr($0, length($0), 1) == "\047"))) {
        $0 = substr($0, 2, length($0) - 2)
      }
      val = $0
    }
    END { print val }
  ' "$2"
}

listen_to_url() {
  listen=${1:-127.0.0.1:9800}
  case "$listen" in
    *:*) ;;
    *)
      printf '无法解析 MOTION_LISTEN 地址：%s\n' "$listen" >&2
      exit 1
      ;;
  esac
  port=${listen##*:}
  host=${listen%:*}
  case "$port" in
    ''|*[!0-9]*)
      printf '无法解析 MOTION_LISTEN 端口：%s\n' "$listen" >&2
      exit 1
      ;;
  esac
  case "$host" in
    ''|'0.0.0.0'|'*') host='127.0.0.1' ;;
    '[::]'|'::') host='[::1]' ;;
  esac
  printf 'http://%s:%s\n' "$host" "$port"
}

if [ -x ./motion-agent ] && { [ "$MODE" = agent ] || [ -x ./motion-server ]; }; then
  BIN_DIR=.
else
  # 通过 sudo 运行时切回原用户编译，避免 root 找不到 cargo 或产生 root 属主的 target/。
  if [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != root ]; then
    if [ "$MODE" = all ]; then
      # $HOME 与 $PATH 须在目标用户的子 shell 中展开。
      # shellcheck disable=SC2016
      su -s /bin/sh "$SUDO_USER" -c 'PATH="$HOME/.cargo/bin:$PATH" cargo build --release -p motion-server -p motion-agent'
    else
      # shellcheck disable=SC2016
      su -s /bin/sh "$SUDO_USER" -c 'PATH="$HOME/.cargo/bin:$PATH" cargo build --release -p motion-agent'
    fi
  elif [ "$MODE" = all ]; then
    PATH="$HOME/.cargo/bin:$PATH" cargo build --release -p motion-server -p motion-agent
  else
    PATH="$HOME/.cargo/bin:$PATH" cargo build --release -p motion-agent
  fi
  BIN_DIR=target/release
fi

install -d -m 755 /etc/motion

if [ "$MODE" = all ]; then
  install -m 755 "$BIN_DIR/motion-server" /usr/local/bin/
  if [ ! -f /etc/motion/server.env ]; then
    TOKEN=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
    (
      umask 077
      {
        printf 'MOTION_LISTEN=%s\n' "${MOTION_LISTEN:-0.0.0.0:9800}"
        printf 'MOTION_AGENT_TOKEN=%s\n' "$TOKEN"
        printf 'MOTION_DB=/var/lib/motion/motion.db\n'
      } > /etc/motion/server.env
    )
  fi
  LISTEN=$(read_env MOTION_LISTEN /etc/motion/server.env)
  SERVER=$(listen_to_url "$LISTEN")
  TOKEN=$(read_env MOTION_AGENT_TOKEN /etc/motion/server.env)
  install -m 644 deploy/motion-server.service /etc/systemd/system/
else
  SERVER=${2:?缺少 server 地址}
  TOKEN=${3:?缺少 agent token}
fi

install -m 755 "$BIN_DIR/motion-agent" /usr/local/bin/
if [ -f /etc/motion/agent.env ]; then
  if [ "$MODE" = agent ]; then
    printf '提示：/etc/motion/agent.env 已存在，保留现有配置（如需更换 server 或 token 请编辑该文件并重启 motion-agent）。\n' >&2
  fi
else
  (
    umask 077
    {
      printf 'MOTION_SERVER=%s\n' "$SERVER"
      printf 'MOTION_AGENT_TOKEN=%s\n' "$TOKEN"
      if [ -n "${MOTION_AGENT_NAME:-}" ]; then printf 'MOTION_AGENT_NAME=%s\n' "$MOTION_AGENT_NAME"; fi
      if [ -n "${MOTION_AGENT_TAGS:-}" ]; then printf 'MOTION_AGENT_TAGS=%s\n' "$MOTION_AGENT_TAGS"; fi
    } > /etc/motion/agent.env
  )
fi
install -m 644 deploy/motion-agent.service /etc/systemd/system/

systemctl daemon-reload
if [ "$MODE" = all ]; then
  systemctl enable motion-server motion-agent
  systemctl restart motion-server motion-agent
  systemctl --no-pager --lines=0 status motion-server motion-agent 2>/dev/null || true
else
  systemctl enable motion-agent
  systemctl restart motion-agent
  systemctl --no-pager --lines=0 status motion-agent 2>/dev/null || true
fi
