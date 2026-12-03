// weir（堰）-- 分流代理控制台与托盘
// winit(eframe/egui) + tray-icon + 手写 localhost HTTP，控制 mihomo 分流内核
#![cfg_attr(windows, windows_subsystem = "windows")]

// 平台隔离：Windows 实现留在 main.rs 原地并用 cfg(windows) 标注；
// Linux 实现集中在 linux.rs，通过 glob 导入同名 API。shared 代码只认这一套名字。
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::*;

#[cfg(windows)]
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::net::TcpStream;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::Command;
#[cfg(windows)]
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem,
};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
#[cfg(windows)]
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
#[cfg(windows)]
use winreg::RegKey;

// ---------- 文件日志 ----------
// 这是 windows_subsystem="windows" 的进程，没有控制台，println 一律进黑洞。
// 所有诊断信息落到 weir.log，出问题直接看文件。

#[cfg(windows)]
const LOG_PATH: &str = r"D:\weir\weir.log";
#[cfg(windows)]
const LOG_FALLBACK: &str = r"D:\weir\weir.fallback.log";
#[cfg(windows)]
const LOG_OLD: &str = r"D:\weir\weir.old.log";
const LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

#[cfg(windows)]
#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    dow: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    ms: u16,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLocalTime(st: *mut SystemTime);
    fn CreateMutexW(attrs: *const c_void, initial: i32, name: *const u16) -> *mut c_void;
    fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
    fn CloseHandle(h: *mut c_void) -> i32;
}

#[cfg(windows)]
fn mutex_name() -> Vec<u16> {
    "Local\\weir-single-instance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn now_stamp() -> String {
    let mut st = SystemTime {
        year: 0,
        month: 0,
        dow: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        ms: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.year, st.month, st.day, st.hour, st.minute, st.second, st.ms
    )
}

static LOG_FILE: OnceLock<Mutex<File>> = OnceLock::new();

pub(crate) fn log_write(msg: &str) {
    let m = LOG_FILE.get_or_init(|| {
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(LOG_PATH)
            .unwrap_or_else(|e| {
                let f2 = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(LOG_FALLBACK)
                    .unwrap_or_else(|e2| panic!("cannot open any log file: {e} / {e2}"));
                let _ = writeln!(&mut &f2, "[error] primary log {LOG_PATH} open failed: {e}");
                f2
            });
        Mutex::new(f)
    });
    if let Ok(mut f) = m.lock() {
        // 每次写入都检查大小：cron watchdog 每分钟写，进程常驻时会无限增长。
        // 之前只在 OnceLock 初始化时检查一次，等于从不轮转。
        if let Ok(meta) = f.metadata() {
            if meta.len() > LOG_MAX_BYTES {
                let _ = f.flush();
                match std::fs::rename(LOG_PATH, LOG_OLD) {
                    Ok(()) => {
                        match OpenOptions::new().create(true).append(true).open(LOG_PATH) {
                            Ok(nf) => *f = nf,
                            Err(e) => {
                                // 注意：不能调 logerr!（会递归锁同一个 Mutex 死锁）
                                eprintln!("[error] reopen log after rotate failed: {e}");
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("[warn] rotate log failed: {e}");
                    }
                }
            }
        }
        let _ = writeln!(f, "{} {msg}", now_stamp());
        let _ = f.flush();
    }
}

macro_rules! logln {
    ($($arg:tt)*) => { log_write(&format!($($arg)*)) };
}
macro_rules! logerr {
    ($($arg:tt)*) => { log_write(&format!($($arg)*)) };
}

/// weir 是否有实例在跑：用同一个互斥体探测，拿不到就说明有人持有。
/// 探测完立刻关句柄，不会把互斥体一直占着。
#[cfg(windows)]
fn weir_running() -> bool {
    let name = mutex_name();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() {
            return false;
        }
        let r = WaitForSingleObject(h, 0);
        let owned = r == 0 || r == 0x80;
        CloseHandle(h);
        !owned
    }
}

/// `weir.exe --watchdog`：给计划任务用的无 GUI 模式，替代原来的 PowerShell 脚本。
/// 这是 windows_subsystem 进程，从计划任务启动不会有任何窗口。
#[cfg(windows)]
fn watchdog_once() -> i32 {
    logln!("[info] watchdog mode: begin");
    if weir_running() {
        logln!("[info] watchdog: weir alive, skip");
        return 0;
    }
    let on = proxy_enabled();
    let server = proxy_server();
    let listener = port_open();
    logln!("[info] watchdog: proxy={on} server={server:?} listener={listener}");
    if !on {
        return 0;
    }
    if server != PROXY_ADDR {
        logln!("[info] watchdog: proxy server not ours, left untouched");
        return 0;
    }
    if listener {
        logln!("[info] watchdog: port alive, nothing to restore");
        return 0;
    }
    logerr!("[warn] watchdog: stale weir proxy with dead port, restoring");
    restore_proxy();
    0
}

#[cfg(windows)]
fn platform_gui_init() {}

#[cfg(windows)]
fn apply_mode(_mode: &str) {}

#[cfg(windows)]
fn cleanup_gui_instance() {}

#[cfg(windows)]
fn spawn_fetch_assets() -> std::sync::mpsc::Receiver<Result<String, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = tx.send(Ok("Windows 版内核已随安装包提供，无需下载".to_string()));
    rx
}

#[cfg(windows)]
fn acquire_single_instance() -> bool {
    let name: Vec<u16> = "Local\\weir-single-instance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() {
            logerr!("[warn] CreateMutexW failed; continuing without single-instance guard");
            return true;
        }
        let r = WaitForSingleObject(h, 0);
        if r == 0 || r == 0x80 {
            return true;
        }
        logln!("[info] another weir instance already holds the mutex, exiting this one");
        false
    }
}

// mimalloc：比 Windows 默认堆更省常驻页，且小对象分配更快
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(windows)]
const DIR: &str = r"D:\tools\proxy";
#[cfg(windows)]
const EXE: &str = r"D:\tools\proxy\mihomo-windows-amd64-compatible.exe";
#[cfg(windows)]
const CFG: &str = r"D:\tools\proxy\config.yaml";
#[cfg(windows)]
const LOG_OUT: &str = r"D:\tools\proxy\mihomo.out.log";
#[cfg(windows)]
const LOG_ERR: &str = r"D:\tools\proxy\mihomo.err.log";
const API_ADDR: &str = "127.0.0.1:9090";
/// 控制台子进程不带这个标志，每次 spawn 都会在桌面上闪一个黑色终端窗口
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// 不用裸名：这台机器的 PATH 在环境重连后会丢，裸名可能直接找不到
#[cfg(windows)]
const TASKKILL: &str = r"C:\Windows\System32\taskkill.exe";
#[cfg(windows)]
const NOTEPAD: &str = r"C:\Windows\System32\notepad.exe";
const PROXY_ADDR: &str = "127.0.0.1:7890";
#[cfg(windows)]
const REG_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
#[cfg(windows)]
const RUN_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const RUN_NAME: &str = "weir";
#[cfg(windows)]
const SNAPSHOT: &str = r"D:\tools\proxy\weir-proxy-snapshot.json";
#[cfg(windows)]
const NO_AUTOSTART: &str = r"D:\tools\proxy\weir-no-autostart";

