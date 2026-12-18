//! resp_inject —— 响应替换层：官方客户端自己渲染，数据我们给。
//!
//! 为什么在这一层：官方 UI 是 Unity 预制体 + C# 代码自己拼出来的，我们不该复刻。
//! 客户端启动后按自己的流程请求 `/tool/start` → `/load/index` → `/home/index`，
//! 只要这些响应能被满足，官方引擎就会把标题页、主页、立绘、模型全部摆回原位。
//!
//! 落点：`Gallop.HttpHelper.DecompressResponse(byte[]) -> byte[]`。
//! 这是解压后响应体回到 C# 的唯一出口（lib.rs 已挂 hook），在这里按 URL 顶掉 body。
//!
//! 规则来源：`/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/inject/*.json`
//! 文件名即端点：`tool__start.json` → `/tool/start`，`load__index.json` → `/load/index`。
//! 匹配用「路径后缀」，所以 `https://host/umamusume/tool/start?x=1` 也能命中。
//!
//! 纪律：
//!   * 默认关闭，`POST /api/inject/toggle?on=1` 才生效；
//!   * 未命中只登记路径（`/api/inject/pending`），不动原响应；
//!   * 优先原地改写（同一块 byte[]），容量不够才用 `il2cpp_array_new` 新建；
//!   * hook 内 catch_unwind 隔离，任何异常都退回原响应。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

/// 规则目录（游戏私有外部目录，和 log 同级）
pub const RULE_DIR: &str = "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/inject";

struct Rule {
    /// 形如 `/tool/start`
    path: String,
    /// 原始文件字节（已是 UTF-8 JSON）
    body: Vec<u8>,
}

static RULES: Mutex<Vec<Rule>> = Mutex::new(Vec::new());
static ENABLED: AtomicBool = AtomicBool::new(false);
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static ARRAY_NEW: AtomicUsize = AtomicUsize::new(0);
static BYTE_CLASS: AtomicUsize = AtomicUsize::new(0);

/// 未命中的路径（去重、带计数），给「还差哪几个端点」用
static PENDING: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());
const PENDING_MAX: usize = 64;

// ---------------------------------------------------------------- 规则装载

fn path_from_filename(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".json")?;
    if stem.is_empty() {
        return None;
    }
    let p = stem.replace("__", "/");
    let p = if p.starts_with('/') { p } else { format!("/{}", p) };
    Some(strip_version(&p))
}

/// 重新扫描规则目录。返回 (装载条数, 错误信息)
pub fn reload() -> (usize, Vec<String>) {
    let mut loaded = Vec::new();
    let mut errors = Vec::new();
    match std::fs::read_dir(RULE_DIR) {
        Ok(rd) => {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let Some(path) = path_from_filename(&name) else {
                    continue;
                };
                match std::fs::read(entry.path()) {
                    Ok(body) => {
                        if body.is_empty() {
                            errors.push(format!("{}: empty", name));
                            continue;
                        }
                        loaded.push(Rule { path, body });
                    }
                    Err(e) => errors.push(format!("{}: {}", name, e)),
                }
            }
        }
        Err(e) => errors.push(format!("{}: {}", RULE_DIR, e)),
    }
    loaded.sort_by(|a, b| b.path.len().cmp(&a.path.len())); // 长路径优先，避免 /load 抢 /load/index
    let n = loaded.len();
    if let Ok(mut r) = RULES.lock() {
        *r = loaded;
    }
    let msg = format!("resp_inject: loaded {} rules", n);
    unsafe { super::ura_log(3, &msg) };
    unsafe { super::set_hook_status("resp_inject.rules", &format!("{} rules", n)) };
    (n, errors)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

// ---------------------------------------------------------------- 路径归一

/// 去掉 `/umamusume/<版本号>` 前缀。
///
/// 官方所有业务端点都挂在这个版本段下，而版本号每换一次包就变一次；
/// 规则文件名里写死 `umamusume__2.33.5__tool__start.json` 换包就废。
/// 统一在这里剥掉，规则只按业务路径说话：`tool__start.json`。
fn strip_version(p: &str) -> String {
    let rest = match p.strip_prefix("/umamusume/") {
        Some(r) => r,
        None => return p.to_string(),
    };
    let (seg, tail) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => return p.to_string(),
    };
    if is_version_seg(seg) {
        format!("/{}", tail.trim_start_matches('/'))
    } else {
        p.to_string()
    }
}

