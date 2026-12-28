//! matsuri 完整决策栈接入（`matsuri-ai` 在线档）
//!
//! 集成 PC 版 `uma-so-pc` 实测修复与增强：
//! - `resolve_chosen_action_index`: 修复 MCTS/Hand 剪枝后 `candidate_scores` 与 `out.actions` 下标错位
//! - `ensure_assets`: 全字节比对原子更新内嵌 6 张引擎表
//! - `ai_search.txt` 热控扩展：`enabled` / `observe_only` / `mode` / `search_n` / `group_size` /
//!   `threads` / `wait_ms` / `advice_search` / `event_search` / `extra_count`
//! - `TurnDecision` / `status_json`: 补齐 `expected_score` / `display_score` / `expected_rank` /
//!   `turn_luck` / `total_luck` / `deck_profile` / `blue_sparks`

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use matsuri_ai::session::{ensure_data as engine_init_data, OnlineSession, TrainerKind};
use matsuri_ai::OnlineTurnOutput;
use matsuri_core::config::MatsuriConfig;
use matsuri_core::data::MatsuriData;
use matsuri_core::game::Action;
use matsuri_core::MAX_TURN;

/// 运行时数据根（应用自有目录，targetSdk=36 下无需任何存储权限）
pub const DATA_ROOT: &str =
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/matsuri_data";
/// 可选搜索调参文件（无需重打包即可热切换开关与搜索预算）
pub const SEARCH_CFG_PATH: &str =
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/ai_search.txt";

/// 剧本配置（融合预设 / 卡组档位，随 so 内嵌）
const MATSURI_CFG: &str = include_str!("../../vendor/matsuri/data/matsuri_config.toml");
/// 搜索蒸馏权重（默认 APEX 生产方案；D-ARC 为关闭 APEX 后的备选方案）
const DISTILLED_CFG: &str = include_str!("../../vendor/matsuri/data/distilled_apex.toml");
const DISTILLED_DARC_CFG: &str = include_str!("../../vendor/matsuri/data/distilled_darc.toml");
/// 教诲宏观排序头权重（按搜索方案选择 APEX / D-ARC）
const ADVICE_HEAD_APEX_CFG: &str = include_str!("../../vendor/matsuri/data/advice_head_apex.toml");
const ADVICE_HEAD_DARC_CFG: &str = include_str!("../../vendor/matsuri/data/advice_head_darc.toml");
/// 引擎配置模板（sim / search / record / output；uma / cards / seed 运行时覆盖）
const AI_CFG: &str = include_str!("../../vendor/matsuri/data/ai_config.toml");

// 与 umaai-matsuri 0.4.1 完整默认对齐（matsuri_config [search] / ai_config [search]）：
// search_n=8192、group_size=1024、threads=0 自动、advice/event 搜索开启。
// 8192 搜索会明显变慢；wait 预算留足，必要时可用 ai_search.txt 调低。
const DEFAULT_SEARCH_N: usize = 8192;
const DEFAULT_GROUP_SIZE: usize = 1024;
const DEFAULT_SEARCH_THREADS: usize = 0;
const DEFAULT_WAIT_BUDGET_MS: u64 = 60000;

#[derive(Clone, Copy, Debug)]
pub struct SearchRuntimeCfg {
    pub kind: TrainerKind,
    pub search_n: usize,
    pub group_size: usize,
    pub threads: usize,
    pub wait_ms: u64,
    pub enabled: bool,
    pub observe_only: bool,
    pub advice_search: bool,
    pub event_search: bool,
    pub extra_count: Option<[i32; 7]>,
}

