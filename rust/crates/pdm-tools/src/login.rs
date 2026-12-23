//! 登录窗体（对应原版 Form4）：读取凭据 → 连接 SFTP → 加载 users.json / setting.dat → 加载本地配置 → 登录。

use crate::util::{font, set_ui_font};
use pdm_core::config::{load_config, save_config, LocalConfig};
use pdm_core::creds::{load_credentials, ServerCreds};
use pdm_core::crypto::hash_password;
use pdm_core::github::ReleaseInfo;
use pdm_core::models::UserInfo;
use pdm_core::paths::{exe_dir, user_data_file};
use pdm_core::remote::{SftpConfig, SftpFs};
use pdm_core::settings::{load_settings, CustomAttrs};
use pdm_core::users::UsersProvider;
use pdm_core::{normalize_host, DEFAULT_REMOTE_DIR};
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
const TITLE_CONNECTING: &str = "登录 - 正在连接服务器…";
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

// 服务器地址不再内置默认值：首次打开输入框为空并显示浅灰占位提示，
// 用户输入后保存到 config.dat，下次打开直接回填并用于连接。
// 主机解析优先级：环境变量 PDM_SFTP_HOST（临时覆盖）> 登录窗/已保存地址 > server_creds.bin 的 Host。
const PLACEHOLDER_SERVER: &str = "请输入服务器地址";
const LEGACY_PLACEHOLDER_HOSTS: [&str; 2] = ["sftp.example.com", "example.com"];
const MAX_LOGIN_ATTEMPTS: i32 = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InitState {
    Loading,
    Ready,
    Failed,
    /// 尚未提供服务器地址：不连接，等待用户在“服务器”栏输入后重试
    NeedServer,
}

enum InitErr {
    /// 连接/读取失败，携带底层错误详情（超时、认证失败、网络不可达等）
    Connect(String),
    Msg(String),
}

struct InitOk {
    users: Vec<UserInfo>,
    attrs: CustomAttrs,
}

enum Event {
    Init(Result<InitOk, InitErr>),
    /// GitHub 最新 Release 检查结果：Ok(Some) 表示有新版本。
    Update(Result<Option<ReleaseInfo>, String>),
    Locked(Result<Vec<UserInfo>, String>),
    Refreshed(Result<(Vec<UserInfo>, CustomAttrs), String>),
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
    fs: Option<SftpFs>,
    base_dir: String,
    users: Option<Vec<UserInfo>>,
    attrs: CustomAttrs,
    queue: Arc<Mutex<VecDeque<Event>>>,
    init_state: InitState,
    /// 加载未完成时用户点了“确定”：加载完成后自动继续登录（含凭据校验与版本检查）
    pending_login: bool,
    /// 已通过本地凭据校验，正在等待 GitHub 版本检查结果
    checking_update: bool,
    /// 凭据校验通过、等待版本检查结束后完成登录的用户
    pending_user: Option<UserInfo>,
    attempts: i32,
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
        fs: None,
        base_dir: DEFAULT_REMOTE_DIR.to_string(),
        users: None,
        attrs: Default::default(),
        queue: Arc::new(Mutex::new(VecDeque::new())),
        init_state: InitState::Loading,
        pending_login: false,
        checking_update: false,
        pending_user: None,
        attempts: 0,
        finished: None,
    });
    let ptr = Box::into_raw(state);
    let hwnd = create_top_window(CLASS_NAME, TITLE_LOGIN, s(291), s(200), default_icon(), ptr as *mut c_void);
    if hwnd.0.is_null() {
        let _ = unsafe { Box::from_raw(ptr) };
        return None;
    }
    define_controls(ptr, hwnd);
    // 先恢复上次填写的服务器/用户名/记住密码到界面，再按解析出的真实主机连接
    load_config_to_ui(unsafe { &mut *ptr });
    show(hwnd, true);
    start_init(unsafe { &mut *ptr });
    run_message_loop(Some(hwnd));
    let state = unsafe { Box::from_raw(ptr) };
    state.finished
}

