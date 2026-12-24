// matsuri_frame.rs — 骏大祭 (scenario 15) 育成帧生产者 (3.32.6, 722/2.34.0)
//
// 目标: 把 {festa, baseGame} 帧原子写到约定目录, 供同机 matsuri 手机版 App
// 盯目录读帧算推荐 (文件桥, 不用 18765 传帧、不联网)。方案/对账见
// docs/MATSURI-FRAME.md 与 uma-matsuri-mobile/FRAME-RECONCILIATION.md。
//
// 复用 race_capture 赛道存储机制 (不另起一套):
//   * 目录候选/分区存储口径: race_capture::matsuri_dir_candidates
//     (hachimi/matsuri 优先 + Download/uma_so/matsuri 双写);
//   * 网页开关/status: 同 race_capture 的 hachimi 文件夹写配置 + 立即重读;
//   * 原子写: race_capture::write_atomic (tmp -> 分块写 -> fsync -> rename);
//   * 脱敏: race_capture::redact_json_value (viewer_id/token 等递归抹除);
//   * 响应体解析: race_capture::body_to_json_value (msgpack/JSON 双路);
//   * 门禁: race_capture 共用 so 哈希门禁 + C1 hook 登记 (gate_ok)。
//
// 触发与组装 (字段映射未证实处 fail-closed, 不猜):
//   * 挂既有 DecompressResponse trampoline 观察者 (ci_patch44 注入,
//     紧跟 race_capture 观察者之后), 不新增同址 hook; 先透传原函数,
//     观察者只读拷贝, 失败只计数。游戏线程零 IO: 标记扫描 -> 拷贝 -> 入队。
//   * 育成响应识别只用已证实信封: data.chara_info + data.*_data_set
//     (derived_export/k_batch 既有解析口径); 或响应本身即 {festa,baseGame}。
//   * 原始响应 -> 帧的字段映射未经真机证实, 故不从响应体猜字段组装;
//     组装复用既有已实测的 build_matsuri_frame() (活对象直读, matsuri
//     决策栈同源), 由 ci_patch44 注册函数指针, 工作线程延迟调用
//     (等游戏把响应应用到 WorkData), 校验不过重试、仍不过整帧拒绝。
//   * 帧校验按 FRAME-RECONCILIATION + game6356 整局帧 (138 帧) 口径:
//     scenarioId=15、turn 0..=77、islegal!=false、festa.acts 恰 5 条且
//     actType 1..=5 不重复、maxActLevel=10、cardId 恰 6。任一不合不写帧,
//     只在 rejects.jsonl 记原因+顶层键名 (不记值), 供首帧对账。
//   * 与上一已写帧逐字相同则去重不写 (防响应未应用完读到旧状态);
//     同回合多帧靠 seq 递增区分: frame-t{turn}-{seq}.json。
//
// 默认关: matsuri_frame.json 不存在/解析失败 = 关; 网页开关
// GET /matsuri-on | /matsuri-off | /matsuri/status (18765 只绑本机)。
// 未真机验证, 别用主号。日志只打计数/键名/哈希前缀, 不打帧内容。

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::offsets_722::{CLIENT_VERSION_CODE, CLIENT_VERSION_NAME};
use crate::race_capture::{
    append_manifest, body_to_json_value, contains_bytes, gate_ok, matsuri_dir_candidates,
    now_ms, redact_json_value, sha256_hex, sha256_prefix,
    ensure_gate_for_frame, read_newest_candidate, sibling_config_candidates,
    top_level_keys, write_atomic, write_sibling_config,
    BREAKER_FAIL_THRESHOLD, CHUNK_BYTES, MAX_SECTION_BYTES, SDCARD_ROOT,
};

/// 编译产物哨兵: CI 在 .so 中检查, 确认 matsuri_frame 真被链入。
#[no_mangle]
pub static URA_MATSURI_FRAME_MARKER: [u8; 21] = *b"ura_matsuri_frame_v1\0";

