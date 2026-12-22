//! 主窗体（对应原版 Form1）：功能按钮 + 导出位置 + 底部状态/版本面板（动态点）+ 单实例激活 + 关于。

use crate::ansi;
use crate::com::*;
use crate::util::{font, set_ui_font};
use pdm_core::models::UserInfo;
use pdm_core::paths::ensure_data_file;
use pdm_core::settings::CustomAttrs;
use pdm_win::*;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::Path;
use std::sync::{Arc, Mutex};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, HDC, PAINTSTRUCT, DT_CENTER, DT_RIGHT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM,
    FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, IsIconic, ShowWindow, SW_RESTORE, WM_LBUTTONDOWN};

const CLASS_NAME: &str = "PdmMainWnd";
const TITLE: &str = "PDM实用工具";
const ID_BG3: usize = 901;
const ID_BG1: usize = 902;
const ID_BG2: usize = 903;
const ID_PATH: usize = 1010;
const ID_BROWSE: usize = 1011;
const ID_B1: usize = 1001;
const ID_B2: usize = 1002;
const ID_B3: usize = 1003;
const ID_B4: usize = 1004;
const ID_B6: usize = 1006;
const ID_B7: usize = 1007;
const ID_B8: usize = 1008;
const ID_B9: usize = 1009;

const PANEL_H: i32 = 20;

enum MainEvent {
    Status(String),
    Done(Result<Option<String>, ComErr>),
}

enum Pending {
    B1,
    B2,
    B3,
    B4 { backup: String },
    B6,
    B7,
    B8 { folder: String },
    B9,
}

struct MainState {
    hwnd: HWND,
    edit: HWND,
    #[allow(dead_code)]
    user: UserInfo,
    attrs: CustomAttrs,
    queue: Arc<Mutex<VecDeque<MainEvent>>>,
    pending: Option<Pending>,
    base_status: Option<String>,
    dots: i32,
    showme_msg: u32,
}

pub fn run(user: UserInfo, attrs: CustomAttrs) {
    let showme = register_window_message(WM_SHOWME_NAME);
    let _ = register_class(CLASS_NAME, Some(wndproc), default_icon(), dialog_brush(0));
    let state = Box::new(MainState {
        hwnd: HWND::default(),
        edit: HWND::default(),
        user,
        attrs,
        queue: Arc::new(Mutex::new(VecDeque::new())),
        pending: None,
        base_status: None,
        dots: 0,
        showme_msg: showme,
    });
    let ptr = Box::into_raw(state);
    let hwnd = create_top_window(CLASS_NAME, TITLE, s(400), s(322), default_icon(), ptr as *mut c_void);
    if hwnd.0.is_null() {
        let _ = unsafe { Box::from_raw(ptr) };
        return;
    }
    let st = unsafe { &mut *ptr };
    st.hwnd = hwnd;
    define_controls(st);
    load_path(st);
    show(hwnd, true);
    run_message_loop(None);
    drop(unsafe { Box::from_raw(ptr) });
}

fn define_controls(st: &mut MainState) {
    let hwnd = st.hwnd;
    let bg3 = create_group(hwnd, "Designed By WuAdrian", ID_BG3, s(5), s(5), s(391), s(297));
    let b1 = create_button(hwnd, "生成装配体", ID_B1, s(58), s(39), s(156), s(32));
    let b2 = create_button(hwnd, "属性初始化", ID_B2, s(15), s(94), s(88), s(32));
    let b3 = create_button(hwnd, "添加属性类", ID_B3, s(110), s(94), s(88), s(32));
    let b4 = create_button(hwnd, "更新属性类", ID_B4, s(206), s(94), s(88), s(32));
    let edit = create_edit(hwnd, "", ID_PATH, s(85), s(141), s(262), s(23), false);
    let browse = create_button(hwnd, "...", ID_BROWSE, s(351), s(141), s(28), s(23));
    let l1 = create_label(hwnd, "导出位置:", 0, s(15), s(145), s(66), s(20));
    let bg1 = create_group(hwnd, "CATIA集成属性", ID_BG1, s(23), s(176), s(158), s(121));
    let b6 = create_button(hwnd, "属性值导出", ID_B6, s(58), s(201), s(88), s(33));
    let b7 = create_button(hwnd, "属性值导入", ID_B7, s(58), s(249), s(88), s(33));
    let bg2 = create_group(hwnd, "物料申请表", ID_BG2, s(216), s(176), s(158), s(121));
    let b8 = create_button(hwnd, "合规性检查", ID_B8, s(251), s(201), s(88), s(33));
    let b9 = create_button(hwnd, "申请表导出", ID_B9, s(251), s(249), s(88), s(33));
    for c in [bg3, b1, b2, b3, b4, edit, browse, l1, bg1, b6, b7, bg2, b8, b9] {
        set_ui_font(c);
    }
    st.edit = edit;
}

