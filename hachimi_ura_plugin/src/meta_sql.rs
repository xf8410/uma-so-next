//! `/debug/meta_sql` — 在游戏进程内用 libnative 自带的 sqlite3mc 直接开 meta 跑 SQL。
//!
//! 为什么这么做：离线在 PC 上按 sqlite3mc 默认参数解不开这份 meta（cipher 参数与默认不同），
//! 但游戏自己用 libnative 导出的 `sqlite3mc_config` + `sqlite3_key_v2` 就能开。
//! 这里直接复用同一套导出符号，把结果按 TSV 吐给调用方。
//!
//! 用法：
//!   /debug/meta_sql?sql=select%20count(*)%20from%20r
//!   /debug/meta_sql?sql=select%20*%20from%20r&header=1
//! 可选参数（不传就用默认）：
//!   cipher=3       sqlite3mc_config(db,"cipher",3)  3=chacha20
//!   legacy=1       sqlite3mc_config(db,"legacy",1)
//!   kdf_iter=N     sqlite3mc_config(db,"kdf_iter",N)
//!   phs=24         sqlite3mc_config(db,"plaintext_header_size",24)
//!   header=1       第一行输出列名
//!
//! 返回：TSV 文本；出错时返回 {"ok":false,...}
//! boot-safe alias: /debug/resource_meta_sql（BOOT_SAFE_PREFIX 覆盖，维护期也可用）

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};

const KEY: &[u8] = b"m[e3c6c%Tq-sPSc8m47{5cp#74S)sC63";
const MAX_OUT: usize = 96 * 1024 * 1024;

type FnOpen = unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type FnConfig = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type FnKey = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_void, c_int) -> c_int;
type FnCb = unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int;
type FnExec = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    Option<FnCb>,
    *mut c_void,
    *mut *mut c_char,
) -> c_int;
type FnClose = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnErr = unsafe extern "C" fn(*mut c_void) -> *const c_char;

fn sym(name: &str) -> *mut c_void {
    let c = match CString::new(name) {
        Ok(v) => v,
        Err(_) => return std::ptr::null_mut(),
    };
    unsafe {
        let mut p = libc::dlsym(libc::RTLD_DEFAULT, c.as_ptr());
        if p.is_null() {
            let h = libc::dlopen(
                b"libnative.so\0".as_ptr() as *const c_char,
                libc::RTLD_NOW,
            );
            if !h.is_null() {
                p = libc::dlsym(h, c.as_ptr());
            }
        }
        p
    }
}

struct Sink {
    text: String,
    seen_header: bool,
    want_header: bool,
}

unsafe extern "C" fn sink_cb(
    arg: *mut c_void,
    argc: c_int,
    argv: *mut *mut c_char,
    col: *mut *mut c_char,
) -> c_int {
    if arg.is_null() || argv.is_null() {
        return 1;
    }
    let s = &mut *(arg as *mut Sink);
    if !s.seen_header {
        s.seen_header = true;
        if s.want_header && !col.is_null() {
            for i in 0..argc {
                let p = *col.add(i as usize);
                if !p.is_null() {
                    s.text.push_str(&CStr::from_ptr(p).to_string_lossy());
                }
                if i + 1 < argc {
                    s.text.push('\t');
                }
            }
            s.text.push('\n');
        }
    }
    for i in 0..argc {
        let p = *argv.add(i as usize);
        if !p.is_null() {
            s.text.push_str(&CStr::from_ptr(p).to_string_lossy());
        }
        if i + 1 < argc {
            s.text.push('\t');
        }
    }
    s.text.push('\n');
    if s.text.len() > MAX_OUT {
        return 1; // 中止
    }
    0
}

fn err_json(code: &str, detail: &str) -> String {
    format!(
        r#"{{"ok":false,"error":"{}","detail":"{}"}}"#,
        code,
        detail.replace('\\', "/").replace('"', "'").replace('\n', " ")
    )
}

