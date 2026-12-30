//! PDM 工具核心库：配置、凭据、用户/属性存储、SFTP 与版本处理。

pub mod config;
pub mod creds;
pub mod crypto;
pub mod gateway;
pub mod github;
pub mod key_source;
pub mod models;
pub mod paths;
pub mod remote;
pub mod settings;
pub mod uploader;
pub mod users;
pub mod version;

/// 应用程序显示名（用于数据目录、日志等）。
pub const APP_NAME: &str = "PDM tools";
/// 默认远程根目录。
pub const DEFAULT_REMOTE_DIR: &str = "/data/PDMtools";
/// 程序版本（与 Cargo.toml、GitHub Release 标签一致；标签形如 `v1.0.0`）。
pub const APP_VERSION: &str = "1.0.10";

/// 去掉 `http://` / `https://` 前缀与末尾斜杠，得到 SFTP 主机名。
pub fn normalize_host(input: &str) -> String {
    let mut s = input.trim();
    for p in ["http://", "https://", "sftp://"] {
        if let Some(rest) = s.strip_prefix(p) {
            s = rest;
            break;
        }
    }
    s.trim_end_matches('/').to_string()
}

/// 规范化远程目录：保证以 `/` 开头且不以 `/` 结尾。
pub fn normalize_remote_dir(dir: &str) -> String {
    let d = dir.trim();
    if d.is_empty() {
        return String::new();
    }
    let d = if d.starts_with('/') { d.to_string() } else { format!("/{d}") };
    d.trim_end_matches('/').to_string()
}

/// 规范化本地目录：为空时返回 None；非空时保证以 `\` 结尾。
pub fn local_base_dir(input: &str) -> Option<String> {
    let p = input.trim();
    if p.is_empty() {
        return None;
    }
    if p.ends_with('\\') || p.ends_with('/') {
        Some(p.to_string())
    } else {
        Some(format!("{p}\\"))
    }
}

