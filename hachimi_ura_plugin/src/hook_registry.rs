//! hook_registry —— 拦截器注册表（替换 lib.rs 里的 install_hook_safe + 散落的 static mut ORIG_*）
//!
//! 解决的三件事：
//! 1. 每个拦截点一个 `HookSlot`，原始函数指针、启用状态、调用计数、耗时全部进
//!    `Atomic*`/`OnceLock`，不再有 60 个 `static mut ORIG_XXX`。
//! 2. 安装有预算：核心集合与按需集合分开，按需项不得在开机路径安装；
//!    单个安装失败不静默，失败原因聚合到端点。
//! 3. 安装前后做页权限自检：读 /proc/self/maps，比对目标页与两侧各一页的权限位。
//!    上一版事故就是“代码页权限跨页改到了宿主运行时的数据页”。
//!
//! 依赖注入：`HookBackend` 由外部（宿主拦截器绑定）提供，本模块不直接链接宿主符号，
//! 因此可以在桌面跑单元测试。

use std::io::Read;
use std::os::raw::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;

// ---------------------------------------------------------------- 后端抽象

pub trait HookBackend: Sync {
    /// 在 target 处安装跳转到 repl 的拦截，成功后把原始入口写入 orig。
    fn install(&self, target: *mut c_void, repl: usize, orig: *mut *mut c_void) -> bool;
    /// 撤销拦截（用于安装失败回滚）。
    fn uninstall(&self, target: *mut c_void) -> bool;
}

pub struct BackendCell(OnceLock<&'static dyn HookBackend>);

impl BackendCell {
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }
    pub fn set(&self, b: &'static dyn HookBackend) -> bool {
        self.0.set(b).is_ok()
    }
    pub fn get(&self) -> Option<&'static dyn HookBackend> {
        self.0.get().copied()
    }
}

pub static BACKEND: BackendCell = BackendCell::new();

// ---------------------------------------------------------------- 槽位

pub struct HookSlot {
    pub name: &'static str,
    pub symbol: &'static str,
    target: AtomicUsize,
    orig: AtomicUsize,
    enabled: AtomicBool,
    pub calls: AtomicU64,
    pub failures: AtomicU64,
    pub last_ns: AtomicU64,
    pub max_ns: AtomicU64,
}

