// uaf_frame.rs — UAF (scenario 7 / Sport) 育成帧生产者 (3.32.10, 722/2.34.0)
//
// 目标: 把 UAF 引擎帧原子写到约定目录, 供同机 UAF 手机版 App 盯目录
// 读帧 (文件桥, 不用 18765 传帧、不联网)。帧协议见 uma-uaf-mobile
// README 与上游 LaplaceTor/umaai-uaf 在线帧扩展段 (键名待真机核对)。
// 方案/对账见 docs/UAF-FRAME.md。未真机验证, 别用主号。
//
// 与 matsuri_frame (scenario 15) 的区别: UAF 没有既有活对象组装器
// build_uaf_frame 可复用, 本生产者直接解析 DecompressResponse 信封:
//   data.chara_info (SingleModeChara, 含 scenario_id/turn/五维/支援卡)
//   + data.sport_data_set (SingleModeSportDataSet, 722 反编译实物)
//   + data.home_info (SingleModeHomeInfo, 可选)
// Load/Start 响应 chara_info/home_info 嵌在 single_mode_load_common /
// single_mode_start_common 下, 同样识别。
//
// 映射纪律 (不猜不编, fail-closed):
//   * 只映射有实物证据的键: chara_info 同名字段 -> baseGame;
//     sport command_id 21xx/22xx/23xx -> 颜色 1/2/3、槽位 target 1..=5
//     (master single_mode_sport_sport_type 全表实物: 2101..2305);
//     training_array[15].sport_rank -> uaf_trainingLevel (色优先序,
//     与引擎 restore.rs levels[c*5+t] 一致);
//     home/sport command_info_array 的当前槽 command_id ->
//     uaf_trainingColor[5]; competition_result_array (compe_type 1..=5
//     与 master single_mode_sport_competition 顺序一致) 的
//     win_command_id_array -> uaf_winHistory[75];
//     item_id_array 中 id=6 的个数 -> uaf_xiangtanRemain
//     (722: 咨询道具 AVAILABLE_ITEM_ID=6, 每份一次)。
//   * 3.32.10 首帧对账后补映射 (真机 frame-t1-5 + App 日志):
//     personDistribution=home 当前五槽 training_partner_array
//     (1..=6 卡组位转 0..=5, 102/103/111 非卡编码, 未知 id 不映射);
//     buffActivated=三色等级总和/50 档, buffNum=effected_stance_array
//     按 stance_id 百位 genre 汇总 remain_count (master stance 实物);
//     lianghua=evaluation story_step/is_outing (无凉花卡 0/0);
//     rankGainIncreased=上回合未训练, 跨帧比较 turn/等级, 中途首帧
//     无证据不映射; persons=evaluation 羁绊 + tips partner hint。
//     原始段仍保留 raw_scenario 供对账, missing 逐帧明示。
//   * 缺关键段整帧拒绝不写假帧: chara_info/sport_data_set 缺失、
//     scenario_id!=7、turn 越界、support_card_array 非 6 张、
//     training_array 非 15 项全覆盖、颜色来源冲突、脱敏复核不过。
//     拒绝只记 rejects.jsonl (原因+顶层键名+哈希前缀, 不记值) 与
//     status.last_error。
//
// 复用 race_capture 机制 (同 matsuri_frame): 共用 so 哈希门禁 + C1
// hook 登记 (gate_ok)、body_to_json_value 解析、redact_json_value +
// verify_redacted_text 脱敏 fail-closed、write_atomic 原子双写、
// sibling config 网页开关。双写 hachimi/uaf + Download/uma_so/uaf,
// 文件名 frame-t{turn}-{seq}.json。开关 /uaf-on|/uaf-off|/uaf/status
// 与 /matsuri-on 分开 (配置 uaf_frame.json 独立), 端口仍 18765 只绑
// 本机, 不增端口 (18766 不动)。默认关, 连续失败 5 次熔断。
// 日志只打计数/键名/哈希前缀, 不打帧内容。

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::offsets_722::{CLIENT_VERSION_CODE, CLIENT_VERSION_NAME};
use crate::race_capture::{
    append_manifest, body_to_json_value, contains_bytes, current_pkg, gate_ok, now_ms,
    redact_json_value, sha256_hex, sha256_prefix,
    ensure_gate_for_frame, read_newest_candidate, sibling_config_candidates, top_level_keys,
    verify_redacted_text, write_atomic,
    write_sibling_config, BREAKER_FAIL_THRESHOLD, CHUNK_BYTES, MAX_SECTION_BYTES, SDCARD_ROOT,
};

/// 编译产物哨兵: CI 在 .so 中检查, 确认 uaf_frame 真被链入。
#[no_mangle]
pub static URA_UAF_FRAME_MARKER: [u8; 17] = *b"ura_uaf_frame_v1\0";

const CONFIG_NAME: &str = "uaf_frame.json";
const MANIFEST_NAME: &str = "manifest.jsonl";
const REJECTS_NAME: &str = "rejects.jsonl";
const MAX_QUEUE_ITEMS: usize = 64;
const MAX_QUEUE_BYTES: usize = 32 << 20;
const MAX_FRAME_BYTES: usize = 2 << 20;
/// 咨询道具 id (722 SingleModeScenarioSportDefine AVAILABLE_ITEM_ID=6)。
const XIANGTAN_ITEM_ID: i64 = 6;
/// 3.32.10 起缺段按实物逐项派生, 派生不了的进 missing 明示。

