//! signal_guard —— 进程级故障隔离（替换 lib.rs 里的 init_crash_handler/crash_signal_handler）
//!
//! 设计要点（对应重构规划「阶段2 · 保进程」）：
//! 1. 只接管 SIGSEGV/SIGBUS（同步故障），不再劫持 SIGABRT/SIGFPE —— 这两个是宿主运行时
//!    和应用自身主动 abort 的路径，劫持它们等于吞掉真正的断言失败。
//! 2. 安装时用 sigaction 保存旧处置，非恢复窗口内一律**链式转发**给旧处置，绝不改成 SIG_DFL。
//! 3. 恢复窗口用 RAII 标记：owner tid + 嵌套计数，同线程二次进入直接拒绝。
//! 4. 信号处理器内只做：定长字节缓冲、write(2)、gettid、原子操作。不分配、不加锁、不格式化。
//! 5. 恢复后进入分钟级冷却；冷却期内 catch() 直接返回 Skipped，不做任何宿主内存读取。
//!
//! 已知边界（必须在文档里写给使用者）：
//! - 本模块只能兜住“同步故障 + 我方在窗口内”的场景；Rust 栈上若有需要析构的对象，
//!   longjmp 会跳过析构。因此 catch() 的闭包里**只允许纯读取逻辑**，不允许持有
//!   Vec/String/File/锁卫兵等 Drop 类型。这条规则由 CI grep 与代码评审强制。

use core::cell::UnsafeCell;
use std::os::raw::{c_int, c_void};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- FFI

extern "C" {
    #[link_name = "sigsetjmp"]
    fn c_sigsetjmp(env: *mut u8, savemask: c_int) -> c_int;
    #[link_name = "siglongjmp"]
    fn c_siglongjmp(env: *mut u8, val: c_int) -> !;
    #[link_name = "write"]
    fn c_write(fd: c_int, buf: *const u8, len: usize) -> isize;
    #[link_name = "gettid"]
    fn c_gettid() -> c_int;
}

#[inline]
fn tid() -> i32 {
    unsafe { c_gettid() }
}

// ---------------------------------------------------------------- jmp 缓冲
//
// bionic aarch64 的 sigjmp_buf 实测 200 字节（旧代码用 [u8; 200] 可用）。
// 这里放大到 256 并对齐 16：宁可有裕量，不可少一个字节——少了就是栈踩踏。
// 接入前请在 CI 用 C 侧 `_Static_assert(sizeof(sigjmp_buf) <= 256)` 复核。

#[repr(C, align(16))]
pub struct SigJmpBuf([u8; 256]);

struct JmpCell(UnsafeCell<SigJmpBuf>);
// 安全性：只在 owner 线程、且 RECOVERY_ARMED 为 true 时访问；跨线程访问被 owner tid 拒绝。
unsafe impl Sync for JmpCell {}

static JMP: JmpCell = JmpCell(UnsafeCell::new(SigJmpBuf([0u8; 256])));

// ---------------------------------------------------------------- 状态

static OWNER_TID: AtomicI32 = AtomicI32::new(0);
static NEST: AtomicU32 = AtomicU32::new(0);
static ARMED: AtomicU8 = AtomicU8::new(0); // 1 = 当前线程处于可恢复窗口

static RECOVERIES: AtomicU64 = AtomicU64::new(0);
static LAST_SIG: AtomicI32 = AtomicI32::new(0);
static LAST_CODE: AtomicI32 = AtomicI32::new(0);
static COOLDOWN_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

static EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
fn now_ms() -> u64 {
    EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

pub const COOLDOWN: Duration = Duration::from_secs(600); // 10 分钟，旧版 60s 太短：崩溃循环会持续刷屏

// ---------------------------------------------------------------- 旧处置

struct OldActions {
    segv: libc::sigaction,
    bus: libc::sigaction,
}

static OLD: OnceLock<OldActions> = OnceLock::new();

// ---------------------------------------------------------------- 可观测

#[derive(Debug, Clone, Copy)]
pub struct GuardStats {
    pub recoveries: u64,
    pub last_sig: i32,
    pub last_code: i32,
    pub cooldown_left_ms: u64,
    pub armed: bool,
}

pub fn stats() -> GuardStats {
    let until = COOLDOWN_UNTIL_MS.load(Ordering::Acquire);
    let now = now_ms();
    GuardStats {
        recoveries: RECOVERIES.load(Ordering::Relaxed),
        last_sig: LAST_SIG.load(Ordering::Relaxed),
        last_code: LAST_CODE.load(Ordering::Relaxed),
        cooldown_left_ms: until.saturating_sub(now),
        armed: ARMED.load(Ordering::Relaxed) == 1,
    }
}

/// 冷却期是否仍在生效。冷却期内 catch() 直接返回 Skipped。
pub fn in_cooldown() -> bool {
    COOLDOWN_UNTIL_MS.load(Ordering::Acquire) > now_ms()
}

// ---------------------------------------------------------------- 恢复窗口

#[derive(Debug, PartialEq, Eq)]
pub enum RecoverError {
    /// 同线程嵌套进入
    Busy,
    /// 冷却期内，本次直接跳过
    Skipped,
    /// 本次读取确实发生了故障，已被恢复
    Recovered,
}

pub enum CatchOutcome<R> {
    Ok(R),
    Recovered,
}

/// 在可恢复窗口内执行 f。f 只允许纯读取逻辑（见文件头约束）。
pub fn catch<R>(f: impl FnOnce() -> R) -> Result<CatchOutcome<R>, RecoverError> {
    if in_cooldown() {
        return Err(RecoverError::Skipped);
    }
    let me = tid();
    // 同线程不可重入：进入前 CAS 抢占
    if NEST
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(RecoverError::Busy);
    }
    OWNER_TID.store(me, Ordering::Release);

    // sigsetjmp 必须直接出现在 catch 里（不能包在别的函数里），否则保存的栈帧不是调用点。
    let r = unsafe { c_sigsetjmp(JMP.0.get() as *mut u8, 1) };

    if r == 0 {
        MODE.store(0, Ordering::Release);
        ARMED.store(1, Ordering::Release);
        let out = f();
        ARMED.store(0, Ordering::Release);
        OWNER_TID.store(0, Ordering::Release);
        NEST.store(0, Ordering::Release);
        Ok(CatchOutcome::Ok(out))
    } else {
        // 从信号处理器 siglongjmp 回来：ARMED/OWNER_TID 已由 handler 清理
        ARMED.store(0, Ordering::Release);
        OWNER_TID.store(0, Ordering::Release);
        NEST.store(0, Ordering::Release);
        Ok(CatchOutcome::Recovered)
    }
}

// ---------------------------------------------------------------- 旧调用点兼容（legacy）
//
// 现状：业务侧已经有 14 处 `SIGSEGV_RECOVERY.store(true/false, ..)` 包住读取，
// 共享同一个 `static mut SIGSEGV_JMP_BUF: [u8; 200]`。为了**第一批就能上线**，
// 这里提供一层不改业务结构的兼容绑定：
//   - lib.rs 把 store(true) 换成 arm_recovery() -> signal_guard::arm_legacy()
//   - store(false) 换成 disarm_recovery() -> signal_guard::disarm()
//   - 处理器在 ARMED 且 owner==gettid 时 longjmp 回旧缓冲
// 关键收益：**跨线程 longjmp 被禁止**。旧实现里任意线程触发 SIGSEGV 都会
// longjmp 到 push 线程的缓冲，等于跳到别人的栈上，是 UB 的直接来源。

static MODE: AtomicU8 = AtomicU8::new(0); // 0 = catch(), 1 = legacy
static LEGACY_BUF: AtomicUsize = AtomicUsize::new(0);

/// 旧调用点用：登记当前线程进入恢复窗口（配对 `disarm`）
pub fn arm_legacy(buf: *mut u8) {
    LEGACY_BUF.store(buf as usize, Ordering::Release);
    MODE.store(1, Ordering::Release);
    OWNER_TID.store(tid(), Ordering::Release);
    ARMED.store(1, Ordering::Release);
}

/// 旧调用点用：退出恢复窗口。幂等，可重复调用。
pub fn disarm() {
    ARMED.store(0, Ordering::Release);
    OWNER_TID.store(0, Ordering::Release);
    MODE.store(0, Ordering::Release);
    LEGACY_BUF.store(0, Ordering::Release);
}

