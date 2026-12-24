// race_capture.rs — 小黑板赛道存储探针（722 接线版）
//
// 状态: 3.32.4 真机命中实证 (c1=13 c1_race=2 c2=2); 3.32.5 capture 落盘+HUD 采样, 未真机验证, 别用主号。
// 3.32.7: 脱敏键表修复——首份 race.json 实测 sid/viewer_id/owner_viewer_id/
//   trainer_name 已是 [REDACTED], 真漏项为 owner_name/owner_trainer_name 与
//   trained_chara_id 家族 (含 owner_/partner_ 前缀); 前者补入抹除表, 后者改
//   进程内盐哈希保同文件 join; 字符串内嵌 JSON 递归脱敏; 落盘前全文复核
//   fail-closed (redact_verify_failed 整场丢弃)。旧 race.json 仍禁止入仓。
// 3.32.6: 存储/目录候选/网页开关/status/原子写/脱敏机制供 matsuri_frame 复用 (见 docs/MATSURI-FRAME.md)。
// 方案见 docs/RACE-CAPTURE-PROBE.md（源: PROBE-WIRING.md 2026-12-23）。
//
// 设计纪律:
//   * 采集默认关; 配置文件不存在/解析失败 = 关; 18765 只查状态/临时关, 不远程开。
//   * C1 主捕获: 挂既有 DecompressResponse trampoline 的观察者回调,
//     不新增同址 hook; 先透传原函数, 观察者只读拷贝, 失败只计数。
//     既有 sniff 读取截断 64KiB, 故观察者按 IL2CPP 数组布局自读全量
//     (len@+24, data@+32, 与 read_il2cpp_byte_array 同布局), 分块 <=64KiB。
//     仅含 race_scenario 键的响应体入队, 其余只计数, 避免全量拷贝。
//   * C2 对照: RaceSimulateData.Deserialize 入口只记长度+哈希, 不拷贝内容。
//     签名静态/实例未实证: handler 三参透传, 对 arg0/arg1 双候选做
//     maps 可读 + 数组头校验 (bounds==0, len 合理), 命中哪个打哪个,
//     冒烟日志即可反推签名。仅配置开启时才安装此 hook。
//   * 游戏线程零 IO: 长度校验 -> 分块拷贝 -> 入队; 解析/脱敏/落盘在工作线程。
//     例外: C2 校验读 /proc/self/maps (每场一次, 仅开启时)。
//   * fail-closed: so 哈希门禁不过/DecompressResponse 未 hook/脱敏失败/
//     超限/异常内容 -> 不采集。C2 hook 失败只降级对照, 不阻断 C1。
//   * 落盘 hachimi/races/ (Android/media/<pkg>/hachimi/races 优先, MT 可见);
//     capture: C1 响应体 msgpack/JSON 解析+递归脱敏 -> *.race.json;
//     HUD: get_RunMotionSpeed hook 10Hz/马采样 -> *-hud.jsonl。
//     跳过中继, 不持任何 token/口令, 不做出站网络请求, 不新增端口。
//   * 日志永不打比赛内容: 只打长度 + SHA-256 前 16 hex + 顶层键名。

use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::offsets_722::{CLIENT_VERSION_CODE, CLIENT_VERSION_NAME, EXPECTED_SO_SHA256};

/// 编译产物哨兵: CI 在 .so 中检查, 确认 race_capture 真被链入 (防补丁链假账)。
#[no_mangle]
pub static URA_RACE_CAPTURE_MARKER: [u8; 19] = *b"ura_race_capture_v4";

// ------------------------------------------------------------------ 常量
pub const CHUNK_BYTES: usize = 64 * 1024; // 单块拷贝/写入上限 64KiB
pub const MAX_SECTION_BYTES: usize = 12 << 20; // 单段上限 12MiB
pub const MAX_TOTAL_BYTES: usize = 16 << 20; // 单场 txt 上限 16MiB
pub const MAX_QUEUE_ITEMS: usize = 4096;
pub const MAX_QUEUE_BYTES: usize = 32 << 20;
pub const BREAKER_FAIL_THRESHOLD: usize = 5; // 连续失败达此数自动禁用

pub const SDCARD_ROOT: &str = "/sdcard";
pub const CONFIG_REL_PATH: &str = "Download/uma_so/race_capture.json";
pub const RACES_REL_DIR: &str = "Download/uma_so/races";
pub const FALLBACK_PKG: &str = "jp.co.cygames.umamusume";

/// 当前进程包名 (/proc/self/cmdline 首段), 异常回退日服包名。
/// Android/media 与 Android/data 候选路径都按包名拼。
pub fn current_pkg() -> String {
    let raw = fs::read("/proc/self/cmdline").unwrap_or_default();
    let first = raw.split(|b| *b == 0).next().unwrap_or(&[]);
    let pkg = String::from_utf8_lossy(first).trim().to_string();
    if !pkg.is_empty()
        && pkg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        pkg
    } else {
        FALLBACK_PKG.to_string()
    }
}

/// config 候选路径 (3.32.3, 按序尝试, 首个可读生效):
/// 1. Android/media/<pkg>/hachimi/ —— app 专属媒体目录, 无需存储权限,
///    boot_trace 已实证可写, 文件管理器可达;
/// 2. Android/data/<pkg>/files/uma_so/ —— app 外部文件目录, 无需权限;
/// 3. Download/uma_so/ —— 旧路径。真机实证: 分区存储下游戏进程读
///    文件管理器放入 Download 的文件 PermissionDenied (他人文件),
///    而写自己建的 ura.log 正常, 故 Download 降为末位兜底。
pub fn config_candidates(sdcard_root: &Path) -> Vec<PathBuf> {
    let pkg = current_pkg();
    vec![
        sdcard_root.join(format!("Android/media/{pkg}/hachimi/race_capture.json")),
        sdcard_root.join(format!("Android/data/{pkg}/files/uma_so/race_capture.json")),
        sdcard_root.join(CONFIG_REL_PATH),
    ]
}

/// races 落盘候选 (与 config 同理, capture 写新文件同样受分区存储限制)。
pub fn races_dir_candidates(sdcard_root: &Path) -> Vec<PathBuf> {
    let pkg = current_pkg();
    vec![
        sdcard_root.join(format!("Android/media/{pkg}/hachimi/races")),
        sdcard_root.join(format!("Android/data/{pkg}/files/uma_so/races")),
        sdcard_root.join(RACES_REL_DIR),
    ]
}

/// 首个能建目录的 races 路径; 全失败回退 Download 旧路径 (写时再报错计数)。
pub fn pick_races_dir(sdcard_root: &Path) -> PathBuf {
    let cands = races_dir_candidates(sdcard_root);
    for d in &cands {
        if fs::create_dir_all(d).is_ok() {
            return d.clone();
        }
    }
    cands.into_iter().last().unwrap_or_else(|| sdcard_root.join(RACES_REL_DIR))
}

/// matsuri 育成帧双写目录 (3.32.6, 复用 races 目录候选口径):
/// 1. Android/media/<pkg>/hachimi/matsuri —— 分区存储下游戏进程可写、
///    文件管理器/MT 可见, 优先;
/// 2. Download/uma_so/matsuri —— 约定目录文件桥 (App 盯此目录), 双写兜底。
/// 两处都尝试原子写, 任一成功即算落盘, status 分别计数。
pub fn matsuri_dir_candidates(sdcard_root: &Path) -> Vec<PathBuf> {
    let pkg = current_pkg();
    vec![
        sdcard_root.join(format!("Android/media/{pkg}/hachimi/matsuri")),
        sdcard_root.join("Download/uma_so/matsuri"),
    ]
}

/// 同级配置文件候选 (与 race_capture.json 同目录口径, 供 matsuri_frame.json 复用):
/// hachimi 文件夹优先, 其次 Android/data, 最后 Download。
pub fn sibling_config_candidates(sdcard_root: &Path, name: &str) -> Vec<PathBuf> {
    let pkg = current_pkg();
    vec![
        sdcard_root.join(format!("Android/media/{pkg}/hachimi/{name}")),
        sdcard_root.join(format!("Android/data/{pkg}/files/uma_so/{name}")),
        sdcard_root.join(format!("Download/uma_so/{name}")),
    ]
}

/// 读候选配置中 mtime 最新的一份 (3.32.11): 旧逻辑首个可读生效,
/// 若高优先级候选残留旧 enabled:false 而新开关写进次候选, 重启就被旧文件
/// 影子覆盖表现为开关重置。现按最新写入选, 同刻取优先级高者。
pub fn read_newest_candidate(candidates: &[PathBuf]) -> (Option<String>, String) {
    let mut attempts: Vec<String> = Vec::new();
    let mut best: Option<(SystemTime, usize, String, PathBuf)> = None;
    for (idx, path) in candidates.iter().enumerate() {
        match fs::read_to_string(path) {
            Ok(text) => {
                let mtime = fs::metadata(path)
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                attempts.push(format!("read ok {} bytes={}", path.display(), text.len()));
                let better = match &best {
                    None => true,
                    Some((bt, bi, _, _)) => mtime > *bt || (mtime == *bt && idx < *bi),
                };
                if better {
                    best = Some((mtime, idx, text, path.clone()));
                }
            }
            Err(e) => attempts.push(format!("read FAIL {} kind={:?}", path.display(), e.kind())),
        }
    }
    match best {
        Some((_, _, text, path)) => {
            attempts.push(format!("chosen newest {}", path.display()));
            (Some(text), attempts.join("; "))
        }
        None => (None, attempts.join("; ")),
    }
}

/// 开关落盘 (3.32.11): 全部候选都写 (不再首个成功即停, 防旧文件影子),
/// tmp 写 + fsync + rename 原子替换, 游戏被杀也不留半截配置。
pub fn write_all_candidates(candidates: &[PathBuf], body: &str) -> String {
    let mut notes: Vec<String> = Vec::new();
    for cand in candidates {
        let dir_ok = cand.parent().map(|d| fs::create_dir_all(d).is_ok()).unwrap_or(false);
        let tmp = cand.with_extension("json.tmp");
        let wrote = dir_ok
            && fs::File::create(&tmp)
                .and_then(|mut f| {
                    f.write_all(body.as_bytes())?;
                    f.sync_all()
                })
                .is_ok()
            && fs::rename(&tmp, cand).is_ok();
        if wrote {
            notes.push(format!("wrote {}", cand.display()));
        } else {
            let _ = fs::remove_file(&tmp);
            notes.push(format!("write FAIL {}", cand.display()));
        }
    }
    notes.join("; ")
}

/// 网页开关写同级配置: 全部候选落盘 (见 write_all_candidates)。
pub fn write_sibling_config(name: &str, body: &str) -> String {
    write_all_candidates(&sibling_config_candidates(Path::new(SDCARD_ROOT), name), body)
}