fn log_line(msg: &str) {
    crate::flog("uaf_frame", msg);
}

/// UAF 帧双写目录 (复用 matsuri 目录口径): hachimi/uaf 优先 +
/// Download/uma_so/uaf 双写兜底, 两处都尝试, 任一成功即算落盘。
pub fn uaf_dir_candidates(sdcard_root: &Path) -> Vec<PathBuf> {
    let pkg = current_pkg();
    vec![
        sdcard_root.join(format!("Android/media/{pkg}/hachimi/uaf")),
        sdcard_root.join("Download/uma_so/uaf"),
    ]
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
    pub candidates: AtomicU64, // 含 sport_data_set/直帧标记并入队
    pub written: AtomicU64,    // 成功落盘帧数 (任一目录成功)
    pub written_primary: AtomicU64,
    pub written_download: AtomicU64,
    pub written_scenario_7: AtomicU64,
    pub deduped: AtomicU64,
    pub rejected: AtomicU64,
    pub dropped: AtomicU64,
    pub last_turn: AtomicI64,
    pub last_seq: AtomicU64,
    pub last_scenario_id: AtomicI64,
    pub last_error: Mutex<String>,
    pub last_mapped: Mutex<String>,
    pub last_missing: Mutex<String>,
    pub last_frame_hash: Mutex<String>,
    /// 跨帧 rankGain 证据: (turn, 三色等级, 该帧 rankGain)
    pub prev_frame: Mutex<Option<(i64, [i64; 15], Option<bool>)>>,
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
            written_scenario_7: AtomicU64::new(0),
            deduped: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            last_turn: AtomicI64::new(-1),
            last_seq: AtomicU64::new(0),
            last_scenario_id: AtomicI64::new(-1),
            last_error: Mutex::new(String::new()),
            last_mapped: Mutex::new(String::new()),
            last_missing: Mutex::new(String::new()),
            last_frame_hash: Mutex::new(String::new()),
            prev_frame: Mutex::new(None),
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
            log_line("circuit open: uaf frame producer auto-disabled");
        }
    }
    fn note_success(&self) {
        self.consec_failures.store(0, Ordering::Relaxed);
    }
    pub fn status_json(&self, queue_depth: usize) -> String {
        let esc = |s: String| s.replace('\\', "\\\\").replace('"', "\\\"");
        let dirs = uaf_dir_candidates(Path::new(SDCARD_ROOT));
        format!(
            "{{\"enabled\":{},\"active\":{},\"gate_ok\":{},\"scenario_id\":7,\
             \"runtime_disabled\":{},\"hits\":{},\"candidates\":{},\"written\":{},\
             \"written_primary\":{},\"written_download\":{},\"written_scenario_7\":{},\
             \"deduped\":{},\"rejected\":{},\"dropped\":{},\"queue_depth\":{},\
             \"last_turn\":{},\"last_seq\":{},\"last_scenario_id\":{},\
             \"last_error\":\"{}\",\"last_mapped\":\"{}\",\"last_missing\":\"{}\",\
             \"client\":\"{}/{}\",\"dirs\":[{}],\"config_detail\":\"{}\"}}",
            self.enabled(),
            self.active(),
            gate_ok(),
            self.runtime_disabled.load(Ordering::Relaxed),
            self.hits.load(Ordering::Relaxed),
            self.candidates.load(Ordering::Relaxed),
            self.written.load(Ordering::Relaxed),
            self.written_primary.load(Ordering::Relaxed),
            self.written_download.load(Ordering::Relaxed),
            self.written_scenario_7.load(Ordering::Relaxed),
            self.deduped.load(Ordering::Relaxed),
            self.rejected.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
            queue_depth,
            self.last_turn.load(Ordering::Relaxed),
            self.last_seq.load(Ordering::Relaxed),
            self.last_scenario_id.load(Ordering::Relaxed),
            esc(self.last_error.lock().map(|e| e.clone()).unwrap_or_default()),
            esc(self.last_mapped.lock().map(|e| e.clone()).unwrap_or_default()),
            esc(self.last_missing.lock().map(|e| e.clone()).unwrap_or_default()),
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

fn queue() -> &'static Queue {
    QUEUE.get_or_init(Queue::new)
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
        // 不再等用户手动开 /uaf-on 才 active。
        ensure_gate_for_frame();
    }
}

// ------------------------------------------------------------------ 网页开关
/// GET /uaf-on 一步开启 (与 /matsuri-on 分开, 配置独立):
/// 写 uaf_frame.json 到 hachimi 文件夹 + 立即重读 + 过共用门禁。
pub fn web_enable() -> String {
    let state = init_once();
    state.runtime_disabled.store(false, Ordering::Relaxed);
    state.consec_failures.store(0, Ordering::Relaxed);
    let wrote = write_sibling_config(CONFIG_NAME, "{\"enabled\":true}\n");
    reload_config(state, "web-uaf-on");
    // 共用 C1 sniff 安装重试 (函数名带 matsuri 是历史命名, 机制共用)。
    ensure_gate_for_frame();
    log_line(&format!(
        "web uaf-on {wrote} enabled={} gate_ok={}",
        state.enabled(),
        gate_ok()
    ));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"gate_ok\":{},\"wrote\":\"{}\",\
         \"next\":\"open /uaf/status, check active true, then play UAF scenario 7; frames in hachimi/uaf + Download/uma_so/uaf\"}}",
        state.enabled(),
        gate_ok(),
        wrote.replace('"', "\\\"")
    )
}