impl Default for SearchRuntimeCfg {
    fn default() -> Self {
        Self {
            kind: TrainerKind::Search,
            search_n: DEFAULT_SEARCH_N,
            group_size: DEFAULT_GROUP_SIZE,
            threads: DEFAULT_SEARCH_THREADS,
            wait_ms: DEFAULT_WAIT_BUDGET_MS,
            enabled: true,
            observe_only: false,
            advice_search: true,
            event_search: true,
            extra_count: None,
        }
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    if v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("on") {
        Some(true)
    } else if v.eq_ignore_ascii_case("false") || v == "0" || v.eq_ignore_ascii_case("off") {
        Some(false)
    } else {
        None
    }
}

fn parse_extra_count(v: &str) -> Option<[i32; 7]> {
    let cleaned = v.trim().trim_start_matches('[').trim_end_matches(']');
    let vals: Vec<i32> = cleaned
        .split(',')
        .filter_map(|p| p.trim().parse::<i32>().ok())
        .collect();
    if vals.len() == 7 && vals.iter().all(|&x| (0..=1000).contains(&x)) {
        Some([
            vals[0], vals[1], vals[2], vals[3], vals[4], vals[5], vals[6],
        ])
    } else {
        None
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// 从可选配置文件读取搜索参数与开关
pub fn load_search_runtime_cfg() -> SearchRuntimeCfg {
    let mut cfg = SearchRuntimeCfg::default();
    let Ok(text) = std::fs::read_to_string(SEARCH_CFG_PATH) else {
        return cfg;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        if k.eq_ignore_ascii_case("enabled") {
            if let Some(b) = parse_bool(v) {
                cfg.enabled = b;
            }
        } else if k.eq_ignore_ascii_case("disabled") {
            if let Some(b) = parse_bool(v) {
                cfg.enabled = !b;
            }
        } else if k.eq_ignore_ascii_case("observe_only") {
            if let Some(b) = parse_bool(v) {
                cfg.observe_only = b;
            }
        } else if k.eq_ignore_ascii_case("mode") {
            if v.eq_ignore_ascii_case("hand") || v.eq_ignore_ascii_case("matsuri") {
                cfg.kind = TrainerKind::Hand;
            } else if v.eq_ignore_ascii_case("search") {
                cfg.kind = TrainerKind::Search;
            }
        } else if k.eq_ignore_ascii_case("search_n") {
            if let Ok(n) = v.parse::<usize>() {
                if n == 0 {
                    cfg.kind = TrainerKind::Hand;
                    cfg.search_n = 0;
                } else {
                    cfg.search_n = n.clamp(16, 16384);
                }
            }
        } else if k.eq_ignore_ascii_case("group_size") {
            if let Ok(g) = v.parse::<usize>() {
                cfg.group_size = g.clamp(8, 1024);
            }
        } else if k.eq_ignore_ascii_case("threads") {
            if let Ok(t) = v.parse::<usize>() {
                cfg.threads = if t == 0 { 0 } else { t.clamp(1, 12) };
            }
        } else if k.eq_ignore_ascii_case("wait_ms") {
            if let Ok(ms) = v.parse::<u64>() {
                cfg.wait_ms = ms.clamp(100, 120000);
            }
        } else if k.eq_ignore_ascii_case("advice_search") {
            if let Some(b) = parse_bool(v) {
                cfg.advice_search = b;
            }
        } else if k.eq_ignore_ascii_case("event_search") {
            if let Some(b) = parse_bool(v) {
                cfg.event_search = b;
            }
        } else if k.eq_ignore_ascii_case("extra_count") {
            if let Some(ec) = parse_extra_count(v) {
                cfg.extra_count = Some(ec);
            }
        }
    }
    if cfg.search_n == 0 {
        cfg.kind = TrainerKind::Hand;
    }
    cfg
}

/// 主线程遇到回合切换时允许同步等待 worker 完成本回合决策的最长毫秒数
pub fn wait_budget_ms() -> u64 {
    if let Ok(guard) = cell().lock() {
        if let Some(b) = guard.as_ref() {
            return b.rt_cfg.wait_ms;
        }
    }
    DEFAULT_WAIT_BUDGET_MS
}

/// 运行时热开关：文件每 2 秒轮询一次，或由 HTTP `/api/ai/toggle` / `/api/ai/observe` 实时覆写
static AI_ENABLED_CACHE: AtomicBool = AtomicBool::new(true);
static OBSERVE_ONLY_CACHE: AtomicBool = AtomicBool::new(false);
static RUNTIME_OVERRIDE_LOCK: AtomicBool = AtomicBool::new(false);
static CFG_POLL_AT_MS: AtomicU64 = AtomicU64::new(0);

static BLUE_SPARKS_CACHE: [AtomicI32; 5] = [
    AtomicI32::new(0),
    AtomicI32::new(0),
    AtomicI32::new(0),
    AtomicI32::new(0),
    AtomicI32::new(0),
];

pub fn set_cached_blue_sparks(stars: [i32; 5]) {
    for (slot, &v) in BLUE_SPARKS_CACHE.iter().zip(stars.iter()) {
        slot.store(v, Ordering::Relaxed);
    }
}

pub fn cached_blue_sparks() -> [i32; 5] {
    [
        BLUE_SPARKS_CACHE[0].load(Ordering::Relaxed),
        BLUE_SPARKS_CACHE[1].load(Ordering::Relaxed),
        BLUE_SPARKS_CACHE[2].load(Ordering::Relaxed),
        BLUE_SPARKS_CACHE[3].load(Ordering::Relaxed),
        BLUE_SPARKS_CACHE[4].load(Ordering::Relaxed),
    ]
}

fn refresh_hot_flags() {
    if RUNTIME_OVERRIDE_LOCK.load(Ordering::Relaxed) {
        return;
    }
    let now = now_ms();
    let last = CFG_POLL_AT_MS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < 2000 {
        return;
    }
    CFG_POLL_AT_MS.store(now, Ordering::Relaxed);
    let cfg = load_search_runtime_cfg();
    AI_ENABLED_CACHE.store(cfg.enabled, Ordering::Relaxed);
    OBSERVE_ONLY_CACHE.store(cfg.observe_only, Ordering::Relaxed);
}

pub fn is_enabled() -> bool {
    refresh_hot_flags();
    AI_ENABLED_CACHE.load(Ordering::Relaxed)
}

pub fn is_observe_only() -> bool {
    refresh_hot_flags();
    OBSERVE_ONLY_CACHE.load(Ordering::Relaxed)
}

pub fn set_enabled_live(val: bool) {
    RUNTIME_OVERRIDE_LOCK.store(true, Ordering::Release);
    AI_ENABLED_CACHE.store(val, Ordering::Release);
}

pub fn set_observe_only_live(val: bool) {
    RUNTIME_OVERRIDE_LOCK.store(true, Ordering::Release);
    OBSERVE_ONLY_CACHE.store(val, Ordering::Release);
}

#[allow(dead_code)]
pub fn reload_config_from_disk() {
    RUNTIME_OVERRIDE_LOCK.store(false, Ordering::Release);
    CFG_POLL_AT_MS.store(0, Ordering::Release);
    refresh_hot_flags();
}

// ===== 动作标记 =====
//
// omakase 编号（ARM64 反汇编 + master.mdb + 单变量实测锁定，游戏 2.33.2 / setting 1501）：
//   150101..150105 = Train(0..4)     速 耐 力 根 智
//   150120..150124 = ActTrain(0..4)  演目下标
//   150106         = Rest            休息 / 合宿休息
//   150107         = FriendOuting    友人 / 团队出行
//   150108         = NormalOuting    育成马娘普通外出
//   150109         = Clinic          保健室
//   150110         = Race            比赛
pub const TAG_TRAIN_BASE: i32 = 1000;
pub const TAG_ACTTRAIN_BASE: i32 = 2000;
pub const TAG_RACE: i32 = 3000;
pub const TAG_REST: i32 = 3001;
pub const TAG_NORMAL_OUTING: i32 = 3002;
pub const TAG_FRIEND_OUTING: i32 = 3003;
pub const TAG_CLINIC: i32 = 3004;
pub const TAG_ADVICE: i32 = 4000;

/// matsuri 动作 → 稳定标记
#[allow(unreachable_patterns)]
pub fn action_tag(action: &Action) -> i32 {
    match action {
        Action::Train(i) => TAG_TRAIN_BASE + i32::from(*i),
        Action::ActTrain(i) => TAG_ACTTRAIN_BASE + i32::from(*i),
        Action::Race => TAG_RACE,
        Action::Rest => TAG_REST,
        Action::NormalOuting => TAG_NORMAL_OUTING,
        Action::FriendOuting => TAG_FRIEND_OUTING,
        Action::Clinic => TAG_CLINIC,
        Action::AssignAdvice(_) => TAG_ADVICE,
        // 兼容锁定的旧版 matsuri（尚无 ChooseFusion）与上游 main 新增的融合动作
        _ => TAG_ADVICE,
    }
}

/// omakase 行号 → 动作标记；不是可接管的动作返回 None
pub fn omakase_arg_to_tag(arg: i32) -> Option<i32> {
    match arg {
        150101..=150105 => Some(TAG_TRAIN_BASE + (arg - 150101)),
        150120..=150124 => Some(TAG_ACTTRAIN_BASE + (arg - 150120)),
        150106 => Some(TAG_REST),
        150107 => Some(TAG_FRIEND_OUTING),
        150108 => Some(TAG_NORMAL_OUTING),
        150109 => Some(TAG_CLINIC),
        150110 => Some(TAG_RACE),
        _ => None,
    }
}

/// 一次决策的产物
#[derive(Clone, Debug, Default)]
pub struct TurnDecision {
    pub turn: i32,
    pub epoch: u64,
    pub kind: &'static str,
    pub chosen: i32,
    pub action_desc: String,
    pub candidate_n: usize,
    pub search_backed: bool,
    pub elapsed_ms: u64,
    pub note: String,
    /// 候选分（下标, 分数）
    pub scores: Vec<(usize, f64)>,
    /// 候选动作标记与分数 `(tag, score)`；与 `scores` 同序但带语义
    pub actions: Vec<(i32, f64)>,
    /// 中选动作的标记（`skip` 为 -1）
    pub chosen_tag: i32,
    /// 官方口径预期终局分（扣除显示回合 bonus）
    pub expected_score: Option<f64>,
    /// 显示预期分（`expected_score + (78 - turn) * luck_turn_bonus`）
    pub display_score: Option<f64>,
    /// 预测评级（如 `US9`, `LG`）
    pub expected_rank: String,
    /// 单局终局分标准差
    pub expected_stdev: Option<f64>,
    /// 当前局首回合官方预期基线
    pub initial_expected: Option<f64>,
    /// 单回合相对卡组分段基线的运势变化
    pub turn_luck: Option<f64>,
    /// 累计运势得分
    pub total_luck: Option<f64>,
}

struct Bridge {
    session: OnlineSession,
    rt_cfg: SearchRuntimeCfg,
    luck_turn_bonus: i32,
    distilled_loaded: bool,
    fusion_year2: Vec<(i32, i32)>,
    fusion_year3: Vec<(i32, i32)>,
    decided: u64,
    skipped: u64,
    failed: u64,
    advice_decided: u64,
    advice_last: String,
    fusion_applied: u64,
    fusion_last: String,
    event_decided: u64,
    event_last: String,
    last_elapsed_ms: u64,
    last_error: String,
    uma_remapped_from: Option<i32>,
    /// 本局首帧官方口径期望分（按 epoch 隔离，供 status_json.initial_expected）
    initial_expected_epoch: Option<(u64, f64)>,
    last: Option<TurnDecision>,
}

static BRIDGE: OnceLock<Mutex<Option<Bridge>>> = OnceLock::new();
static DATA_INIT: OnceLock<Mutex<Option<Result<(), String>>>> = OnceLock::new();
static RAYON_INIT: OnceLock<usize> = OnceLock::new();

fn cell() -> &'static Mutex<Option<Bridge>> {
    BRIDGE.get_or_init(|| Mutex::new(None))
}

fn data_init_cell() -> &'static Mutex<Option<Result<(), String>>> {
    DATA_INIT.get_or_init(|| Mutex::new(None))
}

fn ensure_rayon_pool(threads: usize) -> usize {
    *RAYON_INIT.get_or_init(|| {
        let avail = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let n = if threads == 0 { avail } else { threads.min(avail) };
        let n = n.clamp(1, 12);
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .stack_size(4 * 1024 * 1024)
            .thread_name(|i| format!("matsuri-rayon-{i}"))
            .build_global();
        n
    })
}

/// 内嵌的 6 张引擎表（CI 生成到 vendor/gamedata/）+ 剧本资产（数据根直接载入）
const EMBEDDED_GAMEDATA: &[(&str, &str)] = &[
    ("constants.json", include_str!("../../vendor/gamedata/constants.json")),
    ("umaDB.json", include_str!("../../vendor/gamedata/umaDB.json")),
    ("cardDB.json", include_str!("../../vendor/gamedata/cardDB.json")),
    ("events.json", include_str!("../../vendor/gamedata/events.json")),
    ("text_data_dict.json", include_str!("../../vendor/gamedata/text_data_dict.json")),
    ("manifest.json", include_str!("../../vendor/gamedata/manifest.json")),
    ("scenario_matsuri.json", include_str!("../../vendor/matsuri/data/scenario_matsuri.json")),
    ("cardSkillPool.json", include_str!("../../vendor/matsuri/data/cardSkillPool.json")),
];

/// 把内嵌资产完整且原子地展开到运行时目录（逐文件全字节比对，防止同长度旧文件不更新）
fn ensure_assets() -> Result<(), String> {
    let root = Path::new(DATA_ROOT);
    std::fs::create_dir_all(root).map_err(|e| format!("mkdir {DATA_ROOT}: {e}"))?;
    for (name, body) in EMBEDDED_GAMEDATA {
        let path = root.join(name);
        let expected_bytes = body.as_bytes();
        if let Ok(existing) = std::fs::read(&path) {
            if existing.as_slice() == expected_bytes {
                continue;
            }
        }
        let tmp = root.join(format!("{name}.tmp"));
        std::fs::write(&tmp, expected_bytes)
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&tmp, &path)
            .map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))?;
    }
    Ok(())
}

