//! 轻量 Win32 原生界面封装（只依赖 windows crate，无额外 GUI 框架）。

use std::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, Ellipse, FillRect, GetSysColorBrush, HGDIOBJ, SelectObject, SetBkMode,
    SetTextColor, COLOR_BTNFACE, COLOR_WINDOW, DEFAULT_CHARSET, DT_CENTER, DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    FW_BOLD, FW_NORMAL, HFONT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::Controls::{InitCommonControlsEx, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, INITCOMMONCONTROLSEX_ICC};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetClientRect,
    GetMessageW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsDialogMessageW, IsIconic,
    IsWindowVisible, KillTimer, LoadCursorW, LoadIconW, MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW,
    ShowWindow, TranslateMessage, WNDCLASSEXW, CREATESTRUCTW, GWL_STYLE, GWLP_USERDATA, HMENU, HWND_NOTOPMOST, HWND_TOPMOST,
    IDC_ARROW, IDI_APPLICATION, LR_DEFAULTCOLOR, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING,
    MB_OK, MB_OKCANCEL, MB_TOPMOST, MB_YESNO, MSG, SWP_NOMOVE, SWP_NOSIZE, SWP_NOSIZE as SWP_NS,
    SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WM_SETICON, WNDPROC, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
    GetSystemMetrics, SM_CXICON, SM_CYICON, SM_CXSMICON, SM_CYSMICON, HICON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_GROUPBOX, BS_PUSHBUTTON, ES_AUTOHSCROLL, ES_PASSWORD, WINDOW_EX_STYLE, WINDOW_STYLE,
};

pub use windows::Win32::Foundation::LRESULT as PdmLResult;
pub use windows::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, EN_CHANGE, STN_CLICKED, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORSTATIC, WM_DESTROY, WM_GETTEXT,
    WM_GETTEXTLENGTH, WM_KEYDOWN, WM_NCCREATE, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_SETFONT, WM_SETTEXT, WM_SIZE,
    WM_TIMER,
};

pub const WM_SHOWME_NAME: &str = "WM_SHOWME_PDM_TOOL";

/// 自定义消息：工作线程完成后通知窗口。
pub const WM_APP_WORKER: u32 = WM_APP + 1;
pub const TIMER_DOTS: usize = 9001;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn hinst() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).unwrap_or_default().into() }
}

pub fn init_common_controls() {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: INITCOMMONCONTROLSEX_ICC(ICC_STANDARD_CLASSES.0 | ICC_BAR_CLASSES.0 | ICC_LISTVIEW_CLASSES.0),
        };
        let _ = InitCommonControlsEx(&icc);
    }
}

/// `.ico` 文件中的一个图像项。
#[derive(Debug, Clone, Copy)]
struct IcoEntry {
    width: u32,
    height: u32,
    bpp: u16,
    offset: usize,
    len: usize,
}

fn ico_entries(bytes: &[u8]) -> Vec<IcoEntry> {
    let mut out = Vec::new();
    if bytes.len() < 6 {
        return out;
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    for i in 0..count {
        let off = 6 + i * 16;
        if off + 16 > bytes.len() {
            break;
        }
        let width = if bytes[off] == 0 { 256 } else { bytes[off] as u32 };
        let height = if bytes[off + 1] == 0 { 256 } else { bytes[off + 1] as u32 };
        let bpp = u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]);
        let len = u32::from_le_bytes([bytes[off + 8], bytes[off + 9], bytes[off + 10], bytes[off + 11]]) as usize;
        let img_off = u32::from_le_bytes([bytes[off + 12], bytes[off + 13], bytes[off + 14], bytes[off + 15]]) as usize;
        if len > 0 && img_off.checked_add(len).map(|end| end <= bytes.len()).unwrap_or(false) {
            out.push(IcoEntry { width, height, bpp, offset: img_off, len });
        }
    }
    out
}