const CONFIG_NAME: &str = "matsuri_frame.json";
const MANIFEST_NAME: &str = "manifest.jsonl";
const REJECTS_NAME: &str = "rejects.jsonl";
const MAX_QUEUE_ITEMS: usize = 64;
const MAX_QUEUE_BYTES: usize = 32 << 20;
/// 响应应用延迟: Decompress 返回时游戏尚未把响应写进 WorkData,
/// 工作线程等一拍再组装; 校验不过再重试 (见 worker_loop)。
const APPLY_DELAY_MS: u64 = 700;
const RETRY_DELAY_MS: u64 = 500;
const BUILD_ATTEMPTS: usize = 3;

fn log_line(msg: &str) {
    crate::flog("matsuri_frame", msg);
}

// ------------------------------------------------------------------ 配置
#[derive(Clone, Copy, Debug, Default)]
pub struct Config {
    pub enabled: bool,
}

/// 极简解析: 只认 {"enabled":bool}, 形态异常整体回退默认关 (fail-closed)。
pub fn parse_config(text: &str) -> Config {
    let v: Result<serde_json::Value, _> = serde_json::from_str(text);
    match v {
        Ok(serde_json::Value::Object(map)) => Config {
            enabled: map.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false),
        },
        _ => Config::default(),
    }
}

fn load_config() -> (Config, String) {
    // 3.32.11: 按 mtime 最新选配置, 防旧候选文件影子覆盖开关状态。
    let (text, detail) =
        read_newest_candidate(&sibling_config_candidates(Path::new(SDCARD_ROOT), CONFIG_NAME));
    match text {
        Some(text) => {
            let cfg = parse_config(&text);
            (cfg, format!("{detail} enabled={}", cfg.enabled))
        }
        None => (Config::default(), detail),
    }
}

// ------------------------------------------------------------------ 全局状态
pub struct State {
    pub config: Mutex<Config>,
    pub config_detail: Mutex<String>,
    pub worker_started: AtomicBool,
    pub runtime_disabled: AtomicBool, // 熔断
    pub consec_failures: AtomicUsize,
    pub hits: AtomicU64,       // 观察到的全部响应 (开启且门禁过时)
    pub candidates: AtomicU64, // 含育成信封标记并入队
    pub written: AtomicU64,    // 成功落盘帧数 (任一目录成功)
    pub written_primary: AtomicU64,
    pub written_download: AtomicU64,
    pub deduped: AtomicU64,
    pub rejected: AtomicU64,
    pub dropped: AtomicU64,
    pub last_turn: AtomicI64,
    pub last_seq: AtomicU64,
    pub last_error: Mutex<String>,
    pub last_frame_hash: Mutex<String>,
}

