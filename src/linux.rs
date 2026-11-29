// Linux 平台实现（cfg 选入 main.rs，提供与 Windows 侧同名的 API）
// 设计原则：
//   1) 路径完全隔离在 ~/.local/share/weir，不碰 Windows 的 D:\tools\proxy
//   2) 系统代理用 GNOME gsettings + PAC 文件；PAC 默认 DIRECT，
//      mihomo 挂了国内照常上网，绝不出现全网黑洞（已弃用 TUN 全局接管）
//   3) 所有失败/回退显式写日志

use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

// 宏在 crate root 定义，子模块看不到，统一走普通函数转发
fn log_line(msg: &str) { crate::log_write(msg); }
fn log_err(msg: &str) { crate::log_write(msg); }

use eframe::egui;

pub const LOG_PATH: &str = "/home/rosary/.local/share/weir/weir.log";
pub const LOG_FALLBACK: &str = "/tmp/weir.log";
pub const LOG_OLD: &str = "/home/rosary/.local/share/weir/weir.old.log";

pub const DIR: &str = "/home/rosary/.local/share/weir";
pub const EXE: &str = "/home/rosary/.local/share/weir/mihomo";
pub const CFG: &str = "/home/rosary/.local/share/weir/config.yaml";
pub const CFG_PLAIN: &str = "/home/rosary/.local/share/weir/config-plain.yaml";
pub const LOG_OUT: &str = "/home/rosary/.local/share/weir/mihomo.out.log";
pub const LOG_ERR: &str = "/home/rosary/.local/share/weir/mihomo.err.log";
pub const NOTEPAD: &str = "/usr/bin/xdg-open";
pub const SNAPSHOT: &str = "/home/rosary/.local/share/weir/weir-proxy-snapshot.json";
pub const NO_AUTOSTART: &str = "/home/rosary/.local/share/weir/weir-no-autostart";

const PID_FILE: &str = "/home/rosary/.local/share/weir/mihomo.pid";
const KILL: &str = "/usr/bin/kill";
const PAC_FILE: &str = "/home/rosary/.local/share/weir/weir.pac";
const PAC_URL: &str = "file:///home/rosary/.local/share/weir/weir.pac";
const PAC_URL_GLOBAL: &str = "file:///home/rosary/.local/share/weir/weir-global.pac";
const GSETTINGS: &str = "/usr/bin/gsettings";

fn sh(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).stderr(Stdio::null()).output();
    match out {
        Ok(o) if o.status.success() => Some(String::from_utf8_lossy(&o.stdout).trim().to_string()),
        Ok(o) => {
            log_err(&format!(
                "[warn] {} {:?} failed: {}",
                cmd,
                args,
                String::from_utf8_lossy(&o.stderr).trim()
            ));
            None
        }
        Err(e) => {
            log_line(&format!("[error] spawn {} failed: {e}", cmd));
            None
        }
    }
}

pub fn now_stamp() -> String {
    // UTC 时间戳。日志用途足够，避免引入 chrono 依赖。
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs();
    let days = secs / 86400;
    let rem = secs % 86400;
    // Howard Hinnant civil_from_days
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}Z",
        year,
        month,
        day,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        d.subsec_millis()
    )
}

/// Linux 单实例：用 PID 文件 + /proc/<pid>/cmdline 判活。
/// 之前用 flock -c 探测把"能拿到锁"误判成"别人持有"，导致 GUI 永远启动不起来。
const WEIR_PID_FILE: &str = "/home/rosary/.local/share/weir/weir.pid";

fn pid_cmdline(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|v| String::from_utf8_lossy(&v).replace('\0', " "))
        .unwrap_or_default()
}

fn weir_pid() -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(WEIR_PID_FILE).ok()?.trim().parse().ok()?;
    let cmd = pid_cmdline(pid);
    if cmd.contains("weir") && !cmd.contains("weir-bin --watchdog") {
        Some(pid)
    } else {
        None
    }
}