/// 选择目标尺寸最合适的图像项：精确匹配 > 不小于目标的最小项 > 最大可用项；同尺寸优先高色深。
fn pick_icon_index(entries: &[IcoEntry], cx: u32, cy: u32) -> Option<usize> {
    let mut best: Option<((u8, u32, std::cmp::Reverse<u16>), usize)> = None;
    for (i, e) in entries.iter().enumerate() {
        let area = e.width * e.height;
        let key = if e.width == cx && e.height == cy {
            (0u8, 0u32, std::cmp::Reverse(e.bpp))
        } else if e.width >= cx && e.height >= cy {
            (1u8, area, std::cmp::Reverse(e.bpp))
        } else {
            (2u8, u32::MAX - area, std::cmp::Reverse(e.bpp))
        };
        if best.map(|(k, _)| key < k).unwrap_or(true) {
            best = Some((key, i));
        }
    }
    best.map(|(_, i)| i)
}

/// 按指定像素尺寸从 `.ico` 字节创建 HICON（直接取同尺寸图像，避免系统把小图标拉伸模糊）。
pub fn icon_from_ico_sized(bytes: &[u8], cx: i32, cy: i32) -> Option<HICON> {
    let entries = ico_entries(bytes);
    let cx = cx.max(1);
    let cy = cy.max(1);
    let idx = pick_icon_index(&entries, cx as u32, cy as u32)?;
    let e = entries[idx];
    unsafe {
        CreateIconFromResourceEx(&bytes[e.offset..e.offset + e.len], true, 0x0003_0000, cx, cy, LR_DEFAULTCOLOR).ok()
    }
}

/// 从内嵌 `.ico` 字节解析并创建 HICON（取当前系统大图标尺寸对应的清晰图像）。
pub fn icon_from_ico(bytes: &[u8]) -> Option<HICON> {
    let (cx, cy) = big_icon_size();
    icon_from_ico_sized(bytes, cx, cy)
}

fn big_icon_size() -> (i32, i32) {
    unsafe {
        let cx = GetSystemMetrics(SM_CXICON);
        let cy = GetSystemMetrics(SM_CYICON);
        (if cx > 0 { cx } else { 32 }, if cy > 0 { cy } else { 32 })
    }
}

fn small_icon_size() -> (i32, i32) {
    unsafe {
        let cx = GetSystemMetrics(SM_CXSMICON);
        let cy = GetSystemMetrics(SM_CYSMICON);
        (if cx > 0 { cx } else { 16 }, if cy > 0 { cy } else { 16 })
    }
}

const APP_ICO: &[u8] = include_bytes!("../assets/app.ico");

fn hicon_to_raw(icon: Option<windows::Win32::UI::WindowsAndMessaging::HICON>) -> *mut c_void {
    icon.map(|i| i.0 as *mut c_void).unwrap_or(std::ptr::null_mut())
}

pub fn register_class(name: &str, wndproc: WNDPROC, icon: Option<HICON>, bg: isize) -> bool {
    unsafe {
        let class_name = wide(name);
        let small = match icon {
            Some(ic) if default_icon().map(|d| d.0 == ic.0).unwrap_or(false) => default_small_icon(),
            _ => None,
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: windows::Win32::UI::WindowsAndMessaging::CS_HREDRAW | windows::Win32::UI::WindowsAndMessaging::CS_VREDRAW,
            lpfnWndProc: wndproc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst(),
            hIcon: icon.unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(bg as *mut c_void),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            hIconSm: small.unwrap_or_default(),
        };
        RegisterClassExW(&wc) != 0
    }
}

/// 创建固定单边框顶层窗口（居中显示）。`state` 通过 WM_NCCREATE 的 lpCreateParams 传入。
pub fn create_top_window(class: &str, title: &str, client_w: i32, client_h: i32, icon: Option<windows::Win32::UI::WindowsAndMessaging::HICON>, state: *mut c_void) -> HWND {
    unsafe {
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut rc = RECT { left: 0, top: 0, right: client_w, bottom: client_h };
        let _ = windows::Win32::UI::WindowsAndMessaging::AdjustWindowRectEx(&mut rc, style, false, WINDOW_EX_STYLE(0));
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let sw = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN);
        let sh = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN);
        let x = (sw - w) / 2;
        let y = (sh - h) / 2;
        let class_w = wide(class);
        let title_w = wide(title);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WINDOW_STYLE(style.0) | WS_POPUP,
            x,
            y,
            w,
            h,
            HWND::default(),
            HMENU::default(),
            hinst(),
            Some(state),
        )
        .unwrap_or_default();
        if let Some(ic) = icon {
            // ICON_BIG = 1；同时为使用默认可执行图标的窗口设置精确尺寸的小图标（ICON_SMALL = 0）
            SendMessageW(hwnd, WM_SETICON, WPARAM(1), LPARAM(hicon_to_raw(Some(ic)) as isize));
            if default_icon().map(|d| d.0 == ic.0).unwrap_or(false) {
                if let Some(small) = default_small_icon() {
                    SendMessageW(hwnd, WM_SETICON, WPARAM(0), LPARAM(hicon_to_raw(Some(small)) as isize));
                }
            }
        }
        hwnd
    }
}