const COLOR_ON: egui::Color32 = egui::Color32::from_rgb(64, 200, 120);
const COLOR_WARN: egui::Color32 = egui::Color32::from_rgb(240, 190, 70);
const COLOR_OFF: egui::Color32 = egui::Color32::from_rgb(150, 150, 150);

#[cfg(windows)]
#[link(name = "wininet")]
unsafe extern "system" {
    #[link_name = "InternetSetOptionW"]
    fn InternetSetOptionW(
        h_internet: *mut c_void,
        dw_option: u32,
        lp_buffer: *mut c_void,
        dw_buffer_length: u32,
    ) -> i32;
}

#[cfg(windows)]
fn refresh_wininet() {
    unsafe {
        InternetSetOptionW(std::ptr::null_mut(), 39, std::ptr::null_mut(), 0);
        InternetSetOptionW(std::ptr::null_mut(), 37, std::ptr::null_mut(), 0);
    }
}

// ---------- 工作集回收 ----------

#[cfg(windows)]
#[link(name = "psapi")]
unsafe extern "system" {
    fn EmptyWorkingSet(h_process: *mut c_void) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
}

/// 把不活跃页换出到页面文件。托盘常驻时窗口不可见，这些页本来也用不到。
#[cfg(windows)]
fn trim_working_set() {
    unsafe {
        let ok = EmptyWorkingSet(GetCurrentProcess());
        logln!("[info] EmptyWorkingSet -> {ok}");
    }
}

// ---------- 系统代理 ----------

#[cfg(windows)]
const OVERRIDE_LIST: &str = "localhost;127.*;10.*;172.16.*;172.17.*;172.18.*;172.19.*;172.20.*;172.21.*;172.22.*;172.23.*;172.24.*;172.25.*;172.26.*;172.27.*;172.28.*;172.29.*;172.30.*;172.31.*;192.168.*;<local>";

/// weir 接管前的系统代理配置。写盘是为了进程被强杀后，下次启动仍能还原。
#[derive(Clone)]
#[cfg(windows)]
struct ProxySnapshot {
    enable: u32,
    server: String,
    override_list: String,
    auto_detect: u32,
}

#[cfg(windows)]
fn reg_string(key: &RegKey, name: &str) -> String {
    match key.get_value::<String, _>(name) {
        Ok(v) => v,
        Err(e) => {
            logln!("[warn] read {name} failed (treated as empty): {e}");
            String::new()
        }
    }
}

#[cfg(windows)]
fn proxy_enabled() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.open_subkey(REG_PATH) {
        Ok(key) => match key.get_value::<u32, _>("ProxyEnable") {
            Ok(v) => v == 1,
            Err(e) => {
                logerr!("[warn] read ProxyEnable failed: {e}");
                false
            }
        },
        Err(e) => {
            logerr!("[warn] open Internet Settings failed: {e}");
            false
        }
    }
}

#[cfg(windows)]
fn proxy_server() -> String {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.open_subkey(REG_PATH) {
        Ok(key) => reg_string(&key, "ProxyServer"),
        Err(e) => {
            logerr!("[warn] open Internet Settings failed: {e}");
            String::new()
        }
    }
}

/// 只有 ProxyServer 指向 weir 自己的端口，才允许 weir 去关它；
/// 否则可能误关用户原有的代理。
#[cfg(windows)]
fn proxy_is_ours() -> bool {
    let server = proxy_server();
    if server == PROXY_ADDR {
        true
    } else {
        logln!("[info] system proxy not owned by weir (ProxyServer={server:?})");
        false
    }
}

#[cfg(windows)]
fn read_snapshot() -> Option<ProxySnapshot> {
    let raw = match std::fs::read_to_string(SNAPSHOT) {
        Ok(v) => v,
        Err(e) => {
            logln!("[info] no proxy snapshot ({e})");
            return None;
        }
    };
    let v: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            logerr!("[error] corrupt proxy snapshot {SNAPSHOT}: {e}");
            return None;
        }
    };
    let num = |name: &str| -> u32 {
        match v.get(name).and_then(|x| x.as_u64()) {
            Some(n) => n as u32,
            None => {
                logerr!("[warn] snapshot field {name} missing, using 0");
                0
            }
        }
    };
    let text = |name: &str| -> String {
        match v.get(name).and_then(|x| x.as_str()) {
            Some(s) => s.to_string(),
            None => {
                logerr!("[warn] snapshot field {name} missing, using empty");
                String::new()
            }
        }
    };
    Some(ProxySnapshot {
        enable: num("enable"),
        server: text("server"),
        override_list: text("override_list"),
        auto_detect: num("auto_detect"),
    })
}

#[cfg(windows)]
fn write_snapshot(s: &ProxySnapshot) {
    let json = serde_json::json!({
        "enable": s.enable,
        "server": s.server,
        "override_list": s.override_list,
        "auto_detect": s.auto_detect,
    });
    match std::fs::write(SNAPSHOT, json.to_string()) {
        Ok(()) => logln!(
            "[info] proxy snapshot saved: enable={} server={:?}",
            s.enable, s.server
        ),
        Err(e) => logerr!("[error] save proxy snapshot failed: {e}"),
    }
}

#[cfg(windows)]
fn clear_snapshot() {
    match std::fs::remove_file(SNAPSHOT) {
        Ok(()) => logln!("[info] proxy snapshot consumed"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => logerr!("[warn] remove proxy snapshot failed: {e}"),
    }
}

#[cfg(windows)]
fn capture_snapshot() {
    if Path::new(SNAPSHOT).exists() {
        logln!("[info] existing proxy snapshot kept");
        return;
    }
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let mut snap = match hkcu.open_subkey(REG_PATH) {
        Ok(key) => ProxySnapshot {
            enable: u32::from(proxy_enabled()),
            server: reg_string(&key, "ProxyServer"),
            override_list: reg_string(&key, "ProxyOverride"),
            auto_detect: match key.get_value::<u32, _>("AutoDetect") {
                Ok(v) => v,
                Err(e) => {
                    logln!("[warn] read AutoDetect failed (treated as 0): {e}");
                    0
                }
            },
        },
        Err(e) => {
            logerr!("[error] cannot read registry for proxy snapshot: {e}");
            return;
        }
    };
    if snap.server == PROXY_ADDR {
        logln!("[warn] registry already points at weir proxy; no original config to preserve");
        snap.enable = 0;
    }
    write_snapshot(&snap);
}

#[cfg(windows)]
fn write_proxy_values(
    enable: u32,
    server: &str,
    override_list: &str,
    auto_detect: u32,
) -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey_with_flags(REG_PATH, KEY_SET_VALUE) {
        Ok(key) => key,
        Err(e) => {
            logerr!("[error] open Internet Settings for write failed: {e}");
            return false;
        }
    };
    let mut ok = true;
    for (name, value) in [
        ("ProxyEnable", enable.to_string()),
        ("ProxyServer", server.to_string()),
        ("ProxyOverride", override_list.to_string()),
        ("AutoDetect", auto_detect.to_string()),
    ] {
        let result = match name {
            "ProxyEnable" | "AutoDetect" => {
                let n = value.parse::<u32>().unwrap_or(0);
                key.set_value(name, &n)
            }
            _ => key.set_value(name, &value),
        };
        if let Err(e) = result {
            logerr!("[error] write {name} failed: {e}");
            ok = false;
        }
    }
    if ok {
        refresh_wininet();
    } else {
        logerr!("[error] proxy write incomplete; WININET refresh skipped");
    }
    ok
}

