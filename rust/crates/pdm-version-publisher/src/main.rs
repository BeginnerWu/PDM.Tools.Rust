//! VersionPublisher：版本发布命令行工具（替代原 C# VersionPublisher）。
//!
//! 通过 SFTP 将新版本安装包上传到 `{dir}/update/<安装包名>`，随后把 `{dir}/update/ver.dat`
//! 更新为 `{version}\n<安装包名>`。先上传安装包、后写 ver.dat，保证客户端检测到新版本时安装包已就绪。
//!
//! 凭据来源优先级：命令行 `-user/-pass` > 环境变量 `PDM_SFTP_*` > 同目录 `server_creds.bin`。

use pdm_core::creds::load_credentials;
use pdm_core::remote::{RemoteFs, SftpConfig, SftpFs};
use pdm_core::version::version_from_assembly;
use std::path::Path;
use std::time::{Duration, Instant};

const DEFAULT_INSTALLER_NAME: &str = "PDM tools.msi";
const DEFAULT_REMOTE_DIR: &str = "/data/PDMtools";
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

#[link(name = "kernel32")]
extern "system" {
    fn SetConsoleOutputCP(code_page: u32) -> i32;
}

fn init_console_utf8() {
    unsafe {
        let _ = SetConsoleOutputCP(65001);
    }
}

fn show_help() {
    println!("用法: VersionPublisher.exe [选项]");
    println!();
    println!("选项:");
    println!("  -host <地址>      SFTP服务器地址 (未指定时读取环境变量 PDM_SFTP_HOST 或 server_creds.bin，无内置默认地址)");
    println!("  -port <端口>     SFTP服务器端口 (默认: 22)");
    println!("  -user <用户名>    SFTP用户名 (未指定时读取环境变量或 server_creds.bin)");
    println!("  -pass <密码>      SFTP密码 (未指定时读取环境变量或 server_creds.bin)");
    println!("  -dir <目录>      服务器基础目录 (默认: {DEFAULT_REMOTE_DIR})");
    println!("  -version <版本>   版本号 (默认: 1.0.0)");
    println!("  -assembly <路径>  程序集路径 (用于自动获取版本号)");
    println!("  -msi <路径>       新版本安装包；指定后先上传为 {{dir}}/update/<文件名>，再更新 ver.dat");
    println!("  -help            显示此帮助信息");
    println!();
    println!("示例:");
    println!("  VersionPublisher.exe -host sftp.example.com -user your-user -pass your-password -version 1.2.3.4");
    println!("  VersionPublisher.exe -host sftp.example.com -user your-user -pass your-password -assembly \"dist\\PDM tools (Rust)\\PDM tools.exe\" -msi \"dist\\PDM tools (Rust)\\PDM tools.msi\"");
    println!("  VersionPublisher.exe -assembly \"dist\\PDM tools (Rust)\\PDM tools.exe\" -msi \"dist\\PDM tools (Rust)\\PDM tools.msi\"  (主机与凭据读取环境变量或同目录 server_creds.bin)");
}

/// 服务器地址来源优先级：命令行 `-host` > 环境变量 `PDM_SFTP_HOST` > `server_creds.bin` 的 Host。
/// 不再内置默认地址；三处都没有时返回空字符串。
fn resolve_server_host(arg_host: &str, env_host: Option<&str>, cred_host: Option<&str>) -> String {
    let pick = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    pick(Some(arg_host))
        .or_else(|| pick(env_host))
        .or_else(|| pick(cred_host))
        .unwrap_or_default()
}

/// 生成 ver.dat 内容：第一行版本号，第二行安装包文件名（与原版一致）。
fn version_dat_content(version: &str, installer_name: &str) -> String {
    format!("{version}\n{installer_name}")
}

/// 校验安装包文件名必须是纯文件名，避免 ver.dat 第二行被拼出意外路径。
fn validate_installer_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\n')
        || name.contains('\r')
    {
        return Err(format!("安装包名称无效：{name}"));
    }
    Ok(())
}

