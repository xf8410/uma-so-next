#!/usr/bin/env python3
"""CI 侧补丁 20：从 PC 实测版 (uma-so-pc) 全面移植高收益稳定性与精度修复。

核心移植项（全部基于 PC Run #1–#5 实测验证，并按 Android ARM64 / sigsetjmp 架构适配）：
  1. 防顶权 / 防过滤闭环（消除原版 omakase 顶权与失败率拦截）：
     - MT_W 改用 i32::MIN (MT_UNSET) 哨兵，首选拉到 100_000，非选中非训练槽 (150106..150110)
       主动写 -50_000 彻底压死原版 cond=+1200/+600/+90 加成；
     - 新增 GetFilterDataList() hook：开启接管且非 observe_only 时清空原版软过滤 List；
     - 新增 AutoPlayActionInfoFilter.IsUsableTraining() hook：仅当失败率 1..=99 且命中 AI
       选中轴时，临时将 TrainingFailureRate 置 0 放行后再写回原值。
  2. 帧构造与数值坐标系修复：
     - unhalve_over_1200() 对 fiveStatus / fiveStatusLimit 恢复 >1200 未折半坐标；
     - 补全 totalHints（Chara+696 _skillTipsList）、charaEffects 状态位（isQieZhe / isAiJiao /
       isXiaoQie / isRefreshMind / PositiveThinkingCount / LuckyCount / failureRateBias）；
     - 新增 infer_blue_sparks() + 每局缓存自动推断 zhongMaBlueCount；
     - 事件接管补全 isAfterTraining（WB_LAST_TURN/EPOCH + mt_has_raced_on_turn）及
       400015024 固定选吾妻（choice_num - 1）。
  3. 同步与防过时重算：
     - 新增 mt_peek_turn_state_fast() 计算 FNV-1a 64-bit state_hash，同回合内存变化自动重算；
     - 回合初事件回合（T2/11/24/30/35/48/54/59）延迟后台抢跑，避免事件结算前脏帧；
     - 抽出 ensure_turn_ready() 供 GetBaseWeight 与 IsUsableTraining 共用。
  4. 动态字段偏移解析 + 热控/诊断端点：
     - 复用 find_field_offset() 解析 AutoPlayTrainingCommandRecord.CommandId /
       AutoPlayTrainingRecord.TrainingFailureRate 等字段并新增 /api/ai/offsets；
     - 新增 /api/ai/toggle、/api/ai/observe、/debug/findclass，扩展 /api/ai/decide、
       /api/ai/matsuri、/api/ai/hooks、/api/ai/deck。
"""

import sys

PATH = "src/lib.rs"

# 1) 在 build_matsuri_frame 前注入：动态偏移、蓝因子推断、unhalve_over_1200、mt_has_raced_on_turn
HELPERS_OLD = r'''unsafe fn build_matsuri_frame() -> String {
    build_matsuri_frame_ex("command", 1, None, None, None)
}

unsafe fn build_matsuri_frame_ex(
    source_override: &str,
    playing_state_override: i32,
    turn_override: Option<i32>,
    story_id_override: Option<i32>,
    story_json_override: Option<&str>,
) -> String {'''

HELPERS_NEW = r'''/// ★ ci_patch20: 动态字段偏移（启动时通过 find_field_offset 解析，2.33.2 Android 偏移作 fallback）
#[derive(Clone, Debug)]
struct MtFieldEntry {
    label: &'static str,
    offset: i32,
    default_offset: i32,
    dynamic: bool,
}

struct MtOffsets {
    autoplay_train_cmd_id: i32,
    autoplay_train_cmd_id_dyn: bool,
    autoplay_train_fail_rate: i32,
    autoplay_train_fail_rate_dyn: bool,
    skill_tips_level: i32,
    details: Vec<MtFieldEntry>,
}

static MT_OFFSETS: std::sync::OnceLock<MtOffsets> = std::sync::OnceLock::new();

unsafe fn mt_resolve_field(
    cls: *mut c_void,
    label: &'static str,
    names: &[&str],
    default_offset: i32,
    details: &mut Vec<MtFieldEntry>,
) -> (i32, bool) {
    let mut found: i32 = -1;
    if !cls.is_null() {
        for &n in names {
            let off = find_field_offset(cls, n);
            if off >= 0 {
                found = off;
                break;
            }
        }
    }
    let (offset, dynamic) = if found >= 0 {
        (found, true)
    } else {
        (default_offset, false)
    };
    if dynamic && offset != default_offset {
        ura_log(
            3,
            &format!(
                "mt_offsets shifted: {label} default={default_offset} -> live={offset} (0x{offset:x})"
            ),
        );
    }
    details.push(MtFieldEntry {
        label,
        offset,
        default_offset,
        dynamic,
    });
    (offset, dynamic)
}

unsafe fn mt_offsets() -> &'static MtOffsets {
    MT_OFFSETS.get_or_init(|| {
        let img = get_image();
        let mut details = Vec::new();
        let c_tcmd = if img.is_null() {
            std::ptr::null_mut()
        } else {
            find_class_exact_in_image(img, "AutoPlayTrainingCommandRecord")
        };
        let c_trec = if img.is_null() {
            std::ptr::null_mut()
        } else {
            find_class_exact_in_image(img, "AutoPlayTrainingRecord")
        };
        let c_tips = if img.is_null() {
            std::ptr::null_mut()
        } else {
            find_class_exact_in_image(img, "SkillTips")
        };
        let (autoplay_train_cmd_id, autoplay_train_cmd_id_dyn) = mt_resolve_field(
            c_tcmd,
            "AutoPlayTrainingCommandRecord.CommandId",
            &["CommandId", "_commandId"],
            32,
            &mut details,
        );
        let (autoplay_train_fail_rate, autoplay_train_fail_rate_dyn) = mt_resolve_field(
            c_trec,
            "AutoPlayTrainingRecord.TrainingFailureRate",
            &["TrainingFailureRate", "_trainingFailureRate"],
            40,
            &mut details,
        );
        let (skill_tips_level, _) = mt_resolve_field(
            c_tips,
            "SkillTips.Level",
            &["Level", "level", "_level"],
            56,
            &mut details,
        );
        MtOffsets {
            autoplay_train_cmd_id,
            autoplay_train_cmd_id_dyn,
            autoplay_train_fail_rate,
            autoplay_train_fail_rate_dyn,
            skill_tips_level,
            details,
        }
    })
}

fn mt_offsets_json() -> String {
    unsafe {
        if API.is_null() || get_image().is_null() {
            return r#"{"ok":false,"error":"image_null"}"#.to_string();
        }
        let o = mt_offsets();
        let dyn_cnt = o.details.iter().filter(|d| d.dynamic).count();
        let shifted_cnt = o
            .details
            .iter()
            .filter(|d| d.dynamic && d.offset != d.default_offset)
            .count();
        let items: Vec<String> = o
            .details
            .iter()
            .map(|d| {
                format!(
                    r#"{{"field":"{}","offset":{},"default":{},"dynamic":{},"shifted":{}}}"#,
                    json_escape(d.label),
                    d.offset,
                    d.default_offset,
                    d.dynamic,
                    d.dynamic && d.offset != d.default_offset
                )
            })
            .collect();
        format!(
            r#"{{"ok":true,"total":{},"dynamic":{},"shifted":{},"fields":[{}]}}"#,
            o.details.len(),
            dyn_cnt,
            shifted_cnt,
            items.join(",")
        )
    }
}

/// 骏大祭 (Scenario 15) 未折半基础五维上限
const MT_FESTA_BASE_LIMIT: [i32; 5] = [3200, 2500, 2400, 2200, 2400];
static MT_BLUE_SPARK_CACHE: std::sync::OnceLock<std::sync::Mutex<(i32, [i32; 5], bool)>> =
    std::sync::OnceLock::new();

fn mt_blue_spark_cache() -> &'static std::sync::Mutex<(i32, [i32; 5], bool)> {
    MT_BLUE_SPARK_CACHE.get_or_init(|| std::sync::Mutex::new((-1, [0; 5], false)))
}

fn infer_blue_sparks(lim: [i32; 5], turn: i32) -> [i32; 5] {
    let inherit_mult = if turn >= 54 {
        3.0
    } else if turn >= 30 {
        2.0
    } else {
        1.0
    };
    let mut raw_f = [0.0f64; 5];
    let mut stars = [0i32; 5];
    for i in 0..5 {
        let delta = (lim[i] - MT_FESTA_BASE_LIMIT[i]).max(0);
        let est = (delta as f64 / inherit_mult) * (3.0 / 16.0);
        raw_f[i] = est;
        stars[i] = (est.round() as i32).clamp(0, 18);
    }
    let mut sum: i32 = stars.iter().sum();
    while sum > 18 {
        let mut worst_i = 0usize;
        let mut worst_excess = f64::NEG_INFINITY;
        for i in 0..5 {
            if stars[i] > 0 {
                let excess = stars[i] as f64 - raw_f[i];
                if excess > worst_excess {
                    worst_excess = excess;
                    worst_i = i;
                }
            }
        }
        stars[worst_i] -= 1;
        sum -= 1;
    }
    stars
}

fn resolve_blue_sparks_cached(epoch_id: i32, lim: [i32; 5], turn: i32) -> [i32; 5] {
    if lim
        .iter()
        .enumerate()
        .any(|(i, &v)| v < MT_FESTA_BASE_LIMIT[i] - 200 || v > 4200)
    {
        return [0; 5];
    }
    let is_pre_t30 = turn < 30;
    if epoch_id <= 0 {
        return infer_blue_sparks(lim, turn);
    }
    if let Ok(mut guard) = mt_blue_spark_cache().lock() {
        if guard.0 == epoch_id {
            if is_pre_t30 && !guard.2 {
                let exact = infer_blue_sparks(lim, turn);
                *guard = (epoch_id, exact, true);
                unsafe {
                    ura_log(
                        3,
                        &format!(
                            "blue_sparks refined (epoch={epoch_id} T{turn} exact=true): {exact:?} lim={lim:?}"
                        ),
                    );
                }
            }
            return guard.1;
        }
        let est = infer_blue_sparks(lim, turn);
        *guard = (epoch_id, est, is_pre_t30);
        unsafe {
            ura_log(
                3,
                &format!(
                    "blue_sparks inferred (epoch={epoch_id} T{turn} exact={is_pre_t30}): {est:?} lim={lim:?}"
                ),
            );
        }
        return est;
    }
    infer_blue_sparks(lim, turn)
}

#[inline]
fn unhalve_over_1200(x: i32) -> i32 {
    if x > 1200 {
        x.saturating_mul(2).saturating_sub(1200)
    } else {
        x
    }
}

#[inline]
fn fnv_mix_u64(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x0000_0100_0000_01B3);
}

#[inline]
fn fnv_mix_i32(h: &mut u64, v: i32) {
    fnv_mix_u64(h, v as u32 as u64);
}

unsafe fn mt_has_raced_on_turn(turn: i32) -> bool {
    if turn < 0 || API.is_null() {
        return false;
    }
    let image = get_image();
    if image.is_null() {
        return false;
    }
    let wdm_class = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkDataManager").as_ptr(),
    );
    if wdm_class.is_null() {
        return false;
    }
    let wdm = get_singleton(wdm_class);
    if !is_valid_user_ptr(wdm) {
        return false;
    }
    let sm = read_ptr_at(wdm, 96);
    if !is_valid_user_ptr(sm) {
        return false;
    }
    let rh_list = read_ptr_at(sm, 208);
    if !is_valid_user_ptr(rh_list) {
        return false;
    }
    let rh_cnt = read_int_at(rh_list, 0x18);
    let rh_items = read_ptr_at(rh_list, 0x10);
    if rh_cnt <= 0 || rh_cnt >= 128 || !is_valid_user_ptr(rh_items) {
        return false;
    }
    let base = rh_items as *const u8;
    for i in 0..(rh_cnt as usize) {
        let item = std::ptr::read_unaligned::<*mut c_void>(
            base.add(IL2CPP_LIST_ITEMS_OFF + i * IL2CPP_LIST_ITEM_SIZE) as *const *mut c_void,
        );
        if !is_valid_user_ptr(item) {
            continue;
        }
        let raw_rh_turn = read_obscured_int_at(item as *const c_void, 16);
        if raw_rh_turn - 1 == turn {
            return true;
        }
    }
    false
}

unsafe fn build_matsuri_frame() -> String {
    build_matsuri_frame_ex("command", 1, None, None, None, false)
}

unsafe fn build_matsuri_frame_ex(
    source_override: &str,
    playing_state_override: i32,
    turn_override: Option<i32>,
    story_id_override: Option<i32>,
    story_json_override: Option<&str>,
    is_after_training: bool,
) -> String {'''

# 2) build_matsuri_frame_ex 内：>1200 反折半 + totalHints + charaEffects 全标志位
FRAME_STATS_OLD = r'''    let f = [
        read_obscured_int_at(chara, 248),
        read_obscured_int_at(chara, 268),
        read_obscured_int_at(chara, 288),
        read_obscured_int_at(chara, 308),
        read_obscured_int_at(chara, 328),
    ];
    let lim = [
        read_obscured_int_at(chara, 348),
        read_obscured_int_at(chara, 368),
        read_obscured_int_at(chara, 388),
        read_obscured_int_at(chara, 408),
        read_obscured_int_at(chara, 428),
    ];
    let skill_pt = read_obscured_int_at(chara, 704);
    let motivation = read_obscured_int_at(chara, 1056);
    let turn = turn_override.unwrap_or(raw_turn - 1);

    let eff_arr = read_ptr_at(chara, 1080);
    let eff_ids: Vec<i32> = if !is_valid_user_ptr(eff_arr) {
        Vec::new()
    } else {
        read_inline_obscured_int_array(eff_arr)
    };
    let eff_json = eff_ids
        .iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let is_ill_real = eff_ids.iter().any(|&x| (1..=6).contains(&x));
    let assist_support_left = if eff_ids.contains(&47) { 1 } else { 0 };
    let fatigue_recovery = eff_ids.contains(&45);'''