pub fn create_control(parent: HWND, class: &str, text: &str, style: u32, ex_style: u32, id: usize, x: i32, y: i32, w: i32, h: i32) -> HWND {
    unsafe {
        let class_w = wide(class);
        let text_w = wide(text);
        CreateWindowExW(
            WINDOW_EX_STYLE(ex_style),
            PCWSTR(class_w.as_ptr()),
            PCWSTR(text_w.as_ptr()),
            WINDOW_STYLE(style | WS_CHILD.0 | WS_VISIBLE.0),
            x,
            y,
            w,
            h,
            parent,
            HMENU(id as isize as *mut c_void),
            hinst(),
            None,
        )
        .unwrap_or_default()
    }
}

pub fn create_button(parent: HWND, text: &str, id: usize, x: i32, y: i32, w: i32, h: i32) -> HWND {
    create_control(parent, "BUTTON", text, BS_PUSHBUTTON as u32 | WS_TABSTOP.0, 0, id, x, y, w, h)
}

pub fn create_default_button(parent: HWND, text: &str, id: usize, x: i32, y: i32, w: i32, h: i32) -> HWND {
    create_control(parent, "BUTTON", text, BS_PUSHBUTTON as u32 | windows::Win32::UI::WindowsAndMessaging::BS_DEFPUSHBUTTON as u32 | WS_TABSTOP.0, 0, id, x, y, w, h)
}

pub fn create_group(parent: HWND, text: &str, id: usize, x: i32, y: i32, w: i32, h: i32) -> HWND {
    create_control(parent, "BUTTON", text, BS_GROUPBOX as u32, 0, id, x, y, w, h)
}

pub fn create_label(parent: HWND, text: &str, id: usize, x: i32, y: i32, w: i32, h: i32) -> HWND {
    create_control(parent, "STATIC", text, 0, 0, id, x, y, w, h)
}

pub fn create_edit(parent: HWND, text: &str, id: usize, x: i32, y: i32, w: i32, h: i32, password: bool) -> HWND {
    let mut style = WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    if password {
        style |= ES_PASSWORD as u32;
    }
    create_control(parent, "EDIT", text, style, WS_EX_CLIENTEDGE.0 as u32, id, x, y, w, h)
}

pub fn create_checkbox(parent: HWND, text: &str, id: usize, x: i32, y: i32, w: i32, h: i32) -> HWND {
    create_control(parent, "BUTTON", text, BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0, 0, id, x, y, w, h)
}

pub fn set_font(hwnd: HWND, font: &HFONT) {
    unsafe {
        SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
}

/// 创建字体；`px_height` 为像素高度（已含 DPI 缩放）。
pub fn create_font(face: &str, px_height: i32, bold: bool) -> HFONT {
    unsafe {
        let face_w = wide(face);
        CreateFontW(
            -px_height,
            0,
            0,
            0,
            if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            windows::Win32::Graphics::Gdi::OUT_DEFAULT_PRECIS.0 as u32,
            windows::Win32::Graphics::Gdi::CLIP_DEFAULT_PRECIS.0 as u32,
            windows::Win32::Graphics::Gdi::DEFAULT_QUALITY.0 as u32,
            windows::Win32::Graphics::Gdi::DEFAULT_PITCH.0 as u32,
            PCWSTR(face_w.as_ptr()),
        )
    }
}

pub fn set_text(hwnd: HWND, s: &str) {
    unsafe {
        let w = wide(s);
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

pub fn get_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        let mut buf = vec![0u16; (len + 4) as usize];
        GetWindowTextW(hwnd, &mut buf);
        from_wide(&buf)
    }
}

pub fn set_enabled(hwnd: HWND, enabled: bool) {
    unsafe {
        let _ = EnableWindow(hwnd, enabled);
    }
}

pub fn show(hwnd: HWND, visible: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
    }
}

