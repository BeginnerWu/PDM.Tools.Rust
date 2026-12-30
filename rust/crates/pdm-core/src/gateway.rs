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
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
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

/// 公共 DNS 兜底列表：系统 `getaddrinfo` 失败时（例如本机网卡同时配置了
/// 114 与被污染返回 NXDOMAIN 的 8.8.8.8，竞速时拿到假应答 → os error 11001），
/// 直接向这些服务器做一次 UDP A 记录查询。
const FALLBACK_DNS_SERVERS: &[&str] = &["223.5.5.5:53", "114.114.114.114:53", "1.1.1.1:53"];

/// ureq 自定义解析器：先走系统解析，失败或结果为空时用 UDP 公共 DNS 兜底。
#[derive(Debug)]
pub(crate) struct ResolverWithFallback;

impl ureq::Resolver for ResolverWithFallback {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        if let Ok(list) = ToSocketAddrs::to_socket_addrs(netloc) {
            let list: Vec<SocketAddr> = list.collect();
            if !list.is_empty() {
                return Ok(list);
            }
        }
        fallback_resolve(netloc)
    }
}

fn split_netloc(netloc: &str) -> Option<(&str, u16)> {
    if let Some(rest) = netloc.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?.parse().ok()?;
        return Some((host, port));
    }
    let (host, port) = netloc.rsplit_once(':')?;
    if host.is_empty() || host.contains(':') {
        return None;
    }
    Some((host, port.parse().ok()?))
}

pub(crate) fn fallback_resolve(netloc: &str) -> io::Result<Vec<SocketAddr>> {
    let (host, port) = split_netloc(netloc)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("无效的地址：{netloc}")))?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let mut last_err: Option<io::Error> = None;
    for server in FALLBACK_DNS_SERVERS {
        match udp_query_a(host, server) {
            Ok(ips) if !ips.is_empty() => {
                return Ok(ips.into_iter().map(|ip| SocketAddr::new(IpAddr::V4(ip), port)).collect());
            }
            Ok(_) => last_err = Some(io::Error::new(io::ErrorKind::NotFound, format!("{server} 未返回 {host} 的 A 记录"))),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("无法解析主机名 {host}"))))
}

fn udp_query_a(host: &str, server: &str) -> io::Result<Vec<Ipv4Addr>> {
    let id: u16 = rand::thread_rng().next_u32() as u16;
    let query = build_dns_query(host, id)?;
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_read_timeout(Some(Duration::from_millis(2500)))?;
    socket.set_write_timeout(Some(Duration::from_millis(1500)))?;
    socket.send_to(&query, server)?;
    let mut buf = [0u8; 1232];
    let (n, _) = socket.recv_from(&mut buf)?;
    parse_dns_a_response(&buf[..n], id)
}

fn build_dns_query(host: &str, id: u16) -> io::Result<Vec<u8>> {
    let host = host.trim_end_matches('.');
    if host.is_empty() || host.len() > 253 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "主机名长度不合法"));
    }
    let mut q = Vec::with_capacity(host.len() + 18);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00]); // RD
    q.extend_from_slice(&[0x00, 0x01, 0, 0, 0, 0, 0, 0]); // QDCOUNT=1
    for label in host.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "主机名标签长度不合法"));
        }
        q.push(bytes.len() as u8);
        q.extend_from_slice(bytes);
    }
    q.push(0);
    q.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]); // QTYPE A / QCLASS IN
    Ok(q)
}

fn skip_dns_name(buf: &[u8], mut pos: usize) -> io::Result<usize> {
    loop {
        let len = *buf
            .get(pos)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "DNS 名称越界"))?;
        if len == 0 {
            return Ok(pos + 1);
        }
        if len & 0xC0 == 0xC0 {
            if pos + 1 >= buf.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "DNS 指针越界"));
            }
            return Ok(pos + 2);
        }
        if len & 0xC0 != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "DNS 名称标签非法"));
        }
        pos += 1 + len as usize;
        if pos > buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "DNS 名称越界"));
        }
    }
}

fn parse_dns_a_response(buf: &[u8], expect_id: u16) -> io::Result<Vec<Ipv4Addr>> {
    if buf.len() < 12 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "DNS 响应过短"));
    }
    let id = u16::from_be_bytes([buf[0], buf[1]]);
    if id != expect_id {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "DNS 响应 ID 不匹配"));
    }
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    let rcode = flags & 0x000F;
    if rcode != 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("DNS 服务器返回错误码 {rcode}")));
    }
    let qd = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let an = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    let mut pos = 12usize;
    for _ in 0..qd {
        pos = skip_dns_name(buf, pos)?;
        pos += 4;
        if pos > buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "DNS 问题区越界"));
        }
    }
    let mut out = Vec::new();
    for _ in 0..an {
        pos = skip_dns_name(buf, pos)?;
        if pos + 10 > buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "DNS 应答区越界"));
        }
        let rtype = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let class = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]);
        let rdlen = u16::from_be_bytes([buf[pos + 8], buf[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "DNS 记录越界"));
        }
        if rtype == 1 && class == 1 && rdlen == 4 {
            out.push(Ipv4Addr::new(buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]));
        }
        pos += rdlen;
    }
    Ok(out)
}

fn agent() -> Result<ureq::Agent, GatewayError> {
    let tls = native_tls::TlsConnector::new().map_err(|e| GatewayError::network(format!("初始化 TLS 失败：{e}")))?;
    let ua = format!("PDM-tools/{}", crate::APP_VERSION);
    Ok(ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .user_agent(&ua)
        .resolver(ResolverWithFallback)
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
    fn builds_dns_query_packet() {
        let q = build_dns_query("a.b", 0x1234).unwrap();
        assert_eq!(
            q,
            vec![
                0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, b'a', 0x01, b'b', 0x00,
                0x00, 0x01, 0x00, 0x01
            ]
        );
        assert!(build_dns_query("", 1).is_err());
        assert!(build_dns_query("a..b", 1).is_err());
    }

    #[test]
    fn parses_dns_a_response_packet() {
        let mut r = vec![0x12, 0x34, 0x81, 0x80, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00];
        r.extend_from_slice(&[0x01, b'a', 0x01, b'b', 0x00, 0x00, 0x01, 0x00, 0x01]);
        r.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x04, 104, 21, 44, 26]);
        let ips = parse_dns_a_response(&r, 0x1234).unwrap();
        assert_eq!(ips, vec![Ipv4Addr::new(104, 21, 44, 26)]);
        assert!(parse_dns_a_response(&r, 0x9999).is_err());
        let mut nx = r.clone();
        nx[3] = 0x83; // RCODE=3 NXDOMAIN
        assert!(parse_dns_a_response(&nx, 0x1234).is_err());
    }

    #[test]
    fn splits_netloc_host_and_port() {
        assert_eq!(split_netloc("pdm.example.com:443"), Some(("pdm.example.com", 443)));
        assert_eq!(split_netloc("[::1]:443"), Some(("::1", 443)));
        assert_eq!(split_netloc("::1"), None);
    }

    #[test]
    fn fallback_resolves_ip_literal_without_network() {
        let addrs = fallback_resolve("127.0.0.1:443").unwrap();
        assert_eq!(addrs, vec!["127.0.0.1:443".parse::<SocketAddr>().unwrap()]);
    }

    #[test]
    #[ignore = "需要网络：手动验证 UDP 兜底解析可用"]
    fn fallback_resolve_live() {
        let addrs = fallback_resolve("pdm.wurunxiang.cloudns.be:443").unwrap();
        assert!(!addrs.is_empty());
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
