//! watch_fault.rs — mprotect + SIGSEGV 捕获，定位「解密写入点」，并提供统一分发入口。
//!
//! 接线方式与 k_batch 一致：在 handle_http 的**活链头部**插入
//!     if let Some(r) = watch_fault::dispatch(&path, &full_uri) { r } else
//! 这样不受源码里多份死链副本的影响。
//!
//! 端点：
//!   /debug/wf_arm?addr=0x..&len=0x..   把范围设为只读并挂 SIGSEGV 处理器
//!   /debug/wf_report                   取回 (写入地址, 写入指令 PC) 列表

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

static HITS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static ARMED: AtomicBool = AtomicBool::new(false);
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// 编译产物哨兵：CI 在 .so 中检查该导出符号/内容，确认 watch_fault 模块真被链入
/// （`/debug/wf_*` 字面量可能被 LLVM 常量折叠成 memcmp 立即数，不能用字符串 grep）。
#[no_mangle]
pub static URA_WATCH_FAULT_MARKER: [u8; 18] = *b"ura_watch_fault_v1";

extern "C" fn handler(_sig: i32, info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
    unsafe {
        if info.is_null() || ctx.is_null() {
            return;
        }
        let addr = (*info).si_addr() as u64;
        let uc = ctx as *mut libc::ucontext_t;
        let pc = (*uc).uc_mcontext.pc as u64;
        if let Ok(mut v) = HITS.lock() {
            if v.len() < 256 {
                v.push((addr, pc));
            }
        }
        COUNT.fetch_add(1, Ordering::Relaxed);
        let page = (addr & !0xfff) as *mut libc::c_void;
        libc::mprotect(page, 0x1000, libc::PROT_READ | libc::PROT_WRITE);
    }
}

fn hex2u64(s: &str) -> u64 {
    let t = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    u64::from_str_radix(t, 16).unwrap_or(0)
}

pub fn arm(addr: u64, len: u64) -> String {
    if addr == 0 {
        return "{\"ok\":false,\"error\":\"bad addr\"}".to_string();
    }
    let len = if len == 0 { 0x1000 } else { len };
    unsafe {
        let page = (addr & !0xfff) as *mut libc::c_void;
        let total = (((addr - (addr & !0xfff)) + len + 0xfff) & !0xfff) as usize;
        let rc = libc::mprotect(page, total, libc::PROT_READ);
        if rc != 0 {
            return format!("{{\"ok\":false,\"error\":\"mprotect rc={}\",\"addr\":\"0x{:x}\"}}", rc, addr);
        }
        if !ARMED.swap(true, Ordering::SeqCst) {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handler as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            let rc2 = libc::sigaction(libc::SIGSEGV, &sa, std::ptr::null_mut());
            if rc2 != 0 {
                return format!("{{\"ok\":false,\"error\":\"sigaction rc={}\"}}", rc2);
            }
        }
        format!("{{\"ok\":true,\"armed\":\"0x{:x}\",\"len\":{},\"pages\":{}}}", page as u64, total, total / 0x1000)
    }
}

pub fn report() -> String {
    let mut s = String::from("{\"ok\":true,\"count\":");
    s.push_str(&COUNT.load(Ordering::Relaxed).to_string());
    s.push_str(",\"hits\":[");
    if let Ok(v) = HITS.lock() {
        for (i, (addr, pc)) in v.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!("{{\"write_addr\":\"0x{:x}\",\"pc\":\"0x{:x}\"}}", addr, pc));
        }
    }
    s.push_str("]}");
    s
}

/// 与 k_batch 同款：挂在 handle_http 活链最前面
pub fn dispatch(path: &str, full_uri: &str) -> Option<String> {
    if path.starts_with("/debug/wf_arm") {
        let a = crate::parse_query(full_uri, "addr");
        let l = crate::parse_query(full_uri, "len");
        return Some(arm(hex2u64(&a), hex2u64(&l)));
    }
    if path.starts_with("/debug/wf_report") {
        return Some(report());
    }
    None
}
