//! 发布后版本上传（`--version-file-upload` 命令行模式）与日志记录。

use crate::paths::exe_dir;
use crate::remote::{RemoteFs, SftpConfig, SftpFs};
use crate::version::version_from_assembly;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use windows::Win32::System::SystemInformation::GetLocalTime;

/// 生成与原版 DateTime.Now 相近的时间戳文本。
pub fn now_text() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

/// 追加一行日志（失败时静默忽略，避免日志问题影响主流程）。
pub fn append_log(log_path: &Path, message: &str) {
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(f, "{}: {}", now_text(), message);
    }
}

pub struct UploadOutcome {
    pub code: i32,
    pub version: String,
    pub uploaded: bool,
}

/// 执行版本文件上传。
///
/// `args` 顺序：`<AssemblyPath> <ProgramName> <SftpHost> <SftpUser> <SftpPass> <RemotePath>`。
pub fn upload_version_to_file(args: &[String]) -> UploadOutcome {
    let log_path = exe_dir().join("version_upload.log");
    let fail = |msg: &str, code: i32| {
        append_log(&log_path, msg);
        UploadOutcome { code, version: String::new(), uploaded: false }
    };

    append_log(&log_path, "SimpleVersionUploader.UploadVersionToFile called");
    append_log(&log_path, &format!("Arguments count: {}", args.len()));
    for (i, arg) in args.iter().enumerate() {
        let logged = if i == 4 { "******" } else { arg.as_str() };
        append_log(&log_path, &format!("Arg[{i}]: {logged}"));
    }
    if args.len() < 6 {
        return fail("Usage: --version-file-upload <AssemblyPath> <ProgramName> <SftpHost> <SftpUser> <SftpPass> <RemotePath>", 1);
    }
    let (assembly_path, program_name, host, user, pass, remote_path) =
        (args[0].as_str(), args[1].as_str(), args[2].as_str(), args[3].as_str(), args[4].as_str(), args[5].as_str());

    append_log(&log_path, &format!("Starting version file upload for: {program_name}"));
    append_log(&log_path, &format!("Assembly path: {assembly_path}"));
    if !Path::new(assembly_path).exists() {
        return fail(&format!("Assembly not found: {assembly_path}"), 1);
    }
    let version = version_from_assembly(Path::new(assembly_path));
    append_log(&log_path, &format!("Detected version: {version}"));

    let installer_name = "PDM tools.msi";
    let content = format!("{version}\n{installer_name}");
    append_log(&log_path, &format!("Version content: {content}"));

    let fs = SftpFs::new(SftpConfig::new(host, 22, user, pass));
    let uploaded = match fs.upload(remote_path, content.as_bytes()) {
        Ok(()) => true,
        Err(e) => {
            append_log(&log_path, &format!("SFTP upload failed: {e}"));
            // 上传失败时写本地 ver.dat 作为备份（与原版一致）
            let backup = exe_dir().join("ver.dat");
            let _ = std::fs::write(&backup, content.as_bytes());
            append_log(&log_path, &format!("Created local backup file: {}", backup.display()));
            false
        }
    };
    if uploaded {
        append_log(&log_path, &format!("Uploaded version file to: {remote_path}"));
        append_log(&log_path, "Version file upload completed successfully!");
    }
    UploadOutcome { code: if uploaded { 0 } else { 1 }, version, uploaded }
}
