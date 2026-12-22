//! 界面通用辅助：字体缓存。

use pdm_win::{create_font, s};
use std::sync::OnceLock;
use windows::Win32::Graphics::Gdi::HFONT;

fn cache(slot: &'static OnceLock<usize>, value: HFONT) -> HFONT {
    let raw = *slot.get_or_init(|| value.0 as usize);
    HFONT(raw as *mut std::ffi::c_void)
}

/// 常规 / 粗体界面字体（微软雅黑，9pt 左右，按 DPI 缩放）。
pub fn font(bold: bool) -> HFONT {
    static REG: OnceLock<usize> = OnceLock::new();
    static BOLD: OnceLock<usize> = OnceLock::new();
    if bold {
        cache(&BOLD, create_font("Microsoft YaHei UI", s(12), true))
    } else {
        cache(&REG, create_font("Microsoft YaHei UI", s(12), false))
    }
}

pub fn set_ui_font(hwnd: windows::Win32::Foundation::HWND) {
    pdm_win::set_font(hwnd, &font(false));
}
