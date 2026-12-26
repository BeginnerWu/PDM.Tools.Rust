//! 用户数据（远程 `users.json`）：加载、保存、登录校验、锁定、改密。

use crate::crypto::{generate_salt, hash_password};
use crate::models::{LoginResult, UserInfo};
use crate::remote::RemoteFs;
use serde_json::Value;

pub const USERS_FILE: &str = "users.json";

#[derive(Default)]
pub struct UsersProvider {
    cache: Vec<UserInfo>,
    loaded: bool,
}

/// 解析 `users.json` 原始字节（允许 BOM / 空文件 / 末尾残留旧内容）。
///
/// 旧版 SFTP 写入使用 `SftpSession::write`（只有 WRITE 标志、不截断），新内容比旧文件短时
/// 会在末尾留下旧 JSON 残片，导致出现 “trailing characters”。这里按 JSON 流只读取第一个
/// 完整数组：该数组就是最近一次写入的有效数据；保存后会以截断方式重写成规范文件。
pub fn parse_users(data: &[u8]) -> Result<Vec<UserInfo>, String> {
    let text = String::from_utf8_lossy(data);
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<Vec<UserInfo>>();
    match stream.next() {
        Some(Ok(list)) => Ok(list),
        Some(Err(e)) => Err(format!("解析用户数据失败：{e}")),
        None => Ok(Vec::new()),
    }
}

fn users_path(base_dir: &str) -> String {
    format!("{}/{}", base_dir.trim_end_matches('/'), USERS_FILE)
}

impl UsersProvider {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn cached(&self) -> &[UserInfo] {
        &self.cache
    }

    /// 从远程加载用户列表；文件不存在时创建空数组（与原版一致）。
    pub fn load(&mut self, fs: &dyn RemoteFs, base_dir: &str, force: bool) -> Result<Vec<UserInfo>, String> {
        if self.loaded && !force {
            return Ok(self.cache.clone());
        }
        let path = users_path(base_dir);
        let data = match fs.download(&path)? {
            Some(d) => d,
            None => {
                fs.ensure_dir(base_dir.trim_end_matches('/'))?;
                let init = b"[]".to_vec();
                fs.upload(&path, &init)?;
                init
            }
        };
        let list: Vec<UserInfo> = parse_users(&data)?;
        self.cache = list;
        self.loaded = true;
        Ok(self.cache.clone())
    }

    pub fn save(&self, fs: &dyn RemoteFs, base_dir: &str) -> Result<(), String> {
        let json = serde_json::to_string_pretty(&self.cache).map_err(|e| e.to_string())?;
        fs.upload(&users_path(base_dir), json.as_bytes())
    }

    pub fn get_all(&mut self, fs: &dyn RemoteFs, base_dir: &str) -> Result<Vec<UserInfo>, String> {
        self.load(fs, base_dir, false)
    }

    pub fn get_by_id(&mut self, fs: &dyn RemoteFs, base_dir: &str, id: i32) -> Result<Option<UserInfo>, String> {
        Ok(self.load(fs, base_dir, false)?.into_iter().find(|u| u.Id == id))
    }

    /// 校验用户名与密码（不修改任何数据），返回用户副本。
    pub fn validate_user(&mut self, fs: &dyn RemoteFs, base_dir: &str, username: &str, password: &str) -> LoginResult {
        let list = match self.load(fs, base_dir, false) {
            Ok(l) => l,
            Err(e) => return LoginResult::fail(format!("加载用户数据失败：{e}")),
        };
        let Some(user) = list
            .iter()
            .find(|u| u.Username.eq_ignore_ascii_case(username.trim()))
            .cloned()
        else {
            return LoginResult::fail("用户不存在");
        };
        if !user.IsActive {
            return LoginResult::fail("用户已禁用");
        }
        if user.is_locked() {
            return LoginResult::fail("用户账号已被永久锁定，请联系管理员解锁");
        }
        let hash = hash_password(password, user.Salt.as_str());
        if !hash.eq_ignore_ascii_case(user.PasswordHash.trim()) {
            return LoginResult::fail("用户名或密码错误");
        }
        LoginResult::ok(user)
    }

    /// 永久锁定（或指定时间）账号。
    pub fn lock_user(&mut self, fs: &dyn RemoteFs, base_dir: &str, user_id: i32, lock_until: &str) -> Result<bool, String> {
        self.load(fs, base_dir, false)?;
        let Some(user) = self.cache.iter_mut().find(|u| u.Id == user_id) else {
            return Ok(false);
        };
        user.LockedUntil = Some(Value::String(lock_until.to_string()));
        self.save(fs, base_dir)?;
        Ok(true)
    }

    /// 解除锁定并启用账号。
    pub fn restore_user(&mut self, fs: &dyn RemoteFs, base_dir: &str, user_id: i32) -> Result<bool, String> {
        self.load(fs, base_dir, false)?;
        let Some(user) = self.cache.iter_mut().find(|u| u.Id == user_id) else {
            return Ok(false);
        };
        user.LockedUntil = None;
        user.FailedAttempts = 0;
        user.IsActive = true;
        self.save(fs, base_dir)?;
        Ok(true)
    }

    pub fn update_password(
        &mut self,
        fs: &dyn RemoteFs,
        base_dir: &str,
        user_id: i32,
        new_password: &str,
        use_existing_salt: bool,
    ) -> Result<bool, String> {
        self.load(fs, base_dir, false)?;
        let Some(user) = self.cache.iter_mut().find(|u| u.Id == user_id) else {
            return Ok(false);
        };
        let salt = if use_existing_salt && !user.Salt.is_empty() {
            user.Salt.clone()
        } else {
            generate_salt()
        };
        user.PasswordHash = hash_password(new_password, &salt);
        user.Salt = salt;
        self.save(fs, base_dir)?;
        Ok(true)
    }