fn load_path(st: &mut MainState) {
    set_placeholder(st.edit, "请输入文件夹路径");
    let path = ensure_data_file("catia_export_path.txt");
    if path.exists() {
        let line = ansi::read_first_line_ansi(&path);
        if !line.is_empty() {
            set_text(st.edit, &line);
        }
    }
}

fn save_path(st: &MainState) {
    let path = ensure_data_file("catia_export_path.txt");
    let _ = ansi::write_ansi_file(&path, &get_text(st.edit));
}

// ============================ 进度面板 ============================

fn show_progress(st: &mut MainState, text: &str) {
    st.base_status = Some(text.to_string());
    st.dots = 0;
    set_timer(st.hwnd, TIMER_DOTS, 500);
    invalidate(st.hwnd);
}

fn hide_progress(st: &mut MainState) {
    st.base_status = None;
    kill_timer(st.hwnd, TIMER_DOTS);
    invalidate(st.hwnd);
}

fn logo_rect() -> RECT {
    RECT { left: s(318), top: s(23), right: s(318) + s(74), bottom: s(23) + s(72) }
}

/// 内嵌 logo（BMP，74x72）。
const LOGO: &[u8] = include_bytes!("../assets/logo.bmp");
const LOGO_W: i32 = 74;
const LOGO_H: i32 = 72;

#[link(name = "gdi32")]
extern "system" {
    fn StretchDIBits(
        hdc: *mut c_void,
        xdest: i32,
        ydest: i32,
        wdest: i32,
        hdest: i32,
        xsrc: i32,
        ysrc: i32,
        wsrc: i32,
        hsrc: i32,
        lpbits: *const c_void,
        lpbmi: *const c_void,
        iusage: u32,
        rop: u32,
    ) -> i32;
}

fn paint(hwnd: HWND, st: &MainState) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let rc = client_rect(hwnd);

        // 绿色状态圆点
        let dot = RECT { left: s(23), top: s(46), right: s(23) + s(18), bottom: s(46) + s(18) };
        fill_ellipse(hdc, &dot, 0x00008000);

        // Logo（BMP 文件头之后即 BITMAPINFOHEADER）
        let lr = logo_rect();
        if LOGO.len() > 54 {
            StretchDIBits(
                hdc.0,
                lr.left,
                lr.top,
                lr.right - lr.left,
                lr.bottom - lr.top,
                0,
                0,
                LOGO_W,
                LOGO_H,
                LOGO.as_ptr().add(54) as *const c_void,
                LOGO.as_ptr().add(14) as *const c_void,
                0,
                0x00CC0020,
            );
        }

        // 底部状态/版本面板
        let panel = RECT { left: 0, top: rc.bottom - s(PANEL_H), right: rc.right, bottom: rc.bottom };
        fill_rect(hdc, &panel, 0x00F5F5F5);
        if let Some(base) = &st.base_status {
            let text = format!("{}{}", base, ".".repeat(st.dots.max(0) as usize));
            let f = font(true);
            draw_text_in(hdc, &text, &panel, 0x00696969, DT_CENTER.0, Some(&f));
        } else {
            let text = format!("版本: v{}", pdm_core::version::current_version());
            let r = RECT { left: panel.left, top: panel.top, right: panel.right - s(4), bottom: panel.bottom };
            let f = font(false);
            draw_text_in(hdc, &text, &r, 0x00808080, DT_RIGHT.0, Some(&f));
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

// ============================ 路径与通用 ============================

fn get_base_path(st: &MainState) -> String {
    let path = get_text(st.edit).trim().to_string();
    if path.is_empty() || path == "请输入文件夹路径" {
        message_box(Some(st.hwnd), "请输入正确的文件夹路径。", "路径错误", Buttons::Ok, Icon::Warning, false);
        return String::new();
    }
    if path.ends_with('\\') || path.ends_with('/') {
        path
    } else {
        format!("{path}\\")
    }
}

/// 弹出系统“选择文件夹”对话框（IFileOpenDialog + FOS_PICKFOLDERS）。
fn pick_folder(owner: HWND, initial: &str) -> Option<String> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let need_uninit = hr.0 >= 0;
        let result = (|| -> windows::core::Result<String> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let opts = dialog.GetOptions()?;
            dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
            let title = wide("选择文件夹");
            dialog.SetTitle(PCWSTR(title.as_ptr()))?;
            if !initial.is_empty() && Path::new(initial).exists() {
                let w = wide(initial);
                if let Ok(item) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&item);
                }
            }
            dialog.Show(owner)?;
            let item = dialog.GetResult()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const c_void));
            Ok(s)
        })();
        if need_uninit {
            CoUninitialize();
        }
        result.ok().filter(|s| !s.is_empty())
    }
}