#[cfg(windows)]
fn set_proxy(on: bool) {
    if on {
        capture_snapshot();
        let ok = write_proxy_values(1, PROXY_ADDR, OVERRIDE_LIST, 0);
        logln!("[info] system proxy ON -> {PROXY_ADDR}, ok={ok}");
    } else {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        match hkcu.open_subkey_with_flags(REG_PATH, KEY_SET_VALUE) {
            Ok(key) => match key.set_value("ProxyEnable", &0u32) {
                Ok(()) => {
                    refresh_wininet();
                    logln!("[info] system proxy OFF (ProxyEnable=0)");
                }
                Err(e) => logerr!("[error] write ProxyEnable=0 failed: {e}"),
            },
            Err(e) => logerr!("[error] open Internet Settings for write failed: {e}"),
        }
    }
}

/// 恢复接管前的代理设置。没有快照时只关开关，不改写用户留下的字符串。
#[cfg(windows)]
fn restore_proxy() {
    match read_snapshot() {
        Some(s) => {
            if write_proxy_values(s.enable, &s.server, &s.override_list, s.auto_detect) {
                logln!(
                    "[info] proxy restored from snapshot: enable={} server={:?}",
                    s.enable, s.server
                );
                clear_snapshot();
            } else {
                logerr!("[error] proxy restore failed; snapshot kept for retry");
            }
        }
        None => {
            set_proxy(false);
            logln!("[warn] no proxy snapshot; forced ProxyEnable=0, server string untouched");
        }
    }
}

#[cfg(windows)]
fn autostart_enabled() -> bool {
    if Path::new(NO_AUTOSTART).exists() {
        return false;
    }
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.open_subkey(RUN_PATH) {
        Ok(key) => match key.get_value::<String, _>(RUN_NAME) {
            Ok(v) => !v.is_empty(),
            Err(_) => false,
        },
        Err(_) => false,
    }
}

/// 开关开机自启。关掉时同时写标记文件，避免下次启动又被 ensure_autostart 写回来。
#[cfg(windows)]
fn set_autostart(on: bool) -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if on {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                logerr!("[warn] current_exe failed, autostart not set: {e}");
                return false;
            }
        };
        // 开机自启走 --tray：只起托盘 + 内核，不弹面板窗口。
        // 用户从托盘左键随时可唤出面板；手动双击 exe 仍然正常显示窗口。
        let cmd = format!("\"{}\" --tray", exe.display());
        match hkcu.create_subkey(RUN_PATH) {
            Ok((key, _)) => match key.set_value(RUN_NAME, &cmd) {
                Ok(()) => {
                    match std::fs::remove_file(NO_AUTOSTART) {
                        Ok(()) => logln!("[info] autostart marker removed"),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => logerr!("[warn] remove autostart marker failed: {e}"),
                    }
                    logln!("[info] autostart ON -> {cmd}");
                    true
                }
                Err(e) => {
                    logerr!("[error] write autostart failed: {e}");
                    false
                }
            },
            Err(e) => {
                logerr!("[error] open Run key failed: {e}");
                false
            }
        }
    } else {
        if let Ok(key) = hkcu.open_subkey_with_flags(RUN_PATH, KEY_SET_VALUE) {
            match key.delete_value(RUN_NAME) {
                Ok(()) => logln!("[info] autostart value deleted"),
                Err(e) => logerr!("[warn] delete autostart value failed: {e}"),
            }
        } else {
            logerr!("[warn] open Run key for delete failed");
        }
        match std::fs::write(NO_AUTOSTART, b"autostart disabled from weir UI\n") {
            Ok(()) => logln!("[info] autostart marker written -> autostart OFF"),
            Err(e) => logerr!("[error] write autostart marker failed: {e}"),
        }
        true
    }
}

/// 开机自启：异常退出（强杀/崩溃）时进程内清理来不及跑，
/// 下次登录由 weir 自己检测并清理残留代理。
#[cfg(windows)]
fn ensure_autostart() {
    if !autostart_enabled() {
        logln!("[info] autostart is off (marker {NO_AUTOSTART} or no Run value)");
        return;
    }
    // 已启用：重写一次，修正 exe 被移动后的旧路径
    set_autostart(true);
}

// ---------- 内核与 API ----------

