// event_reward.rs — 事件奖励运行时采集 (3.32.12, 722/2.34.0)
//
// 只读观察 DecompressResponse 信封: 响应含服务端 DTO
// EventChoiceReward{select_index, gain_param_array[]} /
// EventChoiceRewardGainParam{display_id, effect_value_0..2} 时,
// 递归提取全部选项×参数原样落盘, 每事件一文件。效果语义全在
// display_id 编码, 本模块不猜语义 (motivation/vital/skill_pt 等
// 一律不填, 靠 master single_mode_event_choice_reward 58 行类型表
// 离线对账)。不代选、不发包、不改响应, 只记录用户已触发的数据。
//
// 复用 race_capture/uaf_frame 机制: 共用 so 哈希门禁 (gate_ok)、
// body_to_json_value、redact+verify 脱敏 fail-closed、write_atomic
// 双写 hachimi/event-reward + Download/uma_so/event-reward、
// sibling config 网页开关 /event-reward-on|off|/event-reward/status
// (端口 18765 不增, 18766 不动)。默认关, 连续失败 5 次熔断。
// 未真机验证, 别用主号。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::offsets_722::{CLIENT_VERSION_CODE, CLIENT_VERSION_NAME};
use crate::race_capture::{
    append_manifest, body_to_json_value, contains_bytes, current_pkg, ensure_gate_for_frame,
    gate_ok, now_ms, read_newest_candidate, redact_json_value, sha256_hex, sha256_prefix,
    sibling_config_candidates, top_level_keys, verify_redacted_text, write_atomic,
    write_sibling_config, BREAKER_FAIL_THRESHOLD, CHUNK_BYTES, MAX_SECTION_BYTES, SDCARD_ROOT,
};

#[no_mangle]
pub static URA_EVENT_REWARD_MARKER: [u8; 19] = *b"ura_event_reward_v1";

const CONFIG_NAME: &str = "event_reward.json";
const MANIFEST_NAME: &str = "manifest.jsonl";
const REJECTS_NAME: &str = "rejects.jsonl";
const MAX_QUEUE_ITEMS: usize = 64;
const MAX_QUEUE_BYTES: usize = 32 << 20;
const MAX_DOC_BYTES: usize = 2 << 20;
const MAX_CHOICES: usize = 64;
const MAX_PARAMS_PER_CHOICE: usize = 256;

fn log_line(msg: &str) {
    crate::flog("event_reward", msg);
}

pub fn dir_candidates(sdcard_root: &Path) -> Vec<PathBuf> {
    let pkg = current_pkg();
    vec![
        sdcard_root.join(format!("Android/media/{pkg}/hachimi/event-reward")),
        sdcard_root.join("Download/uma_so/event-reward"),
    ]
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Config {
    pub enabled: bool,
}

pub fn parse_config(text: &str) -> Config {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(map)) => Config {
            enabled: map.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false),
        },
        _ => Config::default(),
    }
}

fn load_config() -> (Config, String) {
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

pub struct State {
    pub config: Mutex<Config>,
    pub config_detail: Mutex<String>,
    pub worker_started: AtomicBool,
    pub runtime_disabled: AtomicBool,
    pub consec_failures: AtomicUsize,
    pub hits: AtomicU64,
    pub candidates: AtomicU64,
    pub written: AtomicU64,
    pub written_primary: AtomicU64,
    pub written_download: AtomicU64,
    pub deduped: AtomicU64,
    pub rejected: AtomicU64,
    pub dropped: AtomicU64,
    pub last_seq: AtomicU64,
    pub last_event_id: AtomicI64,
    pub last_error: Mutex<String>,
    pub last_hash: Mutex<String>,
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
            last_seq: AtomicU64::new(0),
            last_event_id: AtomicI64::new(-1),
            last_error: Mutex::new(String::new()),
            last_hash: Mutex::new(String::new()),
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
            log_line("circuit open: event reward capture auto-disabled");
        }
    }
    fn note_success(&self) {
        self.consec_failures.store(0, Ordering::Relaxed);
    }
    pub fn status_json(&self, queue_depth: usize) -> String {
        let esc = |s: String| s.replace('\\', "\\\\").replace('"', "\\\"");
        let dirs = dir_candidates(Path::new(SDCARD_ROOT));
        format!(
            "{{\"enabled\":{},\"active\":{},\"gate_ok\":{},\"runtime_disabled\":{},\
             \"hits\":{},\"candidates\":{},\"written\":{},\"written_primary\":{},\
             \"written_download\":{},\"deduped\":{},\"rejected\":{},\"dropped\":{},\
             \"queue_depth\":{},\"last_seq\":{},\"last_event_id\":{},\
             \"last_error\":\"{}\",\"client\":\"{}/{}\",\"dirs\":[{}],\
             \"config_detail\":\"{}\"}}",
            self.enabled(),
            self.active(),
            gate_ok(),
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
            self.last_seq.load(Ordering::Relaxed),
            self.last_event_id.load(Ordering::Relaxed),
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
static PENDING_JOB: Mutex<Option<Job>> = Mutex::new(None);
static QUEUE: OnceLock<Queue> = OnceLock::new();

fn queue() -> &'static Queue {
    QUEUE.get_or_init(Queue::new)
}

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
        ensure_gate_for_frame();
    }
}