impl State {
    pub fn new() -> Self {
        State {
            config: Mutex::new(Config::default()),
            config_detail: Mutex::new("not loaded yet".to_string()),
            worker_started: AtomicBool::new(false),
            runtime_disabled: AtomicBool::new(false),
            consec_failures: AtomicUsize::new(0),
            hits: AtomicU64::new(0),
            candidates: AtomicU64::new(0),
            written: AtomicU64::new(0),
            written_primary: AtomicU64::new(0),
            written_download: AtomicU64::new(0),
            deduped: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            last_turn: AtomicI64::new(-1),
            last_seq: AtomicU64::new(0),
            last_error: Mutex::new(String::new()),
            last_frame_hash: Mutex::new(String::new()),
        }
    }
    pub fn enabled(&self) -> bool {
        self.config.lock().map(|c| c.enabled).unwrap_or(false)
    }
    pub fn active(&self) -> bool {
        self.enabled() && gate_ok() && !self.runtime_disabled.load(Ordering::Relaxed)
    }
    fn note_failure(&self, what: &str) {
        let n = self.consec_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut e) = self.last_error.lock() {
            *e = what.to_string();
        }
        log_line(&format!("failure {what} consec={n}"));
        if n >= BREAKER_FAIL_THRESHOLD {
            self.runtime_disabled.store(true, Ordering::Relaxed);
            log_line("circuit open: matsuri frame producer auto-disabled");
        }
    }
    fn note_success(&self) {
        self.consec_failures.store(0, Ordering::Relaxed);
    }
    pub fn status_json(&self, queue_depth: usize) -> String {
        let esc = |s: String| s.replace('\\', "\\\\").replace('"', "\\\"");
        let dirs = matsuri_dir_candidates(Path::new(SDCARD_ROOT));
        format!(
            "{{\"enabled\":{},\"active\":{},\"gate_ok\":{},\"builder_registered\":{},\
             \"runtime_disabled\":{},\"hits\":{},\"candidates\":{},\"written\":{},\
             \"written_primary\":{},\"written_download\":{},\"deduped\":{},\
             \"rejected\":{},\"dropped\":{},\"queue_depth\":{},\"last_turn\":{},\
             \"last_seq\":{},\"last_error\":\"{}\",\"client\":\"{}/{}\",\
             \"dirs\":[{}],\"config_detail\":\"{}\"}}",
            self.enabled(),
            self.active(),
            gate_ok(),
            builder_registered(),
            self.runtime_disabled.load(Ordering::Relaxed),
            self.hits.load(Ordering::Relaxed),
            self.candidates.load(Ordering::Relaxed),
            self.written.load(Ordering::Relaxed),
            self.written_primary.load(Ordering::Relaxed),
            self.written_download.load(Ordering::Relaxed),
            self.deduped.load(Ordering::Relaxed),
            self.rejected.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
            queue_depth,
            self.last_turn.load(Ordering::Relaxed),
            self.last_seq.load(Ordering::Relaxed),
            esc(self.last_error.lock().map(|e| e.clone()).unwrap_or_default()),
            CLIENT_VERSION_CODE,
            CLIENT_VERSION_NAME,
            dirs.iter()
                .map(|p| format!("\"{}\"", p.display()))
                .collect::<Vec<_>>()
                .join(","),
            esc(self.config_detail.lock().map(|d| d.clone()).unwrap_or_default()),
        )
    }
}

static STATE: OnceLock<State> = OnceLock::new();
/// 门禁未过期间缓存的最新候选帧 (3.32.11 中途开启补帧, 仅内存一份)。
static PENDING_JOB: Mutex<Option<Job>> = Mutex::new(None);
static QUEUE: OnceLock<Queue> = OnceLock::new();
static BUILDER: Mutex<Option<unsafe fn() -> String>> = Mutex::new(None);

fn queue() -> &'static Queue {
    QUEUE.get_or_init(Queue::new)
}

/// ci_patch44 在 install_api_sniff_hooks 尾部注册既有帧组装器
/// build_matsuri_frame (活对象直读, 与 matsuri 决策栈同源)。
pub fn register_frame_builder(f: unsafe fn() -> String) {
    if let Ok(mut g) = BUILDER.lock() {
        *g = Some(f);
    }
    log_line("frame builder registered (build_matsuri_frame)");
}

fn builder_registered() -> bool {
    BUILDER.lock().map(|g| g.is_some()).unwrap_or(false)
}

/// 幂等初始化: 读配置; 开启时起工作线程。观察者不触发初始化。
pub fn init_once() -> &'static State {
    let state = STATE.get_or_init(State::new);
    reload_config(state, "init");
    state
}