fn port_open() -> bool {
    let addr = match PROXY_ADDR.parse() {
        Ok(a) => a,
        Err(e) => {
            logerr!("[error] bad addr: {e}");
            return false;
        }
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

/// 7890 可连不等于内核在线：别的程序占端口时也会误判。
/// 额外要求 9090 控制端口可连，避免把代理开到一个假的 7890 上。
/// quiet 版供后台探针每秒调用，不打印——否则日志会被轮询噪音淹没。
fn kernel_online_quiet() -> bool {
    if !port_open() {
        return false;
    }
    match API_ADDR.parse::<std::net::SocketAddr>() {
        Ok(a) => TcpStream::connect_timeout(&a, Duration::from_millis(200)).is_ok(),
        Err(e) => {
            logerr!("[error] bad api addr: {e}");
            false
        }
    }
}

fn kernel_online() -> bool {
    if !port_open() {
        logln!("[info] kernel check: proxy port {PROXY_ADDR} not reachable");
        return false;
    }
    let addr = match API_ADDR.parse() {
        Ok(a) => a,
        Err(e) => {
            logerr!("[error] bad api addr: {e}");
            return false;
        }
    };
    let ok = TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok();
    if !ok {
        logerr!("[warn] port {PROXY_ADDR} open but {API_ADDR} closed: possible port hijack or dead kernel");
    }
    ok
}

#[cfg(windows)]
fn start_kernel() {
    let mut cmd = Command::new(EXE);
    cmd.args(["-d", DIR, "-f", CFG]);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.stdin(Stdio::null());
    cmd.current_dir(DIR);
    match File::create(LOG_OUT) {
        Ok(f) => {
            cmd.stdout(Stdio::from(f));
        }
        Err(e) => logerr!("[warn] cannot open out log: {e}"),
    }
    match File::create(LOG_ERR) {
        Ok(f) => {
            cmd.stderr(Stdio::from(f));
        }
        Err(e) => logerr!("[warn] cannot open err log: {e}"),
    }
    match cmd.spawn() {
        Ok(child) => logln!("[info] kernel spawned pid={}", child.id()),
        Err(e) => logerr!("[error] spawn kernel failed: {e}"),
    }
}

#[cfg(windows)]
fn kill_kernel() {
    let mut cmd = Command::new(TASKKILL);
    cmd.args(["/F", "/IM", "mihomo-windows-amd64-compatible.exe"]);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    match cmd.status() {
        Ok(s) => {
            logln!("[info] taskkill status={s}");
            if port_open() {
                logerr!("[warn] proxy port still open right after taskkill (may need a moment)");
            }
        }
        Err(e) => logerr!("[warn] taskkill failed: {e}"),
    }
}

// ---------- 内核后台任务（UI 线程零等待） ----------

#[derive(Clone, Copy, Debug)]
enum KernelJob {
    Start,                    // 启动阶段拉起内核，不自动开代理
    EnableProxy,              // 用户点"接管"：内核就绪后开代理
    Restart { restore: bool }, // 重启内核，就绪后按之前状态恢复代理
}

struct KernelDone {
    job: KernelJob,
    ready: bool,
}

/// 在后台线程启动/重启内核并轮询就绪，完成后通过 channel 通知 UI。
/// 所有 sleep 都发生在这里，UI 线程不会被阻塞。
fn run_kernel_job(job: KernelJob, tx: Sender<KernelDone>) {
    match job {
        KernelJob::Restart { .. } => {
            // 先撤掉自己的代理（只改开关，不消费快照），避免 UI 看门狗在
            // 内核空窗期抢先 restore_proxy() 把原始配置快照用掉。
            if proxy_is_ours() {
                set_proxy(false);
                logln!("[info] background: proxy temporarily off for restart");
            }
            logln!("[info] background: killing kernel");
            kill_kernel();
            thread::sleep(Duration::from_millis(400));
            logln!("[info] background: spawning kernel");
            start_kernel();
        }
        _ => {
            if !port_open() {
                logln!("[info] background: spawning kernel");
                start_kernel();
            } else {
                logln!("[info] background: kernel already listening, skip spawn");
            }
        }
    }
    let mut ready = false;
    for i in 0..60 {
        if kernel_online() {
            logln!("[info] background: kernel ready after {}ms", i * 250);
            ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    if !ready {
        logerr!("[error] background: kernel not ready within 15000ms");
    }
    if let Err(e) = tx.send(KernelDone { job, ready }) {
        logerr!("[error] send kernel result failed: {e}");
    }
}

// ---------- 后台状态探针 ----------

/// UI 线程只读这份快照，不自己发网络请求。
/// 内核排查期间的一次 TCP 探测最坏要 200ms，放在 UI 线程就是每秒卡一次。
#[derive(Clone, PartialEq, Default)]
struct Probe {
    kernel: bool,
    proxy_on: bool,
    mode: String,
    /// 后台每 30 秒探一次隧道真实可用性；None = 还没测或上次失败
    warp_ms: Option<u64>,
}

fn spawn_probe(ctx: egui::Context, probe: Arc<Mutex<Probe>>) {
    thread::spawn(move || {
        logln!("[info] probe thread started");
        let mut last = Probe::default();
        let mut stable_rounds = 0u32;
        loop {
            let kernel = kernel_online_quiet();
            let proxy_on = proxy_enabled();
            let mode = if kernel {
                api_mode().unwrap_or_else(|| "rule".to_string())
            } else {
                "rule".to_string()
            };
            let cur = Probe {
                kernel,
                proxy_on,
                mode,
                warp_ms: probe.lock().ok().and_then(|g| g.warp_ms),
            };
            if let Ok(mut g) = probe.lock() {
                *g = cur.clone();
            }
            if cur != last {
                logln!(
                    "[info] probe change: kernel={} proxy={} mode={}",
                    cur.kernel, cur.proxy_on, cur.mode
                );
                ctx.request_repaint();
                last = cur;
                stable_rounds = 0;
            } else {
                stable_rounds = stable_rounds.saturating_add(1);
            }
            // 刚变化时快跑（尽快让界面稳定），连续稳定后放慢，减少空转开销
            let sleep_ms = if stable_rounds >= 3 { 3000 } else { 800 };
            thread::sleep(Duration::from_millis(sleep_ms));
        }
    });
}

/// 独立线程，每 30 秒经 mihomo API 真打一次隧道，判断 WARP 是否还活着。
/// 隧道静默失效时 UI 会立刻显示"通道异常"，而不是等用户自己发现打不开网页。
fn spawn_warp_health(ctx: egui::Context, probe: Arc<Mutex<Probe>>) {
    thread::spawn(move || {
        logln!("[info] warp health thread started");
        loop {
            thread::sleep(Duration::from_secs(30));
            let active = probe
                .lock()
                .map(|g| g.kernel && g.proxy_on)
                .unwrap_or(false);
            if !active {
                continue;
            }
            let ms = api_delay().ok();
            if let Ok(mut g) = probe.lock() {
                g.warp_ms = ms;
            }
            match ms {
                Some(d) => logln!("[info] warp health: {} ms", d),
                None => logerr!("[warn] warp health: delay probe failed, tunnel likely dead"),
            }
            ctx.request_repaint();
        }
    });
}

fn http_request(
    method: &str,
    path: &str,
    body: Option<&str>,
    read_ms: u64,
) -> Option<String> {
    let addr = match API_ADDR.parse() {
        Ok(a) => a,
        Err(e) => {
            logerr!("[error] bad api addr: {e}");
            return None;
        }
    };
    let mut s = match TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
        Ok(s) => s,
        Err(e) => {
            logerr!("[warn] api {API_ADDR} unreachable: {e}");
            return None;
        }
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(read_ms)));
    let req = match body {
        Some(b) => format!(
            "{method} {path} HTTP/1.1\r\nHost: {API_ADDR}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
            b.len()
        ),
        None => format!("{method} {path} HTTP/1.1\r\nHost: {API_ADDR}\r\nConnection: close\r\n\r\n"),
    };
    if let Err(e) = s.write_all(req.as_bytes()) {
        logerr!("[warn] http write failed: {e}");
        return None;
    }
    let mut raw = String::new();
    if let Err(e) = s.read_to_string(&mut raw) {
        logerr!("[warn] http read failed: {e}");
        return None;
    }
    let p = match raw.find("\r\n\r\n") {
        Some(p) => p,
        None => {
            logerr!("[warn] api response has no header separator: {raw:?}");
            return None;
        }
    };
    let status_line = raw.lines().next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&code) {
        logerr!("[warn] api {method} {path} -> {status_line}");
        return None;
    }
    Some(raw[p + 4..].to_string())
}

fn api_mode() -> Option<String> {
    let body = http_request("GET", "/configs", None, 600)?;
    let json: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            logerr!("[warn] api /configs bad json: {e}");
            return None;
        }
    };
    match json.get("mode").and_then(|m| m.as_str()) {
        Some(s) => Some(s.to_string()),
        None => {
            logerr!("[warn] api /configs has no string field 'mode'");
            None
        }
    }
}

fn api_set_mode(mode: &str) -> bool {
    let body = format!("{{\"mode\":\"{mode}\"}}");
    let ok = http_request("PATCH", "/configs", Some(&body), 1500).is_some();
    if !ok {
        logerr!("[warn] api_set_mode({mode}) failed");
    }
    ok
}

