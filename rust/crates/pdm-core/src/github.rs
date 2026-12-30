//! GitHub Release 更新检查与下载。
//!
//! 发布仓库固定为 `BeginnerWu/PDM.Tools.Rust`（Release 标签形如 `v1.0.0`）。
//! 更新检查直接访问网页版 `https://github.com/<repo>/releases/latest` 的 302 跳转，
//! 从 `Location` 解析最新标签，不依赖 `api.github.com`：
//! - 不受 GitHub REST API 每小时 60 次的匿名调用配额限制；
//! - 部分网络环境会把 `api.github.com` 重定向到 `github.com` 导致 API 404，网页地址仍可用。
//! 安装包按发布约定 `PDM-tools-<version>-win-x64.msi` 拼出直链下载。

use crate::version::{is_newer, parse_version};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// GitHub 发布仓库（owner/repo）。
pub const GITHUB_REPO: &str = "BeginnerWu/PDM.Tools.Rust";

/// 最新正式 Release 的网页地址（302 跳转到 `/releases/tag/<tag>`）。
pub fn latest_release_page_url() -> String {
    format!("https://github.com/{GITHUB_REPO}/releases/latest")
}

/// 解析后的最新 Release 信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// 原始标签名，如 `v1.0.1`。
    pub tag_name: String,
    /// 去掉前缀 v 的版本号，如 `1.0.1`。
    pub version: String,
    /// 选中的安装包文件名，如 `PDM-tools-1.0.1-win-x64.msi`。
    pub asset_name: String,
    /// 安装包下载地址。
    pub download_url: String,
    /// Release 页面地址。
    pub html_url: String,
}

fn tls_connector() -> Result<Arc<native_tls::TlsConnector>, String> {
    native_tls::TlsConnector::new()
        .map(Arc::new)
        .map_err(|e| format!("初始化系统 TLS 连接器失败：{e}"))
}

/// 查询最新版本用的 Agent：不自动跟随重定向，便于从 302 的 `Location` 读取标签。
fn lookup_agent_with_timeouts(
    connect: Duration,
    total: Duration,
) -> Result<ureq::Agent, String> {
    let ua = format!("PDM-tools/{}", crate::APP_VERSION);
    // ureq 只启用 native-tls 而未启用默认 rustls 时不会自动使用 TLS 后端，必须显式注入 connector；
    // 否则 HTTPS 请求会直接失败：no TLS backend is configured。
    Ok(ureq::AgentBuilder::new()
        .timeout_connect(connect)
        .timeout(total)
        .redirects(0)
        .user_agent(&ua)
        .resolver(crate::gateway::ResolverWithFallback)
        .tls_connector(tls_connector()?)
        .build())
}

fn download_agent() -> Result<ureq::Agent, String> {
    let ua = format!("PDM-tools/{}", crate::APP_VERSION);
    Ok(ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .user_agent(&ua)
        .resolver(crate::gateway::ResolverWithFallback)
        .tls_connector(tls_connector()?)
        .build())
}

fn http_error(action: &str, err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, _) => {
            let hint = match code {
                404 => "（仓库或 Release 不存在；若仓库为私有，请将其设为公开）",
                403 | 429 => "（GitHub 访问受限或被限流）",
                _ => "",
            };
            format!("{action}失败：HTTP {code}{hint}")
        }
        ureq::Error::Transport(t) => format!("{action}失败：{t}"),
    }
}

/// 从 `https://github.com/<repo>/releases/tag/<tag>`（或相对路径）中提取标签名。
pub fn parse_tag_from_release_location(location: &str) -> Option<String> {
    let location = location.trim().split(['?', '#']).next().unwrap_or("");
    let marker = "/releases/tag/";
    let idx = location.find(marker)?;
    let tag = location[idx + marker.len()..].trim_end_matches('/');
    if tag.is_empty() || tag.contains('/') {
        return None;
    }
    Some(tag.to_string())
}

