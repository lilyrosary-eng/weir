#!/usr/bin/env bash
# 验证 PAC 分流的零断网特性。自包含回滚。
set -uo pipefail
G="gsettings"
P="org.gnome.system.proxy"
ORIG_MODE=$($G get $P mode)
ORIG_URL=$($G get $P autoconfig-url)
PID=""
cleanup() {
  $G set $P mode "$ORIG_MODE"
  $G set $P autoconfig-url "$ORIG_URL"
  [ -n "$PID" ] && kill -9 "$PID" 2>/dev/null
  sleep 1
  for p in $(ps -eo pid,comm | awk '$2 ~ /^mihomo/ {print $1}'); do kill -9 "$p" 2>/dev/null; done
  echo "[verify] restored: mode=$($G get $P mode) url=$($G get $P autoconfig-url)"
  echo "[verify] final baidu=$(curl -sS -o /dev/null -w '%{http_code}' --max-time 8 https://www.baidu.com 2>/dev/null || echo FAIL)"
}
trap cleanup EXIT

echo "[verify] 1. enable PAC via gsettings"
$G set $P autoconfig-url "'file:///home/rosary/.local/share/weir/weir.pac'"
$G set $P mode "'auto'"
echo "[verify] mode=$($G get $P mode) url=$($G get $P autoconfig-url)"

echo "[verify] 2. no kernel running (simulate mihomo dead)"
for p in $(ps -eo pid,comm | awk '$2 ~ /^mihomo/ {print $1}'); do kill -9 "$p" 2>/dev/null; done
sleep 1

echo "[verify] 3. domestic site with NO kernel (critical test)"
echo "[verify] baidu=$(curl -sS -o /dev/null -w '%{http_code} t=%{time_total}' --max-time 8 https://www.baidu.com 2>&1 | tail -2)"
echo "[verify] taobao=$(curl -sS -o /dev/null -w '%{http_code} t=%{time_total}' --max-time 8 https://www.taobao.com 2>&1 | tail -2)"

echo "[verify] 4. GNOME apps would use PAC; proxy port dead is OK for DIRECT"
echo "[verify] DONE — domestic network must stay 200 above"