/// 在前两候选目录种 example 文件 (不存在才写, 不覆盖用户文件):
/// 用户把 race_capture.example.json 改名为 race_capture.json 即开启,
/// 不必自己建文件/猜路径。example 本身不被读取, 不会自动开启采集。
fn seed_config_examples(sdcard_root: &Path) {
    for cand in config_candidates(sdcard_root).into_iter().take(2) {
        if let Some(dir) = cand.parent() {
            if fs::create_dir_all(dir).is_ok() {
                let example = dir.join("race_capture.example.json");
                if !example.exists() {
                    let _ = fs::write(
                        &example,
                        "{\"enabled\":true,\"mode\":\"probe\"}\n",
                    );
                }
            }
        }
    }
}
pub const MANIFEST_NAME: &str = "manifest.jsonl";
const RACE_KEY: &[u8] = b"race_scenario";

// ------------------------------------------------------------------ 日志/哈希
/// 插件现有日志面: Download/uma_so/log/ura.log (crate::flog)。
/// 约束: 调用方只传长度/哈希/键名/计数, 绝不传比赛内容。
fn log_line(msg: &str) {
    crate::flog("race_capture", msg);
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in digest.iter() {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub(crate) fn sha256_prefix(data: &[u8]) -> String {
    sha256_hex(data).chars().take(16).collect()
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ------------------------------------------------------------------ 配置
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Probe,   // 只打长度+哈希+键名, 不落盘内容
    Capture, // 生成三段 txt 落盘 races/
}

#[derive(Clone, Debug)]
pub struct Config {
    pub enabled: bool,
    pub mode: Mode,
    pub max_files: usize,
    pub max_total_bytes: u64,
}

impl Default for Config {
    fn default() -> Self {
        // 默认关; 配置缺失/损坏一律落到这里。
        Config { enabled: false, mode: Mode::Probe, max_files: 200, max_total_bytes: 512 << 20 }
    }
}

/// 极简字段提取: 只认 enabled/mode/max_files/max_total_bytes,
/// 任一字段形态异常 -> 整体回退默认关 (fail-closed)。
pub fn parse_config(text: &str) -> Config {
    let mut cfg = Config::default();
    let grab_bool = |key: &str| -> Option<bool> {
        let pat = format!("\"{key}\"");
        let i = text.find(&pat)? + pat.len();
        let rest = text[i..].trim_start().strip_prefix(':')?.trim_start();
        if rest.starts_with("true") { Some(true) }
        else if rest.starts_with("false") { Some(false) }
        else { None }
    };
    let grab_u64 = |key: &str| -> Option<u64> {
        let pat = format!("\"{key}\"");
        let i = text.find(&pat)? + pat.len();
        let rest = text[i..].trim_start().strip_prefix(':')?.trim_start();
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse().ok()
    };
    match grab_bool("enabled") {
        Some(v) => cfg.enabled = v,
        None => return Config::default(),
    }
    if text.contains("\"capture\"") {
        cfg.mode = Mode::Capture;
    } else if text.contains("\"probe\"") {
        cfg.mode = Mode::Probe;
    } else if cfg.enabled {
        return Config::default(); // 开了却没写明 mode -> 关
    }
    if let Some(v) = grab_u64("max_files") {
        cfg.max_files = (v as usize).clamp(1, 10_000);
    }
    if let Some(v) = grab_u64("max_total_bytes") {
        cfg.max_total_bytes = v.clamp(1 << 20, 4 << 30);
    }
    cfg
}

pub fn load_config(sdcard_root: &Path) -> Config {
    load_config_detail(sdcard_root).0
}

/// 读配置并返回可观测细节 (3.32.2): 读失败不再无声落默认,
/// detail 进 status.config_detail 与 ura.log, 一眼区分没文件/没权限/解析关。
pub fn load_config_detail(sdcard_root: &Path) -> (Config, String) {
    seed_config_examples(sdcard_root);
    // 3.32.11: 按 mtime 最新选配置, 防旧候选文件影子覆盖新开关状态。
    let (text, detail) = read_newest_candidate(&config_candidates(sdcard_root));
    match text {
        Some(text) => {
            let cfg = parse_config(&text);
            let detail = format!("{detail} enabled={} mode={:?}", cfg.enabled, cfg.mode);
            (cfg, detail)
        }
        None => (Config::default(), detail),
    }
}

// ------------------------------------------------------------------ 全局状态
pub struct State {
    pub config: Mutex<Config>,
    pub config_detail: Mutex<String>,
    pub worker_started: AtomicBool,
    pub gate_started: AtomicBool,
    pub gate_ok: AtomicBool,          // so 哈希 + C1 hook 门禁
    pub hash_ok: AtomicBool,
    pub c1_hooked: AtomicBool,
    pub c2_hooked: AtomicBool,
    pub gate_detail: Mutex<String>,
    pub sniff_detail: Mutex<String>,
    pub runtime_disabled: AtomicBool, // 18765 临时关 / 熔断
    pub consec_failures: AtomicUsize,
    pub c1_hits: AtomicU64,      // 观察到的全部响应
    pub c1_race_hits: AtomicU64, // 含 race_scenario 且入队
    pub c2_hits: AtomicU64,
    pub dropped: AtomicU64,
    pub written: AtomicU64,
    pub hud_hooked: AtomicBool,
    pub hud_hits: AtomicU64,
    pub hud_written: AtomicU64,
    pub hud_detail: Mutex<String>,
}

impl State {
    pub fn new(config: Config) -> Self {
        State {
            config: Mutex::new(config),
            config_detail: Mutex::new("not loaded yet".to_string()),
            worker_started: AtomicBool::new(false),
            gate_started: AtomicBool::new(false),
            gate_ok: AtomicBool::new(false),
            hash_ok: AtomicBool::new(false),
            c1_hooked: AtomicBool::new(false),
            c2_hooked: AtomicBool::new(false),
            gate_detail: Mutex::new("pending".to_string()),
            sniff_detail: Mutex::new("install_api_sniff_hooks tail not reached yet".to_string()),
            runtime_disabled: AtomicBool::new(false),
            consec_failures: AtomicUsize::new(0),
            c1_hits: AtomicU64::new(0),
            c1_race_hits: AtomicU64::new(0),
            c2_hits: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            written: AtomicU64::new(0),
            hud_hooked: AtomicBool::new(false),
            hud_hits: AtomicU64::new(0),
            hud_written: AtomicU64::new(0),
            hud_detail: Mutex::new("hud hook not installed yet".to_string()),
        }
    }
    pub fn config(&self) -> Config {
        self.config.lock().map(|c| c.clone()).unwrap_or_default()
    }
    pub fn gate_ok(&self) -> bool {
        self.gate_ok.load(Ordering::Relaxed)
    }
    pub fn active(&self) -> bool {
        self.config().enabled
            && self.gate_ok.load(Ordering::Relaxed)
            && !self.runtime_disabled.load(Ordering::Relaxed)
    }
    fn refresh_gate(&self) {
        let ok = self.hash_ok.load(Ordering::Relaxed) && self.c1_hooked.load(Ordering::Relaxed);
        self.gate_ok.store(ok, Ordering::Relaxed);
    }
    /// 记一次失败; 连续达阈值自动禁用 (熔断), 重启/改配置才恢复。
    pub fn note_failure(&self, what: &str) {
        let n = self.consec_failures.fetch_add(1, Ordering::Relaxed) + 1;
        self.dropped.fetch_add(1, Ordering::Relaxed);
        log_line(&format!("failure {what} consec={n}"));
        if n >= BREAKER_FAIL_THRESHOLD {
            self.runtime_disabled.store(true, Ordering::Relaxed);
            log_line("circuit open: capture auto-disabled");
        }
    }
    pub fn note_success(&self) {
        self.consec_failures.store(0, Ordering::Relaxed);
    }
    pub fn disable_runtime(&self) {
        self.runtime_disabled.store(true, Ordering::Relaxed);
        log_line("disabled via 18765");
    }
    pub fn status_json(&self, queue_depth: usize, races_files: usize) -> String {
        let detail = self.gate_detail.lock().map(|g| g.clone()).unwrap_or_default();
        format!(
            "{{\"enabled\":{},\"mode\":\"{}\",\"active\":{},\"gate_ok\":{},\"hash_ok\":{},\
             \"c1_hooked\":{},\"c2_hooked\":{},\"gate_detail\":\"{}\",\"runtime_disabled\":{},\
             \"c1_hits\":{},\"c1_race_hits\":{},\"c2_hits\":{},\"dropped\":{},\"written\":{},\
             \"queue_depth\":{},\"races_files\":{},\"client\":\"{}/{}\",\"gate_started\":{},\"worker_started\":{},\"sniff_detail\":\"{}\",\"config_detail\":\"{}\",\
             \"config_paths\":[{}],\"races_dir\":\"{}\",\"hud_hooked\":{},\"hud_hits\":{},\"hud_written\":{},\"hud_detail\":\"{}\"}}",
            self.config().enabled,
            if self.config().mode == Mode::Capture { "capture" } else { "probe" },
            self.active(),
            self.gate_ok.load(Ordering::Relaxed),
            self.hash_ok.load(Ordering::Relaxed),
            self.c1_hooked.load(Ordering::Relaxed),
            self.c2_hooked.load(Ordering::Relaxed),
            detail.replace('\\', "\\\\").replace('"', "\\\""),
            self.runtime_disabled.load(Ordering::Relaxed),
            self.c1_hits.load(Ordering::Relaxed),
            self.c1_race_hits.load(Ordering::Relaxed),
            self.c2_hits.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
            self.written.load(Ordering::Relaxed),
            queue_depth,
            races_files,
            CLIENT_VERSION_CODE,
            CLIENT_VERSION_NAME,
            self.gate_started.load(Ordering::Relaxed),
            self.worker_started.load(Ordering::Relaxed),
            self.sniff_detail.lock().map(|d| d.clone()).unwrap_or_default()
                .replace('\\', "\\\\").replace('"', "\\\""),
            self.config_detail.lock().map(|d| d.clone()).unwrap_or_default()
                .replace('\\', "\\\\").replace('"', "\\\""),
            config_candidates(Path::new(SDCARD_ROOT))
                .iter()
                .map(|p| format!("\"{}\"", p.display()))
                .collect::<Vec<_>>()
                .join(","),
            races_dir_candidates(Path::new(SDCARD_ROOT))
                .first()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            self.hud_hooked.load(Ordering::Relaxed),
            self.hud_hits.load(Ordering::Relaxed),
            self.hud_written.load(Ordering::Relaxed),
            self.hud_detail.lock().map(|d| d.clone()).unwrap_or_default()
                .replace('\\', "\\\\").replace('"', "\\\""),
        )
    }
}

static STATE: OnceLock<State> = OnceLock::new();
/// 门禁未过期间缓存的最新比赛候选 (3.32.11 中途开启补帧, 仅内存一份)。
static PENDING_JOB: Mutex<Option<Job>> = Mutex::new(None);
static QUEUE: OnceLock<Queue> = OnceLock::new();
static WORKER_RUNNING: AtomicBool = AtomicBool::new(true);

fn queue() -> &'static Queue {
    QUEUE.get_or_init(Queue::new)
}

/// 幂等初始化: 读配置; 仅开启时起工作线程 + 门禁线程 (哈希 libil2cpp.so)。
/// 调用点: install_api_sniff_hooks 尾部 / 18765 dispatch。观察者不触发初始化,
/// 未初始化时直接 no-op, 游戏线程零 IO。
pub fn init_once() -> &'static State {
    let state = STATE.get_or_init(|| State::new(Config::default()));
    reload_config(state, "init");
    state
}