/// 引擎全局数据初始化（成功后进程内只执行一次；失败记录原因并允许后续重试）
fn ensure_data() -> Result<(), String> {
    let mut guard = data_init_cell()
        .lock()
        .map_err(|_| "data_init lock poisoned".to_string())?;
    if let Some(Ok(())) = guard.as_ref() {
        return Ok(());
    }
    let res = ensure_assets().and_then(|()| {
        engine_init_data(DATA_ROOT)
            .map(|_| ())
            .map_err(|e| format!("Data::init: {e}"))
    });
    *guard = Some(res.clone());
    res
}

/// 构造引擎配置：以 `ai_config.toml` 为骨架，覆盖本局马娘 / 卡组 / 种子 + UCB 搜索组宽
fn build_config(
    uma: u32,
    cards: &[u32],
    seed: u64,
    rt_cfg: &SearchRuntimeCfg,
) -> Result<umaai::Config, String> {
    let mut cfg = umaai::Config::parse(AI_CFG, None)
        .map_err(|e| format!("parse ai_config: {e:#}"))?;
    if uma > 0 {
        cfg.sim.uma = uma;
    }
    if !cards.is_empty() {
        cfg.sim.cards = cards.to_vec();
    }
    if let Some(ec) = rt_cfg.extra_count {
        cfg.sim.extra_count = [ec[0], ec[1], ec[2], ec[3], ec[4], ec[5]];
    }
    cfg.sim.seed = seed;
    cfg.sim.runs = 1;
    cfg.search.use_ucb = true;
    cfg.search.search_group_size = rt_cfg.group_size.min(rt_cfg.search_n.max(1)).max(1);
    Ok(cfg)
}

