//! 本地 SFTP 凭据 `server_creds.bin`。
//!
//! 默认使用与原 C# 版完全一致的 AES-256-CBC 格式；同时兼容 DPAPI 格式，
//! 并支持用环境变量 `PDM_SFTP_USER` / `PDM_SFTP_PASS` / `PDM_SFTP_HOST` / `PDM_SFTP_PORT` 临时覆盖（便于测试与 CI）。

use crate::crypto::{aes_decrypt, aes_encrypt, dpapi_protect, dpapi_unprotect};
use crate::paths::exe_dir_file;
use serde::{Deserialize, Serialize};
use std::fs;

const FILE_NAME: &str = "server_creds.bin";
/// 本地凭据加密密钥（与原部署版 PDM tools 的 server_creds.bin 保持一致）。
/// 可用环境变量 `PDM_CREDS_SECRET` 覆盖。
pub const DEFAULT_SECRET: &str = "PDMToolsCredsV1-ChangeMe";
/// 旧开源占位密钥，仅用于兼容用占位密钥生成的历史凭据文件。
const LEGACY_PLACEHOLDER_SECRET: &str = "CHANGE_ME_TO_A_RANDOM_SECRET";

pub fn creds_secret() -> &'static str {
    option_env!("PDM_CREDS_SECRET").unwrap_or(DEFAULT_SECRET)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
#[allow(non_snake_case)]
pub struct ServerCreds {
    pub Username: String,
    pub Password: String,
    /// 可选：在凭据文件中直接指定 SFTP 主机与端口（新格式扩展）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub Host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub Port: Option<u16>,
}

impl ServerCreds {
    pub fn is_valid(&self) -> bool {
        !self.Username.trim().is_empty()
    }
}

fn parse_creds(bytes: &[u8]) -> Option<ServerCreds> {
    let json = [
        creds_secret(),
        DEFAULT_SECRET,
        LEGACY_PLACEHOLDER_SECRET,
    ]
    .into_iter()
    .find_map(|secret| aes_decrypt(secret, bytes).ok())
    .or_else(|| dpapi_unprotect(bytes).ok())?;
    let creds: ServerCreds = serde_json::from_slice(&json).ok()?;
    Some(creds)
}

/// 读取凭据：优先 exe 同目录 `server_creds.bin`，否则读取环境变量。
pub fn load_credentials() -> Option<ServerCreds> {
    let path = exe_dir_file(FILE_NAME);
    if let Ok(bytes) = fs::read(&path) {
        if let Some(mut creds) = parse_creds(&bytes) {
            // 环境变量可覆盖凭据文件中的同名字段（测试便利）。
            if let Ok(u) = std::env::var("PDM_SFTP_USER") {
                if !u.is_empty() {
                    creds.Username = u;
                }
            }
            if let Ok(p) = std::env::var("PDM_SFTP_PASS") {
                creds.Password = p;
            }
            if let Ok(h) = std::env::var("PDM_SFTP_HOST") {
                if !h.is_empty() {
                    creds.Host = Some(h);
                }
            }
            if let Ok(port) = std::env::var("PDM_SFTP_PORT") {
                if let Ok(p) = port.parse() {
                    creds.Port = Some(p);
                }
            }
            return Some(creds);
        }
    }
    let user = std::env::var("PDM_SFTP_USER").ok().filter(|s| !s.is_empty())?;
    let pass = std::env::var("PDM_SFTP_PASS").unwrap_or_default();
    Some(ServerCreds {
        Username: user,
        Password: pass,
        Host: std::env::var("PDM_SFTP_HOST").ok().filter(|s| !s.is_empty()),
        Port: std::env::var("PDM_SFTP_PORT").ok().and_then(|p| p.parse().ok()),
    })
}

/// 保存凭据（AES-256-CBC，与原版格式一致）。
pub fn save_credentials(creds: &ServerCreds) -> Result<(), String> {
    let json = serde_json::to_vec(creds).map_err(|e| e.to_string())?;
    let cipher = aes_encrypt(creds_secret(), &json)?;
    fs::write(exe_dir_file(FILE_NAME), cipher).map_err(|e| format!("保存凭据失败：{e}"))
}

/// 仅测试用：DPAPI 格式写出（验证双格式兼容）。
pub fn save_credentials_dpapi(creds: &ServerCreds) -> Result<(), String> {
    let json = serde_json::to_vec(creds).map_err(|e| e.to_string())?;
    let cipher = dpapi_protect(&json)?;
    fs::write(exe_dir_file(FILE_NAME), cipher).map_err(|e| format!("保存凭据失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_aes_payload_like_dotnet() {
        let json = r#"{"Username":"u","Password":"p"}"#;
        let cipher = aes_encrypt(creds_secret(), json.as_bytes()).unwrap();
        let creds = parse_creds(&cipher).unwrap();
        assert_eq!(creds.Username, "u");
        assert_eq!(creds.Password, "p");
        assert!(creds.Host.is_none());
    }

    #[test]
    fn parses_dpapi_payload() {
        let json = br#"{"Username":"u2","Password":"p2","Host":"h","Port":2222}"#;
        let cipher = dpapi_protect(json).unwrap();
        let creds = parse_creds(&cipher).unwrap();
        assert_eq!(creds.Username, "u2");
        assert_eq!(creds.Host.as_deref(), Some("h"));
        assert_eq!(creds.Port, Some(2222));
    }
}
