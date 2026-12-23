//! PDMUpdateManager：独立的升级程序（替代 UpdaterApp）。
//!
//! 用法：
//! - `PDMUpdateManager.exe <InstallerPath> <MainExePath>`：按指定安装包升级；
//! - `PDMUpdateManager.exe <MainExePath>`：未缓存安装包时自动从 GitHub 最新 Release 下载；
//! - 无参数（手动双击）：先扫描 `update_temp\*.msi`，没有缓存时同样自动从 GitHub 下载最新安装包，
//!   并尝试从注册表/同目录推断主程序路径。
//!
//! 流程与原版一致：关闭主程序 → 以管理员身份调用 msiexec 静默安装（失败后
//! 改用 `/passive` 重试）→ 清理安装包与临时目录 → 重启主程序。
#![windows_subsystem = "windows"]

use pdm_win::*;
use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, COLORREF, BOOL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{SetBkMode, SetTextColor, HDC, TRANSPARENT};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, TerminateProcess, WaitForSingleObject, INFINITE, PROCESS_TERMINATE,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, EnumWindows, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, SendMessageW, SetWindowLongPtrW, SetWindowPos, GWL_STYLE, GW_OWNER, HWND_TOPMOST, SWP_FRAMECHANGED,
    SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNORMAL, WM_CLOSE, WM_NCCREATE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
};

const MAIN_PROCESS_NAME: &str = "PDM tools";
const TEMP_DOWNLOAD_FOLDER: &str = "temp_updates";

const CLASS_NAME: &str = "PdmUpdaterWnd";
const WM_UPDATER_EVENT: u32 = WM_APP + 1;

const ID_CANCEL: usize = 201;
const ID_STATUS: usize = 202;
const ID_PROGRESS_LABEL: usize = 203;
const ID_BAR: usize = 204;

const PBM_SETPOS: u32 = 0x0402;
const PBM_SETRANGE32: u32 = 0x0406;

// ============================ 配置与参数 ============================

#[derive(Clone)]
struct UpdaterConfig {
    main_process_name: String,
    installer_path: String,
    main_exe_path: String,
    restart_after_update: bool,
}

impl Default for UpdaterConfig {
    fn default() -> Self {
        Self {
            main_process_name: MAIN_PROCESS_NAME.to_string(),
            installer_path: String::new(),
            main_exe_path: String::new(),
            restart_after_update: true,
        }
    }
}

fn startup_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn find_temp_msi(dir: &Path) -> Result<Option<PathBuf>, String> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let mut msi_files: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .map(|e| e.to_string_lossy().eq_ignore_ascii_case("msi"))
                    .unwrap_or(false)
            {
                msi_files.push(p);
            }
        }
    }
    match msi_files.len() {
        0 => Ok(None),
        1 => Ok(Some(msi_files.remove(0))),
        _ => Err("update_temp下有多个msi文件，请检查！".to_string()),
    }
}

/// 尝试推断主程序 exe 路径：优先注册表记录的安装目录，其次更新器同目录。
fn infer_main_exe_path() -> String {
    if let Some(dir) = get_previous_install_path() {
        let p = Path::new(&dir).join("PDM tools.exe");
        if p.is_file() {
            return p.to_string_lossy().to_string();
        }
    }
    let p = startup_dir().join("PDM tools.exe");
    if p.is_file() {
        return p.to_string_lossy().to_string();
    }
    String::new()
}

fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(".pdm_write_test");
    match OpenOptions::new().create(true).write(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 下载缓存目录：优先更新器同目录 `update_temp`；安装目录不可写时回退到
/// `%LOCALAPPDATA%\PDM tools\update_temp`（避免受限目录无法创建安装包）。
fn update_temp_dir() -> PathBuf {
    let primary = startup_dir().join("update_temp");
    if fs::create_dir_all(&primary).is_ok() && dir_writable(&primary) {
        return primary;
    }
    let fallback = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("PDM tools")
        .join("update_temp");
    let _ = fs::create_dir_all(&fallback);
    fallback
}

fn parse_arguments(args: &[String]) -> Option<UpdaterConfig> {
    let mut config = UpdaterConfig::default();
    if args.len() >= 2 {
        config.installer_path = args[0].clone();
        config.main_exe_path = args[1].clone();
        if !Path::new(&config.installer_path).exists() {
            msg_error(
                None,
                &format!("安装包不存在: {}", config.installer_path),
                "错误",
            );
            return None;
        }
        return Some(config);
    }

    // 单参数（主程序调用时传入 `<MainExePath>`）或无参数（手动双击）：
    // 先在 update_temp 下查找已有安装包；没有缓存时，随后由工作线程从
    // GitHub 最新 Release 下载 `.msi` 安装包。
    if args.len() == 1 {
        config.main_exe_path = args[0].clone();
    } else {
        config.main_exe_path = infer_main_exe_path();
    }
    let temp_updates_dir = update_temp_dir();
    match find_temp_msi(&temp_updates_dir) {
        Ok(Some(p)) => {
            config.installer_path = p.to_string_lossy().to_string();
            Some(config)
        }
        Ok(None) => Some(config),
        Err(msg) => {
            msg_error(None, &msg, "错误");
            None
        }
    }
}

// ============================ 工具函数 ============================

fn now_text() -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}/{:02}/{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

fn append_log(path: &Path, text: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(text.as_bytes());
    }
}

fn installer_dir(installer: &str) -> PathBuf {
    match Path::new(installer).parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
}

fn debug_log(text: &str) {
    append_log(&temp_path("updater_debug.log"), text);
}

// ============================ 关闭主程序 ============================

fn find_process_ids(exe_name: &str) -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let name = from_wide(&pe.szExeFile);
                if name.eq_ignore_ascii_case(exe_name) {
                    pids.push(pe.th32ProcessID);
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    pids
}

struct EnumCtx {
    pid: u32,
    found: bool,
}

unsafe extern "system" fn close_main_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    let mut pid = 0u32;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != ctx.pid {
        return BOOL(1);
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
    if !owner.0.is_null() {
        return BOOL(1);
    }
    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    ctx.found = true;
    BOOL(0)
}

fn close_main_process(process_name_exe: &str) {
    let pids = find_process_ids(process_name_exe);
    if pids.is_empty() {
        return;
    }

    // 尝试优雅关闭
    for pid in &pids {
        let mut ctx = EnumCtx { pid: *pid, found: false };
        unsafe {
            let _ = EnumWindows(
                Some(close_main_window_proc),
                LPARAM(&mut ctx as *mut EnumCtx as isize),
            );
        }
        let _ = ctx.found;
    }

    std::thread::sleep(Duration::from_millis(3000));

    // 强制结束仍在运行的进程
    for pid in find_process_ids(process_name_exe) {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(h, 1);
                let _ = CloseHandle(h);
            }
        }
    }

    std::thread::sleep(Duration::from_millis(2000));
}

// ============================ 注册表：查找安装路径 ============================

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn reg_query_string(hk: HKEY, value_name: &str) -> Option<String> {
    let vn = wide_z(value_name);
    let mut ty = windows::Win32::System::Registry::REG_VALUE_TYPE(0);
    let mut size: u32 = 0;
    if RegQueryValueExW(hk, PCWSTR(vn.as_ptr()), None, Some(&mut ty), None, Some(&mut size)).0 != 0 {
        return None;
    }
    if size == 0 || (ty != REG_SZ && ty != windows::Win32::System::Registry::REG_EXPAND_SZ) {
        return None;
    }
    let mut buf = vec![0u8; size as usize + 2];
    let mut size2 = size;
    if RegQueryValueExW(
        hk,
        PCWSTR(vn.as_ptr()),
        None,
        Some(&mut ty),
        Some(buf.as_mut_ptr()),
        Some(&mut size2),
    )
    .0 != 0
    {
        return None;
    }
    let units: Vec<u16> = buf[..size2 as usize]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(from_wide(&units))
}

