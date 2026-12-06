//! unified_log —— 一站式自诊断日志（手机端）。
//!
//! 目标：**出了任何问题都不用连电脑猜**。所有可能出错的地方都往同一条时间线上写：
//!
//! - `panic!` / `unwrap()` 炸了 → panic hook 记消息 + 位置（`URA_LOG_BT=1` 时加 backtrace）
//! - SIGSEGV 兜底统计 → worker 周期把 `stats()` 转写进来（信号处理器里不能写文件）
//! - hook 装失败 / 原函数指针为 0 → `warn!` 记账
//! - 启动环境、线程数、fd 数、RSS → `install()` 写一份横幅
//! - 业务想知道的状态 → `probe("名字", fn)` 注册，`selfcheck()` 一次全跑
//!
//! ## 与既有崩溃处理的配合（重要）
//!
//! 仓里 `init_crash_handler()` 已经做了两件事：装 SIGSEGV/SIGBUS 的 sigaction、
//! 用 `std::panic::set_hook` 把 panic 写进 `crash_sig.log`。
//!
//! 所以本模块 **不抢** panic hook，而是「链」上去：
//!
//! 1. `install()` 只初始化文件/环/计时，**不碰 hook**，在函数最开头调；
//! 2. 旧代码 `set_hook` 之后，在函数末尾调 `chain_panic_hook()`：
//!    `take_hook()` 拿到旧的（写 crash_sig.log 那个），包一层先写我们的时间线，
//!    再原样调用旧的。两边日志都在，谁也没被吞。
//!
//! ## 约束
//!
//! 1. 所有写路径都在 `catch_unwind` 里；日志自己的 panic 只加计数，不外溢。
//! 2. `IN_LOG` 原子开关做重入保护。
//! 3. 内存环 + 文件双写；写失败只记 `write_errors`，绝不 panic、不阻塞主线程。
//! 4. 单行截断 1 KiB，换行转字面量 `\n`，一行一条，`tail` / `grep` 直接能用。
//! 5. 超过 4 MiB 轮转成 `diag.1.log`，只留一代。
//!
//! ## 读法
//!
//! ```text
//! adb shell "tail -200 /sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/diag.log"
//! ```
//!
//! 手机上没有 adb 时，直接去文件管理器看同一路径（uma_so 目录）。

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::panic::{self, AssertUnwindSafe, PanicHookInfo};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAX_LINE: usize = 1024;
const RING_CAP: usize = 2000;
const ROTATE_BYTES: u64 = 4 * 1024 * 1024;

/// 候选目录，按「手机上能不能直接看到」排序。
const DIR_CANDIDATES: [&str; 4] = [
    // 与既有 crash_sig.log 同一目录，权限最稳
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so",
    // 文件管理器能直接点开
    "/sdcard/Download/hachimi_ura_logs",
    "/data/local/tmp/hachimi_ura_logs",
    "",
];

// ---------------------------------------------------------------- 状态

struct Entry {
    t_ms: u64,
    up_ms: u64,
    level: &'static str,
    tag: String,
    msg: String,
}