pub fn acquire_single_instance() -> bool {
    if let Some(pid) = weir_pid() {
        log_line(&format!("[info] another weir instance running (pid={pid}), exiting"));
        return false;
    }
    match std::fs::write(WEIR_PID_FILE, std::process::id().to_string()) {
        Ok(()) => true,
        Err(e) => {
            log_err(&format!("[error] write weir pid file failed: {e}"));
            true // 不因 pid 文件失败而阻止启动
        }
    }
}

/// 系统代理是否由我们接管：mode=auto 且 autoconfig-url 指向我们的 PAC。
/// 用 gsettings 作为唯一真源（与 Windows 用注册表同构）。
fn proxy_mode() -> String {
    // gsettings get 返回带单引号的值，如 'auto' —— 必须去掉引号再比较
    sh(GSETTINGS, &["get", "org.gnome.system.proxy", "mode"])
        .map(|s| s.trim_matches('\'').to_string())
        .unwrap_or_else(|| "none".to_string())
}

fn pac_configured() -> bool {
    sh(GSETTINGS, &["get", "org.gnome.system.proxy", "autoconfig-url"])
        .map(|u| {
            let u = u.trim_matches('\'');
            u == PAC_URL || u == PAC_URL_GLOBAL
        })
        .unwrap_or(false)
}

pub fn proxy_enabled() -> bool {
    proxy_mode() == "auto" && pac_configured()
}


pub fn proxy_is_ours() -> bool {
    let on = proxy_enabled();
    if !on {
        log_line(&format!("[info] GNOME proxy not owned by weir (mode/pac mismatch)"));
    }
    on
}

/// 恢复 = 关掉系统代理。PAC 默认 DIRECT，关掉后国内立刻全直连，
/// 即使 mihomo 挂了也不会断网 —— 这是与 TUN 方案的根本区别。
pub fn restore_proxy() {
    log_line(&format!("[info] restore_proxy: GNOME proxy mode -> none"));
    let _ = sh(GSETTINGS, &["set", "org.gnome.system.proxy", "mode", "none"]);
    let _ = sh(GSETTINGS, &["set", "org.gnome.system.proxy", "autoconfig-url", ""]);
}

/// 读 PID 文件并确认进程还活着
fn kernel_pid() -> Option<u32> {
    let raw = std::fs::read_to_string(PID_FILE).ok()?;
    let pid: u32 = raw.trim().parse().ok()?;
    if Path::new(&format!("/proc/{pid}")).exists() { Some(pid) } else { None }
}

fn write_pid(pid: u32) {
    if let Err(e) = std::fs::write(PID_FILE, pid.to_string()) {
        log_err(&format!("[error] write pid file failed: {e}"));
    }
}

