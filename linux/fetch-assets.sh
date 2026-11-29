#!/usr/bin/env bash
# weir 资源准备脚本 —— 只下载 MIT 许可的 mihomo 内核。
#
# 许可边界（重要）：
#   - mihomo (MetaCubeX/mihomo): MIT，可自由分发 —— 本脚本自动下载
#   - clash-rules (Loyalsoldier): GPL-3.0 —— 不自动下载、不入库、不打包；
#     如需要，用户自行从官方源获取并接受其许可
#   - geoip.dat / geosite.dat: 来源许可不明 —— 同样由用户自行获取
# weir 自身是 MIT；本脚本不会让 GPL 数据进入 weir 仓库或 release。
#
# 用法：bash linux/fetch-assets.sh [版本号]
# 默认版本：v1.19.34

set -euo pipefail
VERSION="${1:-v1.19.34}"
DIR="$HOME/.local/share/weir"
EXE="$DIR/mihomo"
MIRROR="${WEIR_MIRROR:-https://gh-proxy.com/https://github.com}"
OFFICIAL="https://github.com/MetaCubeX/mihomo/releases/download/$VERSION/mihomo-linux-amd64-compatible-$VERSION.gz"

log() { printf '[weir-assets] %s\n' "$*"; }
die() { printf '[weir-assets][ERROR] %s\n' "$*" >&2; exit 1; }

mkdir -p "$DIR"

if [ -x "$EXE" ]; then
  log "mihomo 已存在：$("$EXE" -v 2>&1 | head -1)"
  log "如需更新，先删除 $EXE 再重跑"
  exit 0
fi

log "下载 mihomo $VERSION (MIT 许可)..."
URL="$MIRROR/MetaCubeX/mihomo/releases/download/$VERSION/mihomo-linux-amd64-compatible-$VERSION.gz"
TMP=$(mktemp)
if ! curl -fsSL --max-time 300 "$URL" -o "$TMP"; then
  log "镜像失败，尝试官方源..."
  if ! curl -fsSL --max-time 300 "$OFFICIAL" -o "$TMP"; then
    rm -f "$TMP"
    die "下载失败，请检查网络或手动下载：$OFFICIAL"
  fi
fi
gzip -t "$TMP" || { rm -f "$TMP"; die "下载文件不是有效 gzip"; }
gzip -dc "$TMP" > "$EXE"
chmod +x "$EXE"
rm -f "$TMP"
log "就绪：$EXE"
"$EXE" -v 2>&1 | head -1

log ""
log "===== 规则与地理库（可选，许可见下）====="
log "weir 的分流 PAC 由 rules/*.txt 生成；mihomo 的 GEOSITE/GEOIP 规则需要数据文件。"
log "这些第三方数据不是 MIT："
log "  - Loyalsoldier/clash-rules: GPL-3.0"
log "  - geoip.dat / geosite.dat: 来源许可不一，请自行确认"
log "如需使用，请自行从官方仓库获取，放入 $DIR/rules/ 与 $DIR/，"
log "再运行 bash linux/install.sh 重新生成 PAC。weir 仓库与 release 不含这些文件。"
