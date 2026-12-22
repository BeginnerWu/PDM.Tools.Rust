//! pdm-com：CATIA / Excel 自动化 COM 组件（共 7 个类，替代原 C# COM DLL）。
//!
//! 导出 `DllGetClassObject` / `DllCanUnloadNow` / `DllRegisterServer` / `DllUnregisterServer`，
//! 注册到 `HKCU\Software\Classes`（无需管理员权限）。

mod catia;
mod catia_ops;
mod com;
mod excel_ops;
mod xlsx;

use pdm_automation::Arg;
use windows::core::GUID;

pub struct ClassInfo {
    pub progid: &'static str,
    pub clsid: GUID,
    pub name: &'static str,
}

pub static CLASSES: [ClassInfo; 7] = [
    ClassInfo {
        progid: "CatiaInterop.CatiaPartToProduct",
        clsid: GUID::from_values(
            0x76DEBDFC,
            0x7EAE,
            0x4A80,
            [0x96, 0xAC, 0x46, 0x8E, 0x66, 0xD4, 0xBA, 0xC9],
        ),
        name: "CatiaPartToProduct",
    },
    ClassInfo {
        progid: "CatiaInterop.CatiaInitProperties",
        clsid: GUID::from_values(
            0x643F842C,
            0x0288,
            0x47BA,
            [0xAF, 0xB6, 0xFD, 0x89, 0x21, 0x85, 0xCA, 0xBF],
        ),
        name: "CatiaInitProperties",
    },
    ClassInfo {
        progid: "CatiaInterop.CatiaAddProperties",
        clsid: GUID::from_values(
            0x2BA9C4B2,
            0xE3E9,
            0x404A,
            [0x80, 0xF2, 0xA0, 0xC8, 0x37, 0x91, 0x4F, 0xEE],
        ),
        name: "CatiaAddProperties",
    },
    ClassInfo {
        progid: "CatiaExportToExcel.CatiaExportProperties",
        clsid: GUID::from_values(
            0x03E2AA6E,
            0xFB27,
            0x470A,
            [0x9F, 0xF2, 0x64, 0xBE, 0x5C, 0xE3, 0x10, 0x61],
        ),
        name: "CatiaExportProperties",
    },
    ClassInfo {
        progid: "ExcelImportToCatia.CatiaImportProperties",
        clsid: GUID::from_values(
            0x1169678A,
            0x1E56,
            0x49C9,
            [0x87, 0x1E, 0xC9, 0xBA, 0x9D, 0x6D, 0xD9, 0xA5],
        ),
        name: "CatiaImportProperties",
    },
    ClassInfo {
        progid: "ExcelComplianceChecker.OutputComplianceChecker",
        clsid: GUID::from_values(
            0x87ADB8BC,
            0x4897,
            0x48A7,
            [0x9D, 0x69, 0xA0, 0xBE, 0x07, 0xCE, 0x73, 0x8D],
        ),
        name: "OutputComplianceChecker",
    },
    ClassInfo {
        progid: "ExcelApplicationGenerator.ApplicationGenerator",
        clsid: GUID::from_values(
            0xB861CEA5,
            0x26C3,
            0x4236,
            [0xBF, 0x02, 0x32, 0x62, 0xA2, 0xFC, 0xF5, 0x42],
        ),
        name: "ApplicationGenerator",
    },
];

pub(crate) enum InvokeErr {
    MemberNotFound,
    Exception(String),
}

const MSG_INVALID_PROP_ARRAY: &str = "属性名参数无效，不能为空。";

fn arg_str(arg: Option<&Arg>) -> String {
    match arg {
        Some(Arg::Str(s)) => s.clone(),
        Some(Arg::Empty) | Some(Arg::Null) | Some(Arg::Unknown(_)) | None => String::new(),
        Some(Arg::StrArray(items)) => items.join(","),
        Some(other) => other.string(),
    }
}

fn arg_str_array(arg: Option<&Arg>) -> Result<Vec<String>, String> {
    match arg {
        Some(Arg::StrArray(items)) => Ok(items.clone()),
        Some(Arg::Str(s)) => Ok(vec![s.clone()]),
        Some(Arg::Empty) | Some(Arg::Null) | Some(Arg::Unknown(_)) | None => {
            Err(MSG_INVALID_PROP_ARRAY.to_string())
        }
        Some(_) => Err(MSG_INVALID_PROP_ARRAY.to_string()),
    }
}

/// 按类序号与 dispid 分派 COM 方法调用。
pub(crate) fn invoke(class_idx: usize, dispid: i32, args: &[Arg]) -> Result<Arg, InvokeErr> {
    let fail = |e: String| InvokeErr::Exception(e);
    match (class_idx, dispid) {
        (0, 1) => catia_ops::part_to_product().map(|_| Arg::Empty).map_err(fail),
        (1, 1) => catia_ops::init_properties().map(|_| Arg::Empty).map_err(fail),
        (2, 1) => {
            let props = arg_str_array(args.first()).map_err(fail)?;
            if props.is_empty() {
                return Err(fail(MSG_INVALID_PROP_ARRAY.to_string()));
            }
            catia_ops::add_properties(&props).map(|_| Arg::Empty).map_err(fail)
        }
        (3, 1) => {
            let path = arg_str(args.first());
            let props = arg_str_array(args.get(1)).map_err(fail)?;
            excel_ops::export_properties(&path, &props).map(|_| Arg::Empty).map_err(fail)
        }
        (4, 1) => {
            let path = arg_str(args.first());
            excel_ops::import_properties(&path).map(|_| Arg::Empty).map_err(fail)
        }
        (5, 1) => {
            let path = arg_str(args.first());
            excel_ops::check_output_compliance_formatted(&path)
                .map(Arg::Str)
                .map_err(fail)
        }
        (5, 2) => {
            let path = arg_str(args.first());
            excel_ops::check_output_compliance(&path).map(Arg::Str).map_err(fail)
        }
        (6, 1) => {
            let path = arg_str(args.first());
            excel_ops::generate_application(&path).map(Arg::Str).map_err(fail)
        }
        _ => Err(InvokeErr::MemberNotFound),
    }
}