/// 配置重读 (3.32.2): OnceLock 只读一次是真机 enabled:false 的主嫌疑——
/// init 时机早于文件就绪/进程未真正重启都会把默认关缓存到进程结束。
/// 现在 init / status 访问 / note_c1_hooked 都重读本地文件 (只读本地,
/// 不开远程 enable); 每次结果打日志, enabled 转真时补起 worker+门禁线程。
pub fn reload_config(state: &'static State, reason: &str) {
    let (cfg, detail) = load_config_detail(Path::new(SDCARD_ROOT));
    let changed = {
        let mut cur = match state.config.lock() { Ok(c) => c, Err(_) => return };
        let changed = cur.enabled != cfg.enabled || cur.mode != cfg.mode;
        *cur = cfg.clone();
        changed
    };
    if let Ok(mut d) = state.config_detail.lock() {
        *d = detail.clone();
    }
    if changed || reason != "status" {
        log_line(&format!(
            "config reload ({reason}) enabled={} mode={:?} client={}/{} detail={}",
            cfg.enabled, cfg.mode, CLIENT_VERSION_CODE, CLIENT_VERSION_NAME, detail
        ));
    }
    if cfg.enabled {
        if let Ok(mut g) = state.gate_detail.lock() {
            if g.starts_with("disabled:") {
                *g = "pending".to_string();
            }
        }
        if !state.worker_started.swap(true, Ordering::Relaxed) {
            let _ = queue();
            std::thread::spawn(|| {
                if let Some(s) = STATE.get() {
                    worker_loop(s, queue(), Path::new(SDCARD_ROOT), &WORKER_RUNNING);
                }
            });
            log_line("worker thread started");
        }
        ensure_hash_gate(state);
    } else {
        log_line(&format!(
            "gate SKIP (capture disabled) reason={reason} detail={detail}"
        ));
        if let Ok(mut g) = state.gate_detail.lock() {
            if *g == "pending" {
                *g = format!("disabled: {detail}");
            }
        }
    }
}

/// so 哈希门禁线程 (幂等): race_capture 与 matsuri_frame 共用同一门禁,
/// matsuri-on 不必连带开启 race capture 也能过门禁 (3.32.6)。
pub fn ensure_hash_gate(state: &'static State) {
    if !state.gate_started.swap(true, Ordering::Relaxed) {
        if let Ok(mut g) = state.gate_detail.lock() {
            *g = "hashing libil2cpp.so (gate thread started)".to_string();
        }
        std::thread::spawn(|| {
            if let Some(s) = STATE.get() {
                // 3.32.4: 门禁线程 panic 不再永久 pending——
                // 捕获后复位 gate_started, 下次 status/probe-on 重试。
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_hash_gate(s);
                }));
                if r.is_err() {
                    s.gate_started.store(false, Ordering::Relaxed);
                    if let Ok(mut g) = s.gate_detail.lock() {
                        *g = "hash gate thread PANICKED, will retry on next status".to_string();
                    }
                    log_line("hash gate thread panicked, gate_started reset for retry");
                }
            }
        });
        log_line("hash gate thread started");
    }
}

/// 共用门禁是否通过 (哈希 + C1 DecompressResponse 已 hook)。
pub fn gate_ok() -> bool {
    STATE.get().map(|s| s.gate_ok()).unwrap_or(false)
}

/// matsuri-on 时若 C1 未 hook 则重试 sniff 安装 (不要求 race capture 开启)。
pub fn retry_sniff_install_for_matsuri() {
    let s = init_once();
    ensure_hash_gate(s);
    if !s.c1_hooked.load(Ordering::Relaxed) {
        log_line("retry install_api_sniff_hooks (matsuri-on but c1 not hooked)");
        unsafe { crate::install_api_sniff_hooks(); }
    }
}

/// 帧生产者共用门禁自恢复 (3.32.11): matsuri/uaf 单开重启时,
/// reload_config 必须调用本函数启动 hash 门禁线程并重试 C1 hook,
/// 否则 enabled 已恢复但 gate_ok 永远 false、观察者丢帧 hits=0
/// (真机 status enabled:true active:false gate_ok:false 实证)。
pub fn ensure_gate_for_frame() {
    retry_sniff_install_for_matsuri();
}

/// 网页开关写配置 (3.32.3): 插件自己把 race_capture.json 写进
/// hachimi 文件夹 (Android/media/<pkg>/hachimi/, MT管理器可见、无需root),
/// 文件归游戏进程所有, 下次启动必可读。用户不用建文件/找路径。
/// 只写前两候选 (app 专属目录), 不写 Download (分区存储他人文件问题)。
fn write_config_file(enabled: bool) -> String {
    write_config_file_mode(enabled, "probe")
}

fn write_config_file_mode(enabled: bool, mode: &str) -> String {
    let body = format!("{{\"enabled\":{},\"mode\":\"{}\"}}\n", enabled, mode);
    write_all_candidates(&config_candidates(Path::new(SDCARD_ROOT)), &body)
}

/// GET /race-capture/probe-on 一步开启 probe (仅 probe, capture 不走网页):
/// 写 config 到 hachimi 文件夹 + 立即重读生效 (起 worker/门禁线程)。
/// C2 对照 hook 只在启动期按配置安装, 故开启后重启一次游戏最完整;
/// 不重启 C1 观察者也会在门禁通过后生效。
pub fn web_enable_probe() -> String {
    let state = init_once();
    state.runtime_disabled.store(false, Ordering::Relaxed);
    let wrote = write_config_file(true);
    reload_config(state, "web-probe-on");
    retry_sniff_install_if_needed();
    log_line(&format!("web probe-on {wrote} enabled={}", state.config().enabled));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"mode\":\"probe\",\"wrote\":\"{}\",\
         \"next\":\"restart game once, then open /race-capture/status\"}}",
        state.config().enabled,
        wrote.replace('"', "\\\"")
    )
}

/// GET /race-capture/capture-on 一步开启 capture (3.32.5, 用户明确要求网页开关):
/// 写 mode:"capture" 到 hachimi 文件夹 + 立即重读; C1 包落盘 *.race.json,
/// HUD 采样落盘 *-hud.jsonl。HUD/C2 hook 在 sniff 安装尾部按配置安装,
/// capture-on 时若未装会重试 install_api_sniff_hooks, 一般不用重启;
/// status 看 hud_hooked/c2_hooked, 若 false 重启游戏一次。
pub fn web_enable_capture() -> String {
    let state = init_once();
    state.runtime_disabled.store(false, Ordering::Relaxed);
    state.consec_failures.store(0, Ordering::Relaxed);
    let wrote = write_config_file_mode(true, "capture");
    reload_config(state, "web-capture-on");
    retry_sniff_install_if_needed();
    log_line(&format!("web capture-on {wrote} enabled={} mode={:?}",
        state.config().enabled, state.config().mode));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"mode\":\"capture\",\"wrote\":\"{}\",\
         \"next\":\"open /race-capture/status, check active/hud_hooked true, then run a race; files in hachimi/races\"}}",
        state.config().enabled,
        wrote.replace('"', "\\\"")
    )
}

/// GET /race-capture/capture-off 关闭并持久化 (写 enabled:false)。
pub fn web_disable_capture() -> String {
    let state = init_once();
    let wrote = write_config_file_mode(false, "capture");
    reload_config(state, "web-capture-off");
    log_line(&format!("web capture-off {wrote}"));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"wrote\":\"{}\"}}",
        state.config().enabled,
        wrote.replace('"', "\\\"")
    )
}

pub fn hud_hooked() -> bool {
    STATE.get().map(|s| s.hud_hooked.load(Ordering::Relaxed)).unwrap_or(false)
}

/// GET /race-capture/probe-off 一步关闭并持久化 (写 enabled:false)。
pub fn web_disable_probe() -> String {
    let state = init_once();
    let wrote = write_config_file(false);
    reload_config(state, "web-probe-off");
    log_line(&format!("web probe-off {wrote}"));
    format!(
        "{{\"ok\":true,\"enabled\":{},\"wrote\":\"{}\"}}",
        state.config().enabled,
        wrote.replace('"', "\\\"")
    )
}

pub fn enabled_config() -> bool {
    init_once().config().enabled
}

pub fn c2_hooked() -> bool {
    STATE.get().map(|s| s.c2_hooked.load(Ordering::Relaxed)).unwrap_or(false)
}

pub fn note_c1_hooked(hooked: bool) {
    let s = init_once();
    s.c1_hooked.store(hooked, Ordering::Relaxed);
    s.refresh_gate();
    // 门禁失败出声 (3.32.2): c1 未 hook 不再只留 status 里一个 false。
    log_line(&format!(
        "c1 hooked={} gate_ok={} hash_ok={} enabled={} active={}",
        hooked,
        s.gate_ok.load(Ordering::Relaxed),
        s.hash_ok.load(Ordering::Relaxed),
        s.config().enabled,
        s.active()
    ));
    if let Ok(mut d) = s.sniff_detail.lock() {
        *d = if hooked {
            "c1 DecompressResponse hooked".to_string()
        } else {
            "c1 DecompressResponse NOT hooked (addr=0/resolve fail)".to_string()
        };
    }
}

/// sniff 安装早退登记 (3.32.4): 早退点在探针尾部登记之前,
/// 不登记则 c1/c2 永远 false 且 status 看不出卡在哪。
pub fn note_sniff_early_return(where_: &str) {
    let s = init_once();
    if let Ok(mut d) = s.sniff_detail.lock() {
        *d = format!("install_api_sniff_hooks early return: {where_}");
    }
    log_line(&format!("sniff early return: {where_} c1_hooked={}",
        s.c1_hooked.load(Ordering::Relaxed)));
}

/// enabled 但 c1 未登记时重试 sniff 安装 (3.32.4)。
/// 18765 线程调用 install_api_sniff_hooks 与既有 /api/sniff/toggle 同先例;
/// 函数内各 hook 均有 ADDR==0 守卫, 重入不重复 hook。
pub fn retry_sniff_install_if_needed() {
    let s = init_once();
    if s.config().enabled
        && (!s.c1_hooked.load(Ordering::Relaxed)
            || !s.c2_hooked.load(Ordering::Relaxed)
            || !s.hud_hooked.load(Ordering::Relaxed))
    {
        log_line("retry install_api_sniff_hooks (enabled but c1/c2/hud not all hooked)");
        unsafe { crate::install_api_sniff_hooks(); }
    }
}