fn define_controls(p: *mut LoginState, hwnd: HWND) {
    // 背景分组框（先创建，保持在其它控件下方）
    set_font(create_group(hwnd, "", ID_BG1, s(6), s(0), s(280), s(174)), &font(false));
    set_font(create_group(hwnd, "", ID_BG2, s(13), s(14), s(267), s(110)), &font(false));

    let l1 = create_label(hwnd, "服务器(S)：", 0, s(24), s(31), s(62), s(20));
    let e1 = create_edit(hwnd, "", ID_SERVER, s(88), s(28), s(181), s(23), false);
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

fn is_placeholder_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    LEGACY_PLACEHOLDER_HOSTS.contains(&h.as_str())
}

/// 从输入框/配置文本中解析主机与端口，支持 `http://host:port/path`、`host:port`、`host`。
fn parse_server_field(text: &str) -> (Option<String>, Option<u16>) {
    let s = text.trim();
    let s = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
        .or_else(|| s.strip_prefix("sftp://"))
        .unwrap_or(s);
    let authority = s.split('/').next().unwrap_or("").trim();
    if authority.is_empty() || authority.contains(char::is_whitespace) {
        return (None, None);
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        match rest.split_once(']') {
            Some((h, tail)) => (h.to_string(), tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok())),
            None => (rest.to_string(), None),
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        match p.parse::<u16>() {
            Ok(port) => (h.to_string(), Some(port)),
            Err(_) => (authority.to_string(), None),
        }
    } else {
        (authority.to_string(), None)
    };
    let host = host.trim().trim_end_matches('/');
    if host.is_empty() || is_placeholder_host(host) {
        return (None, None);
    }
    (Some(normalize_host(host)), port)
}

/// 按优先级选主机与端口：环境变量（临时覆盖）> 登录窗/已保存地址 > 凭据文件中的 Host。
/// 不再提供内置默认地址；三处都没有可用地址时返回 None。
fn resolve_host_port_parts(
    ui_text: &str,
    env_host_text: Option<&str>,
    env_port_override: Option<u16>,
    cred_host_text: Option<&str>,
    cred_port: Option<u16>,
) -> Option<(String, u16)> {
    let (ui_host, ui_port) = parse_server_field(ui_text);
    let (env_host, env_inline_port) = env_host_text
        .map(parse_server_field)
        .unwrap_or((None, None));
    let env_port = env_port_override.or(env_inline_port);
    let (cred_host, cred_inline_port) = cred_host_text
        .map(parse_server_field)
        .unwrap_or((None, None));
    let cred_port = cred_inline_port.or(cred_port);

    let (host, host_port) = if let Some(h) = env_host {
        (h, env_port)
    } else if let Some(h) = ui_host {
        (h, ui_port)
    } else if let Some(h) = cred_host {
        (h, cred_port)
    } else {
        return None;
    };
    Some((host, host_port.or(env_port).or(cred_port).unwrap_or(22)))
}

fn resolve_host_port(st: &LoginState, creds: Option<&ServerCreds>) -> Option<(String, u16)> {
    let env_host = std::env::var("PDM_SFTP_HOST").ok();
    let env_port = std::env::var("PDM_SFTP_PORT").ok().and_then(|p| p.parse::<u16>().ok());
    resolve_host_port_parts(
        &get_text(st.server),
        env_host.as_deref(),
        env_port,
        creds.and_then(|c| c.Host.as_deref()),
        creds.and_then(|c| c.Port),
    )
}

fn fail_init(st: &mut LoginState, msg: &str, title: &str) {
    st.init_state = InitState::Failed;
    st.pending_login = false;
    set_text(st.hwnd, TITLE_LOGIN);
    msg_error(Some(st.hwnd), msg, title);
}

