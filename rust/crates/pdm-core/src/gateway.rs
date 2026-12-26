//! 鉴权服务客户端（`pdm-gateway` Workers）：白名单登录、取 setting attrs、修改密码。
//!
//! 客户端不持有任何服务器凭据：只提交用户名/密码与本机 `device_id`（DPAPI 保护），
//! 由服务端校验白名单与设备绑定。设备 ID 首次运行时随机生成并用 DPAPI 存到
//! `%LOCALAPPDATA%\PDM tools\device_id.bin`（只有当前 Windows 用户能解开）。

use crate::crypto::{dpapi_protect, dpapi_unprotect, hex_lower};
use crate::paths::user_data_file;
use crate::settings::{CustomAttrs, ATTR_COUNT};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

const DEVICE_ID_FILE: &str = "device_id.bin";

/// 鉴权服务返回的用户信息。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayUser {
    pub username: String,
    pub real_name: String,
    pub email: String,
    pub phone: String,
    pub department: String,
    pub is_admin: bool,
    pub is_active: bool,
    pub locked: bool,
    pub max_devices: i32,
}

/// 登录成功结果：token 只放内存，不落盘。
#[derive(Debug, Clone)]
pub struct GatewayLogin {
    pub token: String,
    pub exp: i64,
    pub user: GatewayUser,
    pub attrs: CustomAttrs,
}

/// 鉴权服务错误（HTTP 状态 + 服务端文案 + 剩余尝试次数）。
#[derive(Debug, Clone)]
pub struct GatewayError {
    pub status: u16,
    pub message: String,
    pub remaining: Option<i32>,
}

impl GatewayError {
    fn network(msg: impl Into<String>) -> Self {
        Self { status: 0, message: msg.into(), remaining: None }
    }
    fn local(msg: impl Into<String>) -> Self {
        Self { status: 0, message: msg.into(), remaining: None }
    }
    /// 账号是否处于锁定状态（HTTP 423）。
    pub fn is_locked(&self) -> bool {
        self.status == 423
    }
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.remaining {
            Some(n) if n > 0 => write!(f, "{}（剩余尝试次数：{n}）", self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

fn agent() -> Result<ureq::Agent, GatewayError> {
    let tls = native_tls::TlsConnector::new().map_err(|e| GatewayError::network(format!("初始化 TLS 失败：{e}")))?;
    let ua = format!("PDM-tools/{}", crate::APP_VERSION);
    Ok(ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .user_agent(&ua)
        .tls_connector(Arc::new(tls))
        .build())
}

/// 规范化鉴权服务地址：允许只写域名（默认补 https://），去掉首尾空白与末尾 `/`。
pub fn normalize_gateway_url(raw: &str) -> Result<String, GatewayError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(GatewayError::local("请输入鉴权服务地址"));
    }
    if text.chars().any(char::is_whitespace) {
        return Err(GatewayError::local("鉴权服务地址不能包含空格"));
    }
    let with_scheme = if text.contains("://") {
        text.to_string()
    } else {
        format!("https://{text}")
    };
    let lower = with_scheme.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &with_scheme[8..]
    } else if lower.starts_with("http://") {
        &with_scheme[7..]
    } else {
        return Err(GatewayError::local("鉴权服务地址必须以 http:// 或 https:// 开头"));
    };
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return Err(GatewayError::local("鉴权服务地址缺少主机名"));
    }
    Ok(with_scheme.trim_end_matches('/').to_string())
}

/// 本机 `device_id`：首次生成 16 字节随机数的十六进制串，DPAPI 落盘；读不到时重新生成。
pub fn device_id() -> String {
    let path = user_data_file(DEVICE_ID_FILE);
    if let Ok(cipher) = fs::read(&path) {
        if let Ok(plain) = dpapi_unprotect(&cipher) {
            let text = String::from_utf8_lossy(&plain).trim().to_string();
            if text.len() >= 16 {
                return text;
            }
        }
    }
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let id = hex_lower(&bytes);
    if let Ok(cipher) = dpapi_protect(id.as_bytes()) {
        let _ = fs::write(&path, cipher);
    }
    id
}

