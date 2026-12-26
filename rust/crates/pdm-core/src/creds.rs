//! 本地 SFTP 凭据 `server_creds.bin`。
//!
//! - 新格式 `PDM2`：`PDM2` 魔数 + 16 字节随机 IV + AES-256-CBC/PKCS7，
//!   密钥 = SHA256(trim(随机码))；随机码由 `key_source` 从本机文件或远端仓库获取。
//!   更换随机码并重新生成 `server_creds.bin` 后，旧凭据文件立即失效。
//! - 兼容历史格式（固定短语派生密钥的 AES-256-CBC、DPAPI），确保旧部署平滑升级。
//! - 支持环境变量 `PDM_SFTP_USER` / `PDM_SFTP_PASS` / `PDM_SFTP_HOST` / `PDM_SFTP_PORT` 临时覆盖。

use crate::crypto::{
    aes_decrypt, aes_decrypt_v2, aes_encrypt, aes_encrypt_v2, dpapi_protect, dpapi_unprotect, is_pdm2,
};
use crate::key_source;
use crate::paths::exe_dir_file;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

const FILE_NAME: &str = "server_creds.bin";
/// 本地凭据加密密钥（与原部署版 PDM tools 的 server_creds.bin 保持一致）。
/// 可用环境变量 `PDM_CREDS_SECRET` 覆盖。
pub const DEFAULT_SECRET: &str = "PDMToolsCredsV1-ChangeMe";
/// 旧开源占位密钥，仅用于兼容用占位密钥生成的历史凭据文件。
const LEGACY_PLACEHOLDER_SECRET: &str = "CHANGE_ME_TO_A_RANDOM_SECRET";

pub fn creds_secret() -> &'static str {
    option_env!("PDM_CREDS_SECRET").unwrap_or(DEFAULT_SECRET)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// 读取凭据文件时的错误分类（供界面显示明确原因）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredsError {
    /// exe 目录下没有 server_creds.bin。
    NotFound,
    /// 文件为新版 PDM2 格式，但本机无法获取随机码。
    KeyUnavailable(String),
    /// 随机码与 server_creds.bin 不匹配（随机码已更换或文件已失效）。
    KeyMismatch,
    /// 文件损坏或不是有效凭据。
    InvalidFormat,
}

impl CredsError {
    pub fn message(&self) -> String {
        match self {
            CredsError::NotFound => "未找到 server_creds.bin，请联系管理员获取服务器凭据文件".to_string(),
            CredsError::KeyUnavailable(detail) => {
                format!("服务器凭据已启用随机码保护，但本机无法获取随机码：{detail}")
            }
            CredsError::KeyMismatch => {
                "服务器凭据已失效：随机码与 server_creds.bin 不匹配，请联系管理员重新获取凭据文件".to_string()
            }
            CredsError::InvalidFormat => "server_creds.bin 内容格式无效或已损坏".to_string(),
        }
    }
}