pub fn reload_config(state: &'static State, reason: &str) {
    let (cfg, detail) = load_config();
    let changed = {
        let mut cur = match state.config.lock() {
            Ok(c) => c,
            Err(_) => return,
        };
        let changed = cur.enabled != cfg.enabled;
        *cur = cfg;
        changed
    };
    if let Ok(mut d) = state.config_detail.lock() {
        *d = detail.clone();
    }
    if changed || reason != "status" {
        log_line(&format!(
            "config reload ({reason}) enabled={} client={}/{} detail={}",
            cfg.enabled, CLIENT_VERSION_CODE, CLIENT_VERSION_NAME, detail
        ));
    }
    if cfg.enabled && !state.worker_started.swap(true, Ordering::Relaxed) {
        let _ = queue();
        std::thread::spawn(|| {
            if let Some(s) = STATE.get() {
                worker_loop(s, queue());
            }
        });
        log_line("worker thread started");
    }
    if cfg.enabled {
        // 3.32.11: 单开重启自恢复门禁 (hash 线程 + C1 hook 重试),
        // 不再等用户手动开 /matsuri-on 才 active。
        ensure_gate_for_frame();
    }
}

// ------------------------------------------------------------------ 网页开关
/// GET /matsuri-on 一步开启 (复用 race_capture 网页开关口径):
/// 写 matsuri_frame.json 到 hachimi 文件夹 + 立即重读 + 过共用门禁。
pub fn web_enable() -> String {
    let state = init_once();
    state.runtime_disabled.store(false, Ordering::Relaxed);
    state.consec_failures.store(0, Ordering::Relaxed);
    let wrote = write_sibling_config(CONFIG_NAME, "{\"enabled\":true}\n");
    reload_config(state, "web-matsuri-on");
    ensure_gate_for_frame();
    log_line(&format!(
        "web matsuri-on {wrote} enabled={} gate_ok={} builder={}",
        state.enabled(),
        gate_ok(),
        builder_registered()
    ));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"gate_ok\":{},\"builder_registered\":{},\"wrote\":\"{}\",\
         \"next\":\"open /matsuri/status, check active true, then play scenario 15; frames in hachimi/matsuri + Download/uma_so/matsuri\"}}",
        state.enabled(),
        gate_ok(),
        builder_registered(),
        wrote.replace('"', "\\\"")
    )
}

/// GET /matsuri-off 关闭并持久化 (写 enabled:false)。
pub fn web_disable() -> String {
    let state = init_once();
    let wrote = write_sibling_config(CONFIG_NAME, "{\"enabled\":false}\n");
    reload_config(state, "web-matsuri-off");
    log_line(&format!("web matsuri-off {wrote}"));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"wrote\":\"{}\"}}",
        state.enabled(),
        wrote.replace('"', "\\\"")
    )
}

// ------------------------------------------------------------------ 队列
pub struct Job {
    pub body: Vec<u8>,
    pub captured_at_ms: i64,
}

pub struct Queue {
    inner: Mutex<(VecDeque<Job>, usize)>,
    cond: Condvar,
}

impl Queue {
    pub fn new() -> Self {
        Queue {
            inner: Mutex::new((VecDeque::new(), 0)),
            cond: Condvar::new(),
        }
    }
    pub fn try_push(&self, job: Job) -> bool {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        if g.0.len() >= MAX_QUEUE_ITEMS || g.1 + job.body.len() > MAX_QUEUE_BYTES {
            return false;
        }
        g.1 += job.body.len();
        g.0.push_back(job);
        self.cond.notify_one();
        true
    }
    pub fn depth(&self) -> usize {
        self.inner.lock().map(|g| g.0.len()).unwrap_or(0)
    }
    pub fn pop_timeout(&self, dur: Duration) -> Option<Job> {
        let g = self.inner.lock().ok()?;
        let (mut g, _) = self.cond.wait_timeout(g, dur).ok()?;
        let job = g.0.pop_front()?;
        g.1 = g.1.saturating_sub(job.body.len());
        Some(job)
    }
}