fn api_delay() -> Result<u64, String> {
    // 必须选一条走 gfw/proxy 规则、经由 WARP 的真实域名：
    // gstatic 命中 direct 规则集走 DIRECT，拿它探测会把"国内直连抖动"误报成"隧道死了"。
    let path = "/proxies/WARP/delay?timeout=9000&url=https%3A%2F%2Fgithub.com";
    let body = http_request("GET", path, None, 13_000).ok_or("api unreachable")?;
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("bad json: {e}"))?;
    match json.get("delay").and_then(|d| d.as_u64()) {
        Some(d) => Ok(d),
        None => Err(json
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("delay timeout")
            .to_string()),
    }
}

// ---------- 中文字体 ----------

#[cfg(windows)]
fn setup_cjk_fonts(ctx: &egui::Context) {
    // 优先选体积小的单一 TTF；msyh.ttc 有 19MB，会把常驻内存顶上去
    let candidates: [&str; 5] = [
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\Deng.ttf",
        r"C:\Windows\Fonts\msyhl.ttc",
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simsun.ttc",
    ];
    let mut picked: Option<(&str, Vec<u8>, u64)> = None;
    for path in candidates {
        match std::fs::metadata(path) {
            Ok(meta) => match std::fs::read(path) {
                Ok(data) => {
                    logln!(
                        "[info] cjk font candidate: {path} ({} bytes)",
                        meta.len()
                    );
                    picked = Some((path, data, meta.len()));
                    break;
                }
                Err(e) => logerr!("[warn] cjk font {path} read failed: {e}"),
            },
            Err(e) => logerr!("[warn] cjk font {path} missing: {e}"),
        }
    }

    let Some((path, data, size)) = picked else {
        logerr!("[error] no CJK font found; UI text will render as tofu");
        return;
    };

    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "cjk".to_owned(),
        std::sync::Arc::new(egui::FontData::from_owned(data)),
    );
    // 清掉 egui 自带的拉丁/emoji 字体，只保留 CJK（它同时含拉丁字形），省一份字体缓存
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.clear();
            list.push("cjk".to_owned());
        }
    }
    ctx.set_fonts(fonts);

    logln!("[info] cjk font installed from {path} ({size} bytes), default latin families dropped");
}

// ---------- 托盘图标位图 ----------

fn make_icon(rgb: [u8; 3]) -> Option<Icon> {
    let size: u32 = 32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let d = (dx * dx + dy * dy).sqrt();
            let i = ((y * size + x) * 4) as usize;
            if d <= 12.0 {
                rgba[i] = rgb[0];
                rgba[i + 1] = rgb[1];
                rgba[i + 2] = rgb[2];
                rgba[i + 3] = 255;
            } else if d <= 14.4 {
                rgba[i] = 255;
                rgba[i + 1] = 255;
                rgba[i + 2] = 255;
                rgba[i + 3] = 255;
            }
        }
    }
    match Icon::from_rgba(rgba, size, size) {
        Ok(i) => Some(i),
        Err(e) => {
            logerr!("[error] build tray icon failed: {e}");
            None
        }
    }
}

// ---------- 应用 ----------

struct TrayIds {
    show: MenuId,
    toggle: MenuId,
    rule: MenuId,
    global_mode: MenuId,
    delay: MenuId,
    restart: MenuId,
    autostart: MenuId,
    emergency: MenuId,
    quit: MenuId,
}

/// 需要动态改文字 / 勾选状态的菜单项句柄
struct TrayHandles {
    toggle: MenuItem,
    rule: CheckMenuItem,
    global_mode: CheckMenuItem,
    autostart: CheckMenuItem,
}

/// 托盘事件由独立线程搬运：主线程只在有事件时被叫醒，
/// 于是静态界面可以完全不重绘，托盘点击又不会等下一轮兜底轮询。
#[derive(Default)]
struct TrayQueue {
    menu: Mutex<Vec<MenuEvent>>,
    icon: Mutex<Vec<TrayIconEvent>>,
}

fn spawn_tray_pump(ctx: egui::Context, q: Arc<TrayQueue>) {
    thread::spawn(move || {
        logln!("[info] tray pump thread started");
        loop {
            let mut got = false;
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                if let Ok(mut v) = q.menu.lock() {
                    v.push(ev);
                }
                got = true;
            }
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                if let Ok(mut v) = q.icon.lock() {
                    v.push(ev);
                }
                got = true;
            }
            if got {
                ctx.request_repaint();
            }
            thread::sleep(Duration::from_millis(200));
        }
    });
}

struct App {
    tray: Option<TrayIcon>,
    ids: Option<TrayIds>,
    handles: Option<TrayHandles>,
    tray_q: Arc<TrayQueue>,
    tray_pump: bool,
    icon_state: u8,

    kernel: bool,
    proxy_on: bool,
    mode: String,
    delay: Option<u64>,
    msg: String,
    autostart: bool,

    last_refresh: Instant,
    delay_rx: Option<Receiver<Result<u64, String>>>,
    fetch_rx: Option<Receiver<Result<String, String>>>,
    kernel_rx: Option<Receiver<KernelDone>>,
    kernel_busy: bool,
    probe: Arc<Mutex<Probe>>,
    probe_started: bool,
    fonts_ready: bool,
    quitting: bool,
    hidden_at: Option<Instant>,
    trimmed: bool,
    /// 显示面板后短暂忽略 close_requested —— 窗口系统里可能残留旧的 close 事件，
    /// 不忽略会导致面板刚显示就又被隐藏（"关闭窗口不行"的根因）。
    suppress_close_until: Instant,
    /// --tray 启动时，构造期 with_visible(false) 可能未落地；
    /// 第一帧再补发一次 Visible(false)，确保窗口真的不可见。
    initial_hide_pending: bool,
}

impl App {
    /// start_hidden=true 时（开机自启 --tray），窗口创建即为隐藏态，
    /// 只有托盘图标和后台服务，不弹面板。
    fn new(start_hidden: bool) -> Self {
        logln!("[info] app start, dir={DIR}, start_hidden={start_hidden}");
        ensure_autostart();
        let mut app = Self {
            tray: None,
            ids: None,
            handles: None,
            tray_q: Arc::new(TrayQueue::default()),
            tray_pump: false,
            icon_state: 255,
            kernel: false,
            proxy_on: false,
            mode: "rule".to_string(),
            delay: None,
            msg: String::new(),
            autostart: autostart_enabled(),
            last_refresh: Instant::now(),
            delay_rx: None,
            fetch_rx: None,
            kernel_rx: None,
            kernel_busy: false,
            probe: Arc::new(Mutex::new(Probe::default())),
            probe_started: false,
            fonts_ready: false,
            quitting: false,
            hidden_at: if start_hidden { Some(Instant::now()) } else { None },
            trimmed: false,
            suppress_close_until: Instant::now(),
            initial_hide_pending: start_hidden,
        };
        // 先清残留代理，再拉内核：不能出现"代理开着但端口没人"的窗口
        if proxy_enabled() && !port_open() && proxy_is_ours() {
            logerr!("[error] stale proxy at startup: enabled but {PROXY_ADDR} has no listener");
            restore_proxy();
            app.msg = "检测到残留系统代理，已自动清理".to_string();
        }
        if !port_open() {
            logln!("[info] kernel not reachable, spawning in background");
            app.spawn_kernel(KernelJob::Start);
        } else {
            logln!("[info] kernel already listening");
        }
        // 不再在启动路径做同步探测：那会把窗口创建拖后最多 1.5 秒，
        // 状态交给后台探针，窗口先出来。
        app
    }