/// 供 handler 判断该跳到哪个缓冲
#[inline]
fn jump_target() -> *mut u8 {
    if MODE.load(Ordering::Acquire) == 1 {
        let p = LEGACY_BUF.load(Ordering::Acquire);
        if p != 0 {
            return p as *mut u8;
        }
    }
    JMP.0.get() as *mut u8
}

// ---------------------------------------------------------------- 信号处理器

/// 供信号处理器使用的定长日志：写 "/data/data/<pkg>/files/uma_so/crash_sig.log"。
/// 路径在初始化时传入并固化为静态字节数组，避免 handler 里做任何字符串处理。
static LOG_PATH: OnceLock<[u8; 96]> = OnceLock::new();

/// 业务侧记账回调：只允许做原子写，不能分配、不能取锁。
static ON_FATAL: OnceLock<fn(i32, i32)> = OnceLock::new();

fn fixed_cstr(p: &str) -> Option<[u8; 96]> {
    let b = p.as_bytes();
    if b.len() >= 95 {
        return None;
    }
    let mut out = [0u8; 96];
    out[..b.len()].copy_from_slice(b);
    Some(out)
}

#[inline]
fn push_uint(buf: &mut [u8], mut n: u64) -> usize {
    let mut digits = [0u8; 20];
    let mut d = 0;
    if n == 0 {
        buf[0] = b'0';
        return 1;
    }
    while n > 0 {
        digits[d] = b'0' + (n % 10) as u8;
        n /= 10;
        d += 1;
    }
    for i in 0..d {
        buf[i] = digits[d - 1 - i];
    }
    d
}

/// 异步信号安全：只用栈上定长缓冲 + write(2)。
unsafe fn emergency_log(sig: i32, code: i32, recovered: bool) {
    let Some(path) = LOG_PATH.get() else { return };
    let mut line = [0u8; 64];
    let mut n = 0usize;

    let head: &[u8] = b"SIG=";
    line[..head.len()].copy_from_slice(head);
    n += head.len();
    n += push_uint(&mut line[n..], sig as u64);

    let c: &[u8] = b" code=";
    line[n..n + c.len()].copy_from_slice(c);
    n += c.len();
    n += push_uint(&mut line[n..], code as u64);

    let t: &[u8] = b" tid=";
    line[n..n + t.len()].copy_from_slice(t);
    n += t.len();
    n += push_uint(&mut line[n..], tid() as u64);

    let tail: &[u8] = if recovered { b" RECOVERED\n" } else { b" FORWARDED\n" };
    line[n..n + tail.len()].copy_from_slice(tail);
    n += tail.len();

    // O_WRONLY|O_CREAT|O_APPEND = 1|64|1024
    let fd = libc::open(path.as_ptr() as *const libc::c_char, 1 | 64 | 1024, 0o644 as libc::mode_t);
    if fd >= 0 {
        c_write(fd, line.as_ptr(), n);
        libc::close(fd);
    }
}

extern "C" fn on_fatal(sig: c_int, info: *mut libc::siginfo_t, ctx: *mut c_void) {
    let _ = ctx;
    let code = if info.is_null() {
        0
    } else {
        // si_code 在所有 Linux 架构上都在同一个位置，不碰 si_addr 的联合体。
        unsafe { (*info).si_code }
    };
    let me = tid();
    let in_window = ARMED.load(Ordering::Acquire) == 1 && OWNER_TID.load(Ordering::Acquire) == me;

    unsafe { emergency_log(sig, code, in_window) };

    if in_window {
        LAST_SIG.store(sig, Ordering::Relaxed);
        LAST_CODE.store(code, Ordering::Relaxed);
        RECOVERIES.fetch_add(1, Ordering::Relaxed);
        if let Some(cb) = ON_FATAL.get() {
            cb(sig, code);
        }
        COOLDOWN_UNTIL_MS.store(now_ms().saturating_add(COOLDOWN.as_millis() as u64), Ordering::Release);
        ARMED.store(0, Ordering::Release);
        OWNER_TID.store(0, Ordering::Release);
        unsafe { c_siglongjmp(jump_target(), 1) };
    }

    // ---- 链式转发：把这次信号交回进程原有的处置 ----
    let old = OLD.get();
    let action = match (sig, old) {
        (libc::SIGSEGV, Some(o)) => Some(&o.segv),
        (libc::SIGBUS, Some(o)) => Some(&o.bus),
        _ => None,
    };

    if let Some(a) = action {
        let h = a.sa_sigaction;
        if h == libc::SIG_DFL as libc::sighandler_t {
            // 旧处置是默认：恢复默认并原信号重发（对同步故障内核会再次投递）
            unsafe {
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
            }
            return;
        }
        if h == libc::SIG_IGN as libc::sighandler_t {
            // 旧处置是忽略：同步故障无法“忽略”，只能按默认收尾，避免死循环
            unsafe {
                libc::signal(sig, libc::SIG_DFL);
                libc::raise(sig);
            }
            return;
        }
        // 旧处置是自定义函数：原样调用（带 SA_SIGINFO 与否由旧 sa_flags 决定）
        unsafe {
            if a.sa_flags & libc::SA_SIGINFO != 0 {
                let f: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) =
                    core::mem::transmute(h);
                f(sig, info, ctx);
            } else {
                let f: extern "C" fn(c_int) = core::mem::transmute(h);
                f(sig);
            }
        }
        return;
    }

    // 没有旧处置可用：按默认收尾
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

