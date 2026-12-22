//! 版本号读取、解析与比较。
//!
//! 当前程序版本优先读取 exe 的 VERSIONINFO 资源，读取失败时回退到编译期 `APP_VERSION`；
//! 其他可执行文件（如旧 C# 版）仍通过 `GetFileVersionInfoW` 读取 VS_FIXEDFILEINFO / StringFileInfo。

use crate::APP_VERSION;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 四段版本号，缺省段补 0；解析失败返回 None。
pub fn parse_version(s: &str) -> Option<[u64; 4]> {
    let cleaned = s.trim().trim_start_matches(|c: char| !c.is_ascii_digit());
    if cleaned.is_empty() {
        return None;
    }
    let mut out = [0u64; 4];
    let mut count = 0;
    for part in cleaned.split(|c: char| !c.is_ascii_digit()) {
        if count >= 4 {
            break;
        }
        if part.is_empty() {
            if count == 0 {
                continue;
            }
            break;
        }
        out[count] = part.parse().ok()?;
        count += 1;
    }
    if count == 0 {
        None
    } else {
        Some(out)
    }
}

pub fn is_newer(server: &str, local: &str) -> bool {
    match (parse_version(server), parse_version(local)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// 读取 PE 文件版本资源中的 FileVersion（其次 ProductVersion）；无资源时返回 None。
pub fn read_file_version(path: &Path) -> Option<String> {
    let path_str = path.to_str()?;
    let wpath = wide(path_str);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(wpath.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(wpath.as_ptr()), 0, size, buf.as_mut_ptr().cast()).ok()?;

        // 查询翻译表得到语言/代码页
        let trans_key = wide("\\VarFileInfo\\Translation");
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len: u32 = 0;
        let mut lang = 0x0409u16;
        let mut codepage = 0x04b0u16;
        if VerQueryValueW(buf.as_ptr().cast(), PCWSTR(trans_key.as_ptr()), &mut ptr, &mut len).as_bool()
            && len >= 4
            && !ptr.is_null()
        {
            let vals = std::slice::from_raw_parts(ptr as *const u16, 2);
            lang = vals[0];
            codepage = vals[1];
        }
        for field in ["FileVersion", "ProductVersion"] {
            let key = wide(&format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\{field}"));
            let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            let mut len: u32 = 0;
            if VerQueryValueW(buf.as_ptr().cast(), PCWSTR(key.as_ptr()), &mut ptr, &mut len).as_bool()
                && len > 0
                && !ptr.is_null()
            {
                let u16s = std::slice::from_raw_parts(ptr as *const u16, len as usize);
                let s: String = String::from_utf16_lossy(&u16s[..u16s.len().min(len as usize)])
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

/// 当前程序版本：优先读取自身文件版本资源，否则回退编译期版本。
pub fn current_version() -> String {
    let exe = std::env::current_exe().ok();
    exe.as_deref()
        .and_then(read_file_version)
        .unwrap_or_else(|| APP_VERSION.to_string())
}

/// 上传器使用：与 C# `SimpleVersionUploader.GetVersionFromAssembly` 一致，失败返回 1.0.0.0。
pub fn version_from_assembly(path: &Path) -> String {
    read_file_version(path).unwrap_or_else(|| "1.0.0".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_versions() {
        assert_eq!(parse_version("2.3.0.0"), Some([2, 3, 0, 0]));
        assert_eq!(parse_version("v1.2"), Some([1, 2, 0, 0]));
        assert_eq!(parse_version("1.2.3.4.5"), Some([1, 2, 3, 4]));
        assert_eq!(parse_version("abc"), None);
        assert!(is_newer("2.3.1.0", "2.3.0.0"));
        assert!(is_newer("2.3.0.1", "2.3.0"));
        assert!(!is_newer("2.3.0.0", "2.3.0.0"));
        assert!(!is_newer("bad", "2.3.0.0"));
    }

    #[test]
    fn reads_version_of_current_exe_or_falls_back() {
        let exe = std::env::current_exe().unwrap();
        // 测试可执行文件一般无版本资源，回退到编译期版本
        let v = version_from_assembly(&exe);
        assert_eq!(parse_version(&v).is_some(), true);
        assert_eq!(current_version(), APP_VERSION.to_string());
    }
}