// ------------------------------------------------------------------ hook 观察者
thread_local! {
    static IN_HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 育成响应标记 (只用已证实信封键名, 不猜剧本段字段):
/// data.chara_info + data.*_data_set, 或响应本身即 {festa,baseGame}。
fn is_candidate(data: &[u8]) -> bool {
    (contains_bytes(data, b"chara_info") && contains_bytes(data, b"_data_set"))
        || (contains_bytes(data, b"\"festa\"") && contains_bytes(data, b"\"baseGame\""))
}

/// DecompressResponse 观察者 (ci_patch44 注入, 紧跟 race_capture 观察者):
/// ptr = 解压后 byte[] 返回值, 布局 len@+24, data@+32 (与 race_capture 同)。
/// 未初始化/未开启/门禁不过直接 no-op; 游戏线程只扫描+拷贝+入队。
pub fn on_decompress_response_ptr(ptr: usize) {
    let Some(state) = STATE.get() else { return };
    if ptr == 0 {
        return;
    }
    // 3.32.11: hits 先计数; enabled 但门禁未过时缓存最新候选待补帧。
    let observe = state.active()
        || (state.enabled() && !state.runtime_disabled.load(Ordering::Relaxed));
    if !observe {
        state.hits.fetch_add(1, Ordering::Relaxed);
        return;
    }
    IN_HOOK.with(|flag| {
        if flag.get() {
            return;
        }
        flag.set(true);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            let len = std::ptr::read::<u64>((ptr as *const u8).add(24) as *const u64) as usize;
            state.hits.fetch_add(1, Ordering::Relaxed);
            if len == 0 || len > MAX_SECTION_BYTES {
                state.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let data = std::slice::from_raw_parts((ptr as *const u8).add(32), len);
            if !is_candidate(data) {
                return; // 非育成响应: 只计数不拷贝
            }
            let mut copy = Vec::with_capacity(len);
            for chunk in data.chunks(CHUNK_BYTES) {
                copy.extend_from_slice(chunk);
            }
            let job = Job { body: copy, captured_at_ms: now_ms() };
            if state.active() {
                if queue().try_push(job) {
                    state.candidates.fetch_add(1, Ordering::Relaxed);
                } else {
                    state.note_failure("queue_full");
                }
            } else if let Ok(mut p) = PENDING_JOB.lock() {
                *p = Some(job);
                state.candidates.fetch_add(1, Ordering::Relaxed);
            }
        }));
        if result.is_err() {
            state.note_failure("observer_panic");
        }
        flag.set(false);
    });
}

// ------------------------------------------------------------------ 帧校验
/// 帧校验 (fail-closed): 口径 = FRAME-RECONCILIATION + game6356 138 帧实测。
/// 通过返回 turn; 任一不合返回原因串, 整帧拒绝不写。
pub fn validate_frame(v: &serde_json::Value) -> Result<i64, &'static str> {
    let obj = v.as_object().ok_or("not_object")?;
    let festa = obj.get("festa").and_then(|x| x.as_object()).ok_or("festa_missing")?;
    let base = obj
        .get("baseGame")
        .and_then(|x| x.as_object())
        .ok_or("baseGame_missing")?;
    if base.get("scenarioId").and_then(|x| x.as_i64()) != Some(15) {
        return Err("scenario_not_15");
    }
    let turn = base.get("turn").and_then(|x| x.as_i64()).ok_or("turn_missing")?;
    if !(0..=77).contains(&turn) {
        return Err("turn_out_of_range");
    }
    if base.get("islegal").and_then(|x| x.as_bool()) == Some(false) {
        return Err("islegal_false");
    }
    let acts = festa.get("acts").and_then(|x| x.as_array()).ok_or("acts_missing")?;
    if acts.len() != 5 {
        return Err("acts_not_5");
    }
    let mut seen = [false; 6];
    for a in acts {
        let a = a.as_object().ok_or("act_not_object")?;
        let t = a.get("actType").and_then(|x| x.as_i64()).ok_or("actType_missing")?;
        if !(1..=5).contains(&t) || seen[t as usize] {
            return Err("actType_dup_or_range");
        }
        seen[t as usize] = true;
        if a.get("gauge").and_then(|x| x.as_i64()).is_none() {
            return Err("gauge_missing");
        }
        match a.get("level").and_then(|x| x.as_i64()) {
            Some(l) if l >= 1 => {}
            _ => return Err("level_invalid"),
        }
    }
    if festa.get("maxActLevel").and_then(|x| x.as_i64()) != Some(10) {
        return Err("maxActLevel_not_10");
    }
    if !festa.get("persons").map(|x| x.is_array()).unwrap_or(false) {
        return Err("festa_persons_missing");
    }
    let cards = base.get("cardId").and_then(|x| x.as_array()).ok_or("cardId_missing")?;
    if cards.len() != 6 || cards.iter().any(|c| c.as_i64().map(|n| n <= 0).unwrap_or(true)) {
        return Err("cardId_invalid");
    }
    Ok(turn)
}