FRAME_STATS_NEW = r'''    let f = [
        unhalve_over_1200(read_obscured_int_at(chara, 248)),
        unhalve_over_1200(read_obscured_int_at(chara, 268)),
        unhalve_over_1200(read_obscured_int_at(chara, 288)),
        unhalve_over_1200(read_obscured_int_at(chara, 308)),
        unhalve_over_1200(read_obscured_int_at(chara, 328)),
    ];
    let lim = [
        unhalve_over_1200(read_obscured_int_at(chara, 348)),
        unhalve_over_1200(read_obscured_int_at(chara, 368)),
        unhalve_over_1200(read_obscured_int_at(chara, 388)),
        unhalve_over_1200(read_obscured_int_at(chara, 408)),
        unhalve_over_1200(read_obscured_int_at(chara, 428)),
    ];
    let skill_pt = read_obscured_int_at(chara, 704);
    let motivation = read_obscured_int_at(chara, 1056);
    let turn = turn_override.unwrap_or(raw_turn - 1);

    let eff_arr = read_ptr_at(chara, 1080);
    let eff_ids: Vec<i32> = if !is_valid_user_ptr(eff_arr) {
        Vec::new()
    } else {
        read_inline_obscured_int_array(eff_arr)
    };
    let eff_json = eff_ids
        .iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let is_ill_real = eff_ids.iter().any(|&x| (1..=6).contains(&x));
    let is_qiezhe = eff_ids.contains(&7);
    let is_aijiao = eff_ids.contains(&8);
    let is_xiao_qie = eff_ids.contains(&40);
    let is_refresh_mind = eff_ids.contains(&32);
    let positive_thinking_count = eff_ids
        .iter()
        .filter(|&&x| matches!(x, 25 | 41 | 42))
        .count() as i32;
    let lucky_count = eff_ids.iter().filter(|&&x| x == 26).count() as i32;
    let failure_rate_bias: i32 = if eff_ids.contains(&6) {
        2
    } else if eff_ids.contains(&11) {
        -5
    } else if eff_ids.contains(&10) {
        -2
    } else {
        0
    };
    let assist_support_left = if eff_ids.contains(&47) { 1 } else { 0 };
    let fatigue_recovery = eff_ids.contains(&45);

    // ★ ci_patch20: 读取 CharaData+696 (_skillTipsList) 累计 totalHints
    let mut total_hints: i32 = 0;
    let tips_lv_off = mt_offsets().skill_tips_level;
    let tips_list = read_ptr_at(chara, 696);
    if is_valid_user_ptr(tips_list) {
        let tips_cnt = read_int_at(tips_list, 0x18);
        let tips_items = read_ptr_at(tips_list, 0x10);
        if tips_cnt > 0 && tips_cnt < 512 && is_valid_user_ptr(tips_items) {
            let base = tips_items as *const u8;
            for i in 0..(tips_cnt as usize) {
                let item = std::ptr::read_unaligned::<*mut c_void>(
                    base.add(IL2CPP_LIST_ITEMS_OFF + i * IL2CPP_LIST_ITEM_SIZE)
                        as *const *mut c_void,
                );
                if !is_valid_user_ptr(item) {
                    continue;
                }
                let lv = read_obscured_int_at(item as *const c_void, tips_lv_off);
                if (1..=5).contains(&lv) {
                    total_hints += lv;
                }
            }
        }
    }'''

# 3) build_matsuri_frame_ex 尾部 JSON：写入 totalHints / failureRateBias / charaEffects flags / zhongMaBlueCount / isAfterTraining
FRAME_TAIL_OLD = r'''    let story_id_field = match story_id_override {
        Some(st_id) if st_id > 0 => format!(r#","storyId":{}"#, st_id),
        _ => String::new(),
    };
    let story_obj_field = match story_json_override {
        Some(sj) if !sj.is_empty() => format!(r#","story":{}"#, sj),
        _ => String::new(),
    };

    format!(
        r#"{{"festa":{{"acts":[{}],"maxActLevel":{},"campRemain":{},"assistSupportLeft":{},"fatigueRecovery":{},"trainLevelTotal":{},"kensan":[{},{},{},{},{}],"persons":[{}],"checkPoints":[{}]}},"baseGame":{{"scenarioId":{},"umaId":{},"turn":{},"vital":{},"maxVital":{},"motivation":{},"fiveStatus":[{},{},{},{},{}],"fiveStatusLimit":[{},{},{},{},{}],"skillPt":{},"skillScore":0,"totalHints":0,"trainLevelCount":[{},{},{},{},{}],"ptScoreRate":1.0,"failureRateBias":0,"isIll":{},"isQieZhe":false,"isXiaoQie":false,"isAiJiao":false,"PositiveThinkingCount":0,"isRefreshMind":false,"LuckyCount":0,"zhongMaBlueCount":[0,0,0,0,0],"isRacing":false,"cardId":[{}],"persons":[{}],"personDistribution":[{}],"lockedTrainingId":-1,"friendship_noncard_yayoi":{},"friendship_noncard_reporter":{},"friend_stage":{},"friend_outgoingUsed":{},"playing_state":{},"source":"{}","isAfterTraining":false,"raceHistory":[{}]{}{}{},"charaEffects":[{}],"training":{{}}}},"notes":{}}}"#,
        acts.join(","),
        max_act_level,
        camp_remain,
        assist_support_left,
        if fatigue_recovery { "true" } else { "false" },
        tl_total_json,
        kensan[0], kensan[1], kensan[2], kensan[3], kensan[4],
        festa_persons.join(","),
        check_points.join(","),
        sid,
        uma_id,
        turn,
        vital,
        max_vital,
        motivation,
        f[0], f[1], f[2], f[3], f[4],
        lim[0], lim[1], lim[2], lim[3], lim[4],
        skill_pt,
        tl_count[0], tl_count[1], tl_count[2], tl_count[3], tl_count[4],
        if is_ill_real { "true" } else { "false" },
        card_id_json,
        persons_json,
        dist_json,
        yayoi_bond,
        reporter_bond,
        friend_stage,
        friend_outgoing_used,
        playing_state_override,
        source_override,
        race_history_json,
        epoch_field,
        story_id_field,
        story_obj_field,
        eff_json,
        notes_json
    )'''

FRAME_TAIL_NEW = r'''    let story_id_field = match story_id_override {
        Some(st_id) if st_id > 0 => format!(r#","storyId":{}"#, st_id),
        _ => String::new(),
    };
    let story_obj_field = match story_json_override {
        Some(sj) if !sj.is_empty() => format!(r#","story":{}"#, sj),
        _ => String::new(),
    };

    let blue_sparks = resolve_blue_sparks_cached(sm_chara_id, lim, turn);
    #[cfg(feature = "matsuri")]
    matsuri_bridge::set_cached_blue_sparks(blue_sparks);

    format!(
        r#"{{"festa":{{"acts":[{}],"maxActLevel":{},"campRemain":{},"assistSupportLeft":{},"fatigueRecovery":{},"trainLevelTotal":{},"kensan":[{},{},{},{},{}],"persons":[{}],"checkPoints":[{}]}},"baseGame":{{"scenarioId":{},"umaId":{},"turn":{},"vital":{},"maxVital":{},"motivation":{},"fiveStatus":[{},{},{},{},{}],"fiveStatusLimit":[{},{},{},{},{}],"skillPt":{},"skillScore":0,"totalHints":{},"trainLevelCount":[{},{},{},{},{}],"ptScoreRate":1.0,"failureRateBias":{},"isIll":{},"isQieZhe":{},"isXiaoQie":{},"isAiJiao":{},"PositiveThinkingCount":{},"isRefreshMind":{},"LuckyCount":{},"zhongMaBlueCount":[{},{},{},{},{}],"isRacing":false,"cardId":[{}],"persons":[{}],"personDistribution":[{}],"lockedTrainingId":-1,"friendship_noncard_yayoi":{},"friendship_noncard_reporter":{},"friend_stage":{},"friend_outgoingUsed":{},"playing_state":{},"source":"{}","isAfterTraining":{},"raceHistory":[{}]{}{}{},"charaEffects":[{}],"training":{{}}}},"notes":{}}}"#,
        acts.join(","),
        max_act_level,
        camp_remain,
        assist_support_left,
        if fatigue_recovery { "true" } else { "false" },
        tl_total_json,
        kensan[0], kensan[1], kensan[2], kensan[3], kensan[4],
        festa_persons.join(","),
        check_points.join(","),
        sid,
        uma_id,
        turn,
        vital,
        max_vital,
        motivation,
        f[0], f[1], f[2], f[3], f[4],
        lim[0], lim[1], lim[2], lim[3], lim[4],
        skill_pt,
        total_hints,
        tl_count[0], tl_count[1], tl_count[2], tl_count[3], tl_count[4],
        failure_rate_bias,
        if is_ill_real { "true" } else { "false" },
        if is_qiezhe { "true" } else { "false" },
        if is_xiao_qie { "true" } else { "false" },
        if is_aijiao { "true" } else { "false" },
        positive_thinking_count,
        if is_refresh_mind { "true" } else { "false" },
        lucky_count,
        blue_sparks[0], blue_sparks[1], blue_sparks[2], blue_sparks[3], blue_sparks[4],
        card_id_json,
        persons_json,
        dist_json,
        yayoi_bond,
        reporter_bond,
        friend_stage,
        friend_outgoing_used,
        playing_state_override,
        source_override,
        if is_after_training { "true" } else { "false" },
        race_history_json,
        epoch_field,
        story_id_field,
        story_obj_field,
        eff_json,
        notes_json
    )'''

# 4) get_base_weight_hook 遵守 is_observe_only()
WB_HOOK_OLD = r'''        if let Some(v) = wb_override_lookup(arg0) {
            WB_OVR_HITS.fetch_add(1, Relaxed);
            WB_LOG[slot].store(arg0 as i64, Relaxed);
            WB_LOG[slot + 1].store(v as i64, Relaxed);
            return v;
        }
        // matsuri 闭环：训练位 / 稽古位按 matsuri 的分数返回
        if let Some(v) = mt_weight_for_arg(arg0) {
            MT_HITS.fetch_add(1, Relaxed);
            WB_LOG[slot].store(arg0 as i64, Relaxed);
            WB_LOG[slot + 1].store(v as i64, Relaxed);
            return v;
        }'''

WB_HOOK_NEW = r'''        if !matsuri_bridge::is_observe_only() {
            if let Some(v) = wb_override_lookup(arg0) {
                WB_OVR_HITS.fetch_add(1, Relaxed);
                WB_LOG[slot].store(arg0 as i64, Relaxed);
                WB_LOG[slot + 1].store(v as i64, Relaxed);
                return v;
            }
        }
        // matsuri 闭环：15 槽统筹；observe_only 时仍触发推理与同步但不覆写返回值
        if let Some(v) = mt_weight_for_arg(arg0) {
            if !matsuri_bridge::is_observe_only() {
                MT_HITS.fetch_add(1, Relaxed);
                WB_LOG[slot].store(arg0 as i64, Relaxed);
                WB_LOG[slot + 1].store(v as i64, Relaxed);
                return v;
            }
        }'''

# 5) mt_deck_json 增加 blue_sparks
DECK_JSON_OLD = r'''    format!(
        r#"{{"ok":true,"uma":{},"cards":[{}],"card_n":{},"raw":[{}]}}"#,
        id.uma,
        cards,
        id.cards.len(),
        raw
    )'''

DECK_JSON_NEW = r'''    let blue = matsuri_bridge::cached_blue_sparks();
    format!(
        r#"{{"ok":true,"uma":{},"cards":[{}],"card_n":{},"blue_sparks":[{},{},{},{},{}],"raw":[{}]}}"#,
        id.uma,
        cards,
        id.cards.len(),
        blue[0], blue[1], blue[2], blue[3], blue[4],
        raw
    )'''

# 6) MT_W 改用 i32::MIN 哨兵（允许 -50000 负抑制权重）
MT_W_OLD = r'''/// ★ ci_patch17: 15 槽归一化权重（0..4 训、5..9 稽、10 休、11 友、12 外、13 保、14 赛；-1=不接管）
static MT_W: [std::sync::atomic::AtomicI32; 15] = [
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
    std::sync::atomic::AtomicI32::new(-1),
];'''

MT_W_NEW = r'''const MT_UNSET: i32 = i32::MIN;
const MT_BEST_WEIGHT: i32 = 100_000;
const MT_SUPPRESS_WEIGHT: i32 = -50_000;

/// ★ ci_patch20: 15 槽归一化权重（MT_UNSET = i32::MIN 表示不接管；支持 -50_000 抑制原版加成）
static MT_W: [std::sync::atomic::AtomicI32; 15] = [
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
    std::sync::atomic::AtomicI32::new(MT_UNSET),
];'''

