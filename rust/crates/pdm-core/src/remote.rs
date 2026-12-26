//! 远程文件访问抽象：真实 SFTP 实现 + 内存实现（测试用）。
//!
//! SFTP 使用纯 Rust 的 russh / russh-sftp，不再依赖 libssh2 或 OpenSSL 运行库。

use russh_sftp::client::SftpSession;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(20);
/// TCP/SSH 握手超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 密码认证超时：部分服务器（Windows OpenSSH / 面板 SFTP / 跨境链路）认证应答较慢，15 秒容易误报。
const AUTH_TIMEOUT: Duration = Duration::from_secs(45);
/// 单次连接内批量读写多个文件的外层总超时（覆盖连接 + 认证 + 重试 + 传输）。
const BATCH_TIMEOUT: Duration = Duration::from_secs(150);

#[derive(Debug, Clone)]
pub struct SftpConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

impl SftpConfig {
    pub fn new(host: &str, port: u16, username: &str, password: &str) -> Self {
        Self {
            host: crate::normalize_host(host),
            port: if port == 0 { 22 } else { port },
            username: username.trim().to_string(),
            password: password.to_string(),
        }
    }
}

pub trait RemoteFs {
    /// 读取远程文件；不存在返回 Ok(None)。
    fn download(&self, path: &str) -> Result<Option<Vec<u8>>, String>;
    /// 覆盖写入远程文件（自动创建缺失的父目录）。
    fn upload(&self, path: &str, data: &[u8]) -> Result<(), String>;
    fn exists(&self, path: &str) -> Result<bool, String>;
    fn ensure_dir(&self, dir: &str) -> Result<(), String>;
}

fn parent_dir(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => path[..i].to_string(),
        None => String::new(),
    }
}

/// 是否属于可重试的瞬时连接错误（超时/握手阶段失败）；认证被拒（密码错）不算。
fn is_transient_sftp_error(message: &str) -> bool {
    message.contains("超时")
        || message.starts_with("连接 SFTP 服务器失败")
        || message.starts_with("打开 SFTP 会话失败")
        || message.starts_with("启动 SFTP 子系统失败")
        || message.starts_with("初始化 SFTP 会话失败")
}

// ============================ SFTP ============================

struct ClientHandler;

#[async_trait::async_trait]
impl russh::client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, _key: &russh::keys::key::PublicKey) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

#[derive(Clone)]
pub struct SftpFs {
    cfg: SftpConfig,
}

struct Connection {
    session: russh::client::Handle<ClientHandler>,
    sftp: SftpSession,
}

impl Connection {
    /// 主动结束 SFTP 与 SSH 会话，避免服务器侧残留半开会话导致后续连接排队、认证超时。
    async fn close(self) {
        let _ = self.sftp.close().await;
        let _ = self.session.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }
}

impl SftpFs {
    pub fn new(cfg: SftpConfig) -> Self {
        Self { cfg }
    }