pub fn move_to(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let _ = MoveWindow(hwnd, x, y, w, h, true);
    }
}

pub fn set_tab_stop(hwnd: HWND) {
    unsafe {
        let style = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(hwnd, GWL_STYLE, (style | WS_TABSTOP.0) as isize);
    }
}

pub fn bring_to_front(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn flash_topmost(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
    }
}

pub fn post_message_raw(hwnd: isize, msg: u32) {
    unsafe {
        let _ = PostMessageW(HWND(hwnd as *mut c_void), msg, WPARAM(0), LPARAM(0));
    }
}

// ============================ 消息框 ============================

#[derive(Clone, Copy)]
pub enum Icon {
    None,
    Info,
    Warning,
    Error,
    Question,
}

#[derive(Clone, Copy)]
pub enum Buttons {
    Ok,
    OkCancel,
    YesNo,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MsgResult {
    Ok,
    Cancel,
    Yes,
    No,
    Other(i32),
}

fn mb_flags(buttons: Buttons, icon: Icon, topmost: bool) -> u32 {
    let b = match buttons {
        Buttons::Ok => MB_OK.0,
        Buttons::OkCancel => MB_OKCANCEL.0,
        Buttons::YesNo => MB_YESNO.0,
    };
    let i = match icon {
        Icon::None => 0,
        Icon::Info => MB_ICONINFORMATION.0,
        Icon::Warning => MB_ICONWARNING.0,
        Icon::Error => MB_ICONERROR.0,
        Icon::Question => MB_ICONQUESTION.0,
    };
    b | i | if topmost { MB_TOPMOST.0 } else { 0 }
}

pub fn message_box(owner: Option<HWND>, text: &str, title: &str, buttons: Buttons, icon: Icon, topmost: bool) -> MsgResult {
    unsafe {
        let t = wide(text);
        let c = wide(title);
        let r = MessageBoxW(
            owner.unwrap_or_default(),
            PCWSTR(t.as_ptr()),
            PCWSTR(c.as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE(mb_flags(buttons, icon, topmost)),
        );
        match r.0 {
            1 => MsgResult::Ok,
            2 => MsgResult::Cancel,
            6 => MsgResult::Yes,
            7 => MsgResult::No,
            other => MsgResult::Other(other),
        }
    }
}

pub fn msg_info(owner: Option<HWND>, text: &str, title: &str) {
    let _ = message_box(owner, text, title, Buttons::Ok, Icon::Info, false);
}
pub fn msg_warn(owner: Option<HWND>, text: &str, title: &str) {
    let _ = message_box(owner, text, title, Buttons::Ok, Icon::Warning, false);
}
pub fn msg_error(owner: Option<HWND>, text: &str, title: &str) {
    let _ = message_box(owner, text, title, Buttons::Ok, Icon::Error, false);
}
pub fn ask_ok_cancel(owner: Option<HWND>, text: &str, title: &str) -> bool {
    matches!(message_box(owner, text, title, Buttons::OkCancel, Icon::Question, false), MsgResult::Ok)
}
pub fn ask_yes_no(owner: Option<HWND>, text: &str, title: &str) -> bool {
    matches!(message_box(owner, text, title, Buttons::YesNo, Icon::Question, true), MsgResult::Yes)
}

// ============================ 绘制辅助 ============================

pub fn client_rect(hwnd: HWND) -> RECT {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    rc
}

pub fn fill_rect(hdc: windows::Win32::Graphics::Gdi::HDC, rc: &RECT, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(COLORREF(color));
        FillRect(hdc, rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// 在 `rc` 区域内绘制单行文本。`align`: DT_LEFT / DT_CENTER / DT_RIGHT。
pub fn draw_text_in(hdc: windows::Win32::Graphics::Gdi::HDC, text: &str, rc: &RECT, color: u32, align: u32, font: Option<&HFONT>) {
    unsafe {
        let mut w = wide(text);
        let mut r = *rc;
        let old = match font {
            Some(f) => SelectObject(hdc, HGDIOBJ(f.0)),
            None => SelectObject(hdc, HGDIOBJ(std::ptr::null_mut())),
        };
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(color));
        let n = w.len().saturating_sub(1);
        DrawTextW(
            hdc,
            &mut w[..n],
            &mut r,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(align) | DT_SINGLELINE | DT_VCENTER,
        );
        if font.is_some() {
            SelectObject(hdc, old);
        }
    }
}

pub fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, true);
    }
}