unsafe fn reg_open_string(path: &str, value_name: &str) -> Option<String> {
    let p = wide_z(path);
    let mut hk = HKEY::default();
    if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(p.as_ptr()), 0, KEY_READ, &mut hk).0 != 0 {
        return None;
    }
    let v = reg_query_string(hk, value_name);
    let _ = RegCloseKey(hk);
    v
}

fn get_previous_install_path() -> Option<String> {
    let possible_paths = [
        r"SOFTWARE\WuAdrian\PDM tools",
        r"SOFTWARE\PDM Tools",
        r"SOFTWARE\PDM tools",
    ];
    for reg_path in possible_paths {
        if let Some(path) = unsafe { reg_open_string(reg_path, "InstallPath") } {
            if !path.is_empty() {
                debug_log(&format!(
                    "{}: Found install path: {} in registry: {}\n",
                    now_text(),
                    path,
                    reg_path
                ));
                return Some(path);
            }
        }
    }

    // 从卸载信息中查找 DisplayName == "PDM tools" 的 InstallLocation
    let uninstall_root = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
    let root_w = wide_z(uninstall_root);
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(root_w.as_ptr()), 0, KEY_READ, &mut root).0 == 0 {
            let mut index: u32 = 0;
            loop {
                let mut name_buf = [0u16; 256];
                let mut len = name_buf.len() as u32;
                let err = RegEnumKeyExW(
                    root,
                    index,
                    windows::core::PWSTR(name_buf.as_mut_ptr()),
                    &mut len,
                    None,
                    windows::core::PWSTR::null(),
                    None,
                    None,
                );
                if err.0 != 0 {
                    break;
                }
                index += 1;
                let sub_name = from_wide(&name_buf[..len as usize]);
                let sub_path = format!("{}\\{}", uninstall_root, sub_name);
                let sub_w = wide_z(&sub_path);
                let mut sub = HKEY::default();
                if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), 0, KEY_READ, &mut sub).0 != 0 {
                    continue;
                }
                let display = reg_query_string(sub, "DisplayName");
                if display.as_deref() == Some("PDM tools") {
                    let loc = reg_query_string(sub, "InstallLocation");
                    let _ = RegCloseKey(sub);
                    if let Some(path) = loc {
                        if !path.is_empty() {
                            debug_log(&format!(
                                "{}: Found install path from uninstall info: {}\n",
                                now_text(),
                                path
                            ));
                            let _ = RegCloseKey(root);
                            return Some(path);
                        }
                    }
                } else {
                    let _ = RegCloseKey(sub);
                }
            }
            let _ = RegCloseKey(root);
        }
    }

    debug_log(&format!("{}: No install path found in registry\n", now_text()));

    let default_path = r"D:\Program Files\PDM tools";
    if Path::new(default_path).is_dir() {
        debug_log(&format!(
            "{}: Using default install path: {}\n",
            now_text(),
            default_path
        ));
        return Some(default_path.to_string());
    }
    None
}

// ============================ 执行 msiexec ============================

/// 以管理员身份（runas）运行 msiexec 并等待退出，返回退出码。
fn run_msiexec(arguments: &str) -> Option<u32> {
    unsafe {
        let verb = wide_z("runas");
        let file = wide_z("msiexec.exe");
        let params = wide_z(arguments);
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            hwnd: HWND::default(),
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            lpDirectory: PCWSTR::null(),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if ShellExecuteExW(&mut sei).is_err() {
            return None;
        }
        if sei.hProcess.0.is_null() {
            return None;
        }
        WaitForSingleObject(sei.hProcess, INFINITE);
        let mut code = 0u32;
        let ok = GetExitCodeProcess(sei.hProcess, &mut code).is_ok();
        let _ = CloseHandle(sei.hProcess);
        if ok {
            Some(code)
        } else {
            None
        }
    }
}

