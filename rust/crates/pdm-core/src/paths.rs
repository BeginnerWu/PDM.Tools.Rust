//! 本地数据路径与旧数据迁移（%LOCALAPPDATA%\PDM tools 与注册表安装路径）。

use crate::APP_NAME;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};

const REGISTRY_KEY: &str = r"SOFTWARE\WuAdrian\PDM tools";
const MIGRATE_FILES: [&str; 3] = ["config.dat", "catia_export_path.txt", "update_config.json"];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `%LOCALAPPDATA%\PDM tools`，不存在时创建。
pub fn user_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join(APP_NAME);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn user_data_file(name: &str) -> PathBuf {
    user_data_dir().join(name)
}

/// 程序所在目录（exe 同级）。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."))
}

pub fn exe_dir_file(name: &str) -> PathBuf {
    exe_dir().join(name)
}

/// 从注册表 `HKLM\SOFTWARE\WuAdrian\PDM tools` 读取 `InstallPath`。
pub fn get_install_path() -> String {
    unsafe {
        let sub = wide(REGISTRY_KEY);
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(sub.as_ptr()), 0, KEY_READ, &mut hkey);
        if status != ERROR_SUCCESS {
            return String::new();
        }
        let name = wide("InstallPath");
        let mut ty = REG_SZ;
        let mut len: u32 = 0;
        let mut result = String::new();
        if RegQueryValueExW(hkey, PCWSTR(name.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) == ERROR_SUCCESS
            && len > 0
        {
            let mut buf = vec![0u8; len as usize + 2];
            let mut len2 = len;
            if RegQueryValueExW(hkey, PCWSTR(name.as_ptr()), None, None, Some(buf.as_mut_ptr()), Some(&mut len2))
                == ERROR_SUCCESS
            {
                let u16s: Vec<u16> = buf[..len2 as usize]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&c| c != 0)
                    .collect();
                result = String::from_utf16_lossy(&u16s);
            }
        }
        let _ = RegCloseKey(hkey);
        result
    }
}

/// 若新位置不存在而旧位置（exe 目录、注册表安装目录）存在，则复制到用户数据目录。
pub fn migrate_old_data_file(name: &str) -> bool {
    let target = user_data_file(name);
    if target.exists() {
        return false;
    }
    let exe_old = exe_dir().join(name);
    if exe_old.exists() {
        return copy_if_missing(&exe_old, &target);
    }
    let install = get_install_path();
    if !install.is_empty() {
        let old = Path::new(&install).join(name);
        if old.exists() {
            return copy_if_missing(&old, &target);
        }
    }
    false
}

fn copy_if_missing(src: &Path, dst: &Path) -> bool {
    match std::fs::copy(src, dst) {
        Ok(_) => true,
        Err(_) => false,
    }
}

pub fn ensure_data_file(name: &str) -> PathBuf {
    let path = user_data_file(name);
    if !path.exists() {
        migrate_old_data_file(name);
    }
    path
}

/// 启动时迁移三个历史数据文件（config.dat / catia_export_path.txt / update_config.json）。
pub fn migrate_all_old_data() -> Vec<&'static str> {
    let mut migrated = Vec::new();
    for f in MIGRATE_FILES {
        if migrate_old_data_file(f) {
            migrated.push(f);
        }
    }
    migrated
}

/// 设置隐藏属性（失败时忽略）。
pub fn set_hidden(path: &Path) {
    if let Some(s) = path.to_str() {
        let w = wide(s);
        unsafe {
            let _ = SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_HIDDEN);
        }
    }
}

/// 清除只读等属性，便于覆盖写（失败时忽略）。
pub fn clear_attributes(path: &Path) {
    if let Some(s) = path.to_str() {
        let w = wide(s);
        unsafe {
            let _ = SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0));
        }
    }
}