# 7) 升级 worker / state_hash / is_turn_start_event_turn / mt_recompute / ensure_turn_ready / mt_weight_for_arg / mt_json + GetFilterDataList / IsUsableTraining hooks
WORKER_HOOKS_OLD = r'''static MT_PEEKED_TURN: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static MT_PEEKED_EPOCH: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

static MT_WAKE: std::sync::OnceLock<(std::sync::Mutex<u64>, std::sync::Condvar)> =
    std::sync::OnceLock::new();
static MT_DONE: std::sync::OnceLock<(std::sync::Mutex<u64>, std::sync::Condvar)> =
    std::sync::OnceLock::new();

fn mt_wake_pair() -> &'static (std::sync::Mutex<u64>, std::sync::Condvar) {
    MT_WAKE.get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()))
}

fn mt_done_pair() -> &'static (std::sync::Mutex<u64>, std::sync::Condvar) {
    MT_DONE.get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()))
}

fn mt_notify_wake() {
    let (mu, cv) = mt_wake_pair();
    if let Ok(mut seq) = mu.lock() {
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }
}

fn mt_notify_done() {
    let (mu, cv) = mt_done_pair();
    if let Ok(mut seq) = mu.lock() {
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }
}

/// ★ ci_patch16: 零 invoke 快速读取当前 (turn_0based, single_mode_chara_id)
/// 仅读 WDM+96 -> SM+68 / SM+88 -> Chara+16，全程 is_valid_user_ptr + klass 校验，耗时 <2μs
unsafe fn mt_peek_turn_fast() -> (i32, i32) {
    if API.is_null() {
        return (-1, -1);
    }
    let image = get_image();
    if image.is_null() {
        return (-1, -1);
    }
    let wdm_class = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkDataManager").as_ptr(),
    );
    if wdm_class.is_null() {
        return (-1, -1);
    }
    let wdm = get_singleton(wdm_class);
    if !is_valid_user_ptr(wdm) {
        return (-1, -1);
    }
    let sm = read_ptr_at(wdm, 96);
    if !is_valid_user_ptr(sm) {
        return (-1, -1);
    }
    let sm_klass = std::ptr::read_unaligned::<*mut c_void>(sm as *const *mut c_void);
    if !is_valid_user_ptr(sm_klass)
        || !get_class_name_from_pointer(sm_klass).contains("WorkSingleModeData")
    {
        return (-1, -1);
    }
    let raw_turn = read_obscured_int_at(sm, 68);
    if raw_turn <= 0 || raw_turn > 200 {
        return (-1, -1);
    }
    let mut epoch_id = -1i32;
    let chara = read_ptr_at(sm, 88);
    if is_valid_user_ptr(chara) {
        let ck = std::ptr::read_unaligned::<*mut c_void>(chara as *const *mut c_void);
        if is_valid_user_ptr(ck)
            && get_class_name_from_pointer(ck).contains("WorkSingleModeCharaData")
        {
            let cid = read_obscured_int_at(chara, 16);
            if cid > 0 {
                epoch_id = cid;
            }
        }
    }
    let res = (raw_turn - 1, epoch_id);
    MT_PEEKED_TURN.store(res.0, std::sync::atomic::Ordering::Release);
    if res.1 > 0 {
        MT_PEEKED_EPOCH.store(res.1, std::sync::atomic::Ordering::Release);
    }
    res
}

/// 后台线程安全版回合探针：受 SIGSEGV 冷却 + READ_MUTEX + sigsetjmp 保护
unsafe fn mt_peek_turn_protected() -> (i32, i32) {
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if now_s < SIGSEGV_COOLDOWN_UNTIL.load(std::sync::atomic::Ordering::Acquire) {
        return (-1, -1);
    }
    ensure_il2cpp_thread_attached();
    let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
    if jmp != 0 {
        sigsegv_disarm();
        return (-1, -1);
    }
    sigsegv_arm();
    let res = mt_peek_turn_fast();
    sigsegv_disarm();
    res
}

static MT_WORKER_ON: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn mt_start_worker() {
    use std::sync::atomic::Ordering::{Acquire, Relaxed};
    if MT_WORKER_ON.swap(true, Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("matsuri-worker".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            // 首轮让游戏先稳定，避开启动/加载的抖动期
            std::thread::sleep(std::time::Duration::from_secs(5));
            let mut last_wake_seq: u64 = 0;
            loop {
                // 门禁：最近 60 秒内 GetBaseWeight 被调用过才活动（跨动画/赛事/事件保持热态，
                // 能在下回合进入 Home 屏瞬间提前预算；标题画面/结算后 60 秒自动静默）
                let last = MT_LAST_HIT.load(Relaxed);
                let idle = last == 0 || wb_now_ms().saturating_sub(last) > 60_000;
                if idle {
                    let (mu, cv) = mt_wake_pair();
                    if let Ok(guard) = mu.lock() {
                        if *guard == last_wake_seq {
                            let (g2, _) = cv
                                .wait_timeout(guard, std::time::Duration::from_millis(1000))
                                .unwrap_or_else(|e| e.into_inner());
                            last_wake_seq = *g2;
                        } else {
                            last_wake_seq = *guard;
                        }
                    }
                    continue;
                }

                // 活跃态：受 sigsetjmp 保护快速检查回合/局号是否变化，避免同回合重复跑 MCTS
                let (cur_turn, cur_epoch) = unsafe { mt_peek_turn_protected() };
                let cached_turn = MT_TURN.load(Acquire);
                let cached_epoch = MT_EPOCH_ID.load(Acquire);
                let state = MT_STATE.load(Acquire);
                let need_run = !matsuri_bridge::ready()
                    || (cur_turn >= 0
                        && (state != 1
                            || cur_turn != cached_turn
                            || (cur_epoch > 0 && cur_epoch != cached_epoch)));

                // 若同回合刚尝试失败/跳过，1.2 秒内不紧密重试（避免空转）
                let skip_retry = cur_turn >= 0
                    && cur_turn == MT_ATTEMPTED_TURN.load(Acquire)
                    && state != 1
                    && wb_now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Acquire)) < 1200;

                if need_run && !skip_retry {
                    let r = std::panic::catch_unwind(|| unsafe { mt_recompute(cur_turn, cur_epoch) });
                    if r.is_err() {
                        if let Ok(mut g) = MT_ERR.lock() {
                            *g = format!("{} | worker panic", g);
                        }
                        MT_STATE.store(2, std::sync::atomic::Ordering::Release);
                        if cur_turn >= 0 {
                            MT_ATTEMPTED_TURN.store(cur_turn, std::sync::atomic::Ordering::Release);
                            MT_ATTEMPTED_AT.store(wb_now_ms(), std::sync::atomic::Ordering::Release);
                        }
                    }
                    mt_notify_done();
                }

                // 活跃期 200ms 轮询（或被 GetBaseWeight 即时唤醒）
                let (mu, cv) = mt_wake_pair();
                if let Ok(guard) = mu.lock() {
                    if *guard == last_wake_seq {
                        let (g2, _) = cv
                            .wait_timeout(guard, std::time::Duration::from_millis(200))
                            .unwrap_or_else(|e| e.into_inner());
                        last_wake_seq = *g2;
                    } else {
                        last_wake_seq = *guard;
                    }
                }
            }
        });
    if spawned.is_err() {
        MT_WORKER_ON.store(false, Relaxed);
    }
}

unsafe fn mt_recompute(peek_turn: i32, peek_epoch: i32) {
    use std::sync::atomic::Ordering::{Acquire, Release};

    // SIGSEGV 冷却期内不动游戏内存
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if now_s < SIGSEGV_COOLDOWN_UNTIL.load(Acquire) {
        return;
    }

    ensure_il2cpp_thread_attached();

    // 仅在快速内存读取阶段持有 READ_MUTEX + 线程绑定 sigsetjmp 保护；
    // 拿到纯 Rust 字符串后立刻释锁，避免 MCTS 搜索阻塞 HTTP 端点。
    let (identity, frame) = {
        let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
        if jmp != 0 {
            sigsegv_disarm();
            MT_STATE.store(2, Release);
            mt_set_err("sigsegv_recovered_in_worker".to_string());
            if peek_turn >= 0 {
                MT_ATTEMPTED_TURN.store(peek_turn, Release);
                MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
            }
            return;
        }
        sigsegv_arm();
        let id = mt_read_identity();
        let fr = if id.uma > 0 && id.cards.len() == 6 {
            build_matsuri_frame()
        } else {
            String::new()
        };
        sigsegv_disarm();
        (id, fr)
    };

    if identity.uma == 0 || identity.cards.len() != 6 {
        MT_STATE.store(2, Release);
        mt_set_err(format!(
            "identity_not_ready(uma={}, cards={:?})",
            identity.uma, identity.cards
        ));
        if peek_turn >= 0 {
            MT_ATTEMPTED_TURN.store(peek_turn, Release);
            MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
        }
        return;
    }

    // 身份变了才重建 session（重建会丢会话状态）
    let key = format!("{}:{:?}", identity.uma, identity.cards);
    let need_init = !matsuri_bridge::ready()
        || MT_ID_KEY
            .lock()
            .map(|g| g.as_str() != key.as_str())
            .unwrap_or(true);
    if need_init {
        match matsuri_bridge::init(identity.uma, &identity.cards, 61444) {
            Ok(()) => {
                if let Ok(mut g) = MT_ID_KEY.lock() {
                    *g = key;
                }
            }
            Err(e) => {
                MT_STATE.store(2, Release);
                mt_set_err(format!(
                    "init(uma={}, cards={:?}): {e}",
                    identity.uma, identity.cards
                ));
                if peek_turn >= 0 {
                    MT_ATTEMPTED_TURN.store(peek_turn, Release);
                    MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
                }
                return;
            }
        }
    }

    if frame.is_empty() || frame.contains("\"error\"") {
        MT_STATE.store(2, Release);
        mt_set_err(format!("frame: {}", frame.chars().take(120).collect::<String>()));
        if peek_turn >= 0 {
            MT_ATTEMPTED_TURN.store(peek_turn, Release);
            MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
        }
        return;
    }

    let has_real_festa = frame.contains("festa_dataset_live");
    MT_FESTA_LIVE.store(has_real_festa, Release);

    // ★ ci_patch18: 教诲附着弹窗过渡帧（turn>=2 且全部 adviceId==0），跳过本次推演待确认后再算
    if frame.contains("advice_pending") {
        MT_STATE.store(0, Release);
        mt_set_err("skip: advice_pending".to_string());
        return;
    }

    let decision = match matsuri_bridge::decide(&frame) {
        Ok(d) => d,
        Err(e) => {
            MT_STATE.store(2, Release);
            mt_set_err(format!("decide: {e}"));
            if peek_turn >= 0 {
                MT_ATTEMPTED_TURN.store(peek_turn, Release);
                MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
            }
            return;
        }
    };

    MT_LAST_MS.store(decision.elapsed_ms, Release);
    MT_ATTEMPTED_TURN.store(decision.turn, Release);
    MT_ATTEMPTED_AT.store(wb_now_ms(), Release);

    // 重复帧（同回合幂等 skip）直接保留当前 MT_STATE=1 与 MT_W，并对齐 MT_TURN
    if decision.chosen < 0 || decision.actions.is_empty() {
        if decision.note.contains("重复帧") {
            if MT_STATE.load(Acquire) == 1 && MT_TURN.load(Acquire) == decision.turn {
                if peek_epoch > 0 {
                    MT_EPOCH_ID.store(peek_epoch, Release);
                }
                return;
            }
            return;
        }
        MT_TURN.store(decision.turn, Release);
        if peek_epoch > 0 {
            MT_EPOCH_ID.store(peek_epoch, Release);
        }
        MT_CHOSEN_TAG.store(-1, Release);
        MT_STATE.store(0, Release);
        mt_set_err(format!("skip: {}", decision.note));
        return;
    }

    let has_act_cand = decision
        .actions
        .iter()
        .any(|(tag, _)| matches!(mt_slot(*tag), Some(5..=9)));
    // ★ ci_patch16: 真实 FestaDataSet 就绪时（无论本回合是否有满槽稽古），统一 10 槽统筹并把首选拉到 1000
    let unified_10slot = has_real_festa || has_act_cand;

    // ★ ci_patch17: 仅统计训练/稽古槽（slot < active_limit）的分值区间，绝不把非训练槽混入训练归一化
    let active_limit: usize = if unified_10slot { 10 } else { 5 };
    let mut min_score = f64::INFINITY;
    let mut max_score = f64::NEG_INFINITY;
    for (tag, s) in decision.actions.iter() {
        if let Some(slot) = mt_slot(*tag) {
            if slot < active_limit && s.is_finite() {
                if *s < min_score {
                    min_score = *s;
                }
                if *s > max_score {
                    max_score = *s;
                }
            }
        }
    }
    let has_train_scores = min_score.is_finite() && max_score.is_finite();
    let span = if has_train_scores {
        max_score - min_score
    } else {
        0.0
    };

    // 默认全部 -1（不接管退回原值），绝不默认清零！
    let mut next_w = [-1i32; 15];
    let best_slot = mt_slot(decision.chosen_tag);
    let best_is_train = matches!(best_slot, Some(s) if s < active_limit);
    let best_is_non_train = matches!(best_slot, Some(10..=14));

    if has_train_scores {
        // 先将 active_limit 内未出现在候选中的不可用槽置 0，再把全部有分候选按相对分保序写入
        for i in 0..active_limit {
            next_w[i] = 0;
        }
        let (lo, hi, mid): (f64, f64, i32) = if best_is_non_train {
            // ★ 首选为非训练（休/友/外/保/赛）：压低训练量级但完整保留相对排序，绝不清零！
            if unified_10slot {
                (1.0, 40.0, 20)
            } else {
                (1.0, 30.0, 15)
            }
        } else if unified_10slot {
            (10.0, 200.0, 100)
        } else {
            (10.0, 70.0, 40)
        };
        let lo_i = lo as i32;
        let hi_i = hi as i32;
        for (tag, score) in decision.actions.iter() {
            if let Some(slot) = mt_slot(*tag) {
                if slot < active_limit {
                    let w = if score.is_finite() && span > 1e-6 {
                        (lo + (hi - lo) * ((*score - min_score) / span)).round() as i32
                    } else {
                        mid
                    };
                    next_w[slot] = w.clamp(lo_i, hi_i);
                }
            }
        }
    }

    // 拉高最终首选槽位：
    // - 训练/稽古首选：unified 态给 1000（降级态给 170 低于原版 200 稽古），非训练槽 10..15 保持 -1
    // - 非训练首选（10 休 / 11 友 / 12 外 / 13 保 / 14 赛）：给 1000 压过训练的 1..40 + ≤242 条件加分；
    //   若被游戏硬过滤（如体力>=100），游戏回退选训练时仍按 1..40 保序选最优项！
    if let Some(b) = best_slot {
        if best_is_train {
            next_w[b] = if unified_10slot { 1000 } else { 170 };
        } else if best_is_non_train {
            next_w[b] = 1000;
        }
    }

    for i in 0..MT_W.len() {
        MT_W[i].store(next_w[i], Release);
    }

    MT_TURN.store(decision.turn, Release);
    if peek_epoch > 0 {
        MT_EPOCH_ID.store(peek_epoch, Release);
    }
    MT_CHOSEN_TAG.store(decision.chosen_tag, Release);
    MT_STATE.store(1, Release);
    mt_set_err(String::new());
}

/// hook 用：给定 omakase 行号，返回 matsuri 的权重（None = 不接管）
/// ★ ci_patch16: 携带回合号校验 + 即时唤醒有界等待，彻底消除“拿上回合旧权重打这回合”
unsafe fn mt_weight_for_arg(arg: i32) -> Option<i32> {
    use std::sync::atomic::Ordering::{Acquire, Relaxed};
    // ★ ci_patch19: 热开关（ai_search.txt 写 enabled=false 立即全退回原版 omakase，无需重启）
    if !matsuri_bridge::is_enabled() {
        return None;
    }
    // 活跃信号：worker 靠这个判断"现在是不是在决策中"
    MT_LAST_HIT.store(wb_now_ms(), Relaxed);

    // 非训练/稽古行直接放行，不触发等待
    let tag = matsuri_bridge::omakase_arg_to_tag(arg)?;
    let slot = mt_slot(tag)?;

    let (cur_turn, cur_epoch) = mt_peek_turn_fast();
    if cur_turn >= 0 {
        let mut turn_ok = MT_STATE.load(Acquire) == 1
            && MT_TURN.load(Acquire) == cur_turn
            && (cur_epoch <= 0 || MT_EPOCH_ID.load(Acquire) == cur_epoch);

        if !turn_ok {
            // 立即唤醒 worker 算本回合
            mt_notify_wake();

            // 仅当引擎已完成 7.3MB 数据初始化且 worker 尚未结算过本回合时，有界等待本回合出分
            let already_attempted = MT_ATTEMPTED_TURN.load(Acquire) == cur_turn
                && wb_now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Acquire)) < 1200;
            if matsuri_bridge::ready() && !already_attempted {
                MT_SYNC_WAITS.fetch_add(1, Relaxed);
                let budget = std::time::Duration::from_millis(matsuri_bridge::wait_budget_ms());
                let deadline = std::time::Instant::now() + budget;
                let (mu, cv) = mt_done_pair();
                if let Ok(mut guard) = mu.lock() {
                    loop {
                        if MT_TURN.load(Acquire) == cur_turn
                            && MT_STATE.load(Acquire) == 1
                            && (cur_epoch <= 0 || MT_EPOCH_ID.load(Acquire) == cur_epoch)
                        {
                            turn_ok = true;
                            break;
                        }
                        if MT_ATTEMPTED_TURN.load(Acquire) == cur_turn
                            && wb_now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Acquire)) < 1200
                        {
                            break;
                        }
                        let now_inst = std::time::Instant::now();
                        if now_inst >= deadline {
                            break;
                        }
                        let rem = deadline - now_inst;
                        let (g2, _) = cv
                            .wait_timeout(guard, rem)
                            .unwrap_or_else(|e| e.into_inner());
                        guard = g2;
                    }
                }
                if turn_ok {
                    MT_SYNC_HITS.fetch_add(1, Relaxed);
                }
            }

            if !turn_ok {
                // 严禁复用上回合旧权重！未对齐时退回原版
                MT_STALE_SKIPS.fetch_add(1, Relaxed);
                return None;
            }
        }
    } else if MT_STATE.load(Acquire) != 1 {
        return None;
    }

    let w = MT_W[slot].load(Acquire);
    if w < 0 {
        None
    } else {
        Some(w)
    }
}

fn mt_json() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    let names = [
        "速", "耐", "力", "根", "智", "稽1", "稽2", "稽3", "稽4", "稽5", "休", "友", "外", "保",
        "赛",
    ];
    let mut parts: Vec<String> = Vec::new();
    for i in 0..MT_W.len() {
        parts.push(format!(
            r#"{{"slot":"{}","w":{}}}"#,
            names[i],
            MT_W[i].load(Relaxed)
        ));
    }
    let err = MT_ERR
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
        .replace('"', "'");
    let cur_turn = MT_PEEKED_TURN.load(Relaxed);
    let cur_epoch = MT_PEEKED_EPOCH.load(Relaxed);
    format!(
        r#"{{"ok":true,"state":{},"ready":{},"festa_live":{},"turn":{},"cur_turn":{},"epoch":{},"cur_epoch":{},"attempted_turn":{},"chosen_tag":{},"hits":{},"sync_waits":{},"sync_hits":{},"stale_skips":{},"last_ms":{},"weights":[{}],"last_error":"{}"}}"#,
        MT_STATE.load(Relaxed),
        matsuri_bridge::ready(),
        MT_FESTA_LIVE.load(Relaxed),
        MT_TURN.load(Relaxed),
        cur_turn,
        MT_EPOCH_ID.load(Relaxed),
        cur_epoch,
        MT_ATTEMPTED_TURN.load(Relaxed),
        MT_CHOSEN_TAG.load(Relaxed),
        MT_HITS.load(Relaxed),
        MT_SYNC_WAITS.load(Relaxed),
        MT_SYNC_HITS.load(Relaxed),
        MT_STALE_SKIPS.load(Relaxed),
        MT_LAST_MS.load(Relaxed),
        parts.join(","),
        err
    )
}'''

