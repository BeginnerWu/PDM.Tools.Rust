//! 随机码（服务器凭据主密钥）的本地与远端来源。
//!
//! 查找优先级：
//! 1. 环境变量 `PDM_KEY_CODE`（测试/临时覆盖）；
//! 2. 本机 `key_code.txt`（exe 同级目录 → `%LOCALAPPDATA%\PDM tools`）；
//! 3. `key_source.txt` 配置的远端 HTTPS 地址（GitHub / Gitee 私有仓库 raw 文件）。
//!
//! `key_source.txt` 格式（UTF-8，`#` 开头为注释）：
//! ```text
//! url=https://raw.githubusercontent.com/OWNER/REPO/main/key_code.txt
//! token_file=repo_token.bin
//! ```
//! 私有仓库令牌用 Windows DPAPI 加密保存在 `%LOCALAPPDATA%\PDM tools\repo_token.bin`
//! （或 `token_file` 指定的文件），只在当前用户下可解密，不随程序分发。
//! 管理员更换随机码后，只需重新生成 `server_creds.bin` 并分发；
//! 旧 `server_creds.bin` 立即因密钥不匹配而失效。

use crate::crypto::{dpapi_protect, dpapi_unprotect, normalize_key_code};
use crate::paths::{exe_dir_file, user_data_file};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// 本机随机码文件名。
pub const KEY_FILE_NAME: &str = "key_code.txt";
/// 远端来源配置文件。
pub const KEY_SOURCE_FILE_NAME: &str = "key_source.txt";
/// 私有仓库令牌（DPAPI 加密）默认文件名。
pub const TOKEN_FILE_NAME: &str = "repo_token.bin";

/// 远端随机码来源配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySourceConfig {
    pub url: String,
    pub token_file: Option<String>,
}

/// 解析 `key_source.txt` 文本。
pub fn parse_key_source(text: &str) -> Result<KeySourceConfig, String> {
    let mut url = String::new();
    let mut token_file = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| format!("key_source.txt 配置行格式错误：{line}"))?;
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().trim_matches('"').to_string();
        match key.as_str() {
            "url" => url = val,
            "token_file" => token_file = if val.is_empty() { None } else { Some(val) },
            _ => {}
        }
    }
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err("key_source.txt 中的 url 必须是 http(s) 地址".to_string());
    }
    Ok(KeySourceConfig { url, token_file })
}

/// 随机码基本校验：去空白后至少 16 个字符，仅含 Base64/Base64URL 常见字符。
pub fn is_valid_key_code(code: &str) -> bool {
    let code = normalize_key_code(code);
    code.len() >= 16
        && code.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/' | '='))
}

/// 读取并校验本机随机码文件。
fn read_key_file(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let code = normalize_key_code(&text).to_string();
    if is_valid_key_code(&code) {
        Some(code)
    } else {
        None
    }
}

fn key_file_candidates() -> Vec<PathBuf> {
    vec![exe_dir_file(KEY_FILE_NAME), user_data_file(KEY_FILE_NAME)]
}

fn source_config_candidates() -> Vec<PathBuf> {
    vec![exe_dir_file(KEY_SOURCE_FILE_NAME), user_data_file(KEY_SOURCE_FILE_NAME)]
}

/// 是否使用查询参数方式传递令牌（Gitee raw 私有文件）。
fn use_query_token(url: &str) -> bool {
    let host_part = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host_part == "gitee.com" || host_part.ends_with(".gitee.com")
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 带令牌的最终请求地址（Gitee 用 `access_token` 查询参数，其它忽略）。
pub fn url_with_token(url: &str, token: &str) -> String {
    if token.is_empty() || !use_query_token(url) {
        return url.to_string();
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}access_token={}", percent_encode(token))
}

/// 是否需要 `Authorization: Bearer` 头（非 Gitee 且提供了令牌）。
pub fn needs_bearer(url: &str, token: &str) -> bool {
    !token.is_empty() && !use_query_token(url)
}

/// 解析令牌文件路径：绝对路径直接使用；相对路径先看配置文件目录，再看用户数据目录。
fn resolve_token_file(config_dir: &Path, configured: Option<&str>) -> PathBuf {
    match configured {
        Some(p) => {
            let path = Path::new(p);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                let beside_config = config_dir.join(path);
                if beside_config.exists() {
                    beside_config
                } else {
                    user_data_file(p)
                }
            }
        }
        None => user_data_file(TOKEN_FILE_NAME),
    }
}

/// 从指定文件读取 DPAPI 保护的令牌。
pub fn load_token_from(path: &Path) -> Option<String> {
    let cipher = fs::read(path).ok()?;
    let plain = dpapi_unprotect(&cipher).ok()?;
    let token = String::from_utf8(plain).ok()?.trim().to_string();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

/// 保存私有仓库令牌（DPAPI 加密，仅当前 Windows 用户可解密）。
pub fn save_repo_token(token: &str) -> Result<(), String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("令牌为空".to_string());
    }
    let cipher = dpapi_protect(token.as_bytes())?;
    fs::write(user_data_file(TOKEN_FILE_NAME), cipher).map_err(|e| format!("保存令牌失败：{e}"))
}

