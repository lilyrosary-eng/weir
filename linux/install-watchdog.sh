#!/usr/bin/env bash
# 安装 Linux 侧 watchdog 到当前用户 crontab（每分钟一次，不需要 root）。
# 幂等：重复执行不会重复添加；只追加自己的行，不动别人的条目。

set -euo pipefail
BIN="$HOME/.local/share/weir/weir-bin"
LINE="* * * * * $BIN --watchdog >/dev/null 2>&1"
MARK="# weir-watchdog"

[ -x "$BIN" ] || { echo "[weir-watchdog] missing binary: $BIN" >&2; exit 1; }

current="$(crontab -l 2>/dev/null || true)"
if grep -Fq "$MARK" <<<"$current"; then
  echo "[weir-watchdog] already installed"
  exit 0
fi

{
  printf '%s\n' "$current"
  printf '%s\n' "$MARK"
  printf '%s\n' "$LINE"
} | grep -v '^$' | crontab -
echo "[weir-watchdog] installed: $LINE"