/// 只保留 {festa, baseGame} 两段 (剥 notes/error 等附加键) 并脱敏后序列化。
fn frame_text(v: &serde_json::Value) -> Option<String> {
    let obj = v.as_object()?;
    let mut out = serde_json::Map::new();
    out.insert("festa".to_string(), obj.get("festa")?.clone());
    out.insert("baseGame".to_string(), obj.get("baseGame")?.clone());
    let mut value = serde_json::Value::Object(out);
    redact_json_value(&mut value);
    serde_json::to_string(&value).ok()
}

// ------------------------------------------------------------------ 工作线程
fn worker_loop(state: &State, queue: &Queue) {
    loop {
        let job = match queue.pop_timeout(Duration::from_millis(500)) {
            Some(j) => j,
            None => {
                if state.active() {
                    if let Ok(mut p) = PENDING_JOB.lock() {
                        if let Some(j) = p.take() {
                            let _ = queue.try_push(j);
                        }
                    }
                }
                continue;
            }
        };
        if !state.active() {
            continue; // 关生产后队列残留直接丢弃
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            process_job(state, &job);
        }));
        if result.is_err() {
            state.note_failure("worker_panic");
        }
    }
}

fn reject(state: &State, job: &Job, reason: &str, keys: &[String]) {
    state.rejected.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut e) = state.last_error.lock() {
        *e = reason.to_string();
    }
    log_line(&format!(
        "reject {reason} body_len={} body_sha256={} keys={keys:?}",
        job.body.len(),
        sha256_prefix(&job.body)
    ));
    // rejects 只记原因+键名+哈希, 不记值 (首帧对账材料, 不泄账号标识)
    let line = format!(
        "{{\"reason\":\"{}\",\"body_len\":{},\"body_sha256\":\"{}\",\"keys\":{:?},\
         \"client\":\"{}/{}\",\"captured_at_ms\":{}}}",
        reason,
        job.body.len(),
        sha256_prefix(&job.body),
        keys,
        CLIENT_VERSION_CODE,
        CLIENT_VERSION_NAME,
        job.captured_at_ms
    );
    if let Some(dir) = matsuri_dir_candidates(Path::new(SDCARD_ROOT)).first() {
        append_manifest(dir, REJECTS_NAME, &line);
    }
}