WORKER_HOOKS_NEW = r'''static MT_PEEKED_TURN: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static MT_PEEKED_EPOCH: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static MT_PEEKED_HASH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MT_STATE_HASH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MT_ATTEMPTED_HASH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MT_STALE_RECOMPUTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MT_WANTED_TURN: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static MT_WANTED_EPOCH: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static WB_LAST_TURN: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static WB_LAST_EPOCH: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

static FILTER_INSTALLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static FILTER_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FILTER_CLEARED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static USABLE_TRAIN_INSTALLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static USABLE_TRAIN_REJECTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static USABLE_TRAIN_ALLOWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline]
fn is_turn_start_event_turn(turn: i32) -> bool {
    matches!(turn, 2 | 11 | 24 | 30 | 35 | 48 | 54 | 59)
}

static MT_WAKE: std::sync::OnceLock<(std::sync::Mutex<u64>, std::sync::Condvar)> =
    std::sync::OnceLock::new();
static MT_DONE: std::sync::OnceLock<(std::sync::Mutex<u64>, std::sync::Condvar)> =
    std::sync::OnceLock::new();

fn mt_wake_pair() -> &'static (std::sync::Mutex<u64>, std::sync::Condvar) {
    MT_WAKE.get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()))
}

fn mt_done_pair() -> &'static (std::sync::Mutex<u64>, std::sync::Condvar) {
    MT_DONE.get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()))
}

fn mt_notify_wake() {
    let (mu, cv) = mt_wake_pair();
    if let Ok(mut seq) = mu.lock() {
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }
}

fn mt_notify_done() {
    let (mu, cv) = mt_done_pair();
    if let Ok(mut seq) = mu.lock() {
        *seq = seq.wrapping_add(1);
        cv.notify_all();
    }
}

/// 零 invoke 快速读取当前 (turn_0based, single_mode_chara_id)
unsafe fn mt_peek_turn_fast() -> (i32, i32) {
    if API.is_null() {
        return (-1, -1);
    }
    let image = get_image();
    if image.is_null() {
        return (-1, -1);
    }
    let wdm_class = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkDataManager").as_ptr(),
    );
    if wdm_class.is_null() {
        return (-1, -1);
    }
    let wdm = get_singleton(wdm_class);
    if !is_valid_user_ptr(wdm) {
        return (-1, -1);
    }
    let sm = read_ptr_at(wdm, 96);
    if !is_valid_user_ptr(sm) {
        return (-1, -1);
    }
    let sm_klass = std::ptr::read_unaligned::<*mut c_void>(sm as *const *mut c_void);
    if !is_valid_user_ptr(sm_klass)
        || !get_class_name_from_pointer(sm_klass).contains("WorkSingleModeData")
    {
        return (-1, -1);
    }
    let raw_turn = read_obscured_int_at(sm, 68);
    if raw_turn <= 0 || raw_turn > 200 {
        return (-1, -1);
    }
    let mut epoch_id = -1i32;
    let chara = read_ptr_at(sm, 88);
    if is_valid_user_ptr(chara) {
        let ck = std::ptr::read_unaligned::<*mut c_void>(chara as *const *mut c_void);
        if is_valid_user_ptr(ck)
            && get_class_name_from_pointer(ck).contains("WorkSingleModeCharaData")
        {
            let cid = read_obscured_int_at(chara, 16);
            if cid > 0 {
                epoch_id = cid;
            }
        }
    }
    let res = (raw_turn - 1, epoch_id);
    MT_PEEKED_TURN.store(res.0, std::sync::atomic::Ordering::Release);
    if res.1 > 0 {
        MT_PEEKED_EPOCH.store(res.1, std::sync::atomic::Ordering::Release);
    }
    res
}

/// ★ ci_patch20: 零 invoke 快速读取 (turn_0based, epoch_id, state_hash)
/// 同回合内若事件/继承/教诲改写了内存，指纹自动变化并触发失效重算
unsafe fn mt_peek_turn_state_fast() -> (i32, i32, u64) {
    if API.is_null() {
        return (-1, -1, 0);
    }
    let image = get_image();
    if image.is_null() {
        return (-1, -1, 0);
    }
    let wdm_class = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkDataManager").as_ptr(),
    );
    if wdm_class.is_null() {
        return (-1, -1, 0);
    }
    let wdm = get_singleton(wdm_class);
    if !is_valid_user_ptr(wdm) {
        return (-1, -1, 0);
    }
    let sm = read_ptr_at(wdm, 96);
    if !is_valid_user_ptr(sm) {
        return (-1, -1, 0);
    }
    let sm_klass = std::ptr::read_unaligned::<*mut c_void>(sm as *const *mut c_void);
    if !is_valid_user_ptr(sm_klass)
        || !get_class_name_from_pointer(sm_klass).contains("WorkSingleModeData")
    {
        return (-1, -1, 0);
    }
    let raw_turn = read_obscured_int_at(sm, 68);
    if raw_turn <= 0 || raw_turn > 200 {
        return (-1, -1, 0);
    }
    let chara = read_ptr_at(sm, 88);
    if !is_valid_user_ptr(chara) {
        return (raw_turn - 1, -1, 0);
    }
    let ck = std::ptr::read_unaligned::<*mut c_void>(chara as *const *mut c_void);
    if !is_valid_user_ptr(ck) || !get_class_name_from_pointer(ck).contains("WorkSingleModeCharaData")
    {
        return (raw_turn - 1, -1, 0);
    }
    let epoch_id = read_obscured_int_at(chara, 16);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    fnv_mix_i32(&mut h, raw_turn);
    fnv_mix_i32(&mut h, epoch_id);
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 208));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 228));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 1056));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 704));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 248));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 268));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 288));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 308));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 328));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 348));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 368));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 388));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 408));
    fnv_mix_i32(&mut h, read_obscured_int_at(chara, 428));

    let eff_arr = read_ptr_at(chara, 1080);
    if is_valid_user_ptr(eff_arr) {
        let effs = read_inline_obscured_int_array(eff_arr);
        fnv_mix_i32(&mut h, effs.len() as i32);
        for eid in effs {
            fnv_mix_i32(&mut h, eid);
        }
    }

    let mut hint_sum: i32 = 0;
    let tips_lv_off = mt_offsets().skill_tips_level;
    let tips_list = read_ptr_at(chara, 696);
    if is_valid_user_ptr(tips_list) {
        let tips_cnt = read_int_at(tips_list, 0x18);
        let tips_items = read_ptr_at(tips_list, 0x10);
        fnv_mix_i32(&mut h, tips_cnt);
        if tips_cnt > 0 && tips_cnt < 512 && is_valid_user_ptr(tips_items) {
            let base = tips_items as *const u8;
            for i in 0..(tips_cnt as usize) {
                let item = std::ptr::read_unaligned::<*mut c_void>(
                    base.add(IL2CPP_LIST_ITEMS_OFF + i * IL2CPP_LIST_ITEM_SIZE)
                        as *const *mut c_void,
                );
                if is_valid_user_ptr(item) {
                    let lv = read_obscured_int_at(item as *const c_void, tips_lv_off);
                    if (1..=5).contains(&lv) {
                        hint_sum += lv;
                    }
                }
            }
        }
    }
    fnv_mix_i32(&mut h, hint_sum);

    let rh_list = read_ptr_at(sm, 208);
    if is_valid_user_ptr(rh_list) {
        fnv_mix_i32(&mut h, read_int_at(rh_list, 0x18));
    }

    let home_info = read_ptr_at(sm, 112);
    if is_valid_user_ptr(home_info) {
        let cmd_arr = read_ptr_at(home_info, 16);
        if is_valid_user_ptr(cmd_arr) {
            let cmd_len = seq_len(cmd_arr).min(32);
            fnv_mix_i32(&mut h, cmd_len as i32);
            for i in 0..cmd_len {
                let ep = seq_item(cmd_arr, i);
                if !is_valid_user_ptr(ep) {
                    continue;
                }
                fnv_mix_i32(&mut h, read_obscured_int_at(ep, 36));
                let tp_arr = read_ptr_at(ep, TRAINING_PARTNER_ARRAY_OFF);
                if is_valid_user_ptr(tp_arr) {
                    for pid in read_inline_obscured_int_array(tp_arr) {
                        fnv_mix_i32(&mut h, pid);
                    }
                }
                let tips_arr = read_ptr_at(ep, TIPS_EVENT_PARTNER_ARRAY_OFF);
                if is_valid_user_ptr(tips_arr) {
                    for tid in read_inline_obscured_int_array(tips_arr) {
                        fnv_mix_i32(&mut h, tid);
                    }
                }
            }
        }
    }

    let festa_obj = read_ptr_at(chara, 1232);
    if is_valid_user_ptr(festa_obj) {
        let ds = read_ptr_at(festa_obj, 16);
        if is_valid_user_ptr(ds) {
            let fi = read_ptr_at(ds, 16);
            if is_valid_user_ptr(fi) {
                fnv_mix_i32(&mut h, read_obscured_int_at(fi, 16));
            }
            let acts_arr = read_ptr_at(ds, 48);
            if is_valid_user_ptr(acts_arr) {
                let n = seq_len(acts_arr).min(8);
                fnv_mix_i32(&mut h, n as i32);
                for i in 0..n {
                    let e = seq_item(acts_arr, i);
                    if !is_valid_user_ptr(e) {
                        continue;
                    }
                    fnv_mix_i32(&mut h, read_obscured_int_at(e, 16));
                    fnv_mix_i32(&mut h, read_obscured_int_at(e, 36));
                    fnv_mix_i32(&mut h, read_obscured_int_at(e, 56));
                    fnv_mix_i32(&mut h, read_obscured_int_at(e, 116));
                }
            }
            let adv_arr = read_ptr_at(ds, 40);
            if is_valid_user_ptr(adv_arr) {
                let n = seq_len(adv_arr).min(16);
                fnv_mix_i32(&mut h, n as i32);
                for i in 0..n {
                    let e = seq_item(adv_arr, i);
                    if !is_valid_user_ptr(e) {
                        continue;
                    }
                    fnv_mix_i32(&mut h, read_obscured_int_at(e, 16));
                    fnv_mix_i32(&mut h, read_obscured_int_at(e, 36));
                }
            }
        }
    }

    let final_hash = if h == 0 { 1 } else { h };
    (raw_turn - 1, if epoch_id > 0 { epoch_id } else { -1 }, final_hash)
}

/// 后台线程安全版状态探针：受 SIGSEGV 冷却 + READ_MUTEX + sigsetjmp 保护
unsafe fn mt_peek_turn_state_protected() -> (i32, i32, u64) {
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if now_s < SIGSEGV_COOLDOWN_UNTIL.load(std::sync::atomic::Ordering::Acquire) {
        return (-1, -1, 0);
    }
    ensure_il2cpp_thread_attached();
    let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
    if jmp != 0 {
        sigsegv_disarm();
        return (-1, -1, 0);
    }
    sigsegv_arm();
    let res = mt_peek_turn_state_fast();
    sigsegv_disarm();
    res
}

static MT_WORKER_ON: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn mt_start_worker() {
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
    if MT_WORKER_ON.swap(true, Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("matsuri-worker".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let mut last_wake_seq: u64 = 0;
            loop {
                let last = MT_LAST_HIT.load(Relaxed);
                let idle = last == 0 || wb_now_ms().saturating_sub(last) > 60_000;
                if idle {
                    let (mu, cv) = mt_wake_pair();
                    if let Ok(guard) = mu.lock() {
                        if *guard == last_wake_seq {
                            let (g2, _) = cv
                                .wait_timeout(guard, std::time::Duration::from_millis(1000))
                                .unwrap_or_else(|e| e.into_inner());
                            last_wake_seq = *g2;
                        } else {
                            last_wake_seq = *guard;
                        }
                    }
                    continue;
                }

                let (cur_turn, cur_epoch, cur_hash) = unsafe { mt_peek_turn_state_protected() };
                if cur_turn >= 0 {
                    MT_PEEKED_TURN.store(cur_turn, Release);
                }
                if cur_epoch > 0 {
                    MT_PEEKED_EPOCH.store(cur_epoch, Release);
                }
                if cur_hash != 0 {
                    MT_PEEKED_HASH.store(cur_hash, Release);
                }
                let cached_turn = MT_TURN.load(Acquire);
                let cached_epoch = MT_EPOCH_ID.load(Acquire);
                let cached_hash = MT_STATE_HASH.load(Acquire);
                let state = MT_STATE.load(Acquire);
                let hash_changed = cur_hash != 0 && cached_hash != 0 && cur_hash != cached_hash;

                let is_wanted = cur_turn >= 0
                    && MT_WANTED_TURN.load(Acquire) == cur_turn
                    && (cur_epoch <= 0 || MT_WANTED_EPOCH.load(Acquire) == cur_epoch);
                let defer_speculative = matsuri_bridge::ready()
                    && cur_turn >= 0
                    && is_turn_start_event_turn(cur_turn)
                    && !is_wanted;

                let need_run = !matsuri_bridge::ready()
                    || (!defer_speculative
                        && cur_turn >= 0
                        && (state != 1
                            || cur_turn != cached_turn
                            || (cur_epoch > 0 && cur_epoch != cached_epoch)
                            || hash_changed));

                let skip_retry = cur_turn >= 0
                    && cur_turn == MT_ATTEMPTED_TURN.load(Acquire)
                    && (cur_hash == 0 || cur_hash == MT_ATTEMPTED_HASH.load(Acquire))
                    && state != 1
                    && wb_now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Acquire)) < 1200;

                if need_run && !skip_retry {
                    if state == 1
                        && cur_turn == cached_turn
                        && (cur_epoch <= 0 || cur_epoch == cached_epoch)
                        && hash_changed
                    {
                        let n = MT_STALE_RECOMPUTES.fetch_add(1, Relaxed) + 1;
                        unsafe {
                            ura_log(
                                3,
                                &format!(
                                    "mt_recompute #{n}: T{cur_turn} state_hash changed (0x{cached_hash:x} -> 0x{cur_hash:x}), refreshing"
                                ),
                            );
                        }
                    }
                    let r = std::panic::catch_unwind(|| unsafe {
                        mt_recompute(cur_turn, cur_epoch, cur_hash);
                    });
                    if r.is_err() {
                        if let Ok(mut g) = MT_ERR.lock() {
                            *g = format!("{} | worker panic", g);
                        }
                        MT_STATE.store(2, Release);
                        if cur_turn >= 0 {
                            MT_ATTEMPTED_TURN.store(cur_turn, Release);
                            MT_ATTEMPTED_HASH.store(cur_hash, Release);
                            MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
                        }
                    }
                    mt_notify_done();
                }

                let (mu, cv) = mt_wake_pair();
                if let Ok(guard) = mu.lock() {
                    if *guard == last_wake_seq {
                        let (g2, _) = cv
                            .wait_timeout(guard, std::time::Duration::from_millis(200))
                            .unwrap_or_else(|e| e.into_inner());
                        last_wake_seq = *g2;
                    } else {
                        last_wake_seq = *guard;
                    }
                }
            }
        });
    if spawned.is_err() {
        MT_WORKER_ON.store(false, Relaxed);
    }
}

unsafe fn mt_recompute(peek_turn: i32, peek_epoch: i32, peek_hash: u64) {
    use std::sync::atomic::Ordering::{Acquire, Release};

    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if now_s < SIGSEGV_COOLDOWN_UNTIL.load(Acquire) {
        return;
    }

    ensure_il2cpp_thread_attached();

    let (identity, frame, eff_turn, eff_epoch, eff_hash) = {
        let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
        if jmp != 0 {
            sigsegv_disarm();
            MT_STATE.store(2, Release);
            mt_set_err("sigsegv_recovered_in_worker".to_string());
            if peek_turn >= 0 {
                MT_ATTEMPTED_TURN.store(peek_turn, Release);
                MT_ATTEMPTED_HASH.store(peek_hash, Release);
                MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
            }
            return;
        }
        sigsegv_arm();
        let (snap_turn, snap_epoch, snap_hash) = mt_peek_turn_state_fast();
        let eff_t = if snap_turn >= 0 { snap_turn } else { peek_turn };
        let eff_e = if snap_epoch > 0 { snap_epoch } else { peek_epoch };
        let eff_h = if snap_hash != 0 { snap_hash } else { peek_hash };
        let id = mt_read_identity();
        let fr = if id.uma > 0 && id.cards.len() == 6 {
            build_matsuri_frame()
        } else {
            String::new()
        };
        sigsegv_disarm();
        (id, fr, eff_t, eff_e, eff_h)
    };

    if identity.uma == 0 || identity.cards.len() != 6 {
        MT_STATE.store(2, Release);
        mt_set_err(format!(
            "identity_not_ready(uma={}, cards={:?})",
            identity.uma, identity.cards
        ));
        if eff_turn >= 0 {
            MT_ATTEMPTED_TURN.store(eff_turn, Release);
            MT_ATTEMPTED_HASH.store(eff_hash, Release);
            MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
        }
        return;
    }

    let key = format!("{}:{:?}", identity.uma, identity.cards);
    let need_init = !matsuri_bridge::ready()
        || MT_ID_KEY
            .lock()
            .map(|g| g.as_str() != key.as_str())
            .unwrap_or(true);
    if need_init {
        match matsuri_bridge::init(identity.uma, &identity.cards, 61444) {
            Ok(()) => {
                if let Ok(mut g) = MT_ID_KEY.lock() {
                    *g = key;
                }
            }
            Err(e) => {
                MT_STATE.store(2, Release);
                mt_set_err(format!(
                    "init(uma={}, cards={:?}): {e}",
                    identity.uma, identity.cards
                ));
                if eff_turn >= 0 {
                    MT_ATTEMPTED_TURN.store(eff_turn, Release);
                    MT_ATTEMPTED_HASH.store(eff_hash, Release);
                    MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
                }
                return;
            }
        }
    }

    if frame.is_empty() || frame.contains("\"error\"") {
        MT_STATE.store(2, Release);
        mt_set_err(format!("frame: {}", frame.chars().take(120).collect::<String>()));
        if eff_turn >= 0 {
            MT_ATTEMPTED_TURN.store(eff_turn, Release);
            MT_ATTEMPTED_HASH.store(eff_hash, Release);
            MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
        }
        return;
    }

    let has_real_festa = frame.contains("festa_dataset_live");
    MT_FESTA_LIVE.store(has_real_festa, Release);

    if frame.contains("advice_pending") {
        MT_STATE.store(0, Release);
        mt_set_err("skip: advice_pending".to_string());
        return;
    }

    let decision = match matsuri_bridge::decide(&frame) {
        Ok(d) => d,
        Err(e) => {
            MT_STATE.store(2, Release);
            mt_set_err(format!("decide: {e}"));
            if eff_turn >= 0 {
                MT_ATTEMPTED_TURN.store(eff_turn, Release);
                MT_ATTEMPTED_HASH.store(eff_hash, Release);
                MT_ATTEMPTED_AT.store(wb_now_ms(), Release);
            }
            return;
        }
    };

    MT_LAST_MS.store(decision.elapsed_ms, Release);
    MT_ATTEMPTED_TURN.store(decision.turn, Release);
    MT_ATTEMPTED_HASH.store(eff_hash, Release);
    MT_ATTEMPTED_AT.store(wb_now_ms(), Release);

    if decision.chosen < 0 || decision.actions.is_empty() {
        if decision.note.contains("重复帧") {
            if MT_STATE.load(Acquire) == 1 && MT_TURN.load(Acquire) == decision.turn {
                if eff_epoch > 0 {
                    MT_EPOCH_ID.store(eff_epoch, Release);
                }
                if eff_hash != 0 {
                    MT_STATE_HASH.store(eff_hash, Release);
                }
                return;
            }
            return;
        }
        MT_TURN.store(decision.turn, Release);
        if eff_epoch > 0 {
            MT_EPOCH_ID.store(eff_epoch, Release);
        }
        MT_STATE_HASH.store(eff_hash, Release);
        MT_CHOSEN_TAG.store(-1, Release);
        MT_STATE.store(0, Release);
        mt_set_err(format!("skip: {}", decision.note));
        return;
    }

    let has_act_cand = decision
        .actions
        .iter()
        .any(|(tag, _)| matches!(mt_slot(*tag), Some(5..=9)));
    let unified_10slot = has_real_festa || has_act_cand;
    let active_limit: usize = if unified_10slot { 10 } else { 5 };

    let mut min_score = f64::INFINITY;
    let mut max_score = f64::NEG_INFINITY;
    for (tag, s) in decision.actions.iter() {
        if let Some(slot) = mt_slot(*tag) {
            if slot < active_limit && s.is_finite() {
                if *s < min_score {
                    min_score = *s;
                }
                if *s > max_score {
                    max_score = *s;
                }
            }
        }
    }
    let has_train_scores = min_score.is_finite() && max_score.is_finite();
    let span = if has_train_scores {
        max_score - min_score
    } else {
        0.0
    };

    let mut next_w = [MT_UNSET; 15];
    let best_slot = mt_slot(decision.chosen_tag);
    let best_is_train = matches!(best_slot, Some(s) if s < active_limit);
    let best_is_non_train = matches!(best_slot, Some(10..=14));

    if has_train_scores {
        for slot in next_w.iter_mut().take(active_limit) {
            *slot = 0;
        }
        let (lo, hi, mid): (f64, f64, i32) = if best_is_non_train {
            if unified_10slot {
                (10.0, 400.0, 200)
            } else {
                (10.0, 300.0, 150)
            }
        } else if unified_10slot {
            (100.0, 2000.0, 1000)
        } else {
            (100.0, 700.0, 400)
        };
        let lo_i = lo as i32;
        let hi_i = hi as i32;
        for (tag, score) in decision.actions.iter() {
            if let Some(slot) = mt_slot(*tag) {
                if slot < active_limit {
                    let w = if score.is_finite() && span > 1e-6 {
                        (lo + (hi - lo) * ((*score - min_score) / span)).round() as i32
                    } else {
                        mid
                    };
                    next_w[slot] = w.clamp(lo_i, hi_i);
                }
            }
        }
    }

    // 主动抑制未选中的非训练槽（150106..150110），彻底挡住原版 +1200/+600/+90 条件加分顶权
    if best_slot.is_some() {
        for slot in next_w.iter_mut().skip(10) {
            *slot = MT_SUPPRESS_WEIGHT;
        }
    }

    if let Some(b) = best_slot {
        if best_is_train || best_is_non_train {
            next_w[b] = if !unified_10slot && best_is_train {
                170
            } else {
                MT_BEST_WEIGHT
            };
        }
    }

    for i in 0..MT_W.len() {
        MT_W[i].store(next_w[i], Release);
    }

    MT_TURN.store(decision.turn, Release);
    if eff_epoch > 0 {
        MT_EPOCH_ID.store(eff_epoch, Release);
    }
    MT_STATE_HASH.store(eff_hash, Release);
    MT_CHOSEN_TAG.store(decision.chosen_tag, Release);
    MT_STATE.store(1, Release);
    mt_set_err(String::new());
}

/// 保证当前回合与 state_hash 已出分（供 GetBaseWeight 与 IsUsableTraining 共用）
unsafe fn ensure_turn_ready() -> Option<(i32, i32)> {
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};

    MT_LAST_HIT.store(wb_now_ms(), Relaxed);

    let (cur_turn, cur_epoch, cur_hash) = mt_peek_turn_state_fast();
    if cur_turn >= 0 {
        MT_PEEKED_TURN.store(cur_turn, Release);
        MT_WANTED_TURN.store(cur_turn, Release);
        WB_LAST_TURN.store(cur_turn, Release);
        if cur_epoch > 0 {
            MT_PEEKED_EPOCH.store(cur_epoch, Release);
            MT_WANTED_EPOCH.store(cur_epoch, Release);
            WB_LAST_EPOCH.store(cur_epoch, Release);
        }
        if cur_hash != 0 {
            MT_PEEKED_HASH.store(cur_hash, Release);
        }
        let mut turn_ok = MT_STATE.load(Acquire) == 1
            && MT_TURN.load(Acquire) == cur_turn
            && (cur_epoch <= 0 || MT_EPOCH_ID.load(Acquire) == cur_epoch)
            && (cur_hash == 0 || MT_STATE_HASH.load(Acquire) == cur_hash);

        if !turn_ok {
            mt_notify_wake();

            let already_attempted = MT_ATTEMPTED_TURN.load(Acquire) == cur_turn
                && (cur_hash == 0 || MT_ATTEMPTED_HASH.load(Acquire) == cur_hash)
                && wb_now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Acquire)) < 1200;
            if MT_WORKER_ON.load(Acquire) && !already_attempted {
                MT_SYNC_WAITS.fetch_add(1, Relaxed);
                let raw_budget = matsuri_bridge::wait_budget_ms();
                let budget_ms = if matsuri_bridge::ready() {
                    raw_budget
                } else {
                    raw_budget.max(15_000)
                };
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(budget_ms);
                let (mu, cv) = mt_done_pair();
                if let Ok(mut guard) = mu.lock() {
                    loop {
                        if MT_TURN.load(Acquire) == cur_turn
                            && MT_STATE.load(Acquire) == 1
                            && (cur_epoch <= 0 || MT_EPOCH_ID.load(Acquire) == cur_epoch)
                            && (cur_hash == 0 || MT_STATE_HASH.load(Acquire) == cur_hash)
                        {
                            turn_ok = true;
                            break;
                        }
                        if MT_ATTEMPTED_TURN.load(Acquire) == cur_turn
                            && (cur_hash == 0 || MT_ATTEMPTED_HASH.load(Acquire) == cur_hash)
                            && wb_now_ms().saturating_sub(MT_ATTEMPTED_AT.load(Acquire)) < 1200
                        {
                            break;
                        }
                        let now_inst = std::time::Instant::now();
                        if now_inst >= deadline {
                            break;
                        }
                        let (g2, _) = cv
                            .wait_timeout(guard, deadline - now_inst)
                            .unwrap_or_else(|e| e.into_inner());
                        guard = g2;
                    }
                }
                if turn_ok {
                    MT_SYNC_HITS.fetch_add(1, Relaxed);
                }
            }

            if !turn_ok {
                MT_STALE_SKIPS.fetch_add(1, Relaxed);
                return None;
            }
        }
        Some((cur_turn, MT_CHOSEN_TAG.load(Acquire)))
    } else if MT_STATE.load(Acquire) == 1 {
        Some((MT_TURN.load(Acquire), MT_CHOSEN_TAG.load(Acquire)))
    } else {
        None
    }
}

unsafe fn mt_weight_for_arg(arg: i32) -> Option<i32> {
    if !matsuri_bridge::is_enabled() {
        return None;
    }
    let tag = matsuri_bridge::omakase_arg_to_tag(arg)?;
    let slot = mt_slot(tag)?;
    ensure_turn_ready()?;

    let w = MT_W[slot].load(std::sync::atomic::Ordering::Acquire);
    if w == MT_UNSET {
        None
    } else {
        Some(w)
    }
}

/// ★ ci_patch20 Hook A: GetFilterDataList(this) -> List<T>
/// AI 接管且非 observe_only 时清空原版软过滤 List（保留游戏硬件合法性 IsEnable）
extern "C" fn get_filter_data_list_hook(this: *mut c_void) -> *mut c_void {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let trampoline = interceptor_get_trampoline(get_filter_data_list_hook as usize);
        if trampoline == 0 {
            return std::ptr::null_mut();
        }
        type FnType = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let original: FnType = std::mem::transmute(trampoline);
        let list = original(this);

        let hit = FILTER_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if !is_valid_user_ptr(list) {
            return list;
        }
        let klass = std::ptr::read_unaligned::<*mut c_void>(list as *const *mut c_void);
        if !is_valid_user_ptr(klass) {
            return list;
        }
        let cls_name = get_class_name_from_pointer(klass);
        let is_list = cls_name.starts_with("List");
        let cnt = if is_list {
            read_int_at(list, 0x18)
        } else {
            -1
        };
        if hit <= 5 {
            ura_log(
                3,
                &format!(
                    "get_filter_data_list #{hit}: class={cls_name} ptr=0x{:x} count={cnt}",
                    list as usize
                ),
            );
        }

        if matsuri_bridge::is_enabled()
            && !matsuri_bridge::is_observe_only()
            && is_list
            && (1..=256).contains(&cnt)
        {
            let size_ptr = (list as usize + 0x18) as *mut i32;
            std::ptr::write(size_ptr, 0);
            FILTER_CLEARED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        list
    }))
    .unwrap_or(std::ptr::null_mut())
}

fn mt_training_cmd_to_axis(cmd_id: i32) -> Option<usize> {
    match cmd_id {
        101 | 601 | 1101 | 2101 | 5101 | 150101 | 150120 => Some(0),
        105 | 602 | 1102 | 2102 | 5102 | 150102 | 150121 => Some(1),
        102 | 603 | 1103 | 2103 | 5103 | 150103 | 150122 => Some(2),
        103 | 604 | 1104 | 2104 | 5104 | 150104 | 150123 => Some(3),
        106 | 605 | 1105 | 2105 | 5105 | 150105 | 150124 => Some(4),
        _ => None,
    }
}

fn mt_tag_to_train_axis(tag: i32) -> Option<usize> {
    if (matsuri_bridge::TAG_TRAIN_BASE..matsuri_bridge::TAG_TRAIN_BASE + 5).contains(&tag) {
        Some((tag - matsuri_bridge::TAG_TRAIN_BASE) as usize)
    } else if (matsuri_bridge::TAG_ACTTRAIN_BASE..matsuri_bridge::TAG_ACTTRAIN_BASE + 5)
        .contains(&tag)
    {
        Some((tag - matsuri_bridge::TAG_ACTTRAIN_BASE) as usize)
    } else {
        None
    }
}

/// ★ ci_patch20 Hook B: AutoPlayActionInfoFilter.IsUsableTraining(this, record) -> bool
/// 仅当失败率 1..=99 且命中 AI 当前选中训练轴时，临时将 TrainingFailureRate 置 0 放行
extern "C" fn is_usable_training_hook(this: *mut c_void, record: *mut c_void) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let trampoline = interceptor_get_trampoline(is_usable_training_hook as usize);
        if trampoline == 0 {
            return false;
        }
        type FnType = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
        let original: FnType = std::mem::transmute(trampoline);
        let orig = original(this, record);
        if orig {
            return true;
        }
        if !matsuri_bridge::is_enabled()
            || matsuri_bridge::is_observe_only()
            || !is_valid_user_ptr(record)
        {
            return false;
        }

        let off = mt_offsets();
        if !off.autoplay_train_cmd_id_dyn || !off.autoplay_train_fail_rate_dyn {
            return false;
        }
        let cmd_id = read_int_at(record, off.autoplay_train_cmd_id);
        let raw_fail = read_int_at(record, off.autoplay_train_fail_rate);
        let rej = USABLE_TRAIN_REJECTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if rej <= 10 {
            ura_log(
                3,
                &format!("is_usable_training REJECT #{rej}: cmd={cmd_id} raw_fail={raw_fail}"),
            );
        }

        let fail_is_nonzero_prob = (1..=99).contains(&raw_fail) || {
            let f = f32::from_bits(raw_fail as u32);
            f.is_finite() && f > 0.0 && f < 100.0
        };
        if !fail_is_nonzero_prob {
            return false;
        }
        let Some(cmd_axis) = mt_training_cmd_to_axis(cmd_id) else {
            return false;
        };
        let Some((turn, chosen_tag)) = ensure_turn_ready() else {
            return false;
        };
        if mt_tag_to_train_axis(chosen_tag) != Some(cmd_axis) {
            return false;
        }

        let fail_ptr = (record as usize + off.autoplay_train_fail_rate as usize) as *mut i32;
        std::ptr::write(fail_ptr, 0);
        let allowed = original(this, record);
        std::ptr::write(fail_ptr, raw_fail);

        if allowed {
            let hits = USABLE_TRAIN_ALLOWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            ura_log(
                3,
                &format!(
                    "is_usable_training ALLOW #{hits}: T{turn} cmd={cmd_id} fail={raw_fail} (tag={chosen_tag})"
                ),
            );
            return true;
        }
        false
    }))
    .unwrap_or(false)
}

fn mt_json() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    let names = [
        "速", "耐", "力", "根", "智", "稽1", "稽2", "稽3", "稽4", "稽5", "休", "友", "外", "保",
        "赛",
    ];
    let mut parts: Vec<String> = Vec::new();
    for i in 0..MT_W.len() {
        let w = MT_W[i].load(Relaxed);
        if w == MT_UNSET {
            parts.push(format!(r#"{{"slot":"{}","w":null}}"#, names[i]));
        } else {
            parts.push(format!(r#"{{"slot":"{}","w":{}}}"#, names[i], w));
        }
    }
    let err = MT_ERR
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
        .replace('"', "'");
    let cur_turn = MT_PEEKED_TURN.load(Relaxed);
    let cur_epoch = MT_PEEKED_EPOCH.load(Relaxed);
    format!(
        r#"{{"ok":true,"enabled":{},"observe_only":{},"state":{},"ready":{},"festa_live":{},"turn":{},"cur_turn":{},"epoch":{},"cur_epoch":{},"state_hash":"0x{:x}","cur_hash":"0x{:x}","attempted_turn":{},"chosen_tag":{},"hits":{},"sync_waits":{},"sync_hits":{},"stale_skips":{},"stale_recomputes":{},"last_ms":{},"weights":[{}],"last_error":"{}"}}"#,
        matsuri_bridge::is_enabled(),
        matsuri_bridge::is_observe_only(),
        MT_STATE.load(Relaxed),
        matsuri_bridge::ready(),
        MT_FESTA_LIVE.load(Relaxed),
        MT_TURN.load(Relaxed),
        cur_turn,
        MT_EPOCH_ID.load(Relaxed),
        cur_epoch,
        MT_STATE_HASH.load(Relaxed),
        MT_PEEKED_HASH.load(Relaxed),
        MT_ATTEMPTED_TURN.load(Relaxed),
        MT_CHOSEN_TAG.load(Relaxed),
        MT_HITS.load(Relaxed),
        MT_SYNC_WAITS.load(Relaxed),
        MT_SYNC_HITS.load(Relaxed),
        MT_STALE_SKIPS.load(Relaxed),
        MT_STALE_RECOMPUTES.load(Relaxed),
        MT_LAST_MS.load(Relaxed),
        parts.join(","),
        err
    )
}'''

