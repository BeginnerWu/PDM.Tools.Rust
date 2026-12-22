//! COM 自动化公共库：
//! - 客户端：基于 `IDispatch` 晚绑定调用 COM 对象方法/属性（CATIA、外部 COM 组件等）；
//! - 服务端辅助：读写原始 `VARIANT`、填充 `EXCEPINFO`，供 `pdm-com` 实现自研 COM 组件。

use std::ffi::c_void;
use windows::core::{BSTR, GUID, Interface, PCWSTR, VARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IDispatch, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO,
};
use windows::Win32::System::Ole::{
    GetActiveObject, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayPutElement, DISPID_PROPERTYPUT,
};
use windows::Win32::System::Variant::{VT_ARRAY, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_EMPTY, VT_I4, VT_NULL};

pub const DISP_E_EXCEPTION: i32 = 0x80020009u32 as i32;
pub const DISP_E_MEMBERNOTFOUND: i32 = 0x80020003u32 as i32;
pub const DISP_E_UNKNOWNNAME: i32 = 0x80020006u32 as i32;
const LOCALE_USER_DEFAULT: u32 = 0x0400;

/// 与 Win32 `VARIANT`（x64 下 24 字节）二进制布局一致的原始表示。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VariantRaw {
    pub vt: u16,
    pub r1: u16,
    pub r2: u16,
    pub r3: u16,
    pub data: [u64; 2],
}

impl VariantRaw {
    pub const fn empty() -> Self {
        Self { vt: 0, r1: 0, r2: 0, r3: 0, data: [0, 0] }
    }
    pub fn ptr_at(&self) -> *const u16 {
        self.data[0] as usize as *const u16
    }
    pub fn set_ptr(&mut self, p: *const c_void) {
        self.data[0] = p as usize as u64;
    }
    pub fn set_i32(&mut self, v: i32) {
        self.data[0] = (v as u32) as u64;
    }
    pub fn as_i32(&self) -> i32 {
        self.data[0] as u32 as i32
    }
}

/// 参数值（客户端调用与服务端返回值共用）。
#[derive(Debug, Clone)]
pub enum Arg {
    Empty,
    Null,
    Int(i32),
    Bool(bool),
    Str(String),
    StrArray(Vec<String>),
    Dispatch(Dispatch),
    Unknown(String),
}

impl Arg {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Arg::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn string(&self) -> String {
        match self {
            Arg::Str(s) => s.clone(),
            Arg::Int(i) => i.to_string(),
            Arg::Bool(b) => b.to_string(),
            Arg::Empty | Arg::Null => String::new(),
            Arg::Unknown(s) => s.clone(),
            Arg::StrArray(v) => v.join(","),
            Arg::Dispatch(_) => "[IDispatch]".to_string(),
        }
    }
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Arg::Int(i) => Some(*i),
            Arg::Bool(b) => Some(if *b { -1 } else { 0 }),
            _ => None,
        }
    }
    pub fn is_null_or_empty(&self) -> bool {
        match self {
            Arg::Empty | Arg::Null => true,
            Arg::Str(s) => s.is_empty(),
            _ => false,
        }
    }
}

/// 初始化当前线程为 STA（已初始化时忽略返回值）。
pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

#[derive(Clone)]
pub struct Dispatch {
    inner: IDispatch,
}

impl std::fmt::Debug for Dispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Dispatch({:p})", self.as_raw())
    }
}

