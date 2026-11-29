#!/usr/bin/env python3
"""从 Loyalsoldier 规则快照生成 weir 的 Linux PAC 文件。

设计原则（与 weir 一致）：默认 DIRECT，只有明确在 gfw/proxy 列表里的域名走 PROXY。
这样 mihomo 挂掉时国内域名仍然直连，绝不会全网黑洞。

性能：用哈希对象做 O(1) 查找，逐级检查父域（www.google.com → google.com → com），
避免对 27000+ 条规则做线性扫描。

用法: python3 linux/gen-pac.py
"""
from pathlib import Path

DST_DIR = Path.home() / ".local/share/weir"
RULES = DST_DIR / "rules"
OUT = DST_DIR / "weir.pac"
OUT_GLOBAL = DST_DIR / "weir-global.pac"
PROXY = "PROXY 127.0.0.1:7890; DIRECT"


def load(name: str) -> tuple[set[str], set[str]]:
    """返回 (精确域名, 通配父域)。`+.x` 表示 x 及其所有子域。"""
    exact, wildcard = set(), set()
    for line in (RULES / name).read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if not s or s.startswith("payload:") or s.startswith("#"):
            continue
        if s.startswith("- "):
            s = s[2:].strip()
        s = s.strip("'\"").rstrip(",")
        is_wild = s.startswith("+.")
        if is_wild:
            s = s[2:]
        elif s.startswith("."):
            s = s[1:]
            is_wild = True  # `.example.com` 也是子域通配
        if s and "." in s and "*" not in s:
            (wildcard if is_wild else exact).add(s.lower())
    return exact, wildcard


gfw_e, gfw_w = load("gfw.txt")
proxy_e, proxy_w = load("proxy.txt")
exact = sorted(gfw_e | proxy_e)
wildcard = sorted(gfw_w | proxy_w)

exact_js = "\n".join(f'"{d}":1,' for d in exact)
wild_js = "\n".join(f'"{d}":1,' for d in wildcard)

pac = f"""// weir PAC — 默认 DIRECT，只有 gfw/proxy 规则里的域名走 {PROXY}
// 由 linux/gen-pac.py 生成，规则源：Loyalsoldier/clash-rules 本地快照
// 查找：精确表 O(1)；逐级父域检查通配表，最多几步
var EXACT = {{
{exact_js}
}};
var WILD = {{
{wild_js}
}};
var PROXY = "{PROXY}";

function FindProxyForURL(url, host) {{
  host = host.toLowerCase();
  if (host === "localhost" || host === "127.0.0.1" || host.endsWith(".local")) return "DIRECT";
  if (/^(10|192\\.168|172\\.(1[6-9]|2\\d|3[01]))\\./.test(host)) return "DIRECT";
  if (EXACT[host]) return PROXY;
  // 逐级向上查通配父域，包含 host 自身：
  // www.github.com → www.github.com → github.com → com
  var cur = host;
  while (true) {{
    if (WILD[cur]) return PROXY;
    var p = cur.indexOf('.');
    if (p < 0) break;
    cur = cur.substring(p + 1);
  }}
  return "DIRECT";
}}
"""
OUT.write_text(pac, encoding="utf-8")
print(f"generated {OUT} ({len(pac)//1024} KB, {len(exact)} exact + {len(wildcard)} wildcard)")

# 全局隧道版：除本地/私网外全部走代理，对应 Windows 侧 mode=global
global_pac = f"""// weir PAC (global) — 所有非本地流量走 {PROXY}
// 对应 Windows 的「全局隧道」模式
function FindProxyForURL(url, host) {{
  host = host.toLowerCase();
  if (host === "localhost" || host === "127.0.0.1" || host.endsWith(".local")) return "DIRECT";
  if (/^(10|192\\.168|172\\.(1[6-9]|2\\d|3[01]))\\./.test(host)) return "DIRECT";
  return "{PROXY}";
}}
"""
OUT_GLOBAL.write_text(global_pac, encoding="utf-8")
print(f"generated {OUT_GLOBAL} ({len(global_pac)} bytes)")
