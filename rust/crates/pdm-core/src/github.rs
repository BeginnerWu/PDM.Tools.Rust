//! GitHub Release 更新检查与下载。
//!
//! 发布仓库固定为 `BeginnerWu/PDM.Tools.Rust`（Release 标签形如 `v1.0.0`）。
//! 客户端通过 GitHub API 获取最新正式 Release，并选择其中的 `.msi` 安装包下载。
//! 注意：仓库必须为公开仓库，否则未认证的客户端无法读取 Release（返回 404）。

use crate::version::{is_newer, parse_version};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::time::Duration;

/// GitHub 发布仓库（owner/repo）。
pub const GITHUB_REPO: &str = "BeginnerWu/PDM.Tools.Rust";
/// 最新正式 Release 的 API 地址。
pub fn latest_release_api_url() -> String {
    format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest")
}

/// 解析后的最新 Release 信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// 原始标签名，如 `v1.0.1`。
    pub tag_name: String,
    /// 去掉前缀 v 的版本号，如 `1.0.1`。
    pub version: String,
    /// 选中的安装包文件名，如 `PDM tools.msi`。
    pub asset_name: String,
    /// 安装包浏览器下载地址（`browser_download_url`）。
    pub download_url: String,
    /// Release 页面地址。
    pub html_url: String,
}

fn api_agent_with_timeouts(connect: Duration, total: Duration) -> ureq::Agent {
    let ua = format!("PDM-tools/{}", crate::APP_VERSION);
    ureq::AgentBuilder::new()
        .timeout_connect(connect)
        .timeout(total)
        .user_agent(&ua)
        .build()
}

fn download_agent() -> ureq::Agent {
    let ua = format!("PDM-tools/{}", crate::APP_VERSION);
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .user_agent(&ua)
        .build()
}

fn http_error(action: &str, err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, response) => {
            let body = response.into_string().unwrap_or_default();
            let api_msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_string));
            let hint = match code {
                404 => "（仓库或 Release 不存在；若仓库为私有，请将其设为公开）",
                403 | 429 => "（可能触发 GitHub API 访问频率限制）",
                _ => "",
            };
            match api_msg {
                Some(msg) => format!("{action}失败：HTTP {code} {msg}{hint}"),
                None => format!("{action}失败：HTTP {code}{hint}"),
            }
        }
        ureq::Error::Transport(t) => format!("{action}失败：{t}"),
    }
}

/// 解析 GitHub `releases/latest` 返回的 JSON，挑选 `.msi` 安装包。
pub fn parse_latest_release(json_text: &str) -> Result<ReleaseInfo, String> {
    let value: Value = serde_json::from_str(json_text)
        .map_err(|e| format!("解析 GitHub Release 数据失败：{e}"))?;
    let tag_name = value
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "GitHub Release 缺少 tag_name".to_string())?
        .to_string();
    let version = tag_name
        .trim_start_matches(|c: char| c == 'v' || c == 'V')
        .to_string();
    if parse_version(&version).is_none() {
        return Err(format!("GitHub Release 版本号无效：{tag_name}"));
    }

    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut candidates: Vec<(String, String)> = Vec::new();
    for asset in assets {
        let name = asset.get("name").and_then(Value::as_str).unwrap_or("").trim();
        let url = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if name.is_empty() || url.is_empty() {
            continue;
        }
        if !url.starts_with("https://") && !url.starts_with("http://") {
            continue;
        }
        candidates.push((name.to_string(), url.to_string()));
    }
    let choose = |pred: &dyn Fn(&str) -> bool| -> Option<(String, String)> {
        candidates.iter().find(|(n, _)| pred(n)).cloned()
    };
    let selected = choose(&|n| n.eq_ignore_ascii_case("PDM tools.msi"))
        .or_else(|| choose(&|n| n.to_ascii_lowercase().ends_with(".msi")))
        .ok_or_else(|| format!("最新 Release {tag_name} 未找到 MSI 安装包"))?;

    let html_url = value
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(ReleaseInfo {
        tag_name,
        version,
        asset_name: selected.0,
        download_url: selected.1,
        html_url,
    })
}

/// 获取 GitHub 最新正式 Release 信息。
pub fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    fetch_latest_release_with_timeouts(
        Duration::from_secs(6),
        Duration::from_secs(12),
    )
}

/// 按指定连接/总超时获取 GitHub 最新正式 Release 信息。
pub fn fetch_latest_release_with_timeouts(
    connect: Duration,
    total: Duration,
) -> Result<ReleaseInfo, String> {
    let url = latest_release_api_url();
    let response = api_agent_with_timeouts(connect, total)
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| http_error("获取 GitHub 最新版本", e))?;
    let text = response
        .into_string()
        .map_err(|e| format!("读取 GitHub Release 数据失败：{e}"))?;
    parse_latest_release(&text)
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

/// 下载 Release 中的 MSI 安装包到 `dest`。
///
/// 先写入 `<文件名>.part`，下载完整并校验长度后再重命名为目标文件；
/// `progress(downloaded, total)` 会随下载进度回调（`total` 可能未知）。
pub fn download_release_asset<F>(
    release: &ReleaseInfo,
    dest: &Path,
    mut progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, Option<u64>),
{
    validate_asset_name(&release.asset_name)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建下载目录失败：{e}"))?;
    }
    let response = download_agent()
        .get(&release.download_url)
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

    fn sample_release(tag: &str, assets: &str) -> String {
        format!(
            r#"{{
                "tag_name": "{tag}",
                "html_url": "https://github.com/BeginnerWu/PDM.Tools.Rust/releases/tag/{tag}",
                "assets": {assets}
            }}"#
        )
    }

    #[test]
    fn parses_release_and_prefers_named_msi() {
        let json = sample_release(
            "v1.2.3",
            r#"[
                {"name":"PDM-tools-1.2.3-win-x64-portable.zip","browser_download_url":"https://example.com/portable.zip"},
                {"name":"PDM tools.msi","browser_download_url":"https://example.com/PDM%20tools.msi"},
                {"name":"other.msi","browser_download_url":"https://example.com/other.msi"}
            ]"#,
        );
        let info = parse_latest_release(&json).unwrap();
        assert_eq!(info.tag_name, "v1.2.3");
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.asset_name, "PDM tools.msi");
        assert_eq!(info.download_url, "https://example.com/PDM%20tools.msi");
        assert!(info.html_url.ends_with("/releases/tag/v1.2.3"));
    }

    #[test]
    fn falls_back_to_any_msi_asset() {
        let json = sample_release(
            "1.4.0",
            r#"[{"name":"Setup-1.4.0.MSI","browser_download_url":"https://example.com/setup.msi"}]"#,
        );
        let info = parse_latest_release(&json).unwrap();
        assert_eq!(info.version, "1.4.0");
        assert_eq!(info.asset_name, "Setup-1.4.0.MSI");
    }

    #[test]
    fn rejects_invalid_or_incomplete_release() {
        assert!(parse_latest_release("not json").is_err());
        assert!(parse_latest_release(&sample_release("bad-tag", "[]")).is_err());
        let no_msi = parse_latest_release(&sample_release(
            "v1.0.0",
            r#"[{"name":"portable.zip","browser_download_url":"https://example.com/a.zip"}]"#,
        ));
        assert!(no_msi.is_err());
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
}