impl Dispatch {
    /// 通过 ProgID 创建新实例（等价于 C# `Activator.CreateInstance(Type.GetTypeFromProgID(progId))`）。
    pub fn create(progid: &str) -> Result<Self, String> {
        com_init();
        unsafe {
            let wide: Vec<u16> = progid.encode_utf16().chain(std::iter::once(0)).collect();
            let clsid = windows::Win32::System::Com::CLSIDFromProgID(PCWSTR(wide.as_ptr()))
                .map_err(|_| format!("未注册 COM 组件：{progid}"))?;
            let disp: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER)
                .map_err(|e| format!("无法创建 COM 实例 {progid}：{e}"))?;
            Ok(Self { inner: disp })
        }
    }

    /// 获取已运行实例（等价于 `GetActiveObject`），失败时返回错误。
    pub fn get_active(progid: &str) -> Result<Self, String> {
        com_init();
        unsafe {
            let wide: Vec<u16> = progid.encode_utf16().chain(std::iter::once(0)).collect();
            let clsid = windows::Win32::System::Com::CLSIDFromProgID(PCWSTR(wide.as_ptr()))
                .map_err(|_| format!("未注册 COM 组件：{progid}"))?;
            let mut unk = None;
            GetActiveObject(&clsid, None, &mut unk).map_err(|e| format!("{e}"))?;
            let unk = unk.ok_or_else(|| "未找到正在运行的 COM 实例".to_string())?;
            let disp: IDispatch = unk.cast().map_err(|e| format!("{e}"))?;
            Ok(Self { inner: disp })
        }
    }

    /// 获取已运行实例，失败时启动新实例。
    pub fn get_active_or_create(progid: &str) -> Result<Self, String> {
        match Self::get_active(progid) {
            Ok(d) => Ok(d),
            Err(_) => Self::create(progid),
        }
    }

    pub fn from_raw_dispatch(ptr: *mut c_void) -> Result<Self, String> {
        if ptr.is_null() {
            return Err("空的 IDispatch 指针".to_string());
        }
        Ok(Self { inner: unsafe { IDispatch::from_raw(ptr) } })
    }

    pub fn as_raw(&self) -> *mut c_void {
        self.inner.as_raw()
    }

    fn dispid(&self, name: &str) -> Result<i32, String> {
        unsafe {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let names = [PCWSTR(wide.as_ptr())];
            let mut id = -1i32;
            self.inner
                .GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, LOCALE_USER_DEFAULT, &mut id)
                .map_err(|_| format!("COM 对象不支持成员 {name}"))?;
            Ok(id)
        }
    }

    /// 调用方法（DISPATCH_METHOD）。
    pub fn call(&self, name: &str, args: &[Arg]) -> Result<Arg, String> {
        self.invoke(name, args, DISPATCH_METHOD, None)
    }

    /// 读取属性（DISPATCH_PROPERTYGET），可带索引参数。
    pub fn get(&self, name: &str, args: &[Arg]) -> Result<Arg, String> {
        self.invoke(name, args, DISPATCH_PROPERTYGET, None)
    }

    /// 写入无参属性（DISPATCH_PROPERTYPUT）。
    pub fn put(&self, name: &str, value: Arg) -> Result<(), String> {
        self.invoke(name, &[], DISPATCH_PROPERTYPUT, Some(value)).map(|_| ())
    }

    /// 调用可能以属性或方法形式暴露的成员：先按方法调用，失败再按属性读取。
    pub fn call_or_get(&self, name: &str, args: &[Arg]) -> Result<Arg, String> {
        match self.invoke(name, args, DISPATCH_METHOD | DISPATCH_PROPERTYGET, None) {
            Ok(v) => Ok(v),
            Err(e) => Err(e),
        }
    }

    fn invoke(&self, name: &str, args: &[Arg], base_flags: DISPATCH_FLAGS, put_value: Option<Arg>) -> Result<Arg, String> {
        let dispid = self.dispid(name)?;
        unsafe {
            let mut raw_args: Vec<VariantRaw> = Vec::with_capacity(args.len() + 1);
            let mut cleanup_bstr: Vec<*const u16> = Vec::new();
            let mut cleanup_sa: Vec<*mut windows::Win32::System::Com::SAFEARRAY> = Vec::new();
            let mut dispatch_guards: Vec<IDispatch> = Vec::new();

            // 写属性时值参数位于 rgvarg[0]，其余参数排在其后（整体仍按逆序传入）
            let mut ordered: Vec<&Arg> = Vec::new();
            let owned_value;
            if let Some(v) = put_value.as_ref() {
                owned_value = v;
                ordered.push(owned_value);
            }
            for a in args {
                ordered.push(a);
            }

            for a in ordered {
                let mut raw = VariantRaw::empty();
                match a {
                    Arg::Empty => raw.vt = VT_EMPTY.0,
                    Arg::Null => raw.vt = VT_NULL.0,
                    Arg::Int(i) => {
                        raw.vt = VT_I4.0;
                        raw.set_i32(*i);
                    }
                    Arg::Bool(b) => {
                        raw.vt = VT_BOOL.0;
                        raw.data[0] = if *b { 0xFFFF } else { 0 };
                    }
                    Arg::Str(s) => {
                        raw.vt = VT_BSTR.0;
                        let ptr = BSTR::from(s.as_str()).into_raw();
                        raw.set_ptr(ptr as *const c_void);
                        cleanup_bstr.push(ptr);
                    }
                    Arg::StrArray(items) => {
                        raw.vt = (VT_ARRAY.0 | VT_BSTR.0) as u16;
                        let sa = SafeArrayCreateVector(VT_BSTR, 0, items.len() as u32);
                        if sa.is_null() {
                            return Err("创建 SAFEARRAY 失败".to_string());
                        }
                        cleanup_sa.push(sa);
                        for (i, s) in items.iter().enumerate() {
                            let idx = i as i32;
                            // 故意泄漏原 BSTR：SafeArrayPutElement 会复制字符串，避免不同实现下重复释放
                            let ptr = BSTR::from(s.as_str()).into_raw();
                            SafeArrayPutElement(sa, &idx, ptr as *const c_void)
                                .map_err(|e| format!("填充 SAFEARRAY 失败：{e}"))?;
                        }
                        raw.set_ptr(sa as *const c_void);
                    }
                    Arg::Dispatch(d) => {
                        raw.vt = VT_DISPATCH.0;
                        raw.set_ptr(d.as_raw());
                        dispatch_guards.push(d.inner.clone());
                    }
                    Arg::Unknown(_) => raw.vt = VT_EMPTY.0,
                }
                raw_args.push(raw);
            }
            raw_args.reverse();

            let mut params = DISPPARAMS {
                rgvarg: raw_args.as_mut_ptr() as *mut VARIANT,
                rgdispidNamedArgs: std::ptr::null_mut(),
                cArgs: raw_args.len() as u32,
                cNamedArgs: 0,
            };
            let mut named_id = DISPID_PROPERTYPUT;
            let flags = if put_value.is_some() {
                params.rgdispidNamedArgs = &mut named_id;
                params.cNamedArgs = 1;
                DISPATCH_PROPERTYPUT
            } else {
                base_flags
            };

            let mut result = VARIANT::new();
            let mut exc: EXCEPINFO = std::mem::zeroed();
            let mut arg_err: u32 = 0;
            let call_result = self.inner.Invoke(
                dispid,
                &GUID::zeroed(),
                LOCALE_USER_DEFAULT,
                flags,
                &params,
                Some(&mut result),
                Some(&mut exc),
                Some(&mut arg_err),
            );

            // 释放参数
            for p in cleanup_bstr {
                drop(BSTR::from_raw(p));
            }
            for sa in cleanup_sa {
                let _ = SafeArrayDestroy(sa);
            }
            drop(dispatch_guards);

            let outcome = match call_result {
                Ok(()) => Ok(read_variant(&result)),
                Err(e) => Err(describe_invoke_error(&e, &mut exc)),
            };
            // 释放 EXCEPINFO 中未被 describe 消费的字符串
            free_excepinfo(&mut exc);
            drop(result);
            outcome
        }
    }
}

