//! 更改密码窗体（对应原版 Form5）：校验原密码（3 次失败永久锁定）→ 校验新密码 → 远程更新（保留原 salt）。

use crate::util::{font, set_ui_font};
use pdm_core::crypto::hash_password;
use pdm_core::models::UserInfo;
use pdm_core::remote::SftpFs;
use pdm_core::users::UsersProvider;
use pdm_win::*;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{SetBkMode, SetTextColor, HDC, TRANSPARENT};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, ES_AUTOHSCROLL, ES_CENTER, WS_EX_CLIENTEDGE, WS_TABSTOP,
};

pub struct ChangeOutcome {
    pub changed: bool,
    pub locked: bool,
}

const CLASS_NAME: &str = "PdmChangePwdWnd";
const ID_BG: usize = 90;
const ID_USER: usize = 111;
const ID_OLD: usize = 112;
const ID_NEW1: usize = 113;
const ID_NEW2: usize = 114;
const ID_OK: usize = 115;
const MAX_TRY: i32 = 3;

enum Ev {
    Locked,
    Updated(Result<bool, String>),
}

struct ChangeState {
    hwnd: HWND,
    user_edit: HWND,
    old_edit: HWND,
    new1_edit: HWND,
    new2_edit: HWND,
    ok_btn: HWND,
    users: Vec<UserInfo>,
    fs: SftpFs,
    base_dir: String,
    queue: Arc<Mutex<VecDeque<Ev>>>,
    tries: i32,
    busy: bool,
    disabled: bool,
    changed: bool,
    locked: bool,
}

pub fn run(parent: HWND, username: &str, users: &[UserInfo], fs: SftpFs, base_dir: &str) -> ChangeOutcome {
    let _ = register_class(CLASS_NAME, Some(wndproc), default_icon(), dialog_brush(0));
    let state = Box::new(ChangeState {
        hwnd: HWND::default(),
        user_edit: HWND::default(),
        old_edit: HWND::default(),
        new1_edit: HWND::default(),
        new2_edit: HWND::default(),
        ok_btn: HWND::default(),
        users: users.to_vec(),
        fs,
        base_dir: base_dir.to_string(),
        queue: Arc::new(Mutex::new(VecDeque::new())),
        tries: 0,
        busy: false,
        disabled: false,
        changed: false,
        locked: false,
    });
    let ptr = Box::into_raw(state);
    let hwnd = create_top_window(CLASS_NAME, "更改密码", s(260), s(187), default_icon(), ptr as *mut c_void);
    if hwnd.0.is_null() {
        let _ = unsafe { Box::from_raw(ptr) };
        return ChangeOutcome { changed: false, locked: false };
    }
    let st = unsafe { &mut *ptr };
    st.hwnd = hwnd;
    define_controls(st, username);
    // 相对父窗口居中（对应 FormStartPosition.CenterParent）
    if !parent.0.is_null() {
        let pr = client_rect(parent);
        let mut wr = windows::Win32::Foundation::RECT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut wr);
        }
        let w = wr.right - wr.left;
        let h = wr.bottom - wr.top;
        let mut prc = windows::Win32::Foundation::RECT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(parent, &mut prc);
        }
        let _ = pr;
        let x = (prc.left + prc.right - w) / 2;
        let y = (prc.top + prc.bottom - h) / 2;
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                hwnd,
                HWND::default(),
                x,
                y,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }
    show(hwnd, true);
    run_message_loop(Some(hwnd));
    let state = unsafe { Box::from_raw(ptr) };
    ChangeOutcome { changed: state.changed, locked: state.locked }
}

fn edit_center(parent: HWND, id: usize, x: i32, y: i32) -> HWND {
    create_control(
        parent,
        "EDIT",
        "",
        WS_TABSTOP.0 | ES_AUTOHSCROLL as u32 | ES_CENTER as u32,
        WS_EX_CLIENTEDGE.0 as u32,
        id,
        s(x),
        s(y),
        s(173),
        s(23),
    )
}

fn define_controls(st: &mut ChangeState, username: &str) {
    let hwnd = st.hwnd;
    set_font(create_group(hwnd, "", ID_BG, s(6), s(7), s(246), s(135)), &font(false));
    let l1 = create_label(hwnd, "用户名：", 0, s(16), s(24), s(56), s(20));
    let e1 = edit_center(hwnd, ID_USER, 71, 18);
    let l2 = create_label(hwnd, "原密码：", 0, s(16), s(55), s(56), s(20));
    let e2 = edit_center(hwnd, ID_OLD, 71, 49);
    let l3 = create_label(hwnd, "新密码：", 0, s(16), s(86), s(56), s(20));
    let e3 = edit_center(hwnd, ID_NEW1, 71, 80);
    let e4 = edit_center(hwnd, ID_NEW2, 71, 111);
    let ok = create_default_button(hwnd, "确  定", ID_OK, s(81), s(150), s(103), s(28));
    for c in [l1, l2, l3, e1, e2, e3, e4, ok] {
        set_ui_font(c);
    }
    if !username.is_empty() {
        set_text(e1, username);
    }
    set_placeholder(e2, "请输入原密码");
    set_placeholder(e3, "请输入新密码");
    set_placeholder(e4, "请再次输入新密码");
    st.user_edit = e1;
    st.old_edit = e2;
    st.new1_edit = e3;
    st.new2_edit = e4;
    st.ok_btn = ok;
}