fn clear_pid() {
    match std::fs::remove_file(PID_FILE) {
        Ok(()) => log_line(&format!("[info] pid file removed")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log_err(&format!("[warn] remove pid file failed: {e}")),
    }
}

fn stop_kernel() {
    if let Some(pid) = kernel_pid() {
        log_line(&format!("[info] stop kernel pid={pid}"));
        let _ = Command::new(KILL).args(["-TERM", &pid.to_string()]).status();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = Command::new(KILL).args(["-KILL", &pid.to_string()]).status();
    }
    clear_pid();
}

fn spawn_kernel() {
    if kernel_pid().is_some() && crate::kernel_online() {
        log_line(&format!("[info] kernel already running"));
        return;
    }
    stop_kernel();
    let mut cmd = Command::new(EXE);
    cmd.args(["-d", DIR, "-f", CFG_PLAIN]);
    cmd.stdin(Stdio::null());
    match File::create(LOG_OUT) {
        Ok(f) => { cmd.stdout(Stdio::from(f)); }
        Err(e) => log_err(&format!("[warn] open out log failed: {e}")),
    }
    match File::create(LOG_ERR) {
        Ok(f) => { cmd.stderr(Stdio::from(f)); }
        Err(e) => log_err(&format!("[warn] open err log failed: {e}")),
    }
    match cmd.spawn() {
        Ok(child) => {
            log_line(&format!("[info] kernel spawned pid={} (PAC mode, no TUN)", child.id()));
            write_pid(child.id());
        }
        Err(e) => log_err(&format!("[error] spawn kernel failed: {e}")),
    }
}

/// watchdog：系统代理开着但内核死了 → 关掉系统代理。
/// 注意：PAC 默认 DIRECT，即使我们没来得及关，国内域名仍然直连，不会全网断。
pub fn watchdog_once() -> i32 {
    log_line(&format!("[info] watchdog: begin"));
    if !proxy_enabled() {
        log_line(&format!("[info] watchdog: proxy not ours, nothing to do"));
        // 死 PID 残留仍要清
        if Path::new(PID_FILE).exists() && kernel_pid().is_none() { clear_pid(); }
        return 0;
    }
    if !crate::kernel_online() {
        log_err(&format!("[error] watchdog: proxy on but kernel dead, disabling GNOME proxy"));
        restore_proxy();
        stop_kernel();
        log_line(&format!("[info] watchdog: domestic network restored (PAC default DIRECT)"));
    }
    0
}

/// 根据 mihomo mode 切换 PAC：
/// - rule：国内 DIRECT、国外 PROXY（默认，mihomo 挂了国内不受影响）
/// - global：所有非本地流量走 PROXY（对应 Windows 的全局隧道）
fn pac_url_for(mode: &str) -> &'static str {
    if mode == "global" { PAC_URL_GLOBAL } else { PAC_URL }
}

pub fn apply_mode(mode: &str) {
    if !proxy_enabled() {
        return; // 没接管时不改系统代理
    }
    let url = pac_url_for(mode);
    let _ = sh(GSETTINGS, &["set", "org.gnome.system.proxy", "autoconfig-url", url]);
    log_line(&format!("[info] PAC switched to {url}"));
}

fn apply_mode_current() {
    // 不调 API：API 超时会默认 rule，覆盖用户刚选的 global。
    // 只在 autoconfig-url 不是我们两个 PAC 之一时设默认 rule；
    // 用户切过模式的话 apply_mode() 已经设好对应 PAC，这里不碰。
    let current = sh(GSETTINGS, &["get", "org.gnome.system.proxy", "autoconfig-url"])
        .unwrap_or_default();
    let current = current.trim_matches('\'');
    if current != PAC_URL && current != PAC_URL_GLOBAL {
        let _ = sh(GSETTINGS, &["set", "org.gnome.system.proxy", "autoconfig-url", PAC_URL]);
    }
    let _ = sh(GSETTINGS, &["set", "org.gnome.system.proxy", "mode", "auto"]);
}

/// 接管开关 = 启 GNOME PAC 代理 + 起内核（无 TUN）。
pub fn set_proxy(on: bool) {
    if on {
        if !Path::new(PAC_FILE).exists() {
            log_err(&format!("[error] PAC missing: {PAC_FILE}; run linux/gen-pac.py"));
            return;
        }
        spawn_kernel();
        // 内核没起来也要开 PAC：PAC 默认 DIRECT，最坏是国外上不去，国内不受影响
        apply_mode_current();
        log_line(&format!("[info] GNOME proxy ON (PAC, default DIRECT)"));
    } else {
        restore_proxy();
        stop_kernel();
    }
}

/// 开机自启：Linux 用 XDG autostart .desktop，不需要提权。
/// 注意：weir 启动后是否自动接管 TUN 由配置决定，这里只自启面板。
const AUTOSTART_DESKTOP: &str = "/home/rosary/.config/autostart/weir.desktop";

pub fn autostart_enabled() -> bool {
    if Path::new(NO_AUTOSTART).exists() { return false; }
    Path::new(AUTOSTART_DESKTOP).exists()
}