/// 初始化决策栈（幂等：已初始化则重建 session 并换成本局身份）
pub fn init(uma: u32, cards: &[u32], seed: u64) -> Result<(), String> {
    ensure_data()?;
    let mut rt_cfg = load_search_runtime_cfg();
    let active_threads = ensure_rayon_pool(rt_cfg.threads);
    rt_cfg.threads = active_threads;

    // 0.4.x 起技能估值需要 cardSkillPool.json；资产由 ensure_assets 落到数据根后整目录载入。
    let data = MatsuriData::load(DATA_ROOT).map_err(|e| format!("MatsuriData::load: {e}"))?;
    let mut mat_cfg = MatsuriConfig::parse(MATSURI_CFG, None)
        .map_err(|e| format!("MatsuriConfig::parse: {e}"))?;

    let distilled_loaded = match toml::from_str(DISTILLED_CFG) {
        Ok(policy) => {
            let policy: matsuri_core::DistilledPolicy = policy;
            mat_cfg.distilled = Some(std::sync::Arc::new(policy));
            true
        }
        Err(_) => false,
    };
    let distilled_loaded = if mat_cfg.search.apex.is_enabled() {
        distilled_loaded
    } else {
        match matsuri_core::DistilledPolicy::parse_toml(DISTILLED_DARC_CFG) {
            Ok(policy) => {
                mat_cfg.distilled = Some(std::sync::Arc::new(policy));
                true
            }
            Err(_) => distilled_loaded,
        }
    };
    let advice_head_src = if mat_cfg.search.apex.is_enabled() {
        ADVICE_HEAD_APEX_CFG
    } else {
        ADVICE_HEAD_DARC_CFG
    };
    if let Ok(head) = matsuri_core::AdviceHead::parse_toml(advice_head_src) {
        mat_cfg.advice_head = Some(std::sync::Arc::new(head));
    }

    if let Some(ec) = rt_cfg.extra_count {
        mat_cfg.pre.inherit.extra_count = ec;
    }

    mat_cfg.search.search_n = rt_cfg.search_n;
    mat_cfg.search.threads = active_threads;
    mat_cfg.search.train = matches!(rt_cfg.kind, TrainerKind::Search);
    mat_cfg.search.advice = rt_cfg.advice_search && matches!(rt_cfg.kind, TrainerKind::Search);
    mat_cfg.search.event = rt_cfg.event_search && matches!(rt_cfg.kind, TrainerKind::Search);

    let resolved_cfg = matsuri_core::deck_comp(cards)
        .map(|comp| mat_cfg.for_deck(comp))
        .unwrap_or_else(|_| mat_cfg.clone());
    let fusion_year2: Vec<(i32, i32)> = resolved_cfg
        .deck
        .fusion
        .year2
        .iter()
        .map(|p| (p.base, p.target))
        .collect();
    let fusion_year3: Vec<(i32, i32)> = resolved_cfg
        .deck
        .fusion
        .year3
        .iter()
        .map(|p| (p.base, p.target))
        .collect();

    let cfg = build_config(uma, cards, seed, &rt_cfg)?;
    let luck_turn_bonus = cfg.record.luck_turn_bonus;
    let session =
        OnlineSession::new(&cfg, std::sync::Arc::new(data), mat_cfg, rt_cfg.kind, false)
            .map_err(|e| format!("OnlineSession::new: {e}"))?;
    let mut guard = cell().lock().map_err(|_| "bridge lock poisoned".to_string())?;
    *guard = Some(Bridge {
        session,
        rt_cfg,
        luck_turn_bonus,
        distilled_loaded,
        fusion_year2,
        fusion_year3,
        decided: 0,
        skipped: 0,
        failed: 0,
        advice_decided: 0,
        advice_last: String::new(),
        fusion_applied: 0,
        fusion_last: String::new(),
        event_decided: 0,
        event_last: String::new(),
        last_elapsed_ms: 0,
        last_error: String::new(),
        uma_remapped_from: None,
        initial_expected_epoch: None,
        last: None,
    });
    Ok(())
}

