//! CATIA 晚绑定（IDispatch）辅助函数：属性读取/写入、方法调用、集合访问。

use pdm_automation::{Arg, Dispatch};

/// 获取正在运行的 CATIA 实例（GetActiveObject）。
pub fn active_catia() -> Result<Dispatch, String> {
    Dispatch::get_active("CATIA.Application").map_err(|e| e.to_string())
}

/// 属性/方法通用读取（同时尝试 PROPERTYGET 与 METHOD）。
pub fn get(d: &Dispatch, name: &str) -> Result<Arg, String> {
    d.call_or_get(name, &[]).map_err(|e| format!("{name}: {e}"))
}

pub fn get_disp(d: &Dispatch, name: &str) -> Result<Dispatch, String> {
    match get(d, name)? {
        Arg::Dispatch(x) => Ok(x),
        other => Err(format!("{name} 不是 COM 对象（{}）", other.string())),
    }
}

/// 读取属性并取对象；失败返回 None（用于判断文档类型等）。
pub fn get_opt(d: &Dispatch, name: &str) -> Option<Dispatch> {
    match get(d, name) {
        Ok(Arg::Dispatch(x)) => Some(x),
        _ => None,
    }
}

pub fn get_int(d: &Dispatch, name: &str) -> Result<i32, String> {
    match get(d, name)? {
        Arg::Int(i) => Ok(i),
        Arg::Bool(b) => Ok(if b { -1 } else { 0 }),
        other => Err(format!("{name} 不是整数（{}）", other.string())),
    }
}

pub fn get_str(d: &Dispatch, name: &str) -> Result<String, String> {
    Ok(get(d, name)?.string())
}

pub fn put(d: &Dispatch, name: &str, value: Arg) -> Result<(), String> {
    d.put(name, value).map_err(|e| format!("设置 {name} 失败：{e}"))
}

pub fn call(d: &Dispatch, name: &str, args: &[Arg]) -> Result<Arg, String> {
    d.call(name, args).map_err(|e| format!("{name}: {e}"))
}

pub fn call_unit(d: &Dispatch, name: &str, args: &[Arg]) -> Result<(), String> {
    call(d, name, args).map(|_| ())
}

/// 集合 `Item(index)`（方法或属性形式）。
pub fn item(coll: &Dispatch, index: i32) -> Result<Dispatch, String> {
    match coll.call_or_get("Item", &[Arg::Int(index)]).map_err(|e| format!("Item({index}): {e}"))? {
        Arg::Dispatch(d) => Ok(d),
        other => Err(format!("Item({index}) 不是对象（{}）", other.string())),
    }
}

pub fn item_by_name(coll: &Dispatch, name: &str) -> Result<Dispatch, String> {
    match coll
        .call_or_get("Item", &[Arg::Str(name.to_string())])
        .map_err(|e| format!("Item({name}): {e}"))?
    {
        Arg::Dispatch(d) => Ok(d),
        other => Err(format!("Item({name}) 不是对象（{}）", other.string())),
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum DocKind {
    Part,
    Product,
    Other,
}

/// 仅在开启 `PDM_TRACE` 时记录 CATIA 当前活动文档，便于排查“活动窗口/文档被切换”。
pub fn trace_active_doc(tag: &str) {
    if std::env::var_os("PDM_TRACE").is_none() {
        return;
    }
    if let Ok(catia) = active_catia() {
        if let Ok(doc) = get_disp(&catia, "ActiveDocument") {
            let name = get_str(&doc, "Name").unwrap_or_default();
            pdm_automation::trace(&format!("{tag}: active doc={name}"));
        }
    }
}

/// 进入/退出函数时各记录一次活动文档名（Drop 时记录退出，保证提前返回也能留下记录）。
pub struct ActiveDocTrace {
    tag: &'static str,
}

impl ActiveDocTrace {
    pub fn new(tag: &'static str) -> Self {
        trace_active_doc(&format!("{tag} enter"));
        Self { tag }
    }
}

impl Drop for ActiveDocTrace {
    fn drop(&mut self) {
        trace_active_doc(&format!("{} exit", self.tag));
    }
}

/// 判断活动文档类型：PartDocument 拥有 Part 属性；ProductDocument 拥有 Product 属性且没有 Part。
pub fn doc_kind(doc: &Dispatch) -> DocKind {
    if get_opt(doc, "Part").is_some() {
        DocKind::Part
    } else if get_opt(doc, "Product").is_some() {
        DocKind::Product
    } else {
        DocKind::Other
    }
}

/// 设置参数对象字符串值：优先写 ValueAsString 属性，失败时退回 ValuateFromString 方法。
pub fn set_param_string(param: &Dispatch, val: &str) -> Result<(), String> {
    match param.put("ValueAsString", Arg::Str(val.to_string())) {
        Ok(()) => Ok(()),
        Err(e) => param
            .call("ValuateFromString", &[Arg::Str(val.to_string())])
            .map(|_| ())
            .map_err(|_| e),
    }
}
