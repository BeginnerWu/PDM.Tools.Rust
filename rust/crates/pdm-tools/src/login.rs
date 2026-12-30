//! 登录窗体：输入鉴权服务地址 + 用户名密码 → 后台调用鉴权服务（`pdm_core::gateway`）
//! → 校验通过后进入 GitHub 版本检查 → 成功则携带 attrs（setting.dat 内容）进入主程序。
//!
//! 客户端不再读取 `server_creds.bin`，也不直连 SFTP：服务器凭据只存在于管理员工具 PDMsetting。

use crate::util::{font, set_ui_font};
use pdm_core::config::{load_config, save_config, LocalConfig};
use pdm_core::gateway::{self, GatewayError, GatewayLogin};
use pdm_core::github::ReleaseInfo;
use pdm_core::models::UserInfo;
use pdm_core::paths::{exe_dir, user_data_file};
use pdm_core::settings::CustomAttrs;
use pdm_win::*;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{SetBkMode, SetTextColor, HDC, TRANSPARENT};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, SendMessageW};

pub struct LoginOutcome {
    pub user: UserInfo,
    pub attrs: CustomAttrs,
}

const CLASS_NAME: &str = "PdmLoginWnd";
const TITLE_LOGIN: &str = "登录";
const TITLE_VERIFYING: &str = "登录 - 正在验证账号…";
const TITLE_CHECKING: &str = "登录 - 正在检测版本更新…";
const ID_BG1: usize = 90;
const ID_BG2: usize = 91;
const ID_SERVER: usize = 101;
const ID_UID: usize = 102;
const ID_PWD: usize = 103;
const ID_REMEMBER: usize = 104;
const ID_LOGIN: usize = 105;
const ID_CANCEL: usize = 106;
const ID_LINK: usize = 107;

const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BST_CHECKED: usize = 1;

const PLACEHOLDER_SERVER: &str = "请输入鉴权服务地址";
/// 默认鉴权服务地址（自定义域名，避免国内网络对 workers.dev 的 DNS 污染）。
const DEFAULT_SERVER: &str = "https://pdm.wurunxiang.cloudns.be";

enum Event {
    /// 鉴权服务登录结果。
    Login(Result<GatewayLogin, GatewayError>),
    /// GitHub 最新 Release 检查结果：Ok(Some) 表示有新版本。
    Update(Result<Option<ReleaseInfo>, String>),
}

struct LoginState {
    hwnd: HWND,
    server: HWND,
    uid: HWND,
    pwd: HWND,
    remember: HWND,
    login_btn: HWND,
    cancel_btn: HWND,
    link: HWND,
    queue: Arc<Mutex<VecDeque<Event>>>,
    /// 正在验证账号或检查更新：忽略重复点击。
    busy: bool,
    /// 账号已通过鉴权，正在等待 GitHub 版本检查结果。
    checking_update: bool,
    /// 鉴权通过后待进入主界面的用户与 attrs。
    pending_user: Option<UserInfo>,
    pending_attrs: CustomAttrs,
    finished: Option<LoginOutcome>,
}

/// 运行登录窗体；返回登录成功后的用户与自定义属性，取消/关闭返回 None。
pub fn run() -> Option<LoginOutcome> {
    let _ = register_class(CLASS_NAME, Some(wndproc), default_icon(), dialog_brush(0));
    let state = Box::new(LoginState {
        hwnd: HWND::default(),
        server: HWND::default(),
        uid: HWND::default(),
        pwd: HWND::default(),
        remember: HWND::default(),
        login_btn: HWND::default(),
        cancel_btn: HWND::default(),
        link: HWND::default(),
        queue: Arc::new(Mutex::new(VecDeque::new())),
        busy: false,
        checking_update: false,
        pending_user: None,
        pending_attrs: Default::default(),
        finished: None,
    });
    let ptr = Box::into_raw(state);
    let hwnd = create_top_window(CLASS_NAME, TITLE_LOGIN, s(291), s(200), default_icon(), ptr as *mut c_void);
    if hwnd.0.is_null() {
        let _ = unsafe { Box::from_raw(ptr) };
        return None;
    }
    define_controls(ptr, hwnd);
    load_config_to_ui(unsafe { &mut *ptr });
    show(hwnd, true);
    run_message_loop(Some(hwnd));
    let state = unsafe { Box::from_raw(ptr) };
    state.finished
}