pub fn note_c2_hooked(addr: usize) {
    let s = init_once();
    s.c2_hooked.store(true, Ordering::Relaxed);
    log_line(&format!("c2 Deserialize hooked at 0x{:x}", addr));
}

// ------------------------------------------------------------------ 门禁
/// 门禁线程: /proc/self/maps 找 libil2cpp.so 路径并算 SHA-256。
/// 路径若是 apk 内映射 (非 .so 文件) 则哈希不可验 -> fail-closed 禁用,
/// gate_detail 留痕供冒烟回报。版本升级 (723+) 哈希不符自动失效。
fn run_hash_gate(state: &State) {
    let detail = match hash_libil2cpp() {
        Some((path, hex)) if hex == EXPECTED_SO_SHA256 => {
            state.hash_ok.store(true, Ordering::Relaxed);
            format!("hash ok {path}")
        }
        Some((path, hex)) => format!("hash MISMATCH {path} sha256={}", &hex[..16.min(hex.len())]),
        None => "libil2cpp.so not found in maps or unreadable".to_string(),
    };
    if let Ok(mut g) = state.gate_detail.lock() {
        *g = detail.clone();
    }
    state.refresh_gate();
    log_line(&format!(
        "gate {} client={}/{} detail={}",
        if state.gate_ok.load(Ordering::Relaxed) { "ok" } else { "FAIL (capture disabled)" },
        CLIENT_VERSION_CODE, CLIENT_VERSION_NAME, detail
    ));
}

fn hash_file_range(f: &mut fs::File, offset: u64, len: u64) -> Option<String> {
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut hasher = Sha256::new();
    let mut left = len;
    let mut buf = [0u8; CHUNK_BYTES];
    while left > 0 {
        let want = left.min(CHUNK_BYTES as u64) as usize;
        let n = f.read(&mut buf[..want]).ok()?;
        if n == 0 { return None; }
        hasher.update(&buf[..n]);
        left -= n as u64;
    }
    let mut hex = String::with_capacity(64);
    for b in hasher.finalize().iter() {
        hex.push_str(&format!("{:02x}", b));
    }
    Some(hex)
}

/// 在 apk (zip) 内找 lib/arm64-v8a/libil2cpp.so 条目并哈希 (3.32.2)。
/// 分包 .so 为直接映射要求, 条目应为 stored (method=0) 未压缩;
/// deflated 条目无解压依赖可用, 如实返回 detail 不假装验过。
fn hash_libil2cpp_in_apk(apk_path: &str) -> Option<(String, String)> {
    let mut f = fs::File::open(apk_path).ok()?;
    let file_len = f.metadata().ok()?.len();
    // EOCD: 尾部最多 64KiB+22 找签名 PK\x05\x06
    let tail_len = file_len.min(65_557);
    f.seek(SeekFrom::Start(file_len - tail_len)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let eocd = tail.windows(4).rposition(|w| w == &b"PK\x05\x06"[..])?;
    let rd16 = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let rd32 = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64;
    let cd_size = rd32(&tail, eocd + 12);
    let cd_off = rd32(&tail, eocd + 16);
    if cd_off + cd_size > file_len || cd_size > (64 << 20) {
        return None;
    }
    f.seek(SeekFrom::Start(cd_off)).ok()?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).ok()?;
    let mut i = 0usize;
    while i + 46 <= cd.len() {
        if &cd[i..i + 4] != &b"PK\x01\x02"[..] { break; }
        let method = rd16(&cd, i + 10);
        let comp_size = rd32(&cd, i + 20);
        let name_len = rd16(&cd, i + 28);
        let extra_len = rd16(&cd, i + 30);
        let comment_len = rd16(&cd, i + 32);
        let local_off = rd32(&cd, i + 42);
        let name = String::from_utf8_lossy(&cd[i + 46..(i + 46 + name_len).min(cd.len())]).to_string();
        if name.ends_with("libil2cpp.so") {
            if method != 0 {
                return Some((format!("{apk_path}!{name}"), format!("deflated-method{method}-unverifiable")));
            }
            // local header: 30 字节 + name + extra 后才是数据
            let mut lh = [0u8; 30];
            f.seek(SeekFrom::Start(local_off)).ok()?;
            f.read_exact(&mut lh).ok()?;
            if &lh[0..4] != &b"PK\x03\x04"[..] { return None; }
            let data_off = local_off + 30 + rd16(&lh, 26) as u64 + rd16(&lh, 28) as u64;
            let hex = hash_file_range(&mut f, data_off, comp_size)?;
            return Some((format!("{apk_path}!{name}"), hex));
        }
        i += 46 + name_len + extra_len + comment_len;
    }
    None
}

fn hash_libil2cpp() -> Option<(String, String)> {
    let maps = fs::read_to_string("/proc/self/maps").ok()?;
    let mut seen: Vec<String> = Vec::new();
    let mut apk_candidates: Vec<String> = Vec::new();
    for line in maps.lines() {
        let Some(idx) = line.find('/') else { continue };
        let path = line[idx..].trim().trim_end_matches(" (deleted)").to_string();
        if seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());
        if path.contains("libil2cpp.so") && path.ends_with(".so") {
            if let Ok(mut f) = fs::File::open(&path) {
                if let Ok(meta) = f.metadata() {
                    if let Some(hex) = hash_file_range(&mut f, 0, meta.len()) {
                        return Some((path, hex));
                    }
                }
            }
        }
        // apk 内映射: maps 路径只到 .apk, 不含 libil2cpp.so 字样,
        // 旧过滤 (contains libil2cpp.so) 必然漏掉, 这是门禁必挂的根因之一。
        if path.ends_with(".apk") {
            apk_candidates.push(path);
        }
    }
    let mut mismatch: Option<(String, String)> = None;
    for apk in &apk_candidates {
        if let Some((path, hex)) = hash_libil2cpp_in_apk(apk) {
            if hex == EXPECTED_SO_SHA256 {
                return Some((path, hex));
            }
            mismatch = Some((path, hex));
        }
    }
    if let Some(m) = mismatch {
        return Some(m);
    }
    log_line(&format!(
        "hash gate: no libil2cpp.so file/apk entry found, apk_candidates={}",
        apk_candidates.len()
    ));
    None
}

// ------------------------------------------------------------------ 队列
pub struct Job {
    pub body: Vec<u8>, // C1 解压后响应体拷贝 (已过长度校验, 含 race_scenario); HUD 行时为空
    pub captured_at_ms: i64,
    pub hud_line: Option<String>, // Some = HUD 采样 JSONL 一行 (3.32.5)
}

pub struct Queue {
    inner: Mutex<(VecDeque<Job>, usize)>, // (队列, 排队字节数)
    cond: Condvar,
}

impl Queue {
    pub fn new() -> Self {
        Queue { inner: Mutex::new((VecDeque::new(), 0)), cond: Condvar::new() }
    }
    /// 游戏线程调用: 只入队, 满则丢弃返回 false, 绝不阻塞等待。
    pub fn try_push(&self, job: Job) -> bool {
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let job_bytes = job.body.len() + job.hud_line.as_ref().map(|s| s.len()).unwrap_or(0);
        if g.0.len() >= MAX_QUEUE_ITEMS || g.1 + job_bytes > MAX_QUEUE_BYTES {
            return false;
        }
        g.1 += job_bytes;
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
        g.1 = g.1.saturating_sub(job.body.len() + job.hud_line.as_ref().map(|s| s.len()).unwrap_or(0));
        Some(job)
    }
}

// ------------------------------------------------------------------ hook 观察者
thread_local! {
    static IN_HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// C1 观察者: 既有 DecompressResponse trampoline 在原函数返回后调用,
/// ptr = 解压后 byte[] 返回值。先透传、后观察; 任何失败只计数。
/// 数组布局与 read_il2cpp_byte_array 一致: len(u64)@+24, data@+32。
/// 与 sniff 读取的区别: 不截断 64KiB, 上限 12MiB, 分块拷贝。
pub fn on_decompress_response_ptr(ptr: usize) {
    let Some(state) = STATE.get() else { return };
    if ptr == 0 {
        return;
    }
    // 3.32.11: hits 先计数再判 active, status 不再 hits=0 误导排查;
    // enabled 但门禁未过时缓存最新候选, 过门后 worker 补帧。
    let observe = state.active()
        || (state.config().enabled && !state.runtime_disabled.load(Ordering::Relaxed));
    if !observe {
        state.c1_hits.fetch_add(1, Ordering::Relaxed);
        return;
    }
    IN_HOOK.with(|flag| {
        if flag.get() {
            return;
        }
        flag.set(true);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            let len = std::ptr::read::<u64>((ptr as *const u8).add(24) as *const u64) as usize;
            state.c1_hits.fetch_add(1, Ordering::Relaxed);
            if len == 0 || len > MAX_SECTION_BYTES {
                state.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let data = std::slice::from_raw_parts((ptr as *const u8).add(32), len);
            if !contains_bytes(data, RACE_KEY) {
                return; // 非比赛响应: 只计数不拷贝
            }
            let mut copy = Vec::with_capacity(len);
            for chunk in data.chunks(CHUNK_BYTES) {
                copy.extend_from_slice(chunk);
            }
            let job = Job { body: copy, captured_at_ms: now_ms(), hud_line: None };
            if state.active() {
                if queue().try_push(job) {
                    state.c1_race_hits.fetch_add(1, Ordering::Relaxed);
                } else {
                    state.note_failure("queue_full");
                }
            } else if let Ok(mut p) = PENDING_JOB.lock() {
                *p = Some(job); // 门禁未过: 只留最新一份待补
                state.c1_race_hits.fetch_add(1, Ordering::Relaxed);
            }
        }));
        if result.is_err() {
            state.note_failure("c1_panic");
        }
        flag.set(false);
    });
}

/// [start, start+len) 是否完整落在 /proc/self/maps 可读区间内。
fn readable_range(start: usize, len: usize) -> bool {
    let Some(end) = start.checked_add(len) else { return false };
    let Ok(maps) = fs::read_to_string("/proc/self/maps") else { return false };
    for line in maps.lines() {
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else { continue };
        let Some(perms) = parts.next() else { continue };
        if !perms.starts_with('r') {
            continue;
        }
        let Some((a, b)) = range.split_once('-') else { continue };
        let (Ok(lo), Ok(hi)) = (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16))
        else { continue };
        if lo <= start && end <= hi {
            return true;
        }
    }
    false
}

