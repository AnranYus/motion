#!/bin/sh
# 在本机安装 motion-server 与 motion-agent（systemd）。需要 root。
#
#   ./deploy/install.sh                 # server + agent
#   ./deploy/install.sh agent URL TOKEN # 只装 agent，上报到已有的 server
#
# 环境变量：MOTION_LISTEN（server 监听地址，默认 0.0.0.0:9800）、
#           MOTION_AGENT_NAME、MOTION_AGENT_TAGS（agent 显示名称与标签）。
set -eu
cd "$(dirname "$0")/.."
MODE=${1:-all}

[ "$(id -u)" = 0 ] || { echo "需要 root 运行" >&2; exit 1; }

case $MODE in
  all) cargo build --release -p motion-server -p motion-agent ;;
  agent) cargo build --release -p motion-agent ;;
  *) echo "用法: $0 [all | agent URL TOKEN]" >&2; exit 2 ;;
esac

install -d -m 755 /etc/motion

if [ "$MODE" = all ]; then
  install -m 755 target/release/motion-server /usr/local/bin/
  if [ ! -f /etc/motion/server.env ]; then
    TOKEN=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
    umask 077
    cat > /etc/motion/server.env <<CONF
MOTION_LISTEN=${MOTION_LISTEN:-0.0.0.0:9800}
MOTION_AGENT_TOKEN=$TOKEN
MOTION_DB=/var/lib/motion/motion.db
CONF
  fi
  SERVER=http://127.0.0.1:$(sed -n 's/^MOTION_LISTEN=.*:\([0-9]*\)$/\1/p' /etc/motion/server.env)
  TOKEN=$(sed -n 's/^MOTION_AGENT_TOKEN=//p' /etc/motion/server.env)
  install -m 644 deploy/motion-server.service /etc/systemd/system/
else
  SERVER=${2:?缺少 server 地址}
  TOKEN=${3:?缺少 agent token}
fi

install -m 755 target/release/motion-agent /usr/local/bin/
if [ ! -f /etc/motion/agent.env ]; then
  umask 077
  {
    echo "MOTION_SERVER=$SERVER"
    echo "MOTION_AGENT_TOKEN=$TOKEN"
    [ -n "${MOTION_AGENT_NAME:-}" ] && echo "MOTION_AGENT_NAME=$MOTION_AGENT_NAME"
    [ -n "${MOTION_AGENT_TAGS:-}" ] && echo "MOTION_AGENT_TAGS=$MOTION_AGENT_TAGS"
  } > /etc/motion/agent.env
fi
install -m 644 deploy/motion-agent.service /etc/systemd/system/

systemctl daemon-reload
[ "$MODE" = all ] && systemctl enable --now motion-server
systemctl enable --now motion-agent
# 已在运行时重启，加载新的二进制
[ "$MODE" = all ] && systemctl restart motion-server
systemctl restart motion-agent
systemctl --no-pager --lines=0 status motion-server motion-agent 2>/dev/null || true
