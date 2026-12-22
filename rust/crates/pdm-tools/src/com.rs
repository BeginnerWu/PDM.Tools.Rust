//! 通过 ProgID 晚绑定调用 CATIA / Excel 相关 COM 组件（与原版 CreateComObject 语义一致）。

use pdm_automation::{Arg, Dispatch};
use pdm_win::{message_box, Buttons, Icon};

#[derive(Debug, Clone)]
pub enum ErrKind {
    /// ProgID 未注册（Type.GetTypeFromProgID 返回 null）。
    NotRegistered,
    /// 实例化时抛出异常。
    CreateException(String),
    /// 方法调用失败或返回错误。
    Call(String),
}

#[derive(Debug, Clone)]
pub struct ComErr {
    pub progid: String,
    pub kind: ErrKind,
}

/// 模拟原版 CreateComObject：先创建实例（失败提示与 C# 相同的第一条消息框）。
pub fn create(progid: &str) -> Result<Dispatch, ComErr> {
    Dispatch::create(progid).map_err(|e| {
        let kind = if e.starts_with("未注册") {
            ErrKind::NotRegistered
        } else if let Some(rest) = e.strip_prefix(&format!("无法创建 COM 实例 {progid}：")) {
            ErrKind::CreateException(rest.to_string())
        } else if e.starts_with("无法创建 COM 实例") {
            ErrKind::CreateException(e.clone())
        } else {
            ErrKind::Call(e.clone())
        };
        ComErr { progid: progid.to_string(), kind }
    })
}

impl ComErr {
    /// 原版 CreateComObject 内部弹出的提示框（随后调用方还会再弹一条）。
    pub fn first_box(&self) {
        match &self.kind {
            ErrKind::NotRegistered => {
                message_box(None, &format!("未注册 {} COM 组件！", self.progid), "", Buttons::Ok, Icon::None, false);
            }
            ErrKind::CreateException(msg) => {
                message_box(
                    None,
                    &format!("创建 {} COM对象时发生异常: {}", self.progid, msg),
                    "",
                    Buttons::Ok,
                    Icon::None,
                    false,
                );
            }
            ErrKind::Call(_) => {}
        }
    }

    /// 调用方拿到的异常文本（未注册/创建异常时统一为组件未注册）。
    pub fn caller_message(&self, not_registered_text: &str) -> String {
        match &self.kind {
            ErrKind::Call(m) => m.clone(),
            _ => not_registered_text.to_string(),
        }
    }
}

fn call(d: &Dispatch, progid: &str, name: &str, args: &[Arg]) -> Result<Arg, ComErr> {
    d.call(name, args).map_err(|e| ComErr { progid: progid.to_string(), kind: ErrKind::Call(e) })
}

fn get(d: &Dispatch, progid: &str, name: &str, args: &[Arg]) -> Result<Arg, ComErr> {
    d.get(name, args).map_err(|e| ComErr { progid: progid.to_string(), kind: ErrKind::Call(e) })
}

fn put(d: &Dispatch, progid: &str, name: &str, value: Arg) -> Result<(), ComErr> {
    d.put(name, value).map_err(|e| ComErr { progid: progid.to_string(), kind: ErrKind::Call(e) })
}

pub fn arg_string(a: &Arg) -> String {
    match a {
        Arg::Str(s) => s.clone(),
        Arg::Null | Arg::Empty => String::new(),
        other => other.string(),
    }
}

fn args_to_vec(attrs: &[String]) -> Vec<String> {
    attrs.to_vec()
}

// ============================ CATIA 交互（3 个组件） ============================

pub fn part_to_product() -> Result<Option<String>, ComErr> {
    const P: &str = "CatiaInterop.CatiaPartToProduct";
    pdm_automation::trace("pdm-tools part_to_product: create");
    let d = create(P)?;
    pdm_automation::trace("pdm-tools part_to_product: call");
    call(&d, P, "PartToProduct", &[])?;
    pdm_automation::trace("pdm-tools part_to_product: call returned");
    Ok(None)
}

pub fn init_properties() -> Result<Option<String>, ComErr> {
    const P: &str = "CatiaInterop.CatiaInitProperties";
    let d = create(P)?;
    call(&d, P, "InitProperties", &[])?;
    Ok(None)
}

pub fn add_properties(attrs: &[String]) -> Result<Option<String>, ComErr> {
    const P: &str = "CatiaInterop.CatiaAddProperties";
    let d = create(P)?;
    call(&d, P, "AddProperties", &[Arg::StrArray(args_to_vec(attrs))])?;
    Ok(None)
}

// ============================ Excel 读写（4 个组件） ============================

pub fn export_properties(path: &str, attrs: &[String]) -> Result<Option<String>, ComErr> {
    const P: &str = "CatiaExportToExcel.CatiaExportProperties";
    let d = create(P)?;
    call(&d, P, "ExportPropertiesToExcel", &[Arg::Str(path.to_string()), Arg::StrArray(args_to_vec(attrs))])?;
    Ok(None)
}