fn process_job(state: &State, job: &Job) {
    let keys = top_level_keys(&job.body);
    let Some(value) = body_to_json_value(&job.body) else {
        reject(state, job, "body_parse_failed", &keys);
        return;
    };
    // 路径 A: 响应本身即 {festa,baseGame} 帧 -> 校验后直接写
    if value.get("festa").is_some() && value.get("baseGame").is_some() {
        match validate_frame(&value) {
            Ok(turn) => write_frame(state, job, &value, turn, "direct", &keys),
            Err(r) => reject(state, job, r, &keys),
        }
        return;
    }
    // 路径 B: 育成信封 data.{chara_info,*_data_set} -> 触发既有组装器。
    // 原始字段映射未证实, 不从响应体猜字段; 组装器读活对象 (已实测同源)。
    let data = value.get("data").and_then(|x| x.as_object());
    let is_envelope = data
        .map(|d| {
            d.contains_key("chara_info")
                && d.keys().any(|k| k.ends_with("_data_set"))
        })
        .unwrap_or(false);
    if !is_envelope {
        reject(state, job, "not_training_envelope", &keys);
        return;
    }
    let builder = match BUILDER.lock() {
        Ok(g) => *g,
        Err(_) => None,
    };
    let Some(builder) = builder else {
        reject(state, job, "builder_not_registered", &keys);
        return;
    };
    let mut last_reason = "build_failed";
    for attempt in 0..BUILD_ATTEMPTS {
        std::thread::sleep(Duration::from_millis(if attempt == 0 {
            APPLY_DELAY_MS
        } else {
            RETRY_DELAY_MS
        }));
        if !state.active() {
            return;
        }
        let text = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            builder()
        }));
        let Ok(text) = text else {
            last_reason = "builder_panic";
            continue;
        };
        let Ok(frame) = serde_json::from_str::<serde_json::Value>(&text) else {
            last_reason = "builder_bad_json";
            continue;
        };
        match validate_frame(&frame) {
            Ok(turn) => {
                write_frame(state, job, &frame, turn, "live", &keys);
                return;
            }
            Err(r) => last_reason = r,
        }
    }
    reject(state, job, last_reason, &keys);
}

fn write_frame(
    state: &State,
    job: &Job,
    frame: &serde_json::Value,
    turn: i64,
    source: &str,
    keys: &[String],
) {
    let Some(text) = frame_text(frame) else {
        reject(state, job, "frame_serialize_failed", keys);
        return;
    };
    let hash = sha256_hex(text.as_bytes());
    {
        let mut last = match state.last_frame_hash.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if *last == hash {
            state.deduped.fetch_add(1, Ordering::Relaxed);
            log_line(&format!("deduped turn={turn} sha256={}", &hash[..16]));
            return;
        }
        *last = hash.clone();
    }
    let dirs: Vec<PathBuf> = matsuri_dir_candidates(Path::new(SDCARD_ROOT));
    // seq 全局递增; 文件已存在 (重启后 seq 回绕) 则递增重试, 不覆盖旧帧
    let mut filename = String::new();
    let mut ok_primary = false;
    let mut ok_download = false;
    for _ in 0..100 {
        let seq = state.last_seq.fetch_add(1, Ordering::Relaxed) + 1;
        filename = format!("frame-t{turn}-{seq}.json");
        ok_primary = dirs
            .first()
            .map(|d| write_atomic(d, &filename, &text).is_ok())
            .unwrap_or(false);
        ok_download = dirs
            .get(1)
            .map(|d| write_atomic(d, &filename, &text).is_ok())
            .unwrap_or(false);
        if ok_primary || ok_download {
            break;
        }
        // 两处都失败: 若是 exists 撞名继续递增, 其它 IO 错误也递增有限重试
    }
    if !ok_primary && !ok_download {
        state.note_failure("frame_write_failed");
        reject(state, job, "frame_write_failed", keys);
        return;
    }
    if ok_primary {
        state.written_primary.fetch_add(1, Ordering::Relaxed);
    }
    if ok_download {
        state.written_download.fetch_add(1, Ordering::Relaxed);
    }
    state.written.fetch_add(1, Ordering::Relaxed);
    state.last_turn.store(turn, Ordering::Relaxed);
    state.note_success();
    log_line(&format!(
        "frame written file={filename} turn={turn} source={source} primary={ok_primary} download={ok_download} sha256={}",
        &hash[..16]
    ));
    let line = format!(
        "{{\"file\":\"{}\",\"turn\":{},\"sha256\":\"{}\",\"bytes\":{},\"source\":\"{}\",\
         \"primary\":{},\"download\":{},\"body_sha256\":\"{}\",\"keys\":{:?},\
         \"client\":\"{}/{}\",\"captured_at_ms\":{}}}",
        filename,
        turn,
        &hash[..16],
        text.len(),
        source,
        ok_primary,
        ok_download,
        sha256_prefix(&job.body),
        keys,
        CLIENT_VERSION_CODE,
        CLIENT_VERSION_NAME,
        job.captured_at_ms
    );
    // manifest 跟随成功目录: 优先 hachimi/matsuri, 否则 Download 兜底
    let manifest_dir = if ok_primary { dirs.first() } else { dirs.get(1) };
    if let Some(dir) = manifest_dir {
        append_manifest(dir, MANIFEST_NAME, &line);
    }
}