fn define_controls(p: *mut LoginState, hwnd: HWND) {
    // 背景分组框（先创建，保持在其它控件下方）
    set_font(create_group(hwnd, "", ID_BG1, s(6), s(0), s(280), s(174)), &font(false));
    set_font(create_group(hwnd, "", ID_BG2, s(13), s(14), s(267), s(110)), &font(false));

    let l1 = create_label(hwnd, "服务器(S)：", 0, s(24), s(31), s(62), s(20));
    let e1 = create_edit(hwnd, DEFAULT_SERVER, ID_SERVER, s(88), s(28), s(181), s(23), false);
    set_placeholder(e1, PLACEHOLDER_SERVER);
    let l2 = create_label(hwnd, "用户名(N)：", 0, s(21), s(62), s(66), s(20));
    let e2 = create_edit(hwnd, "", ID_UID, s(88), s(59), s(181), s(23), false);
    let l3 = create_label(hwnd, "密码(P)：", 0, s(36), s(93), s(52), s(20));
    let e3 = create_edit(hwnd, "", ID_PWD, s(87), s(90), s(181), s(23), true);
    let b1 = create_button(hwnd, "确 定", ID_LOGIN, s(42), s(132), s(88), s(28));
    let b2 = create_button(hwnd, "取 消", ID_CANCEL, s(150), s(132), s(88), s(28));
    let cb = create_checkbox(hwnd, "记住密码", ID_REMEMBER, s(16), s(178), s(86), s(21));
    let link = create_control(
        hwnd,
        "STATIC",
        "更改密码",
        0x0100,
        0,
        ID_LINK,
        s(213),
        s(178),
        s(60),
        s(18),
    );

    for c in [l1, l2, l3, e1, e2, e3, b1, b2, cb, link] {
        set_ui_font(c);
    }
    unsafe {
        let st = &mut *(p as *mut LoginState);
        st.server = e1;
        st.uid = e2;
        st.pwd = e3;
        st.remember = cb;
        st.login_btn = b1;
        st.cancel_btn = b2;
        st.link = link;
        let _ = st.cancel_btn;
        let _ = st.login_btn;
    }
}

fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 as usize == BST_CHECKED }
}

fn set_checked(hwnd: HWND, checked: bool) {
    unsafe {
        SendMessageW(hwnd, BM_SETCHECK, WPARAM(if checked { 1 } else { 0 }), LPARAM(0));
    }
}

fn save_config_from_ui(st: &LoginState) {
    let remember = is_checked(st.remember);
    let cfg = LocalConfig {
        server: get_text(st.server).trim().to_string(),
        username: get_text(st.uid).trim().to_string(),
        remember_password: remember,
        password: if remember { get_text(st.pwd) } else { String::new() },
    };
    if let Err(e) = save_config(&cfg) {
        msg_error(Some(st.hwnd), &e, "错误");
    }
}

/// 判断是否为旧版配置里的 SFTP 服务器地址（内网/回环 IP 或 localhost）。
fn is_legacy_sftp_server(raw: &str) -> bool {
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw);
    let hostport = rest.split('/').next().unwrap_or("");
    let host = if hostport.starts_with('[') {
        hostport.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok()) {
        let a: u8 = parts[0].parse().unwrap_or(0);
        let b: u8 = parts[1].parse().unwrap_or(0);
        return a == 10
            || a == 127
            || (a == 192 && b == 168)
            || (a == 172 && (16..=31).contains(&b))
            || (a == 169 && b == 254);
    }
    false
}