impl HookSlot {
    pub const fn new(name: &'static str, symbol: &'static str) -> Self {
        Self {
            name,
            symbol,
            target: AtomicUsize::new(0),
            orig: AtomicUsize::new(0),
            enabled: AtomicBool::new(false),
            calls: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            last_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// 取原始函数入口。未安装/安装失败返回 0——调用点必须据此直接走原逻辑。
    #[inline]
    pub fn orig(&self) -> usize {
        self.orig.load(Ordering::Acquire)
    }

    /// 记录一次调用耗时（纳秒）。热路径无锁、无分配。
    #[inline]
    pub fn record(&self, ns: u64) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.last_ns.store(ns, Ordering::Relaxed);
        self.max_ns.fetch_max(ns, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_failure(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
    }

    fn install_at(&self, target: usize, repl: usize) -> Result<(), InstallErr> {
        let Some(be) = BACKEND.get() else {
            return Err(InstallErr::NoBackend);
        };
        if target == 0 {
            return Err(InstallErr::SymbolMissing);
        }
        let mut orig: *mut c_void = std::ptr::null_mut();
        let ok = unsafe { be.install(target as *mut c_void, repl, &mut orig as *mut _) };
        if !ok || orig.is_null() {
            let _ = unsafe { be.uninstall(target as *mut c_void) };
            return Err(InstallErr::BackendRejected);
        }
        self.target.store(target, Ordering::Release);
        self.orig.store(orig as usize, Ordering::Release);
        self.enabled.store(true, Ordering::Release);
        Ok(())
    }

    fn rollback(&self) {
        if !self.is_enabled() {
            return;
        }
        if let Some(be) = BACKEND.get() {
            let t = self.target.load(Ordering::Acquire);
            if t != 0 {
                let _ = unsafe { be.uninstall(t as *mut c_void) };
            }
        }
        self.orig.store(0, Ordering::Release);
        self.enabled.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallErr {
    NoBackend,
    SymbolMissing,
    BackendRejected,
    BudgetExceeded,
    PagePermChanged,
}

// ---------------------------------------------------------------- 清单

pub struct HookSpec {
    pub slot: &'static HookSlot,
    /// 替换函数地址（extern "C" fn）
    pub repl: usize,
    /// 解析目标方法地址的闭包（由业务侧提供：按类名/方法名在 il2cpp 里解析）
    pub resolve: fn() -> usize,
}

// ---- 槽位声明（纯数据，不改变安装行为）----
//
// 名字对齐 lib.rs 现有的安装点，方便迁移时一一对应：
//   install_weight_hook / install_selector_hooks / install_training_hook /
//   install_exec_training_hook / install_failure_rate_hook / install_event_choice_hook

pub static SLOT_GET_BASE_WEIGHT: HookSlot = HookSlot::new("weight", "GetBaseWeight");
pub static SLOT_SELECT_TRAINING: HookSlot = HookSlot::new("selector", "SelectTraining");
pub static SLOT_TRAINING: HookSlot = HookSlot::new("training", "Training");
pub static SLOT_EXEC_TRAINING: HookSlot = HookSlot::new("exec_training", "ExecTraining");
pub static SLOT_FAILURE_RATE: HookSlot = HookSlot::new("failure_rate", "FailureRate");
pub static SLOT_EVENT_CHOICE: HookSlot = HookSlot::new("event_choice", "EventChoice");

/// 核心集合：进育成必须工作、且历史事故里证明必须常驻的 6 个。
/// ci_patch13 精简后开机只装这 6 个；栏 9 的事故就是"再多装 8 个"导致的。
pub static CORE_SLOTS: &[&HookSlot] = &[
    &SLOT_GET_BASE_WEIGHT,
    &SLOT_SELECT_TRAINING,
    &SLOT_TRAINING,
    &SLOT_EXEC_TRAINING,
    &SLOT_FAILURE_RATE,
    &SLOT_EVENT_CHOICE,
];

// 按需集合：抓包 6 / RNG 探针 2 / UI 文本 2 / 过场追踪 4。
// 全部只在端点开关打开时安装 —— 开机路径一个都不许碰（故障 #9 的直接教训）。
pub static SLOT_API_SNIFF_MD5: HookSlot = HookSlot::new("sniff.md5", "MakeMd5");
pub static SLOT_API_SNIFF_SEND: HookSlot = HookSlot::new("sniff.send", "UnitySend");
pub static SLOT_API_SNIFF_COMPRESS: HookSlot = HookSlot::new("sniff.compress", "CompressRequest");
pub static SLOT_API_SNIFF_POST: HookSlot = HookSlot::new("sniff.post", "Post");
pub static SLOT_RNG_PROBE_A: HookSlot = HookSlot::new("rng.a", "RngA");
pub static SLOT_RNG_PROBE_B: HookSlot = HookSlot::new("rng.b", "RngB");
pub static SLOT_UI_TEXT: HookSlot = HookSlot::new("ui.text", "SetText");
pub static SLOT_CUTIN_TRACE: HookSlot = HookSlot::new("cutin.trace", "CreateModelList");

pub static LAZY_SLOTS: &[&HookSlot] = &[
    &SLOT_API_SNIFF_MD5,
    &SLOT_API_SNIFF_SEND,
    &SLOT_API_SNIFF_COMPRESS,
    &SLOT_API_SNIFF_POST,
    &SLOT_RNG_PROBE_A,
    &SLOT_RNG_PROBE_B,
    &SLOT_UI_TEXT,
    &SLOT_CUTIN_TRACE,
];

/// 安装上限：超过即拒绝，防止再把拦截器的 4KB trampoline 页撑满。
pub const MAX_HOOKS: usize = 12;

pub fn install_all(specs: &[HookSpec], budget: usize) -> Vec<(&'static str, InstallErr)> {
    let mut fails = Vec::new();
    let mut installed: Vec<&HookSlot> = Vec::new();

    if specs.len() > budget.min(MAX_HOOKS) {
        return specs
            .iter()
            .map(|s| (s.slot.name, InstallErr::BudgetExceeded))
            .collect();
    }

    for spec in specs {
        let target = (spec.resolve)();
        match spec.slot.install_at(target, spec.repl) {
            Ok(()) => installed.push(spec.slot),
            Err(e) => fails.push((spec.slot.name, e)),
        }
    }

    // 任一核心项失败 → 全部回滚，保持“要么全套生效，要么完全不介入”的语义
    if !fails.is_empty() {
        for s in installed {
            s.rollback();
        }
    }
    fails
}

/// 只装核心集合（开机调用）
pub fn install_core(specs: &[HookSpec]) -> Vec<(&'static str, InstallErr)> {
    install_all(specs, MAX_HOOKS)
}

// ---------------------------------------------------------------- 页权限自检

/// 读取 /proc/self/maps，返回覆盖 [addr, addr+len) 的每一页及其权限。
/// 页大小从 `sysconf(_SC_PAGESIZE)` 取，绝不写死 4096。
pub fn page_perms(addr: usize, len: usize) -> Vec<(usize, usize, String)> {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let page = if page == 0 { 4096 } else { page };
    let start = addr / page * page;
    let end = (addr.saturating_add(len) + page - 1) / page * page;

    let mut raw = String::new();
    if let Ok(mut f) = std::fs::File::open("/proc/self/maps") {
        let _ = f.read_to_string(&mut raw);
    }

    #[derive(Clone)]
    struct Vma {
        lo: usize,
        hi: usize,
        flags: String,
        path: String,
    }
    let mut vmas: Vec<Vma> = Vec::new();
    for line in raw.lines() {
        let mut it = line.split_whitespace();
        let (Some(range), Some(flags)) = (it.next(), it.next()) else {
            continue;
        };
        let Some((lo, hi)) = range.split_once('-') else {
            continue;
        };
        let (Ok(lo), Ok(hi)) = (usize::from_str_radix(lo, 16), usize::from_str_radix(hi, 16)) else {
            continue;
        };
        let path = it.nth(3).unwrap_or("-").to_string(); // offset dev inode path
        vmas.push(Vma { lo, hi, flags: flags.to_string(), path });
    }

    let mut out = Vec::new();
    let mut p = start;
    while p < end {
        match vmas.iter().find(|v| p >= v.lo && p < v.hi) {
            Some(v) => out.push((p, v.hi, v.flags.clone())),
            None => out.push((p, p + page, "UNMAPPED".to_string())),
        }
        p = out.last().map(|(_, hi, _)| *hi).unwrap_or(p + page).max(p + page);
    }
    out
}

/// 只比对目标页与两侧各一页的权限；**不比对地址范围**（范围会随 ASLR/加载偏移变化）。
pub fn neighbor_pages_unchanged(before: &[(usize, usize, String)], after: &[(usize, usize, String)]) -> bool {
    if before.len() != after.len() || before.is_empty() {
        return false;
    }
    before
        .iter()
        .zip(after.iter())
        .all(|(b, a)| b.0 == a.0 && b.2 == a.2)
}

// ---------------------------------------------------------------- 可观测

pub fn report_json(slots: &[&HookSlot]) -> String {
    let mut s = String::from("[");
    for (i, slot) in slots.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"name\":\"{}\",\"enabled\":{},\"orig\":\"0x{:x}\",\"calls\":{},\"failures\":{},\"last_ns\":{},\"max_ns\":{}}}",
            slot.name,
            slot.is_enabled(),
            slot.orig(),
            slot.calls.load(Ordering::Relaxed),
            slot.failures.load(Ordering::Relaxed),
            slot.last_ns.load(Ordering::Relaxed),
            slot.max_ns.load(Ordering::Relaxed),
        ));
    }
    s.push(']');
    s
}