/// C2 候选校验: ptr 是否像 IL2CPP byte[] (klass 非空对齐, bounds==0,
/// 0<len<=12MiB, 数据区可读)。命中返回 (len, sha256 前 16 hex), 不拷贝内容。
fn probe_byte_array(ptr: usize) -> Option<(usize, String)> {
    if ptr == 0 || ptr % 8 != 0 || !readable_range(ptr, 32) {
        return None;
    }
    let (klass, bounds, len) = unsafe {
        (
            std::ptr::read::<u64>(ptr as *const u64),
            std::ptr::read::<u64>((ptr as *const u8).add(16) as *const u64),
            std::ptr::read::<u64>((ptr as *const u8).add(24) as *const u64) as usize,
        )
    };
    if klass == 0 || klass % 8 != 0 || bounds != 0 || len == 0 || len > MAX_SECTION_BYTES {
        return None;
    }
    if !readable_range(ptr + 32, len) {
        return None;
    }
    let mut hasher = Sha256::new();
    let data = unsafe { std::slice::from_raw_parts((ptr as *const u8).add(32), len) };
    for chunk in data.chunks(CHUNK_BYTES) {
        hasher.update(chunk);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in digest.iter().take(8) {
        hex.push_str(&format!("{:02x}", b));
    }
    Some((len, hex))
}

/// C2 对照 hook: RaceSimulateData.Deserialize(1)。
/// 静态/实例未实证, 三参透传 (ARM64 多余参数被被调方忽略):
///   实例: (this, byte[], MethodInfo*) / 静态: (byte[], MethodInfo*, -)
/// 入口对 arg0/arg1 双候选校验, 只记长度+哈希+命中参数位, 不拷贝内容。
pub extern "C" fn deserialize_hook_handler(a: usize, b: usize, c: usize) -> usize {
    if let Some(state) = STATE.get() {
        if state.active() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut hit = false;
                for (idx, cand) in [(0usize, a), (1usize, b)] {
                    if let Some((len, prefix)) = probe_byte_array(cand) {
                        state.c2_hits.fetch_add(1, Ordering::Relaxed);
                        log_line(&format!(
                            "probe c2 hit arg{idx} len={len} sha256={prefix}"
                        ));
                        hit = true;
                    }
                }
                if !hit {
                    log_line("probe c2 hit but no byte[] candidate (arg0/arg1 rejected)");
                }
            }));
        }
    }
    unsafe {
        let trampoline = crate::interceptor_get_trampoline(deserialize_hook_handler as usize);
        if trampoline == 0 {
            return 0;
        }
        type FnType = unsafe extern "C" fn(usize, usize, usize) -> usize;
        let original: FnType = std::mem::transmute(trampoline);
        original(a, b, c)
    }
}

// ------------------------------------------------------------------ 三段提取
pub struct Capture {
    pub race_scenario: String,
    pub race_horse_data: String,
    pub trained_characters: String,
}

fn sanitize_key(k: &str) -> String {
    k.chars()
        .take(64)
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect()
}

/// 顶层键名清单 (probe 阶段对账用, 只打键名不打值)。
/// 依次试 msgpack (rmpv) / JSON (serde_json) 顶层 map 键;
/// 都失败回退候选串扫描 (仅示意, 不作字段对应结论)。
pub fn top_level_keys(body: &[u8]) -> Vec<String> {
    if let Ok(rmpv::Value::Map(pairs)) = rmpv::decode::read_value(&mut &body[..]) {
        let keys: Vec<String> = pairs
            .iter()
            .filter_map(|(k, _)| match k {
                rmpv::Value::String(s) => s.as_str().map(sanitize_key),
                _ => None,
            })
            .take(64)
            .collect();
        if !keys.is_empty() {
            return keys;
        }
    }
    if let Ok(serde_json::Value::Object(map)) =
        serde_json::from_slice::<serde_json::Value>(body)
    {
        return map.keys().take(64).map(|k| sanitize_key(k)).collect();
    }
    let text = String::from_utf8_lossy(body);
    let mut keys = Vec::new();
    for cand in ["race_scenario", "race_horse_data", "trained_character"] {
        if text.contains(cand) {
            keys.push(cand.to_string());
        }
    }
    keys
}

/// 三段提取保留作兼容 (RaceAnalyzer txt 口径); 3.32.5 capture 主路走
/// extract_capture_json 全包落盘, 不再因三段映射未确认整场丢弃。
pub fn extract_capture(_body: &[u8]) -> Result<Capture, &'static str> {
    Err("field_mapping_unconfirmed")
}