/// 返回当前卡组的教诲転成配对 `[(base_id, target_id), ...]`
pub fn fusion_pairs(is_year3: bool) -> Vec<(i32, i32)> {
    if let Ok(guard) = cell().lock() {
        if let Some(b) = guard.as_ref() {
            let v = if is_year3 {
                &b.fusion_year3
            } else {
                &b.fusion_year2
            };
            if !v.is_empty() {
                return v.clone();
            }
        }
    }
    if is_year3 {
        vec![(501, 801), (301, 901), (401, 1001)]
    } else {
        vec![(101, 601), (201, 701)]
    }
}

/// 记录一次教诲転成接管成功（供 /api/ai/status 观测）
pub fn record_fusion(summary: String) {
    if let Ok(mut guard) = cell().lock() {
        if let Some(b) = guard.as_mut() {
            b.fusion_applied += 1;
            b.fusion_last = summary;
        }
    }
}

/// 记录一次固定事件选择覆写（如 400015024 固定选吾妻）
pub fn record_event_override(turn: i32, story_id: i32, choice: usize, tag: &str) {
    if let Ok(mut guard) = cell().lock() {
        if let Some(b) = guard.as_mut() {
            b.event_decided += 1;
            b.event_last = format!(
                "T{} sid={} -> #{} ({})",
                turn,
                story_id,
                choice,
                tag.replace('"', "'")
            );
        }
    }
}

/// 将 `OnlineTurnOutput` 解析为 `out.actions` 的真实下标。
///
/// `DecisionRecord.action_index` 是剪枝/重排后 `out.candidate_scores` 的下标，
/// 当发生候选剪枝时（如自选赛保底窗口），不能直接拿它去索引 `out.actions`。
fn resolve_chosen_action_index(out: &OnlineTurnOutput) -> Option<usize> {
    if let Some(summary) = out.summary.as_ref() {
        if summary.chosen < out.actions.len() {
            return Some(summary.chosen);
        }
    }
    let rec = out.record.as_ref()?;
    if !out.candidate_scores.is_empty() {
        if let Some(&(act_idx, _)) = out.candidate_scores.get(rec.action_index) {
            if act_idx < out.actions.len() {
                return Some(act_idx);
            }
        }
    }
    if rec.action_index < out.actions.len() {
        Some(rec.action_index)
    } else {
        None
    }
}