pub fn dialog_brush(kind: usize) -> isize {
    unsafe {
        let idx = if kind == 0 { COLOR_BTNFACE } else { COLOR_WINDOW };
        GetSysColorBrush(idx).0 as isize
    }
}

// ============================ 消息循环与系统工具 ============================

/// 运行消息循环。`accelerator_owner` 非空时先交给 `IsDialogMessageW` 处理 Tab/Enter/Esc。
pub fn run_message_loop(accelerator_owner: Option<HWND>) -> i32 {
    let mut msg = MSG::default();
    unsafe {
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == 0 || ret.0 == -1 {
                break;
            }
            if let Some(dlg) = accelerator_owner {
                if IsWindowVisible(dlg).as_bool() && IsDialogMessageW(dlg, &msg).as_bool() {
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        msg.wParam.0 as i32
    }
}

pub fn destroy_window(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

pub fn post_quit() {
    unsafe { PostQuitMessage(0) }
}

pub fn register_window_message(name: &str) -> u32 {
    unsafe {
        let w = wide(name);
        RegisterWindowMessageW(PCWSTR(w.as_ptr()))
    }
}

pub fn find_window_by_title(title: &str) -> HWND {
    unsafe {
        let w = wide(title);
        FindWindowW(PCWSTR::null(), PCWSTR(w.as_ptr())).unwrap_or_default()
    }
}

pub fn create_single_instance_mutex(name: &str) -> (windows::Win32::Foundation::HANDLE, bool) {
    unsafe {
        let w = wide(name);
        let h = CreateMutexW(None, true, PCWSTR(w.as_ptr()));
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        (h.unwrap_or_default(), exists)
    }
}

pub fn shell_open(path: &str) -> bool {
    unsafe {
        let op = wide("open");
        let file = wide(path);
        let r = ShellExecuteW(None, PCWSTR(op.as_ptr()), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        r.0 as usize > 32
    }
}

pub fn set_timer(hwnd: HWND, id: usize, ms: u32) {
    unsafe {
        let _ = SetTimer(hwnd, id, ms, None);
    }
}

pub fn kill_timer(hwnd: HWND, id: usize) {
    unsafe {
        let _ = KillTimer(hwnd, id);
    }
}

pub fn current_thread_id() -> u32 {
    unsafe { GetCurrentThreadId() }
}

pub fn is_window_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

/// 启动命名线程（栈 4MB），未捕获 panic 不会跨 FFI 展开。
pub fn spawn<F: FnOnce() + Send + 'static>(f: F) {
    let _ = std::thread::Builder::new().stack_size(4 * 1024 * 1024).spawn(f);
}

#[allow(dead_code)]
fn _keep_imports(_: *const CREATESTRUCTW, _: WNDPROC) {
    unsafe {
        let _ = DefWindowProcW(HWND::default(), 0, WPARAM(0), LPARAM(0));
        let _ = GetWindowThreadProcessId(HWND::default(), None);
        let _ = LoadIconW(None, IDI_APPLICATION);
        let _ = (DT_CENTER, DT_LEFT, DT_RIGHT, SWP_NS);
    }
}

/// 系统 DPI 缩放比例（96 DPI = 1.0）。
pub fn dpi_scale() -> f32 {
    static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SCALE.get_or_init(|| unsafe {
        let dc = windows::Win32::Graphics::Gdi::GetDC(None);
        let dpi = windows::Win32::Graphics::Gdi::GetDeviceCaps(dc, windows::Win32::Graphics::Gdi::LOGPIXELSX);
        let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, dc);
        if dpi > 0 {
            dpi as f32 / 96.0
        } else {
            1.0
        }
    })
}

/// 按 DPI 缩放坐标/尺寸。
pub fn s(v: i32) -> i32 {
    (v as f32 * dpi_scale()).round() as i32
}

fn app_icon_handles() -> (usize, usize) {
    static ICONS: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();
    *ICONS.get_or_init(|| {
        let (bcx, bcy) = big_icon_size();
        let (scx, scy) = small_icon_size();
        let big = icon_from_ico_sized(APP_ICO, bcx, bcy).map(|h| h.0 as usize).unwrap_or(0);
        let small = icon_from_ico_sized(APP_ICO, scx, scy).map(|h| h.0 as usize).unwrap_or(0);
        (big, small)
    })
}

/// 内嵌的默认应用大图标（多尺寸 ico，按系统大图标尺寸选取清晰图像）。
pub fn default_icon() -> Option<HICON> {
    let raw = app_icon_handles().0;
    if raw == 0 {
        None
    } else {
        Some(HICON(raw as *mut c_void))
    }
}

/// 内嵌的默认应用标题栏小图标（按系统小图标尺寸精确选取，避免缩小拉伸导致模糊）。
pub fn default_small_icon() -> Option<HICON> {
    let raw = app_icon_handles().1;
    if raw == 0 {
        None
    } else {
        Some(HICON(raw as *mut c_void))
    }
}

/// 为输入框设置占位提示文字（EM_SETCUEBANNER）。
pub fn set_placeholder(hwnd: HWND, text: &str) {
    unsafe {
        let w = wide(text);
        SendMessageW(hwnd, 0x1501, WPARAM(1), LPARAM(w.as_ptr() as isize));
    }
}

/// 将状态指针写入窗口 UserData（配合 WM_NCCREATE 使用）。
pub fn set_userdata(hwnd: HWND, ptr: isize) {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
    }
}

pub fn get_userdata(hwnd: HWND) -> isize {
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
}

/// 从 WM_NCCREATE 的 lParam（CREATESTRUCTW*）中取出 lpCreateParams。
pub unsafe fn nccreate_state(lparam: LPARAM) -> isize {
    if lparam.0 == 0 {
        return 0;
    }
    let cs = &*(lparam.0 as *const CREATESTRUCTW);
    cs.lpCreateParams as isize
}

/// 以纯色画填充椭圆（用于状态指示圆点）。
pub fn fill_ellipse(hdc: windows::Win32::Graphics::Gdi::HDC, rc: &RECT, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(COLORREF(color));
        let old = SelectObject(hdc, HGDIOBJ(brush.0));
        let _ = Ellipse(hdc, rc.left, rc.top, rc.right, rc.bottom);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ico_entries_parse_and_pick_exact_sizes() {
        let entries = ico_entries(APP_ICO);
        assert!(entries.len() >= 8, "内嵌 icon 应包含多种尺寸，实际 {}", entries.len());
        for size in [16u32, 20, 24, 32, 40, 48, 64, 128, 256] {
            let idx = pick_icon_index(&entries, size, size).expect("应能选到图像项");
            let e = entries[idx];
            assert!(e.width >= size.min(256) || size == 256, "size={size} picked {}x{}", e.width, e.height);
            if entries.iter().any(|x| x.width == size && x.height == size) {
                assert_eq!((e.width, e.height), (size, size), "存在精确尺寸时应优先精确匹配");
                assert_eq!(e.bpp, 32);
            }
        }
        assert_eq!(ico_entries(&[]).len(), 0);
        assert!(pick_icon_index(&[], 16, 16).is_none());
    }

    #[test]
    fn ico_sized_creates_hicons_from_embedded_icon() {
        assert!(icon_from_ico_sized(APP_ICO, 16, 16).is_some());
        assert!(icon_from_ico_sized(APP_ICO, 32, 32).is_some());
        assert!(default_icon().is_some());
        assert!(default_small_icon().is_some());
    }
}