fn parse_attrs(list: &[String]) -> CustomAttrs {
    let mut attrs: CustomAttrs = Default::default();
    for (i, v) in list.iter().take(ATTR_COUNT).enumerate() {
        attrs[i] = v.trim().to_string();
    }
    attrs
}

fn parse_error(status: u16, body: Value) -> GatewayError {
    let message = body
        .get("error")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("鉴权服务返回 HTTP {status}"));
    let remaining = body.get("remaining").and_then(|v| v.as_i64()).map(|n| n as i32);
    GatewayError { status, message, remaining }
}

fn send(method: &str, url: &str, token: Option<&str>, body: Option<Value>) -> Result<Value, GatewayError> {
    let agent = agent()?;
    let mut req = match method {
        "GET" => agent.get(url),
        _ => agent.post(url),
    };
    if let Some(t) = token {
        req = req.set("Authorization", &format!("Bearer {t}"));
    }
    let result = match body {
        Some(b) => req.send_json(b),
        None => req.call(),
    };
    match result {
        Ok(resp) => resp
            .into_json::<Value>()
            .map_err(|e| GatewayError::network(format!("解析鉴权服务响应失败：{e}"))),
        Err(ureq::Error::Status(code, resp)) => {
            let parsed = resp.into_json::<Value>().unwrap_or(Value::Null);
            Err(parse_error(code, parsed))
        }
        Err(ureq::Error::Transport(t)) => Err(GatewayError::network(format!("无法连接鉴权服务：{t}"))),
    }
}

#[derive(Serialize)]
struct LoginRequest<'a> {
    username: &'a str,
    password: &'a str,
    device_id: &'a str,
    device_name: &'a str,
}

#[derive(Deserialize)]
struct LoginResponse {
    token: String,
    #[serde(default)]
    exp: i64,
    #[serde(default)]
    user: GatewayUser,
    #[serde(default)]
    attrs: Vec<String>,
}

/// 用用户名密码 + 本机设备号向鉴权服务登录，成功后返回内存 token 与 attrs（setting.dat 内容）。
pub fn login(base_url: &str, username: &str, password: &str) -> Result<GatewayLogin, GatewayError> {
    let base = normalize_gateway_url(base_url)?;
    let dev = device_id();
    let hostname = std::env::var("COMPUTERNAME").unwrap_or_default();
    let body = serde_json::to_value(LoginRequest {
        username: username.trim(),
        password,
        device_id: &dev,
        device_name: &hostname,
    })
    .map_err(|e| GatewayError::local(e.to_string()))?;
    let resp = send("POST", &format!("{base}/api/login"), None, Some(body))?;
    let parsed: LoginResponse =
        serde_json::from_value(resp).map_err(|e| GatewayError::network(format!("鉴权服务响应格式错误：{e}")))?;
    if parsed.token.is_empty() {
        return Err(GatewayError::network("鉴权服务未返回登录凭据"));
    }
    Ok(GatewayLogin { token: parsed.token, exp: parsed.exp, user: parsed.user, attrs: parse_attrs(&parsed.attrs) })
}

/// 刷新 setting attrs（主界面不需要，仅登录窗刷新/调试用）。
pub fn fetch_settings(base_url: &str, token: &str) -> Result<CustomAttrs, GatewayError> {
    let base = normalize_gateway_url(base_url)?;
    let resp = send("GET", &format!("{base}/api/settings"), Some(token), None)?;
    let list: Vec<String> = resp
        .get("attrs")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    Ok(parse_attrs(&list))
}

/// 修改自己的密码；服务端校验原密码，连续输错 3 次自动永久锁定。
pub fn change_password(base_url: &str, username: &str, old_password: &str, new_password: &str) -> Result<(), GatewayError> {
    let base = normalize_gateway_url(base_url)?;
    let body = serde_json::json!({
        "username": username.trim(),
        "old_password": old_password,
        "new_password": new_password,
    });
    send("POST", &format!("{base}/api/change_password"), None, Some(body))?;
    Ok(())
}