struct Inner {
    dir: PathBuf,
    file: Option<File>,
    ring: VecDeque<Entry>,
    bytes: u64,
    probes: Vec<(&'static str, fn() -> String)>,
}

static LOG: OnceLock<Mutex<Inner>> = OnceLock::new();
static T0: OnceLock<Instant> = OnceLock::new();
static IN_LOG: AtomicBool = AtomicBool::new(false);
static PANICS: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static WRITE_ERRORS: AtomicU64 = AtomicU64::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static HOOK_CHAINED: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------- 时间

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn up_ms() -> u64 {
    T0.get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

/// epoch 毫秒 → `YYYY-MM-DD HH:MM:SS`（UTC）。自己算，不引 chrono，也不碰游戏里的 TimeUtil。
fn stamp(t_ms: u64) -> String {
    let secs = t_ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, m, d, h, mi, s)
}

/// Howard Hinnant 的 civil_from_days。
fn civil_from_days(z0: i64) -> (i64, u32, u32) {
    let z = z0 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------------------------------------------------------------- 目录选择

fn pick_dir() -> PathBuf {
    for cand in DIR_CANDIDATES.iter() {
        let dir = if cand.is_empty() {
            std::env::temp_dir().join("hachimi_ura_logs")
        } else {
            PathBuf::from(cand)
        };
        if fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let probe = dir.join(".w");
        if fs::write(&probe, b"ok").is_ok() {
            let _ = fs::remove_file(&probe);
            return dir;
        }
    }
    std::env::temp_dir()
}

fn open_log(dir: &PathBuf) -> Option<File> {
    let path = dir.join("diag.log");
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > ROTATE_BYTES {
            let _ = fs::rename(&path, dir.join("diag.1.log"));
        }
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

// ---------------------------------------------------------------- 核心写

fn emit(level: &'static str, tag: &str, msg: &str) {
    if IN_LOG.swap(true, Ordering::AcqRel) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let res = panic::catch_unwind(AssertUnwindSafe(|| emit_inner(level, tag, msg)));
    if res.is_err() {
        WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    IN_LOG.store(false, Ordering::Release);
}

fn emit_inner(level: &'static str, tag: &str, msg: &str) {
    let t = now_ms();
    let up = up_ms();

    let mut one_line = String::with_capacity(msg.len().min(MAX_LINE) + 32);
    for (i, ch) in msg.chars().enumerate() {
        if i >= MAX_LINE {
            one_line.push_str("...[截断]");
            break;
        }
        match ch {
            '\n' => one_line.push_str("\\n"),
            '\r' => {}
            '\t' => one_line.push_str("\\t"),
            c => one_line.push(c),
        }
    }
    let line = format!("{} +{}.{:03}s {:<5} {}: {}\n",
                       stamp(t), up / 1000, up % 1000, level, tag, one_line);

    let Some(lock) = LOG.get() else {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let mut g = match lock.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    if g.ring.len() >= RING_CAP {
        g.ring.pop_front();
    }
    g.ring.push_back(Entry {
        t_ms: t,
        up_ms: up,
        level,
        tag: tag.to_string(),
        msg: one_line,
    });

    if let Some(f) = g.file.as_mut() {
        if f.write_all(line.as_bytes()).is_err() {
            WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
            g.file = None;
        } else {
            g.bytes += line.len() as u64;
        }
    }
}

pub fn info(tag: &str, msg: &str) { emit("INFO", tag, msg); }
pub fn warn(tag: &str, msg: &str) { emit("WARN", tag, msg); }
pub fn error(tag: &str, msg: &str) { emit("ERROR", tag, msg); }
pub fn debug(tag: &str, msg: &str) { emit("DEBUG", tag, msg); }

// ---------------------------------------------------------------- 安装

/// 幂等。只初始化文件/环/计时，**不动 panic hook**（见模块头注释）。返回日志文件路径。
pub fn install() -> String {
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return path();
    }
    T0.get_or_init(Instant::now);

    let dir = pick_dir();
    let file = open_log(&dir);
    let ring = VecDeque::with_capacity(RING_CAP);
    let _ = LOG.set(Mutex::new(Inner { dir: dir.clone(), file, ring, bytes: 0, probes: Vec::new() }));

    info("boot", &format!("===== unified_log 启动 · pid={} · dir={} =====",
                          std::process::id(), dir.display()));
    info("boot", &env_summary());
    path()
}

/// 把本模块的 panic 记录器「链」到既有 hook 前面。必须在该函数最后一次
/// `set_hook` 之后调用（本仓是 `init_crash_handler()` 末尾）。幂等，重复调用不叠层。
pub fn chain_panic_hook() {
    if HOOK_CHAINED.swap(true, Ordering::AcqRel) {
        return;
    }
    let prev = panic::take_hook();
    panic::set_hook(Box::new(move |p: &PanicHookInfo<'_>| {
        PANICS.fetch_add(1, Ordering::Relaxed);
        let loc = p
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "?".into());
        let payload = if let Some(s) = p.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = p.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<非字符串 payload>".into()
        };
        emit("PANIC", "panic", &format!("{} @ {}", payload, loc));
        if std::env::var_os("URA_LOG_BT").is_some() {
            let bt = std::backtrace::Backtrace::force_capture();
            emit("PANIC", "backtrace", &format!("{}", bt));
        }
        // 旧的 hook（写 crash_sig.log）照常执行，两边都留档
        prev(p);
    }));
    info("boot", "panic hook 已链接（旧的 crash_sig.log hook 保留）");
}

pub fn path() -> String {
    LOG.get()
        .and_then(|l| l.lock().ok().map(|g| g.dir.join("diag.log").display().to_string()))
        .unwrap_or_else(|| "<日志未初始化>".into())
}

pub fn dir_path() -> String {
    LOG.get()
        .and_then(|l| l.lock().ok().map(|g| g.dir.display().to_string()))
        .unwrap_or_else(|| "<未初始化>".into())
}

fn env_summary() -> String {
    format!("threads={} fd={} rss_kb={}",
            proc_count("/proc/self/task"),
            proc_count("/proc/self/fd"),
            rss_kb())
}

fn proc_count(p: &str) -> usize {
    fs::read_dir(p).map(|it| it.count()).unwrap_or(0)
}

fn rss_kb() -> u64 {
    let s = fs::read_to_string("/proc/self/statm").unwrap_or_default();
    s.split_whitespace()
        .nth(1)
        .and_then(|v| v.parse::<u64>().ok())
        .map(|pages| pages * 4)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- 探针

/// 注册一个自检项。函数必须「绝不 panic、绝不读未验证的游戏内存」。
pub fn probe(name: &'static str, f: fn() -> String) {
    if let Some(lock) = LOG.get() {
        if let Ok(mut g) = lock.lock() {
            if g.probes.iter().any(|(n, _)| *n == name) {
                return;
            }
            g.probes.push((name, f));
        }
    }
}

pub fn selfcheck() -> String {
    let (dir, bytes, ring_len, nprob) = match LOG.get().and_then(|l| l.lock().ok().map(|g| {
        (g.dir.display().to_string(), g.bytes, g.ring.len(), g.probes.len())
    })) {
        Some(v) => v,
        None => return "unified_log 未初始化".into(),
    };

    let mut out = format!("log_dir={}", dir);
    out.push_str(&format!(" bytes={} ring={}", bytes, ring_len));
    out.push_str(&format!(" panics={} dropped={} write_err={}",
                          PANICS.load(Ordering::Relaxed),
                          DROPPED.load(Ordering::Relaxed),
                          WRITE_ERRORS.load(Ordering::Relaxed)));
    out.push_str(&format!(" up={}ms {}", up_ms(), env_summary()));

    if nprob > 0 {
        let probes = match LOG.get() {
            Some(lock) => match lock.lock() {
                Ok(g) => g.probes.clone(),
                Err(p) => p.into_inner().probes.clone(),
            },
            None => Vec::new(),
        };
        for (name, f) in probes {
            let v = panic::catch_unwind(AssertUnwindSafe(f))
                .unwrap_or_else(|_| "<probe panic>".into());
            out.push_str(&format!(" {}={}", name, v));
        }
    }
    out
}

/// 最近 n 条（时间正序）。
pub fn tail(n: usize) -> String {
    let Some(lock) = LOG.get() else { return "<未初始化>".into() };
    let g = match lock.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let take = n.min(g.ring.len());
    let mut out = String::with_capacity(take * 96);
    for e in g.ring.iter().skip(g.ring.len() - take) {
        out.push_str(&format!("{} +{}.{:03}s {:<5} {}: {}\n",
                              stamp(e.t_ms), e.up_ms / 1000, e.up_ms % 1000,
                              e.level, e.tag, e.msg));
    }
    out
}

pub fn counters_json() -> String {
    format!("{{\"panics\":{},\"dropped\":{},\"write_errors\":{},\"ring\":{},\"dir\":\"{}\"}}",
            PANICS.load(Ordering::Relaxed),
            DROPPED.load(Ordering::Relaxed),
            WRITE_ERRORS.load(Ordering::Relaxed),
            LOG.get().and_then(|l| l.lock().ok().map(|g| g.ring.len())).unwrap_or(0),
            dir_path().replace('\\', "/"))
}

// ---------------------------------------------------------------- 联动

/// 把 signal_guard 的统计写进日志（信号处理器里不能写文件，只能 worker 周期转写）。
pub fn log_signal_stats(recoveries: u64, last_sig: i32, cooldown_left_ms: u64, armed: bool) {
    let level = if recoveries > 0 { "ERROR" } else { "INFO" };
    emit(level, "signal_guard",
         &format!("recoveries={} last_sig={} cooldown_left_ms={} armed={}",
                  recoveries, last_sig, cooldown_left_ms, armed));
}

/// 记录一次「想读游戏内存但被活跃门挡住」。
pub fn log_gate_blocked(where_: &str, why: &str) {
    emit("WARN", "gate", &format!("blocked at {}: {}", where_, why));
}

/// worker 心跳：写一条自检摘要并 flush（Android 上文件有缓冲，不 flush 可能丢最后几条）。
pub fn heartbeat() {
    info("hb", &selfcheck());
    if let Some(lock) = LOG.get() {
        if let Ok(mut g) = lock.lock() {
            if let Some(f) = g.file.as_mut() {
                let _ = f.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_epoch_zero() {
        assert_eq!(stamp(0), "1970-01-01 00:00:00");
    }

    #[test]
    fn one_line_per_entry() {
        let long = "a".repeat(MAX_LINE * 2);
        install();
        info("t", &long);
        let t = tail(1);
        assert_eq!(t.matches('\n').count(), 1);
        assert!(t.contains("[截断]"));
    }
}