# 8) 教诲附着 / 転成 / 事件选项：补齐 observe_only 遵守 + 400015024 吾妻固定 + isAfterTraining + search_backed 日志
ADVICE_ATTACH_OLD = r'''    // 1) 独立 catch_unwind 包裹 AI 覆写：无论成功、跳过还是异常，末尾都必调 original(proxy) 提交
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        if !matsuri_bridge::is_enabled() || !is_valid_user_ptr(proxy) || !matsuri_bridge::ready() {
            return;
        }'''

ADVICE_ATTACH_NEW = r'''    // 1) 独立 catch_unwind 包裹 AI 覆写：无论成功、跳过还是异常，末尾都必调 original(proxy) 提交
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        if !matsuri_bridge::is_enabled()
            || matsuri_bridge::is_observe_only()
            || !is_valid_user_ptr(proxy)
            || !matsuri_bridge::ready()
        {
            return;
        }'''

ADVICE_CALL_OLD = r'''                    let frame = build_matsuri_frame_ex("special", 51, Some(snapped), None, None);
                    Some((controller, vm, owned, frame, cur_epoch, snapped))
                })();
                sigsegv_disarm();
                res
            }
        };

        let Some((controller, vm, owned, frame, cur_epoch, snapped)) = read_res else {
            return;
        };
        if frame.is_empty() || frame.contains("\"error\"") {
            return;
        }

        // 3) 调 matsuri 算 5 槽最优教诲排列（<3ms）
        let want_ids = match matsuri_bridge::decide_advice(&frame) {
            Ok(ids) => ids,
            Err(e) => {
                ura_log(3, &format!("festa_attach_advice: T{snapped} fallback native ({e})"));
                return;
            }
        };'''