/// 将帧 JSON 中第一个 `"umaId": N` 重映射为 `new_id`（仅在 `umaDB.json` 缺本局新马娘时兜底）。
/// 返回 `(原 umaId, 改写后的帧 JSON)`；不触碰游戏内存。
fn remap_uma_id(frame: &str, new_id: i32) -> Option<(i32, String)> {
    let key = "\"umaId\":";
    let pos = frame.find(key)?;
    let mut start = pos + key.len();
    let bytes = frame.as_bytes();
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let rest = &frame[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let orig_id = rest[..end].parse::<i32>().ok()?;
    if orig_id == new_id {
        return None;
    }
    let mut out = String::with_capacity(frame.len() + 8);
    out.push_str(&frame[..start]);
    out.push_str(&new_id.to_string());
    out.push_str(&frame[start + end..]);
    Some((orig_id, out))
}

/// 统一 `handle_frame` 入口（覆盖训练 `decide` / 教诲 `decide_advice` / 事件 `decide_event`）：
/// 当内嵌 `umaDB.json` 缺少未来新实装马娘时，自动将帧 `umaId` 临时降级至 `100101` 重试一次，
/// 避免整局（含教诲与事件）退回原版 omakase，同时在 `/api/ai/status` 暴露 `uma_remapped_from`。
fn handle_frame_with_uma_fallback(
    bridge: &mut Bridge,
    frame_json: &str,
) -> Result<OnlineTurnOutput, String> {
    match bridge.session.handle_frame(frame_json) {
        Ok(out) => Ok(out),
        Err(e) => {
            let detail = format!("{e:#}");
            if detail.contains("umaDB.json/") {
                if let Some((orig_id, retry_frame)) = remap_uma_id(frame_json, 100101) {
                    if bridge.uma_remapped_from != Some(orig_id) {
                        bridge.uma_remapped_from = Some(orig_id);
                        unsafe {
                            crate::ura_log(
                                2,
                                &format!(
                                    "uma_remap: umaDB.json missing umaId={orig_id}, fallback -> 100101 ({detail})"
                                ),
                            );
                        }
                    }
                    return bridge
                        .session
                        .handle_frame(&retry_frame)
                        .map_err(|e2| format!("{e2:#}"));
                }
            }
            Err(detail)
        }
    }
}

/// 教诲附着决策：输入 `source="special", playing_state=51` 的帧，返回 `([5 个有效教诲 ID], search_backed)`
pub fn decide_advice(frame_json: &str) -> Result<([i32; 5], bool), String> {
    use matsuri_ai::TurnKind;
    let mut guard = cell().lock().map_err(|_| "bridge lock poisoned".to_string())?;
    let bridge = guard
        .as_mut()
        .ok_or_else(|| "bridge_not_initialized".to_string())?;
    let t0 = Instant::now();
    let out = handle_frame_with_uma_fallback(bridge, frame_json)
        .map_err(|e| format!("handle_frame(advice): {e}"))?;
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    if !matches!(out.kind, TurnKind::Decision) {
        return Err(format!(
            "advice_skipped: {}",
            out.skip_reason.unwrap_or_default()
        ));
    }
    let idx =
        resolve_chosen_action_index(&out).ok_or_else(|| "advice_no_record".to_string())?;
    let action = out
        .actions
        .get(idx)
        .ok_or_else(|| format!("advice_index_oob:{idx}/{}", out.actions.len()))?;
    let Action::AssignAdvice(assign) = action else {
        return Err(format!("advice_unexpected_action:{:?}", action));
    };
    let ids = out.game.effective_advice_ids(assign);
    if ids.iter().any(|&x| x <= 0) {
        return Err(format!("advice_zero_id:{:?}", ids));
    }
    bridge.advice_decided += 1;
    bridge.advice_last = format!(
        "T{}:{:?} (search={}, {}ms)",
        out.turn, ids, out.search_backed, elapsed_ms
    );
    Ok((ids, out.search_backed))
}

/// 事件选项决策：输入 `source="event", storyId=...` 的帧，返回 `Some((choice_idx, search_backed))`
pub fn decide_event(frame_json: &str) -> Result<Option<(usize, bool)>, String> {
    use matsuri_ai::TurnKind;
    let mut guard = cell().lock().map_err(|_| "bridge lock poisoned".to_string())?;
    let bridge = guard
        .as_mut()
        .ok_or_else(|| "bridge_not_initialized".to_string())?;
    let t0 = Instant::now();
    let out = handle_frame_with_uma_fallback(bridge, frame_json)
        .map_err(|e| format!("handle_frame(event): {e}"))?;
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    if !matches!(out.kind, TurnKind::Decision) {
        return Ok(None);
    }
    let Some(rec) = out.record.as_ref() else {
        return Ok(None);
    };
    let choice = rec.action_index;
    bridge.event_decided += 1;
    bridge.event_last = format!(
        "T{} sid={} -> #{} ({}, search={}, {}ms)",
        out.turn,
        out.story_id.unwrap_or(0),
        choice,
        rec.action_desc.replace('"', "'"),
        out.search_backed,
        elapsed_ms
    );
    Ok(Some((choice, out.search_backed)))
}

/// 是否已初始化
pub fn ready() -> bool {
    cell().lock().map(|g| g.is_some()).unwrap_or(false)
}

fn kind_str(out: &OnlineTurnOutput) -> &'static str {
    use matsuri_ai::TurnKind;
    match out.kind {
        TurnKind::Decision => "decision",
        TurnKind::Skipped => "skip",
    }
}

