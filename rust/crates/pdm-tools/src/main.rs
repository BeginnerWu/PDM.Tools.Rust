//! PDM 实用工具（Rust 原生 Win32 版）入口。
#![windows_subsystem = "windows"]

mod ansi;
mod changepwd;
mod com;
mod login;
mod mainwin;
mod util;

use pdm_core::paths::{exe_dir_file, migrate_all_old_data};
use pdm_core::uploader::{append_log, upload_version_to_file};
use pdm_win::*;

const APP_TITLE: &str = "PDM实用工具";

fn mask_arguments(args: &[String]) -> String {
    let is_upload = args.get(1).map(|a| a == "--version-file-upload").unwrap_or(false);
    let masked: Vec<String> = args
        .iter()
        .enumerate()
        .map(|(i, a)| {
            // --version-file-upload <AssemblyPath> <ProgramName> <SftpHost> <SftpUser> <SftpPass> <RemotePath>
            // argv[0] 为 exe 路径，密码在索引 6（5 是用户名）
            if is_upload && i == 6 {
                "******".to_string()
            } else {
                a.clone()
            }
        })
        .collect();
    masked.join(" ")
}

fn install_panic_logger() {
    std::panic::set_hook(Box::new(|info| {
        use std::io::Write;
        let path = pdm_core::paths::user_data_dir().join("panic.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "==== panic ====\n{info}\n{}", std::backtrace::Backtrace::force_capture());
            let _ = f.flush();
        }
    }));
}

#[repr(C)]
struct ExceptionRecordHead {
    code: u32,
    flags: u32,
    next: *mut std::ffi::c_void,
    address: *mut std::ffi::c_void,
}

#[repr(C)]
struct ExceptionPointers {
    record: *const ExceptionRecordHead,
    context: *mut std::ffi::c_void,
}

#[link(name = "kernel32")]
extern "system" {
    fn SetUnhandledExceptionFilter(
        filter: Option<unsafe extern "system" fn(*const ExceptionPointers) -> i32>,
    ) -> *mut std::ffi::c_void;
    fn RtlCaptureStackBackTrace(
        frames_to_skip: u32,
        frames_to_capture: u32,
        back_trace: *mut *mut std::ffi::c_void,
        back_trace_hash: *mut u32,
    ) -> u16;
    fn GetModuleHandleExW(flags: u32, addr: *const std::ffi::c_void, hmod: *mut *mut std::ffi::c_void) -> i32;
    fn GetModuleFileNameW(hmod: *mut std::ffi::c_void, filename: *mut u16, size: u32) -> u32;
}

fn format_addr(addr: *mut std::ffi::c_void) -> String {
    unsafe {
        let mut hmod: *mut std::ffi::c_void = std::ptr::null_mut();
        // FROM_ADDRESS (0x4) | UNCHANGED_REFCOUNT (0x2)
        if GetModuleHandleExW(0x6, addr, &mut hmod) != 0 && !hmod.is_null() {
            let mut buf = vec![0u16; 512];
            let n = GetModuleFileNameW(hmod, buf.as_mut_ptr(), 512) as usize;
            let name = String::from_utf16_lossy(&buf[..n.min(512)]);
            let base = hmod as usize;
            let off = addr as usize - base;
            format!("{name}+0x{off:X}")
        } else {
            format!("0x{:X}", addr as usize)
        }
    }
}

unsafe extern "system" fn unhandled_filter(info: *const ExceptionPointers) -> i32 {
    use std::io::Write;
    let mut text = String::from("==== unhandled exception ====\n");
    if !info.is_null() {
        let rec = (*info).record;
        if !rec.is_null() {
            text.push_str(&format!(
                "code=0x{:08X} flags=0x{:X}\n",
                (*rec).code, (*rec).flags
            ));
            text.push_str(&format!("address={}\n", format_addr((*rec).address)));
        }
    }
    let mut frames: [*mut std::ffi::c_void; 32] = [std::ptr::null_mut(); 32];
    let count = RtlCaptureStackBackTrace(0, 32, frames.as_mut_ptr(), std::ptr::null_mut()) as usize;
    text.push_str("backtrace://n");
    for f in frames.iter().take(count) {
        text.push_str(&format!("  {}\n", format_addr(*f)));
    }
    let path = pdm_core::paths::user_data_dir().join("crash.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{text}");
        let _ = f.flush();
    }
    0 // EXCEPTION_CONTINUE_SEARCH
}

fn install_crash_logger() {
    unsafe {
        let _ = SetUnhandledExceptionFilter(Some(unhandled_filter));
    }
}

fn main() {
    install_panic_logger();
    install_crash_logger();
    let args: Vec<String> = std::env::args().collect();

    // 仅在版本文件上传模式下写 version_upload.log；普通启动不产生/不追加该日志。
    if args.len() > 1 && args[1] == "--version-file-upload" {
        let log_path = exe_dir_file("version_upload.log");
        append_log(&log_path, "PDM tools starting...");
        append_log(&log_path, &format!("Arguments: {}", mask_arguments(&args)));
        append_log(&log_path, "Version file upload mode detected");
        if args.len() < 7 {
            append_log(
                &log_path,
                "Usage: PDM tools.exe --version-file-upload <AssemblyPath> <ProgramName> <SftpHost> <SftpUser> <SftpPass> <RemotePath>",
            );
            std::process::exit(1);
        }
        let upload_args = &args[2..];
        append_log(&log_path, "Calling SimpleVersionUploader.UploadVersionToFile...");
        let outcome = upload_version_to_file(upload_args);
        append_log(
            &log_path,
            &format!(
                "UploadVersionToFile returned: {} (version={}, uploaded={})",
                outcome.code, outcome.version, outcome.uploaded
            ),
        );
        std::process::exit(outcome.code);
    }

    init_common_controls();
    com::ensure_registered();

    // 启动时迁移历史用户数据文件（config.dat / catia_export_path.txt / update_config.json）
    let _ = migrate_all_old_data();

    let (mutex, already_exists) = create_single_instance_mutex("PDM_Tool_SingleInstance_Mutex");
    if already_exists {
        // 已有实例：激活已打开窗口
        let wm_showme = register_window_message(WM_SHOWME_NAME);
        let hwnd = find_window_by_title(APP_TITLE);
        if !hwnd.0.is_null() {
            post_message_raw(hwnd.0 as isize, wm_showme);
        } else {
            msg_info(None, "程序已在运行！", "提示");
        }
        // 保持互斥体句柄存活直至进程退出
        let _ = mutex;
        return;
    }

    if let Some(outcome) = login::run() {
        mainwin::run(outcome.user, outcome.attrs);
    }
    let _ = mutex;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_upload_password_only() {
        let args: Vec<String> = [
            "C:/PDM tools.exe",
            "--version-file-upload",
            "app.exe",
            "PDM",
            "host",
            "user",
            "s3cret",
            "/data/ver.dat",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let masked = mask_arguments(&args);
        assert!(!masked.contains("s3cret"), "密码不应出现在日志参数中：{masked}");
        assert!(masked.contains("user"));
        assert!(masked.contains("******"));
    }
}