ADVICE_CALL_NEW = r'''                    let frame = build_matsuri_frame_ex("special", 51, Some(snapped), None, None, false);
                    Some((controller, vm, owned, frame, cur_epoch, snapped))
                })();
                sigsegv_disarm();
                res
            }
        };

        let Some((controller, vm, owned, frame, cur_epoch, snapped)) = read_res else {
            return;
        };
        if frame.is_empty() || frame.contains("\"error\"") {
            return;
        }

        // 3) 调 matsuri 算 5 槽最优教诲排列
        let (want_ids, _advice_search_backed) = match matsuri_bridge::decide_advice(&frame) {
            Ok(v) => v,
            Err(e) => {
                ura_log(3, &format!("festa_attach_advice: T{snapped} fallback native ({e})"));
                return;
            }
        };'''

FUSION_CHECK_OLD = r'''        if !matsuri_bridge::is_enabled() || !is_valid_user_ptr(proxy) {
            return;
        }'''

FUSION_CHECK_NEW = r'''        if !matsuri_bridge::is_enabled()
            || matsuri_bridge::is_observe_only()
            || !is_valid_user_ptr(proxy)
        {
            return;
        }'''

EVENT_CHOICE_OLD = r'''        let mut final_idx = index;
        if matsuri_bridge::is_enabled() && is_valid_user_ptr(proxy) && matsuri_bridge::ready() {
            let story_id = {
                let _lock = EVENT_STATE_MUTEX.lock();
                EVENT_STORY_ID
            };
            let choice_num = {
                let get_num_addr = PROXY_GET_CHOICE_NUM_ADDR.load(std::sync::atomic::Ordering::Acquire);
                if get_num_addr != 0 {
                    type FnGetNum = unsafe extern "C" fn(*mut c_void) -> i32;
                    let f: FnGetNum = std::mem::transmute(get_num_addr);
                    f(proxy)
                } else {
                    0
                }
            };
            if story_id > 0 && choice_num > 1 {
                let ev_frame: Option<(String, bool)> = {
                    let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
                    let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
                    if jmp != 0 {
                        sigsegv_disarm();
                        None
                    } else {
                        sigsegv_arm();
                        let story_json = build_live_story_json(story_id, choice_num);
                        let has_live_story = story_json.is_some();
                        let fr = build_matsuri_frame_ex(
                            "event",
                            1,
                            None,
                            Some(story_id),
                            story_json.as_deref(),
                        );
                        sigsegv_disarm();
                        Some((fr, has_live_story))
                    }
                };
                if let Some((fr, has_live_story)) = ev_frame {
                    if !fr.is_empty() && !fr.contains("\"error\"") {
                        if let Ok(Some(chosen)) = matsuri_bridge::decide_event(&fr) {
                            let c = chosen as i32;
                            if c >= 0 && c < choice_num {
                                final_idx = c;
                                let hits = EVENT_OVERRIDE_HITS
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                    + 1;
                                ura_log(
                                    3,
                                    &format!(
                                        "★ story_try_choice OVERRIDE #{hits}: sid={story_id} live_reward={has_live_story} orig={index} -> ai={final_idx} (n={choice_num})"
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }'''