unsafe fn describe_invoke_error(err: &windows::core::Error, exc: &mut EXCEPINFO) -> String {
    let hr = err.code().0;
    if hr == DISP_E_EXCEPTION {
        let desc = take_bstr_field(&mut exc.bstrDescription);
        if !desc.is_empty() {
            return desc;
        }
        let src = take_bstr_field(&mut exc.bstrSource);
        if !src.is_empty() {
            return src;
        }
    }
    if hr == DISP_E_MEMBERNOTFOUND {
        return "COM 对象不支持所调用的成员".to_string();
    }
    format!("COM 调用失败 (0x{:08X})：{}", hr as u32, err.message())
}

unsafe fn take_bstr_field(field: &mut windows::core::BSTR) -> String {
    // EXCEPINFO 内字段为 ManuallyDrop<BSTR>，内存布局与 BSTR 相同
    let raw_ptr = field as *mut windows::core::BSTR as *mut *const u16;
    let raw = *raw_ptr;
    if raw.is_null() {
        return String::new();
    }
    *raw_ptr = std::ptr::null();
    let b = BSTR::from_raw(raw);
    let s = String::from_utf16_lossy(b.as_wide());
    drop(b);
    s
}

unsafe fn free_excepinfo(exc: &mut EXCEPINFO) {
    let _ = take_bstr_field(&mut exc.bstrSource);
    let _ = take_bstr_field(&mut exc.bstrDescription);
    let _ = take_bstr_field(&mut exc.bstrHelpFile);
}