fn opt_f64_json(v: Option<f64>) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{x:.2}"),
        _ => "null".to_string(),
    }
}

/// 喂一帧（`thisTurn.json` 原文）并做本回合决策
pub fn decide(frame_json: &str) -> Result<TurnDecision, String> {
    let mut guard = cell().lock().map_err(|_| "bridge lock poisoned".to_string())?;
    let bridge = guard
        .as_mut()
        .ok_or_else(|| "bridge_not_initialized".to_string())?;
    let t0 = Instant::now();
    let out = match handle_frame_with_uma_fallback(bridge, frame_json) {
        Ok(out) => out,
        Err(detail) => {
            bridge.failed += 1;
            bridge.last_error = detail.clone();
            return Err(format!("handle_frame: {detail}"));
        }
    };
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let chosen = resolve_chosen_action_index(&out)
        .map(|i| i as i32)
        .unwrap_or(-1);
    let action_desc = out
        .record
        .as_ref()
        .map(|r| r.action_desc.clone())
        .unwrap_or_default();

    let mut actions: Vec<(i32, f64)> = Vec::with_capacity(out.actions.len());
    for (idx, action) in out.actions.iter().enumerate() {
        let score = out
            .candidate_scores
            .iter()
            .find(|(i, _)| *i == idx)
            .map(|(_, s)| *s)
            .unwrap_or(f64::NAN);
        actions.push((action_tag(action), score));
    }
    let chosen_tag = if chosen >= 0 {
        actions.get(chosen as usize).map(|(t, _)| *t).unwrap_or(-1)
    } else {
        -1
    };

    // 上游已把逐回合运气迁到 `OnlineTurnOutput.luck_p90`（零漂移 TD 残差），
    // `DecisionRecord.luck` 字段已移除；这里直接读新快照。
    let luck_snap = out.luck_p90.as_ref();
    let display_score = out
        .summary
        .as_ref()
        .map(|s| s.expected_score)
        .filter(|v| v.is_finite());
    let expected_score = display_score.map(|disp| {
        disp - f64::from(MAX_TURN - out.turn) * f64::from(bridge.luck_turn_bonus)
    });
    let expected_rank = out
        .summary
        .as_ref()
        .map(|s| s.expected_rank.clone())
        .unwrap_or_default();
    let expected_stdev = out
        .summary
        .as_ref()
        .map(|s| s.baseline_stdev)
        .filter(|v| v.is_finite() && *v > 0.0);
    // 新快照不再携带首帧基线，改由桥按 epoch 自行记住本局首个官方口径期望分。
    if !matches!(
        &bridge.initial_expected_epoch,
        Some((epoch, _)) if *epoch == out.epoch
    ) {
        bridge.initial_expected_epoch = expected_score.map(|v| (out.epoch, v));
    }
    let initial_expected = bridge
        .initial_expected_epoch
        .and_then(|(epoch, v)| (epoch == out.epoch && v.is_finite()).then_some(v));
    let turn_luck = luck_snap
        .and_then(|s| s.delta_luck)
        .filter(|v| v.is_finite());
    let total_luck = luck_snap
        .map(|s| s.total_luck)
        .filter(|v| v.is_finite());

    let decision = TurnDecision {
        turn: out.turn,
        epoch: out.epoch,
        kind: kind_str(&out),
        chosen,
        action_desc,
        candidate_n: out.actions.len(),
        search_backed: out.search_backed,
        elapsed_ms,
        note: out
            .skip_reason
            .clone()
            .or_else(|| out.notes.first().cloned())
            .unwrap_or_default(),
        scores: out.candidate_scores.clone(),
        actions,
        chosen_tag,
        expected_score,
        display_score,
        expected_rank,
        expected_stdev,
        initial_expected,
        turn_luck,
        total_luck,
    };
    if decision.chosen >= 0 {
        bridge.decided += 1;
        bridge.last_elapsed_ms = elapsed_ms;
        let exp_s = decision
            .expected_score
            .map(|v| format!("{v:.0}"))
            .unwrap_or_else(|| "-".to_string());
        let disp_s = match (decision.display_score, decision.expected_rank.as_str()) {
            (Some(v), r) if !r.is_empty() => format!("{v:.0}({r})"),
            (Some(v), _) => format!("{v:.0}"),
            _ => "-".to_string(),
        };
        let tl_s = decision
            .turn_luck
            .map(|v| format!("{v:+.0}"))
            .unwrap_or_else(|| "-".to_string());
        let tot_s = decision
            .total_luck
            .map(|v| format!("{v:+.0}"))
            .unwrap_or_else(|| "-".to_string());
        unsafe {
            crate::ura_log(
                3,
                &format!(
                    "turn_decide: T{} {} tag={} ({}ms) exp={} disp={} luck={} total_luck={}",
                    decision.turn,
                    decision.action_desc,
                    decision.chosen_tag,
                    decision.elapsed_ms,
                    exp_s,
                    disp_s,
                    tl_s,
                    tot_s,
                ),
            );
        }
    } else {
        bridge.skipped += 1;
    }
    bridge.last = Some(decision.clone());
    Ok(decision)
}