pub fn set_autostart(on: bool) -> bool {
    if on {
        let exe = std::env::current_exe().unwrap_or_else(|_| Path::new("/home/rosary/.local/bin/weir").to_path_buf());
        let content = format!(
            "[Desktop Entry]\nType=Application\nName=weir\nExec={}\nHidden=false\nNoDisplay=false\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        );
        let ok = if let Some(parent) = Path::new(AUTOSTART_DESKTOP).parent() {
            std::fs::create_dir_all(parent).and_then(|_| std::fs::write(AUTOSTART_DESKTOP, content)).is_ok()
        } else { false };
        if ok { let _ = std::fs::remove_file(NO_AUTOSTART); }
        log_line(&format!("[info] autostart ON={ok}"));
        ok
    } else {
        if let Err(e) = std::fs::remove_file(AUTOSTART_DESKTOP) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log_err(&format!("[warn] remove autostart desktop failed: {e}"));
            }
        }
        if let Err(e) = std::fs::write(NO_AUTOSTART, b"autostart disabled from weir UI\n") {
            log_err(&format!("[error] write autostart marker failed: {e}"));
        }
        log_line(&format!("[info] autostart OFF"));
        true
    }
}

pub fn ensure_autostart() {
    // 默认显式关闭：防止兜底全失效时开机自启反而把网络锁死。
    // 用户要在 UI 里主动打开才会写 desktop 文件。
    if !Path::new(NO_AUTOSTART).exists() && !Path::new(AUTOSTART_DESKTOP).exists() {
        match std::fs::write(NO_AUTOSTART, b"autostart disabled by default
") {
            Ok(()) => log_line(&format!("[info] autostart default-off marker written")),
            Err(e) => log_err(&format!("[error] write autostart marker failed: {e}")),
        }
    }
    if !autostart_enabled() {
        log_line(&format!("[info] autostart off (default)"));
    }
}

pub fn trim_working_set() {
    // Linux 没有等价的 EmptyWorkingSet；内核自己回收，显式说明而非静默
    log_line(&format!("[info] trim_working_set: no-op on Linux (kernel manages pages)"));
}

pub fn start_kernel() {
    // Windows 语义：只起内核（提供 API/端口），不开系统代理。
    spawn_kernel();
}

pub fn kill_kernel() {
    log_line(&format!("[info] kill_kernel -> stop_kernel"));
    stop_kernel();
}

pub fn setup_cjk_fonts(ctx: &egui::Context) {
    let candidates = [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    ];
    let mut picked: Option<(&str, Vec<u8>, u64)> = None;
    for path in candidates {
        match std::fs::metadata(path) {
            Ok(meta) => match std::fs::read(path) {
                Ok(data) => {
                    log_line(&format!(
                        "[info] cjk font candidate: {path} ({} bytes)",
                        meta.len()
                    ));
                    picked = Some((path, data, meta.len()));
                    break;
                }
                Err(e) => log_err(&format!("[warn] read {path} failed: {e}")),
            },
            Err(e) => log_err(&format!("[warn] font {path} missing: {e}")),
        }
    }
    let Some((path, data, size)) = picked else {
        log_err(&format!("[error] no CJK font found; UI text may render as tofu"));
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "cjk".to_owned(),
        std::sync::Arc::new(egui::FontData::from_owned(data)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.clear();
            list.push("cjk".to_owned());
        }
    }
    ctx.set_fonts(fonts);
    log_line(&format!("[info] cjk font installed from {path} ({size} bytes)"));
}

/// Linux 托盘菜单依赖 GTK，必须先初始化，否则 tray-icon 构建菜单时 panic：
/// "GTK has not been initialized. Call gtk::init first."（gtk-0.19.0/src/auto/menu.rs:31）
/// Wayland 下 gtk::init() 会连接 wayland display；失败要显式报错而不是静默 panic。
pub fn platform_gui_init() {
    // ksni 托盘后端直接走 D-Bus StatusNotifierItem，不需要 GTK 初始化。
    // 旧 libappindicator 后端需要 gtk::init()，否则菜单构建 panic；已弃用。
    log_line(&format!("[info] GTK init skipped (ksni tray backend)"));
}

