//! watch_fault.rs — mprotect + SIGSEGV 捕获，定位"解密写入点"
//!
//! 用法：
//!   GET /debug/wf_arm?addr=0x70c9dac000&len=0x100000   把指定范围改为只读并挂 SIGSEGV 处理器
//!   GET /debug/wf_report                               取回 (写入地址, 写入指令 PC) 列表
//!
//! 原理：把目标页设为 PROT_READ，游戏首次写该页时触发 SIGSEGV，
//! 在处理器里记录 si_addr（被写地址）与 uc_mcontext.pc（写入指令地址），
//! 再把该页恢复为可写并返回继续执行。pc 即解密函数的地址。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

static HITS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static ARMED: AtomicBool = AtomicBool::new(false);
static COUNT: AtomicUsize = AtomicUsize::new(0);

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
        // 恢复该页为可写，让原始写入继续
        let page = (addr & !0xfff) as *mut libc::c_void;
        libc::mprotect(page, 0x1000, libc::PROT_READ | libc::PROT_WRITE);
    }
}

pub fn arm(addr: u64, len: u64) -> String {
    if addr == 0 || len == 0 {
        return "{\"ok\":false,\"error\":\"bad addr/len\"}".to_string();
    }
    unsafe {
        let page = (addr & !0xfff) as *mut libc::c_void;
        let total = ((addr - (addr & !0xfff)) + len + 0xfff) & !0xfff;
        let rc = libc::mprotect(page, total as usize, libc::PROT_READ);
        if rc != 0 {
            return format!(
                "{{\"ok\":false,\"error\":\"mprotect rc={}\",\"addr\":\"0x{:x}\",\"len\":{}}}",
                rc, addr, total
            );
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
        format!(
            "{{\"ok\":true,\"armed\":\"0x{:x}\",\"len\":{},\"pages\":{}}}",
            page as u64,
            total,
            total / 0x1000
        )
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
            s.push_str(&format!(
                "{{\"write_addr\":\"0x{:x}\",\"pc\":\"0x{:x}\"}}",
                addr, pc
            ));
        }
    }
    s.push_str("]}");
    s
}