fn b64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for ch in data.chunks(3) {
        let b = [ch[0], *ch.get(1).unwrap_or(&0), *ch.get(2).unwrap_or(&0)];
        out.push(T[(b[0] >> 2) as usize] as char);
        out.push(T[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if ch.len() > 1 { T[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
        out.push(if ch.len() > 2 { T[(b[2] & 63) as usize] as char } else { '=' });
    }
    out
}

fn is_sensitive_key(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    REDACT_KEYS.iter().any(|s| l == *s || l.contains(s)) || l.contains("viewer")
}

/// 实例 ID 类键 (3.32.7): trained_chara_id 家族含 owner_/partner_ 前缀变体,
/// single_mode_chara_id 同理。不抹成统一 [REDACTED] (会断同文件内
/// race_horse_data <-> trained_chara_array 的 join), 改进程内盐哈希:
/// 同进程同 ID 同哈希 (join 保留), 盐不落盘、跨进程不可关联,
/// 小整数 ID 也无法离线枚举反推。0/空/null 表示无此马, 原样保留。
fn is_hash_id_key(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    HASH_ID_KEYS.iter().any(|s| l.contains(s))
}

const HASH_ID_KEYS: &[&str] = &["trained_chara_id", "single_mode_chara_id"];

fn hash_salt() -> &'static [u8] {
    static SALT: OnceLock<Vec<u8>> = OnceLock::new();
    SALT.get_or_init(|| {
        let mut buf = vec![0u8; 16];
        if let Ok(mut f) = fs::File::open("/dev/urandom") {
            if f.read_exact(&mut buf).is_ok() {
                return buf;
            }
        }
        // urandom 不可用兜底: 时间+pid 混合 (仍不落盘)
        let seed = (now_ms() as u64) ^ ((std::process::id() as u64) << 32);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (seed >> ((i % 8) * 8)) as u8 ^ (i as u8).wrapping_mul(0x9e);
        }
        buf
    })
}

fn hash_id_value(canonical: &str) -> String {
    let mut h = Sha256::new();
    h.update(hash_salt());
    h.update([0u8]);
    h.update(canonical.as_bytes());
    let digest = h.finalize();
    let mut out = String::from("tc:");
    for b in digest.iter().take(12) {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub(crate) fn redact_json_value(v: &mut serde_json::Value) {
    redact_json_value_depth(v, 0)
}

fn redact_json_value_depth(v: &mut serde_json::Value, depth: usize) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                if is_hash_id_key(k) {
                    let replacement = match &*val {
                        serde_json::Value::Null => None,
                        serde_json::Value::Number(n) if n.as_i64() == Some(0) => None,
                        serde_json::Value::String(t) if t.is_empty() => None,
                        serde_json::Value::String(t) => Some(hash_id_value(t)),
                        other => Some(hash_id_value(&other.to_string())),
                    };
                    if let Some(r) = replacement {
                        *val = serde_json::Value::String(r);
                    }
                } else if is_sensitive_key(k) {
                    *val = serde_json::Value::String("[REDACTED]".to_string());
                } else {
                    redact_json_value_depth(val, depth);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for val in arr.iter_mut() { redact_json_value_depth(val, depth); }
        }
        // 字符串内嵌 JSON (3.32.7): 标识藏在 stringified 子包里时
        // 只走 Object/Array 会整段漏过; 可解析为 Object/Array 的字符串
        // 递归脱敏后回写, 深度上限防病态嵌套。
        serde_json::Value::String(t) if depth < 16 => {
            let trimmed = t.trim_start();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                if let Ok(mut inner) = serde_json::from_str::<serde_json::Value>(t) {
                    if inner.is_object() || inner.is_array() {
                        redact_json_value_depth(&mut inner, depth + 1);
                        if let Ok(text) = serde_json::to_string(&inner) {
                            *t = text;
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// 落盘前全文复核 (3.32.7, fail-closed): 序列化文本中任一敏感键的
/// 值不是 [REDACTED]/tc:哈希/空/0/null 即判泄漏, 整场丢弃不落盘。
/// 同时查普通形 "key": 与转义形 \"key\": (内嵌 JSON 未被递归覆盖时兜底)。
/// race_scenario 为标准 base64 (无引号/冒号/下划线), 不会误报。
pub(crate) fn verify_redacted_text(text: &str) -> bool {
    const VERIFY_KEYS: &[&str] = &[
        "sid", "viewer_id", "owner_viewer_id", "trainer_name",
        "owner_trainer_name", "owner_name", "user_name", "circle_name",
        "trained_chara_id", "owner_trained_chara_id",
        "partner_trained_chara_id", "single_mode_chara_id",
        "token", "access_token", "refresh_token", "password",
        "secret", "api_key", "auth", "session", "uid",
    ];
    for key in VERIFY_KEYS {
        for pat in [format!("\"{key}\""), format!("\\\"{key}\\\"")] {
            let mut from = 0usize;
            while let Some(rel) = text[from..].find(&pat) {
                let after = from + rel + pat.len();
                let rest = text[after..].trim_start();
                // 键名作为普通字符串值出现时后面不是冒号, 跳过
                let Some(rest) = rest.strip_prefix(':') else {
                    from = after;
                    continue;
                };
                let rest = rest.trim_start();
                let ok = if let Some(r) = rest.strip_prefix("\"").or_else(|| rest.strip_prefix("\\\"")) {
                    // 字符串值: 取到闭合引号 (转义形闭合为 \\")
                    let end = r.find("\"").unwrap_or(r.len());
                    // 转义形闭合 \\" 时 val 尾带反斜杠, 剥掉再比
                    let val = r[..end].strip_suffix('\\').unwrap_or(&r[..end]);
                    val == "[REDACTED]" || val.starts_with("tc:") || val.is_empty()
                } else if rest.starts_with("null") || rest.starts_with("true") || rest.starts_with("false") {
                    true
                } else {
                    // 数值: 只允许 0
                    let num: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-').collect();
                    num == "0" || num == "0.0"
                };
                if !ok {
                    return false;
                }
                from = after;
            }
        }
    }
    true
}

fn rmpv_to_json(v: &rmpv::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        rmpv::Value::Nil => J::Null,
        rmpv::Value::Boolean(b) => J::Bool(*b),
        rmpv::Value::Integer(i) => {
            if let Some(x) = i.as_i64() { J::Number(x.into()) }
            else if let Some(x) = i.as_u64() { J::Number(x.into()) }
            else { J::Null }
        }
        rmpv::Value::F32(f) => serde_json::Number::from_f64(*f as f64).map(J::Number).unwrap_or(J::Null),
        rmpv::Value::F64(f) => serde_json::Number::from_f64(*f).map(J::Number).unwrap_or(J::Null),
        rmpv::Value::String(s) => J::String(s.as_str().unwrap_or("").to_string()),
        rmpv::Value::Binary(b) => {
            let mut m = serde_json::Map::new();
            m.insert("$binary_b64".to_string(), J::String(b64_encode(b)));
            m.insert("$binary_len".to_string(), J::Number((b.len() as u64).into()));
            J::Object(m)
        }
        rmpv::Value::Array(a) => J::Array(a.iter().map(rmpv_to_json).collect()),
        rmpv::Value::Map(pairs) => {
            let mut m = serde_json::Map::new();
            for (k, val) in pairs {
                let key = match k {
                    rmpv::Value::String(s) => s.as_str().unwrap_or("").to_string(),
                    rmpv::Value::Integer(i) => i.to_string(),
                    other => format!("{other:?}"),
                };
                m.insert(key, rmpv_to_json(val));
            }
            J::Object(m)
        }
        rmpv::Value::Ext(ty, b) => {
            let mut m = serde_json::Map::new();
            m.insert("$ext_type".to_string(), J::Number((*ty as i64).into()));
            m.insert("$ext_b64".to_string(), J::String(b64_encode(b)));
            J::Object(m)
        }
    }
}

/// C1 响应体 -> 脱敏 JSON 全包 (3.32.5)。msgpack 优先, JSON 次之;
/// 两者都解析失败 fail-closed Err (不落原始二进制, 防 viewer_id 等明文外泄)。
/// 响应体 -> JSON Value (msgpack/JSON 双路, 供 matsuri_frame 复用同一解析口径)。
/// 解析失败 None (fail-closed, 不落原始二进制)。
pub(crate) fn body_to_json_value(body: &[u8]) -> Option<serde_json::Value> {
    let mut value = if let Ok(v) = rmpv::decode::read_value(&mut &body[..]) {
        // msgpack 误判防护: 顶层须为 Map/Array 才采信 (JSON 文本首字节
        // '{' 会被 msgpack 读成 fixmap 残缺值, 故 JSON 先行更稳)
        if matches!(v, rmpv::Value::Map(_) | rmpv::Value::Array(_)) {
            rmpv_to_json(&v)
        } else if let Ok(j) = serde_json::from_slice::<serde_json::Value>(body) {
            j
        } else {
            return None;
        }
    } else if let Ok(j) = serde_json::from_slice::<serde_json::Value>(body) {
        j
    } else {
        return None;
    };
    // JSON 文本被 msgpack 误读成 Map 的情形: body 以 { 或 [ 开头且 JSON 可解析时以 JSON 为准
    let first = body.iter().find(|b| !b.is_ascii_whitespace());
    if matches!(first, Some(b'{') | Some(b'[')) {
        if let Ok(j) = serde_json::from_slice::<serde_json::Value>(body) {
            value = j;
        }
    }
    Some(value)
}

pub fn extract_capture_json(body: &[u8]) -> Result<String, &'static str> {
    let mut value = body_to_json_value(body).ok_or("body_parse_failed")?;
    redact_json_value(&mut value);
    let text = serde_json::to_string(&value).map_err(|_| "json_serialize_failed")?;
    if !verify_redacted_text(&text) {
        return Err("redact_verify_failed");
    }
    if text.len() > MAX_TOTAL_BYTES {
        return Err("total_too_large");
    }
    Ok(text)
}

pub fn validate_section(s: &str) -> Result<(), &'static str> {
    if s.is_empty() {
        return Err("empty_section");
    }
    if s.len() > MAX_SECTION_BYTES {
        return Err("section_too_large");
    }
    if s.bytes().any(|b| b == 0 || (b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t'))) {
        return Err("bad_content");
    }
    Ok(())
}

// ------------------------------------------------------------------ 脱敏
// 抹除键表 (3.32.7 补 owner_name/owner_trainer_name/trainer_name/user_name/
// circle_name; 首份 race.json 实测漏项即 owner_* 两个名字键)。
// 长键在前: redact_section 子串匹配时先命中完整键名。
const REDACT_KEYS: &[&str] = &[
    "owner_trainer_name", "owner_viewer_id", "owner_name", "trainer_name",
    "viewer_id", "user_name", "circle_name", "access_token", "refresh_token",
    "api_key", "password", "session", "secret", "token", "auth", "sid", "uid",
];

/// 默认脱敏 (移植 race_store::default_redact 语义): 抹 key=value / "key":"value" /
/// key: value 三形的值为 [REDACTED]。返回 Err -> 整场丢弃 (fail-closed)。
/// 兜底非保证: 入库前 Muse 侧二次扫描。
pub fn redact_section(content: &mut String) -> Result<(), &'static str> {
    for key in REDACT_KEYS {
        redact_section_key(content, key, false);
    }
    for key in HASH_ID_KEYS {
        redact_section_key(content, key, true);
    }
    Ok(())
}

fn redact_section_key(content: &mut String, key: &str, hash: bool) {
    let mut search_from = 0usize;
    loop {
        // ascii 小写保字节长度, 索引与原文对齐
        let lower = content.to_ascii_lowercase();
        let Some(rel) = lower[search_from..].find(key) else { break };
        let kstart = search_from + rel;
        let after_key = kstart + key.len();
        let rest = &content[after_key..];
        let Some(sep_rel) = rest.find(['=', ':']) else { break };
        if sep_rel > 4 {
            search_from = after_key;
            continue; // key 与分隔符太远, 多半不是键值对
        }
        let vstart = after_key + sep_rel + 1;
        let vrest = &content[vstart..];
        let lead = vrest.len() - vrest.trim_start_matches([' ', '"', '\'']).len();
        let quoted = vrest[..lead].contains('"') || vrest[..lead].contains('\'');
        let vstart = vstart + lead;
        // 引号值取到闭合引号 (名字可含空格/逗号, 按分隔符截断会漏后半截)
        let vend = if quoted {
            content[vstart..]
                .find(['"', '\''])
                .map(|i| vstart + i)
                .unwrap_or(content.len())
        } else {
            content[vstart..]
                .find(['"', '\'', ',', ' ', '\n', '\r', '}', ']'])
                .map(|i| vstart + i)
                .unwrap_or(content.len())
        };
        if vend > vstart {
            let raw = content[vstart..vend].to_string();
            if raw == "[REDACTED]" || raw.starts_with("tc:") || (hash && raw == "0") {
                search_from = vend;
                continue;
            }
            let replacement = if hash { hash_id_value(&raw) } else { "[REDACTED]".to_string() };
            content.replace_range(vstart..vend, &replacement);
            search_from = vstart + replacement.len();
        } else {
            search_from = after_key;
        }
    }
}

pub fn redact_capture(cap: &mut Capture) -> Result<(), &'static str> {
    redact_section(&mut cap.race_scenario)?;
    redact_section(&mut cap.race_horse_data)?;
    redact_section(&mut cap.trained_characters)?;
    Ok(())
}

// ------------------------------------------------------------------ 序列化/落盘
/// RaceAnalyzer 三段 txt (段头各占一行, 段间空行, 末尾换行)。
pub fn serialize_capture(cap: &Capture) -> Result<String, &'static str> {
    validate_section(&cap.race_scenario)?;
    validate_section(&cap.race_horse_data)?;
    validate_section(&cap.trained_characters)?;
    let txt = format!(
        "Race Scenario:\n{}\n\nRace Horse Data Array\n{}\n\nTrained Characters:\n{}\n",
        cap.race_scenario.trim(),
        cap.race_horse_data.trim(),
        cap.trained_characters.trim()
    );
    if txt.len() > MAX_TOTAL_BYTES {
        return Err("total_too_large");
    }
    Ok(txt)
}

/// 文件名 "yy-MM-dd HH-mm-ss-fff race.txt"。
/// TODO(probe): 现按 UTC 拆分; 与 race_store 本地时区约定对账后加偏移,
/// manifest 的 captured_at_ms 为准。
pub fn format_filename(wall_ms: i64) -> String {
    let secs = wall_ms.div_euclid(1000);
    let ms = wall_ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (hh, mm, ss) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    // civil-from-days (Howard Hinnant 算法)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:02}-{:02}-{:02} {:02}-{:02}-{:02}-{:03} race.txt", y % 100, m, d, hh, mm, ss, ms)
}

/// 原子落盘: tmp -> <=64KiB 分块写 -> fsync -> rename -> fsync 目录; 已存在不覆盖。
pub fn write_atomic(dir: &Path, filename: &str, content: &str) -> Result<(), &'static str> {
    fs::create_dir_all(dir).map_err(|_| "io_mkdir")?;
    let target = dir.join(filename);
    if target.exists() {
        return Err("exists");
    }
    let tmp = dir.join(format!(".{filename}.tmp"));
    let write_tmp = || -> Result<(), &'static str> {
        let mut f = fs::File::create(&tmp).map_err(|_| "io_create")?;
        for chunk in content.as_bytes().chunks(CHUNK_BYTES) {
            f.write_all(chunk).map_err(|_| "io_write")?;
        }
        f.sync_all().map_err(|_| "io_fsync")?;
        Ok(())
    };
    if let Err(e) = write_tmp() {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if target.exists() {
        let _ = fs::remove_file(&tmp);
        return Err("exists");
    }
    fs::rename(&tmp, &target).map_err(|_| "io_rename")?;
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// 配额检查: 文件数/总字节任一触顶 -> 停采 (不自动删旧文件)。
pub fn quota_exceeded(dir: &Path, cfg: &Config) -> (bool, usize) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x == "txt" || x == "json" || x == "jsonl") {
                count += 1;
                bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    (count >= cfg.max_files || bytes >= cfg.max_total_bytes, count)
}

pub(crate) fn append_manifest(dir: &Path, name: &str, line: &str) {
    // manifest 写失败不删已落盘 txt; 下次以目录扫描对账。
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(dir.join(name)) {
        let _ = writeln!(f, "{line}");
        let _ = f.sync_all();
    }
}

// ------------------------------------------------------------------ 工作线程
pub fn worker_loop(state: &State, queue: &Queue, sdcard_root: &Path, running: &AtomicBool) {
    let races_dir: PathBuf = pick_races_dir(sdcard_root);
    let mut hud_file: Option<PathBuf> = None;
    let mut hud_last_ms: i64 = 0;
    while running.load(Ordering::Relaxed) {
        let job = match queue.pop_timeout(Duration::from_millis(500)) {
            Some(j) => j,
            None => {
                // 3.32.11: 门禁刚过时补处理缓存候选 (中途开启立即补帧)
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
            continue; // 关采集后队列残留直接丢弃
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(line) = &job.hud_line {
                // HUD 采样行 append 到本场 *-hud.jsonl; 30s 无新行视为新场换文件
                if hud_file.is_none() || job.captured_at_ms - hud_last_ms > 30_000 {
                    let name = format_filename(job.captured_at_ms)
                        .replace(" race.txt", "-hud.jsonl");
                    hud_file = Some(races_dir.join(name));
                    log_line(&format!("hud sample file={}", hud_file.as_ref().unwrap().display()));
                }
                hud_last_ms = job.captured_at_ms;
                let path = hud_file.clone().unwrap();
                let wrote = fs::create_dir_all(&races_dir).is_ok()
                    && fs::OpenOptions::new().create(true).append(true).open(&path)
                        .and_then(|mut f| writeln!(f, "{line}"))
                        .is_ok();
                if wrote {
                    state.hud_written.fetch_add(1, Ordering::Relaxed);
                    state.note_success();
                } else {
                    state.note_failure("hud_write");
                }
                return;
            }
            match state.config().mode {
                Mode::Probe => {
                    // 冒烟版: 只打长度+哈希+键名, 不落盘任何内容。
                    log_line(&format!(
                        "probe c1 hit len={} sha256={} keys={:?}",
                        job.body.len(),
                        sha256_prefix(&job.body),
                        top_level_keys(&job.body)
                    ));
                    state.note_success();
                }
                Mode::Capture => {
                    let (over, _) = quota_exceeded(&races_dir, &state.config());
                    if over {
                        log_line("quota exceeded: capture stopped (files kept)");
                        state.runtime_disabled.store(true, Ordering::Relaxed);
                        return;
                    }
                    match process_capture(&job, &races_dir) {
                        Ok(filename) => {
                            state.written.fetch_add(1, Ordering::Relaxed);
                            state.note_success();
                            log_line(&format!("capture written file={filename}"));
                        }
                        Err(e) => state.note_failure(e),
                    }
                }
            }
        }));
        if result.is_err() {
            state.note_failure("worker_panic");
        }
    }
}