/// 管理员工具（PDMsetting）发布给鉴权服务的用户快照项。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncUser {
    pub username: String,
    pub salt: String,
    pub password_hash: String,
    #[serde(default)]
    pub real_name: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub department: String,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub is_admin: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub max_devices: i32,
}

/// 从 `UserInfo`（服务器 users.json 的条目）构造发布条目。
pub fn sync_user_from_info(u: &crate::models::UserInfo) -> SyncUser {
    SyncUser {
        username: u.Username.trim().to_ascii_lowercase(),
        salt: u.Salt.clone(),
        password_hash: u.PasswordHash.clone(),
        real_name: u.RealName.clone(),
        email: u.Email.clone(),
        phone: u.Phone.clone(),
        department: u.Department.clone(),
        is_active: u.IsActive,
        is_admin: u.IsAdmin,
        locked: u.is_locked(),
        max_devices: 2,
    }
}

/// 管理员账号密码换取短 token（默认 30 分钟有效，只放内存）。
pub fn admin_login(base_url: &str, username: &str, password: &str) -> Result<String, GatewayError> {
    let base = normalize_gateway_url(base_url)?;
    // 管理员密码由部署时随机生成（无空格），这里去掉首尾空白，避免从聊天/文档复制时带入空格导致 401。
    let body = serde_json::json!({ "username": username.trim(), "password": password.trim() });
    let resp = send("POST", &format!("{base}/api/admin/login"), None, Some(body))?;
    let token = resp
        .get("token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_default();
    if token.is_empty() {
        return Err(GatewayError::network("管理员登录未返回 token"));
    }
    Ok(token)
}

/// 鉴权服务中的设备绑定记录。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AdminDevice {
    pub device_id: String,
    pub username: String,
    pub name: String,
    pub created_at: i64,
    /// SQLite 返回 0/1，兼容布尔与整数两种形式。
    #[serde(deserialize_with = "de_boolish")]
    pub revoked: bool,
}

fn de_boolish<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Value::deserialize(deserializer)?;
    Ok(match v {
        Value::Bool(b) => b,
        Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        Value::String(s) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => false,
    })
}

/// 查询设备绑定列表（`username` 为空表示全部）。
pub fn admin_devices(
    base_url: &str,
    admin_token: &str,
    username: Option<&str>,
) -> Result<Vec<AdminDevice>, GatewayError> {
    let base = normalize_gateway_url(base_url)?;
    let mut url = format!("{base}/api/admin/devices");
    if let Some(u) = username.map(str::trim).filter(|s| !s.is_empty()) {
        url.push_str("?username=");
        url.push_str(&url_encode(u));
    }
    let resp = send("GET", &url, Some(admin_token), None)?;
    let list = resp.get("devices").cloned().unwrap_or(Value::Null);
    serde_json::from_value(list).map_err(|e| GatewayError::network(format!("解析设备列表失败：{e}")))
}

/// 禁用或恢复一台设备（revoked=true 禁用；false 恢复启用）。
pub fn admin_device_revoke(
    base_url: &str,
    admin_token: &str,
    device_id: &str,
    revoked: bool,
) -> Result<(), GatewayError> {
    let base = normalize_gateway_url(base_url)?;
    let body = serde_json::json!({ "device_id": device_id, "revoked": revoked });
    send("POST", &format!("{base}/api/admin/device/revoke"), Some(admin_token), Some(body))?;
    Ok(())
}

/// 彻底解绑设备（删除绑定记录，之后任何白名单用户登录都可重新绑定）。
pub fn admin_device_delete(base_url: &str, admin_token: &str, device_id: &str) -> Result<u64, GatewayError> {
    let base = normalize_gateway_url(base_url)?;
    let body = serde_json::json!({ "device_id": device_id });
    let resp = send("POST", &format!("{base}/api/admin/device/delete"), Some(admin_token), Some(body))?;
    Ok(resp.get("deleted").and_then(|v| v.as_u64()).unwrap_or(0))
}