    fn spawn_kernel(&mut self, job: KernelJob) {
        if self.kernel_busy {
            logerr!("[warn] kernel job already running, ignoring {job:?}");
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.kernel_rx = Some(rx);
        self.kernel_busy = true;
        thread::spawn(move || run_kernel_job(job, tx));
    }

    fn poll_kernel(&mut self) {
        let Some(rx) = &self.kernel_rx else { return };
        match rx.try_recv() {
            Ok(done) => {
                self.kernel_rx = None;
                self.kernel_busy = false;
                match done.job {
                    KernelJob::Start => {
                        if done.ready {
                            logln!("[info] kernel ready (startup)");
                        } else {
                            self.msg = "内核启动失败，点「重启内核」重试".to_string();
                        }
                    }
                    KernelJob::EnableProxy => {
                        if done.ready {
                            set_proxy(true);
                            self.msg = "系统代理已开启".to_string();
                        } else {
                            self.msg = "内核未就绪，无法开启".to_string();
                        }
                    }
                    KernelJob::Restart { restore } => {
                        if done.ready {
                            if restore && !proxy_enabled() {
                                logln!("[info] re-enabling proxy after restart");
                                set_proxy(true);
                            }
                            self.msg = "内核已重启".to_string();
                        } else {
                            self.msg = "内核启动失败，代理未开启".to_string();
                        }
                    }
                }
                self.refresh();
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                logerr!("[error] kernel worker disconnected without result");
                self.kernel_rx = None;
                self.kernel_busy = false;
            }
        }
    }

    fn refresh(&mut self) {
        // 只读后台上游快照；本函数不再发任何网络请求
        let p = match self.probe.lock() {
            Ok(g) => g.clone(),
            Err(e) => {
                logerr!("[error] probe mutex poisoned: {e}");
                return;
            }
        };
        self.kernel = p.kernel;
        // 代理开关以注册表为唯一真源：探针的 proxy_on 只用来判断"有没有变化"，
        // 界面一律读实时值，避免内核就绪后短暂闪回未接管。
        self.proxy_on = proxy_enabled();
        // 只接受合法模式值，避免 API 返回意外字符串时两个 radio 都不选中
        if p.mode == "rule" || p.mode == "global" {
            self.mode = p.mode;
        }
        // 运行期看门狗：内核死了就把自己的代理收回来，否则全网走死端口。
        // 内核任务在跑（重启中）不算死，避免自家人打自家人。
        if self.proxy_on && !self.kernel && !self.kernel_busy && proxy_is_ours() {
            logerr!("[error] kernel lost while proxy is on -> restoring proxy settings");
            restore_proxy();
            self.proxy_on = proxy_enabled();
            self.msg = "内核丢失，已自动关闭系统代理（防止断网）".to_string();
        }
        self.update_icon();
        self.sync_tray_menu();
    }

    fn update_icon(&mut self) {
        let state: u8 = if !self.kernel {
            0
        } else if self.proxy_on {
            1
        } else {
            2
        };
        if state == self.icon_state {
            return;
        }
        let rgb = match state {
            1 => [64u8, 200, 120],
            2 => [240u8, 190, 70],
            _ => [150u8, 150, 150],
        };
        if let Some(icon) = make_icon(rgb) {
            if let Some(t) = &mut self.tray {
                if let Err(e) = t.set_icon(Some(icon)) {
                    logerr!("[warn] set tray icon failed: {e}");
                }
            }
        }
        self.icon_state = state;
    }

    fn ensure_tray(&mut self) {
        if self.tray.is_some() {
            return;
        }
        let menu = Menu::new();
        let show_item = MenuItem::new("显示面板", true, None);
        let toggle_item = MenuItem::new("接管流量", true, None);
        let rule_item = CheckMenuItem::new("规则分流", true, self.mode == "rule", None);
        let global_item = CheckMenuItem::new("全局隧道", true, self.mode == "global", None);
        let delay_item = MenuItem::new("WARP 测速", true, None);
        let restart_item = MenuItem::new("重启内核", true, None);
        let autostart_item = CheckMenuItem::new("开机自启", true, self.autostart, None);
        let emergency_item = MenuItem::new("紧急恢复网络（撤 TUN/代理）", true, None);
        let quit_item = MenuItem::new("退出 weir", true, None);
        let sep1 = PredefinedMenuItem::separator();
        let sep2 = PredefinedMenuItem::separator();
        let sep3 = PredefinedMenuItem::separator();
        if let Err(e) = menu.append_items(&[
            &show_item,
            &sep1,
            &toggle_item,
            &rule_item,
            &global_item,
            &sep2,
            &delay_item,
            &restart_item,
            &autostart_item,
            &sep3,
            &emergency_item,
            &quit_item,
        ]) {
            logerr!("[error] append menu failed: {e}");
        }
        let icon = make_icon([150, 150, 150]);
        let mut builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            // tray-icon 0.27 默认左右键都弹菜单（lib.rs:301）；左键只唤出面板
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true)
            .with_tooltip("weir · 左键面板 / 右键菜单");
        if let Some(i) = icon {
            builder = builder.with_icon(i);
        }
        match builder.build() {
            Ok(t) => {
                self.ids = Some(TrayIds {
                    show: show_item.id().clone(),
                    toggle: toggle_item.id().clone(),
                    rule: rule_item.id().clone(),
                    global_mode: global_item.id().clone(),
                    delay: delay_item.id().clone(),
                    restart: restart_item.id().clone(),
                    autostart: autostart_item.id().clone(),
                    emergency: emergency_item.id().clone(),
                    quit: quit_item.id().clone(),
                });
                self.handles = Some(TrayHandles {
                    toggle: toggle_item,
                    rule: rule_item,
                    global_mode: global_item,
                    autostart: autostart_item,
                });
                self.tray = Some(t);
                self.icon_state = 255;
                self.update_icon();
                self.sync_tray_menu();
                logln!("[info] tray icon created");
            }
            Err(e) => {
                logerr!("[error] tray creation failed: {e}");
                self.msg = format!("托盘创建失败: {e}");
            }
        }
    }

    /// 把内核/代理/模式/自启状态同步到托盘菜单的文字与勾选
    fn sync_tray_menu(&mut self) {
        let Some(h) = &self.handles else { return };
        let label = if self.proxy_on { "停止接管" } else { "接管流量" };
        h.toggle.set_text(label);
        h.rule.set_checked(self.mode == "rule");
        h.global_mode.set_checked(self.mode == "global");
        h.autostart.set_checked(self.autostart);
    }

    fn show_panel(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        self.hidden_at = None;
        self.trimmed = false;
        self.suppress_close_until = Instant::now() + Duration::from_millis(500);
    }