/// 只认 `2` / `2.33` / `2.33.5` / `2.33.5.1` 这四种形状。
/// 用「全数字和点」判会把 `/umamusume/2024/...` 这种也剥掉，所以按段数卡死。
fn is_version_seg(seg: &str) -> bool {
    let mut it = seg.split('.');
    let first = it.next().unwrap_or("");
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut dots = 0;
    for part in it {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        dots += 1;
    }
    (1..=3).contains(&dots)
}

/// `https://host/umamusume/2.33.5/tool/start?k=v` → `/tool/start`
fn normalize(url: &str) -> String {
    let mut s = url;
    if let Some(i) = s.find("://") {
        s = &s[i + 3..];
        if let Some(j) = s.find('/') {
            s = &s[j..];
        } else {
            s = "/";
        }
    }
    if let Some(i) = s.find('?') {
        s = &s[..i];
    }
    if let Some(i) = s.find('#') {
        s = &s[..i];
    }
    // 尾斜杠必须去掉：/tool/start/ 与 /tool/start 在等值匹配下是两个端点，
    // 少这一步的表现是「规则明明在、就是不命中」，而且日志干净得看不出问题。
    let mut s = s.trim_end_matches('/');
    if s.is_empty() {
        s = "/";
    }
    strip_version(s)
}

/// 登记未命中路径。返回 true 表示这是**第一次**见到它（用来只打一条日志，不刷屏）。
fn record_pending(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    if let Ok(mut p) = PENDING.lock() {
        if let Some(slot) = p.iter_mut().find(|(x, _)| x == path) {
            slot.1 = slot.1.saturating_add(1);
            return false;
        }
        if p.len() >= PENDING_MAX {
            p.remove(0);
        }
        p.push((path.to_string(), 1));
        return true;
    }
    false
}

// ---------------------------------------------------------------- 主入口

/// 命中则返回要顶上去的 body；未命中返回 None（原响应原样放行）。
pub fn maybe_override(url: &str) -> Option<Vec<u8>> {
    let path = normalize(url);
    if path.is_empty() {
        return None;
    }
    let rules = match RULES.lock() {
        Ok(r) => r,
        Err(_) => return None,
    };
    let rule_count = rules.len();
    if rule_count == 0 {
        MISSES.fetch_add(1, Relaxed);
        if record_pending(&path) {
            let msg = format!("resp_inject: miss exact={} (rules=0)", path);
            unsafe { super::ura_log(3, &msg) };
        }
        return None;
    }
    for rule in rules.iter() {
        // 只做等值匹配。
        // 曾经用过 ends_with，结果是规则 /load/index 会把 /single_mode/load/index
        // 也一起顶掉（后缀完全相同），主页能进、育成直接白屏，且日志上"命中"看不出错。
        // 版本段已在 normalize 里剥掉，所以等值是够的。
        if path == rule.path {
            if !ENABLED.load(Relaxed) {
                // 关着也登记，方便先看清命中面
                if record_pending(&format!("{} (matched, off)", path)) {
                    let msg = format!("resp_inject: hit-but-off exact={} rule={}", path, rule.path);
                    unsafe { super::ura_log(3, &msg) };
                }
                return None;
            }
            HITS.fetch_add(1, Relaxed);
            let msg = format!(
                "resp_inject: hit exact={} rule={} bytes={}",
                path,
                rule.path,
                rule.body.len()
            );
            unsafe { super::ura_log(3, &msg) };
            return Some(rule.body.clone());
        }
    }
    MISSES.fetch_add(1, Relaxed);
    if record_pending(&path) {
        let msg = format!("resp_inject: miss exact={} (rules={})", path, rule_count);
        unsafe { super::ura_log(3, &msg) };
    }
    None
}

// ---------------------------------------------------------------- byte[] 构造