/// 按发布约定由标签生成 Release 信息（安装包名 `PDM-tools-<version>-win-x64.msi`）。
pub fn release_info_from_tag(tag: &str) -> Result<ReleaseInfo, String> {
    let tag = tag.trim();
    let version = tag
        .trim_start_matches(|c: char| c == 'v' || c == 'V')
        .to_string();
    if parse_version(&version).is_none() {
        return Err(format!("GitHub Release 版本号无效：{tag}"));
    }
    let asset_name = format!("PDM-tools-{version}-win-x64.msi");
    let download_url = format!(
        "https://github.com/{GITHUB_REPO}/releases/download/{tag}/{asset_name}"
    );
    let html_url = format!("https://github.com/{GITHUB_REPO}/releases/tag/{tag}");
    Ok(ReleaseInfo {
        tag_name: tag.to_string(),
        version,
        asset_name,
        download_url,
        html_url,
    })
}

/// 获取 GitHub 最新正式 Release 信息。
pub fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    fetch_latest_release_with_timeouts(Duration::from_secs(8), Duration::from_secs(20))
}

/// 按指定连接/总超时获取 GitHub 最新正式 Release 信息。
pub fn fetch_latest_release_with_timeouts(
    connect: Duration,
    total: Duration,
) -> Result<ReleaseInfo, String> {
    let url = latest_release_page_url();
    let response = lookup_agent_with_timeouts(connect, total)?
        .get(&url)
        .set("Accept", "text/html,application/xhtml+xml")
        .call()
        .map_err(|e| http_error("获取 GitHub 最新版本", e))?;
    let status = response.status();
    if !(300..=399).contains(&status) {
        return Err(format!(
            "获取 GitHub 最新版本失败：HTTP {status}（预期重定向到最新 Release 页面）"
        ));
    }
    let location = response.header("Location").unwrap_or("").to_string();
    let tag = parse_tag_from_release_location(&location)
        .ok_or_else(|| format!("无法从 GitHub 重定向地址解析版本号：{location}"))?;
    release_info_from_tag(&tag)
}

/// 归一化鉴权服务地址：允许用户只填域名（如 `pdm.example.com`）或带尾部 `/`、首尾空白，
/// 统一补全 `https://` 并去掉末尾 `/`，避免后续拼接 `/api/version` 时得到相对 URL
/// （ureq 会报 `Bad URL: RelativeUrlWithoutBase`）。
fn normalize_gateway_base(gateway_base: &str) -> Result<String, String> {
    crate::gateway::normalize_gateway_url(gateway_base).map_err(|e| format!("鉴权服务地址无效：{e}"))
}

/// 通过鉴权服务（Cloudflare Worker）查询 GitHub 最新 Release。
///
/// 部分网络环境无法直连 github.com（连接超时、DNS 被固定到不可达 IP），但鉴权服务通常可达；
/// Worker 的 `/api/version` 由 Cloudflare 出口访问 GitHub 并返回 `{ tag, version }`。
pub fn fetch_latest_release_via_gateway(
    gateway_base: &str,
    connect: Duration,
    total: Duration,
) -> Result<ReleaseInfo, String> {
    let base = normalize_gateway_base(gateway_base)?;
    let url = format!("{base}/api/version");
    let response = lookup_agent_with_timeouts(connect, total)?
        .get(&url)
        .set("Accept", "application/json")
        .call()
        .map_err(|e| http_error("通过鉴权服务获取最新版本", e))?;
    let text = response
        .into_string()
        .map_err(|e| format!("读取鉴权服务版本信息失败：{e}"))?;
    parse_gateway_version(&text)
}

#[derive(serde::Deserialize)]
struct GatewayVersionResp {
    #[serde(default)]
    tag: String,
    #[serde(default)]
    version: String,
}

fn parse_gateway_version(text: &str) -> Result<ReleaseInfo, String> {
    let resp: GatewayVersionResp =
        serde_json::from_str(text).map_err(|e| format!("版本信息不是有效 JSON：{e}"))?;
    let mut tag = resp.tag.trim().to_string();
    if tag.is_empty() {
        let v = resp.version.trim();
        if v.is_empty() {
            return Err("版本信息缺少 tag/version".to_string());
        }
        tag = format!("v{}", v.trim_start_matches(|c: char| c == 'v' || c == 'V'));
    }
    release_info_from_tag(&tag)
}

