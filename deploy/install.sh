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

[ "$(id -u)" = 0 ] || { echo "需要 root 运行" >&2; exit 1; }

case "$MODE" in
  all|agent) ;;
  *) echo "用法: $0 [all | agent URL TOKEN]" >&2; exit 2 ;;
esac

if [ -x ./motion-agent ] && { [ "$MODE" = agent ] || [ -x ./motion-server ]; }; then
  BIN_DIR=.
else
  case "$MODE" in
    all) cargo build --release -p motion-server -p motion-agent ;;
    agent) cargo build --release -p motion-agent ;;
  esac
  BIN_DIR=target/release
fi

install -d -m 755 /etc/motion

if [ "$MODE" = all ]; then
  install -m 755 "$BIN_DIR/motion-server" /usr/local/bin/
  if [ ! -f /etc/motion/server.env ]; then
    TOKEN=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
    (
      umask 077
      cat > /etc/motion/server.env <<CONF
MOTION_LISTEN=${MOTION_LISTEN:-0.0.0.0:9800}
MOTION_AGENT_TOKEN=$TOKEN
MOTION_DB=/var/lib/motion/motion.db
CONF
    )
  fi
  SERVER="http://127.0.0.1:$(sed -n 's/^MOTION_LISTEN=.*:\([0-9]*\)$/\1/p' /etc/motion/server.env)"
  TOKEN=$(sed -n 's/^MOTION_AGENT_TOKEN=//p' /etc/motion/server.env)
  install -m 644 deploy/motion-server.service /etc/systemd/system/
else
  SERVER=${2:?缺少 server 地址}
  TOKEN=${3:?缺少 agent token}
fi

install -m 755 "$BIN_DIR/motion-agent" /usr/local/bin/
if [ ! -f /etc/motion/agent.env ]; then
  (
    umask 077
    {
      echo "MOTION_SERVER=$SERVER"
      echo "MOTION_AGENT_TOKEN=$TOKEN"
      if [ -n "${MOTION_AGENT_NAME:-}" ]; then echo "MOTION_AGENT_NAME=$MOTION_AGENT_NAME"; fi
      if [ -n "${MOTION_AGENT_TAGS:-}" ]; then echo "MOTION_AGENT_TAGS=$MOTION_AGENT_TAGS"; fi
    } > /etc/motion/agent.env
  )
fi
install -m 644 deploy/motion-agent.service /etc/systemd/system/

systemctl daemon-reload
if [ "$MODE" = all ]; then
  systemctl enable --now motion-server
fi
systemctl enable --now motion-agent
# 已在运行时重启，加载新的二进制
if [ "$MODE" = all ]; then
  systemctl restart motion-server
fi
systemctl restart motion-agent
systemctl --no-pager --lines=0 status motion-server motion-agent 2>/dev/null || true