EVENT_CHOICE_NEW = r'''        let mut final_idx = index;
        if matsuri_bridge::is_enabled()
            && !matsuri_bridge::is_observe_only()
            && is_valid_user_ptr(proxy)
        {
            let story_id = {
                let _lock = EVENT_STATE_MUTEX.lock();
                EVENT_STORY_ID
            };
            let choice_num = {
                let get_num_addr = PROXY_GET_CHOICE_NUM_ADDR.load(std::sync::atomic::Ordering::Acquire);
                if get_num_addr != 0 {
                    type FnGetNum = unsafe extern "C" fn(*mut c_void) -> i32;
                    let f: FnGetNum = std::mem::transmute(get_num_addr);
                    f(proxy)
                } else {
                    0
                }
            };
            if story_id > 0 && choice_num > 1 {
                // 骏大祭第3年10月6选1金技能事件（本番前のひと時）：固定选最下（吾妻）
                if story_id == 400015024 {
                    final_idx = choice_num - 1;
                    let cur_turn = {
                        let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
                        let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
                        if jmp != 0 {
                            sigsegv_disarm();
                            -1
                        } else {
                            sigsegv_arm();
                            let (t, _) = mt_peek_turn_fast();
                            sigsegv_disarm();
                            t
                        }
                    };
                    matsuri_bridge::record_event_override(
                        cur_turn,
                        story_id,
                        final_idx as usize,
                        "fixed:azuma",
                    );
                    let hits = EVENT_OVERRIDE_HITS
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        + 1;
                    ura_log(
                        3,
                        &format!(
                            "story_try_choice FIXED #{hits}: sid={story_id} orig={index} -> azuma={final_idx} (n={choice_num})"
                        ),
                    );
                } else if matsuri_bridge::ready() {
                    let ev_frame: Option<(String, bool, bool, i32)> = {
                        let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
                        let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
                        if jmp != 0 {
                            sigsegv_disarm();
                            None
                        } else {
                            sigsegv_arm();
                            let (cur_turn, cur_epoch) = mt_peek_turn_fast();
                            let wb_turn = WB_LAST_TURN.load(std::sync::atomic::Ordering::Acquire);
                            let wb_epoch = WB_LAST_EPOCH.load(std::sync::atomic::Ordering::Acquire);
                            let is_after_training = story_id == 400015106
                                || (cur_turn >= 0
                                    && wb_turn == cur_turn
                                    && (cur_epoch <= 0 || wb_epoch == cur_epoch))
                                || mt_has_raced_on_turn(cur_turn);
                            let story_json = build_live_story_json(story_id, choice_num);
                            let has_live_story = story_json.is_some();
                            let fr = build_matsuri_frame_ex(
                                "event",
                                1,
                                None,
                                Some(story_id),
                                story_json.as_deref(),
                                is_after_training,
                            );
                            sigsegv_disarm();
                            Some((fr, has_live_story, is_after_training, cur_turn))
                        }
                    };
                    if let Some((fr, has_live_story, is_after_training, cur_turn)) = ev_frame {
                        if !fr.is_empty() && !fr.contains("\"error\"") {
                            let t0 = std::time::Instant::now();
                            if let Ok(Some((chosen, search_backed))) = matsuri_bridge::decide_event(&fr)
                            {
                                let ev_ms = t0.elapsed().as_millis();
                                let c = chosen as i32;
                                if c >= 0 && c < choice_num {
                                    final_idx = c;
                                    let hits = EVENT_OVERRIDE_HITS
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                        + 1;
                                    ura_log(
                                        3,
                                        &format!(
                                            "story_try_choice OVERRIDE #{hits}: T{cur_turn} sid={story_id} live={has_live_story} after={is_after_training} search={search_backed} orig={index} -> ai={final_idx} (n={choice_num}, {ev_ms}ms)"
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }'''

# 9) 在 install_weight_hook() 中一并安装 GetFilterDataList + IsUsableTraining（并预热 mt_offsets）
INSTALL_WEIGHT_OLD = r'''unsafe fn install_weight_hook() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    if WB_INSTALLED.load(Relaxed) {
        return "already".to_string();
    }
    if API.is_null() {
        return "api_null".to_string();
    }
    let image = get_image();
    if image.is_null() {
        return "image_null".to_string();
    }
    let class = find_class_by_short_name(image, "SingleModeAutoPlayWeightRepositoryBase");
    if class.is_null() {
        return "class_not_found".to_string();
    }
    let addr = find_method_entry(class, "GetBaseWeight", 1);
    if addr == 0 {
        return "method_not_found".to_string();
    }
    WB_ADDR.store(addr as u64, Relaxed);
    if interceptor_hook(addr, get_base_weight_hook as usize) {
        WB_INSTALLED.store(true, Relaxed);
        ura_log(
            3,
            &format!("weight hook: GetBaseWeight hooked at 0x{:x}", addr),
        );
        // 拉起后台计算线程（只拉一次）
        mt_start_worker();
        format!("hooked@0x{:x}", addr)
    } else {
        ura_log(1, "weight hook: interceptor_hook failed");
        "hook_failed".to_string()
    }
}'''

INSTALL_WEIGHT_NEW = r'''unsafe fn install_filter_and_usable_hooks(image: *const c_void, weight_repo_cls: *mut c_void) {
    use std::sync::atomic::Ordering::{Acquire, Release};
    let _ = mt_offsets();

    if !FILTER_INSTALLED.load(Acquire) && !weight_repo_cls.is_null() {
        let f_addr = find_method_entry_exact(weight_repo_cls, "GetFilterDataList", 0);
        if f_addr != 0 {
            if interceptor_hook(f_addr, get_filter_data_list_hook as usize) {
                FILTER_INSTALLED.store(true, Release);
                set_hook_status("omakase.get_filter_data_list", &format!("hooked@0x{f_addr:x}"));
                ura_log(3, &format!("hooked GetFilterDataList @ 0x{f_addr:x}"));
            } else {
                set_hook_status("omakase.get_filter_data_list", "failed:interceptor_hook");
            }
        } else {
            set_hook_status("omakase.get_filter_data_list", "failed:method_not_found");
        }
    }

    if !USABLE_TRAIN_INSTALLED.load(Acquire) {
        let mut filter_cls = find_class(
            image,
            to_cstr("Gallop.SingleModeAutoPlay").as_ptr(),
            to_cstr("AutoPlayActionInfoFilter").as_ptr(),
        );
        if filter_cls.is_null() {
            filter_cls = find_class_exact_in_image(image, "AutoPlayActionInfoFilter");
        }
        if !filter_cls.is_null() {
            let u_addr = find_method_entry_exact(filter_cls, "IsUsableTraining", 1);
            if u_addr != 0 {
                if interceptor_hook(u_addr, is_usable_training_hook as usize) {
                    USABLE_TRAIN_INSTALLED.store(true, Release);
                    set_hook_status("omakase.is_usable_training", &format!("hooked@0x{u_addr:x}"));
                    ura_log(3, &format!("hooked IsUsableTraining @ 0x{u_addr:x}"));
                } else {
                    set_hook_status("omakase.is_usable_training", "failed:interceptor_hook");
                }
            } else {
                set_hook_status("omakase.is_usable_training", "failed:method_not_found");
            }
        } else {
            set_hook_status("omakase.is_usable_training", "failed:class_not_found");
        }
    }
}

unsafe fn find_classes_json(query: &str) -> String {
    if API.is_null() {
        return r#"{"ok":false,"error":"api_null"}"#.to_string();
    }
    let image = get_image();
    if image.is_null() {
        return r#"{"ok":false,"error":"image_null"}"#.to_string();
    }
    let get_count_fn = resolve_il2cpp_symbol("il2cpp_image_get_class_count");
    let get_class_fn = resolve_il2cpp_symbol("il2cpp_image_get_class");
    let get_name_fn = resolve_il2cpp_symbol("il2cpp_class_get_name");
    let get_ns_fn = resolve_il2cpp_symbol("il2cpp_class_get_namespace");
    if get_count_fn.is_null() || get_class_fn.is_null() || get_name_fn.is_null() {
        return r#"{"ok":false,"error":"missing_il2cpp_symbols"}"#.to_string();
    }
    let get_count: FnImageGetClassCount = std::mem::transmute(get_count_fn);
    let get_class: FnImageGetClass = std::mem::transmute(get_class_fn);
    let get_name: unsafe extern "C" fn(*const c_void) -> *const c_char =
        std::mem::transmute(get_name_fn);
    let get_ns: Option<unsafe extern "C" fn(*const c_void) -> *const c_char> = if get_ns_fn.is_null()
    {
        None
    } else {
        Some(std::mem::transmute(get_ns_fn))
    };

    let q_low = query.to_ascii_lowercase();
    let count = get_count(image);
    let mut matches: Vec<String> = Vec::new();
    for i in 0..count {
        let cls = get_class(image, i);
        if cls.is_null() {
            continue;
        }
        let np = get_name(cls);
        if np.is_null() {
            continue;
        }
        let name = CStr::from_ptr(np).to_string_lossy();
        if q_low.is_empty() || name.to_ascii_lowercase().contains(&q_low) {
            let ns = get_ns
                .and_then(|f| {
                    let p = f(cls);
                    if p.is_null() {
                        None
                    } else {
                        Some(CStr::from_ptr(p).to_string_lossy().into_owned())
                    }
                })
                .unwrap_or_default();
            matches.push(format!(
                r#"{{"ns":"{}","name":"{}"}}"#,
                json_escape(&ns),
                json_escape(&name)
            ));
            if matches.len() >= 120 {
                break;
            }
        }
    }
    format!(
        r#"{{"ok":true,"query":"{}","count":{},"classes":[{}]}}"#,
        json_escape(query),
        matches.len(),
        matches.join(",")
    )
}

unsafe fn install_weight_hook() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    if API.is_null() {
        return "api_null".to_string();
    }
    let image = get_image();
    if image.is_null() {
        return "image_null".to_string();
    }
    let class = find_class_by_short_name(image, "SingleModeAutoPlayWeightRepositoryBase");
    if class.is_null() {
        install_filter_and_usable_hooks(image, std::ptr::null_mut());
        return "class_not_found".to_string();
    }
    install_filter_and_usable_hooks(image, class);
    if WB_INSTALLED.load(Relaxed) {
        return "already".to_string();
    }
    let addr = find_method_entry(class, "GetBaseWeight", 1);
    if addr == 0 {
        return "method_not_found".to_string();
    }
    WB_ADDR.store(addr as u64, Relaxed);
    if interceptor_hook(addr, get_base_weight_hook as usize) {
        WB_INSTALLED.store(true, Relaxed);
        set_hook_status("omakase.get_base_weight", &format!("hooked@0x{addr:x}"));
        ura_log(
            3,
            &format!("weight hook: GetBaseWeight hooked at 0x{:x}", addr),
        );
        // 拉起后台计算线程（只拉一次）
        mt_start_worker();
        format!("hooked@0x{:x}", addr)
    } else {
        set_hook_status("omakase.get_base_weight", "failed:interceptor_hook");
        ura_log(1, "weight hook: interceptor_hook failed");
        "hook_failed".to_string()
    }
}'''