/// 状态 JSON
pub fn status_json() -> String {
    let guard = match cell().lock() {
        Ok(g) => g,
        Err(_) => return r#"{"ok":false,"error":"lock_poisoned"}"#.to_string(),
    };
    let data_init = data_init_cell()
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .map(|r| match r {
            Ok(()) => "ok".to_string(),
            Err(e) => e.replace('"', "'"),
        })
        .unwrap_or_else(|| "not_attempted".to_string());
    match guard.as_ref() {
        None => format!(
            r#"{{"ok":false,"ready":false,"enabled":{},"observe_only":{},"data_root":"{}","data_init":"{}"}}"#,
            is_enabled(),
            is_observe_only(),
            json_escape(DATA_ROOT),
            json_escape(&data_init)
        ),
        Some(b) => {
            let (turn, chosen, kind, note, desc, tag) = match &b.last {
                Some(d) => (
                    d.turn,
                    d.chosen,
                    d.kind,
                    d.note.clone(),
                    d.action_desc.clone(),
                    d.chosen_tag,
                ),
                None => (-1, -1, "none", String::new(), String::new(), -1),
            };
            let acts = b
                .last
                .as_ref()
                .map(|d| {
                    d.actions
                        .iter()
                        .map(|(t, s)| {
                            if s.is_nan() {
                                format!(r#"{{"tag":{t},"score":null}}"#)
                            } else {
                                format!(r#"{{"tag":{t},"score":{s:.2}}}"#)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            let trainer_kind = match b.rt_cfg.kind {
                TrainerKind::Hand => "hand",
                TrainerKind::Search => "search",
            };
            let deck_profile = b
                .session
                .deck_profile()
                .map(|p| p.name.as_str())
                .unwrap_or("pending");
            let blue = cached_blue_sparks();
            let exp_s = opt_f64_json(b.last.as_ref().and_then(|d| d.expected_score));
            let disp_s = opt_f64_json(b.last.as_ref().and_then(|d| d.display_score));
            let rank_s = b
                .last
                .as_ref()
                .map(|d| d.expected_rank.as_str())
                .unwrap_or("");
            let sd_s = opt_f64_json(b.last.as_ref().and_then(|d| d.expected_stdev));
            let init_exp_s = opt_f64_json(b.last.as_ref().and_then(|d| d.initial_expected));
            let turn_luck_s = opt_f64_json(b.last.as_ref().and_then(|d| d.turn_luck));
            let total_luck_s = opt_f64_json(b.last.as_ref().and_then(|d| d.total_luck));
            let uma_remap_s = b
                .uma_remapped_from
                .map(|id| id.to_string())
                .unwrap_or_else(|| "null".to_string());
            format!(
                r#"{{"ok":true,"ready":true,"enabled":{},"observe_only":{},"data_root":"{}","data_init":"{}","trainer":"{}","deck_profile":"{}","uma_remapped_from":{},"blue_sparks":[{},{},{},{},{}],"search_n":{},"group_size":{},"threads":{},"wait_ms":{},"advice_search":{},"event_search":{},"distilled":{},"last_elapsed_ms":{},"decided":{},"skipped":{},"failed":{},"advice_decided":{},"advice_last":"{}","fusion_applied":{},"fusion_last":"{}","event_decided":{},"event_last":"{}","last_turn":{},"last_chosen":{},"last_tag":{},"last_kind":"{}","last_desc":"{}","last_note":"{}","search_backed":{},"candidate_n":{},"expected_score":{},"display_score":{},"expected_rank":"{}","expected_stdev":{},"initial_expected":{},"turn_luck":{},"total_luck":{},"actions":[{}],"last_error":"{}"}}"#,
                is_enabled(),
                is_observe_only(),
                json_escape(DATA_ROOT),
                json_escape(&data_init),
                trainer_kind,
                json_escape(deck_profile),
                uma_remap_s,
                blue[0],
                blue[1],
                blue[2],
                blue[3],
                blue[4],
                b.rt_cfg.search_n,
                b.rt_cfg.group_size,
                b.rt_cfg.threads,
                b.rt_cfg.wait_ms,
                b.rt_cfg.advice_search,
                b.rt_cfg.event_search,
                b.distilled_loaded,
                b.last_elapsed_ms,
                b.decided,
                b.skipped,
                b.failed,
                b.advice_decided,
                json_escape(&b.advice_last),
                b.fusion_applied,
                json_escape(&b.fusion_last),
                b.event_decided,
                json_escape(&b.event_last),
                turn,
                chosen,
                tag,
                kind,
                json_escape(&desc),
                json_escape(&note),
                b.last.as_ref().map(|d| d.search_backed).unwrap_or(false),
                b.last.as_ref().map(|d| d.candidate_n).unwrap_or(0),
                exp_s,
                disp_s,
                json_escape(rank_s),
                sd_s,
                init_exp_s,
                turn_luck_s,
                total_luck_s,
                acts,
                json_escape(&b.last_error),
            )
        }
    }
}