/// 读取 `VARIANT` 为 `Arg`（不消费原 VARIANT）。
pub unsafe fn read_variant(v: &VARIANT) -> Arg {
    let raw = &*(v as *const VARIANT as *const VariantRaw);
    variant_to_arg(raw)
}

pub unsafe fn variant_to_arg(raw: &VariantRaw) -> Arg {
    let vt = raw.vt & !0x4000; // 去掉 VT_BYREF（若出现则按指针处理）
    match vt {
        0 => Arg::Empty,
        1 => Arg::Null,
        2 | 3 | 22 | 23 => Arg::Int(raw.as_i32()),
        11 => Arg::Bool((raw.data[0] as u16) != 0),
        8 => {
            let ptr = raw.ptr_at();
            Arg::Str(bstr_to_string(ptr))
        }
        9 | 13 => {
            let ptr = raw.data[0] as usize as *mut c_void;
            if ptr.is_null() {
                return Arg::Null;
            }
            unsafe {
                // 该 VARIANT 由调用方持有，之后会被 VariantClear（或由服务端调用方释放），
                // 因此这里先用 AddRef 保留独立引用，避免返回的对象被立即释放成野指针。
                let borrowed = windows::core::IUnknown::from_raw(ptr);
                let owned = borrowed.clone(); // AddRef
                std::mem::forget(borrowed); // 借用指针不负责释放原引用
                match owned.cast::<IDispatch>() {
                    Ok(inner) => Arg::Dispatch(Dispatch { inner }),
                    Err(_) => Arg::Null,
                }
            }
        }
        5 => Arg::Unknown(format!("{}", f64::from_bits(raw.data[0]))),
        _ if (raw.vt & VT_ARRAY.0 as u16) != 0 && (raw.vt & 0xFF) == VT_BSTR.0 as u16 => {
            let sa = raw.data[0] as usize as *const windows::Win32::System::Com::SAFEARRAY;
            match safe_array_strings(sa) {
                Ok(v) => Arg::StrArray(v),
                Err(e) => Arg::Unknown(e),
            }
        }
        other => Arg::Unknown(format!("<VARIANT vt=0x{other:04X}>")),
    }
}

/// 读取 BSTR 指针内容（不释放指针）。
pub unsafe fn bstr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let byte_len = *((ptr as *const u32).offset(-1)) as usize;
    let len = byte_len / 2;
    let slice = std::slice::from_raw_parts(ptr, len);
    String::from_utf16_lossy(slice)
}