    fn runtime() -> Result<tokio::runtime::Runtime, String> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("创建网络运行时失败: {e}"))
    }

    async fn connect(cfg: &SftpConfig) -> Result<Connection, String> {
        if cfg.host.is_empty() {
            return Err("未配置 SFTP 服务器地址".to_string());
        }
        let config = Arc::new(russh::client::Config::default());
        let mut session = tokio::time::timeout(
            CONNECT_TIMEOUT,
            russh::client::connect(config, (cfg.host.as_str(), cfg.port), ClientHandler),
        )
        .await
        .map_err(|_| format!("连接 SFTP 服务器超时：{}:{}", cfg.host, cfg.port))?
        .map_err(|e| format!("连接 SFTP 服务器失败：{e}"))?;

        let authed = tokio::time::timeout(
            AUTH_TIMEOUT,
            session.authenticate_password(cfg.username.clone(), cfg.password.clone()),
        )
        .await
        .map_err(|_| "SFTP 认证超时".to_string())?
        .map_err(|e| format!("SFTP 认证失败：{e}"))?;
        if !authed {
            return Err("SFTP 认证失败：用户名或密码错误".to_string());
        }

        let channel = session
            .channel_open_session()
            .await
            .map_err(|e| format!("打开 SFTP 会话失败：{e}"))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| format!("启动 SFTP 子系统失败：{e}"))?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| format!("初始化 SFTP 会话失败：{e}"))?;
        Ok(Connection { session, sftp })
    }

    /// 连接 + 认证；遇超时、握手失败等瞬时错误自动重试一次（密码错误等确定性失败不重试）。
    async fn connect_with_retry(cfg: &SftpConfig) -> Result<Connection, String> {
        match Self::connect(cfg).await {
            Ok(conn) => Ok(conn),
            Err(e) if is_transient_sftp_error(&e) => {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                Self::connect(cfg).await
            }
            Err(e) => Err(e),
        }
    }

    fn run_timeout<T, F, Fut>(&self, timeout: Duration, f: F) -> Result<T, String>
    where
        F: FnOnce(SftpConfig) -> Fut,
        Fut: std::future::Future<Output = Result<T, String>>,
    {
        let rt = Self::runtime()?;
        rt.block_on(async move {
            tokio::time::timeout(timeout, f(self.cfg.clone()))
                .await
                .map_err(|_| "SFTP 操作超时".to_string())?
        })
    }

    fn run<T, F, Fut>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(SftpConfig) -> Fut,
        Fut: std::future::Future<Output = Result<T, String>>,
    {
        self.run_timeout(IO_TIMEOUT, f)
    }

    /// 下载较大文件（如升级安装包）：使用独立的较长超时，避免 20 秒默认超时误判。
    pub fn download_with_timeout(&self, path: &str, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
        let path = path.to_string();
        self.run_timeout(timeout, move |cfg| async move {
            let conn = Self::connect_with_retry(&cfg).await?;
            let result = async {
                if !sftp_exists(&conn.sftp, &path).await? {
                    return Ok(None);
                }
                let data = conn.sftp.read(&path).await.map_err(|e| format!("下载远程文件失败：{e}"))?;
                Ok(Some(data))
            }
            .await;
            conn.close().await;
            result
        })
    }

    /// 上传较大文件（如升级安装包）：使用独立的较长超时，避免 20 秒默认超时误判。
    pub fn upload_with_timeout(&self, path: &str, data: &[u8], timeout: Duration) -> Result<(), String> {
        let path = path.to_string();
        let data = data.to_vec();
        self.run_timeout(timeout, move |cfg| async move {
            let conn = Self::connect_with_retry(&cfg).await?;
            let result = async {
                let dir = parent_dir(&path);
                sftp_ensure_dir(&conn.sftp, &dir).await?;
                sftp_write_file(&conn.sftp, &path, &data).await
            }
            .await;
            conn.close().await;
            result
        })
    }

    /// 连接并验证远程目录存在（对应原版 `ConnectSftp`）。
    pub fn test_connection(&self, remote_dir: &str) -> bool {
        self.run(|cfg| async move {
            let conn = Self::connect_with_retry(&cfg).await?;
            let result = if remote_dir.is_empty() {
                Ok(true)
            } else {
                conn.sftp
                    .try_exists(remote_dir.to_string())
                    .await
                    .map_err(|e| format!("检查远程目录失败：{e}"))
            };
            conn.close().await;
            result
        })
        .unwrap_or(false)
    }
    /// 单次 SSH 连接读取多个远程文件（不存在的返回 None）。
    /// 用于登录初始化阶段一次性读取 users.json / setting.dat，避免多次握手。
    pub fn download_batch(&self, paths: &[String]) -> Result<Vec<Option<Vec<u8>>>, String> {
        let paths = paths.to_vec();
        self.run_timeout(BATCH_TIMEOUT, move |cfg| async move {
            let conn = Self::connect_with_retry(&cfg).await?;
            let result = async {
                let mut out = Vec::with_capacity(paths.len());
                for path in &paths {
                    if !sftp_exists(&conn.sftp, path).await? {
                        out.push(None);
                        continue;
                    }
                    let data = conn.sftp.read(path).await.map_err(|e| format!("下载远程文件失败：{e}"))?;
                    out.push(Some(data));
                }
                Ok(out)
            }
            .await;
            conn.close().await;
            result
        })
    }

    /// 单次 SSH 连接写入多个远程文件（自动创建父目录）。
    /// `PDMsetting` 发布时用它一次性写入 users.json 与 setting.dat，避免两次握手触发服务器认证排队。
    pub fn upload_batch(&self, files: &[(String, Vec<u8>)]) -> Result<(), String> {
        let files = files.to_vec();
        self.run_timeout(BATCH_TIMEOUT, move |cfg| async move {
            let conn = Self::connect_with_retry(&cfg).await?;
            let result = async {
                for (path, data) in &files {
                    let dir = parent_dir(path);
                    sftp_ensure_dir(&conn.sftp, &dir).await?;
                    sftp_write_file(&conn.sftp, path, data).await?;
                }
                Ok(())
            }
            .await;
            conn.close().await;
            result
        })
    }
}