pub fn import_properties(path: &str) -> Result<Option<String>, ComErr> {
    const P: &str = "ExcelImportToCatia.CatiaImportProperties";
    let d = create(P)?;
    call(&d, P, "ImportPropertiesFromExcel", &[Arg::Str(path.to_string())])?;
    Ok(None)
}

pub fn check_compliance(folder: &str) -> Result<Option<String>, ComErr> {
    const P: &str = "ExcelComplianceChecker.OutputComplianceChecker";
    let d = create(P)?;
    let r = call(&d, P, "CheckOutputComplianceFormatted", &[Arg::Str(folder.to_string())])?;
    Ok(Some(arg_string(&r)))
}

pub fn generate_application(base_path: &str) -> Result<Option<String>, ComErr> {
    const P: &str = "ExcelApplicationGenerator.ApplicationGenerator";
    let d = create(P)?;
    call(&d, P, "GenerateApplication", &[Arg::Str(base_path.to_string())])?;
    Ok(None)
}

/// 更新属性类：导出备份 → 初始化(清空) → 添加属性（分步状态通过回调上报）。
pub fn update_properties(
    backup_path: &str,
    attrs: &[String],
    status: &dyn Fn(&str),
) -> Result<Option<String>, ComErr> {
    status("正在创建备份文件...");
    export_properties(backup_path, attrs)?;
    status("正在进行属性初始化...");
    init_properties()?;
    status("正在添加新属性名称...");
    add_properties(attrs)?;
    Ok(None)
}

// ============================ Excel 自动化（仅用于打开结果文件） ============================

pub enum ExcelErr {
    /// 未安装 Office / 未注册 Excel.Application
    NoType,
    /// 无法启动 Excel
    NoApp,
    /// 无法打开工作簿
    NoWorkbook,
}

pub struct ExcelOpened {
    pub app: Dispatch,
    pub wb: Dispatch,
    pub progid: &'static str,
}

impl ExcelOpened {
    /// 读取 Excel 主窗口句柄（失败返回 0）。
    pub fn hwnd(&self) -> isize {
        match get(&self.app, self.progid, "Hwnd", &[]) {
            Ok(Arg::Int(h)) => h as isize,
            _ => 0,
        }
    }

    pub fn close(self) {
        let _ = self.wb.call("Close", &[Arg::Bool(false)]);
        let _ = self.app.call("Quit", &[]);
    }
}

/// 启动 Excel（可见）并打开工作簿。
pub fn excel_open(path: &str) -> Result<ExcelOpened, ExcelErr> {
    const P: &str = "Excel.Application";
    let app = match create(P) {
        Ok(a) => a,
        Err(e) => {
            return Err(match e.kind {
                ErrKind::NotRegistered => ExcelErr::NoType,
                _ => ExcelErr::NoApp,
            })
        }
    };
    if put(&app, P, "Visible", Arg::Bool(true)).is_err() {
        let _ = app.call("Quit", &[]);
        return Err(ExcelErr::NoApp);
    }
    let wbs = match get(&app, P, "Workbooks", &[]) {
        Ok(Arg::Dispatch(d)) => d,
        Ok(_) => {
            let _ = app.call("Quit", &[]);
            return Err(ExcelErr::NoApp);
        }
        Err(_e) => {
            let _ = app.call("Quit", &[]);
            return Err(ExcelErr::NoApp);
        }
    };
    match wbs.call("Open", &[Arg::Str(path.to_string())]) {
        Ok(Arg::Dispatch(wb)) => {
            let _ = wb.call("Activate", &[]);
            Ok(ExcelOpened { app, wb, progid: P })
        }
        Ok(_) => {
            let _ = app.call("Quit", &[]);
            Err(ExcelErr::NoWorkbook)
        }
        Err(_e) => {
            let _ = app.call("Quit", &[]);
            Err(ExcelErr::NoWorkbook)
        }
    }
}

// ============================ 自动注册同目录 COM 组件 ============================

/// 若程序目录存在 `pdm_com.dll`，自动调用其 `DllRegisterServer`（写入 HKCU，
/// 无需管理员权限），使用户只需把 DLL 放在主程序旁边即可使用全部功能。
pub fn ensure_registered() {
    let dll = pdm_core::paths::exe_dir().join("pdm_com.dll");
    if !dll.is_file() {
        return;
    }
    let dll_w: Vec<u16> = dll
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let Ok(h) = windows::Win32::System::LibraryLoader::LoadLibraryW(windows::core::PCWSTR(dll_w.as_ptr())) else {
            return;
        };
        let proc = windows::Win32::System::LibraryLoader::GetProcAddress(h, windows::core::s!("DllRegisterServer"));
        if let Some(f) = proc {
            let f: unsafe extern "system" fn() -> i32 = std::mem::transmute(f);
            let _ = f();
        }
    }
}