pub fn web_enable() -> String {
    let state = init_once();
    state.runtime_disabled.store(false, Ordering::Relaxed);
    state.consec_failures.store(0, Ordering::Relaxed);
    let wrote = write_sibling_config(CONFIG_NAME, "{\"enabled\":true}\n");
    reload_config(state, "web-event-reward-on");
    ensure_gate_for_frame();
    log_line(&format!(
        "web event-reward-on {wrote} enabled={} gate_ok={}",
        state.enabled(),
        gate_ok()
    ));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"gate_ok\":{},\"wrote\":\"{}\",\
         \"next\":\"open /event-reward/status, check active true, then play training and trigger story events; files in hachimi/event-reward + Download/uma_so/event-reward\"}}",
        state.enabled(),
        gate_ok(),
        wrote.replace('"', "\\\"")
    )
}

pub fn web_disable() -> String {
    let state = init_once();
    let wrote = write_sibling_config(CONFIG_NAME, "{\"enabled\":false}\n");
    reload_config(state, "web-event-reward-off");
    log_line(&format!("web event-reward-off {wrote}"));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"wrote\":\"{}\"}}",
        state.enabled(),
        wrote.replace('"', "\\\"")
    )
}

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

thread_local! {
    static IN_HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 候选标记: 服务端 DTO 键 gain_param_array (722 Gallop.EventChoiceReward
/// 实物字段名)。无此键的响应只计数不拷贝。
fn is_candidate(data: &[u8]) -> bool {
    contains_bytes(data, b"gain_param_array")
}

/// DecompressResponse 观察者 (ci_patch47 注入, 紧跟 uaf_frame 观察者):
/// ptr = 解压后 byte[], len@+24, data@+32。未开启直接 no-op;
/// 门禁未过时缓存最新候选待补写 (同 uaf_frame 3.32.11 口径)。
pub fn on_decompress_response_ptr(ptr: usize) {
    let Some(state) = STATE.get() else { return };
    if ptr == 0 {
        return;
    }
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
                return;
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

// ------------------------------------------------------------------ 提取
fn get_i64(v: &serde_json::Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

/// 递归收集全部 {select_index, gain_param_array} 选项对象 (DTO 全字段
/// 原样保留在 raw, 结构化只抽 display_id/effect_values 不猜语义)。
/// 形态异常 (超限/类型不合) 整事件拒绝, 不写假数据。
pub fn collect_choices(
    v: &serde_json::Value,
    depth: usize,
    out: &mut Vec<serde_json::Value>,
) -> Result<(), &'static str> {
    if depth > 24 {
        return Err("nesting_too_deep");
    }
    match v {
        serde_json::Value::Object(map) => {
            if let Some(params) = map.get("gain_param_array") {
                let select_index = map
                    .get("select_index")
                    .and_then(|x| x.as_i64())
                    .ok_or("select_index_missing")?;
                let arr = params.as_array().ok_or("gain_param_array_not_array")?;
                if arr.len() > MAX_PARAMS_PER_CHOICE {
                    return Err("gain_param_array_too_large");
                }
                let mut gain_params = Vec::new();
                for p in arr {
                    let display_id =
                        get_i64(p, "display_id").ok_or("display_id_missing")?;
                    let ev = [
                        get_i64(p, "effect_value_0").ok_or("effect_value_0_missing")?,
                        get_i64(p, "effect_value_1").ok_or("effect_value_1_missing")?,
                        get_i64(p, "effect_value_2").ok_or("effect_value_2_missing")?,
                    ];
                    gain_params.push(serde_json::json!({
                        "display_id": display_id,
                        "effect_values": ev,
                    }));
                }
                out.push(serde_json::json!({
                    "select_index": select_index,
                    "gain_params": gain_params,
                    "raw": v.clone(),
                }));
                if out.len() > MAX_CHOICES {
                    return Err("too_many_choices");
                }
                return Ok(());
            }
            for child in map.values() {
                collect_choices(child, depth + 1, out)?;
            }
            Ok(())
        }
        serde_json::Value::Array(arr) => {
            for child in arr {
                collect_choices(child, depth + 1, out)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// 上下文键首个整数命中 (story/event/turn/scenario), 取不到为 null 不编造。
fn find_context(v: &serde_json::Value, key: &str, depth: usize) -> Option<i64> {
    if depth > 24 {
        return None;
    }
    match v {
        serde_json::Value::Object(map) => {
            if let Some(n) = map.get(key).and_then(|x| x.as_i64()) {
                return Some(n);
            }
            for child in map.values() {
                if let Some(n) = find_context(child, key, depth + 1) {
                    return Some(n);
                }
            }
            None
        }
        serde_json::Value::Array(arr) => {
            for child in arr {
                if let Some(n) = find_context(child, key, depth + 1) {
                    return Some(n);
                }
            }
            None
        }
        _ => None,
    }
}

pub fn build_doc(
    value: &serde_json::Value,
    captured_at_ms: i64,
) -> Result<serde_json::Value, &'static str> {
    let mut choices = Vec::new();
    collect_choices(value, 0, &mut choices)?;
    if choices.is_empty() {
        return Err("no_choices_found");
    }
    choices.sort_by_key(|c| c.get("select_index").and_then(|x| x.as_i64()).unwrap_or(0));
    Ok(serde_json::json!({
        "schema": 1,
        "kind": "event_reward",
        "captured_at_ms": captured_at_ms,
        "client": {"versionName": CLIENT_VERSION_NAME, "versionCode": CLIENT_VERSION_CODE},
        "scenario_id": find_context(value, "scenario_id", 0),
        "turn": find_context(value, "turn", 0),
        "story_id": find_context(value, "story_id", 0),
        "event_id": find_context(value, "event_id", 0),
        "choices": choices,
        "note": "display_id semantics not guessed; map via master single_mode_event_choice_reward offline",
    }))
}

fn doc_text(doc: &serde_json::Value) -> Option<String> {
    let mut value = doc.clone();
    redact_json_value(&mut value);
    let text = serde_json::to_string(&value).ok()?;
    if text.len() > MAX_DOC_BYTES || !verify_redacted_text(&text) {
        return None;
    }
    Some(text)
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
            continue;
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
    let line = format!(
        "{{\"reason\":\"{}\",\"body_len\":{},\"body_sha256\":\"{}\",\"keys\":{:?},\
         \"client\":\"{}/{}\",\"captured_at_ms\":{}}}",
        reason.replace('"', "'"),
        job.body.len(),
        sha256_prefix(&job.body),
        keys,
        CLIENT_VERSION_CODE,
        CLIENT_VERSION_NAME,
        job.captured_at_ms
    );
    if let Some(dir) = dir_candidates(Path::new(SDCARD_ROOT)).first() {
        append_manifest(dir, REJECTS_NAME, &line);
    }
}

fn process_job(state: &State, job: &Job) {
    let keys = top_level_keys(&job.body);
    let Some(value) = body_to_json_value(&job.body) else {
        reject(state, job, "body_parse_failed", &keys);
        return;
    };
    let doc = match build_doc(&value, job.captured_at_ms) {
        Ok(d) => d,
        Err(r) => {
            reject(state, job, r, &keys);
            return;
        }
    };
    let Some(text) = doc_text(&doc) else {
        state.note_failure("redact_verify_failed");
        reject(state, job, "redact_verify_failed", &keys);
        return;
    };
    let hash = sha256_hex(text.as_bytes());
    {
        let mut last = match state.last_hash.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if *last == hash {
            state.deduped.fetch_add(1, Ordering::Relaxed);
            log_line(&format!("deduped sha256={}", &hash[..16]));
            return;
        }
        *last = hash.clone();
    }
    let event_id = doc.get("event_id").and_then(|x| x.as_i64()).unwrap_or(-1);
    let turn = doc.get("turn").and_then(|x| x.as_i64());
    let dirs = dir_candidates(Path::new(SDCARD_ROOT));
    let mut filename = String::new();
    let mut ok_primary = false;
    let mut ok_download = false;
    for _ in 0..100 {
        let seq = state.last_seq.fetch_add(1, Ordering::Relaxed) + 1;
        filename = match turn {
            Some(t) => format!("event-reward-t{t}-{seq}.json"),
            None => format!("event-reward-{seq}.json"),
        };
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
    }
    if !ok_primary && !ok_download {
        state.note_failure("write_failed");
        reject(state, job, "write_failed", &keys);
        return;
    }
    if ok_primary {
        state.written_primary.fetch_add(1, Ordering::Relaxed);
    }
    if ok_download {
        state.written_download.fetch_add(1, Ordering::Relaxed);
    }
    state.written.fetch_add(1, Ordering::Relaxed);
    state.last_event_id.store(event_id, Ordering::Relaxed);
    state.note_success();
    let n_choices = doc
        .get("choices")
        .and_then(|x| x.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    log_line(&format!(
        "written file={filename} event_id={event_id} choices={n_choices} primary={ok_primary} download={ok_download} sha256={}",
        &hash[..16]
    ));
    let line = format!(
        "{{\"file\":\"{}\",\"event_id\":{},\"turn\":{},\"choices\":{},\"sha256\":\"{}\",\
         \"bytes\":{},\"primary\":{},\"download\":{},\"body_sha256\":\"{}\",\"keys\":{:?},\
         \"client\":\"{}/{}\",\"captured_at_ms\":{}}}",
        filename,
        event_id,
        turn.map(|t| t.to_string()).unwrap_or_else(|| "null".to_string()),
        n_choices,
        &hash[..16],
        text.len(),
        ok_primary,
        ok_download,
        sha256_prefix(&job.body),
        keys,
        CLIENT_VERSION_CODE,
        CLIENT_VERSION_NAME,
        job.captured_at_ms
    );
    let manifest_dir = if ok_primary { dirs.first() } else { dirs.get(1) };
    if let Some(dir) = manifest_dir {
        append_manifest(dir, MANIFEST_NAME, &line);
    }
}

// ------------------------------------------------------------------ 18765 端点
pub fn dispatch(path: &str, _req: &str) -> Option<String> {
    match path {
        "/event-reward-on" => Some(web_enable()),
        "/event-reward-off" => Some(web_disable()),
        "/event-reward/status" | "/event-reward-on/status" => {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_default_off() {
        assert!(!parse_config("{}").enabled);
        assert!(!parse_config("not json").enabled);
        assert!(parse_config(r#"{"enabled":true}"#).enabled);
    }

    #[test]
    fn build_doc_extracts_choices() {
        let v = serde_json::json!({"data": {
            "story_id": 123, "turn": 10,
            "choice_reward_array": [
                {"select_index": 1, "gain_param_array": [
                    {"display_id": 20, "effect_value_0": 1, "effect_value_1": 0, "effect_value_2": 0}]},
                {"select_index": 0, "gain_param_array": [
                    {"display_id": 10, "effect_value_0": 30, "effect_value_1": 0, "effect_value_2": 0}]}
            ]}});
        let doc = build_doc(&v, 1).unwrap();
        assert_eq!(doc["story_id"], 123);
        assert_eq!(doc["choices"][0]["select_index"], 0);
        assert_eq!(doc["choices"][0]["gain_params"][0]["display_id"], 10);
        assert!(doc_text(&doc).is_some());
    }

    #[test]
    fn build_doc_rejects_empty() {
        assert_eq!(
            build_doc(&serde_json::json!({"data": {}}), 1).err().unwrap(),
            "no_choices_found"
        );
    }

    #[test]
    fn candidate_marker() {
        assert!(is_candidate(b"{\"gain_param_array\":[]}"));
        assert!(!is_candidate(b"race_scenario"));
    }
}