# 10) ENDPOINTS + BOOT_SAFE_EXACT + HTTP 路由扩充
ENDPOINTS_OLD = r'''    "/api/ai/matsuri",
    "/api/ai/deck",
    "/api/ai/deckraw",'''

ENDPOINTS_NEW = r'''    "/api/ai/matsuri",
    "/api/ai/deck",
    "/api/ai/deckraw",
    "/api/ai/offsets",
    "/api/ai/toggle",
    "/api/ai/observe",
    "/debug/findclass",'''

BOOT_SAFE_OLD = r'''            "/health",
            "/status",'''

BOOT_SAFE_NEW = r'''            "/health",
            "/status",
            "/api/ai/status",
            "/api/ai/toggle",
            "/api/ai/observe",'''

ROUTES_OLD = r'''    } else if path == "/api/ai/hooks" {
        let hooks = selector_hooks_json();
        let install = unsafe { install_selector_hooks() };
        format!(r#"{{"ok":true,"install":"{}","selector":{}}}"#, install, hooks)'''

ROUTES_NEW = r'''    } else if path == "/api/ai/hooks" {
        let hooks = selector_hooks_json();
        let install = unsafe { install_selector_hooks() };
        format!(
            r#"{{"ok":true,"install":"{}","selector":{},"override_hits":{{"weight":{},"filter":{},"usable_train":{},"advice":{},"fusion":{},"event":{}}}}}"#,
            install,
            hooks,
            MT_HITS.load(Ordering::Relaxed),
            FILTER_CLEARED.load(Ordering::Relaxed),
            USABLE_TRAIN_ALLOWS.load(Ordering::Relaxed),
            ADVICE_OVERRIDE_HITS.load(Ordering::Relaxed),
            FUSION_OVERRIDE_HITS.load(Ordering::Relaxed),
            EVENT_OVERRIDE_HITS.load(Ordering::Relaxed),
        )'''

ROUTES_TAIL_OLD = r'''    } else if path == "/api/ai/decide" {
        #[cfg(feature = "matsuri")]
        {
            let frame = unsafe { build_matsuri_frame() };
            if frame.contains("\"error\"") {
                frame
            } else {
                let t0 = std::time::Instant::now();
                match matsuri_bridge::decide(&frame) {
                    Ok(d) => {
                        let scores = d
                            .scores
                            .iter()
                            .map(|(i, v)| format!(r#"{{"i":{},"v":{:.3}}}"#, i, v))
                            .collect::<Vec<_>>()
                            .join(",");
                        format!(
                            r#"{{"ok":true,"turn":{},"epoch":{},"kind":"{}","chosen":{},"desc":"{}","note":"{}","candidates":{},"search_backed":{},"scores":[{}],"elapsed_ms":{},"native":{}}}"#,
                            d.turn,
                            d.epoch,
                            d.kind,
                            d.chosen,
                            d.action_desc.replace('"', "'"),
                            d.note.replace('"', "'"),
                            d.candidate_n,
                            d.search_backed,
                            scores,
                            t0.elapsed().as_millis(),
                            selector_hooks_json()
                        )
                    }
                    Err(e) => format!(r#"{{"ok":false,"error":"{}"}}"#, e.replace('"', "'")),
                }
            }
        }
        #[cfg(not(feature = "matsuri"))]
        {
            r#"{"ok":false,"error":"matsuri_feature_off"}"#.to_string()
        }'''

ROUTES_TAIL_NEW = r'''    } else if path == "/api/ai/offsets" {
        mt_offsets_json()
    } else if path == "/api/ai/toggle" {
        #[cfg(feature = "matsuri")]
        {
            let next = match safe_query(req, "enabled").as_deref() {
                Some("1") | Some("true") | Some("on") => true,
                Some("0") | Some("false") | Some("off") => false,
                _ => !matsuri_bridge::is_enabled(),
            };
            matsuri_bridge::set_enabled_live(next);
            unsafe { ura_log(3, &format!("HTTP toggle: enabled={next}")); }
            format!(r#"{{"ok":true,"enabled":{next}}}"#)
        }
        #[cfg(not(feature = "matsuri"))]
        {
            r#"{"ok":false,"error":"matsuri_feature_off"}"#.to_string()
        }
    } else if path == "/api/ai/observe" {
        #[cfg(feature = "matsuri")]
        {
            let next = match safe_query(req, "on").as_deref() {
                Some("1") | Some("true") | Some("on") => true,
                Some("0") | Some("false") | Some("off") => false,
                _ => !matsuri_bridge::is_observe_only(),
            };
            matsuri_bridge::set_observe_only_live(next);
            unsafe { ura_log(3, &format!("HTTP observe_only={next}")); }
            format!(r#"{{"ok":true,"observe_only":{next}}}"#)
        }
        #[cfg(not(feature = "matsuri"))]
        {
            r#"{"ok":false,"error":"matsuri_feature_off"}"#.to_string()
        }
    } else if path == "/debug/findclass" {
        let q = safe_query(req, "q")
            .or_else(|| safe_query(req, "name"))
            .unwrap_or_else(|| "AutoPlay".to_string());
        unsafe { find_classes_json(&q) }
    } else if path == "/api/ai/decide" {
        #[cfg(feature = "matsuri")]
        {
            let frame = unsafe { build_matsuri_frame() };
            if frame.contains("\"error\"") {
                frame
            } else {
                let t0 = std::time::Instant::now();
                match matsuri_bridge::decide(&frame) {
                    Ok(d) => {
                        let scores = d
                            .scores
                            .iter()
                            .map(|(i, v)| format!(r#"{{"i":{},"v":{:.3}}}"#, i, v))
                            .collect::<Vec<_>>()
                            .join(",");
                        let acts = d
                            .actions
                            .iter()
                            .map(|(t, s)| {
                                if s.is_nan() {
                                    format!(r#"{{"tag":{t},"score":null}}"#)
                                } else {
                                    format!(r#"{{"tag":{t},"score":{s:.2}}}"#)
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(",");
                        let opt_num = |v: Option<f64>| match v {
                            Some(x) if x.is_finite() => format!("{x:.2}"),
                            _ => "null".to_string(),
                        };
                        format!(
                            r#"{{"ok":true,"turn":{},"epoch":{},"kind":"{}","chosen":{},"chosen_tag":{},"desc":"{}","note":"{}","candidates":{},"search_backed":{},"expected_score":{},"display_score":{},"expected_rank":"{}","expected_stdev":{},"turn_luck":{},"total_luck":{},"scores":[{}],"actions":[{}],"elapsed_ms":{},"native":{}}}"#,
                            d.turn,
                            d.epoch,
                            d.kind,
                            d.chosen,
                            d.chosen_tag,
                            json_escape(&d.action_desc),
                            json_escape(&d.note),
                            d.candidate_n,
                            d.search_backed,
                            opt_num(d.expected_score),
                            opt_num(d.display_score),
                            json_escape(&d.expected_rank),
                            opt_num(d.expected_stdev),
                            opt_num(d.turn_luck),
                            opt_num(d.total_luck),
                            scores,
                            acts,
                            t0.elapsed().as_millis(),
                            selector_hooks_json()
                        )
                    }
                    Err(e) => format!(r#"{{"ok":false,"error":"{}"}}"#, e.replace('"', "'")),
                }
            }
        }
        #[cfg(not(feature = "matsuri"))]
        {
            r#"{"ok":false,"error":"matsuri_feature_off"}"#.to_string()
        }'''


def _fail(msg: str) -> int:
    print(f"::error::ci_patch20: {msg}")
    return 1


def _replace_once(s: str, old: str, new: str, label: str) -> str:
    n = s.count(old)
    if n != 1:
        raise RuntimeError(f"anchor '{label}' count={n}")
    return s.replace(old, new, 1)


def main() -> int:
    s = open(PATH, encoding="utf-8").read()
    before = len(s)
    try:
        s = _replace_once(s, HELPERS_OLD, HELPERS_NEW, "helpers_and_frame_sig")
        s = _replace_once(s, FRAME_STATS_OLD, FRAME_STATS_NEW, "frame_stats_unhalve_hints")
        s = _replace_once(s, FRAME_TAIL_OLD, FRAME_TAIL_NEW, "frame_tail_blue_after")
        s = _replace_once(s, WB_HOOK_OLD, WB_HOOK_NEW, "wb_hook_observe_only")
        s = _replace_once(s, DECK_JSON_OLD, DECK_JSON_NEW, "deck_json_blue_sparks")
        s = _replace_once(s, MT_W_OLD, MT_W_NEW, "mt_w_unset_sentinel")
        s = _replace_once(s, WORKER_HOOKS_OLD, WORKER_HOOKS_NEW, "worker_state_hash_and_filters")
        s = _replace_once(s, ADVICE_ATTACH_OLD, ADVICE_ATTACH_NEW, "advice_attach_observe_only")
        s = _replace_once(s, ADVICE_CALL_OLD, ADVICE_CALL_NEW, "advice_call_tuple")
        s = _replace_once(s, FUSION_CHECK_OLD, FUSION_CHECK_NEW, "fusion_observe_only")
        s = _replace_once(s, EVENT_CHOICE_OLD, EVENT_CHOICE_NEW, "event_choice_azuma_after_train")
        s = _replace_once(s, INSTALL_WEIGHT_OLD, INSTALL_WEIGHT_NEW, "install_weight_filter_usable")
        s = _replace_once(s, ENDPOINTS_OLD, ENDPOINTS_NEW, "endpoints_add")
        s = _replace_once(s, BOOT_SAFE_OLD, BOOT_SAFE_NEW, "boot_safe_add")
        s = _replace_once(s, ROUTES_OLD, ROUTES_NEW, "routes_hooks_hits")
        s = _replace_once(s, ROUTES_TAIL_OLD, ROUTES_TAIL_NEW, "routes_decide_and_toggles")
    except RuntimeError as e:
        return _fail(str(e))

    open(PATH, "w", encoding="utf-8").write(s)
    print(f"patched {PATH}: {before} -> {len(s)} bytes")
    for needle in (
        "fn mt_offsets",
        "fn infer_blue_sparks",
        "fn unhalve_over_1200",
        "fn mt_peek_turn_state_fast",
        "fn ensure_turn_ready",
        "fn get_filter_data_list_hook",
        "fn is_usable_training_hook",
        "MT_BEST_WEIGHT",
        "MT_SUPPRESS_WEIGHT",
        "400015024",
        "/api/ai/offsets",
        "/api/ai/toggle",
        "/api/ai/observe",
        "/debug/findclass",
    ):
        hits = sum(1 for line in s.splitlines() if needle in line)
        print(f"  {needle}: {hits} line(s)")
        if hits == 0:
            return _fail(f"{needle} 补丁后仍不存在")
    return 0


if __name__ == "__main__":
    sys.exit(main())