// ------------------------------------------------------------------ 18765 端点
// 已登记 ENDPOINTS 表 (ci_patch44): /matsuri-on, /matsuri-off, /matsuri/status。
pub fn dispatch(path: &str, _req: &str) -> Option<String> {
    match path {
        "/matsuri-on" => Some(web_enable()),
        "/matsuri-off" => Some(web_disable()),
        "/matsuri/status" | "/matsuri-on/status" => {
            let state = init_once();
            reload_config(state, "status");
            if state.enabled() {
                ensure_gate_for_frame();
            }
            Some(state.status_json(queue().depth()))
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ 自测
// CI 不跑 host test (cdylib + Android 目标), 仅作语义锚点 (同 race_capture)。
#[cfg(test)]
mod tests {
    use super::*;

    fn good_frame() -> serde_json::Value {
        serde_json::json!({
            "festa": {
                "acts": [
                    {"actType":1,"gauge":5,"level":2,"needGauge":5,"adviceId":101,"fusionId":0},
                    {"actType":2,"gauge":5,"level":1,"needGauge":5,"adviceId":401,"fusionId":0},
                    {"actType":3,"gauge":4,"level":1,"needGauge":5,"adviceId":501,"fusionId":0},
                    {"actType":4,"gauge":4,"level":1,"needGauge":5,"adviceId":201,"fusionId":0},
                    {"actType":5,"gauge":2,"level":2,"needGauge":5,"adviceId":301,"fusionId":0}
                ],
                "maxActLevel": 10,
                "persons": [{"targetId":1,"actType":1,"origin":"card"}]
            },
            "baseGame": {
                "scenarioId": 15, "turn": 14, "islegal": true,
                "cardId": [303233,302754,302424,303044,302894,303224]
            },
            "notes": ["festa_dataset_live"]
        })
    }

    #[test]
    fn config_default_off() {
        assert!(!parse_config("{}").enabled);
        assert!(!parse_config("not json").enabled);
        assert!(parse_config(r#"{"enabled":true}"#).enabled);
    }

    #[test]
    fn validate_good_frame() {
        assert_eq!(validate_frame(&good_frame()), Ok(14));
    }

    #[test]
    fn validate_rejects_unproven() {
        let mut f = good_frame();
        f["baseGame"]["scenarioId"] = serde_json::json!(14);
        assert_eq!(validate_frame(&f), Err("scenario_not_15"));
        let mut f = good_frame();
        f["festa"]["acts"] = serde_json::json!([]);
        assert_eq!(validate_frame(&f), Err("acts_not_5"));
        let mut f = good_frame();
        f["baseGame"]["islegal"] = serde_json::json!(false);
        assert_eq!(validate_frame(&f), Err("islegal_false"));
    }

    #[test]
    fn frame_text_strips_notes_and_redacts() {
        let mut f = good_frame();
        f["baseGame"]["viewer_id"] = serde_json::json!(12345);
        let text = frame_text(&f).unwrap();
        assert!(!text.contains("notes"));
        assert!(!text.contains("12345"));
        assert!(text.contains("\"festa\"") && text.contains("\"baseGame\""));
    }

    #[test]
    fn candidate_markers() {
        assert!(is_candidate(b"chara_info single_mode_data_set"));
        assert!(!is_candidate(b"race_scenario"));
    }
}