fn load_config_to_ui(st: &mut LoginState) {
    if !user_data_file("config.dat").exists() {
        return;
    }
    let cfg = load_config();
    let saved_server = cfg.server.trim();
    // 旧版 config.dat 的 server 是 SFTP 服务器地址（常见为内网 IP）或已停用的 workers.dev，
    // 这些都不能作为鉴权服务地址，统一忽略并沿用默认鉴权地址。
    if !saved_server.is_empty()
        && !saved_server.contains(".workers.dev")
        && !is_legacy_sftp_server(saved_server)
    {
        set_text(st.server, saved_server);
    }
    set_text(st.uid, &cfg.username);
    set_checked(st.remember, cfg.remember_password);
    if cfg.remember_password && !cfg.password.is_empty() {
        // 记住密码：仅回填密码，不自动登录，由用户手动点击“确定”登录。
        set_text(st.pwd, &cfg.password);
    }
}

fn click_login(st: &mut LoginState) {
    if st.busy || st.finished.is_some() {
        return;
    }
    let server = get_text(st.server).trim().to_string();
    let username = get_text(st.uid).trim().to_string();
    let password = get_text(st.pwd);
    if server.is_empty() {
        msg_warn(Some(st.hwnd), PLACEHOLDER_SERVER, "提示");
        unsafe {
            let _ = SetFocus(st.server);
        }
        return;
    }
    if username.is_empty() {
        msg_warn(Some(st.hwnd), "请输入用户名", "提示");
        unsafe {
            let _ = SetFocus(st.uid);
        }
        return;
    }
    // 先保存界面配置：若随后选择立即更新会直接退出，下次打开仍能回填
    save_config_from_ui(st);
    st.busy = true;
    st.checking_update = false;
    st.pending_user = None;
    set_enabled(st.login_btn, false);
    set_text(st.hwnd, TITLE_VERIFYING);

    let queue = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    spawn(move || {
        let res = gateway::login(&server, &username, &password);
        queue.lock().unwrap().push_back(Event::Login(res));
        post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
    });
}

/// 账号鉴权通过后，后台检查 GitHub 最新 Release。
/// 使用较短超时（连接 5s / 总 10s）；超时、失败一律按“无更新”继续登录，不能卡住登录流程。
fn start_update_check(st: &mut LoginState) {
    let queue = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    let server = get_text(st.server).trim().to_string();
    spawn(move || {
        let local = pdm_core::version::current_version();
        // 先走鉴权服务 /api/version（Cloudflare 中转查询 GitHub，直连 GitHub 不可达时仍可检查），
        // 失败再回退 GitHub 网页跳转；单段超时 3s 连接 / 6s 总时长。
        let result = pdm_core::github::check_for_update_auto(
            &server,
            &local,
            std::time::Duration::from_secs(3),
            std::time::Duration::from_secs(6),
        );
        match &result {
            Ok(Some(rel)) => pdm_automation::trace(&format!(
                "github update check: local={local} latest_tag={} update_available=true url={}",
                rel.tag_name, rel.html_url
            )),
            Ok(None) => pdm_automation::trace(&format!(
                "github update check: local={local} no update"
            )),
            Err(e) => pdm_automation::trace(&format!(
                "github update check failed: {e} (treated as no update, login continues)"
            )),
        }
        queue.lock().unwrap().push_back(Event::Update(result));
        post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
    });
}

/// 凭据已校验通过：写入登录结果并关闭登录窗，进入主程序。
fn complete_login(st: &mut LoginState, user: UserInfo) {
    let attrs_out = std::mem::take(&mut st.pending_attrs);
    st.finished = Some(LoginOutcome { user, attrs: attrs_out });
    destroy_window(st.hwnd);
}

fn open_change_password(st: &mut LoginState) {
    let server = get_text(st.server).trim().to_string();
    if server.is_empty() {
        msg_warn(Some(st.hwnd), PLACEHOLDER_SERVER, "提示");
        unsafe {
            let _ = SetFocus(st.server);
        }
        return;
    }
    let username = get_text(st.uid).trim().to_string();
    let _ = crate::changepwd::run(st.hwnd, &server, &username);
}

