//! ffi_guard —— FFI 边界防护：panic 隔离、原函数必调、定长日志环、采样。
//!
//! 上一版的问题：`catch_unwind` 包住整段后，panic 一旦发生就**跳过原函数调用**，
//! 宿主状态机卡死在那个方法上。正确顺序是：先调用原函数，再做可选的观测；
//! 观测里 panic 只丢观测，不影响业务。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------- panic 隔离

pub static PANICS: AtomicU64 = AtomicU64::new(0);

/// 在 FFI 边界内执行 f；panic 时返回 fallback 并计数。
/// 只处理展开型 panic；SIGSEGV 由 signal_guard 处理；`panic = "abort"` 下本函数不生效。
pub fn guard<T: Copy>(f: impl FnOnce() -> T, fallback: T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_payload) => {
            // payload 的 Drop 也可能 panic，不能让它穿过 extern "C"
            std::mem::forget(_payload);
            PANICS.fetch_add(1, Ordering::Relaxed);
            fallback
        }
    }
}

/// 观测专用：panic 只记数，连 fallback 都不需要。
pub fn guard_observe(f: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        PANICS.fetch_add(1, Ordering::Relaxed);
    }
}

/// hook 回调推荐形态：先原函数，后观测。
/// 原函数入口为 0（未安装/安装失败）时不调用，业务侧自己走兜底。
#[macro_export]
macro_rules! hook_guard {
    ($orig:expr, $sig:ty, ($($arg:expr),*), $observe:block) => {{
        let __orig: usize = $orig;
        // 1) 原函数先执行，保证宿主状态机不受观测逻辑影响
        if __orig != 0 {
            unsafe {
                let __f: $sig = ::core::mem::transmute(__orig);
                __f($($arg),*);
            }
        }
        // 2) 观测在隔离区执行：panic 只丢观测
        $crate::ffi_guard::guard_observe(|| $observe);
    }};
}
/// 把散落的 `transmute(trampoline)` 收敛到这一处。
///
/// 必须用 `transmute_copy` 而非 `transmute`：泛型参数 F 在单态化前没有固定大小，
/// `transmute` 会被编译器拒绝（E0512）。大小由 debug 断言兜底——函数指针与 usize
/// 在 aarch64 / armv7 上都是指针宽度。
#[inline]
pub unsafe fn call_orig<F: Copy>(orig: usize, f: impl FnOnce(F)) {
    if orig == 0 {
        return;
    }
    debug_assert_eq!(core::mem::size_of::<F>(), core::mem::size_of::<usize>());
    let typed: F = core::mem::transmute_copy(&orig);
    f(typed);
}

// ---------------------------------------------------------------- 定长日志环

/// 一条记录：64 字节内联载荷 + 序号。不做 String，不分配。
#[derive(Clone, Copy)]
pub struct Record {
    pub seq: usize,
    pub len: u8,
    pub bytes: [u8; 64],
}

/// 定长环形日志。锁内只做定长拷贝，读端拿到副本后在锁外编码成 hex/JSON。
///
/// 为什么不用纯无锁：`cursor` 与 `slots` 必须同步推进，否则会出现“游标已前进但槽位
/// 还是旧值”的撕裂读。这里用一个短临界区换正确性，临界区内无分配、无 IO。
pub struct RingLog<const N: usize> {
    cursor: AtomicUsize,
    slots: Mutex<[Option<Record>; N]>,
    pub oversize: AtomicU64,
}

impl<const N: usize> RingLog<N> {
    pub const fn new() -> Self {
        assert!(N > 0);
        Self {
            cursor: AtomicUsize::new(0),
            slots: Mutex::new([None; N]),
            oversize: AtomicU64::new(0),
        }
    }

    pub fn push(&self, payload: &[u8]) -> bool {
        if payload.len() > 64 {
            self.oversize.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let mut rec = Record { seq: 0, len: payload.len() as u8, bytes: [0u8; 64] };
        rec.bytes[..payload.len()].copy_from_slice(payload);

        let mut slots = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(), // 中毒不 panic，继续用
        };
        let seq = self.cursor.load(Ordering::Relaxed);
        rec.seq = seq;
        slots[seq % N] = Some(rec);
        self.cursor.store(seq.wrapping_add(1), Ordering::Relaxed);
        true
    }