fn publish_version(
    server_host: &str,
    server_port: u16,
    username: &str,
    password: &str,
    base_directory: &str,
    version: &str,
    msi_path: &str,
) -> Result<(), String> {
    let base = base_directory.trim_end_matches('/');
    let update_dir = format!("{base}/update");
    let ver_dat_path = format!("{update_dir}/ver.dat");

    // 先读取并校验安装包，避免网络成功后才因本地文件问题失败
    let installer_name = if msi_path.is_empty() {
        DEFAULT_INSTALLER_NAME.to_string()
    } else {
        let p = Path::new(msi_path);
        if !p.is_file() {
            return Err(format!("安装包文件不存在：{msi_path}"));
        }
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .ok_or_else(|| format!("无法获取安装包文件名：{msi_path}"))?;
        validate_installer_name(&name)?;
        name
    };

    let installer_data = if msi_path.is_empty() {
        None
    } else {
        let data = std::fs::read(msi_path).map_err(|e| format!("读取安装包失败：{e}"))?;
        if data.is_empty() {
            return Err(format!("安装包为空：{msi_path}"));
        }
        Some(data)
    };

    println!("正在发布版本 {} 到服务器 {}...", version, server_host);
    let fs = SftpFs::new(SftpConfig::new(server_host, server_port, username, password));

    // 上传安装包（先于 ver.dat）
    if let Some(data) = installer_data {
        let remote_msi = format!("{update_dir}/{installer_name}");
        println!(
            "正在上传安装包 {} ({:.2} MB) -> {} ...",
            installer_name,
            data.len() as f64 / 1024.0 / 1024.0,
            remote_msi
        );
        let started = Instant::now();
        fs.upload_with_timeout(&remote_msi, &data, UPLOAD_TIMEOUT)?;
        println!(
            "安装包已上传: {}（耗时 {:.1} 秒）",
            remote_msi,
            started.elapsed().as_secs_f64()
        );
    } else {
        println!(
            "未指定 -msi，仅更新版本文件（假定服务器已存在 {}）",
            installer_name
        );
    }

    // 写入 ver.dat
    let ver_content = version_dat_content(version, &installer_name);
    fs.ensure_dir(&update_dir)?;
    fs.upload_with_timeout(&ver_dat_path, ver_content.as_bytes(), Duration::from_secs(60))?;
    println!("版本文件已上传: {}", ver_dat_path);
    println!("内容: {}", ver_content.replace('\n', " | "));
    println!("版本 {} 发布成功！", version);
    Ok(())
}