/// 进程退出时清掉 GUI 自己的 PID 文件（单实例锁痕迹）。
/// 只删自己的：先确认文件内容是本进程 PID，避免误删后来者的文件。
pub fn cleanup_gui_instance() {
    match std::fs::read_to_string(WEIR_PID_FILE) {
        Ok(raw) if raw.trim() == std::process::id().to_string() => {
            match std::fs::remove_file(WEIR_PID_FILE) {
                Ok(()) => log_line(&format!("[info] weir pid file removed")),
                Err(e) => log_err(&format!("[warn] remove weir pid file failed: {e}")),
            }
        }
        _ => {}
    }
}

/// 从官方源下载 MIT 许可的 mihomo 到用户运行时目录。
/// 不下载 GPL-3.0 规则集/许可不明的 geo 库 —— 那些由用户自行获取（见 README 许可边界）。
/// 返回 Receiver<Ok(说明文本) / Err(错误)>，供 UI 后台显示，不卡界面。
pub fn spawn_fetch_assets() -> std::sync::mpsc::Receiver<Result<String, String>> {
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let exe = Path::new(EXE);
        if exe.exists() {
            let _ = tx.send(Ok(format!("内核已存在：{EXE}（如需更新请先删除）")));
            return;
        }
        let url = "https://gh-proxy.com/https://github.com/MetaCubeX/mihomo/releases/download/v1.19.34/mihomo-linux-amd64-compatible-v1.19.34.gz";
        let tmp = format!("{DIR}/mihomo.download.gz");
        let dl = Command::new("/usr/bin/curl")
            .args(["-fsSL", "--max-time", "300", url, "-o", &tmp])
            .output();
        let ok = match dl {
            Ok(o) if o.status.success() => true,
            Ok(o) => {
                // 镜像失败，试官方源
                log_err(&format!("[warn] mirror download failed: {}", String::from_utf8_lossy(&o.stderr)));
                let official = "https://github.com/MetaCubeX/mihomo/releases/download/v1.19.34/mihomo-linux-amd64-compatible-v1.19.34.gz";
                match Command::new("/usr/bin/curl")
                    .args(["-fsSL", "--max-time", "300", official, "-o", &tmp])
                    .output()
                {
                    Ok(o2) if o2.status.success() => true,
                    other => {
                        let _ = std::fs::remove_file(&tmp);
                        let _ = tx.send(Err(format!("下载失败：{:?}", other.map(|o| String::from_utf8_lossy(&o.stderr).to_string()))));
                        return;
                    }
                }
            }
            Err(e) => {
                let _ = tx.send(Err(format!("curl 启动失败：{e}")));
                return;
            }
        };
        if !ok { return; }
        // 校验 gzip 后解压
        match Command::new("/usr/bin/gzip").args(["-t", &tmp]).output() {
            Ok(o) if o.status.success() => {}
            _ => {
                let _ = std::fs::remove_file(&tmp);
                let _ = tx.send(Err("下载文件不是有效 gzip".to_string()));
                return;
            }
        }
        match Command::new("/usr/bin/gzip").args(["-dc", &tmp]).output() {
            Ok(o) if o.status.success() => {
                if let Err(e) = std::fs::write(EXE, &o.stdout) {
                    let _ = tx.send(Err(format!("写入内核失败：{e}")));
                    return;
                }
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(EXE, std::fs::Permissions::from_mode(0o755));
                let _ = std::fs::remove_file(&tmp);
                let _ = tx.send(Ok(format!("mihomo 已就绪：{EXE}\nGPL 规则集与 geo 库请自行从官方源获取，详见 README")));
            }
            other => {
                let _ = std::fs::remove_file(&tmp);
                let _ = tx.send(Err(format!("解压失败：{other:?}")));
            }
        }
    });
    rx
}