/// 获取 GitHub 最新正式 Release：先查鉴权服务 `/api/version`，失败再直连 GitHub。
pub fn fetch_latest_release_auto(
    gateway_base: &str,
    connect: Duration,
    total: Duration,
) -> Result<ReleaseInfo, String> {
    match fetch_latest_release_via_gateway(gateway_base, connect, total) {
        Ok(release) => Ok(release),
        Err(gateway_err) => fetch_latest_release_with_timeouts(connect, total)
            .map_err(|gh_err| format!("鉴权服务：{gateway_err}；GitHub 直连：{gh_err}")),
    }
}

/// 查询是否有比 `current_version` 更新的正式版本；无更新返回 `Ok(None)`。
pub fn check_for_update(current_version: &str) -> Result<Option<ReleaseInfo>, String> {
    let release = fetch_latest_release()?;
    if is_newer(&release.version, current_version) {
        Ok(Some(release))
    } else {
        Ok(None)
    }
}

/// 带超时的更新检查（登录前同步等待结果时使用更短的超时，避免阻塞登录）。
pub fn check_for_update_with_timeouts(
    current_version: &str,
    connect: Duration,
    total: Duration,
) -> Result<Option<ReleaseInfo>, String> {
    let release = fetch_latest_release_with_timeouts(connect, total)?;
    if is_newer(&release.version, current_version) {
        Ok(Some(release))
    } else {
        Ok(None)
    }
}

/// 带超时的更新检查：先通过鉴权服务查询最新版本，失败再直连 GitHub。
pub fn check_for_update_auto(
    gateway_base: &str,
    current_version: &str,
    connect: Duration,
    total: Duration,
) -> Result<Option<ReleaseInfo>, String> {
    let release = fetch_latest_release_auto(gateway_base, connect, total)?;
    if is_newer(&release.version, current_version) {
        Ok(Some(release))
    } else {
        Ok(None)
    }
}

/// 校验安装包文件名必须是纯文件名。
pub fn validate_asset_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\n')
        || name.contains('\r')
    {
        return Err(format!("安装包名称无效：{name}"));
    }
    Ok(())
}

/// 下载 Release 中的 MSI 安装包到 `dest`（直连 GitHub）。
///
/// 先写入 `<文件名>.part`，下载完整并校验长度后再重命名为目标文件；
/// `progress(downloaded, total)` 会随下载进度回调（`total` 可能未知）。
pub fn download_release_asset<F>(
    release: &ReleaseInfo,
    dest: &Path,
    progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, Option<u64>),
{
    download_asset_from_url(&release.download_url, &release.asset_name, dest, progress)
}

/// 下载 Release 安装包：优先走鉴权服务的 `/api/download/<asset>` 中转（GitHub 不可达时仍可下载），
/// 失败再回退 GitHub 直连。
pub fn download_release_asset_auto<F>(
    release: &ReleaseInfo,
    gateway_base: &str,
    dest: &Path,
    mut progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, Option<u64>),
{
    validate_asset_name(&release.asset_name)?;
    // 与版本检查一致：先归一化鉴权地址；未配置或地址非法时跳过中转，直接走 GitHub 直链。
    let Ok(base) = normalize_gateway_base(gateway_base) else {
        return download_asset_from_url(&release.download_url, &release.asset_name, dest, progress);
    };
    let encoded = release.asset_name.replace(' ', "%20");
    let gateway_url = format!("{base}/api/download/{encoded}");
    match download_asset_from_url(&gateway_url, &release.asset_name, dest, &mut progress) {
        Ok(()) => Ok(()),
        Err(gateway_err) => {
            download_asset_from_url(&release.download_url, &release.asset_name, dest, progress)
                .map_err(|gh_err| {
                    format!("鉴权服务下载失败（{gateway_err}）；GitHub 直连下载也失败（{gh_err}）")
                })
        }
    }
}