    pub fn create_user(&mut self, fs: &dyn RemoteFs, base_dir: &str, mut user: UserInfo, password: &str) -> Result<bool, String> {
        self.load(fs, base_dir, false)?;
        let new_id = self.cache.iter().map(|u| u.Id).max().unwrap_or(0) + 1;
        user.Id = new_id;
        let salt = generate_salt();
        user.PasswordHash = hash_password(password, &salt);
        user.Salt = salt;
        user.IsActive = true;
        self.cache.push(user);
        self.save(fs, base_dir)?;
        Ok(true)
    }

    pub fn delete_user(&mut self, fs: &dyn RemoteFs, base_dir: &str, user_id: i32) -> Result<bool, String> {
        self.load(fs, base_dir, false)?;
        let before = self.cache.len();
        self.cache.retain(|u| u.Id != user_id);
        if self.cache.len() == before {
            return Ok(false);
        }
        self.save(fs, base_dir)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::MemoryFs;

    fn seed_users(fs: &MemoryFs) {
        let salt = generate_salt();
        let hash = hash_password("pass123", &salt);
        let json = format!(
            r#"[{{"Id":1,"Username":"admin","PasswordHash":"{hash}","Salt":"{salt}","RealName":"管理员","Email":"","Phone":"","Department":"","IsActive":true,"IsAdmin":true,"LastLogin":null,"LoginCount":0,"FailedAttempts":0,"LockedUntil":null}},
                {{"Id":2,"Username":"locked","PasswordHash":"x","Salt":"y","IsActive":true,"IsAdmin":false,"LockedUntil":"9999-12-31T23:59:59.9999999"}}]"#
        );
        fs.seed("/data/PDMtools/users.json", json.as_bytes());
    }

    #[test]
    fn validates_login_correctly() {
        let fs = MemoryFs::new();
        seed_users(&fs);
        let mut p = UsersProvider::new();
        let ok = p.validate_user(&fs, "/data/PDMtools", "ADMIN", "pass123");
        assert!(ok.success, "{}", ok.message);
        assert_eq!(ok.user.unwrap().Id, 1);
        let bad = p.validate_user(&fs, "/data/PDMtools", "admin", "wrong");
        assert!(!bad.success);
        assert_eq!(bad.message, "用户名或密码错误");
        let missing = p.validate_user(&fs, "/data/PDMtools", "nobody", "x");
        assert_eq!(missing.message, "用户不存在");
        let locked = p.validate_user(&fs, "/data/PDMtools", "locked", "x");
        assert!(locked.message.contains("锁定"));
    }

    #[test]
    fn creates_missing_users_file_as_empty() {
        let fs = MemoryFs::new();
        let mut p = UsersProvider::new();
        let list = p.load(&fs, "/data/PDMtools", false).unwrap();
        assert!(list.is_empty());
        assert_eq!(fs.download("/data/PDMtools/users.json").unwrap().unwrap(), b"[]");
    }

    #[test]
    fn ignores_trailing_residue_from_untruncated_write() {
        let fs = MemoryFs::new();
        seed_users(&fs);
        let raw = String::from_utf8(fs.download("/data/PDMtools/users.json").unwrap().unwrap()).unwrap();
        let dirty = format!("{raw}\n]\n  {{\"Username\":\"ghost\"}}\n]");
        let list = parse_users(dirty.as_bytes()).unwrap();
        assert!(list.iter().any(|u| u.Username == "admin"));
        assert!(!list.iter().any(|u| u.Username == "ghost"));
    }

    #[test]
    fn lock_then_restore_and_change_password() {
        let fs = MemoryFs::new();
        seed_users(&fs);
        let mut p = UsersProvider::new();
        assert!(p.lock_user(&fs, "/data/PDMtools", 1, UserInfo::MAX_LOCK_UNTIL).unwrap());
        let r = p.validate_user(&fs, "/data/PDMtools", "admin", "pass123");
        assert!(r.message.contains("锁定"));

        // 重新加载（模拟另一台客户端）
        let mut p2 = UsersProvider::new();
        assert!(p2.validate_user(&fs, "/data/PDMtools", "admin", "pass123").message.contains("锁定"));
        p2.restore_user(&fs, "/data/PDMtools", 1).unwrap();
        assert!(p2.update_password(&fs, "/data/PDMtools", 1, "newpass", true).unwrap());

        let mut p3 = UsersProvider::new();
        assert!(p3.validate_user(&fs, "/data/PDMtools", "admin", "pass123").message.contains("错误"));
        assert!(p3.validate_user(&fs, "/data/PDMtools", "admin", "newpass").success);
    }

    #[test]
    fn creates_and_deletes_user() {
        let fs = MemoryFs::new();
        seed_users(&fs);
        let mut p = UsersProvider::new();
        let u = UserInfo { Username: "bob".into(), ..Default::default() };
        p.create_user(&fs, "/data/PDMtools", u, "bobpass").unwrap();
        assert!(p.validate_user(&fs, "/data/PDMtools", "bob", "bobpass").success);
        let id = p.validate_user(&fs, "/data/PDMtools", "bob", "bobpass").user.unwrap().Id;
        assert!(p.delete_user(&fs, "/data/PDMtools", id).unwrap());
        assert_eq!(p.validate_user(&fs, "/data/PDMtools", "bob", "bobpass").message, "用户不存在");
    }
}
