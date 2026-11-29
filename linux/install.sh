#!/usr/bin/env bash
# weir Linux 安装脚本 —— PAC 分流方案，完全不需要 root / sudo。
#
# 设计：GNOME 系统代理用 PAC 文件分流，国内域名 DIRECT、国外域名 PROXY。
# mihomo 只提供 127.0.0.1:7890 混合端口，不碰内核网络栈、不需要 CAP_NET_ADMIN。
# 即使 mihomo 挂了，PAC 默认 DIRECT，国内上网完全不受影响。
#
# 用法：bash linux/install.sh
# 幂等：重复执行安全。

set -euo pipefail

DIR="$HOME/.local/share/weir"
EXE="$DIR/mihomo"
PAC="$DIR/weir.pac"

log() { printf '[weir-install] %s\n' "$*"; }
die() { printf '[weir-install][ERROR] %s\n' "$*" >&2; exit 1; }

[ -f "$EXE" ] || die "内核不存在：$EXE（请先按 README 下载）"
[ -x "$EXE" ] || die "内核不可执行：$EXE"
[ -d "$DIR/rules" ] || die "规则目录不存在：$DIR/rules"

# 生成 PAC（需要 python3；规则更新后重跑本脚本即可）
PYTHON=""
for c in python3 /home/rosary/.workbuddy/binaries/python/versions/3.13.12/bin/python3; do
  if command -v "$c" >/dev/null 2>&1 || [ -x "$c" ]; then PYTHON="$c"; break; fi
done
[ -n "$PYTHON" ] || die "找不到 python3，无法生成 PAC"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
"$PYTHON" "$SCRIPT_DIR/gen-pac.py" || die "生成 PAC 失败"
[ -s "$PAC" ] || die "PAC 文件为空：$PAC"

log "PAC 就绪：$PAC"
log "完成。GUI 里点「接管流量」即启用 GNOME PAC 代理；不需要任何密码。"
log "注意：PAC 默认 DIRECT，mihomo 挂掉时国内照常上网。"

# 校验 WARP 端点必须是 IP（域名会造成 DNS 死锁，详见 README）
for c in "$DIR/config.yaml" "$DIR/config-plain.yaml"; do
  [ -f "$c" ] || continue
  if grep -q 'server: engage.cloudflareclient.com' "$c"; then
    log "警告：$c 的 WARP server 是域名，会造成 DNS 死锁；改为 IP"
    sed -i 's/server: engage\.cloudflareclient\.com/server: 162.159.192.7/' "$c"
  fi
done