    fn poll_tray(&mut self, ctx: &egui::Context) {
        let menu_events: Vec<MenuEvent> = match self.tray_q.menu.lock() {
            Ok(mut v) => std::mem::take(&mut *v),
            Err(e) => {
                logerr!("[error] tray queue poisoned: {e}");
                Vec::new()
            }
        };
        for ev in menu_events {
            let Some(ids) = &self.ids else { continue };
            if ev.id == ids.quit {
                logln!("[info] quit from tray");
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                // 窗口隐藏时 repaint 间隔是 5s，不等下一轮兜底唤醒
                ctx.request_repaint();
            } else if ev.id == ids.show {
                self.show_panel(ctx);
            } else if ev.id == ids.toggle {
                self.toggle_proxy();
            } else if ev.id == ids.rule {
                self.switch_mode("rule");
            } else if ev.id == ids.global_mode {
                self.switch_mode("global");
            } else if ev.id == ids.delay {
                self.start_delay_test();
            } else if ev.id == ids.restart {
                self.request_restart();
            } else if ev.id == ids.autostart {
                self.toggle_autostart();
            } else if ev.id == ids.emergency {
                logerr!("[error] emergency network restore from tray");
                restore_proxy();
                self.msg = "已紧急恢复网络（代理/TUN 已撤销）".to_string();
                self.refresh();
            }
        }
        let icon_events: Vec<TrayIconEvent> = match self.tray_q.icon.lock() {
            Ok(mut v) => std::mem::take(&mut *v),
            Err(e) => {
                logerr!("[error] tray icon queue poisoned: {e}");
                Vec::new()
            }
        };
        for ev in icon_events {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                self.show_panel(ctx);
            }
        }
    }

    fn toggle_autostart(&mut self) {
        let want = !self.autostart;
        if set_autostart(want) {
            self.autostart = want;
            self.msg = if want {
                "开机自启已开启".to_string()
            } else {
                "开机自启已关闭".to_string()
            };
        } else {
            self.msg = "开机自启设置失败，详见 weir.log".to_string();
        }
        self.sync_tray_menu();
    }

    fn switch_mode(&mut self, mode: &str) {
        if self.mode == mode {
            self.sync_tray_menu();
            return;
        }
        if api_set_mode(mode) {
            apply_mode(mode);
            self.mode = mode.to_string();
            self.msg = if mode == "global" {
                "已切到全局隧道".to_string()
            } else {
                "已切到规则分流".to_string()
            };
            logln!("[info] mode switched to {mode}");
        } else {
            self.msg = "切换失败：内核未响应".to_string();
            logerr!("[error] mode switch to {mode} failed");
        }
        self.sync_tray_menu();
    }

    fn request_restart(&mut self) {
        if self.kernel_busy {
            logerr!("[warn] kernel job running, restart ignored");
            self.msg = "内核正在启动，请稍候".to_string();
            return;
        }
        let was_ours = proxy_enabled() && proxy_is_ours();
        self.msg = "内核重启中…".to_string();
        self.spawn_kernel(KernelJob::Restart { restore: was_ours });
    }

    fn toggle_proxy(&mut self) {
        if proxy_enabled() {
            if proxy_is_ours() {
                logln!("[info] proxy off requested -> restore original settings");
                restore_proxy();
                self.msg = "系统代理已关闭，原有配置已恢复".to_string();
            } else {
                logerr!("[warn] refusing to disable a proxy not owned by weir");
                self.msg = "系统代理不是 weir 设置的，未改动".to_string();
            }
        } else if self.kernel_busy {
            logerr!("[warn] kernel job running, proxy enable queued after it");
            self.msg = "内核正在启动，请稍候再点接管".to_string();
        } else if self.kernel {
            set_proxy(true);
            self.msg = "系统代理已开启".to_string();
        } else {
            self.msg = "内核启动中，就绪后自动接管…".to_string();
            self.spawn_kernel(KernelJob::EnableProxy);
        }
        // 状态写完立刻反映到界面，不等后台探针那一轮
        self.proxy_on = proxy_enabled();
        self.update_icon();
        self.sync_tray_menu(); // 托盘「接管/停止接管」文字也要立刻跟着变
    }

    fn start_delay_test(&mut self) {
        if self.delay_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.delay_rx = Some(rx);
        self.msg = "正在测速…".to_string();
        thread::spawn(move || {
            let r = api_delay();
            let _ = tx.send(r);
        });
    }

    fn status_color(&self) -> egui::Color32 {
        if !self.kernel {
            COLOR_OFF
        } else if self.proxy_on {
            COLOR_ON
        } else {
            COLOR_WARN
        }
    }

    fn status_text(&self) -> String {
        if self.kernel_busy {
            "内核启动/重启中，界面不会卡住".to_string()
        } else if !self.kernel {
            "内核未运行".to_string()
        } else if !self.proxy_on {
            "未接管：系统流量不经过 weir".to_string()
        } else if self.mode == "global" {
            "全局隧道：所有流量都经 WARP".to_string()
        } else {
            "分流中：国内直连，被墙的走 WARP".to_string()
        }
    }

    fn mode_hint(&self) -> &'static str {
        if self.mode == "global" {
            "所有流量（含国内站点）都从 WARP 出去，适合临时统一出口"
        } else {
            "国内直连网络，只有被墙或被限制的域名走 WARP"
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            let c = self.status_color();
            ui.colored_label(c, "●");
            ui.heading(if self.proxy_on { "已接管" } else { "未接管" });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.proxy_on { "停止接管" } else { "接管流量" };
                if ui
                    .add_sized([92.0, 30.0], egui::Button::new(label))
                    .clicked()
                {
                    self.toggle_proxy();
                }
            });
        });

        ui.add_space(2.0);
        ui.colored_label(COLOR_OFF, self.status_text());

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(10.0);

        ui.label("模式");
        ui.add_space(4.0);
        // 用内存 radio 状态而非即时返回值：egui 同一帧内两个 radio 都可能
        // 因布局变化收到 clicked，之前用 picked+if 会出现"两个都选/都不选"。
        let mut picked = self.mode.clone();
        ui.horizontal(|ui| {
            ui.radio_value(&mut picked, "rule".to_string(), "规则分流");
            ui.radio_value(&mut picked, "global".to_string(), "全局隧道");
        });
        if picked != self.mode {
            // 统一走 switch_mode（与托盘菜单同一路径），立即更新 self.mode
            self.switch_mode(&picked);
        }
        ui.add_space(2.0);
        ui.small(self.mode_hint());

        ui.add_space(6.0);
        let (probed, probed_on) = self
            .probe
            .lock()
            .map(|g| (g.warp_ms, g.proxy_on))
            .unwrap_or((None, false));
        let shown_delay = self.delay.or(probed);
        ui.horizontal(|ui| {
            ui.label("WARP 延迟");
            ui.add_space(6.0);
            match shown_delay {
                Some(d) => {
                    let c = if d < 2500 {
                        COLOR_ON
                    } else if d < 6000 {
                        COLOR_WARN
                    } else {
                        egui::Color32::from_rgb(220, 100, 90)
                    };
                    ui.colored_label(c, format!("{d} ms"));
                }
                None if probed_on => {
                    ui.colored_label(egui::Color32::from_rgb(220, 100, 90), "通道异常");
                }
                None => {
                    ui.colored_label(COLOR_OFF, "未测");
                }
            }
            if ui
                .add_enabled(self.delay_rx.is_none(), egui::Button::new("测速"))
                .clicked()
            {
                self.start_delay_test();
            }
        });

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            if ui.button("重启内核").clicked() {
                self.request_restart();
            }
            if ui.button("获取内核").clicked() && self.fetch_rx.is_none() {
                self.msg = "正在从官方源下载 mihomo（MIT）…".to_string();
                self.fetch_rx = Some(spawn_fetch_assets());
            }
            if ui.button("打开配置").clicked() {
                if let Err(e) = Command::new(NOTEPAD).arg(CFG).spawn() {
                    logerr!("[error] open config failed: {e}");
                }
            }
            if ui.button("打开日志").clicked() {
                if let Err(e) = Command::new(NOTEPAD).arg(LOG_OUT).spawn() {
                    logerr!("[error] open log failed: {e}");
                }
            }
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label("内核");
            ui.colored_label(
                if self.kernel { COLOR_ON } else { COLOR_OFF },
                if self.kernel { "在线" } else { "离线" },
            );
            ui.add_space(12.0);
            ui.label("接管");
            ui.colored_label(
                if self.proxy_on { COLOR_ON } else { COLOR_OFF },
                if self.proxy_on { "开" } else { "关" },
            );
            ui.add_space(12.0);
            let mut auto = self.autostart;
            if ui.checkbox(&mut auto, "开机自启").changed() {
                if set_autostart(auto) {
                    self.autostart = auto;
                    self.msg = if auto {
                        "开机自启已开启".to_string()
                    } else {
                        "开机自启已关闭".to_string()
                    };
                } else {
                    self.autostart = autostart_enabled();
                    self.msg = "开机自启设置失败，详见 weir.log".to_string();
                }
                self.sync_tray_menu();
            }
        });

        ui.add_space(8.0);
        if !self.msg.is_empty() {
            ui.colored_label(egui::Color32::from_rgb(160, 180, 210), &self.msg);
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
            if ui.small_button("退出程序").clicked() {
                logln!("[info] quit from panel button");
                self.quitting = true;
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                ui.ctx().request_repaint();
            }
        });
    }

    fn frame_ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.initial_hide_pending {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.initial_hide_pending = false;
            logln!("[info] first-frame hide applied (--tray)");
        }
        if !self.fonts_ready {
            setup_cjk_fonts(&ctx);
            self.fonts_ready = true;
        }
        self.ensure_tray();
        if !self.tray_pump {
            self.tray_pump = true;
            spawn_tray_pump(ctx.clone(), self.tray_q.clone());
        }
        self.poll_tray(&ctx);
        self.poll_kernel();

        if !self.probe_started {
            self.probe_started = true;
            spawn_probe(ctx.clone(), self.probe.clone());
            spawn_warp_health(ctx.clone(), self.probe.clone());
        }

        if self.last_refresh.elapsed() > Duration::from_millis(1000) {
            self.refresh();
            self.last_refresh = Instant::now();
        }

        if let Some(rx) = &self.delay_rx {
            match rx.try_recv() {
                Ok(Ok(d)) => {
                    self.delay = Some(d);
                    self.msg = format!("延迟 {d} ms");
                    self.delay_rx = None;
                }
                Ok(Err(e)) => {
                    self.delay = None;
                    self.msg = format!("测速失败: {e}");
                    self.delay_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.delay_rx = None;
                }
            }
        }

        if let Some(rx) = &self.fetch_rx {
            match rx.try_recv() {
                Ok(Ok(msg)) => {
                    self.msg = msg;
                    self.fetch_rx = None;
                    ctx.request_repaint();
                }
                Ok(Err(e)) => {
                    self.msg = format!("获取失败：{e}");
                    self.fetch_rx = None;
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.fetch_rx = None;
                }
            }
        }

        // 关键：只要不是"真的要退出"，任何 close_requested 都必须：
        //   先 Visible(false) 真隐藏窗口，再 CancelClose 阻止 eframe 退出进程。
        // 不能依赖 hidden_at 判断"是否已隐藏"—— --tray 启动时 hidden_at 预置为 Some，
        // 但窗口可能仍可见（构造期 with_visible 未落地），此时点 X 只发 CancelClose
        // 会导致窗口关不掉。一律重发 Visible(false) 才可靠。
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.hidden_at.is_none() {
                self.hidden_at = Some(Instant::now());
                self.trimmed = false;
                logln!("[info] window hidden to tray (close request intercepted)");
            } else {
                logln!("[info] close_requested while already hidden -> re-hide + cancel");
            }
            self.msg = "已隐藏到托盘，右键托盘图标可退出".to_string();
        }

        // 隐藏 5 秒后回收一次工作集：此时窗口不可见，GL/图集页都是冷页
        if let Some(t) = self.hidden_at {
            if !self.trimmed && t.elapsed() > Duration::from_secs(5) {
                trim_working_set();
                self.trimmed = true;
            }
        }

        egui::CentralPanel::default().show(ui, |ui| {
            self.draw(ui);
        });

        // 兜底唤醒只做最后一道保险：状态变化由探针线程通知，托盘事件由 pump 线程通知，
        // 静态界面可以完全不重绘（CPU 接近 0）。
        let interval = if self.kernel_busy {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(5)
        };
        ctx.request_repaint_after(interval);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        logln!("[info] app exiting: cleanup start");
        if Path::new(SNAPSHOT).exists() || proxy_is_ours() {
            logln!("[info] cleanup: restoring proxy settings");
            restore_proxy();
        } else {
            logln!("[info] cleanup: proxy not owned by weir, left untouched");
        }
        logln!("[info] cleanup: stopping kernel");
        kill_kernel();
        cleanup_gui_instance();
        logln!("[info] app exiting: cleanup done");
    }
}

