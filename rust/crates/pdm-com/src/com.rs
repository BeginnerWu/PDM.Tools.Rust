//! 手写 COM 服务端基础设施：
//! - 7 个 COM 类共用一套 IDispatch 实现（方法按成员名/序号分派）；
//! - IClassFactory / DllGetClassObject / DllCanUnloadNow；
//! - HKCU\Software\Classes 下注册/注销 ProgID 与 CLSID（无需管理员权限）。

use crate::{invoke, InvokeErr, CLASSES};
use pdm_automation::{arg_from_variant_ptr, fill_excepinfo, write_result, Arg};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::core::{GUID, PCWSTR};
use windows::Win32::System::Com::DISPPARAMS;
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Registry::{
    HKEY, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
const E_POINTER: i32 = 0x8000_4003u32 as i32;
const E_FAIL: i32 = 0x8000_4005u32 as i32;
const CLASS_E_NOAGGREGATION: i32 = 0x8004_0110u32 as i32;
const CLASS_E_CLASSNOTAVAILABLE: i32 = 0x8004_0111u32 as i32;
const DISP_E_MEMBERNOTFOUND: i32 = 0x8002_0003u32 as i32;
const DISP_E_UNKNOWNNAME: i32 = 0x8002_0006u32 as i32;
const DISP_E_EXCEPTION: i32 = 0x8002_0009u32 as i32;

const DISPATCH_METHOD: u16 = 1;
const DISPATCH_PROPERTYGET: u16 = 2;
const DISPATCH_PROPERTYPUT: u16 = 4;

const IID_IUNKNOWN: GUID = GUID::from_u128(0x0000_0000_0000_0000_C000_0000_0000_0046);
const IID_IDISPATCH: GUID = GUID::from_u128(0x0002_0400_0000_0000_C000_0000_0000_0046);
const IID_ICLASSFACTORY: GUID = GUID::from_u128(0x0000_0001_0000_0000_C000_0000_0000_0046);

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

fn guid_string(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

fn class_from_clsid(clsid: &GUID) -> Option<usize> {
    CLASSES.iter().position(|c| guid_eq(&c.clsid, clsid))
}

fn member_dispid(class_idx: usize, name: &str) -> Option<i32> {
    let members: &[&str] = match class_idx {
        0 => &["PartToProduct"],
        1 => &["InitProperties"],
        2 => &["AddProperties"],
        3 => &["ExportPropertiesToExcel"],
        4 => &["ImportPropertiesFromExcel"],
        5 => &["CheckOutputComplianceFormatted", "CheckOutputCompliance"],
        6 => &["GenerateApplication"],
        _ => &[],
    };
    members.iter().position(|m| m.eq_ignore_ascii_case(name)).map(|i| i as i32 + 1)
}

unsafe fn read_wide(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
        if len > 4096 {
            break;
        }
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

// ============================ IDispatch 对象 ============================

#[repr(C)]
struct IDispatchVtbl {
    query_interface: unsafe extern "system" fn(*mut ComObj, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut ComObj) -> u32,
    release: unsafe extern "system" fn(*mut ComObj) -> u32,
    get_type_info_count: unsafe extern "system" fn(*mut ComObj, *mut u32) -> i32,
    get_type_info: unsafe extern "system" fn(*mut ComObj, u32, u32, *mut *mut c_void) -> i32,
    get_ids_of_names: unsafe extern "system" fn(*mut ComObj, *const GUID, *const *const u16, u32, u32, *mut i32) -> i32,
    invoke: unsafe extern "system" fn(
        *mut ComObj,
        i32,
        *const GUID,
        u32,
        u16,
        *const DISPPARAMS,
        *mut c_void,
        *mut c_void,
        *mut u32,
    ) -> i32,
}

#[repr(C)]
struct ComObj {
    vtbl: *const IDispatchVtbl,
    refcount: AtomicU32,
    class_idx: usize,
}

static OBJ_VTBL: IDispatchVtbl = IDispatchVtbl {
    query_interface: obj_qi,
    add_ref: obj_add_ref,
    release: obj_release,
    get_type_info_count: obj_get_type_info_count,
    get_type_info: obj_get_type_info,
    get_ids_of_names: obj_get_ids_of_names,
    invoke: obj_invoke,
};

unsafe extern "system" fn obj_qi(this: *mut ComObj, riid: *const GUID, ppv: *mut *mut c_void) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if this.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let riid = &*riid;
    if guid_eq(riid, &IID_IUNKNOWN) || guid_eq(riid, &IID_IDISPATCH) {
        (*this).refcount.fetch_add(1, Ordering::SeqCst);
        *ppv = this as *mut c_void;
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn obj_add_ref(this: *mut ComObj) -> u32 {
    if this.is_null() {
        return 0;
    }
    (*this).refcount.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn obj_release(this: *mut ComObj) -> u32 {
    if this.is_null() {
        return 0;
    }
    let prev = (*this).refcount.fetch_sub(1, Ordering::SeqCst);
    if prev <= 1 {
        drop(Box::from_raw(this));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn obj_get_type_info_count(this: *mut ComObj, pctinfo: *mut u32) -> i32 {
    if pctinfo.is_null() || this.is_null() {
        return E_POINTER;
    }
    *pctinfo = 0;
    S_OK
}

unsafe extern "system" fn obj_get_type_info(_this: *mut ComObj, _itinfo: u32, _lcid: u32, _pptinfo: *mut *mut c_void) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn obj_get_ids_of_names(
    this: *mut ComObj,
    _riid: *const GUID,
    names: *const *const u16,
    count: u32,
    _lcid: u32,
    dispid: *mut i32,
) -> i32 {
    if this.is_null() || names.is_null() || dispid.is_null() || count == 0 {
        return E_POINTER;
    }
    let first = *names;
    if first.is_null() {
        *dispid = -1;
        return DISP_E_UNKNOWNNAME;
    }
    let name = read_wide(first);
    match member_dispid((*this).class_idx, &name) {
        Some(id) => {
            *dispid = id;
            S_OK
        }
        None => {
            *dispid = -1;
            DISP_E_UNKNOWNNAME
        }
    }
}

unsafe extern "system" fn obj_invoke(
    this: *mut ComObj,
    dispid: i32,
    _riid: *const GUID,
    _lcid: u32,
    flags: u16,
    params: *const DISPPARAMS,
    result: *mut c_void,
    excep: *mut c_void,
    _arg_err: *mut u32,
) -> i32 {
    if this.is_null() {
        return E_POINTER;
    }
    let class_idx = (*this).class_idx;
    pdm_automation::trace(&format!("com obj_invoke enter class={class_idx} dispid={dispid} flags=0x{flags:X}"));
    if (flags & (DISPATCH_METHOD | DISPATCH_PROPERTYGET)) == 0 || (flags & DISPATCH_PROPERTYPUT) != 0 {
        return DISP_E_MEMBERNOTFOUND;
    }

    // 解析参数：rgvarg 为逆序（最后一个参数位于 rgvarg[0]）
    let mut args: Vec<Arg> = Vec::new();
    if !params.is_null() {
        let p = &*params;
        let n = p.cArgs as usize;
        if n > 0 && n <= 64 && !p.rgvarg.is_null() {
            for i in 0..n {
                let vp = p.rgvarg.add(n - 1 - i) as *const c_void;
                args.push(arg_from_variant_ptr(vp));
            }
        }
    }

    let out = match invoke(class_idx, dispid, &args) {
        Ok(value) => {
            if !result.is_null() {
                let _ = write_result(result, &value);
            }
            S_OK
        }
        Err(InvokeErr::MemberNotFound) => DISP_E_MEMBERNOTFOUND,
        Err(InvokeErr::Exception(msg)) => {
            fill_excepinfo(excep, CLASSES[class_idx].progid, &msg);
            DISP_E_EXCEPTION
        }
    };
    pdm_automation::trace(&format!("com obj_invoke leave class={class_idx} dispid={dispid} hr=0x{:08X}", out as u32));
    out
}

// ============================ IClassFactory ============================

#[repr(C)]
struct IClassFactoryVtbl {
    query_interface: unsafe extern "system" fn(*mut Factory, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut Factory) -> u32,
    release: unsafe extern "system" fn(*mut Factory) -> u32,
    create_instance: unsafe extern "system" fn(*mut Factory, *mut c_void, *const GUID, *mut *mut c_void) -> i32,
    lock_server: unsafe extern "system" fn(*mut Factory, i32) -> i32,
}

#[repr(C)]
struct Factory {
    vtbl: *const IClassFactoryVtbl,
    refcount: AtomicU32,
    class_idx: usize,
}

static FACTORY_VTBL: IClassFactoryVtbl = IClassFactoryVtbl {
    query_interface: factory_qi,
    add_ref: factory_add_ref,
    release: factory_release,
    create_instance: factory_create_instance,
    lock_server: factory_lock_server,
};

unsafe extern "system" fn factory_qi(this: *mut Factory, riid: *const GUID, ppv: *mut *mut c_void) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if this.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let riid = &*riid;
    if guid_eq(riid, &IID_IUNKNOWN) || guid_eq(riid, &IID_ICLASSFACTORY) {
        (*this).refcount.fetch_add(1, Ordering::SeqCst);
        *ppv = this as *mut c_void;
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn factory_add_ref(this: *mut Factory) -> u32 {
    if this.is_null() {
        return 0;
    }
    (*this).refcount.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn factory_release(this: *mut Factory) -> u32 {
    if this.is_null() {
        return 0;
    }
    let prev = (*this).refcount.fetch_sub(1, Ordering::SeqCst);
    if prev <= 1 {
        drop(Box::from_raw(this));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn factory_create_instance(
    this: *mut Factory,
    outer: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    if this.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    if !outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    let obj = Box::into_raw(Box::new(ComObj {
        vtbl: &OBJ_VTBL,
        refcount: AtomicU32::new(1),
        class_idx: (*this).class_idx,
    }));
    let hr = obj_qi(obj, riid, ppv);
    obj_release(obj);
    hr
}

unsafe extern "system" fn factory_lock_server(_this: *mut Factory, _lock: i32) -> i32 {
    S_OK
}

// ============================ 导出函数 ============================

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> i32 {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    let Some(idx) = class_from_clsid(&*rclsid) else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let factory = Box::into_raw(Box::new(Factory {
        vtbl: &FACTORY_VTBL,
        refcount: AtomicU32::new(1),
        class_idx: idx,
    }));
    let hr = factory_qi(factory, riid, ppv);
    factory_release(factory);
    hr
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> i32 {
    S_FALSE
}

#[no_mangle]
pub extern "system" fn DllRegisterServer() -> i32 {
    if register_all() {
        S_OK
    } else {
        E_FAIL
    }
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> i32 {
    unregister_all();
    S_OK
}

// ============================ 注册表注册 ============================

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

static MODULE_ANCHOR: u8 = 0;

fn module_path() -> String {
    unsafe {
        let mut hmod = windows::Win32::Foundation::HMODULE::default();
        let anchor = PCWSTR(&MODULE_ANCHOR as *const u8 as *const u16);
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, anchor, &mut hmod).is_err() {
            return String::new();
        }
        let mut buf = vec![0u16; 1024];
        let n = GetModuleFileNameW(hmod, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }
}

unsafe fn reg_set_key(root: HKEY, subkey: &str, value_name: Option<&str>, value: &str) -> bool {
    let sk = wide(subkey);
    let mut hk = HKEY::default();
    let err = RegCreateKeyExW(
        root,
        PCWSTR(sk.as_ptr()),
        0,
        PCWSTR::null(),
        REG_OPTION_NON_VOLATILE,
        KEY_WRITE,
        None,
        &mut hk,
        None,
    );
    if err.0 != 0 {
        return false;
    }
    let vn = value_name.map(wide);
    let name_ptr = match &vn {
        Some(v) => PCWSTR(v.as_ptr()),
        None => PCWSTR::null(),
    };
    let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
    let e2 = RegSetValueExW(hk, name_ptr, 0, REG_SZ, Some(bytes));
    let _ = RegCloseKey(hk);
    e2.0 == 0
}

unsafe fn reg_delete_tree(subkey: &str) -> bool {
    let sk = wide(subkey);
    RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sk.as_ptr())).0 == 0
}

fn register_all() -> bool {
    let dll = module_path();
    if dll.is_empty() {
        return false;
    }
    let mut ok = true;
    unsafe {
        for c in CLASSES.iter() {
            let clsid = guid_string(&c.clsid);
            let key_progid = format!("Software\\Classes\\{}", c.progid);
            let key_progid_clsid = format!("{}\\CLSID", key_progid);
            let key_clsid = format!("Software\\Classes\\CLSID\\{}", clsid);
            let key_inproc = format!("{}\\InprocServer32", key_clsid);
            ok &= reg_set_key(HKEY_CURRENT_USER, &key_progid, None, &format!("{} Class", c.progid));
            ok &= reg_set_key(HKEY_CURRENT_USER, &key_progid_clsid, None, &clsid);
            ok &= reg_set_key(HKEY_CURRENT_USER, &key_clsid, None, &c.progid);
            ok &= reg_set_key(HKEY_CURRENT_USER, &format!("{}\\ProgID", key_clsid), None, &c.progid);
            ok &= reg_set_key(HKEY_CURRENT_USER, &key_inproc, None, &dll);
            ok &= reg_set_key(HKEY_CURRENT_USER, &key_inproc, Some("ThreadingModel"), "Apartment");
        }
    }
    ok
}

fn unregister_all() {
    unsafe {
        for c in CLASSES.iter() {
            let clsid = guid_string(&c.clsid);
            let _ = reg_delete_tree(&format!("Software\\Classes\\CLSID\\{}", clsid));
            let _ = reg_delete_tree(&format!("Software\\Classes\\{}", c.progid));
        }
    }
}