fn start_work<F>(st: &mut MainState, pending: Pending, job: F)
where
    F: FnOnce(&dyn Fn(&str)) -> Result<Option<String>, ComErr> + Send + 'static,
{
    st.pending = Some(pending);
    let q = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    spawn(move || {
        pdm_automation::trace("worker start");
        let set_status = |s: &str| {
            pdm_automation::trace(&format!("worker status: {s}"));
            q.lock().unwrap().push_back(MainEvent::Status(s.to_string()));
            post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
        };
        let res = job(&set_status);
        pdm_automation::trace(&format!("worker job finished ok={}", res.is_ok()));
        q.lock().unwrap().push_back(MainEvent::Done(res));
        pdm_automation::trace("worker posting WM_APP_WORKER");
        post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
        pdm_automation::trace("worker thread end");
    });
}

fn click_button(st: &mut MainState, id: usize) {
    if st.pending.is_some() {
        return;
    }
    let hwnd = st.hwnd;
    match id {
        ID_B1 => {
            show_progress(st, "正在创建Product...");
            start_work(st, Pending::B1, |_| part_to_product());
        }
        ID_B2 => {
            show_progress(st, "正在初始化属性...");
            start_work(st, Pending::B2, |_| init_properties());
        }
        ID_B3 => {
            show_progress(st, "正在添加属性...");
            let attrs = st.attrs.clone();
            start_work(st, Pending::B3, move |_| add_properties(&attrs));
        }
        ID_B4 => {
            show_progress(st, "准备更新属性...");
            if !ask_ok_cancel(Some(hwnd), "更新后属性值将清空！\r\n\r\n是否继续？", "提示") {
                hide_progress(st);
                return;
            }
            let base = get_base_path(st);
            if base.trim().is_empty() {
                message_box(
                    Some(hwnd),
                    "无法执行导出备份：请输入有效的文件夹路径。",
                    "提示",
                    Buttons::Ok,
                    Icon::Warning,
                    false,
                );
                hide_progress(st);
                return;
            }
            let backup = format!("{base}backup.xlsx");
            let attrs = st.attrs.clone();
            let bk = backup.clone();
            show_progress(st, "正在创建备份文件...");
            start_work(st, Pending::B4 { backup }, move |status| update_properties(&bk, &attrs, status));
        }
        ID_BROWSE => {
            let initial = get_text(st.edit);
            let initial = initial.trim();
            if let Some(folder) = pick_folder(hwnd, initial) {
                set_text(st.edit, &folder);
                save_path(st);
            }
        }
        ID_B6 => {
            show_progress(st, "正在导出属性...");
            let save_folder = get_text(st.edit).trim().to_string();
            if save_folder.trim().is_empty() {
                message_box(Some(hwnd), "请输入导出文件夹路径！", "提示", Buttons::Ok, Icon::Warning, false);
                hide_progress(st);
                return;
            }
            // 验证路径有效性（非法字符、可创建、可写）
            let check = (|| -> Result<(), String> {
                if save_folder.chars().any(|c| matches!(c, '<' | '>' | '|' | '"' | '?' | '*') || (c as u32) < 32) {
                    return Err("路径包含非法字符！".to_string());
                }
                let p = Path::new(&save_folder);
                if !p.exists() {
                    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                let test = p.join("test_write.tmp");
                std::fs::write(&test, b"test").map_err(|e| e.to_string())?;
                let _ = std::fs::remove_file(&test);
                Ok(())
            })();
            if let Err(e) = check {
                message_box(Some(hwnd), &format!("导出路径无效: {e}"), "路径错误", Buttons::Ok, Icon::Error, false);
                hide_progress(st);
                return;
            }
            show_progress(st, "正在创建导出文件...");
            let attrs = st.attrs.clone();
            if attrs.iter().all(|a| a.trim().is_empty()) {
                message_box(
                    Some(hwnd),
                    "调用导出失败：所有自定义属性都为空，无法进行导出！",
                    "错误",
                    Buttons::Ok,
                    Icon::Error,
                    false,
                );
                hide_progress(st);
                return;
            }
            let output = Path::new(&save_folder).join("output.xlsx").to_string_lossy().to_string();
            start_work(st, Pending::B6, move |_| export_properties(&output, &attrs));
        }
        ID_B7 => {
            show_progress(st, "准备导入属性...");
            let mut folder = get_text(st.edit).trim().to_string();
            if folder.trim().is_empty() {
                message_box(Some(hwnd), "请输入导入文件夹路径！", "提示", Buttons::Ok, Icon::Warning, false);
                hide_progress(st);
                return;
            }
            if !folder.ends_with('\\') && !folder.ends_with('/') {
                folder.push('\\');
            }
            let excel_path = format!("{folder}output.xlsx");
            if !Path::new(&excel_path).exists() {
                message_box(
                    Some(hwnd),
                    &format!("未找到 {excel_path} 文件，无法导入！"),
                    "文件未找到",
                    Buttons::Ok,
                    Icon::Warning,
                    false,
                );
                hide_progress(st);
                return;
            }
            start_work(st, Pending::B7, move |status| {
                status("正在调用COM导入...");
                import_properties(&excel_path)
            });
        }
        ID_B8 => {
            show_progress(st, "准备进行合规性检查...");
            let mut folder = get_text(st.edit).trim().to_string();
            if folder.trim().is_empty() {
                message_box(Some(hwnd), "请输入文件夹路径！", "提示", Buttons::Ok, Icon::Warning, false);
                hide_progress(st);
                return;
            }
            if !folder.ends_with('\\') && !folder.ends_with('/') {
                folder.push('\\');
            }
            let f2 = folder.clone();
            start_work(st, Pending::B8 { folder }, move |status| {
                status("正在进行合规性检查...");
                check_compliance(&f2)
            });
        }
        ID_B9 => {
            show_progress(st, "准备生成物料申请单...");
            let base = get_base_path(st);
            if base.is_empty() {
                message_box(Some(hwnd), "执行出错: 路径无效", "错误", Buttons::Ok, Icon::Error, false);
                hide_progress(st);
                return;
            }
            start_work(st, Pending::B9, move |status| {
                status("正在调用COM生成...");
                generate_application(&base)
            });
        }
        _ => {}
    }
}

// ============================ 结果处理 ============================

fn handle_done(st: &mut MainState, res: Result<Option<String>, ComErr>) {
    pdm_automation::trace(&format!("handle_done enter ok={}", res.is_ok()));
    let hwnd = st.hwnd;
    let h = Some(hwnd);
    let Some(pending) = st.pending.take() else {
        hide_progress(st);
        return;
    };
    match pending {
        Pending::B1 => match res {
            Ok(_) => {
                pdm_automation::trace("B1 success: show_progress");
                show_progress(st, "创建完成！");
                pdm_automation::trace("B1 success: msg_info begin");
                msg_info(h, "已成功创建装配体！", "完成");
                pdm_automation::trace("B1 success: msg_info end");
            }
            Err(e) => {
                let m = e.caller_message("组件未注册！");
                e.first_box();
                msg_error(h, &format!("操作失败：{m}"), "错误");
            }
        },
        Pending::B2 => match res {
            Ok(_) => {
                show_progress(st, "初始化完成！");
                msg_info(h, "属性初始化完成！", "完成");
            }
            Err(e) => {
                let m = e.caller_message("组件未注册！");
                e.first_box();
                msg_error(h, &format!("操作失败：{m}"), "错误");
            }
        },
        Pending::B3 => match res {
            Ok(_) => {
                show_progress(st, "添加完成！");
                msg_info(h, "属性添加完成！", "完成");
            }
            Err(e) => {
                let m = e.caller_message("组件未注册！");
                e.first_box();
                msg_error(h, &format!("操作失败：{m}"), "错误");
            }
        },
        Pending::B4 { backup } => match res {
            Ok(_) => {
                show_progress(st, "全部完成！");
                msg_info(
                    h,
                    &format!("属性类已成功更新！\r\n\r\n原属性已备份到：{backup}"),
                    "操作完成",
                );
            }
            Err(e) => {
                let m = e.caller_message("组件未注册！");
                e.first_box();
                msg_error(h, &format!("操作过程中发生错误，程序已中断。\r\n{m}"), "错误");
            }
        },
        Pending::B6 => match res {
            Ok(_) => {
                show_progress(st, "导出完成！");
                msg_info(h, "属性已成功导出到 output.xlsx！", "完成");
            }
            Err(e) => {
                let m = e.caller_message("导出组件未注册！");
                e.first_box();
                msg_error(h, &format!("调用导出失败：{m}"), "错误");
            }
        },
        Pending::B7 => match res {
            Ok(_) => {
                show_progress(st, "导入完成！");
                msg_info(h, "导入完成！", "完成");
            }
            Err(e) => {
                let m = e.caller_message("组件未注册！");
                e.first_box();
                msg_error(h, &format!("操作失败：{m}"), "错误");
            }
        },
        Pending::B8 { folder } => match res {
            Ok(text) => {
                let text = text.unwrap_or_default();
                show_progress(st, "检查完成！");
                if text.is_empty() {
                    msg_info(h, "output.xlsx 合规性检查通过。", "检查通过");
                } else {
                    open_compliance_excel(st, &folder, &text);
                }
            }
            Err(e) => {
                let m = e.caller_message("组件未注册！");
                e.first_box();
                message_box(None, &format!("合规性检查失败：{m}"), "", Buttons::Ok, Icon::Error, false);
            }
        },
        Pending::B9 => match res {
            Ok(_) => {
                show_progress(st, "生成完成！");
                let base = get_base_path_quiet(st);
                open_application_excel(st, &base);
            }
            Err(e) => {
                let m = e.caller_message("组件未注册！");
                e.first_box();
                msg_error(h, &format!("执行出错: {m}"), "错误");
            }
        },
    }
    pdm_automation::trace("handle_done leave");
    hide_progress(st);
}

fn get_base_path_quiet(st: &MainState) -> String {
    let path = get_text(st.edit).trim().to_string();
    if path.is_empty() {
        String::new()
    } else if path.ends_with('\\') || path.ends_with('/') {
        path
    } else {
        format!("{path}\\")
    }
}

fn open_compliance_excel(st: &mut MainState, folder: &str, text: &str) {
    let output = Path::new(folder).join("output.xlsx").to_string_lossy().to_string();
    match excel_open(&output) {
        Ok(opened) => {
            message_box(
                Some(st.hwnd),
                &format!("output.xlsx 存在以下合规性问题：\n{text}"),
                "合规性检查未通过",
                Buttons::Ok,
                Icon::Warning,
                true,
            );
            opened.close();
        }
        Err(ExcelErr::NoType) => msg_error(Some(st.hwnd), "无法获取 Excel 类型，可能未安装 Office。", "错误"),
        Err(ExcelErr::NoApp) => msg_error(Some(st.hwnd), "无法启动 Excel。", "错误"),
        Err(ExcelErr::NoWorkbook) => msg_error(Some(st.hwnd), "无法打开 output.xlsx。", "错误"),
    }
}

fn open_application_excel(st: &mut MainState, base: &str) {
    let app_path = format!("{base}application.xlsx");
    match excel_open(&app_path) {
        Ok(opened) => {
            let raw = opened.hwnd();
            let owner = if raw != 0 { Some(HWND(raw as *mut c_void)) } else { Some(st.hwnd) };
            msg_info(owner, "成功生成物料申请单 'application.xlsx'。", "操作结果");
            opened.close();
        }
        Err(ExcelErr::NoType) => msg_error(Some(st.hwnd), "无法获取 Excel 类型，可能未安装 Office。", "错误"),
        Err(ExcelErr::NoApp) => msg_error(Some(st.hwnd), "无法启动 Excel。", "错误"),
        Err(ExcelErr::NoWorkbook) => msg_error(Some(st.hwnd), "无法打开 application.xlsx。", "错误"),
    }
}

// ============================ 关于 ============================

fn show_about(st: &MainState) {
    let exe = std::env::current_exe().unwrap_or_default();
    let mut date = "未知".to_string();
    if let Ok(meta) = std::fs::metadata(&exe) {
        if let Ok(mtime) = meta.modified() {
            if let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH) {
                let secs = dur.as_secs() as i64;
                // 用本地时间与 UTC 的差值换算为本地日期
                let offset_min = unsafe {
                    let l = windows::Win32::System::SystemInformation::GetLocalTime();
                    let u = windows::Win32::System::SystemInformation::GetSystemTime();
                    let lm = l.wHour as i64 * 60 + l.wMinute as i64;
                    let um = u.wHour as i64 * 60 + u.wMinute as i64;
                    let mut d = lm - um;
                    if d > 720 {
                        d -= 1440;
                    }
                    if d < -720 {
                        d += 1440;
                    }
                    d
                };
                let local = secs + offset_min * 60;
                let days = local.div_euclid(86400);
                let (y, m, d) = civil_from_days(days);
                date = format!("{y:04}-{m:02}-{d:02}");
            }
        }
    }
    message_box(
        Some(st.hwnd),
        &format!("构建日期：{date}\n\n警告：版权所有，请勿商用"),
        "关于",
        Buttons::Ok,
        Icon::Warning,
        false,
    );
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

// ============================ 窗口过程 ============================

fn handle_events(st: &mut MainState) {
    loop {
        let ev = { st.queue.lock().unwrap().pop_front() };
        let Some(ev) = ev else { break };
        match ev {
            MainEvent::Status(text) => show_progress(st, &text),
            MainEvent::Done(res) => handle_done(st, res),
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let p = nccreate_state(lparam);
        set_userdata(hwnd, p);
        if p != 0 {
            (*(p as *mut MainState)).hwnd = hwnd;
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let p = get_userdata(hwnd);
    if p == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *(p as *mut MainState);

    if st.showme_msg != 0 && msg == st.showme_msg {
        if !is_window_visible(hwnd) {
            show(hwnd, true);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        flash_topmost(hwnd);
        bring_to_front(hwnd);
        return LRESULT(0);
    }

    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            click_button(st, id);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_DOTS && st.base_status.is_some() {
                st.dots = (st.dots + 1) % 4;
                invalidate(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint(hwnd, st);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let r = logo_rect();
            if x >= r.left && x < r.right && y >= r.top && y < r.bottom {
                show_about(st);
            }
            LRESULT(0)
        }
        WM_APP_WORKER => {
            handle_events(st);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            windows::Win32::Graphics::Gdi::SetBkMode(hdc, windows::Win32::Graphics::Gdi::TRANSPARENT);
            windows::Win32::Graphics::Gdi::SetTextColor(hdc, windows::Win32::Foundation::COLORREF(0));
            LRESULT(dialog_brush(0))
        }
        WM_CLOSE => {
            save_path(st);
            destroy_window(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            post_quit();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
