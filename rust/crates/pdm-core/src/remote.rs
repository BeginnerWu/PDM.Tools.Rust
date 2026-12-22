//! 远程文件访问抽象：真实 SFTP 实现 + 内存实现（测试用）。
//!
//! SFTP 使用纯 Rust 的 russh / russh-sftp，不再依赖 libssh2 或 OpenSSL 运行库。

use russh_sftp::client::SftpSession;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(20);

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
    _session: russh::client::Handle<ClientHandler>,
    sftp: SftpSession,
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
            Duration::from_secs(15),
            russh::client::connect(config, (cfg.host.as_str(), cfg.port), ClientHandler),
        )
        .await
        .map_err(|_| format!("连接 SFTP 服务器超时：{}:{}", cfg.host, cfg.port))?
        .map_err(|e| format!("连接 SFTP 服务器失败：{e}"))?;

        let authed = tokio::time::timeout(
            Duration::from_secs(15),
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
        Ok(Connection { _session: session, sftp })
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
            let conn = Self::connect(&cfg).await?;
            if !sftp_exists(&conn.sftp, &path).await? {
                return Ok(None);
            }
            let data = conn.sftp.read(&path).await.map_err(|e| format!("下载远程文件失败：{e}"))?;
            Ok(Some(data))
        })
    }

    /// 上传较大文件（如升级安装包）：使用独立的较长超时，避免 20 秒默认超时误判。
    pub fn upload_with_timeout(&self, path: &str, data: &[u8], timeout: Duration) -> Result<(), String> {
        let path = path.to_string();
        let data = data.to_vec();
        self.run_timeout(timeout, move |cfg| async move {
            let conn = Self::connect(&cfg).await?;
            let dir = parent_dir(&path);
            sftp_ensure_dir(&conn.sftp, &dir).await?;
            conn.sftp.write(path, &data).await.map_err(|e| format!("上传远程文件失败：{e}"))
        })
    }

    /// 连接并验证远程目录存在（对应原版 `ConnectSftp`）。
    pub fn test_connection(&self, remote_dir: &str) -> bool {
        self.run(|cfg| async move {
            let conn = Self::connect(&cfg).await?;
            if remote_dir.is_empty() {
                return Ok(true);
            }
            conn.sftp
                .try_exists(remote_dir.to_string())
                .await
                .map_err(|e| format!("检查远程目录失败：{e}"))
        })
        .unwrap_or(false)
    }
    /// 单次 SSH 连接读取多个远程文件（不存在的返回 None）。
    /// 用于登录初始化阶段一次性读取 users.json / setting.dat，避免多次握手。
    pub fn download_batch(&self, paths: &[String]) -> Result<Vec<Option<Vec<u8>>>, String> {
        let paths = paths.to_vec();
        self.run(move |cfg| async move {
            let conn = Self::connect(&cfg).await?;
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
        })
    }
}

async fn sftp_exists(sftp: &SftpSession, path: &str) -> Result<bool, String> {
    sftp.try_exists(path.to_string()).await.map_err(|e| format!("检查远程路径失败：{e}"))
}

async fn sftp_ensure_dir(sftp: &SftpSession, dir: &str) -> Result<(), String> {
    if dir.is_empty() || dir == "/" {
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
            let conn = Self::connect(&cfg).await?;
            sftp_exists(&conn.sftp, &path).await
        })
    }

    fn download(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        let path = path.to_string();
        self.run(move |cfg| async move {
            let conn = Self::connect(&cfg).await?;
            if !sftp_exists(&conn.sftp, &path).await? {
                return Ok(None);
            }
            let data = conn.sftp.read(path).await.map_err(|e| format!("下载远程文件失败：{e}"))?;
            Ok(Some(data))
        })
    }

    fn upload(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.upload_with_timeout(path, data, IO_TIMEOUT)
    }

    fn ensure_dir(&self, dir: &str) -> Result<(), String> {
        let dir = dir.to_string();
        self.run(move |cfg| async move {
            let conn = Self::connect(&cfg).await?;
            sftp_ensure_dir(&conn.sftp, &dir).await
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