fn describe_exit_code(code: u32, error_msg: &mut String) {
    match code {
        1607 => {
            error_msg.push_str(
                "\n\n错误1607 - 通常表示：\n1. 文件被占用\n2. 权限不足\n3. 安装路径问题\n\n建议：\n1. 确保所有相关程序已关闭\n2. 以管理员身份运行\n3. 检查安装路径权限",
            );
        }
        1603 => {
            error_msg.push_str("\n\n错误1603 - 致命错误，通常表示：\n1. 安装包损坏\n2. 系统资源不足\n3. 权限问题");
        }
        1602 => {
            error_msg.push_str("\n\n错误1602 - 用户取消安装");
        }
        other => {
            error_msg.push_str(&format!("\n\n未知错误码: {other}"));
        }
    }
}

fn install_update(config: &UpdaterConfig) -> bool {
    if config.installer_path.is_empty() || !Path::new(&config.installer_path).exists() {
        return false;
    }

    let installer_path = config.installer_path.clone();
    let install_dir = installer_dir(&installer_path);
    let log_path = install_dir.join("msi_install.log");
    let log_path_str = log_path.to_string_lossy().to_string();

    // 目标目录优先用注册表记录的安装路径；便携版/未注册安装没有该键时，
    // 回退到主程序所在目录（由主程序传入的 MainExePath 推断），保证便携目录也能升级。
    let target_dir_owned = match get_previous_install_path() {
        Some(p) => p,
        None => {
            let fallback = Path::new(&config.main_exe_path)
                .parent()
                .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
                .map(|p| p.to_string_lossy().to_string());
            match fallback {
                Some(dir) => {
                    debug_log(&format!(
                        "{}: No install path in registry, fallback to main exe dir: {}\n",
                        now_text(),
                        dir
                    ));
                    dir
                }
                None => {
                    let error_msg = "无法读取安装路径，升级失败！\n\n可能的原因：\n1. 程序未正确安装\n2. 注册表信息丢失\n3. 权限不足";
                    append_log(
                        &temp_path("updater_error.log"),
                        &format!("{}: {}\n", now_text(), error_msg),
                    );
                    return false;
                }
            }
        }
    };

    let target_dir = target_dir_owned.trim_end_matches(['\\', '/']);
    // 同时传入 TARGETDIR 与 INSTALLFOLDER：新版 WiX 安装包通过 INSTALLFOLDER 定位原安装目录，
    // TARGETDIR 保留用于兼容旧版安装包。
    let arguments = format!(
        "/i \"{}\" /quiet /norestart TARGETDIR=\"{}\" INSTALLFOLDER=\"{}\" /L*V \"{}\"",
        installer_path, target_dir, target_dir, log_path_str
    );

    debug_log(&format!("{}: MSI Arguments: {}\n", now_text(), arguments));
    debug_log(&format!("{}: Target Directory: {}\n", now_text(), target_dir));
    debug_log(&format!("{}: Installer Path: {}\n", now_text(), installer_path));

    let Some(exit_code) = run_msiexec(&arguments) else {
        return false;
    };

    let log_content = if log_path.exists() {
        match fs::read_to_string(&log_path) {
            Ok(text) => text,
            Err(e) => format!("无法读取日志文件: {e}"),
        }
    } else {
        String::new()
    };

    if exit_code != 0 {
        debug_log(&format!("{}: 第一次安装失败，尝试备用方案...\n", now_text()));
        let backup_arguments = format!(
            "/i \"{}\" /passive /norestart TARGETDIR=\"{}\" INSTALLFOLDER=\"{}\" /L*V \"{}.backup\"",
            installer_path, target_dir, target_dir, log_path_str
        );
        match run_msiexec(&backup_arguments) {
            Some(0) => {
                debug_log(&format!("{}: 备用方案安装成功！\n", now_text()));
                return true;
            }
            Some(code) => {
                debug_log(&format!("{}: 备用方案也失败，返回码: {}\n", now_text(), code));
            }
            None => {
                debug_log(&format!("{}: 备用方案启动失败\n", now_text()));
            }
        }
    }

    if exit_code != 0 {
        let mut error_msg = format!("安装失败，MSI返回码: {}\n日志路径: {}", exit_code, log_path_str);
        describe_exit_code(exit_code, &mut error_msg);
        if !log_content.is_empty() {
            const MAX_LOG_CHARS: usize = 20000;
            if log_content.chars().count() > MAX_LOG_CHARS {
                let head: String = log_content.chars().take(MAX_LOG_CHARS).collect();
                error_msg.push_str(&format!(
                    "\n\n日志内容:\n{}\n...(日志过长，仅显示前 {} 个字符，完整内容见日志文件)",
                    head, MAX_LOG_CHARS
                ));
            } else {
                error_msg.push_str(&format!("\n\n日志内容:\n{}", log_content));
            }
        }
        let stamp = format!("{}: {}\n", now_text(), error_msg);
        append_log(&install_dir.join("updater_error.log"), &stamp);
        append_log(&temp_path("updater_error.log"), &stamp);
    } else {
        append_log(
            &install_dir.join("updater_success.log"),
            &format!("{}: 安装成功，返回码: {}\n", now_text(), exit_code),
        );
    }

    exit_code == 0
}