fn main() -> eframe::Result {
    if std::env::args().any(|a| a == "--watchdog") {
        std::process::exit(watchdog_once());
    }
    logln!("[info] weir starting");
    // Wayland 下 winit 0.30 的 set_visible 是空实现（"Not possible on Wayland"），
    // 导致「关窗隐藏到托盘」完全失效：窗口根本不隐藏。
    // 强制走 XWayland：X11 后端完整支持 Visible(false/true)，托盘 ksni 走 D-Bus 不受影响。
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            // SAFETY: 单线程启动阶段修改，此时没有其他线程读取环境变量
            unsafe { std::env::remove_var("WAYLAND_DISPLAY") };
            logln!("[info] unset WAYLAND_DISPLAY -> use XWayland (hide-to-tray requires X11)");
        }
    }
    platform_gui_init();
    if !acquire_single_instance() {
        return Ok(());
    }
    // --tray：开机自启用。窗口创建即隐藏，只有托盘 + 后台服务，不弹面板。
    // 手动双击 exe 不带此参数，正常显示窗口。
    let start_hidden = std::env::args().any(|a| a == "--tray");
    if start_hidden {
        logln!("[info] --tray: start with hidden window (tray only)");
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([460.0, 330.0])
        .with_min_inner_size([420.0, 300.0])
        .with_title("weir · 分流控制台");
    if start_hidden {
        viewport = viewport.with_visible(false);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let mut app = App::new(start_hidden);
    eframe::run_ui_native("weir · 分流控制台", options, move |ui, frame| {
        app.frame_ui(ui, frame);
    })
}