fn run() -> i32 {
    println!("PDM版本发布工具");
    println!("==================");

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut arg_host = String::new();
    let mut arg_port: u16 = 0;
    let mut arg_username = String::new();
    let mut arg_password = String::new();
    let mut base_directory = DEFAULT_REMOTE_DIR.to_string();
    let mut version = String::new();
    let mut assembly_path = String::new();
    let mut msi_path = String::new();

    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].to_lowercase();
        let take_next = |i: &mut usize| -> Option<String> {
            if *i + 1 < args.len() {
                *i += 1;
                Some(args[*i].clone())
            } else {
                None
            }
        };
        match arg.as_str() {
            "-host" => {
                if let Some(v) = take_next(&mut i) {
                    arg_host = v;
                }
            }
            "-port" => {
                if let Some(v) = take_next(&mut i) {
                    if let Ok(p) = v.parse::<u16>() {
                        arg_port = p;
                    }
                }
            }
            "-user" => {
                if let Some(v) = take_next(&mut i) {
                    arg_username = v;
                }
            }
            "-pass" => {
                if let Some(v) = take_next(&mut i) {
                    arg_password = v;
                }
            }
            "-dir" => {
                if let Some(v) = take_next(&mut i) {
                    base_directory = v;
                }
            }
            "-version" => {
                if let Some(v) = take_next(&mut i) {
                    version = v;
                }
            }
            "-assembly" => {
                if let Some(v) = take_next(&mut i) {
                    assembly_path = v;
                }
            }
            "-msi" | "-installer" => {
                if let Some(v) = take_next(&mut i) {
                    msi_path = v;
                }
            }
            "-help" | "--help" | "-h" => {
                show_help();
                return 0;
            }
            _ => {}
        }
        i += 1;
    }

    // 凭据与主机解析：命令行 > 环境变量 / server_creds.bin（不再有内置默认主机）
    let creds = load_credentials();
    let env_host = std::env::var("PDM_SFTP_HOST").ok();
    let server_host = resolve_server_host(
        &arg_host,
        env_host.as_deref(),
        creds.as_ref().and_then(|c| c.Host.as_deref()),
    );
    let server_port = if arg_port != 0 {
        arg_port
    } else {
        creds.as_ref().and_then(|c| c.Port).unwrap_or(22)
    };
    let username = if !arg_username.is_empty() {
        arg_username
    } else {
        creds.as_ref().map(|c| c.Username.clone()).unwrap_or_default()
    };
    let password = if !arg_password.is_empty() {
        arg_password
    } else {
        creds.as_ref().map(|c| c.Password.clone()).unwrap_or_default()
    };

    // 如果没有指定版本，尝试从程序集获取
    if version.is_empty() && !assembly_path.is_empty() {
        version = version_from_assembly(Path::new(&assembly_path));
        println!("从程序集获取版本: {}", version);
    }

    // 如果仍然没有版本，使用默认值
    if version.is_empty() {
        version = "1.0.0".to_string();
        println!("使用默认版本: {}", version);
    }

    // 检查必需参数
    if server_host.is_empty() {
        println!("错误: 必须提供服务器地址（通过 -host、环境变量 PDM_SFTP_HOST 或同目录 server_creds.bin 中的 Host）");
        println!("使用 -help 查看帮助信息");
        return 1;
    }
    if username.is_empty() || password.is_empty() {
        println!("错误: 必须提供用户名和密码（通过 -user/-pass、环境变量 PDM_SFTP_USER/PDM_SFTP_PASS 或同目录 server_creds.bin）");
        println!("使用 -help 查看帮助信息");
        return 1;
    }

    match publish_version(
        &server_host,
        server_port,
        &username,
        &password,
        &base_directory,
        &version,
        &msi_path,
    ) {
        Ok(()) => {
            println!("版本发布完成！");
            0
        }
        Err(e) => {
            println!("发布版本失败: {}", e);
            println!("版本发布失败！");
            1
        }
    }
}

fn main() {
    init_console_utf8();
    let code = std::panic::catch_unwind(run).unwrap_or_else(|_| {
        println!("程序异常");
        1
    });
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_version_dat_like_original() {
        assert_eq!(version_dat_content("1.0.0", "PDM tools.msi"), "1.0.0\nPDM tools.msi");
    }

    #[test]
    fn resolves_server_host_without_builtin_default() {
        assert_eq!(resolve_server_host("", None, None), "");
        assert_eq!(resolve_server_host("  ", Some(""), Some(" ")), "");
        assert_eq!(resolve_server_host(" h1 ", Some("h2"), Some("h3")), "h1");
        assert_eq!(resolve_server_host("", Some("h2"), Some("h3")), "h2");
        assert_eq!(resolve_server_host("", None, Some("h3")), "h3");
    }

    #[test]
    fn rejects_unsafe_installer_names() {
        assert!(validate_installer_name("PDM tools.msi").is_ok());
        for bad in ["", "../x.msi", "a/b.msi", "a\\b.msi", "x\n.msi"] {
            assert!(validate_installer_name(bad).is_err(), "应拒绝: {bad:?}");
        }
    }
}