fn parse_legacy_creds(bytes: &[u8]) -> Option<ServerCreds> {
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

#[cfg(test)]
fn parse_creds(bytes: &[u8]) -> Option<ServerCreds> {
    parse_legacy_creds(bytes)
}

/// 用指定随机码解密 PDM2 凭据（`None` 表示按历史格式解析）。
pub fn decrypt_creds_with_key(bytes: &[u8], key_code: Option<&str>) -> Result<ServerCreds, CredsError> {
    if is_pdm2(bytes) {
        let code = key_code.ok_or(CredsError::KeyMismatch)?;
        let json = aes_decrypt_v2(code, bytes).map_err(|_| CredsError::KeyMismatch)?;
        return serde_json::from_slice(&json).map_err(|_| CredsError::InvalidFormat);
    }
    parse_legacy_creds(bytes).ok_or(CredsError::InvalidFormat)
}

fn apply_env_overrides(creds: &mut ServerCreds) {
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
}

fn env_credentials() -> Option<ServerCreds> {
    let user = std::env::var("PDM_SFTP_USER").ok().filter(|s| !s.is_empty())?;
    let pass = std::env::var("PDM_SFTP_PASS").unwrap_or_default();
    Some(ServerCreds {
        Username: user,
        Password: pass,
        Host: std::env::var("PDM_SFTP_HOST").ok().filter(|s| !s.is_empty()),
        Port: std::env::var("PDM_SFTP_PORT").ok().and_then(|p| p.parse().ok()),
    })
}

/// 读取指定路径的凭据文件：PDM2 自动按随机码来源解密，旧格式走兼容路径。
pub fn read_credentials_file(path: &Path) -> Result<ServerCreds, CredsError> {
    let bytes = fs::read(path).map_err(|_| CredsError::NotFound)?;
    if is_pdm2(&bytes) {
        let code = key_source::load_key_code().map_err(CredsError::KeyUnavailable)?;
        decrypt_creds_with_key(&bytes, Some(&code))
    } else {
        decrypt_creds_with_key(&bytes, None)
    }
}

/// 读取凭据：优先 exe 同目录 `server_creds.bin`，否则读取环境变量。
pub fn load_credentials() -> Option<ServerCreds> {
    load_credentials_detailed().ok()
}

/// 读取凭据并返回具体失败原因（界面提示用）。
pub fn load_credentials_detailed() -> Result<ServerCreds, CredsError> {
    let path = exe_dir_file(FILE_NAME);
    if path.exists() {
        let mut creds = read_credentials_file(&path)?;
        apply_env_overrides(&mut creds);
        return Ok(creds);
    }
    env_credentials().ok_or(CredsError::NotFound)
}

/// 保存凭据（AES-256-CBC，与原版格式一致；仅历史/兼容用途）。
pub fn save_credentials(creds: &ServerCreds) -> Result<(), String> {
    let json = serde_json::to_vec(creds).map_err(|e| e.to_string())?;
    let cipher = aes_encrypt(creds_secret(), &json)?;
    fs::write(exe_dir_file(FILE_NAME), cipher).map_err(|e| format!("保存凭据失败：{e}"))
}

/// 用随机码生成 `server_creds.bin`（PDM2 格式）并写入 exe 目录。
pub fn save_credentials_with_key(creds: &ServerCreds, key_code: &str) -> Result<(), String> {
    let path = exe_dir_file(FILE_NAME);
    write_credentials_file(&path, creds, key_code)
}

/// 用随机码生成 PDM2 凭据文件到指定路径（管理工具/测试复用）。
pub fn write_credentials_file(path: &Path, creds: &ServerCreds, key_code: &str) -> Result<(), String> {
    let json = serde_json::to_vec(creds).map_err(|e| e.to_string())?;
    let cipher = aes_encrypt_v2(key_code, &json)?;
    fs::write(path, cipher).map_err(|e| format!("保存凭据失败：{e}"))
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
    fn pdm2_file_roundtrip_and_invalidation() {
        let key = crate::crypto::generate_key_code();
        let creds = ServerCreds {
            Username: "sftp_user".into(),
            Password: "secret".into(),
            Host: Some("example.com".into()),
            Port: Some(2222),
        };
        let path = std::env::temp_dir().join(format!(
            "pdm_creds_test_{}_{}.bin",
            std::process::id(),
            crate::crypto::generate_key_code().replace('-', "_")
        ));
        write_credentials_file(&path, &creds, &key).unwrap();
        let bytes = fs::read(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(is_pdm2(&bytes));
        let parsed = decrypt_creds_with_key(&bytes, Some(&key)).unwrap();
        assert_eq!(parsed.Username, "sftp_user");
        assert_eq!(parsed.Host.as_deref(), Some("example.com"));
        // 更换随机码后，旧 server_creds.bin 立即失效
        let new_key = crate::crypto::generate_key_code();
        assert_eq!(decrypt_creds_with_key(&bytes, Some(&new_key)), Err(CredsError::KeyMismatch));
        assert_eq!(decrypt_creds_with_key(&bytes, None), Err(CredsError::KeyMismatch));
    }

    #[test]
    fn legacy_payload_still_decrypts() {
        let json = r#"{"Username":"old","Password":"pw"}"#;
        let cipher = aes_encrypt(DEFAULT_SECRET, json.as_bytes()).unwrap();
        let parsed = decrypt_creds_with_key(&cipher, None).unwrap();
        assert_eq!(parsed.Username, "old");
        // 喂入损坏数据返回格式错误而不是 panic
        assert_eq!(decrypt_creds_with_key(b"not-a-valid-file", None), Err(CredsError::InvalidFormat));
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
