//! `/debug/class_full?name=<短类名>` —— 一次性导出合成 il2cpp metadata 所需的全部字段：
//! 类（token/flags/parent/interfaces/generic/nested）+ 方法（token/flags/rva/参数）+ 字段（offset/flags/类型）。
//! 数据全部走 libil2cpp 已导出的 il2cpp_* API，不读 metadata 文件。

use std::ffi::CStr;
use std::os::raw::{c_char, c_void};

type FnName = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type FnParent = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type FnIter = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void;
type FnToken = unsafe extern "C" fn(*mut c_void) -> u32;
type FnFlags = unsafe extern "C" fn(*mut c_void) -> u32;
type FnIsGeneric = unsafe extern "C" fn(*mut c_void) -> bool;
type FnMethods = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *const c_void;
type FnMFlags = unsafe extern "C" fn(*const c_void, *mut u32) -> u32;
type FnMRet = unsafe extern "C" fn(*const c_void) -> *const c_void;
type FnMParam = unsafe extern "C" fn(*const c_void, u32) -> *const c_void;
type FnMParamName = unsafe extern "C" fn(*const c_void, u32) -> *const c_char;
type FnMParamCount = unsafe extern "C" fn(*const c_void) -> u32;
type FnTypeName = unsafe extern "C" fn(*const c_void) -> *const c_char;
type FnFields = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void;
type FnFieldOffset = unsafe extern "C" fn(*mut c_void) -> usize;
type FnFieldType = unsafe extern "C" fn(*mut c_void) -> *const c_void;

struct Api {
    get_name: FnName,
    get_ns: FnName,
    get_parent: FnParent,
    get_ifaces: FnIter,
    get_nested: FnIter,
    get_token: FnToken,
    get_flags: FnFlags,
    is_generic: FnIsGeneric,
    get_methods: FnMethods,
    m_name: FnName,
    m_token: FnToken,
    m_flags: FnMFlags,
    m_ret: FnMRet,
    m_param: FnMParam,
    m_param_name: FnMParamName,
    m_param_count: FnMParamCount,
    type_name: FnTypeName,
    get_fields: FnFields,
    f_name: FnName,
    f_offset: FnFieldOffset,
    f_flags: FnFlags,
    f_type: FnFieldType,
}

unsafe fn sym<T>(name: &str) -> Option<T> {
    let p = crate::resolve_il2cpp_symbol(name);
    if p.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&p))
    }
}

unsafe fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

unsafe fn api() -> Option<Api> {
    Some(Api {
        get_name: sym("il2cpp_class_get_name")?,
        get_ns: sym("il2cpp_class_get_namespace")?,
        get_parent: sym("il2cpp_class_get_parent")?,
        get_ifaces: sym("il2cpp_class_get_interfaces")?,
        get_nested: sym("il2cpp_class_get_nested_types")?,
        get_token: sym("il2cpp_class_get_type_token")?,
        get_flags: sym("il2cpp_class_get_flags")?,
        is_generic: sym("il2cpp_class_is_generic")?,
        get_methods: sym("il2cpp_class_get_methods")?,
        m_name: sym("il2cpp_method_get_name")?,
        m_token: sym("il2cpp_method_get_token")?,
        m_flags: sym("il2cpp_method_get_flags")?,
        m_ret: sym("il2cpp_method_get_return_type")?,
        m_param: sym("il2cpp_method_get_param")?,
        m_param_name: sym("il2cpp_method_get_param_name")?,
        m_param_count: sym("il2cpp_method_get_param_count")?,
        type_name: sym("il2cpp_type_get_name")?,
        get_fields: sym("il2cpp_class_get_fields")?,
        f_name: sym("il2cpp_field_get_name")?,
        f_offset: sym("il2cpp_field_get_offset")?,
        f_flags: sym("il2cpp_field_get_flags")?,
        f_type: sym("il2cpp_field_get_type")?,
    })
}