/// 发现新版本时询问并启动更新程序；返回 true 表示已启动更新器（调用方应退出）。
fn prompt_update(st: &LoginState, release: &ReleaseInfo) -> bool {
    let local = pdm_core::version::current_version();
    let ask = ask_yes_no(
        Some(st.hwnd),
        &format!(
            "发现新版本: {}\n当前版本: {}\n\n是否立即更新？",
            release.version, local
        ),
        "发现新版本",
    );
    if !ask {
        return false;
    }
    let updater = exe_dir().join("PDMUpdateManager.exe");
    if !updater.exists() {
        msg_error(
            Some(st.hwnd),
            &format!("未找到更新程序：{}", updater.display()),
            "更新失败",
        );
        return false;
    }
    let main_exe = std::env::current_exe().unwrap_or_default();
    match std::process::Command::new(&updater).arg(&main_exe).spawn() {
        Ok(_) => {
            pdm_automation::trace("update manager spawned, exiting main app");
            std::process::exit(0);
        }
        Err(e) => {
            msg_error(
                Some(st.hwnd),
                &format!("启动更新程序失败：{e}"),
                "更新失败",
            );
            false
        }
    }
}

fn reset_after_failure(st: &mut LoginState) {
    st.busy = false;
    st.checking_update = false;
    st.pending_user = None;
    set_enabled(st.login_btn, true);
    set_text(st.hwnd, TITLE_LOGIN);
}

fn handle_events(st: &mut LoginState) {
    loop {
        let ev = { st.queue.lock().unwrap().pop_front() };
        let Some(ev) = ev else { break };
        match ev {
            Event::Login(Ok(login)) => {
                st.pending_attrs = login.attrs;
                st.pending_user = Some(gateway::to_user_info(&login.user, &get_text(st.uid)));
                // 账号校验通过后再检查 GitHub 版本更新
                st.checking_update = true;
                set_text(st.hwnd, TITLE_CHECKING);
                start_update_check(st);
            }
            Event::Login(Err(e)) => {
                reset_after_failure(st);
                show(st.hwnd, true);
                bring_to_front(st.hwnd);
                if e.is_locked() {
                    message_box(Some(st.hwnd), &e.message, "账号锁定", Buttons::Ok, Icon::Warning, false);
                } else {
                    msg_error(Some(st.hwnd), &e.to_string(), "登录失败");
                }
                set_text(st.pwd, "");
                unsafe {
                    let _ = SetFocus(st.pwd);
                }
            }
            Event::Update(result) => {
                // 仅处理本次登录发起的版本检查
                if !st.checking_update {
                    continue;
                }
                st.checking_update = false;
                set_text(st.hwnd, TITLE_LOGIN);
                // 有新版本时询问；用户选择“是”会拉起更新器并退出进程（不登录）。
                // 用户选择暂不更新、无更新、或检查失败/超时，都按正常登录继续。
                match result {
                    Ok(Some(release)) => {
                        if prompt_update(st, &release) {
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        // 不再静默当作“无更新”：明确告知是检查失败（网络/服务不可达）
                        msg_warn(
                            Some(st.hwnd),
                            &format!(
                                "无法检查更新：{e}\n\n将直接进入软件；如已有新版本安装包，可手动运行升级。"
                            ),
                            "检查更新失败",
                        );
                    }
                }
                if let Some(user) = st.pending_user.take() {
                    complete_login(st, user);
                    return;
                }
                reset_after_failure(st);
            }
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let p = nccreate_state(lparam);
        set_userdata(hwnd, p);
        if p != 0 {
            (*(p as *mut LoginState)).hwnd = hwnd;
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let p = get_userdata(hwnd);
    if p == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *(p as *mut LoginState);
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            match id {
                1 | ID_LOGIN => click_login(st),
                2 | ID_CANCEL => {
                    save_config_from_ui(st);
                    destroy_window(hwnd);
                }
                ID_LINK => open_change_password(st),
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
            if lparam.0 as usize == st.link.0 as usize {
                SetTextColor(hdc, COLORREF(0x00FF0000));
            }
            LRESULT(dialog_brush(0))
        }
        WM_CLOSE => {
            save_config_from_ui(st);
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