/// 读取默认位置保存的私有仓库令牌。
pub fn load_repo_token() -> Option<String> {
    load_token_from(&user_data_file(TOKEN_FILE_NAME))
}

fn tls_connector() -> Result<Arc<native_tls::TlsConnector>, String> {
    native_tls::TlsConnector::new()
        .map(Arc::new)
        .map_err(|e| format!("初始化系统 TLS 连接器失败：{e}"))
}

/// 从远端 HTTPS 地址拉取随机码；`token` 用于访问私有仓库 raw 文件。
pub fn fetch_remote_key(url: &str, token: Option<&str>) -> Result<String, String> {
    let token = token.unwrap_or("");
    let ua = format!("PDM-tools/{}", crate::APP_VERSION);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .redirects(5)
        .user_agent(&ua)
        .tls_connector(tls_connector()?)
        .build();
    let final_url = url_with_token(url, token);
    let mut req = agent.get(&final_url);
    if needs_bearer(url, token) {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => {
            let hint = match code {
                401 | 403 => "（令牌无效、已过期或无权读取该私有仓库）",
                404 => "（文件不存在、分支错误，或私有仓库令牌缺失）",
                _ => "",
            };
            return Err(format!("获取随机码失败：HTTP {code}{hint}"));
        }
        Err(e) => return Err(format!("获取随机码失败：{e}")),
    };
    let body = resp
        .into_string()
        .map_err(|e| format!("读取随机码响应失败：{e}"))?;
    let code = normalize_key_code(&body).to_string();
    if !is_valid_key_code(&code) {
        return Err("远端返回的不是有效随机码（内容为空或格式不正确）".to_string());
    }
    Ok(code)
}

/// 按优先级加载当前随机码：环境变量 → 本机 key 文件 → 远端配置。
pub fn load_key_code() -> Result<String, String> {
    if let Ok(env_code) = std::env::var("PDM_KEY_CODE") {
        let code = normalize_key_code(&env_code).to_string();
        if is_valid_key_code(&code) {
            return Ok(code);
        }
    }
    for path in key_file_candidates() {
        if let Some(code) = read_key_file(&path) {
            return Ok(code);
        }
    }
    let config_path = source_config_candidates()
        .into_iter()
        .find(|p| p.exists())
        .ok_or_else(|| {
            "未配置随机码：请放置 key_code.txt，或配置 key_source.txt 指向远端随机码".to_string()
        })?;
    let text = fs::read_to_string(&config_path)
        .map_err(|e| format!("读取 {} 失败：{e}", config_path.display()))?;
    let config = parse_key_source(&text)?;
    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    let token_path = resolve_token_file(config_dir, config.token_file.as_deref());
    let token = load_token_from(&token_path);
    fetch_remote_key(&config.url, token.as_deref())
}

/// 仅服务端管理工具使用：把当前随机码写入本机 `key_code.txt`（exe 目录，隐藏属性）。
pub fn save_local_key_code(code: &str) -> Result<(), String> {
    let code = normalize_key_code(code);
    if !is_valid_key_code(code) {
        return Err("随机码格式不正确".to_string());
    }
    let path = exe_dir_file(KEY_FILE_NAME);
    fs::write(&path, code).map_err(|e| format!("保存随机码失败：{e}"))?;
    crate::paths::set_hidden(&path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_source_config() {
        let cfg = parse_key_source(
            "# comment\nurl = https://raw.githubusercontent.com/O/R/main/key_code.txt\ntoken_file=repo_token.bin\n",
        )
        .unwrap();
        assert_eq!(cfg.url, "https://raw.githubusercontent.com/O/R/main/key_code.txt");
        assert_eq!(cfg.token_file.as_deref(), Some("repo_token.bin"));
        assert!(parse_key_source("url=ftp://x").is_err());
        assert!(parse_key_source("no_equals_sign").is_err());
    }

    #[test]
    fn gitee_uses_query_token_github_uses_bearer() {
        let gitee = "https://gitee.com/O/R/raw/main/key_code.txt";
        assert!(use_query_token(gitee));
        assert_eq!(
            url_with_token(gitee, "a+b/c"),
            "https://gitee.com/O/R/raw/main/key_code.txt?access_token=a%2Bb%2Fc"
        );
        assert!(!needs_bearer(gitee, "t"));
        let github = "https://raw.githubusercontent.com/O/R/main/key_code.txt";
        assert!(!use_query_token(github));
        assert_eq!(url_with_token(github, "t"), github);
        assert!(needs_bearer(github, "t"));
    }

    #[test]
    fn key_code_validation() {
        assert!(is_valid_key_code("Q2hlY2tJdE91dF9BbmRfU2VlX1RoaXNfU2VjcmV0"));
        assert!(is_valid_key_code("  abcdefghijklmnop  \r\n"));
        assert!(!is_valid_key_code("短码"));
        assert!(!is_valid_key_code("has space inside the key value"));
        assert!(!is_valid_key_code(""));
    }
}
