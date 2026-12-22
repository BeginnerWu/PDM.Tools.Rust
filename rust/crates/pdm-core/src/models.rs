//! 数据模型：用户、登录结果，JSON 字段名与 Newtonsoft 序列化结果保持一致（PascalCase）。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::Win32::System::SystemInformation::GetLocalTime;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
#[allow(non_snake_case)]
pub struct UserInfo {
    pub Id: i32,
    pub Username: String,
    pub PasswordHash: String,
    pub Salt: String,
    pub RealName: String,
    pub Email: String,
    pub Phone: String,
    pub Department: String,
    pub IsActive: bool,
    pub IsAdmin: bool,
    pub LastLogin: Option<Value>,
    pub LoginCount: i32,
    pub FailedAttempts: i32,
    pub LockedUntil: Option<Value>,
}

impl UserInfo {
    pub const MAX_LOCK_UNTIL: &'static str = "9999-12-31T23:59:59.9999999";

    /// 是否被锁定：`LockedUntil` 存在且晚于当前本地时间。
    pub fn is_locked(&self) -> bool {
        match &self.LockedUntil {
            Some(v) => parse_datetime(v).map(|t| t > local_now_key()).unwrap_or(false),
            None => false,
        }
    }

    pub fn lock_permanently(&mut self) {
        self.LockedUntil = Some(Value::String(Self::MAX_LOCK_UNTIL.to_string()));
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoginResult {
    pub success: bool,
    pub message: String,
    pub user: Option<UserInfo>,
}

impl LoginResult {
    pub fn fail(msg: impl Into<String>) -> Self {
        Self { success: false, message: msg.into(), user: None }
    }
    pub fn ok(user: UserInfo) -> Self {
        Self { success: true, message: "登录成功".to_string(), user: Some(user) }
    }
}

/// 把 `Option<Value>`（ISO8601 字符串）解析为可按本地时间比较的「伪时间戳」（仅用于比较大小）。
fn parse_datetime(v: &Value) -> Option<i64> {
    let s = v.as_str()?.trim();
    if s.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
}

fn local_now_key() -> i64 {
    let st = unsafe { GetLocalTime() };
    days_from_civil(st.wYear as i64, st.wMonth as i64, st.wDay as i64) * 86_400
        + st.wHour as i64 * 3600
        + st.wMinute as i64 * 60
        + st.wSecond as i64
}

/// Howard Hinnant 的 civil-from-days 逆算法。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_newtonsoft_users_json() {
        let json = r#"[
          {"Id":1,"Username":"admin","PasswordHash":"abc","Salt":"c2FsdA==","RealName":"管理员",
           "Email":"","Phone":"","Department":"","IsActive":true,"IsAdmin":true,
           "LastLogin":null,"LoginCount":0,"FailedAttempts":0,"LockedUntil":null}
        ]"#;
        let users: Vec<UserInfo> = serde_json::from_str(json).unwrap();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].Username, "admin");
        assert!(users[0].IsAdmin);
        assert!(!users[0].is_locked());
    }

    #[test]
    fn detects_permanent_lock() {
        let mut u = UserInfo { Username: "a".into(), ..Default::default() };
        assert!(!u.is_locked());
        u.LockedUntil = Some(json!(UserInfo::MAX_LOCK_UNTIL));
        assert!(u.is_locked());
        u.LockedUntil = Some(json!("2000-01-01T00:00:00"));
        assert!(!u.is_locked());
    }

    #[test]
    fn serializes_pascal_case() {
        let u = UserInfo { Id: 2, Username: "u".into(), ..Default::default() };
        let s = serde_json::to_string(&u).unwrap();
        assert!(s.contains("\"Id\":2"));
        assert!(s.contains("\"Username\":\"u\""));
        assert!(s.contains("\"LockedUntil\":null"));
    }
}