// ---------------------------------------------------------------- 安装

fn install_one(sig: c_int, handler: libc::sighandler_t, slot: &mut libc::sigaction) -> bool {
    unsafe {
        let mut new: libc::sigaction = core::mem::zeroed();
        new.sa_sigaction = handler;
        new.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESTART;
        libc::sigemptyset(&mut new.sa_mask);
        libc::sigaddset(&mut new.sa_mask, sig);
        libc::sigaction(sig, &new, slot) == 0
    }
}

/// 安装故障隔离。log_path 例："/data/data/<pkg>/files/uma_so/crash_sig.log"
/// 返回 false 表示宿主自带的信号设施不允许接管（此时保持原样，不做任何兜底）。
pub fn install(log_path: &str, on_fatal: fn(i32, i32)) -> bool {
    if OLD.get().is_some() {
        return true; // 幂等
    }
    let Some(p) = fixed_cstr(log_path) else {
        return false;
    };
    let _ = LOG_PATH.set(p);
    let _ = EPOCH.set(Instant::now());
    let _ = ON_FATAL.set(on_fatal);

    let mut segv: libc::sigaction = unsafe { core::mem::zeroed() };
    let mut bus: libc::sigaction = unsafe { core::mem::zeroed() };

    let h: libc::sighandler_t = on_fatal as usize;

    if !install_one(libc::SIGSEGV, h, &mut segv) {
        return false;
    }
    if !install_one(libc::SIGBUS, h, &mut bus) {
        // 回滚 SIGSEGV
        unsafe {
            libc::sigaction(libc::SIGSEGV, &segv, core::ptr::null_mut());
        }
        return false;
    }
    let _ = OLD.set(OldActions { segv, bus });
    true
}

// ---------------------------------------------------------------- 备用栈

/// 必须在**实际参与读取的线程**上调用，不能只在初始化线程上调。
/// 线程退出前必须 sigaltstack(SS_DISABLE)，否则内核会持有已释放的栈。
pub struct AltStack {
    mem: Vec<u8>,
}

impl AltStack {
    pub const SIZE: usize = 64 * 1024;

    pub fn install() -> Option<Self> {
        let mut mem = vec![0u8; Self::SIZE];
        let ss = libc::stack_t {
            ss_sp: mem.as_mut_ptr() as *mut c_void,
            ss_flags: 0,
            ss_size: Self::SIZE,
        };
        let ok = unsafe { libc::sigaltstack(&ss, core::ptr::null_mut()) == 0 };
        if ok {
            Some(Self { mem })
        } else {
            None
        }
    }
}

impl Drop for AltStack {
    fn drop(&mut self) {
        let ss = libc::stack_t {
            ss_sp: core::ptr::null_mut(),
            ss_flags: libc::SS_DISABLE,
            ss_size: 0,
        };
        unsafe {
            libc::sigaltstack(&ss, core::ptr::null_mut());
        }
    }
}

/// 供端点读取：把 stats 序列化成 JSON（在普通线程调用，可以分配）
pub fn stats_json() -> String {
    let s = stats();
    format!(
        "{{\"recoveries\":{},\"last_sig\":{},\"last_code\":{},\"cooldown_left_ms\":{},\"armed\":{}}}",
        s.recoveries, s.last_sig, s.last_code, s.cooldown_left_ms, s.armed
    )
}