fn cleanup_temp_files(installer_path: &str) {
    if !installer_path.is_empty() {
        let p = Path::new(installer_path);
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }
    let temp_dir = update_temp_dir();
    if temp_dir.exists() {
        let _ = fs::remove_dir_all(&temp_dir);
    }
    let legacy_temp_dir = temp_path(TEMP_DOWNLOAD_FOLDER);
    if legacy_temp_dir.exists() {
        let _ = fs::remove_dir_all(&legacy_temp_dir);
    }
}

fn restart_main_program(main_exe_path: &str) {
    if main_exe_path.is_empty() || !Path::new(main_exe_path).exists() {
        return;
    }
    unsafe {
        let op = wide_z("open");
        let file = wide_z(main_exe_path);
        ShellExecuteW(
            HWND::default(),
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

// ============================ 后台工作线程 ============================

#[derive(Clone)]
enum Outcome {
    Success,
    InstallFailed,
    /// 从 GitHub 下载升级包失败，附带具体原因。
    DownloadFailed(String),
}

struct Inner {
    percent: i32,
    message: String,
    outcome: Option<Outcome>,
}

struct Shared {
    inner: Mutex<Inner>,
    hwnd: AtomicIsize,
}

impl Shared {
    fn report(&self, percent: i32, message: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.percent = percent.clamp(0, 100);
            g.message = message.to_string();
        }
        let h = self.hwnd.load(Ordering::SeqCst);
        if h != 0 {
            post_message_raw(h, WM_UPDATER_EVENT);
        }
    }

    fn finish(&self, percent: i32, message: &str, outcome: Outcome) {
        if let Ok(mut g) = self.inner.lock() {
            g.percent = percent.clamp(0, 100);
            g.message = message.to_string();
            g.outcome = Some(outcome);
        }
        let h = self.hwnd.load(Ordering::SeqCst);
        if h != 0 {
            post_message_raw(h, WM_UPDATER_EVENT);
        }
    }
}

/// 单参数启动且本地无缓存安装包时：从 GitHub 最新 Release 下载 `.msi` 安装包。
fn download_installer(shared: &Shared) -> Result<String, String> {
    shared.report(5, "正在获取 GitHub 最新版本...");
    let release = pdm_core::github::fetch_latest_release()
        .map_err(|e| format!("获取最新版本失败：{e}"))?;
    pdm_core::github::validate_asset_name(&release.asset_name)?;

    let dir = update_temp_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
    let local = dir.join(&release.asset_name);

    shared.report(10, &format!("正在下载 v{} 升级包...", release.version));
    let mut last_percent = 10i32;
    let version = release.version.clone();
    let download = pdm_core::github::download_release_asset(&release, &local, |downloaded, total| {
        if let Some(total) = total {
            if total > 0 {
                let percent = 10 + ((downloaded.saturating_mul(15) / total) as i32).clamp(0, 15);
                if percent > last_percent {
                    last_percent = percent;
                    shared.report(percent, &format!("正在下载 v{version} 升级包... {percent}%"));
                }
            }
        }
    });
    if let Err(e) = download {
        return Err(e);
    }
    shared.report(25, "升级包下载完成");
    Ok(local.to_string_lossy().to_string())
}

fn worker(shared: Arc<Shared>, mut config: UpdaterConfig) {
    // 阶段0：若没有本地安装包，从 GitHub 最新 Release 下载（单参数启动流程）
    if config.installer_path.is_empty() {
        match download_installer(&shared) {
            Ok(path) => config.installer_path = path,
            Err(e) => {
                shared.finish(100, "下载升级包失败", Outcome::DownloadFailed(e));
                return;
            }
        }
    }

    // 阶段1：关闭主程序
    shared.report(30, "正在关闭主程序...");
    close_main_process(&format!("{}.exe", config.main_process_name));

    // 阶段2：等待进程完全关闭
    shared.report(40, "等待程序完全关闭...");
    std::thread::sleep(Duration::from_millis(2000));

    // 阶段3：安装新版本
    shared.report(50, "正在安装新版本...");
    let ok = install_update(&config);
    if !ok {
        shared.finish(100, "安装失败", Outcome::InstallFailed);
        return;
    }

    // 阶段4：清理临时文件
    shared.report(90, "正在清理临时文件...");
    cleanup_temp_files(&config.installer_path);

    // 阶段5：完成
    shared.finish(100, "升级完成！", Outcome::Success);
}

// ============================ 进度窗口 ============================

struct UiState {
    hwnd: HWND,
    config: UpdaterConfig,
    shared: Arc<Shared>,
    lbl_status: HWND,
    lbl_progress: HWND,
    bar: HWND,
    btn_cancel: HWND,
    handled: bool,
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let p = nccreate_state(lparam);
        set_userdata(hwnd, p);
        if p != 0 {
            (*(p as *mut UiState)).hwnd = hwnd;
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let p = get_userdata(hwnd);
    if p == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *(p as *mut UiState);
    match msg {
        WM_UPDATER_EVENT => {
            update_ui(st);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            if id == ID_CANCEL {
                on_cancel(st);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let ctrl = HWND(lparam.0 as *mut c_void);
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
                if ctrl == st.lbl_progress {
                    SetTextColor(hdc, COLORREF(0x0080_8080));
                } else {
                    SetTextColor(hdc, COLORREF(0));
                }
            }
            LRESULT(dialog_brush(0))
        }
        WM_CLOSE => {
            destroy_window(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            post_quit();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn update_ui(st: &mut UiState) {
    let (percent, message, outcome) = match st.shared.inner.lock() {
        Ok(g) => (g.percent, g.message.clone(), g.outcome.clone()),
        Err(_) => return,
    };
    unsafe {
        let _ = SendMessageW(st.bar, PBM_SETPOS, WPARAM(percent as usize), LPARAM(0));
    }
    let _ = set_text_checked(st.lbl_progress, &format!("{percent}%"));
    let _ = set_text_checked(st.lbl_status, &message);

    if let Some(outcome) = outcome {
        if st.handled {
            return;
        }
        st.handled = true;
        on_finished(st, outcome);
    }
}

fn set_text_checked(hwnd: HWND, text: &str) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    set_text(hwnd, text);
    true
}

fn on_finished(st: &mut UiState, outcome: Outcome) {
    match outcome {
        Outcome::Success => {
            msg_info(Some(st.hwnd), "升级成功完成！", "升级完成");
            if st.config.restart_after_update && !st.config.main_exe_path.is_empty() {
                restart_main_program(&st.config.main_exe_path);
            }
            destroy_window(st.hwnd);
        }
        Outcome::InstallFailed => {
            msg_error(Some(st.hwnd), "安装失败，请检查安装包是否损坏", "升级失败");
            destroy_window(st.hwnd);
        }
        Outcome::DownloadFailed(e) => {
            msg_error(Some(st.hwnd), &format!("下载升级包失败：{e}"), "升级失败");
            destroy_window(st.hwnd);
        }
    }
}

fn on_cancel(st: &mut UiState) {
    if let MsgResult::Yes = message_box(
        Some(st.hwnd),
        "确定要取消升级吗？",
        "确认取消",
        Buttons::YesNo,
        Icon::Question,
        false,
    ) {
        set_text(st.lbl_status, "正在取消...");
        set_enabled(st.btn_cancel, false);
        destroy_window(st.hwnd);
    }
}

fn run(config: UpdaterConfig) -> i32 {
    init_common_controls();
    let icon = icon_from_ico(include_bytes!("../assets/app.ico"));
    if !register_class(CLASS_NAME, Some(wndproc), icon, dialog_brush(0)) {
        return 1;
    }

    let shared = Arc::new(Shared {
        inner: Mutex::new(Inner {
            percent: 0,
            message: "正在准备升级...".to_string(),
            outcome: None,
        }),
        hwnd: AtomicIsize::new(0),
    });

    let state = Box::new(UiState {
        hwnd: HWND::default(),
        config: config.clone(),
        shared: shared.clone(),
        lbl_status: HWND::default(),
        lbl_progress: HWND::default(),
        bar: HWND::default(),
        btn_cancel: HWND::default(),
        handled: false,
    });
    let ptr = Box::into_raw(state);
    let hwnd = create_top_window(CLASS_NAME, "程序升级", s(400), s(160), default_icon().or(icon), ptr as *mut c_void);
    if hwnd.0.is_null() {
        let _ = unsafe { Box::from_raw(ptr) };
        return 1;
    }
    shared.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);

    unsafe {
        // 固定对话框：去掉最小化/最大化按钮；置顶显示
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let new_style = style & !(WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0);
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
    }

    let st = unsafe { &mut *ptr };
    st.lbl_status = create_label(hwnd, "正在准备升级...", ID_STATUS, s(20), s(20), s(360), s(20));
    st.bar = create_control(hwnd, "msctls_progress32", "", 0x01, 0, ID_BAR, s(20), s(60), s(360), s(15));
    st.lbl_progress = create_label(hwnd, "0%", ID_PROGRESS_LABEL, s(20), s(90), s(100), s(18));
    st.btn_cancel = create_button(hwnd, "取消", ID_CANCEL, s(300), s(120), s(80), s(30));

    let font9 = create_font("微软雅黑", s(12), false);
    let font8 = create_font("微软雅黑", s(11), false);
    set_font(st.lbl_status, &font9);
    set_font(st.bar, &font9);
    set_font(st.lbl_progress, &font8);
    set_font(st.btn_cancel, &font9);

    unsafe {
        let _ = SendMessageW(st.bar, PBM_SETRANGE32, WPARAM(0), LPARAM(100));
        let _ = SendMessageW(st.bar, PBM_SETPOS, WPARAM(0), LPARAM(0));
    }

    show(hwnd, true);

    // 启动升级工作线程
    let worker_shared = shared.clone();
    let worker_cfg = config;
    spawn(move || {
        worker(worker_shared, worker_cfg);
    });

    run_message_loop(Some(hwnd));
    drop(unsafe { Box::from_raw(ptr) });
    0
}

fn main() {
    com_init_for_shell();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_arguments(&args) {
        Some(config) => {
            let code = run(config);
            std::process::exit(code);
        }
        None => std::process::exit(0),
    }
}

fn com_init_for_shell() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
}