async fn sftp_exists(sftp: &SftpSession, path: &str) -> Result<bool, String> {
    sftp.try_exists(path.to_string()).await.map_err(|e| format!("检查远程路径失败：{e}"))
}

/// 覆盖写入远程文件：必须用 `create`（CREATE|TRUNCATE|WRITE）。
/// 注意 `SftpSession::write` 只有 `WRITE` 标志，不会截断旧文件——新内容比旧内容短时，
/// 旧文件尾部会残留，导致 `users.json` 出现“trailing characters”。
async fn sftp_write_file(sftp: &SftpSession, path: &str, data: &[u8]) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut file = sftp
        .create(path.to_string())
        .await
        .map_err(|e| format!("打开远程文件失败：{e}"))?;
    file.write_all(data)
        .await
        .map_err(|e| format!("上传远程文件失败：{e}"))?;
    file.close()
        .await
        .map_err(|e| format!("关闭远程文件失败：{e}"))
}

async fn sftp_ensure_dir(sftp: &SftpSession, dir: &str) -> Result<(), String> {    if dir.is_empty() || dir == "/" {
        return Ok(());
    }
    let mut current = String::new();
    for seg in dir.split('/').filter(|s| !s.is_empty()) {
        current.push('/');
        current.push_str(seg);
        if !sftp_exists(sftp, &current).await? {
            match sftp.create_dir(current.clone()).await {
                Ok(()) => {}
                // 并发创建或已存在时忽略
                Err(e) if sftp_exists(sftp, &current).await.unwrap_or(false) => {
                    let _ = e;
                }
                Err(e) => return Err(format!("创建远程目录 {current} 失败：{e}")),
            }
        }
    }
    Ok(())
}

impl RemoteFs for SftpFs {
    fn exists(&self, path: &str) -> Result<bool, String> {
        let path = path.to_string();
        self.run(move |cfg| async move {
            let conn = Self::connect_with_retry(&cfg).await?;
            let result = sftp_exists(&conn.sftp, &path).await;
            conn.close().await;
            result
        })
    }

    fn download(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        let path = path.to_string();
        self.run_timeout(BATCH_TIMEOUT, move |cfg| async move {
            let conn = Self::connect_with_retry(&cfg).await?;
            let result = async {
                if !sftp_exists(&conn.sftp, &path).await? {
                    return Ok(None);
                }
                let data = conn.sftp.read(path).await.map_err(|e| format!("下载远程文件失败：{e}"))?;
                Ok(Some(data))
            }
            .await;
            conn.close().await;
            result
        })
    }

    fn upload(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.upload_with_timeout(path, data, IO_TIMEOUT)
    }

    fn ensure_dir(&self, dir: &str) -> Result<(), String> {
        let dir = dir.to_string();
        self.run(move |cfg| async move {
            let conn = Self::connect_with_retry(&cfg).await?;
            let result = sftp_ensure_dir(&conn.sftp, &dir).await;
            conn.close().await;
            result
        })
    }
}

// ============================ 内存实现 ============================

#[derive(Default)]
pub struct MemoryFs {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryFs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seed(&self, path: &str, data: &[u8]) {
        self.files.lock().unwrap().insert(path.to_string(), data.to_vec());
    }
}

impl RemoteFs for MemoryFs {
    fn download(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.files.lock().unwrap().get(path).cloned())
    }

    fn upload(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.files.lock().unwrap().insert(path.to_string(), data.to_vec());
        Ok(())
    }

    fn exists(&self, path: &str) -> Result<bool, String> {
        Ok(self.files.lock().unwrap().contains_key(path))
    }

    fn ensure_dir(&self, _dir: &str) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Arc;

    /// 极简只读/可写内存 SFTP 测试桩，行为与 SftpFs 对上，供上层测试复用。
    pub fn sample_config() -> SftpConfig {
        SftpConfig::new("sftp.example.com", 22, "user", "pass")
    }

    #[test]
    fn memory_fs_roundtrip() {
        let fs = Arc::new(MemoryFs::new());
        assert_eq!(fs.download("/a/b.txt").unwrap(), None);
        fs.upload("/a/b.txt", b"hello").unwrap();
        assert!(fs.exists("/a/b.txt").unwrap());
        assert_eq!(fs.download("/a/b.txt").unwrap().unwrap(), b"hello");
    }

    #[test]
    fn config_normalizes_host_and_port() {
        let c = SftpConfig::new("http://example.com/", 0, " u ", "p");
        assert_eq!(c.host, "example.com");
        assert_eq!(c.port, 22);
        assert_eq!(c.username, "u");
    }
}