/// cipher: 3=chacha20；legacy / kdf_iter / phs 传 <0 表示不设置
pub fn run(
    sql: &str,
    cipher: i32,
    legacy: i32,
    kdf_iter: i32,
    phs: i32,
    want_header: bool,
) -> String {
    if sql.trim().is_empty() {
        return r#"{"ok":false,"error":"missing ?sql= parameter"}"#.to_string();
    }
    let (meta, _dat) = match crate::find_resource_storage() {
        Ok(v) => v,
        Err(e) => return err_json("resource_storage_not_found", &e),
    };

    let p_open = sym("sqlite3_open_v2");
    let p_key = sym("sqlite3_key_v2");
    let p_exec = sym("sqlite3_exec");
    let p_close = sym("sqlite3_close");
    if p_open.is_null() || p_key.is_null() || p_exec.is_null() {
        return r#"{"ok":false,"error":"sqlite_symbol_missing","detail":"libnative 未导出 sqlite3_open_v2/sqlite3_key_v2/sqlite3_exec"}"#
            .to_string();
    }
    let p_cfg = sym("sqlite3mc_config");
    let p_err = sym("sqlite3_errmsg");

    let open: FnOpen = unsafe { std::mem::transmute(p_open) };
    let key: FnKey = unsafe { std::mem::transmute(p_key) };
    let exec: FnExec = unsafe { std::mem::transmute(p_exec) };
    let close: FnClose = unsafe { std::mem::transmute(p_close) };

    let cpath = match CString::new(meta.clone()) {
        Ok(v) => v,
        Err(_) => return err_json("bad_path", &meta),
    };
    let mut db: *mut c_void = std::ptr::null_mut();
    let rc = unsafe { open(cpath.as_ptr(), &mut db, 0x0000_0001 /* READONLY */, std::ptr::null()) };
    if rc != 0 || db.is_null() {
        return err_json("open_failed", &format!("rc={}", rc));
    }

    if !p_cfg.is_null() {
        let cfg: FnConfig = unsafe { std::mem::transmute(p_cfg) };
        let set = |name: &str, val: i32| {
            if let Ok(c) = CString::new(name) {
                unsafe {
                    cfg(db, c.as_ptr(), val);
                }
            }
        };
        if cipher >= 0 {
            set("cipher", cipher);
        }
        if legacy >= 0 {
            set("legacy", legacy);
        }
        if kdf_iter > 0 {
            set("kdf_iter", kdf_iter);
        }
        if phs >= 0 {
            set("plaintext_header_size", phs);
        }
    }

    let ck = unsafe { key(db, b"main\0".as_ptr() as *const c_char, KEY.as_ptr() as *const c_void, KEY.len() as c_int) };
    if ck != 0 {
        let msg = if !p_err.is_null() {
            let f: FnErr = unsafe { std::mem::transmute(p_err) };
            unsafe { CStr::from_ptr(f(db)).to_string_lossy().into_owned() }
        } else {
            String::new()
        };
        unsafe { close(db) };
        return err_json("key_failed", &format!("rc={} {}", ck, msg));
    }

    let csql = match CString::new(sql) {
        Ok(v) => v,
        Err(_) => {
            unsafe { close(db) };
            return err_json("sql_has_nul", "SQL 里不能有 NUL 字节");
        }
    };
    let mut sink = Sink { text: String::new(), seen_header: false, want_header };
    let rc2 = unsafe {
        exec(
            db,
            csql.as_ptr(),
            Some(sink_cb as FnCb),
            &mut sink as *mut Sink as *mut c_void,
            std::ptr::null_mut(),
        )
    };

    let errmsg = if !p_err.is_null() {
        let f: FnErr = unsafe { std::mem::transmute(p_err) };
        unsafe { CStr::from_ptr(f(db)).to_string_lossy().into_owned() }
    } else {
        String::new()
    };
    unsafe { close(db) };

    if rc2 != 0 {
        return err_json("exec_failed", &format!("rc={} {}", rc2, errmsg));
    }
    if sink.text.is_empty() {
        return String::from("(no rows)\n");
    }
    sink.text
}
