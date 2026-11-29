# weir（堰）

Windows / Linux 双平台分流代理控制台。一个 egui/eframe 前端 + mihomo 内核：**国内直连、海外走 WARP、豆包与飞书不进隧道**。

Windows 用系统代理（HKCU WinINET）；Linux 用 GNOME 系统代理 + PAC 文件分流（国内 DIRECT、国外 PROXY）。两端代码通过 `#[cfg]` 隔离，Windows 代码路径保持原样。

## 为什么要它

Cloudflare WARP 客户端是全局接管：所有流量（包括豆包的长连接和 DNS）都被塞进隧道，结果就是国内站点绕远、聊天客户端掉线。weir 换成另一条路：

- 用 `wgcf` 注册独立的 WARP 账号，mihomo 自己直连 `engage.cloudflareclient.com:2408` 建 WireGuard 隧道
- WARP 客户端全程保持 Disconnected，不需要它常驻
- 规则命中国内就直连，只有明确该出墙的才进隧道

## 分流规则

规则不是手写的，是 [Loyalsoldier/clash-rules](https://github.com/Loyalsoldier/clash-rules) 的本地快照（每日构建），按下面的顺序判定：

| 顺序 | 规则 | 去向 |
|---|---|---|
| 1 | 豆包 / 字节 / 飞书域名白名单 | DIRECT |
| 2 | `RULE-SET,direct`（110251 条国内直连域名） | DIRECT |
| 3 | `GEOSITE,cn` + `GEOIP,CN` | DIRECT |
| 4 | `RULE-SET,gfw`（4482 条被墙域名） | PROXY |
| 5 | `RULE-SET,proxy`（27289 条开发向资源） | PROXY |
| 6 | `MATCH` | **DIRECT** |

关键点是第 6 条：**兜底是直连**。宁可某个海外站上不去，也不把未知流量塞进 3.2 Mbps 的免费隧道——那正是国内变慢的根源。

## 结构

```
weir/                    本仓库（自包含，双平台共用源码）
  Cargo.toml / Cargo.lock
  src/main.rs            共享 UI/逻辑
  src/linux.rs           Linux 平台实现（cfg 隔离）
  linux/                 Linux 安装/兜底/资源脚本
  watchdog/              Windows 独立兜底脚本
```

运行时数据不入库：Windows 在 `D:\tools\proxy`，Linux 在 `~/.local/share/weir/`。
前端通过本机 HTTP 控制内核（`127.0.0.1:9090`），不直接碰内核进程之外的东西。

**许可边界**：weir 自身 MIT。mihomo (MIT) 由 `linux/fetch-assets.sh` 从官方源下载；
clash-rules (GPL-3.0) 与 geoip/geosite 数据库不由本仓库分发，用户自行获取并接受其许可。

## 功能

- 托盘图标三态：灰（内核离线）/ 黄（内核在线但未接管）/ 绿（已接管）
- 托盘右键菜单含「紧急恢复网络（撤代理/内核）」：一键兜底，网络异常时不必找终端
- 左键点托盘切面板；右键菜单 8 项：显示面板 / 接管或停止接管 / 规则分流 / 全局隧道 / WARP 测速 / 重启内核 / 开机自启 / 退出 weir
- 面板主控：一个「接管流量 / 停止接管」按钮，等价于开/关系统代理
- 模式二选一：**规则分流**（国内直连网络，被墙的走 WARP）/ **全局隧道**（所有流量都走 WARP）
- 开机自启开关（面板复选框 + 托盘勾选项）：关掉时写标记文件并删除 HKCU Run 值，开机不会再起
- 后台每 30 秒经 mihomo API 真打一次隧道，面板显示 WARP 延迟；隧道静默死掉时显示「通道异常」
- 附带手动测速、重启内核、打开配置与日志
- 关窗即隐藏到托盘并回收工作集，不退出
- 单实例保护：第二个 weir 检测到互斥体后自己退出，不会出现两个托盘图标互相 kill 内核
- 代理状态四层兜底：启动清理 / 运行期看门狗 / 退出清理 / 独立 watchdog
- 接管前保存原代理配置快照，关闭、退出或异常恢复后还原
- 内核启动/重启全在后台线程，UI 零等待；状态探针自适应间隔（刚变化时 0.8 秒一轮，稳定后 3 秒一轮）
- 所有子进程都不弹黑框：mihomo 与 taskkill 用 `CREATE_NO_WINDOW`；watchdog 不再跑 PowerShell，改成 `weir.exe --watchdog`（同是无控制台子系统）
- 全部输出写 `D:\weir\weir.log`，没有控制台也不会丢日志

「接管」和「模式」是两件事：不接管时流量根本不经过 weir，模式设置只影响接管之后的走向。

## 代理兜底：为什么不会把网络掐断

旧版的问题不是"不开 weir 就断网"这么笼统，而是：系统代理是注册表里的**持久全局设置**，weir 一旦被强杀、崩溃或在会话结束前退出，代理仍然开着，但 `127.0.0.1:7890` 后面已经没有监听者。所有走 WinINET 的程序（浏览器、.NET、多数安装器）都会收到"目标计算机积极拒绝"，表现就是断网。进程内清理在这种场景根本来不及跑。

现在是四层，前三层在 weir 进程内，第四层独立于 weir：

| 层 | 触发 | 动作 | 前提 |
|---|---|---|---|
| 启动清理 | weir 启动 | `ProxyEnable=1` 且代理地址是 weir 的、7890 无监听 → 立即还原 | weir 被启动 |
| 运行期看门狗 | 每秒状态刷新 | 内核丢失且代理是 weir 的 → 立即还原 | weir 正在运行 |
| 退出清理 | 正常退出（`Drop`） | 还原代理配置 + 停掉 mihomo | 走到正常退出路径 |
| 独立 watchdog | 登录一次 + 每分钟 | 不依赖 weir，检查同样的残留条件并还原 | 计划任务 / HKCU Run |

watchdog 现在是 weir 自己的子命令 `D:\weir\bin\weir.exe --watchdog`：同一个无控制台子系统的进程，不弹任何黑框。它**只处理 `ProxyServer` 等于 `127.0.0.1:7890` 的情况**，绝不动用户自己的代理；用和主程序同一个单实例互斥体判断 weir 是否还活着，活着就直接跳过。接管前的原配置存在 `D:\tools\proxy\weir-proxy-snapshot.json`，还原成功后自动删除。

- 关闭开机自启：面板复选框或托盘勾选项即可（等价于写 `D:\tools\proxy\weir-no-autostart` 并删除 HKCU Run 的 `weir`）。watchdog 仍然工作。
- 关闭 watchdog（**不建议**）：删掉计划任务 `weir-proxy-watchdog` 与 HKCU Run 的 `weir-watchdog-onlogon`。

两层独立兜底都关掉后，异常退出残留的代理不会再自动恢复——这是 Windows 持久代理设置的固有约束，不能再靠 weir 进程内的代码消除。

为什么不再用 PowerShell：默认终端是 Windows Terminal 时 `-WindowStyle Hidden` 挡不住，每次触发都会闪一个黑框。改成 `weir.exe --watchdog` 后彻底没有控制台窗口。实测崩溃演练：接管（ProxyEnable=1）→ 同时强杀 weir 与内核 → 7890 无监听、baidu 报拒绝连接 → 执行一次 `weir.exe --watchdog` → ProxyEnable 归 0、baidu 恢复 200。

## 异步化：为什么界面不再卡

旧版有三处同步等待，全在 UI 线程：启动最多 9 秒、点接管最多 7.5 秒、点重启内核最多 8.1 秒。表现就是点完没反应、窗口转圈。

现在这些等待全部移到后台线程（`run_kernel_job`），UI 只通过 channel 收结果。实测：启动到窗口可见 **94 ms**（内核在后台 250–500 ms 就绪），内核任务进行中重绘间隔降到 200 ms，结果落地后恢复 1 秒兜底间隔。

还有一处更隐蔽的阻塞：状态刷新原先由 UI 线程每秒自己做三次网络探测（`kernel_online` 两次 TCP + `api_mode` 一次 HTTP，最坏 1.5 秒）。内核重启的空窗期正好命中这个路径，表现就是每秒顿一下。现在改由独立探针线程承担，UI 只读内存里的快照，探测结果变化时才 `request_repaint`。

一个异步引入的竞态已处理：重启内核期间 UI 看门狗可能抢先把代理关掉并消费快照；现在后台任务在重启前先关自己的代理（只改开关、不动快照），起来后再按原状态恢复。

## 被墙域名：DNS 才是根因（2026-11-27 修复）

之前「WARP 免费版访问不了 X」的判断是错的。规则没漏，出口也没限制，问题在 DNS。

mihomo 的 fallback 原本用明文 UDP `1.1.1.1` / `8.8.8.8`，GFW 直接劫持这些查询并返回假 IP。同一时刻实测：

- `x.com` → `74.86.151.167` / `31.13.96.195`（Meta 网段，假）
- `www.google.com` → `157.240.7.20`（Facebook 网段，假）
- `abs.twimg.com` → `199.59.148.201`

拿着假 IP 去连，走不走 WARP 都是超时，表现出来就像"WARP 不行"。

修复：fallback 换成 DoH，并且让它经 WARP 发出（加密 + 不过墙）：

```yaml
fallback:
  - https://1.1.1.1/dns-query#WARP
  - https://dns.google/dns-query#WARP
```

`#WARP` 是 mihomo「用指定代理查询」的后缀。DoH 走 HTTPS，GFW 看不到内容；查询本身走 WARP，不会被重置。

实测（HTTP 代理路径，等价浏览器行为）：

| 目标 | 结果 |
|---|---|
| x.com | **200**，3.7 s（首次 18.7 s 是冷启动） |
| x.com/elonmusk | **200**，179 KB，3.0 s |
| abs.twimg.com | 400（根路径的正常响应，说明可达） |
| www.google.com | 302，2.7 s |
| www.baidu.com | 200，0.69 s（DIRECT，不受影响） |

## WARP 隧道调优（全部实测）

| 项 | 结论 |
|---|---|
| MTU | **必须 1280**。改 1420 后握手完全不回：`Handshake did not complete after 5 seconds` 无限重试 |
| 端点 | 用 Cloudflare API 返回的 `162.159.192.7`。`engage.cloudflareclient.com` 解析到的 `162.159.192.1` 时通时不通；`162.159.193.1` 完全握不上 |
| 端口 | 2408 最好；500 实测只有 0.43 MB/s，更差 |
| keepalive | 加 `persistent-keepalive: 25`，否则隧道空闲几分钟后静默失效（所有连接 `context deadline exceeded`） |
| 出口 colo | `curl https://speed.cloudflare.com/cdn-cgi/trace` → **LAX（洛杉矶）**。大陆到 Cloudflare 的 anycast 被路由到美西，这是速度上限的根本原因 |
| 带宽 | 单流 0.6–0.8 MB/s；4 并发 1.95 MB/s。免费版在国内拿不到 60–80 MB/s |

## 实测

| 项 | 值 |
|---|---|
| 二进制 | 5.23 MB（release，strip + thin LTO） |
| 启动到窗口 | **94 ms**（内核已在运行）；需要拉内核时 286 ms |
| 内存（窗口可见） | 约 102 MB 工作集 / 41 MB 私有 |
| 内存（隐藏到托盘 5 秒后） | **5.8 MB 工作集 / 2.3 MB 私有** |
| CPU（空闲，接管中） | **0.83% 单核** ≈ 全机 0.06%（15 秒窗口内 125 ms） |
| 中文字体 | 加载 `C:\Windows\Fonts\simhei.ttf`（9.7 MB），废弃 egui 自带拉丁族 |
| 国内访问 | baidu 0.69 s（DIRECT） |
| 海外访问 | github 200 / 3.2–4.7 s；单流 0.6–0.8 MB/s；4 并发 1.95 MB/s；出口 LAX |
| X.com | 200，3.7 s |
| 豆包 | 开代理后连接数 68 → 98，全部 `DomainSuffix → DIRECT`，不掉线 |

内存要分两层看：

1. 窗口可见时那 108 MB 里，约 60 MB 是 Intel OpenGL 驱动（`igc64.dll` 等）的**共享页**，不是 weir 独占；私有部分约 45 MB，含 9.7 MB 字体原始字节 + winit/GL 上下文 + 字形图集。
2. 托盘常驻场景下，窗口隐藏 5 秒后自动 `EmptyWorkingSet`，冷页换出到页面文件，实测落到 5.8 MB 工作集 / 2.3 MB 私有。再打开窗口会把页换回来，首帧多几毫秒，之后正常。

真正的地板是 GPU 渲染栈本身：要常驻个位数 MB 且窗口随时秒开，只能放弃 OpenGL 走 GDI/Direct2D 自绘。

## 诊断

所有输出写 `D:\weir\weir.log`。这是 `windows_subsystem="windows"` 进程，没有控制台，`println!` 一律进黑洞，所以必须走文件日志；超过 2 MB 自动轮转到 `weir.old.log`。

排查顺序：

1. `weir.log` 里的 `probe change:` 行看内核/代理/模式有没有按预期变化；
2. `background:` 行看内核重启的每一段（kill → spawn → ready after N ms）；
3. `D:\tools\proxy\mihomo.out.log` 的 `match ... using ...` 确认某条流量命中哪条规则。

## 构建

```powershell
$env:USERPROFILE\.cargo\bin\cargo.exe build --release
```

需要 `stable-x86_64-pc-windows-msvc`（本机 1.96.0）。依赖走 rsproxy 镜像。

## 换成自己的路径

`src/main.rs` 顶部的常量写死了运行时位置：

```rust
const DIR: &str = r"D:\tools\proxy";
const EXE: &str = r"D:\tools\proxy\mihomo-windows-amd64-compatible.exe";
const CFG: &str = r"D:\tools\proxy\config.yaml";
```

改完重新构建即可。

## Linux 支持（PAC 分流，实验性）

### 路线：为什么不是 TUN

曾试过 TUN 全局接管，实测证明是错路：TUN 把**所有**流量先抓进内核，再由 mihomo 决定去向——这不是分流，是"先全接管再分流"。mihomo 数据面一挂就是全网黑洞，正是 weir 从第一天就要避免的。已彻底移除。

现在的方案：**GNOME 系统代理 + PAC 文件**。PAC 在客户端侧判断：国内域名 `DIRECT`（根本不经过 mihomo），国外域名 `PROXY 127.0.0.1:7890`。mihomo 只提供混合端口，不碰内核网络栈，不需要 root/capability。

### 安装（零提权）

```bash
bash linux/fetch-assets.sh   # 下载 mihomo（MIT，官方源），可选
bash linux/install.sh        # 生成 PAC，不需要 sudo
```

`fetch-assets.sh` 只下载 MIT 许可的 mihomo；GPL-3.0 规则集与许可不明的 geo 库需用户自行获取，见脚本末尾说明。
`install.sh` 从 `rules/direct.txt`/`gfw.txt`/`proxy.txt` 生成 `~/.local/share/weir/weir.pac`（约 1 MB）。默认 DIRECT，只有 gfw/proxy 规则里的域名走代理。规则更新后重跑即可。

### 零断网保证（实测）

验证脚本 `linux/verify-pac.sh`：开 PAC + 杀掉内核后，baidu/taobao 仍全部 200（0.37s）。因为 PAC 默认 DIRECT，国内请求根本不碰 7890 端口。

- 接管唯一真源：`gsettings get org.gnome.system.proxy mode` == `auto` 且 autoconfig-url 指向我们的 PAC
- `set_proxy(true)`：起内核 → 设 gsettings mode=auto + autoconfig-url
- `restore_proxy()`：gsettings mode=none（国内立刻全直连）
- watchdog：系统代理开着但内核端口死 → 关掉系统代理（且 PAC 默认 DIRECT，即便没关国内也不受影响）

### 路径隔离

Linux 全部在 `~/.local/share/weir/`，不碰 Windows 的 `D:\tools\proxy`：
- `mihomo`（内核）、`config.yaml` / `config-plain.yaml`（无 TUN）、`weir.pac`
- `config.yaml.base`、`geoip.dat`、`geosite.dat`、`rules/`
- `weir.log`（日志）、`mihomo.pid`（内核 PID）、`weir-bin`（GUI 二进制）

### Linux 托盘：必须用 ksni 后端（血案）

`tray-icon` 默认用 `libappindicator` 后端，在本机（GNOME Wayland + `ubuntu-appindicators` 扩展）**只构造对象、不注册 D-Bus**，日志写着 `tray icon created` 但顶栏什么都没有。经验证：

```bash
# 检查托盘是否真的注册（有 weir PID 的 SNI 服务才算成功）
dbus-send --session --dest=org.freedesktop.DBus --type=method_call --print-reply \
  /org/freedesktop/DBus org.freedesktop.DBus.ListNames | grep StatusNotifierItem
# libappindicator 版：只有别人的 6629-1
# ksni 版：新增 org.kde.StatusNotifierItem-<weir pid>-1
```

修复：Cargo.toml 里 `tray-icon = { default-features = false, features = ["ksni"] }`。ksni 直接走 SNI（GNOME AppIndicators 扩展认它），不需要 `gtk::init()`，也没有 deprecation warning。Windows 侧不受影响（Windows 平台分支优先，交叉编译验证过）。

**诊断纪律**：SNI 的 IconPixmap 是 ARGB 网络序，32×32 圆点图标边缘本来就是透明（前几行全 00 是正常的）。要判断图标是否非空，得看中心像素或非零字节数，不能只看开头几行。

### 能力边界

- PAC 只对读 GNOME 系统代理的应用生效（Chrome/Firefox/GTK 等）。curl/apt 默认不读 PAC，需显式配代理；但这也是好事——它们默认直连，不会断网。
### WARP 端点必须用 IP，不能用域名（血案）

Linux 配置里 `proxies.WARP.server` 必须是 IP（`162.159.192.7`），**绝不能**写成 `engage.cloudflareclient.com`。写成域名会造成 DNS 死锁：解析端点域名 → 用 DoH（`https://1.1.1.1/dns-query#WARP`）→ DoH 走 WARP → 而 WARP 又要先解析端点域名。日志表现：`resolve endpoint domain: all DNS requests failed`。

我曾错误地把它归咎于"图书馆网络不能挂 VPN"，实际是自己的改动引入的回归。改回 IP 后，手机热点下实测 WARP delay 3648ms、github 经代理 200（3.8s）。Windows 侧一直用 IP，无此问题。

**诊断纪律**：
- WireGuard 是连接less 协议，用 `sendto` 发随机 UDP 包测 2408 得到 TIMEOUT 是**无效测试**（服务端不回是正常），不能当"端点不通"的证据。
- mihomo 的 `WARP delay` API 也不可靠：实测它返回 `An error occurred in the delay test` 的同一时刻，`curl -x http://127.0.0.1:7890 https://github.com` 返回 200（5.5s）。**唯一可靠的隧道测试是真实连接**：`curl -x 127.0.0.1:7890 https://github.com`。
- 面板上的"通道异常"标签来自 delay API，可能误报；不要据此判断隧道真的死了。
- 默认不开机自启（首次启动写 `weir-no-autostart` marker）。cron watchdog 已装（每分钟 `weir --watchdog`）。

### 构建

```bash
TC=/home/rosary/.rustup/toolchains/1.95.0-x86_64-unknown-linux-gnu/bin
CARGO_TARGET_DIR=/tmp/weir-linux-target PATH="$TC:$PATH" $TC/cargo build --release
```