pub unsafe fn safe_array_strings(sa: *const windows::Win32::System::Com::SAFEARRAY) -> Result<Vec<String>, String> {
    if sa.is_null() {
        return Ok(Vec::new());
    }
    let lb = SafeArrayGetLBound(sa, 1).map_err(|e| format!("读取数组下界失败：{e}"))?;
    let ub = SafeArrayGetUBound(sa, 1).map_err(|e| format!("读取数组上界失败：{e}"))?;
    let mut out = Vec::new();
    for idx in lb..=ub {
        let mut ptr: *const u16 = std::ptr::null();
        SafeArrayGetElement(sa, &idx, &mut ptr as *mut _ as *mut c_void)
            .map_err(|e| format!("读取数组元素失败：{e}"))?;
        let s = bstr_to_string(ptr);
        if !ptr.is_null() {
            drop(BSTR::from_raw(ptr));
        }
        out.push(s);
    }
    Ok(out)
}

/// 从调用方传入的 `VARIANT*` 读取 `Arg`（用于 COM 服务端 `Invoke` 参数解析）。
pub unsafe fn arg_from_variant_ptr(ptr: *const c_void) -> Arg {
    if ptr.is_null() {
        return Arg::Empty;
    }
    let raw = &*(ptr as *const VariantRaw);
    variant_to_arg(raw)
}

/// 向调用方 `VARIANT*` 写入返回值。
pub unsafe fn write_result(out: *mut c_void, value: &Arg) -> Result<(), String> {
    if out.is_null() {
        return Ok(());
    }
    let dst = &mut *(out as *mut VariantRaw);
    *dst = VariantRaw::empty();
    match value {
        Arg::Empty => {}
        Arg::Null => dst.vt = VT_NULL.0,
        Arg::Int(i) => {
            dst.vt = VT_I4.0;
            dst.set_i32(*i);
        }
        Arg::Bool(b) => {
            dst.vt = VT_BOOL.0;
            dst.data[0] = if *b { 0xFFFF } else { 0 };
        }
        Arg::Str(s) => {
            dst.vt = VT_BSTR.0;
            dst.set_ptr(BSTR::from(s.as_str()).into_raw() as *const c_void);
        }
        Arg::Unknown(s) => {
            dst.vt = VT_BSTR.0;
            dst.set_ptr(BSTR::from(s.as_str()).into_raw() as *const c_void);
        }
        Arg::StrArray(_) | Arg::Dispatch(_) => {}
    }
    Ok(())
}

/// 填充 `EXCEPINFO`（source/description 由 COM 运行时负责释放）。
pub unsafe fn fill_excepinfo(exc_ptr: *mut c_void, source: &str, description: &str) {
    if exc_ptr.is_null() {
        return;
    }
    let exc = &mut *(exc_ptr as *mut EXCEPINFO);
    *exc = std::mem::zeroed();
    exc.wCode = 0;
    exc.scode = DISP_E_EXCEPTION;
    exc.bstrSource = std::mem::ManuallyDrop::new(BSTR::from(source));
    exc.bstrDescription = std::mem::ManuallyDrop::new(BSTR::from(description));
    exc.bstrHelpFile = std::mem::ManuallyDrop::new(BSTR::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_raw_layout_matches_win32() {
        assert_eq!(std::mem::size_of::<VariantRaw>(), std::mem::size_of::<VARIANT>());
    }

    #[test]
    fn int_and_string_variant_roundtrip() {
        unsafe {
            let mut raw = VariantRaw::empty();
            raw.vt = VT_I4.0;
            raw.set_i32(42);
            assert_eq!(raw.as_i32(), 42);

            let mut raw = VariantRaw::empty();
            raw.vt = VT_BSTR.0;
            let ptr = BSTR::from("测试").into_raw();
            raw.set_ptr(ptr as *const c_void);
            assert_eq!(bstr_to_string(ptr), "测试");
            drop(BSTR::from_raw(ptr));
        }
    }
}

/// 诊断跟踪：仅当环境变量 `PDM_TRACE` 存在时写入 `%LOCALAPPDATA%\PDM tools\trace.log`。
pub fn trace(msg: &str) {
    if std::env::var_os("PDM_TRACE").is_none() {
        return;
    }
    use std::io::Write;
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("PDM tools");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("trace.log"))
    {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let tid = std::thread::current().id();
        let _ = writeln!(f, "[{ms}] [{tid:?}] {msg}");
        let _ = f.flush();
    }
}