pub fn run(class_name: &str, ns: &str) -> String {
    // —— watch_fault 隐藏入口（挂在本模块内，保证被编译进产物）——
    //   /debug/class_full?name=__wf_arm:0x<addr>:0x<len>
    //   /debug/class_full?name=__wf_report
    if let Some(rest) = class_name.strip_prefix("__wf_arm:") {
        let mut it = rest.split(':');
        let a = u64::from_str_radix(it.next().unwrap_or("0").trim_start_matches("0x"), 16).unwrap_or(0);
        let l = u64::from_str_radix(it.next().unwrap_or("0x1000").trim_start_matches("0x"), 16).unwrap_or(0x1000);
        return crate::watch_fault::arm(a, l);
    }
    if class_name == "__wf_report" {
        return crate::watch_fault::report();
    }
    if class_name.is_empty() {
        return r#"{"ok":false,"error":"missing ?name= parameter"}"#.to_string();
    }
    unsafe {
        let image = crate::get_image();
        if image.is_null() {
            return r#"{"ok":false,"error":"image_null"}"#.to_string();
        }
        let cls = if !ns.is_empty() {
            // 命名空间精确查找，避免同名类冲突
            let p = crate::resolve_il2cpp_symbol("il2cpp_class_from_name");
            if p.is_null() {
                crate::find_class_by_short_name(image, class_name)
            } else {
                let f: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> *mut c_void =
                    std::mem::transmute_copy(&p);
                let cns = std::ffi::CString::new(ns).unwrap_or_default();
                let cnm = std::ffi::CString::new(class_name).unwrap_or_default();
                f(image as *mut c_void, cns.as_ptr(), cnm.as_ptr())
            }
        } else {
            crate::find_class_by_short_name(image, class_name)
        };
        if cls.is_null() {
            return format!(
                r#"{{"ok":false,"error":"class_not_found","name":"{}"}}"#,
                crate::json_escape(class_name)
            );
        }
        let a = match api() {
            Some(v) => v,
            None => return r#"{"ok":false,"error":"il2cpp_symbol_missing"}"#.to_string(),
        };

        let name = cstr((a.get_name)(cls));
        let ns = cstr((a.get_ns)(cls));
        let token = (a.get_token)(cls);
        let flags = (a.get_flags)(cls);
        let is_generic = (a.is_generic)(cls);
        let parent = {
            let p = (a.get_parent)(cls);
            if p.is_null() { String::new() } else { cstr((a.get_name)(p)) }
        };
        let mut ifaces = Vec::new();
        {
            let mut it: *mut c_void = std::ptr::null_mut();
            loop {
                let k = (a.get_ifaces)(cls, &mut it);
                if k.is_null() { break; }
                ifaces.push(format!("\"{}\"", crate::json_escape(&cstr((a.get_name)(k)))));
                if ifaces.len() >= 64 { break; }
            }
        }
        let mut nested = Vec::new();
        {
            let mut it: *mut c_void = std::ptr::null_mut();
            loop {
                let k = (a.get_nested)(cls, &mut it);
                if k.is_null() { break; }
                nested.push(format!("\"{}\"", crate::json_escape(&cstr((a.get_name)(k)))));
                if nested.len() >= 128 { break; }
            }
        }

        let mut methods = Vec::new();
        {
            let mut it: *mut c_void = std::ptr::null_mut();
            loop {
                let m = (a.get_methods)(cls, &mut it);
                if m.is_null() { break; }
                let mname = cstr((a.m_name)(m as *mut c_void));
                if mname.starts_with('.') { continue; }
                let mut iflags: u32 = 0;
                let mf = (a.m_flags)(m as *mut c_void, &mut iflags);
                let rt = (a.m_ret)(m as *mut c_void);
                let rt_name = if rt.is_null() { String::new() } else { cstr((a.type_name)(rt)) };
                let pc = (a.m_param_count)(m as *mut c_void);
                let mut params = Vec::new();
                for i in 0..pc.min(16) {
                    let pt = (a.m_param)(m as *mut c_void, i);
                    let ptn = if pt.is_null() { String::new() } else { cstr((a.type_name)(pt)) };
                    let pn = cstr((a.m_param_name)(m as *mut c_void, i));
                    params.push(format!(
                        r#"{{"name":"{}","type":"{}"}}"#,
                        crate::json_escape(&pn),
                        crate::json_escape(&ptn)
                    ));
                }
                let rva = std::ptr::read_unaligned::<*const c_void>(m as *const *const c_void) as usize;
                methods.push(format!(
                    r#"{{"name":"{}","token":{},"flags":{},"iflags":{},"static":{},"rva":"0x{:x}","ret":"{}","params":[{}]}}"#,
                    crate::json_escape(&mname),
                    (a.m_token)(m as *mut c_void),
                    mf,
                    iflags,
                    (mf & 0x0010) != 0,
                    rva,
                    crate::json_escape(&rt_name),
                    params.join(",")
                ));
                if methods.len() >= 4096 { break; }
            }
        }

        let mut fields = Vec::new();
        {
            let mut it: *mut c_void = std::ptr::null_mut();
            loop {
                let f = (a.get_fields)(cls, &mut it);
                if f.is_null() { break; }
                let ft = (a.f_type)(f);
                let ftn = if ft.is_null() { String::new() } else { cstr((a.type_name)(ft)) };
                fields.push(format!(
                    r#"{{"name":"{}","offset":{},"flags":{},"type":"{}"}}"#,
                    crate::json_escape(&cstr((a.f_name)(f))),
                    (a.f_offset)(f),
                    (a.f_flags)(f),
                    crate::json_escape(&ftn)
                ));
                if fields.len() >= 4096 { break; }
            }
        }

        format!(
            r#"{{"ok":true,"class":"{}","ns":"{}","token":{},"flags":{},"is_generic":{},"parent":"{}","ifaces":[{}],"nested":[{}],"methods":[{}],"fields":[{}]}}"#,
            crate::json_escape(&name),
            crate::json_escape(&ns),
            token,
            flags,
            is_generic,
            crate::json_escape(&parent),
            ifaces.join(","),
            nested.join(","),
            methods.join(","),
            fields.join(",")
        )
    }
}