fn download_asset_from_url<F>(
    url: &str,
    asset_name: &str,
    dest: &Path,
    mut progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, Option<u64>),
{
    validate_asset_name(asset_name)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建下载目录失败：{e}"))?;
    }
    let response = download_agent()?
        .get(url)
        .call()
        .map_err(|e| http_error("下载安装包", e))?;
    let total = response
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok());
    let mut reader = response.into_reader();

    let file_name = dest
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "PDM tools.msi".to_string());
    let part_path = dest.with_file_name(format!("{file_name}.part"));
    let result = (|| -> Result<u64, String> {
        let file = File::create(&part_path).map_err(|e| format!("创建临时文件失败：{e}"))?;
        let mut writer = BufWriter::new(file);
        let mut buf = [0u8; 64 * 1024];
        let mut downloaded: u64 = 0;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("下载安装包中断：{e}"))?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("写入安装包失败：{e}"))?;
            downloaded += n as u64;
            progress(downloaded, total);
        }
        writer.flush().map_err(|e| format!("写入安装包失败：{e}"))?;
        if downloaded == 0 {
            return Err("下载的安装包内容为空".to_string());
        }
        if let Some(expected) = total {
            if expected != downloaded {
                return Err(format!(
                    "安装包下载不完整：期望 {expected} 字节，实际 {downloaded} 字节"
                ));
            }
        }
        Ok(downloaded)
    })();

    let downloaded = match result {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_file(&part_path);
            return Err(e);
        }
    };
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&part_path, dest).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        format!("保存安装包失败：{e}")
    })?;
    progress(downloaded, Some(downloaded));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn parses_tag_from_release_redirect_location() {
        assert_eq!(
            parse_tag_from_release_location(
                "https://github.com/BeginnerWu/PDM.Tools.Rust/releases/tag/v1.2.3"
            ),
            Some("v1.2.3".to_string())
        );
        assert_eq!(
            parse_tag_from_release_location("/BeginnerWu/PDM.Tools.Rust/releases/tag/v1.2.3?x=1"),
            Some("v1.2.3".to_string())
        );
        assert_eq!(
            parse_tag_from_release_location("https://github.com/BeginnerWu/PDM.Tools.Rust/releases"),
            None
        );
        assert_eq!(parse_tag_from_release_location(""), None);
    }

    #[test]
    fn builds_release_info_and_download_url_from_tag() {
        let info = release_info_from_tag("v1.2.3").unwrap();
        assert_eq!(info.tag_name, "v1.2.3");
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.asset_name, "PDM-tools-1.2.3-win-x64.msi");
        assert_eq!(
            info.download_url,
            "https://github.com/BeginnerWu/PDM.Tools.Rust/releases/download/v1.2.3/PDM-tools-1.2.3-win-x64.msi"
        );
        assert_eq!(
            info.html_url,
            "https://github.com/BeginnerWu/PDM.Tools.Rust/releases/tag/v1.2.3"
        );
        let plain = release_info_from_tag("1.4.0").unwrap();
        assert_eq!(plain.version, "1.4.0");
        assert_eq!(plain.asset_name, "PDM-tools-1.4.0-win-x64.msi");
    }

    #[test]
    fn rejects_invalid_tag_and_asset_names() {
        assert!(release_info_from_tag("bad-tag").is_err());
        assert!(release_info_from_tag("").is_err());
        assert!(validate_asset_name("PDM tools.msi").is_ok());
        for bad in ["", "../a.msi", "a/b.msi", "a\\b.msi", "x\n.msi"] {
            assert!(validate_asset_name(bad).is_err());
        }
    }

    #[test]
    fn downloads_asset_to_destination_with_progress() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = b"fake-msi-payload-1234567890".to_vec();
        let body_for_server = body.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0u8; 2048];
            let _ = stream.read(&mut req);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_for_server.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&body_for_server).unwrap();
        });
        let release = ReleaseInfo {
            tag_name: "v1.0.1".to_string(),
            version: "1.0.1".to_string(),
            asset_name: "PDM tools.msi".to_string(),
            download_url: format!("http://{addr}/PDM%20tools.msi"),
            html_url: String::new(),
        };
        let dir = std::env::temp_dir().join(format!(
            "pdm-github-dl-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("PDM tools.msi");
        let mut calls = 0u32;
        download_release_asset(&release, &dest, |_, _| calls += 1).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);
        assert!(calls >= 1);
        assert!(!dest.with_file_name("PDM tools.msi.part").exists());
        let _ = fs::remove_dir_all(&dir);
        server.join().unwrap();
    }

    #[test]
    fn update_comparison_handles_three_and_four_part_versions() {
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0.0"));
    }

    #[test]
    fn parses_gateway_version_responses() {
        let info = parse_gateway_version(r#"{"tag":"v1.0.10","version":"1.0.10"}"#).unwrap();
        assert_eq!(info.tag_name, "v1.0.10");
        assert_eq!(info.version, "1.0.10");
        assert_eq!(info.asset_name, "PDM-tools-1.0.10-win-x64.msi");
        let info2 = parse_gateway_version(r#"{"version":"1.0.11"}"#).unwrap();
        assert_eq!(info2.tag_name, "v1.0.11");
        assert!(parse_gateway_version(r#"{"foo":1}"#).is_err());
        assert!(parse_gateway_version("not json").is_err());
    }

    #[test]
    fn normalizes_gateway_base_before_building_urls() {
        assert_eq!(
            normalize_gateway_base("pdm.wurunxiang.cloudns.be").unwrap(),
            "https://pdm.wurunxiang.cloudns.be"
        );
        assert_eq!(
            normalize_gateway_base("  https://pdm.wurunxiang.cloudns.be/  ").unwrap(),
            "https://pdm.wurunxiang.cloudns.be"
        );
        assert_eq!(
            normalize_gateway_base("http://127.0.0.1:8787/").unwrap(),
            "http://127.0.0.1:8787"
        );
        assert!(normalize_gateway_base("   ").is_err());
        assert!(normalize_gateway_base("bad host").is_err());
    }

    #[test]
    #[ignore = "需要网络：验证经鉴权服务 /api/version 检查更新可用"]
    fn check_for_update_auto_live() {
        let server = "https://pdm.wurunxiang.cloudns.be";
        let found = check_for_update_auto(
            server,
            "1.0.8",
            Duration::from_secs(5),
            Duration::from_secs(10),
        )
        .expect("查询最新版本失败");
        let release = found.expect("1.0.8 应检测到更新版本");
        assert!(is_newer(&release.version, "1.0.8"));
        assert_eq!(release.asset_name, format!("PDM-tools-{}-win-x64.msi", release.version));
    }

    #[test]
    #[ignore = "需要网络：验证不带 https:// 的域名也可经鉴权服务检查更新"]
    fn check_for_update_auto_live_without_scheme() {
        let server = "pdm.wurunxiang.cloudns.be";
        let found = check_for_update_auto(
            server,
            "1.0.8",
            Duration::from_secs(5),
            Duration::from_secs(10),
        )
        .expect("查询最新版本失败");
        let release = found.expect("1.0.8 应检测到更新版本");
        assert!(is_newer(&release.version, "1.0.8"));
    }

    #[test]
    fn gateway_version_and_download_work_through_single_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = b"msi-from-gateway".to_vec();
        let payload_srv = payload.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let text = String::from_utf8_lossy(&req[..n]);
                let body: Vec<u8> = if text.starts_with("GET /api/version") {
                    br#"{"tag":"v1.0.10","version":"1.0.10"}"#.to_vec()
                } else {
                    payload_srv.clone()
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        let base = format!("http://{addr}");
        let release =
            fetch_latest_release_via_gateway(&base, Duration::from_secs(3), Duration::from_secs(5))
                .unwrap();
        assert_eq!(release.version, "1.0.10");
        let dir = std::env::temp_dir().join(format!(
            "pdm-gw-dl-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join(&release.asset_name);
        // release.download_url 指向 GitHub（测试环境不可达时也应通过鉴权服务中转成功）
        download_release_asset_auto(&release, &base, &dest, |_, _| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), payload);
        let _ = fs::remove_dir_all(&dir);
        server.join().unwrap();
    }
}