unsafe fn ensure_array_api() -> bool {
    if ARRAY_NEW.load(Relaxed) != 0 && BYTE_CLASS.load(Relaxed) != 0 {
        return true;
    }
    if super::API.is_null() {
        return false;
    }
    let api = &*super::API;
    let Some(resolve) = api.il2cpp_resolve_symbol_fn else {
        return false;
    };
    let sym = super::to_cstr("il2cpp_array_new");
    let f = resolve(sym.as_ptr());
    if f.is_null() {
        unsafe { super::set_hook_status("resp_inject.array_new", "missing: il2cpp_array_new") };
        return false;
    }
    let Some(get_asm) = api.il2cpp_get_assembly_image_fn else {
        return false;
    };
    let Some(get_class) = api.il2cpp_get_class_fn else {
        return false;
    };
    let mut class = 0usize;
    for asm in ["mscorlib.dll", "System.Private.CoreLib.dll"] {
        let a = super::to_cstr(asm);
        let img = get_asm(a.as_ptr());
        if img.is_null() {
            continue;
        }
        let ns = super::to_cstr("System");
        let cn = super::to_cstr("Byte");
        let c = get_class(img, ns.as_ptr(), cn.as_ptr());
        if !c.is_null() {
            class = c as usize;
            break;
        }
    }
    if class == 0 {
        unsafe { super::set_hook_status("resp_inject.byte_class", "missing: System.Byte") };
        return false;
    }
    ARRAY_NEW.store(f as usize, Relaxed);
    BYTE_CLASS.store(class, Relaxed);
    unsafe { super::set_hook_status("resp_inject.array_new", "ready") };
    true
}

/// 原地改写：同一块 byte[]，长度写回头部 0x18，数据从 0x20 开始。
unsafe fn overwrite_in_place(arr: *mut c_void, data: &[u8]) -> bool {
    if arr.is_null() {
        return false;
    }
    let cap = std::ptr::read_unaligned((arr as *const u8).add(24) as *const u64) as usize;
    if data.len() > cap {
        return false;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), (arr as *mut u8).add(32), data.len());
    std::ptr::write_unaligned((arr as *mut u8).add(24) as *mut u64, data.len() as u64);
    true
}

/// 造一个新的 System.Byte[] 并拷入数据。失败返回 null。
unsafe fn new_byte_array(data: &[u8]) -> *mut c_void {
    if !ensure_array_api() {
        return std::ptr::null_mut();
    }
    type FnArrayNew = unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void;
    let f: FnArrayNew = std::mem::transmute(ARRAY_NEW.load(Relaxed));
    let arr = f(BYTE_CLASS.load(Relaxed) as *mut c_void, data.len() as u32);
    if arr.is_null() {
        return std::ptr::null_mut();
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), (arr as *mut u8).add(32), data.len());
    arr
}

/// 把替换 body 落成 IL2CPP byte[]：先试原地改写 `orig`，不行再新建。
pub unsafe fn apply(orig: *mut c_void, data: &[u8]) -> *mut c_void {
    if overwrite_in_place(orig, data) {
        return orig;
    }
    let arr = new_byte_array(data);
    if arr.is_null() {
        orig
    } else {
        arr
    }
}

// ---------------------------------------------------------------- 状态端点

pub fn status_json() -> String {
    let (count, paths) = match RULES.lock() {
        Ok(r) => (
            r.len(),
            r.iter()
                .map(|x| format!("\"{}\"", super::json_escape(&x.path)))
                .collect::<Vec<_>>()
                .join(","),
        ),
        Err(_) => (0, String::new()),
    };
    let pending = match PENDING.lock() {
        Ok(p) => p
            .iter()
            .map(|(k, v)| format!("{{\"path\":\"{}\",\"count\":{}}}", super::json_escape(k), v))
            .collect::<Vec<_>>()
            .join(","),
        Err(_) => String::new(),
    };
    format!(
        r#"{{"ok":true,"enabled":{},"dir":"{}","rules_count":{},"rules":[{}],"hits":{},"misses":{},"pending":[{}]}}"#,
        ENABLED.load(Relaxed),
        super::json_escape(RULE_DIR),
        count,
        paths,
        HITS.load(Relaxed),
        MISSES.load(Relaxed),
        pending
    )
}

pub fn clear_pending() {
    if let Ok(mut p) = PENDING.lock() {
        p.clear();
    }
}

// ---------------------------------------------------------------- 写规则