fn url_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 把用户快照与 attrs 原子发布到鉴权服务（未在列表中的用户会被移除并解绑其设备）。
pub fn admin_sync(
    base_url: &str,
    admin_token: &str,
    users: &[SyncUser],
    attrs: &CustomAttrs,
) -> Result<usize, GatewayError> {
    let base = normalize_gateway_url(base_url)?;
    let body = serde_json::json!({ "users": users, "attrs": attrs });
    let resp = send("POST", &format!("{base}/api/admin/sync"), Some(admin_token), Some(body))?;
    Ok(resp.get("users").and_then(|v| v.as_u64()).unwrap_or(users.len() as u64) as usize)
}

/// 把鉴权服务返回的用户信息转换为主界面使用的 `UserInfo`（密码哈希等字段不再下发）。
pub fn to_user_info(user: &GatewayUser, username: &str) -> crate::models::UserInfo {
    crate::models::UserInfo {
        Username: if user.username.is_empty() { username.trim().to_string() } else { user.username.clone() },
        RealName: user.real_name.clone(),
        Email: user.email.clone(),
        Phone: user.phone.clone(),
        Department: user.department.clone(),
        IsActive: user.is_active || !user.locked,
        IsAdmin: user.is_admin,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_gateway_url() {
        assert_eq!(normalize_gateway_url(" https://pdm.example.com/ ").unwrap(), "https://pdm.example.com");
        assert_eq!(normalize_gateway_url("pdm.example.com").unwrap(), "https://pdm.example.com");
        assert_eq!(normalize_gateway_url("http://127.0.0.1:8787").unwrap(), "http://127.0.0.1:8787");
        assert!(normalize_gateway_url("").is_err());
        assert!(normalize_gateway_url("ftp://x").is_err());
        assert!(normalize_gateway_url("a b").is_err());
    }

    #[test]
    fn parses_attrs_to_fixed_array() {
        let list: Vec<String> = [" 名称 ", "图号", "x"].iter().map(|s| s.to_string()).collect();
        let attrs = parse_attrs(&list);
        assert_eq!(attrs[0], "名称");
        assert_eq!(attrs[1], "图号");
        assert_eq!(attrs[2], "x");
        assert_eq!(attrs[9], "");
    }

    #[test]
    fn parses_admin_device_list() {
        let list: Vec<AdminDevice> = serde_json::from_value(serde_json::json!([
            {"device_id":"abc","username":"jd003","name":"WU","created_at":1798264506i64,"revoked":0},
            {"device_id":"def","username":"jd004","name":"PC2","created_at":1798170000i64,"revoked":1},
            {"device_id":"ghi","username":"jd005","name":"PC3","created_at":0,"revoked":false},
            {"device_id":"jkl","username":"jd006","name":"PC4","created_at":0,"revoked":true}
        ]))
        .unwrap();
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].username, "jd003");
        assert!(!list[0].revoked);
        assert!(list[1].revoked);
        assert!(!list[2].revoked);
        assert!(list[3].revoked);
    }

    #[test]
    fn encodes_query_value() {
        assert_eq!(url_encode("jd003"), "jd003");
        assert_eq!(url_encode("a b&c"), "a%20b%26c");
    }

    #[test]
    fn maps_gateway_user_to_userinfo() {
        let gu = GatewayUser {
            username: "alice".into(),
            real_name: "爱丽丝".into(),
            is_admin: true,
            is_active: true,
            ..Default::default()
        };
        let ui = to_user_info(&gu, "alice");
        assert_eq!(ui.Username, "alice");
        assert_eq!(ui.RealName, "爱丽丝");
        assert!(ui.IsAdmin);
        assert!(ui.IsActive);
    }
}
