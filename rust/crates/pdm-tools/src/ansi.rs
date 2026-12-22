//! 系统 ANSI 代码页读写（兼容原版 `Encoding.Default` 的 config 文本）。

use std::fs;
use std::path::Path;

#[link(name = "kernel32")]
extern "system" {
    fn WideCharToMultiByte(
        code_page: u32,
        dw_flags: u32,
        lp_wide_char_str: *const u16,
        cch_wide_char: i32,
        lp_multi_byte_str: *mut u8,
        cb_multi_byte: i32,
        lp_default_char: *const u8,
        lp_used_default_char: *mut i32,
    ) -> i32;
    fn MultiByteToWideChar(
        code_page: u32,
        dw_flags: u32,
        lp_multi_byte_str: *const u8,
        cb_multi_byte: i32,
        lp_wide_char_str: *mut u16,
        cch_wide_char: i32,
    ) -> i32;
}

const CP_ACP: u32 = 0;

pub fn to_ansi(s: &str) -> Vec<u8> {
    let w: Vec<u16> = s.encode_utf16().collect();
    if w.is_empty() {
        return Vec::new();
    }
    unsafe {
        let n = WideCharToMultiByte(CP_ACP, 0, w.as_ptr(), w.len() as i32, std::ptr::null_mut(), 0, std::ptr::null(), std::ptr::null_mut());
        if n <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; n as usize];
        let m = WideCharToMultiByte(CP_ACP, 0, w.as_ptr(), w.len() as i32, buf.as_mut_ptr(), n, std::ptr::null(), std::ptr::null_mut());
        buf.truncate(m.max(0) as usize);
        buf
    }
}

pub fn from_ansi(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let n = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), bytes.len() as i32, std::ptr::null_mut(), 0);
        if n <= 0 {
            return String::new();
        }
        let mut w = vec![0u16; n as usize];
        let m = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), bytes.len() as i32, w.as_mut_ptr(), n);
        w.truncate(m.max(0) as usize);
        String::from_utf16_lossy(&w)
    }
}

pub fn write_ansi_file(path: &Path, text: &str) -> std::io::Result<()> {
    fs::write(path, to_ansi(text))
}

/// 自动识别编码解码文本：支持 UTF-8（含 BOM）、UTF-16 LE/BE（含 BOM）与系统 ANSI。
/// 原版按 Encoding.Default(GBK) 写文件，但旧数据或手工编辑的文件可能是 UTF-8，
/// 统一识别后再解码可避免中文路径出现乱码。
pub fn decode_auto(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let mut w = Vec::with_capacity(bytes.len() / 2);
        for pair in bytes[2..].chunks_exact(2) {
            w.push(u16::from_le_bytes([pair[0], pair[1]]));
        }
        return String::from_utf16_lossy(&w);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let mut w = Vec::with_capacity(bytes.len() / 2);
        for pair in bytes[2..].chunks_exact(2) {
            w.push(u16::from_be_bytes([pair[0], pair[1]]));
        }
        return String::from_utf16_lossy(&w);
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    from_ansi(bytes)
}

pub fn read_first_line_ansi(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => decode_auto(&bytes)
            .lines()
            .next()
            .unwrap_or("")
            .trim_end_matches('\r')
            .trim_start_matches('\u{feff}')
            .to_string(),
        Err(_) => String::new(),
    }
}