fn process_capture(job: &Job, races_dir: &Path) -> Result<String, &'static str> {
    // 3.32.5: 全包脱敏 JSON 落盘 (含 race_scenario 原文段), 不再等三段映射
    let txt = extract_capture_json(&job.body)?;
    let filename = format_filename(job.captured_at_ms).replace(" race.txt", " race.json");
    write_atomic(races_dir, &filename, &txt)?;
    append_manifest(
        races_dir,
        MANIFEST_NAME,
        &format!(
            "{{\"file\":\"{}\",\"sha256\":\"{}\",\"bytes\":{},\"body_len\":{},\
             \"body_sha256\":\"{}\",\"keys\":{:?},\"source\":\"c1-capture\",\
             \"client\":\"{}/{}\",\"captured_at_ms\":{}}}",
            filename,
            sha256_hex(txt.as_bytes()),
            txt.len(),
            job.body.len(),
            sha256_prefix(&job.body),
            top_level_keys(&job.body),
            CLIENT_VERSION_CODE,
            CLIENT_VERSION_NAME,
            job.captured_at_ms
        ),
    );
    Ok(filename)
}

// ------------------------------------------------------------------ HUD 采样 (3.32.5)
// hook Gallop.HorseRaceInfoReplay.get_RunMotionSpeed (每帧每马, TLG/HUD 同点),
// 先透传原函数, 后 10Hz/马节流读字段直读采样, JSONL 入队工作线程落盘。
// 字段偏移由 ci_patch43 安装尾部按名解析 (find_field_offset 走父类链) 后登记,
// 不硬编码 RVA/偏移。722 实物: _hp/_maxHp/_distance/_laneDistance/_lastSpeed/
// _phase/_skillManager 在 HorseRaceInfo, _usedSkillIdList 在 SkillManager,
// CurOrder 为自动属性 backing field。
#[derive(Clone, Copy)]
pub struct HudOffsets {
    pub hp: i32,
    pub max_hp: i32,
    pub distance: i32,
    pub lane_distance: i32,
    pub last_speed: i32,
    pub phase: i32,
    pub cur_order: i32,
    pub skill_manager: i32,
    pub used_skill_id_list: i32,
}

static HUD_OFFSETS: Mutex<Option<HudOffsets>> = Mutex::new(None);
static HUD_LAST_SAMPLE: Mutex<Option<std::collections::HashMap<usize, i64>>> = Mutex::new(None);

/// 3.32.7 开闸门闪退热修: hook 安装防重入。capture-on/status 在 HTTP 线程
/// 重试 install_api_sniff_hooks, 与初始化线程并发时旧代码靠 hud_hooked
/// 布尔守卫 (hook 成功后才置位), 两线程可同时 interceptor_hook 同一地址,
/// trampoline 指向 handler 自身 -> 首帧 (开闸) 无限递归栈溢出闪退。
/// claim 用 CAS 原子占位, 失败释放可重试。
static HUD_INSTALL_CLAIM: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static C2_INSTALL_CLAIM: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn claim_hud_install() -> bool {
    !hud_hooked()
        && HUD_INSTALL_CLAIM
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
}

pub fn release_hud_install_claim() {
    HUD_INSTALL_CLAIM.store(false, Ordering::SeqCst);
}

pub fn claim_c2_install() -> bool {
    !c2_hooked()
        && C2_INSTALL_CLAIM
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
}

pub fn release_c2_install_claim() {
    C2_INSTALL_CLAIM.store(false, Ordering::SeqCst);
}

pub fn register_hud_offsets(off: HudOffsets) {
    let scalar_ok = [off.hp, off.max_hp, off.distance, off.lane_distance,
                     off.last_speed, off.phase, off.cur_order]
        .iter()
        .all(|&o| (16..=4096).contains(&o));
    if !scalar_ok {
        note_hud_install_failed("hud offsets out of range, sampling disabled");
        return;
    }
    if let Ok(mut g) = HUD_OFFSETS.lock() {
        *g = Some(off);
    }
    log_line(&format!(
        "hud offsets hp={} max_hp={} distance={} lane={} last_speed={} phase={} order={} skill_mgr={} used_list={}",
        off.hp, off.max_hp, off.distance, off.lane_distance, off.last_speed,
        off.phase, off.cur_order, off.skill_manager, off.used_skill_id_list
    ));
}

pub fn note_hud_hooked(addr: usize) {
    let s = init_once();
    s.hud_hooked.store(true, Ordering::Relaxed);
    if let Ok(mut d) = s.hud_detail.lock() {
        *d = format!("get_RunMotionSpeed hooked@0x{:x}", addr);
    }
    log_line(&format!("hud get_RunMotionSpeed hooked at 0x{:x}", addr));
}

pub fn note_hud_install_failed(detail: &str) {
    let s = init_once();
    if let Ok(mut d) = s.hud_detail.lock() {
        *d = detail.to_string();
    }
    log_line(&format!("hud install failed: {detail}"));
}

fn read_f32_at(obj: usize, offset: i32) -> Option<f32> {
    if obj == 0 || offset < 0 {
        return None;
    }
    let v = unsafe { std::ptr::read_unaligned::<f32>((obj as *const u8).add(offset as usize) as *const f32) };
    if v.is_finite() { Some(v) } else { None }
}

fn read_i32_at(obj: usize, offset: i32) -> Option<i32> {
    if obj == 0 || offset < 0 {
        return None;
    }
    Some(unsafe { std::ptr::read_unaligned::<i32>((obj as *const u8).add(offset as usize) as *const i32) })
}

fn read_ptr_at_usize(obj: usize, offset: i32) -> usize {
    if obj == 0 || offset < 0 {
        return 0;
    }
    unsafe { std::ptr::read_unaligned::<usize>((obj as *const u8).add(offset as usize) as *const usize) }
}

/// SkillManager._usedSkillIdList (List<int>) 直读: List 布局
/// _items ptr@+16, _size i32@+24; int[] len@+24, data@+32。
fn read_used_skill_ids(horse: usize, off: &HudOffsets) -> Vec<i32> {
    let sm = read_ptr_at_usize(horse, off.skill_manager);
    if sm == 0 || sm % 8 != 0 {
        return Vec::new();
    }
    let list = read_ptr_at_usize(sm, off.used_skill_id_list);
    if list == 0 || list % 8 != 0 {
        return Vec::new();
    }
    let items = read_ptr_at_usize(list, 16);
    let size = read_i32_at(list, 24).unwrap_or(0);
    if items == 0 || items % 8 != 0 || size <= 0 || size > 64 {
        return Vec::new();
    }
    let arr_len = unsafe {
        std::ptr::read_unaligned::<u64>((items as *const u8).add(24) as *const u64)
    } as usize;
    let n = (size as usize).min(arr_len).min(64);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let v = unsafe {
            std::ptr::read_unaligned::<i32>((items as *const u8).add(32 + i * 4) as *const i32)
        };
        if v > 0 {
            out.push(v);
        }
    }
    out
}

fn fmt_opt_f32(v: Option<f32>) -> String {
    match v {
        Some(x) => format!("{:.4}", x),
        None => "null".to_string(),
    }
}

thread_local! {
    static IN_HUD_HANDLER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// get_RunMotionSpeed hook: (this, MethodInfo*) -> f32。先透传, 后采样。
pub extern "C" fn run_motion_speed_hook_handler(this: usize, method_info: usize) -> f32 {
    let reentered = IN_HUD_HANDLER.with(|c| c.replace(true));
    if reentered { return 0.0; }
    let result = run_motion_speed_inner(this, method_info);
    IN_HUD_HANDLER.with(|c| c.set(false));
    result
}

fn run_motion_speed_inner(this: usize, method_info: usize) -> f32 {
    let result = unsafe {
        let trampoline = crate::interceptor_get_trampoline(run_motion_speed_hook_handler as usize);
        if trampoline == 0 {
            return 0.0;
        }
        type FnType = unsafe extern "C" fn(usize, usize) -> f32;
        let original: FnType = std::mem::transmute(trampoline);
        original(this, method_info)
    };
    if let Some(state) = STATE.get() {
        if state.active() && state.config().mode == Mode::Capture && this != 0 {
            state.hud_hits.fetch_add(1, Ordering::Relaxed);
            let now = now_ms();
            let due = {
                let mut guard = match HUD_LAST_SAMPLE.lock() {
                    Ok(g) => g,
                    Err(_) => return result,
                };
                let map = guard.get_or_insert_with(std::collections::HashMap::new);
                if map.len() > 64 {
                    map.retain(|_, &mut last| now - last < 30_000);
                }
                let last = map.get(&this).copied().unwrap_or(0);
                if now - last >= 100 {
                    map.insert(this, now);
                    true
                } else {
                    false
                }
            };
            if due {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let off = match HUD_OFFSETS.lock() {
                        Ok(g) => *g,
                        Err(_) => None,
                    };
                    let Some(off) = off else { return };
                    // 3.32.8: 停用 _skillManager->_usedSkillIdList 深层解引用 (开闸闪退)
                    let _ = read_used_skill_ids;
                    let used: Vec<i32> = Vec::new();
                    let hp = read_f32_at(this, off.hp);
                    let max_hp = read_f32_at(this, off.max_hp);
                    match (hp, max_hp) {
                        (Some(h), Some(m)) if m > 0.0 && h >= 0.0 && h <= m * 1.5 => {}
                        _ => return,
                    }
                    let line = format!(
                        "{{\"type\":\"hud\",\"t_ms\":{},\"horse\":\"{}\",\"d\":{},\"lane\":{},\"sp\":{},\"rms\":{},\"hp\":{},\"max_hp\":{},\"ord\":{},\"ph\":{},\"used_skill_ids\":{:?}}}",
                        now,
                        sha256_prefix(&this.to_le_bytes()),
                        fmt_opt_f32(read_f32_at(this, off.distance)),
                        fmt_opt_f32(read_f32_at(this, off.lane_distance)),
                        fmt_opt_f32(read_f32_at(this, off.last_speed)),
                        fmt_opt_f32(if result.is_finite() { Some(result) } else { None }),
                        fmt_opt_f32(read_f32_at(this, off.hp)),
                        fmt_opt_f32(read_f32_at(this, off.max_hp)),
                        read_i32_at(this, off.cur_order).map(|v| v.to_string()).unwrap_or_else(|| "null".to_string()),
                        read_i32_at(this, off.phase).map(|v| v.to_string()).unwrap_or_else(|| "null".to_string()),
                        used,
                    );
                    if !queue().try_push(Job { body: Vec::new(), captured_at_ms: now, hud_line: Some(line) }) {
                        state.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }));
            }
        }
    }
    result
}