    /// 取最近 limit 条（按时间正序）。读端在锁外编码。
    pub fn snapshot(&self, limit: usize) -> Vec<Record> {
        let slots = match self.slots.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let seq = self.cursor.load(Ordering::Relaxed);
        let take = limit.min(N).min(seq);
        let mut out = Vec::with_capacity(take);
        for i in (1..=take).rev() {
            let s = seq.wrapping_sub(i);
            if let Some(Some(r)) = slots.get(s % N) {
                if r.seq == s {
                    out.push(*r);
                }
            }
        }
        out
    }

    pub fn to_json(&self, limit: usize) -> String {
        let mut s = String::from("[");
        for (i, r) in self.snapshot(limit).into_iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!("\"{}\"", String::from_utf8_lossy(&r.bytes[..r.len as usize])));
        }
        s.push(']');
        s
    }
}

// ---------------------------------------------------------------- 采样

/// 观测采样：默认 1/8，端点可调到 1（全采）或更大（少采）。
pub struct Sampler {
    seq: AtomicUsize,
    every: AtomicUsize,
}

impl Sampler {
    pub const fn new(every: usize) -> Self {
        Self { seq: AtomicUsize::new(0), every: AtomicUsize::new(every) }
    }
    pub fn set_every(&self, n: usize) -> bool {
        if !(1..=1024).contains(&n) {
            return false;
        }
        self.every.store(n, Ordering::Relaxed);
        true
    }
    pub fn every(&self) -> usize {
        self.every.load(Ordering::Relaxed)
    }
    /// 返回 true 表示本次应当记录
    pub fn hit(&self) -> bool {
        self.seq.fetch_add(1, Ordering::Relaxed) % self.every.load(Ordering::Relaxed) == 0
    }
}

// ---------------------------------------------------------------- 观测队列

/// 无界会导致内存涨；这里用有界队列 + Arc 共享，不在锁内 clone 正文。
pub struct ObserveQueue<T> {
    inner: Mutex<std::collections::VecDeque<T>>,
    cap: usize,
    pub dropped: AtomicU64,
}

impl<T> ObserveQueue<T> {
    pub fn new(cap: usize) -> Self {
        Self { inner: Mutex::new(std::collections::VecDeque::with_capacity(cap)), cap, dropped: AtomicU64::new(0) }
    }
    /// 满即丢最旧（诊断用途，丢新会导致最近的看不到了）
    pub fn push(&self, v: T) {
        let mut q = match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if q.len() >= self.cap {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        q.push_back(v);
    }
    pub fn take_all(&self) -> Vec<T> {
        let mut q = match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        q.drain(..).collect()
    }
    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 共享正文：只在端点被请求时才转 hex，避免每次观测都做几十 KB 的字符串。
pub type Body = Arc<[u8]>;

pub fn body_to_hex(b: &[u8], max: usize) -> String {
    let n = b.len().min(max);
    let mut s = String::with_capacity(n * 2);
    for byte in &b[..n] {
        s.push(char::from_digit((byte >> 4) as u32, 16).unwrap_or('0'));
        s.push(char::from_digit((byte & 0xf) as u32, 16).unwrap_or('0'));
    }
    s
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;

    #[test]
    fn ring_log_keeps_recent_and_reports_oversize() {
        let log: RingLog<4> = RingLog::new();
        for i in 0..6u8 {
            assert!(log.push(&[i]));
        }
        let got = log.snapshot(4);
        assert_eq!(got.len(), 4);
        assert_eq!(got[3].bytes[0], 5);
        assert!(!log.push(&[0u8; 65]));
        assert_eq!(log.oversize.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn sampler_hits_one_in_n() {
        let s = Sampler::new(4);
        let hits = (0..8).filter(|_| s.hit()).count();
        assert_eq!(hits, 2);
    }

    #[test]
    fn guard_returns_fallback_on_panic() {
        let v = guard(|| panic!("boom"), 7);
        assert_eq!(v, 7);
        assert!(PANICS.load(Ordering::Relaxed) >= 1);
    }

    #[test]
    fn queue_drops_oldest() {
        let q = ObserveQueue::new(2);
        q.push(1);
        q.push(2);
        q.push(3);
        assert_eq!(q.take_all(), vec![2, 3]);
    }
}
