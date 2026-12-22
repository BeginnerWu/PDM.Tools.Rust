//! 本地登录配置 `config.dat`：每行一条 Base64(DPAPI(UTF8))，第 3 行明文 `1/0` 表示记住密码。

use crate::crypto::{dpapi_protect, dpapi_unprotect};
use crate::paths::{clear_attributes, ensure_data_file, set_hidden, user_data_file};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::fs;

const FILE_NAME: &str = "config.dat";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalConfig {
    pub server: String,
    pub username: String,
    pub remember_password: bool,
    pub password: String,
}

fn encrypt_line(plain: &str) -> String {
    match dpapi_protect(plain.as_bytes()) {
        Ok(c) => STANDARD.encode(c),
        Err(_) => String::new(),
    }
}

fn decrypt_line(cipher: &str) -> String {
    let cipher = cipher.trim();
    if cipher.is_empty() {
        return String::new();
    }
    match STANDARD.decode(cipher).ok().and_then(|b| dpapi_unprotect(&b).ok()) {
        Some(p) => String::from_utf8_lossy(&p).into_owned(),
        None => String::new(),
    }
}

/// 读取配置；文件不存在或无法解密时返回空配置（不报错，与原版一致）。
pub fn load_config() -> LocalConfig {
    let path = ensure_data_file(FILE_NAME);
    let Ok(content) = fs::read_to_string(&path) else {
        return LocalConfig::default();
    };
    clear_attributes(&path);
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() < 3 {
        return LocalConfig::default();
    }
    let mut cfg = LocalConfig {
        server: decrypt_line(lines[0]),
        username: decrypt_line(lines[1]),
        remember_password: lines[2].trim() == "1",
        password: String::new(),
    };
    if cfg.remember_password && lines.len() >= 4 && !lines[3].trim().is_empty() {
        cfg.password = decrypt_line(lines[3]);
    }
    cfg
}

/// 写入配置（DPAPI 当前用户加密，文件设为隐藏）。
pub fn save_config(cfg: &LocalConfig) -> Result<(), String> {
    let path = user_data_file(FILE_NAME);
    if path.exists() {
        clear_attributes(&path);
    }
    let mut lines = vec![
        encrypt_line(cfg.server.trim()),
        encrypt_line(cfg.username.trim()),
        if cfg.remember_password { "1".to_string() } else { "0".to_string() },
    ];
    if cfg.remember_password {
        lines.push(encrypt_line(&cfg.password));
    } else {
        lines.push(String::new());
    }
    fs::write(&path, lines.join("\r\n")).map_err(|e| format!("保存配置失败：{e}"))?;
    set_hidden(&path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_line_roundtrip() {
        let enc = encrypt_line("sftp.example.com");
        assert_ne!(enc, "sftp.example.com");
        assert_eq!(decrypt_line(&enc), "sftp.example.com");
        assert_eq!(decrypt_line("not-base64!!"), "");
    }
}
