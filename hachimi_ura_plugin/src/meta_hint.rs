//! `/debug/meta_hint?name=<短类名>` —— 给出 IL2CPP 运行时结构里的关键指针，用于反推 metadata 基址。
//!
//! 返回：
//!   class_ptr  Il2CppClass*
//!   name_ptr   类名字符串（必然落在 metadata 的 string 表内）
//!   ns_ptr     命名空间字符串（同样在 string 表内）
//!   image_ptr  Il2CppImage*
//!   name/ns    字符串内容（校验用）
//!
//! 有了 name_ptr，就能在它之前按 4KB 步进回溯，用「version ∈16..40 + 首表偏移 = header 长度 +
//! 结构长度/交叉计数」四条判据找 header，找到即 metadata 基址。全程只读。

use std::ffi::CStr;
use std::os::raw::{c_char, c_void};

type FnName = unsafe extern "C" fn(*mut c_void) -> *const c_char;

unsafe fn sym_ptr(name: &str) -> *mut c_void {
    crate::resolve_il2cpp_symbol(name)
}

unsafe fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

pub fn run(class_name: &str) -> String {
    if class_name.is_empty() {
        return r#"{"ok":false,"error":"missing ?name= parameter"}"#.to_string();
    }
    unsafe {
        let image = crate::get_image();
        if image.is_null() {
            return r#"{"ok":false,"error":"image_null"}"#.to_string();
        }
        let cls = crate::find_class_by_short_name(image, class_name);
        if cls.is_null() {
            return format!(
                r#"{{"ok":false,"error":"class_not_found","name":"{}"}}"#,
                crate::json_escape(class_name)
            );
        }
        let p_name = sym_ptr("il2cpp_class_get_name");
        let p_ns = sym_ptr("il2cpp_class_get_namespace");
        if p_name.is_null() {
            return r#"{"ok":false,"error":"symbol_missing"}"#.to_string();
        }
        let f_name: FnName = std::mem::transmute(p_name);
        let f_ns: FnName = std::mem::transmute(p_ns);

        let name_ptr = f_name(cls) as usize;
        let ns_ptr = if p_ns.is_null() { 0 } else { f_ns(cls) as usize };

        // Il2CppClass 里 image 指针的偏移随版本变，这里给出 class_ptr 让外部自行按需读取
        format!(
            r#"{{"ok":true,"class":"{}","class_ptr":"0x{:x}","name_ptr":"0x{:x}","ns_ptr":"0x{:x}","image_ptr":"0x{:x}","name":"{}","ns":"{}"}}"#,
            crate::json_escape(class_name),
            cls as usize,
            name_ptr,
            ns_ptr,
            image as usize,
            crate::json_escape(&cstr(name_ptr as *const c_char)),
            crate::json_escape(&cstr(ns_ptr as *const c_char))
        )
    }
}