/// `POST /api/inject/rule?path=/tool/start` + body(JSON) → 落盘并热载。
pub fn save_rule(path: &str, body: &str) -> String {
    let p = path.trim();
    if p.is_empty() {
        return r#"{"ok":false,"error":"missing path"}"#.to_string();
    }
    if body.trim().is_empty() {
        return r#"{"ok":false,"error":"empty body"}"#.to_string();
    }
    let normalized = if p.starts_with('/') { p.to_string() } else { format!("/{}", p) };
    let fname = format!("{}.json", normalized.trim_matches('/').replace('/', "__"));
    let dir = std::path::Path::new(RULE_DIR);
    if let Err(e) = std::fs::create_dir_all(dir) {
        return format!(
            r#"{{"ok":false,"error":"mkdir: {}"}}"#,
            super::json_escape(&e.to_string())
        );
    }
    let full = dir.join(&fname);
    if let Err(e) = std::fs::write(&full, body.as_bytes()) {
        return format!(
            r#"{{"ok":false,"error":"write: {}"}}"#,
            super::json_escape(&e.to_string())
        );
    }
    let (n, errors) = reload();
    let errs = errors
        .iter()
        .map(|e| format!("\"{}\"", super::json_escape(e)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"ok":true,"file":"{}","bytes":{},"rules":{},"errors":[{}]}}"#,
        super::json_escape(&full.to_string_lossy()),
        body.len(),
        n,
        errs
    )
}

// ---------------------------------------------------------------- 录一次，离线跑

/// 把本进程抓到的响应（/api/sniff 那个环）按端点落成规则文件。
/// 用法：正常进游戏逛一圈 → GET /api/inject/seed → 之后维护期也能照原样回放。
pub unsafe fn seed_from_sniff() -> String {
    let mut written = 0usize;
    let mut skipped = 0usize;
    let mut names: Vec<String> = Vec::new();
    if std::fs::create_dir_all(RULE_DIR).is_err() {
        return format!(
            r#"{{"ok":false,"error":"mkdir {}"}}"#,
            super::json_escape(RULE_DIR)
        );
    }
    let meta = &super::SNIFF_METADATA;
    let resps = &super::SNIFF_RESPONSES;
    for m in meta.iter() {
        if m.direction != "response" || m.request_id == 0 {
            continue;
        }
        let Some((_, bytes)) = resps.iter().rev().find(|(rid, _)| *rid == m.request_id) else {
            skipped += 1;
            continue;
        };
        // 只收 JSON 体（msgpack/二进制原样回放没有意义）
        let first = bytes.first().copied().unwrap_or(0);
        if first != b'{' && first != b'[' {
            skipped += 1;
            continue;
        }
        let path = normalize(&m.path);
        if path.is_empty() || path == "/" {
            skipped += 1;
            continue;
        }
        let fname = format!("{}.json", path.trim_matches('/').replace('/', "__"));
        let full = std::path::Path::new(RULE_DIR).join(&fname);
        if std::fs::write(&full, bytes).is_ok() {
            written += 1;
            if !names.iter().any(|x| x == &fname) {
                names.push(fname);
            }
        } else {
            skipped += 1;
        }
    }
    let (n, _) = reload();
    let list = names
        .iter()
        .map(|x| format!("\"{}\"", super::json_escape(x)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"ok":true,"written":{},"skipped":{},"rules":{},"files":[{}]}}"#,
        written, skipped, n, list
    )
}

// ---------------------------------------------------------------- HTTP 路由（ci_patch49 接入）

/// 18765 桥上的 /api/inject/* 路由。`req` 为原始 HTTP 请求文本（POST body 在 \r\n\r\n 之后）。
pub fn dispatch(path: &str, full_uri: &str, req: &str) -> Option<String> {
    match path {
        "/api/inject/status" => Some(status_json()),
        "/api/inject/reload" => {
            let (n, errors) = reload();
            let errs = errors
                .iter()
                .map(|e| format!("\"{}\"", super::json_escape(e)))
                .collect::<Vec<_>>()
                .join(",");
            Some(format!(
                r#"{{"ok":true,"rules":{},"errors":[{}]}}"#,
                n, errs
            ))
        }
        "/api/inject/toggle" => {
            let v = crate::parse_query(full_uri, "on");
            let on = v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on");
            set_enabled(on);
            Some(status_json())
        }
        "/api/inject/rule" => {
            if req.starts_with("POST") {
                let start = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(req.len());
                let body = &req[start..];
                let p = crate::parse_query(full_uri, "path");
                Some(save_rule(&p, body))
            } else {
                Some(r#"{"ok":false,"error":"POST required"}"#.to_string())
            }
        }
        "/api/inject/seed" => Some(unsafe { seed_from_sniff() }),
        "/api/inject/pending/clear" => {
            clear_pending();
            Some(r#"{"ok":true,"cleared":true}"#.to_string())
        }
        _ => None,
    }
}