/// GET /uaf-off 关闭并持久化 (写 enabled:false)。
pub fn web_disable() -> String {
    let state = init_once();
    let wrote = write_sibling_config(CONFIG_NAME, "{\"enabled\":false}\n");
    reload_config(state, "web-uaf-off");
    log_line(&format!("web uaf-off {wrote}"));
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

/// UAF 响应标记: sport_data_set 为 UAF 独有数据集键 (722 实物);
/// 或响应本身即引擎帧 {baseGame, uaf_*}。其余响应只计数不拷贝。
fn is_candidate(data: &[u8]) -> bool {
    contains_bytes(data, b"sport_data_set")
        || (contains_bytes(data, b"\"baseGame\"") && contains_bytes(data, b"uaf_trainingColor"))
}

/// DecompressResponse 观察者 (ci_patch45 注入, 紧跟 matsuri_frame 观察者):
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
                return; // 非 UAF 响应: 只计数不拷贝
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

// ------------------------------------------------------------------ 帧组装
fn get_i64(v: &serde_json::Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

/// sport command_id -> (颜色 1..=3, 槽位 target 1..=5)。
/// master single_mode_sport_sport_type 全表: 2101..2105 颜色1,
/// 2201..2205 颜色2, 2301..2305 颜色3, target_type = 个位 1速2耐3力4根5智。
fn sport_command(command_id: i64) -> Option<(i64, i64)> {
    let color = command_id / 100 - 20;
    let target = command_id % 100;
    if (1..=3).contains(&color) && (1..=5).contains(&target) {
        Some((color, target))
    } else {
        None
    }
}

pub struct Assembled {
    pub frame: serde_json::Value,
    pub turn: i64,
    pub levels: [i64; 15],
    pub mapped: Vec<&'static str>,
    pub missing: Vec<&'static str>,
}

/// 从育成信封组装 UAF 帧。关键段缺失/形态不合返回 Err(原因), 整帧拒绝;
/// 未证实键不映射, 原始段进 raw_scenario, missing 明示。
pub fn assemble_frame(
    chara: &serde_json::Value,
    sport: &serde_json::Value,
    home: Option<&serde_json::Value>,
    rank_gain: Option<bool>,
) -> Result<Assembled, String> {
    let scenario_id = get_i64(chara, "scenario_id").ok_or("scenario_id_missing")?;
    if scenario_id != 7 {
        return Err(format!("scenario_not_7:{scenario_id}"));
    }
    let turn = get_i64(chara, "turn").ok_or("turn_missing")?;
    if !(0..=77).contains(&turn) {
        return Err("turn_out_of_range".to_string());
    }
    // baseGame: 只映射 chara_info 同名/同义实物字段, 缺任一关键字段拒绝。
    let req = |key: &str| -> Result<i64, String> {
        get_i64(chara, key).ok_or_else(|| format!("chara_field_missing:{key}"))
    };
    let cards_raw = chara
        .get("support_card_array")
        .and_then(|x| x.as_array())
        .ok_or("support_card_array_missing")?;
    if cards_raw.len() != 6 {
        return Err("cardId_not_6".to_string());
    }
    let mut cards: Vec<(i64, i64)> = Vec::new();
    for c in cards_raw {
        let pos = get_i64(c, "position").ok_or("support_card_position_missing")?;
        let id = get_i64(c, "support_card_id").ok_or("support_card_id_missing")?;
        if id <= 0 {
            return Err("cardId_invalid".to_string());
        }
        cards.push((pos, id));
    }
    cards.sort_by_key(|(pos, _)| *pos);
    let card_ids: Vec<i64> = cards.iter().map(|(_, id)| *id).collect();
    let base = serde_json::json!({
        "scenarioId": 7,
        "umaId": req("card_id")?,
        "turn": turn,
        "vital": req("vital")?,
        "maxVital": req("max_vital")?,
        "motivation": req("motivation")?,
        // 五维序 速/耐/力/根/智 (target_type 1..=5 同序)
        "fiveStatus": [req("speed")?, req("stamina")?, req("power")?, req("guts")?, req("wiz")?],
        "fiveStatusLimit": [
            req("max_speed")?, req("max_stamina")?, req("max_power")?,
            req("max_guts")?, req("max_wiz")?
        ],
        "skillPt": req("skill_point")?,
        "playing_state": req("playing_state")?,
        "cardId": card_ids,
    });

    let mut frame = serde_json::Map::new();
    frame.insert("baseGame".to_string(), base);
    let mut mapped: Vec<&'static str> = vec!["baseGame"];
    let mut missing: Vec<&'static str> = Vec::new();

    // uaf_trainingLevel[15]: training_array 须 15 项全覆盖三色×五槽。
    let training = sport
        .get("training_array")
        .and_then(|x| x.as_array())
        .ok_or("training_array_missing")?;
    if training.len() != 15 {
        return Err("training_array_not_15".to_string());
    }
    let mut levels: [Option<i64>; 15] = [None; 15];
    for t in training {
        let cid = get_i64(t, "command_id").ok_or("training_command_id_missing")?;
        let rank = get_i64(t, "sport_rank").ok_or("sport_rank_missing")?;
        let (color, target) = sport_command(cid).ok_or("training_command_id_invalid")?;
        if !(0..=100).contains(&rank) {
            return Err("sport_rank_out_of_range".to_string());
        }
        let idx = ((color - 1) * 5 + (target - 1)) as usize;
        if levels[idx].is_some() {
            return Err("training_array_dup".to_string());
        }
        levels[idx] = Some(rank);
    }
    if levels.iter().any(|x| x.is_none()) {
        return Err("training_array_incomplete".to_string());
    }
    frame.insert(
        "uaf_trainingLevel".to_string(),
        serde_json::json!(levels.iter().map(|x| (*x).unwrap_or(0)).collect::<Vec<_>>()),
    );
    mapped.push("uaf_trainingLevel");

    // uaf_trainingColor[5]: 当前槽颜色, home/sport 两处 command_info
    // 交叉核对, 冲突拒绝; 覆盖不满 5 槽则不映射 (进 missing, 留 raw)。
    let mut colors: [Option<i64>; 5] = [None; 5];
    let mut color_conflict = false;
    let mut scan_colors = |arr: Option<&Vec<serde_json::Value>>| {
        if let Some(arr) = arr {
            for item in arr {
                if let Some(cid) = get_i64(item, "command_id") {
                    if let Some((color, target)) = sport_command(cid) {
                        let slot = (target - 1) as usize;
                        match colors[slot] {
                            None => colors[slot] = Some(color),
                            Some(prev) if prev != color => color_conflict = true,
                            _ => {}
                        }
                    }
                }
            }
        }
    };
    scan_colors(
        home.and_then(|h| h.get("command_info_array"))
            .and_then(|x| x.as_array()),
    );
    scan_colors(sport.get("command_info_array").and_then(|x| x.as_array()));
    if color_conflict {
        return Err("training_color_source_conflict".to_string());
    }
    if colors.iter().all(|x| x.is_some()) {
        frame.insert(
            "uaf_trainingColor".to_string(),
            serde_json::json!(colors.iter().map(|x| (*x).unwrap_or(0)).collect::<Vec<_>>()),
        );
        mapped.push("uaf_trainingColor");
    } else {
        missing.push("uaf_trainingColor");
    }

    // uaf_winHistory[75]: competition_result_array 在场才映射;
    // compe_type 1..=5 = 五届顺序, win_command_id_array 标胜。
    match sport.get("competition_result_array").and_then(|x| x.as_array()) {
        Some(results) => {
            let mut history = vec![0i64; 75];
            let mut seen_compe = [false; 5];
            for r in results {
                let compe = get_i64(r, "compe_type").ok_or("compe_type_missing")?;
                if !(1..=5).contains(&compe) || seen_compe[(compe - 1) as usize] {
                    return Err("compe_type_invalid_or_dup".to_string());
                }
                seen_compe[(compe - 1) as usize] = true;
                let wins = r
                    .get("win_command_id_array")
                    .and_then(|x| x.as_array())
                    .ok_or("win_command_id_array_missing")?;
                for w in wins {
                    let cid = w.as_i64().ok_or("win_command_id_invalid")?;
                    let (color, target) =
                        sport_command(cid).ok_or("win_command_id_invalid")?;
                    history[((compe - 1) * 15 + (color - 1) * 5 + (target - 1)) as usize] = 1;
                }
            }
            frame.insert("uaf_winHistory".to_string(), serde_json::json!(history));
            mapped.push("uaf_winHistory");
        }
        None => missing.push("uaf_winHistory"),
    }

    // uaf_xiangtanRemain: item_id_array 中咨询道具 id=6 的个数。
    match sport.get("item_id_array").and_then(|x| x.as_array()) {
        Some(items) => {
            let remain = items.iter().filter(|x| x.as_i64() == Some(XIANGTAN_ITEM_ID)).count();
            if remain > 3 {
                return Err("xiangtan_out_of_range".to_string());
            }
            frame.insert(
                "uaf_xiangtanRemain".to_string(),
                serde_json::json!(remain as i64),
            );
            mapped.push("uaf_xiangtanRemain");
        }
        None => missing.push("uaf_xiangtanRemain"),
    }


    // 3.32.10 首帧对账补映射（见文件头口径；派生不了进 missing）
    let level_vals: [i64; 15] = levels.map(|x| x.unwrap_or(0));
    {
        let act: Vec<i64> = (0..3)
            .map(|c| (level_vals[c * 5..c * 5 + 5].iter().sum::<i64>() / 50).min(10))
            .collect();
        frame.insert("uaf_buffActivated".into(), serde_json::json!(act));
        mapped.push("uaf_buffActivated");
    }
    match sport.get("effected_stance_array").and_then(|x| x.as_array()) {
        Some(stances) => {
            let mut num = [0i64; 3];
            let mut ok = true;
            for st in stances {
                match (get_i64(st, "stance_id"), get_i64(st, "remain_count")) {
                    (Some(id), Some(remain))
                        if (1..=3).contains(&(id / 100))
                            && (1..=10).contains(&(id % 100))
                            && remain >= 0 =>
                    {
                        num[(id / 100 - 1) as usize] += remain;
                    }
                    _ => { ok = false; break; }
                }
            }
            if ok {
                frame.insert("uaf_buffNum".into(), serde_json::json!(num));
                mapped.push("uaf_buffNum");
            } else { missing.push("uaf_buffNum"); }
        }
        None => missing.push("uaf_buffNum"),
    }
    // personDistribution + persons hint
    let home_cmds: Vec<serde_json::Value> = home
        .and_then(|h| h.get("command_info_array"))
        .and_then(|x| x.as_array()).cloned().unwrap_or_default();
    {
        let mut rows: [Option<Vec<i64>>; 5] = Default::default();
        let mut ok = true;
        for item in &home_cmds {
            let Some(cid) = get_i64(item, "command_id") else { continue };
            let Some((_, target)) = sport_command(cid) else { continue };
            let Some(partners) = item.get("training_partner_array").and_then(|x| x.as_array())
            else { ok = false; break };
            let mut row = Vec::new();
            for pid in partners {
                match pid.as_i64() {
                    Some(1..=6) => row.push(pid.as_i64().unwrap() - 1),
                    Some(102) | Some(103) | Some(111) => row.push(pid.as_i64().unwrap()),
                    _ => { ok = false; break; }
                }
            }
            if !ok { break; }
            rows[(target - 1) as usize] = Some(row);
        }
        if ok && rows.iter().all(Option::is_some) {
            frame.insert("personDistribution".into(),
                serde_json::json!(rows.into_iter().map(Option::unwrap).collect::<Vec<_>>()));
            mapped.push("personDistribution");
        } else { missing.push("personDistribution"); }
    }
    let evals: Vec<serde_json::Value> = chara.get("evaluation_info_array")
        .and_then(|x| x.as_array()).cloned().unwrap_or_default();
    {
        let pos = card_ids.iter().position(|id| *id == 30188 || *id == 10104);
        let (used, stage) = match pos {
            None => (0, 0),
            Some(i) => match evals.iter().find(|e| get_i64(e, "target_id") == Some(i as i64 + 1)) {
                Some(ev) => {
                    let used = get_i64(ev, "story_step").unwrap_or(-1);
                    let outing = get_i64(ev, "is_outing").unwrap_or(0);
                    (used, if used > 0 || outing != 0 { 2 } else { 0 })
                }
                None => (-1, -1),
            },
        };
        if (0..=5).contains(&used) {
            frame.insert("lianghua_outgoingUsed".into(), serde_json::json!(used));
            frame.insert("lianghua_outgoingStage".into(), serde_json::json!(stage));
            mapped.push("lianghua_outgoingUsed");
            mapped.push("lianghua_outgoingStage");
        } else {
            missing.push("lianghua_outgoingUsed");
            missing.push("lianghua_outgoingStage");
        }
    }
    match rank_gain.or(if turn <= 1 { Some(false) } else { None }) {
        Some(flag) => {
            frame.insert("uaf_rankGainIncreased".into(), serde_json::json!(flag));
            mapped.push("uaf_rankGainIncreased");
        }
        None => missing.push("uaf_rankGainIncreased"),
    }
    if !evals.is_empty() {
        let mut hints = [false; 6];
        for item in &home_cmds {
            if let Some(tips) = item.get("tips_event_partner_array").and_then(|x| x.as_array()) {
                for pid in tips {
                    if let Some(1..=6) = pid.as_i64() {
                        hints[(pid.as_i64().unwrap() - 1) as usize] = true;
                    }
                }
            }
        }
        let persons: Vec<serde_json::Value> = (1..=6i64).map(|target| {
            let friendship = evals.iter()
                .find(|e| get_i64(e, "target_id") == Some(target))
                .and_then(|e| get_i64(e, "evaluation")).unwrap_or(0);
            serde_json::json!({"friendship": friendship,
                "is_hint": hints[(target - 1) as usize]})
        }).collect();
        frame.insert("persons".into(), serde_json::json!(persons));
        mapped.push("persons");
    }
    // 原始段保留 raw_scenario 供对账。
    let mut raw = serde_json::Map::new();
    raw.insert("sport_data_set".to_string(), sport.clone());
    if let Some(h) = home {
        raw.insert("home_info".to_string(), h.clone());
    }
    let mut raw_chara = serde_json::Map::new();
    for key in [
        "evaluation_info_array",
        "guest_outing_info_array",
        "training_level_info_array",
        "chara_effect_id_array",
        "skill_tips_array",
        "support_card_array",
    ] {
        if let Some(v) = chara.get(key) {
            raw_chara.insert(key.to_string(), v.clone());
        }
    }
    raw.insert("chara_subset".to_string(), serde_json::Value::Object(raw_chara));
    frame.insert("raw_scenario".to_string(), serde_json::Value::Object(raw));

    Ok(Assembled {
        frame: serde_json::Value::Object(frame),
        turn,
        levels: level_vals,
        mapped,
        missing,
    })
}

/// 直帧 (响应本身即引擎帧) 齐全校验: 与 App validate_frame 同口径,
/// 缺扩展段拒绝, 不拿默认账本冒充。通过返回 turn。
pub fn validate_full_frame(v: &serde_json::Value) -> Result<i64, &'static str> {
    let base = v
        .get("baseGame")
        .and_then(|x| x.as_object())
        .ok_or("baseGame_missing")?;
    if base.get("scenarioId").and_then(|x| x.as_i64()) != Some(7) {
        return Err("scenario_not_7");
    }
    let turn = base.get("turn").and_then(|x| x.as_i64()).ok_or("turn_missing")?;
    if !(0..=77).contains(&turn) {
        return Err("turn_out_of_range");
    }
    let cards = base.get("cardId").and_then(|x| x.as_array()).ok_or("cardId_missing")?;
    if cards.len() != 6 || cards.iter().any(|c| c.as_i64().map(|n| n <= 0).unwrap_or(true)) {
        return Err("cardId_invalid");
    }
    let int_array = |key: &str, len: usize, lo: i64, hi: i64| -> bool {
        v.get(key)
            .and_then(|x| x.as_array())
            .map(|a| {
                a.len() == len
                    && a.iter()
                        .all(|x| x.as_i64().map(|n| (lo..=hi).contains(&n)).unwrap_or(false))
            })
            .unwrap_or(false)
    };
    if !int_array("uaf_trainingColor", 5, 1, 3) {
        return Err("uaf_trainingColor_invalid");
    }
    if !int_array("uaf_trainingLevel", 15, 0, 100) {
        return Err("uaf_trainingLevel_invalid");
    }
    if !v
        .get("uaf_winHistory")
        .and_then(|x| x.as_array())
        .map(|a| a.len() == 75)
        .unwrap_or(false)
    {
        return Err("uaf_winHistory_invalid");
    }
    if !matches!(get_i64(v, "lianghua_outgoingUsed"), Some(0..=5)) {
        return Err("lianghua_outgoingUsed_invalid");
    }
    if !matches!(get_i64(v, "lianghua_outgoingStage"), Some(0..=2)) {
        return Err("lianghua_outgoingStage_invalid");
    }
    if v.get("uaf_rankGainIncreased").and_then(|x| x.as_bool()).is_none() {
        return Err("uaf_rankGainIncreased_invalid");
    }
    if !matches!(get_i64(v, "uaf_xiangtanRemain"), Some(0..=3)) {
        return Err("uaf_xiangtanRemain_invalid");
    }
    if !int_array("uaf_buffActivated", 3, 0, i64::MAX) {
        return Err("uaf_buffActivated_invalid");
    }
    if !int_array("uaf_buffNum", 3, 0, i64::MAX) {
        return Err("uaf_buffNum_invalid");
    }
    if !v
        .get("personDistribution")
        .and_then(|x| x.as_array())
        .map(|a| a.len() == 5 && a.iter().all(|r| r.is_array()))
        .unwrap_or(false)
    {
        return Err("personDistribution_invalid");
    }
    Ok(turn)
}

/// 输出白名单 + 脱敏 + 全文复核 (fail-closed): 复核不过返回 None 整帧丢弃。
fn frame_text(v: &serde_json::Value) -> Option<String> {
    const WHITELIST: &[&str] = &[
        "baseGame",
        "uaf_trainingColor",
        "uaf_trainingLevel",
        "uaf_winHistory",
        "uaf_xiangtanRemain",
        "uaf_buffActivated",
        "uaf_buffNum",
        "uaf_rankGainIncreased",
        "lianghua_outgoingUsed",
        "lianghua_outgoingStage",
        "personDistribution",
        "persons",
        "skillHints",
        "raw_scenario",
    ];
    let obj = v.as_object()?;
    let mut out = serde_json::Map::new();
    for key in WHITELIST {
        if let Some(val) = obj.get(*key) {
            out.insert(key.to_string(), val.clone());
        }
    }
    if !out.contains_key("baseGame") {
        return None;
    }
    let mut value = serde_json::Value::Object(out);
    redact_json_value(&mut value);
    let text = serde_json::to_string(&value).ok()?;
    if text.len() > MAX_FRAME_BYTES || !verify_redacted_text(&text) {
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
         \"scenario_id\":7,\"last_scenario_id\":{},\"client\":\"{}/{}\",\"captured_at_ms\":{}}}",
        reason.replace('"', "'"),
        job.body.len(),
        sha256_prefix(&job.body),
        keys,
        state.last_scenario_id.load(Ordering::Relaxed),
        CLIENT_VERSION_CODE,
        CLIENT_VERSION_NAME,
        job.captured_at_ms
    );
    if let Some(dir) = uaf_dir_candidates(Path::new(SDCARD_ROOT)).first() {
        append_manifest(dir, REJECTS_NAME, &line);
    }
}

fn process_job(state: &State, job: &Job) {
    let keys = top_level_keys(&job.body);
    let Some(value) = body_to_json_value(&job.body) else {
        reject(state, job, "body_parse_failed", &keys);
        return;
    };
    // 路径 A: 响应本身即引擎帧 -> 齐全校验后直接写
    if value.get("baseGame").is_some() {
        match validate_full_frame(&value) {
            Ok(turn) => {
                state.last_scenario_id.store(7, Ordering::Relaxed);
                write_frame(state, job, &value, turn, "direct", &keys, &["direct"], &[]);
            }
            Err(r) => reject(state, job, r, &keys),
        }
        return;
    }
    // 路径 B: 育成信封 data.{chara_info,sport_data_set[,home_info]};
    // Load/Start 时 chara_info/home_info 嵌在 *_common 下。
    let Some(data) = value.get("data").and_then(|x| x.as_object()) else {
        reject(state, job, "data_missing", &keys);
        return;
    };
    let common = data
        .get("single_mode_load_common")
        .or_else(|| data.get("single_mode_start_common"));
    let chara = data
        .get("chara_info")
        .or_else(|| common.and_then(|c| c.get("chara_info")));
    let home = data
        .get("home_info")
        .or_else(|| common.and_then(|c| c.get("home_info")));
    let sport = data.get("sport_data_set");
    let (Some(chara), Some(sport)) = (chara, sport) else {
        let reason = if chara.is_none() {
            "missing_key_section:chara_info"
        } else {
            "missing_key_section:sport_data_set"
        };
        reject(state, job, reason, &keys);
        return;
    };
    if let Some(sid) = get_i64(chara, "scenario_id") {
        state.last_scenario_id.store(sid, Ordering::Relaxed);
    }
    // 跨帧 rankGain: 与上一已组装帧比 turn/等级 (同回合沿用,
    // turn+1 且等级未涨=上回合未训练, 涨了=训练过, 跳回合未知)
    let cur_turn = get_i64(chara, "turn").unwrap_or(-1);
    let rank_gain = {
        let prev = state.prev_frame.lock().ok().and_then(|g| *g);
        match prev {
            Some((pt, _, flag)) if pt == cur_turn => flag,
            Some((pt,plevels,_)) if pt + 1 == cur_turn => {
                // 本帧等级在 assemble 内校验; 此处先粗读 training_array
                let mut cur = [0i64; 15]; let mut ok = true;
                if let Some(arr) = sport.get("training_array").and_then(|x| x.as_array()) {
                    for t in arr {
                        match (get_i64(t,"command_id"), get_i64(t,"sport_rank")) {
                            (Some(cid), Some(rank)) => match sport_command(cid) {
                                Some((c,tg)) => cur[((c-1)*5+(tg-1)) as usize] = rank,
                                None => ok = false,
                            },
                            _ => ok = false,
                        }
                    }
                } else { ok = false; }
                if ok { Some(cur == plevels) } else { None }
            }
            _ => None,
        }
    };
    match assemble_frame(chara, sport, home, rank_gain) {
        Ok(assembled) => {
            if let Ok(mut g) = state.prev_frame.lock() {
                *g = Some((assembled.turn, assembled.levels,
                    assembled.frame.get("uaf_rankGainIncreased")
                        .and_then(|x| x.as_bool())));
            }
            let mapped: Vec<&str> = assembled.mapped.clone();
            let missing: Vec<&str> = assembled.missing.clone();
            write_frame(
                state,
                job,
                &assembled.frame,
                assembled.turn,
                "envelope",
                &keys,
                &mapped,
                &missing,
            );
        }
        Err(reason) => reject(state, job, &reason, &keys),
    }
}

fn write_frame(
    state: &State,
    job: &Job,
    frame: &serde_json::Value,
    turn: i64,
    source: &str,
    keys: &[String],
    mapped: &[&str],
    missing: &[&str],
) {
    let Some(text) = frame_text(frame) else {
        state.note_failure("redact_verify_failed");
        reject(state, job, "redact_verify_failed", keys);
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
    let dirs: Vec<PathBuf> = uaf_dir_candidates(Path::new(SDCARD_ROOT));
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
    state.written_scenario_7.fetch_add(1, Ordering::Relaxed);
    state.last_turn.store(turn, Ordering::Relaxed);
    if let Ok(mut m) = state.last_mapped.lock() {
        *m = mapped.join(",");
    }
    if let Ok(mut m) = state.last_missing.lock() {
        *m = missing.join(",");
    }
    state.note_success();
    log_line(&format!(
        "frame written file={filename} turn={turn} source={source} primary={ok_primary} download={ok_download} mapped={mapped:?} missing={missing:?} sha256={}",
        &hash[..16]
    ));
    let line = format!(
        "{{\"file\":\"{}\",\"turn\":{},\"scenario_id\":7,\"sha256\":\"{}\",\"bytes\":{},\
         \"source\":\"{}\",\"primary\":{},\"download\":{},\"mapped\":{:?},\"missing\":{:?},\
         \"body_sha256\":\"{}\",\"keys\":{:?},\"client\":\"{}/{}\",\"captured_at_ms\":{}}}",
        filename,
        turn,
        &hash[..16],
        text.len(),
        source,
        ok_primary,
        ok_download,
        mapped,
        missing,
        sha256_prefix(&job.body),
        keys,
        CLIENT_VERSION_CODE,
        CLIENT_VERSION_NAME,
        job.captured_at_ms
    );
    // manifest 跟随成功目录: 优先 hachimi/uaf, 否则 Download 兜底
    let manifest_dir = if ok_primary { dirs.first() } else { dirs.get(1) };
    if let Some(dir) = manifest_dir {
        append_manifest(dir, MANIFEST_NAME, &line);
    }
}

// ------------------------------------------------------------------ 18765 端点
// 已登记 ENDPOINTS 表 (ci_patch45): /uaf-on, /uaf-off, /uaf/status。
pub fn dispatch(path: &str, _req: &str) -> Option<String> {
    match path {
        "/uaf-on" => Some(web_enable()),
        "/uaf-off" => Some(web_disable()),
        "/uaf/status" | "/uaf-on/status" => {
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
// CI 不跑 host test (cdylib + Android 目标), 仅作语义锚点 (同 matsuri_frame)。
#[cfg(test)]
mod tests {
    use super::*;

    fn chara(scenario_id: i64) -> serde_json::Value {
        serde_json::json!({
            "scenario_id": scenario_id, "card_id": 101901, "turn": 32,
            "vital": 80, "max_vital": 100, "motivation": 3,
            "speed": 300, "stamina": 200, "power": 150, "guts": 100, "wiz": 100,
            "max_speed": 1200, "max_stamina": 1200, "max_power": 1200,
            "max_guts": 1200, "max_wiz": 1200,
            "skill_point": 10, "playing_state": 1,
            "support_card_array": (0..6).map(|i| serde_json::json!({
                "position": i, "support_card_id": 302424 + i, "owner_viewer_id": 999
            })).collect::<Vec<_>>(),
            "evaluation_info_array": [{"target_id": 1, "evaluation": 50}]
        })
    }

    fn sport() -> serde_json::Value {
        let training: Vec<_> = [21, 22, 23]
            .iter()
            .flat_map(|c| (1..=5).map(move |t| (c, t)))
            .map(|(c, t)| serde_json::json!({
                "command_type": 1, "command_id": c * 100 + t, "sport_rank": 20
            }))
            .collect();
        serde_json::json!({
            "training_array": training,
            "command_info_array": [2101, 2102, 2203, 2204, 2305].iter()
                .map(|cid| serde_json::json!({"command_type": 1, "command_id": cid}))
                .collect::<Vec<_>>(),
            "item_id_array": [6, 6, 1],
            "competition_result_array": [{
                "compe_type": 1, "result_state": 1,
                "win_command_id_array": [2101, 2305], "prize_command_id_array": []
            }],
            "effected_stance_array": [{"stance_id": 101, "remain_count": 2}]
        })
    }

    #[test]
    fn config_default_off() {
        assert!(!parse_config("{}").enabled);
        assert!(!parse_config("not json").enabled);
        assert!(parse_config(r#"{"enabled":true}"#).enabled);
    }

    #[test]
    fn assemble_maps_known_keeps_raw() {
        let a = assemble_frame(&chara(7), &sport(), None, Some(true)).unwrap();
        assert_eq!(a.turn, 32);
        assert_eq!(a.frame["baseGame"]["scenarioId"], 7);
        assert_eq!(a.frame["baseGame"]["cardId"].as_array().unwrap().len(), 6);
        assert_eq!(a.frame["uaf_trainingColor"], serde_json::json!([1, 1, 2, 2, 3]));
        assert_eq!(a.frame["uaf_trainingLevel"].as_array().unwrap().len(), 15);
        assert_eq!(a.frame["uaf_xiangtanRemain"], 2);
        let win = a.frame["uaf_winHistory"].as_array().unwrap();
        assert_eq!(win.len(), 75);
        assert_eq!(win[0], 1);
        assert_eq!(win[14], 1);
        // 3.32.10: buff 由 stance/等级派生; 无 home 时人头进 missing
        assert_eq!(a.frame["uaf_buffNum"], serde_json::json!([2, 0, 0]));
        assert_eq!(a.frame["uaf_buffActivated"], serde_json::json!([2, 2, 2]));
        assert!(a.frame.get("personDistribution").is_none());
        assert!(a.frame["raw_scenario"]["sport_data_set"]["effected_stance_array"].is_array());
        assert!(a.missing.contains(&"personDistribution"));
    }

    #[test]
    fn assemble_rejects_wrong_scenario_and_missing_key_section() {
        assert_eq!(
            assemble_frame(&chara(15), &sport(), None, None).err().unwrap(),
            "scenario_not_7:15"
        );
        let mut s = sport();
        s["training_array"] = serde_json::json!([]);
        assert_eq!(
            assemble_frame(&chara(7), &s, None, None).err().unwrap(),
            "training_array_not_15"
        );
    }

    #[test]
    fn frame_text_redacts_owner() {
        let a = assemble_frame(&chara(7), &sport(), None, Some(true)).unwrap();
        let text = frame_text(&a.frame).unwrap();
        assert!(!text.contains("999"));
        assert!(text.contains("raw_scenario"));
    }

    #[test]
    fn candidate_markers() {
        assert!(is_candidate(b"data sport_data_set chara_info"));
        assert!(!is_candidate(b"race_scenario"));
    }
}