fn validate_local(users: &[UserInfo], username: &str, password: &str) -> Result<UserInfo, String> {
    let uname = username.trim();
    let Some(user) = users.iter().find(|u| u.Username.eq_ignore_ascii_case(uname)) else {
        return Err("用户不存在".to_string());
    };
    if !user.IsActive {
        return Err("用户已禁用".to_string());
    }
    if user.is_locked() {
        return Err("用户账号已被永久锁定，请联系管理员解锁".to_string());
    }
    let hash = hash_password(password, user.Salt.as_str());
    if !hash.eq_ignore_ascii_case(user.PasswordHash.trim()) {
        return Err("用户名或密码错误".to_string());
    }
    Ok(user.clone())
}

fn click_ok(st: &mut ChangeState) {
    if st.busy || st.disabled {
        return;
    }
    let username = get_text(st.user_edit).trim().to_string();
    let old_pwd = get_text(st.old_edit);
    let new_pwd = get_text(st.new1_edit);
    let new_pwd2 = get_text(st.new2_edit);

    let user = match validate_local(&st.users, &username, &old_pwd) {
        Ok(u) => u,
        Err(_) => {
            st.tries += 1;
            if st.tries >= MAX_TRY {
                start_lock(st, username);
            } else {
                msg_warn(
                    Some(st.hwnd),
                    &format!("原密码错误！你还有 {} 次机会。", MAX_TRY - st.tries),
                    "错误",
                );
            }
            return;
        }
    };
    if user.is_locked() {
        message_box(Some(st.hwnd), "账号已被永久锁定，请联系管理员解锁。", "锁定", Buttons::Ok, Icon::Error, false);
        st.disabled = true;
        set_enabled(st.ok_btn, false);
        return;
    }
    if new_pwd.trim().is_empty() || new_pwd2.trim().is_empty() {
        msg_warn(Some(st.hwnd), "新密码不能为空", "错误");
        return;
    }
    if new_pwd != new_pwd2 {
        msg_warn(Some(st.hwnd), "两次密码输入不一致，请重新输入", "错误");
        return;
    }

    // 远程更新（保留原 salt）
    st.busy = true;
    let fs = st.fs.clone();
    let base = st.base_dir.clone();
    let q = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    let uid = user.Id;
    let pwd = new_pwd;
    spawn(move || {
        let mut provider = UsersProvider::new();
        let res = provider
            .load(&fs, &base, true)
            .and_then(|_| provider.update_password(&fs, &base, uid, &pwd, true));
        q.lock().unwrap().push_back(Ev::Updated(res));
        post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
    });
}

fn start_lock(st: &mut ChangeState, username: String) {
    let Some(uid) = st.users.iter().find(|u| u.Username.eq_ignore_ascii_case(username.trim())).map(|u| u.Id) else {
        return;
    };
    st.busy = true;
    let fs = st.fs.clone();
    let base = st.base_dir.clone();
    let q = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    spawn(move || {
        let mut provider = UsersProvider::new();
        let _ = provider
            .load(&fs, &base, true)
            .and_then(|_| provider.lock_user(&fs, &base, uid, UserInfo::MAX_LOCK_UNTIL));
        q.lock().unwrap().push_back(Ev::Locked);
        post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
    });
}

fn handle_events(st: &mut ChangeState) {
    loop {
        let ev = { st.queue.lock().unwrap().pop_front() };
        let Some(ev) = ev else { break };
        match ev {
            Ev::Locked => {
                st.busy = false;
                st.locked = true;
                st.disabled = true;
                set_enabled(st.ok_btn, false);
                message_box(
                    Some(st.hwnd),
                    "账号已被永久锁定，请联系管理员解锁。",
                    "锁定",
                    Buttons::Ok,
                    Icon::Error,
                    false,
                );
            }
            Ev::Updated(Ok(true)) => {
                st.busy = false;
                msg_info(Some(st.hwnd), "密码修改成功！", "成功");
                st.changed = true;
                destroy_window(st.hwnd);
            }
            Ev::Updated(_) => {
                st.busy = false;
                msg_error(Some(st.hwnd), "密码修改失败，请重试。", "错误");
            }
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let p = nccreate_state(lparam);
        set_userdata(hwnd, p);
        if p != 0 {
            (*(p as *mut ChangeState)).hwnd = hwnd;
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let p = get_userdata(hwnd);
    if p == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *(p as *mut ChangeState);
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            match id {
                1 | ID_OK => click_ok(st),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_WORKER => {
            handle_events(st);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(0));
            LRESULT(dialog_brush(0))
        }
        WM_CLOSE => {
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