// ------------------------------------------------------------------ 18765 端点
// 已登记 ENDPOINTS 表 (ci_patch43): GET /race-capture/status,
// POST /race-capture/disable, GET /race-capture/manifest。
// 3.32.5: probe-on/capture-on 网页开关 (18765 只绑本机, 用户明确要求)。
pub fn dispatch(path: &str, req: &str) -> Option<String> {
    match path {
        "/race-capture/status" => {
            let state = init_once();
            reload_config(state, "status");
            retry_sniff_install_if_needed();
            let races_dir = pick_races_dir(Path::new(SDCARD_ROOT));
            let (_, count) = quota_exceeded(&races_dir, &state.config());
            Some(state.status_json(queue().depth(), count))
        }
        "/race-capture/probe-on" => Some(web_enable_probe()),
        "/race-capture/probe-off" => Some(web_disable_probe()),
        "/race-capture/capture-on" => Some(web_enable_capture()),
        "/race-capture/capture-off" => Some(web_disable_capture()),
        "/race-capture/disable" => {
            if !req.starts_with("POST ") {
                return Some("{\"ok\":false,\"error\":\"POST required\"}".to_string());
            }
            init_once().disable_runtime();
            Some("{\"ok\":true,\"runtime_disabled\":true}".to_string())
        }
        "/race-capture/manifest" => {
            let _ = init_once();
            let text = races_dir_candidates(Path::new(SDCARD_ROOT))
                .iter()
                .find_map(|d| fs::read_to_string(d.join(MANIFEST_NAME)).ok())
                .unwrap_or_default();
            let lines: Vec<&str> = text
                .lines()
                .filter(|l| l.trim_start().starts_with('{'))
                .collect();
            let tail = &lines[lines.len().saturating_sub(500)..];
            Some(format!("{{\"manifest\":[{}]}}", tail.join(",")))
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ 自测
// TODO(probe): 补齐到 race_store 60 项等价覆盖; 现为子集, CI 不跑 host test
// (cdylib + Android 目标), 仅作语义锚点。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_default_off() {
        assert!(!parse_config("{}").enabled);
        assert!(!parse_config("not json").enabled);
        assert!(!parse_config(r#"{"enabled":true}"#).enabled); // 无 mode -> 关
        let c = parse_config(r#"{"enabled":true,"mode":"probe"}"#);
        assert!(c.enabled && c.mode == Mode::Probe);
    }

    #[test]
    fn config_candidates_order() {
        let c = config_candidates(Path::new("/sdcard"));
        assert_eq!(c.len(), 3);
        assert!(c[0].to_string_lossy().contains("Android/media/"));
        assert!(c[1].to_string_lossy().contains("Android/data/"));
        assert!(c[2].to_string_lossy().ends_with("Download/uma_so/race_capture.json"));
    }

    #[test]
    fn sha256_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn breaker_disables() {
        let s = State::new(parse_config(r#"{"enabled":true,"mode":"probe"}"#));
        s.hash_ok.store(true, Ordering::Relaxed);
        s.c1_hooked.store(true, Ordering::Relaxed);
        s.refresh_gate();
        assert!(s.active());
        for _ in 0..BREAKER_FAIL_THRESHOLD {
            s.note_failure("x");
        }
        assert!(!s.active());
    }

    #[test]
    fn redact_and_serialize() {
        let mut cap = Capture {
            race_scenario: "AAAA".into(),
            race_horse_data: r#"[{"viewer_id":12345,"x":1}]"#.into(),
            trained_characters: r#"{"token":"abc","y":2}"#.into(),
        };
        redact_capture(&mut cap).unwrap();
        assert!(!cap.race_horse_data.contains("12345"));
        assert!(!cap.trained_characters.contains("abc"));
        let txt = serialize_capture(&cap).unwrap();
        assert!(txt.starts_with("Race Scenario:\nAAAA\n\nRace Horse Data Array\n"));
        assert!(txt.contains("\n\nTrained Characters:\n"));
    }

    #[test]
    fn validate_rejects() {
        assert!(validate_section("").is_err());
        assert!(validate_section("a\0b").is_err());
        assert!(validate_section("ok\nline").is_ok());
    }

    #[test]
    fn filename_shape() {
        // 2026-12-23T00:00:00Z = 1797984000s
        assert_eq!(format_filename(1_797_984_000_042), "26-12-23 00-00-00-042 race.txt");
    }

    #[test]
    fn keys_json() {
        let keys = top_level_keys(br#"{"race_scenario":"x","other":1}"#);
        assert!(keys.contains(&"race_scenario".to_string()));
    }

    #[test]
    fn extract_unconfirmed_fails_closed() {
        assert!(extract_capture(b"{}").is_err());
    }

    #[test]
    fn capture_json_redacts() {
        let out = extract_capture_json(
            br#"{"race_scenario":"AAAA","viewer_id":12345,"nested":{"token":"abc"}}"#,
        )
        .unwrap();
        assert!(out.contains("race_scenario"));
        assert!(!out.contains("12345"));
        assert!(!out.contains("abc"));
        assert!(out.contains("[REDACTED]"));
    }

    #[test]
    fn capture_msgpack_redacts() {
        // {"race_scenario":"AAAA","viewer_id":12345} 手写 msgpack
        let mut body = vec![0x82u8];
        body.push(0xad);
        body.extend_from_slice(b"race_scenario");
        body.push(0xa4);
        body.extend_from_slice(b"AAAA");
        body.push(0xa9);
        body.extend_from_slice(b"viewer_id");
        body.extend_from_slice(&[0xcd, 0x30, 0x39]); // uint16 12345
        let out = extract_capture_json(&body).unwrap();
        assert!(out.contains("race_scenario"));
        assert!(!out.contains("12345"));
    }

    #[test]
    fn capture_json_redacts_owner_names_and_trained_ids() {
        // 首份 race.json 实测漏项回归: owner_name/owner_trainer_name 明文,
        // trained_chara_id 家族明文; sid/viewer/trainer 本已抹除一并断言。
        let out = extract_capture_json(
            br#"{"data_headers":{"sid":"s3cr3t-sid","viewer_id":987654321},
                 "data":{"race_horse_data_array":[
                   {"trainer_name":"AliceTrainer","owner_trainer_name":"Bob Owner",
                    "owner_viewer_id":111222333,"trained_chara_id":4242,
                    "owner_trained_chara_id":777,"partner_trained_chara_id":888,
                    "single_mode_chara_id":999,"chara_id":1001,"skill_id":200011}],
                  "practice_partner_owner_info_array":[{"owner_name":"Carol Owner"}],
                  "trained_chara_array":[{"trained_chara_id":4242},{"trained_chara_id":5555}]}}"#,
        )
        .unwrap();
        for leaked in ["s3cr3t-sid", "987654321", "AliceTrainer", "Bob Owner",
                       "111222333", "Carol Owner", "\"trained_chara_id\":4242",
                       "\"owner_trained_chara_id\":777", "\"partner_trained_chara_id\":888",
                       "\"single_mode_chara_id\":999"] {
            assert!(!out.contains(leaked), "leaked: {leaked} in {out}");
        }
        // 同 ID 同哈希 (join 保留), 异 ID 异哈希; 主数据 ID 不动
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let horse = &v["data"]["race_horse_data_array"][0];
        let h1 = horse["trained_chara_id"].as_str().unwrap();
        assert!(h1.starts_with("tc:"));
        assert_eq!(h1, v["data"]["trained_chara_array"][0]["trained_chara_id"].as_str().unwrap());
        assert_ne!(h1, v["data"]["trained_chara_array"][1]["trained_chara_id"].as_str().unwrap());
        assert_eq!(horse["chara_id"], 1001);
        assert_eq!(horse["skill_id"], 200011);
        assert_eq!(horse["owner_trainer_name"], "[REDACTED]");
        assert_eq!(v["data"]["practice_partner_owner_info_array"][0]["owner_name"], "[REDACTED]");
    }

    #[test]
    fn capture_json_redacts_embedded_string_json() {
        let out = extract_capture_json(
            br#"{"race_scenario":"AAAA","entry":"{\"owner_name\":\"Dave Owner\",\"trained_chara_id\":3131}"}"#,
        )
        .unwrap();
        assert!(!out.contains("Dave Owner"), "{out}");
        assert!(!out.contains("3131"), "{out}");
    }

    #[test]
    fn verify_redacted_text_catches_leaks() {
        assert!(verify_redacted_text(r#"{"owner_name":"[REDACTED]","trained_chara_id":"tc:abc","owner_trained_chara_id":0}"#));
        assert!(!verify_redacted_text(r#"{"owner_name":"Eve"}"#));
        assert!(!verify_redacted_text(r#"{"trained_chara_id":4242}"#));
        assert!(!verify_redacted_text(r#"{"x":"{\"viewer_id\":123}"}"#));
        // 键名作普通字符串值不误报; base64 段不误报
        assert!(verify_redacted_text(r#"{"note":"viewer_id","race_scenario":"aGVsbG8="}"#));
    }

    #[test]
    fn capture_garbage_fails_closed() {
        assert!(extract_capture_json(&[0xff, 0xff, 0xff]).is_err());
    }
}
