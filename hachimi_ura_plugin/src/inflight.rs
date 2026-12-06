//! inflight —— 跨回调请求配对（替换 `static PENDING_REQ_BODY: Mutex<Option<Vec<u8>>>`）
//!
//! 旧写法三个毛病：全局单槽会错配；`lock().unwrap()` 锁中毒 panic 穿 FFI；无上限。
//!
//! 两条路径，按场景选：
//!   路径 A（首选）：身份随数据移动，压缩回调产出 `PendingSend`，发送回调消费它。
//!   路径 B（兜底）：两个回调之间确实传不了句柄时，用有界在途表按 id 配对。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

pub const MAX_BODY: usize = 64 * 1024;

// ---------------------------------------------------------------- 路径 A

/// 压缩产物 + 请求身份，一起交给发送阶段。不可 Clone。
pub struct PendingSend {
    pub id: u64,
    body: Option<Arc<[u8]>>,
}

impl PendingSend {
    pub fn new(id: u64, body: Arc<[u8]>) -> Option<Self> {
        if body.len() > MAX_BODY {
            return None;
        }
        Some(Self { id, body: Some(body) })
    }
    pub fn take(&mut self) -> Option<Arc<[u8]>> {
        self.body.take()
    }
    pub fn len(&self) -> usize {
        self.body.as_ref().map(|b| b.len()).unwrap_or(0)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ---------------------------------------------------------------- 有界 FIFO
//
// 现状：`static PENDING_REQ_BODY: Mutex<Option<Vec<u8>>>` 是**全局单槽**，
// 压缩回调与发送回调跑在不同线程上。两个请求并发时，后到的压缩输出盖掉先到的，
// 发送端就会把 A 的 body 记到 B 的请求上（观测数据错配），而且 `lock().unwrap()`
// 一旦中毒就 panic 穿过 FFI。
//
// 这里换成有界 FIFO：压缩端 push、发送端 pop。宿主这两个回调本身是顺序调用的
// （同一请求先压缩后发送），FIFO 能保持先后关系；容量上限防止弱网/丢包时无界增长。

pub struct BodyQueue {
    q: std::sync::Mutex<std::collections::VecDeque<Vec<u8>>>,
    cap: usize,
    pub pushed: AtomicU64,
    pub dropped: AtomicU64,
    pub starved: AtomicU64,
}

impl BodyQueue {
    pub const fn new(cap: usize) -> Self {
        Self {
            q: std::sync::Mutex::new(std::collections::VecDeque::new()),
            cap,
            pushed: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            starved: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::VecDeque<Vec<u8>>> {
        match self.q.lock() {
            Ok(g) => g,
            Err(p) => {
                // 锁中毒不能用 unwrap：会让 panic 穿过 extern "C"
                p.into_inner()
            }
        }
    }

    pub fn push(&self, body: Vec<u8>) {
        if self.cap == 0 {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let mut q = self.lock();
        if q.len() >= self.cap {
            // 丢最旧的：诊断场景里最近的更有价值
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        q.push_back(body);
        self.pushed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn pop(&self) -> Option<Vec<u8>> {
        let mut q = self.lock();
        match q.pop_front() {
            Some(b) => Some(b),
            None => {
                self.starved.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    pub fn clear(&self) {
        self.lock().clear();
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn stats_json(&self) -> String {
        format!(
            "{{\"depth\":{},\"pushed\":{},\"dropped\":{},\"starved\":{}}}",
            self.len(),
            self.pushed.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
            self.starved.load(Ordering::Relaxed),
        )
    }
}

// ---------------------------------------------------------------- 路径 B

pub struct Slot {
    pub id: u64,
    pub started: Instant,
    pub body: Arc<[u8]>,
}

pub struct InflightTable {
    slots: Mutex<Vec<Option<Slot>>>,
    cap: usize,
    ttl: Duration,
    next_id: AtomicU64,
    pub rejected_full: AtomicU64,
    pub expired: AtomicU64,
    pub poisoned: AtomicU64,
}

impl InflightTable {
    pub fn new(cap: usize, ttl: Duration) -> Self {
        Self {
            slots: Mutex::new((0..cap).map(|_| None).collect()),
            cap,
            ttl,
            next_id: AtomicU64::new(1),
            rejected_full: AtomicU64::new(0),
            expired: AtomicU64::new(0),
            poisoned: AtomicU64::new(0),
        }
    }

    /// 登记一个在途请求。满表时返回 None —— 调用方放弃观测，业务照常继续。
    pub fn begin(&self, body: Arc<[u8]>, now: Instant) -> Option<u64> {
        if body.len() > MAX_BODY || self.cap == 0 {
            self.rejected_full.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let mut slots = match self.slots.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => {
                self.poisoned.fetch_add(1, Ordering::Relaxed);
                p.into_inner()
            }
            Err(TryLockError::WouldBlock) => {
                self.rejected_full.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };

        // 过期清理：每页最多扫一遍，代价与 cap 成正比，cap 是常量
        let mut freed = 0usize;
        for s in slots.iter_mut() {
            if let Some(slot) = s {
                if now.duration_since(slot.started) >= self.ttl {
                    *s = None;
                    freed += 1;
                }
            }
        }
        if freed > 0 {
            self.expired.fetch_add(freed as u64, Ordering::Relaxed);
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let empty = slots.iter_mut().find(|s| s.is_none())?;
        *empty = Some(Slot { id, started: now, body });
        Some(id)
    }

    /// 按 id 取走一次。取不到（错序/已过期/已消费）返回 None。
    pub fn take(&self, id: u64) -> Option<Slot> {
        let mut slots = match self.slots.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => {
                self.poisoned.fetch_add(1, Ordering::Relaxed);
                p.into_inner()
            }
            Err(TryLockError::WouldBlock) => return None,
        };
        let pos = slots.iter().position(|s| s.as_ref().is_some_and(|x| x.id == id))?;
        slots[pos].take()
    }

    /// 主动丢弃（hook 取消、请求失败等路径调用，防止泄漏到 TTL）
    pub fn drop_id(&self, id: u64) {
        let _ = self.take(id);
    }

    pub fn live(&self) -> usize {
        self.slots
            .try_lock()
            .map(|s| s.iter().filter(|x| x.is_some()).count())
            .unwrap_or(0)
    }
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;

    fn b(n: usize) -> Arc<[u8]> {
        Arc::from(vec![7u8; n].into_boxed_slice())
    }

    #[test]
    fn 乱序取走不串单() {
        let t = InflightTable::new(8, Duration::from_secs(5));
        let now = Instant::now();
        let a = t.begin(b(10), now).unwrap();
        let c = t.begin(b(20), now).unwrap();
        // 后登记的 c 先完成
        assert_eq!(t.take(c).unwrap().body.len(), 20);
        assert_eq!(t.take(a).unwrap().body.len(), 10);
        assert!(t.take(a).is_none(), "同一 id 不能被消费两次");
    }

    #[test]
    fn 满表拒绝且不逐出在途项() {
        let t = InflightTable::new(2, Duration::from_secs(5));
        let now = Instant::now();
        let _a = t.begin(b(1), now).unwrap();
        let _b = t.begin(b(1), now).unwrap();
        assert!(t.begin(b(1), now).is_none());
        assert_eq!(t.live(), 2);
    }

    #[test]
    fn 过期回收() {
        let t = InflightTable::new(4, Duration::from_millis(10));
        let now = Instant::now();
        let _a = t.begin(b(1), now).unwrap();
        // 下一次 begin 使用更晚的时间点，触发过期清理
        let later = now + Duration::from_millis(50);
        assert!(t.begin(b(1), later).is_some());
        assert_eq!(t.expired.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn 超长body被拒不影响业务() {
        let t = InflightTable::new(4, Duration::from_secs(5));
        assert!(t.begin(b(MAX_BODY + 1), Instant::now()).is_none());
        assert_eq!(t.rejected_full.load(Ordering::Relaxed), 1);
    }
}