fn start_init(st: &mut LoginState) {
    let creds = load_credentials();
    // 地址来自界面（已保存地址/刚输入并保存）、环境变量或凭据文件；都没有时不连接也不报错，
    // 停留在等待输入状态，让用户先填写“服务器”栏。
    let Some((host, port)) = resolve_host_port(st, creds.as_ref()) else {
        st.init_state = InitState::NeedServer;
        st.pending_login = false;
        st.fs = None;
        set_text(st.hwnd, TITLE_LOGIN);
        return;
    };
    let Some(creds) = creds else {
        fail_init(st, "未找到有效的服务器凭据！", "错误");
        return;
    };
    if !creds.is_valid() {
        fail_init(st, "未找到有效的服务器凭据！", "错误");
        return;
    }
    st.init_state = InitState::Loading;
    let cfg = SftpConfig::new(&host, port, &creds.Username, &creds.Password);
    let fs = SftpFs::new(cfg);
    st.fs = Some(fs.clone());
    st.base_dir = DEFAULT_REMOTE_DIR.to_string();

    let queue = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    let base = st.base_dir.trim_end_matches('/').to_string();
    // 初始化读取 users.json / setting.dat，在标题栏给出可见的连接状态。
    set_text(st.hwnd, TITLE_CONNECTING);

    // 初始化：一次 SSH 连接读取 users.json / setting.dat，避免多次握手导致“数据未就绪”。
    // 版本检查放在用户点击登录、凭据校验通过之后执行。
    spawn(move || {
        let push = |ev: Event| {
            queue.lock().unwrap().push_back(ev);
            post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
        };
        let paths = vec![
            format!("{base}/users.json"),
            format!("{base}/setting.dat"),
        ];
        // 网络抖动时自动重试一次（例如切换 Wi-Fi / 瞬时丢包）
        let mut last_err = String::new();
        let mut files_opt = None;
        for attempt in 1..=2 {
            match fs.download_batch(&paths) {
                Ok(f) => {
                    files_opt = Some(f);
                    break;
                }
                Err(e) => {
                    pdm_automation::trace(&format!(
                        "login init connect failed attempt={attempt} host={host} port={port} user={} err={e}",
                        creds.Username
                    ));
                    last_err = e;
                    if attempt < 2 {
                        std::thread::sleep(std::time::Duration::from_millis(600));
                    }
                }
            }
        }
        let files = match files_opt {
            Some(f) => f,
            None => {
                push(Event::Init(Err(InitErr::Connect(last_err))));
                return;
            }
        };
        let users_raw = files.first().cloned().flatten();
        let settings_raw = files.get(1).cloned().flatten();

        let users = match users_raw {
            Some(data) => pdm_core::users::parse_users(&data),
            // 远程缺少 users.json：与原版一致自动创建空数组
            None => UsersProvider::new().load(&fs, &base, true),
        };
        let attrs = match settings_raw {
            Some(data) => Ok(pdm_core::settings::parse_settings(&String::from_utf8_lossy(&data))),
            None => load_settings(&fs, &base),
        };
        let (users, attrs) = match (users, attrs) {
            (Ok(u), Ok(a)) => (u, a),
            (Err(e), _) | (_, Err(e)) => {
                push(Event::Init(Err(InitErr::Msg(format!("初始化失败：{e}")))));
                return;
            }
        };

        push(Event::Init(Ok(InitOk { users, attrs })));
    });
}

