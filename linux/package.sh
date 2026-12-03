#!/usr/bin/env bash
# weir deb 包管理：卸载 / 安装升级 / 刷新应用信息缓存。
#
# 用法：
#   bash linux/package.sh remove    # 卸载 weir（会提示 sudo 密码）
#   bash linux/package.sh install   # 安装/升级到 target/ 下的 deb
#   bash linux/package.sh refresh   # 刷新 GNOME Software 应用信息缓存
#   bash linux/package.sh all       # 卸载 → 安装 → 刷新（重装并让信息立刻正确）
#
# 说明：GNOME Software 对"从本地 deb 安装"的应用，下载大小显示 0 B 是正常的
# （它没有远端仓库的下载源）。包真正占用的空间看 Installed-Size 字段。

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEB="$SCRIPT_DIR/../target/weir_0.1.0_amd64.deb"

usage() {
  echo "用法: bash linux/package.sh {remove|install|refresh|all}"
  exit 1
}

do_remove() {
  echo "==> 卸载 weir"
  sudo apt remove -y weir
  echo "==> 已卸载（配置保留；如需连配置一起删：sudo apt purge -y weir）"
}

do_install() {
  [ -f "$DEB" ] || { echo "找不到 deb：$DEB（先 cargo build --release 并重打包）" >&2; exit 1; }
  echo "==> 安装/升级：$DEB"
  sudo apt install -y "$DEB"
  echo "==> 已安装"
}

do_refresh() {
  echo "==> 刷新应用信息缓存"
  if command -v appstreamcli >/dev/null 2>&1; then
    sudo appstreamcli refresh-cache --force || true
  fi
  if command -v update-desktop-database >/dev/null 2>&1; then
    sudo update-desktop-database /usr/share/applications >/dev/null 2>&1 || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    sudo gtk-update-icon-cache -q -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || true
  fi
  # 软件中心持有旧缓存，重启它才会重读
  pkill -f gnome-software 2>/dev/null || true
  echo "==> 已刷新。若 GNOME Software 还开着，关掉重开即可。"
}

case "${1:-}" in
  remove)  do_remove ;;
  install) do_install ;;
  refresh) do_refresh ;;
  all)     do_remove; do_install; do_refresh ;;
  *)       usage ;;
esac