/// 点击登录且本地凭据校验通过后，后台检查 GitHub 最新 Release。
/// 使用较短超时（连接 5s / 总 10s，考虑跨境访问 github.com 首次握手可能需 5s 左右）；
/// 超时、失败一律按“无更新”继续登录，不能卡住登录流程。
fn start_update_check(st: &mut LoginState) {
    let queue = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    spawn(move || {
        let local = pdm_core::version::current_version();
        let result = pdm_core::github::check_for_update_with_timeouts(
            &local,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(10),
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

fn load_config_to_ui(st: &mut LoginState) {
    if !user_data_file("config.dat").exists() {
        return;
    }
    let cfg = load_config();
    // 旧版可能把示例占位地址保存进配置，这类值不再显示，保持输入框为空以显示占位提示。
    let saved_server = cfg.server.trim();
    if parse_server_field(saved_server).0.is_some() {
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
    // 检查版本更新期间忽略再次点击（按钮同时置灰），避免重复请求/重复弹窗
    if st.checking_update || st.finished.is_some() {
        return;
    }
    match st.init_state {
        InitState::Loading => {
            // 仍在连接/加载：不弹“数据未就绪”打断用户，记录意图，
            // 加载完成后自动继续（仍会先做凭据校验与版本检查）
            st.pending_login = true;
            return;
        }
        InitState::Failed | InitState::NeedServer => {
            // 首次输入服务器地址，或初始化失败后修改“服务器”栏重试：先确认地址已填写
            let creds = load_credentials();
            if resolve_host_port(st, creds.as_ref()).is_none() {
                msg_warn(Some(st.hwnd), PLACEHOLDER_SERVER, "提示");
                unsafe {
                    let _ = SetFocus(st.server);
                }
                return;
            }
            // 用户输入地址后立即保存（含用户名/记住密码状态），下次打开直接回填引用
            save_config_from_ui(st);
            st.pending_login = true;
            start_init(st);
            return;
        }
        InitState::Ready => {}
    }
    let username = get_text(st.uid).trim().to_string();
    let password = get_text(st.pwd);
    if username.is_empty() {
        msg_warn(Some(st.hwnd), "请输入用户名", "提示");
        unsafe {
            let _ = SetFocus(st.uid);
        }
        return;
    }
    let Some(users) = st.users.clone() else {
        msg_warn(Some(st.hwnd), "正在连接服务器并加载用户数据，请稍候...", "数据未就绪");
        return;
    };
    // 先用已加载的用户列表做本地校验（不联网），凭据错误直接提示，不进入版本检查
    match validate_local(&users, &username, &password) {
        Ok(user) => {
            st.attempts = 0;
            // 先保存界面配置：若随后选择立即更新会直接退出，下次打开仍能回填
            save_config_from_ui(st);
            st.pending_user = Some(user);
            // 版本检查：按钮置灰、标题提示“正在检测版本更新…”，由后台线程请求 GitHub
            st.checking_update = true;
            set_enabled(st.login_btn, false);
            set_text(st.hwnd, TITLE_CHECKING);
            start_update_check(st);
        }
        Err(message) => {
            handle_login_auth_error(st, &username, &message);
        }
    }
}

/// 本地凭据校验失败：累计尝试次数，达到上限时锁定账号。
fn handle_login_auth_error(st: &mut LoginState, username: &str, message: &str) {
    st.attempts += 1;
    let remaining = MAX_LOGIN_ATTEMPTS - st.attempts;
    show(st.hwnd, true);
    bring_to_front(st.hwnd);
    if message.contains("锁定") {
        message_box(Some(st.hwnd), message, "账号锁定", Buttons::Ok, Icon::Warning, false);
    } else if remaining > 0 {
        msg_error(Some(st.hwnd), &format!("{message}\n剩余尝试次数：{remaining}"), "登录失败");
    } else {
        start_lock(st, username.to_string());
        message_box(Some(st.hwnd), "账号已被锁定，请联系管理员解锁。", "账号锁定", Buttons::Ok, Icon::Warning, false);
    }
    set_text(st.pwd, "");
    unsafe {
        let _ = SetFocus(st.pwd);
    }
}

/// 凭据已校验通过：写入登录结果并关闭登录窗，进入主程序。
fn complete_login(st: &mut LoginState, user: UserInfo) {
    st.attempts = 0;
    let attrs_out = st.attrs.clone();
    st.finished = Some(LoginOutcome { user, attrs: attrs_out });
    destroy_window(st.hwnd);
}

fn start_lock(st: &mut LoginState, username: String) {
    let Some(fs) = st.fs.clone() else { return };
    let base = st.base_dir.clone();
    let users = st.users.clone().unwrap_or_default();
    let Some(uid) = users.iter().find(|u| u.Username.eq_ignore_ascii_case(username.trim())).map(|u| u.Id) else {
        return;
    };
    let q = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    spawn(move || {
        let mut provider = UsersProvider::new();
        let res = provider
            .load(&fs, &base, true)
            .and_then(|_| provider.lock_user(&fs, &base, uid, UserInfo::MAX_LOCK_UNTIL))
            .map(|_| provider.cached().to_vec());
        q.lock().unwrap().push_back(Event::Locked(res));
        post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
    });
}

fn start_refresh(st: &mut LoginState) {
    let Some(fs) = st.fs.clone() else { return };
    let base = st.base_dir.clone();
    let q = st.queue.clone();
    let hwnd_raw = st.hwnd.0 as usize;
    spawn(move || {
        let mut provider = UsersProvider::new();
        let res = provider
            .load(&fs, &base, true)
            .and_then(|users| load_settings(&fs, &base).map(|attrs| (users, attrs)));
        q.lock().unwrap().push_back(Event::Refreshed(res));
        post_message_raw(hwnd_raw as isize, WM_APP_WORKER);
    });
}

fn open_change_password(st: &mut LoginState) {
    let Some(fs) = st.fs.clone() else {
        msg_error(Some(st.hwnd), "无法连接到服务器，请检查网络连接和凭据配置。", "连接失败");
        return;
    };
    let username = get_text(st.uid).trim().to_string();
    let users = st.users.clone().unwrap_or_default();
    let outcome = crate::changepwd::run(st.hwnd, &username, &users, fs, &st.base_dir);
    if outcome.changed || outcome.locked {
        start_refresh(st);
    }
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

fn handle_events(st: &mut LoginState) {
    loop {
        let ev = { st.queue.lock().unwrap().pop_front() };
        let Some(ev) = ev else { break };
        match ev {
            Event::Init(Ok(init)) => {
                set_text(st.hwnd, TITLE_LOGIN);
                st.users = Some(init.users);
                st.attrs = init.attrs;
                st.init_state = InitState::Ready;
                // 仅在加载期间用户主动点过“确定”时自动继续登录；不再自动登录。
                // click_login 会先做本地凭据校验，再进入版本检查。
                if st.pending_login {
                    st.pending_login = false;
                    click_login(st);
                }
            }
            Event::Init(Err(InitErr::Connect(detail))) => {
                fail_init(
                    st,
                    &format!("无法连接到服务器，请检查网络连接和凭据配置。\n\n详细信息：{detail}"),
                    "连接失败",
                );
            }
            Event::Init(Err(InitErr::Msg(m))) => {
                fail_init(st, &m, "错误");
            }
            Event::Update(result) => {
                // 仅处理本次点击登录发起的版本检查；非检查状态的结果（如已取消）忽略
                if !st.checking_update {
                    continue;
                }
                st.checking_update = false;
                set_enabled(st.login_btn, true);
                set_text(st.hwnd, TITLE_LOGIN);
                // 有新版本时询问；用户选择“是”会拉起更新器并退出进程（不登录）。
                // 用户选择暂不更新、无更新、或检查失败/超时，都按正常登录继续。
                if let Ok(Some(release)) = result {
                    if prompt_update(st, &release) {
                        return;
                    }
                }
                if let Some(user) = st.pending_user.take() {
                    complete_login(st, user);
                    return;
                }
            }
            Event::Locked(Ok(list)) => {
                st.users = Some(list);
            }
            Event::Locked(Err(_)) => {}
            Event::Refreshed(Ok((users, attrs))) => {
                st.users = Some(users);
                st.attrs = attrs;
            }
            Event::Refreshed(Err(_)) => {}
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_default_server_when_nothing_provided() {
        assert_eq!(resolve_host_port_parts("", None, None, None, None), None);
        assert_eq!(
            resolve_host_port_parts("   ", Some("  "), None, Some(""), Some(22)),
            None
        );
        assert_eq!(
            resolve_host_port_parts("http://sftp.example.com", None, None, None, None),
            None
        );
    }

    #[test]
    fn saved_ui_server_is_used_directly() {
        assert_eq!(
            resolve_host_port_parts("files.example.org", None, None, None, None),
            Some(("files.example.org".to_string(), 22))
        );
        assert_eq!(
            resolve_host_port_parts(
                "files.example.org:2222",
                None,
                None,
                Some("cred.example.org"),
                Some(2200)
            ),
            Some(("files.example.org".to_string(), 2222))
        );
        assert_eq!(
            resolve_host_port_parts("  http://files.example.org/  ", None, None, None, None),
            Some(("files.example.org".to_string(), 22))
        );
    }

    #[test]
    fn env_host_overrides_saved_and_cred() {
        assert_eq!(
            resolve_host_port_parts(
                "saved.example.org",
                Some("env.example.org:2201"),
                None,
                Some("cred.example.org"),
                Some(2200)
            ),
            Some(("env.example.org".to_string(), 2201))
        );
        assert_eq!(
            resolve_host_port_parts(
                "",
                Some("env.example.org"),
                Some(2202),
                Some("cred.example.org"),
                Some(2200)
            ),
            Some(("env.example.org".to_string(), 2202))
        );
    }

    #[test]
    fn falls_back_to_cred_host_and_port() {
        assert_eq!(
            resolve_host_port_parts("", None, None, Some("cred.example.org"), Some(2222)),
            Some(("cred.example.org".to_string(), 2222))
        );
    }
}
