#!/usr/bin/env python3
"""CI 侧补丁 21：对齐 PC 版 plugin4win（Run #8 后最新改造）——事件偏好技能优先 + 已学/满级 Hint 折扣 + /api/ai/eventskill。

移植清单（对应 plugin4win src/offsets.rs + src/il2cpp.rs + src/frame_builder.rs + src/hooks.rs + src/http_server.rs）：
1. MtOffsets 动态解析新增 10 个字段偏移（2.33.2 缺省值兜底）：
   - WorkDataManager.AutoPlayData (+584)
   - MasterDataManager.masterSkillData (+240) / SkillData.Rarity (+20) / SkillData.GroupId (+24)
   - WorkSingleModeAutoPlayData._currentPlanId (+16)
   - WorkAutoPlayPlanRecordBase._planId (+16) / _modifyPreferenceSkillIdList (+104)
   - WorkSingleModeCharaData._acquiredSkillList (+680)
   - SkillTips.GroupId (+16) / SkillTips.Rarity (+36)
2. 新增 Android 安全 IL2CPP 辅助读取：
   - mt_call_i32_arg_ret_ref / mt_unwrap_il2cpp_array_and_count / mt_array_elem_class_info
   - mt_field_is_obscured_int / mt_read_il2cpp_int_seq / mt_read_il2cpp_skill_id_seq
3. Omakase 偏好技能与马娘技能状态读取：
   - mt_lookup_skill_group_rarity（带进程级缓存）
   - mt_read_omakase_preference_skills / mt_read_chara_skill_state
   - mt_extract_live_event_choice_skills（解析 disp_id 6/7/58/31/32）
4. 事件 Hint 折扣修正：
   - decode_choice_branch_values 接入 CharaSkillState：已学会技能有效 Hint=0，未满 Lv5 的 Hint 截断至 (5 - cur_lv).min(gain)
5. StoryViewProxy.TryChoice 事件优先级重构：
   - 400015024 仍固定选吾妻（fixed_azuma）
   - 命中玩家 Omakase 偏好技能（未学且 tip_lv < 5）分 Tier2（tip_lv==0 新技能）与 Tier1（1..=4 升级）：
     * 唯一最高 Tier → 直接选（pref_tier2 / pref_tier1）
     * 并列最高 Tier → 原版命中沿用（pref_tie_native），否则交 AI 裁决（pref_tie_ai / pref_tie_first）
     * 无偏好命中 → 走 AI 事件决策（ai_no_pref / ai_no_match）
6. 新增诊断端点 `/api/ai/eventskill`（全程 READ_MUTEX + sigsetjmp + thread attach 保护，绝不崩游戏）。
"""

import sys

PATH = "src/lib.rs"


def _fail(msg: str) -> int:
    print(f"::error::ci_patch21: {msg}")
    return 1


def replace_exact(src: str, old: str, new: str, label: str) -> str:
    n = src.count(old)
    if n != 1:
        raise RuntimeError(f"{label}: anchor count={n} (expected 1)")
    return src.replace(old, new, 1)


# ---------------------------------------------------------------------------
# 1. MtOffsets 扩展
# ---------------------------------------------------------------------------
OLD_MTOFFSETS = r'''struct MtOffsets {
    autoplay_train_cmd_id: i32,
    autoplay_train_cmd_id_dyn: bool,
    autoplay_train_fail_rate: i32,
    autoplay_train_fail_rate_dyn: bool,
    skill_tips_level: i32,
    details: Vec<MtFieldEntry>,
}'''

NEW_MTOFFSETS = r'''struct MtOffsets {
    wdm_auto_play_data: i32,
    mdm_master_skill_data: i32,
    skill_data_rarity: i32,
    skill_data_group_id: i32,
    autoplay_current_plan_id: i32,
    plan_id: i32,
    plan_modify_pref_skills: i32,
    chara_acquired_skills: i32,
    autoplay_train_cmd_id: i32,
    autoplay_train_cmd_id_dyn: bool,
    autoplay_train_fail_rate: i32,
    autoplay_train_fail_rate_dyn: bool,
    skill_tips_group_id: i32,
    skill_tips_rarity: i32,
    skill_tips_level: i32,
    details: Vec<MtFieldEntry>,
}'''

OLD_MTOFFSETS_INIT = r'''        let c_tcmd = if img.is_null() {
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
        }'''

NEW_MTOFFSETS_INIT = r'''        let find_cls = |name: &str| -> *mut c_void {
            if img.is_null() {
                std::ptr::null_mut()
            } else {
                let c = find_class(img, to_cstr("Gallop").as_ptr(), to_cstr(name).as_ptr());
                if !c.is_null() {
                    c
                } else {
                    find_class_exact_in_image(img, name)
                }
            }
        };
        let c_wdm = find_cls("WorkDataManager");
        let c_chara = find_cls("WorkSingleModeCharaData");
        let c_ap_data = find_cls("WorkSingleModeAutoPlayData");
        let c_ap_plan = find_cls("WorkAutoPlayPlanRecordBase");
        let c_mdm = find_cls("MasterDataManager");
        let c_skill_data = find_cls("SkillData");
        let c_tcmd = find_cls("AutoPlayTrainingCommandRecord");
        let c_trec = find_cls("AutoPlayTrainingRecord");
        let c_tips = find_cls("SkillTips");

        let (wdm_auto_play_data, _) = mt_resolve_field(
            c_wdm,
            "WorkDataManager.AutoPlayData",
            &["AutoPlayData", "_autoPlayData"],
            584,
            &mut details,
        );
        let (mdm_master_skill_data, _) = mt_resolve_field(
            c_mdm,
            "MasterDataManager.masterSkillData",
            &["masterSkillData", "_masterSkillData"],
            240,
            &mut details,
        );
        let (skill_data_rarity, _) = mt_resolve_field(
            c_skill_data,
            "SkillData.Rarity",
            &["Rarity", "_rarity"],
            20,
            &mut details,
        );
        let (skill_data_group_id, _) = mt_resolve_field(
            c_skill_data,
            "SkillData.GroupId",
            &["GroupId", "_groupId"],
            24,
            &mut details,
        );
        let (autoplay_current_plan_id, _) = mt_resolve_field(
            c_ap_data,
            "AutoPlayData._currentPlanId",
            &["_currentPlanId", "CurrentPlanId"],
            16,
            &mut details,
        );
        let (plan_id, _) = mt_resolve_field(
            c_ap_plan,
            "AutoPlayPlanBase._planId",
            &["_planId", "PlanId"],
            16,
            &mut details,
        );
        let (plan_modify_pref_skills, _) = mt_resolve_field(
            c_ap_plan,
            "AutoPlayPlanBase._modifyPreferenceSkillIdList",
            &["_modifyPreferenceSkillIdList", "ModifyPreferenceSkillIdList"],
            104,
            &mut details,
        );
        let (chara_acquired_skills, _) = mt_resolve_field(
            c_chara,
            "CharaData._acquiredSkillList",
            &["_acquiredSkillList", "AcquiredSkillList"],
            680,
            &mut details,
        );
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
        let (skill_tips_group_id, _) = mt_resolve_field(
            c_tips,
            "SkillTips.GroupId",
            &["GroupId", "groupId", "_groupId"],
            16,
            &mut details,
        );
        let (skill_tips_rarity, _) = mt_resolve_field(
            c_tips,
            "SkillTips.Rarity",
            &["Rarity", "rarity", "_rarity"],
            36,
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
            wdm_auto_play_data,
            mdm_master_skill_data,
            skill_data_rarity,
            skill_data_group_id,
            autoplay_current_plan_id,
            plan_id,
            plan_modify_pref_skills,
            chara_acquired_skills,
            autoplay_train_cmd_id,
            autoplay_train_cmd_id_dyn,
            autoplay_train_fail_rate,
            autoplay_train_fail_rate_dyn,
            skill_tips_group_id,
            skill_tips_rarity,
            skill_tips_level,
            details,
        }'''


# ---------------------------------------------------------------------------
# 2. 事件技能状态 / Omakase 偏好技能 / Hint 折扣 / 诊断端点 helper 模块
# ---------------------------------------------------------------------------
OLD_DECODE_SIG = r'''unsafe fn decode_choice_branch_values(
    branch_obj: *const c_void,
    cur_stats: [i32; 5],
    is_ill: bool,
) -> Option<[i32; 10]> {'''

NEW_HELPERS_AND_DECODE_SIG = r'''// =========================================================================
// ci_patch21: Omakase 偏好技能事件优先 + 已学/满级 Hint 折扣 + /api/ai/eventskill
// =========================================================================

unsafe fn mt_call_i32_arg_ret_ref(
    class: *mut c_void,
    obj: *const c_void,
    method_name: &str,
    mut arg: i32,
) -> *mut c_void {
    if !is_valid_user_ptr(class) || !is_valid_user_ptr(obj) {
        return std::ptr::null_mut();
    }
    let get_method_ptr = resolve_il2cpp_symbol("il2cpp_class_get_method_from_name");
    let invoke_ptr = resolve_il2cpp_symbol("il2cpp_runtime_invoke");
    if get_method_ptr.is_null() || invoke_ptr.is_null() {
        return std::ptr::null_mut();
    }
    ensure_il2cpp_thread_attached();
    let get_method: FnClassGetMethodFromName = std::mem::transmute(get_method_ptr);
    let invoke: FnRuntimeInvoke = std::mem::transmute(invoke_ptr);
    let mi = get_method(class, to_cstr(method_name).as_ptr(), 1);
    if mi.is_null() {
        return std::ptr::null_mut();
    }
    let mut args = [&mut arg as *mut i32 as *mut c_void];
    let mut exc: *mut c_void = std::ptr::null_mut();
    let res = invoke(mi, obj as *mut c_void, args.as_mut_ptr(), &mut exc);
    if !exc.is_null() {
        return std::ptr::null_mut();
    }
    res
}

unsafe fn mt_unwrap_il2cpp_array_and_count(
    obj: *const c_void,
    max_n: usize,
) -> Option<(*const c_void, usize)> {
    if !is_valid_user_ptr(obj) {
        return None;
    }
    let mut cur = obj;
    for _ in 0..2 {
        let cname = get_object_class_name(cur);
        if cname.is_empty() {
            return None;
        }
        if cname.contains("ReadOnlyCollection") {
            let inner = read_ptr_at(cur, 0x10);
            if !is_valid_user_ptr(inner) {
                return None;
            }
            cur = inner;
            continue;
        }
        if cname.contains("List") {
            let items = read_ptr_at(cur, 0x10);
            let cnt = read_int_at(cur, 0x18);
            if cnt <= 0 || (cnt as usize) > max_n || !is_valid_user_ptr(items) {
                return None;
            }
            return Some((items, cnt as usize));
        }
        let n = seq_len(cur).min(max_n);
        if n == 0 {
            return None;
        }
        return Some((cur, n));
    }
    None
}

unsafe fn mt_array_elem_class_info(arr: *const c_void) -> (*mut c_void, String, bool, usize) {
    if !is_valid_user_ptr(arr) {
        return (std::ptr::null_mut(), String::new(), false, 0);
    }
    let arr_cls = std::ptr::read_unaligned::<*mut c_void>(arr as *const *mut c_void);
    if !is_valid_user_ptr(arr_cls) {
        return (std::ptr::null_mut(), String::new(), false, 0);
    }
    let get_elem_p = resolve_il2cpp_symbol("il2cpp_class_get_element_class");
    let is_vt_p = resolve_il2cpp_symbol("il2cpp_class_is_valuetype");
    let elem_sz_p = resolve_il2cpp_symbol("il2cpp_array_element_size");
    let elem_cls = if !get_elem_p.is_null() {
        let f: unsafe extern "C" fn(*const c_void) -> *mut c_void = std::mem::transmute(get_elem_p);
        f(arr_cls)
    } else {
        std::ptr::null_mut()
    };
    let elem_name = if is_valid_user_ptr(elem_cls) {
        get_class_name_from_pointer(elem_cls)
    } else {
        String::new()
    };
    let is_vt = if !is_vt_p.is_null() && is_valid_user_ptr(elem_cls) {
        let f: unsafe extern "C" fn(*const c_void) -> bool = std::mem::transmute(is_vt_p);
        f(elem_cls)
    } else {
        elem_name == "Int32" || elem_name == "ObscuredInt"
    };
    let elem_sz = if !elem_sz_p.is_null() {
        let f: unsafe extern "C" fn(*const c_void) -> i32 = std::mem::transmute(elem_sz_p);
        f(arr_cls).max(0) as usize
    } else if elem_name == "Int32" {
        4
    } else if elem_name == "ObscuredInt" {
        20
    } else if !is_vt {
        IL2CPP_LIST_ITEM_SIZE
    } else {
        0
    };
    (elem_cls, elem_name, is_vt, elem_sz)
}

unsafe fn mt_field_is_obscured_int(cls: *mut c_void, candidates: &[&str]) -> Option<(i32, bool)> {
    if !is_valid_user_ptr(cls) {
        return None;
    }
    let mut off: i32 = -1;
    for &c in candidates {
        let o = find_field_offset(cls, c);
        if o >= 0 {
            off = o;
            break;
        }
    }
    if off < 0 {
        return None;
    }
    let get_fields_p = resolve_il2cpp_symbol("il2cpp_class_get_fields");
    let get_name_p = resolve_il2cpp_symbol("il2cpp_field_get_name");
    let get_type_p = resolve_il2cpp_symbol("il2cpp_field_get_type");
    let type_cls_p = resolve_il2cpp_symbol("il2cpp_class_from_type");
    let get_parent_p = resolve_il2cpp_symbol("il2cpp_class_get_parent");
    if get_fields_p.is_null()
        || get_name_p.is_null()
        || get_type_p.is_null()
        || type_cls_p.is_null()
    {
        return Some((off, false));
    }
    let get_fields: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *const c_void =
        std::mem::transmute(get_fields_p);
    let get_name: unsafe extern "C" fn(*const c_void) -> *const c_char =
        std::mem::transmute(get_name_p);
    let get_type: unsafe extern "C" fn(*const c_void) -> *const c_void =
        std::mem::transmute(get_type_p);
    let type_cls: unsafe extern "C" fn(*const c_void) -> *mut c_void =
        std::mem::transmute(type_cls_p);
    let get_parent: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void> =
        if get_parent_p.is_null() {
            None
        } else {
            Some(std::mem::transmute(get_parent_p))
        };

    let mut cur_cls = cls;
    for _ in 0..8 {
        if !is_valid_user_ptr(cur_cls) {
            break;
        }
        let mut iter: *mut c_void = std::ptr::null_mut();
        loop {
            let f = get_fields(cur_cls, &mut iter);
            if f.is_null() {
                break;
            }
            let np = get_name(f);
            if np.is_null() {
                continue;
            }
            let fname = std::ffi::CStr::from_ptr(np).to_string_lossy();
            let matched = candidates.iter().any(|&c| {
                fname == c
                    || (fname.starts_with('<')
                        && fname.ends_with(">k__BackingField")
                        && &fname[1..fname.len() - 16] == c)
            });
            if matched {
                let ft = get_type(f);
                let fcls = if !ft.is_null() {
                    type_cls(ft)
                } else {
                    std::ptr::null_mut()
                };
                let tname = if is_valid_user_ptr(fcls) {
                    get_class_name_from_pointer(fcls)
                } else {
                    String::new()
                };
                return Some((off, tname.contains("ObscuredInt")));
            }
        }
        cur_cls = match get_parent {
            Some(gp) => gp(cur_cls),
            None => break,
        };
    }
    Some((off, false))
}

unsafe fn mt_read_il2cpp_int_seq(obj: *const c_void, max_n: usize) -> (Vec<i32>, String) {
    let Some((arr, cnt)) = mt_unwrap_il2cpp_array_and_count(obj, max_n) else {
        return (Vec::new(), String::new());
    };
    let (_, elem_name, is_vt, elem_sz) = mt_array_elem_class_info(arr);
    let mut out = Vec::with_capacity(cnt);
    let base = (arr as usize) + IL2CPP_LIST_ITEMS_OFF;
    if elem_name == "ObscuredInt" || (is_vt && elem_sz == 20) {
        for i in 0..cnt {
            out.push(read_obscured_int_at((base + i * 20) as *const c_void, 0));
        }
    } else if elem_name == "Int32" || (is_vt && elem_sz == 4) {
        for i in 0..cnt {
            let v = std::ptr::read_unaligned::<i32>((base + i * 4) as *const i32);
            out.push(v);
        }
    }
    (out, elem_name)
}

unsafe fn mt_read_il2cpp_skill_id_seq(obj: *const c_void, max_n: usize) -> (Vec<i32>, String) {
    let Some((arr, cnt)) = mt_unwrap_il2cpp_array_and_count(obj, max_n) else {
        return (Vec::new(), String::new());
    };
    let (elem_cls, elem_name, is_vt, elem_sz) = mt_array_elem_class_info(arr);
    if elem_name == "Int32" || elem_name == "ObscuredInt" {
        return mt_read_il2cpp_int_seq(obj, max_n);
    }
    let id_candidates = ["Id", "_id", "SkillId", "_skillId", "id", "skillId"];
    let mut out = Vec::with_capacity(cnt);
    if !is_vt {
        let Some((off, is_obs)) = mt_field_is_obscured_int(elem_cls, &id_candidates) else {
            return (out, format!("{elem_name}(no_id_field)"));
        };
        for i in 0..cnt {
            let item = seq_item(arr, i);
            if !is_valid_user_ptr(item) {
                continue;
            }
            let val = if is_obs {
                read_obscured_int_at(item, off)
            } else {
                read_int_at(item, off)
            };
            if val > 0 {
                out.push(val);
            }
        }
    } else if elem_sz > 0 {
        let Some((off, is_obs)) = mt_field_is_obscured_int(elem_cls, &id_candidates) else {
            return (out, format!("{elem_name}(vt_no_id_field)"));
        };
        let rel_off = (off - 0x10).max(0);
        let base = (arr as usize) + IL2CPP_LIST_ITEMS_OFF;
        for i in 0..cnt {
            let elem_ptr = (base + i * elem_sz) as *const c_void;
            let val = if is_obs {
                read_obscured_int_at(elem_ptr, rel_off)
            } else {
                read_int_at(elem_ptr, rel_off)
            };
            if val > 0 {
                out.push(val);
            }
        }
    }
    (out, elem_name)
}

static MT_SKILL_META_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<i32, (i32, i32)>>> =
    std::sync::OnceLock::new();

fn mt_skill_meta_cache() -> &'static std::sync::Mutex<std::collections::HashMap<i32, (i32, i32)>> {
    MT_SKILL_META_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

unsafe fn mt_lookup_skill_group_rarity(skill_id: i32) -> Option<(i32, i32)> {
    if skill_id <= 0 || API.is_null() {
        return None;
    }
    if let Ok(g) = mt_skill_meta_cache().lock() {
        if let Some(&v) = g.get(&skill_id) {
            return Some(v);
        }
    }
    let image = get_image();
    if image.is_null() {
        return None;
    }
    let off = mt_offsets();
    let mdm_cls = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("MasterDataManager").as_ptr(),
    );
    if mdm_cls.is_null() {
        return None;
    }
    let mdm = get_singleton(mdm_cls);
    if !is_valid_user_ptr(mdm) {
        return None;
    }
    let mut msd = read_ptr_at(mdm, off.mdm_master_skill_data);
    if !is_valid_user_ptr(msd) {
        msd = call_getter_ref(mdm_cls, mdm, "get_masterSkillData");
    }
    if !is_valid_user_ptr(msd) {
        return None;
    }
    let msd_cls = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("MasterSkillData").as_ptr(),
    );
    if msd_cls.is_null() {
        return None;
    }
    let sd = mt_call_i32_arg_ret_ref(msd_cls, msd, "Get", skill_id);
    if !is_valid_user_ptr(sd) {
        return None;
    }
    let rarity = read_int_at(sd, off.skill_data_rarity);
    let group_id = read_int_at(sd, off.skill_data_group_id);
    if group_id > 0 && rarity >= 0 {
        if let Ok(mut g) = mt_skill_meta_cache().lock() {
            g.insert(skill_id, (group_id, rarity));
        }
        Some((group_id, rarity))
    } else {
        None
    }
}

#[derive(Clone, Debug, Default)]
struct MtOmakaseSkillPref {
    plan_id: i32,
    plan_class: String,
    elem_type: String,
    skill_ids: Vec<i32>,
}

unsafe fn mt_read_omakase_preference_skills() -> MtOmakaseSkillPref {
    let mut out = MtOmakaseSkillPref::default();
    if API.is_null() {
        return out;
    }
    let image = get_image();
    if image.is_null() {
        return out;
    }
    let off = mt_offsets();
    let wdm_cls = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkDataManager").as_ptr(),
    );
    if wdm_cls.is_null() {
        return out;
    }
    let wdm = get_singleton(wdm_cls);
    if !is_valid_user_ptr(wdm) {
        return out;
    }
    let mut ap = read_ptr_at(wdm, off.wdm_auto_play_data);
    if !is_valid_user_ptr(ap) {
        ensure_il2cpp_thread_attached();
        ap = call_getter_ref(wdm_cls, wdm, "get_AutoPlayData");
    }
    if !is_valid_user_ptr(ap) {
        return out;
    }
    let ap_cls = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkSingleModeAutoPlayData").as_ptr(),
    );
    if ap_cls.is_null() {
        return out;
    }
    out.plan_id = read_obscured_int_at(ap, off.autoplay_current_plan_id);
    ensure_il2cpp_thread_attached();
    let plan = call_getter_ref(ap_cls, ap, "get_CurrentPlanRecord");
    if !is_valid_user_ptr(plan) {
        return out;
    }
    out.plan_class = get_object_class_name(plan);
    if out.plan_id <= 0 {
        let pid = read_obscured_int_at(plan, off.plan_id);
        if pid > 0 {
            out.plan_id = pid;
        }
    }
    let pref_list = read_ptr_at(plan, off.plan_modify_pref_skills);
    if is_valid_user_ptr(pref_list) {
        let (ids, elem_type) = mt_read_il2cpp_int_seq(pref_list, 512);
        out.skill_ids = ids.into_iter().filter(|&x| x > 0).collect();
        out.elem_type = elem_type;
    }
    out
}

#[derive(Clone, Debug, Default)]
struct MtCharaSkillState {
    acquired_ids: std::collections::HashSet<i32>,
    acquired_elem_type: String,
    tips_by_group_rarity: std::collections::HashMap<(i32, i32), i32>,
    tips_by_group_max: std::collections::HashMap<i32, i32>,
}

impl MtCharaSkillState {
    fn is_acquired(&self, skill_id: i32) -> bool {
        self.acquired_ids.contains(&skill_id)
    }

    unsafe fn tip_level(&self, skill_id: i32) -> i32 {
        if let Some((gid, rarity)) = mt_lookup_skill_group_rarity(skill_id) {
            return self
                .tips_by_group_rarity
                .get(&(gid, rarity))
                .copied()
                .unwrap_or(0);
        }
        self.tips_by_group_max
            .get(&(skill_id / 10))
            .copied()
            .unwrap_or(0)
    }
}

unsafe fn mt_read_chara_skill_state(chara: *const c_void) -> MtCharaSkillState {
    let mut state = MtCharaSkillState::default();
    if !is_valid_user_ptr(chara) {
        return state;
    }
    let off = mt_offsets();
    let acq_list = read_ptr_at(chara, off.chara_acquired_skills);
    if is_valid_user_ptr(acq_list) {
        let (ids, etype) = mt_read_il2cpp_skill_id_seq(acq_list, 512);
        state.acquired_elem_type = etype;
        for id in ids {
            if id > 0 {
                state.acquired_ids.insert(id);
            }
        }
    }
    let tips_list = read_ptr_at(chara, 696);
    if is_valid_user_ptr(tips_list) {
        let tips_cnt = read_int_at(tips_list, 0x18);
        let tips_items = read_ptr_at(tips_list, 0x10);
        if tips_cnt > 0 && tips_cnt < 512 && is_valid_user_ptr(tips_items) {
            for i in 0..(tips_cnt as usize) {
                let item = seq_item(tips_items, i);
                if !is_valid_user_ptr(item) {
                    continue;
                }
                let gid = read_obscured_int_at(item, off.skill_tips_group_id);
                let rarity = read_obscured_int_at(item, off.skill_tips_rarity);
                let lv = read_obscured_int_at(item, off.skill_tips_level);
                if gid > 0 && (1..=5).contains(&lv) {
                    if rarity >= 0 {
                        let e = state.tips_by_group_rarity.entry((gid, rarity)).or_insert(0);
                        if lv > *e {
                            *e = lv;
                        }
                    }
                    let gm = state.tips_by_group_max.entry(gid).or_insert(0);
                    if lv > *gm {
                        *gm = lv;
                    }
                }
            }
        }
    }
    state
}

#[derive(Clone, Debug)]
struct MtEventChoiceSkill {
    skill_id: i32,
    disp_id: i32,
}

unsafe fn mt_read_ordered_choice_reward_objs(
    sm: *const c_void,
    choice_num: i32,
) -> Option<Vec<*mut c_void>> {
    if !(2..=6).contains(&choice_num) || !is_valid_user_ptr(sm) {
        return None;
    }
    let dict = read_ptr_at(sm, 440);
    if !is_valid_user_ptr(dict) {
        return None;
    }
    let count = read_int_at(dict, 0x20);
    let entries = read_ptr_at(dict, 0x18);
    if count <= 0 || count > 32 || !is_valid_user_ptr(entries) {
        return None;
    }
    let mut reward_map: std::collections::HashMap<i32, *mut c_void> =
        std::collections::HashMap::new();
    let arr_len = seq_len(entries).min(64);
    let base = entries as *const u8;
    for i in 0..arr_len {
        let e_ptr = base.add(0x20 + i * 0x28);
        let hash_code = std::ptr::read_unaligned::<i32>(e_ptr as *const i32);
        if hash_code < 0 {
            continue;
        }
        let key_val = read_obscured_int_at(e_ptr as *const c_void, 0x08);
        let val_ptr =
            std::ptr::read_unaligned::<*mut c_void>(e_ptr.add(0x20) as *const *mut c_void);
        if !is_valid_user_ptr(val_ptr) {
            continue;
        }
        let vk = std::ptr::read_unaligned::<*mut c_void>(val_ptr as *const *mut c_void);
        if !is_valid_user_ptr(vk) || !get_class_name_from_pointer(vk).contains("EventChoiceReward")
        {
            continue;
        }
        reward_map.insert(key_val, val_ptr);
    }
    if reward_map.len() < (choice_num as usize) {
        return None;
    }
    let gain_ids: Vec<i32> = {
        let _lock = EVENT_STATE_MUTEX.lock();
        EVENT_CHOICES.iter().map(|c| c.gain_id).collect()
    };
    let use_one_based = (1..=choice_num).all(|k| reward_map.contains_key(&k));
    let use_zero_based = !use_one_based && (0..choice_num).all(|k| reward_map.contains_key(&k));
    let use_gain_id = !use_one_based
        && !use_zero_based
        && gain_ids.len() >= (choice_num as usize)
        && (0..(choice_num as usize)).all(|i| reward_map.contains_key(&gain_ids[i]));
    if !use_one_based && !use_zero_based && !use_gain_id {
        return None;
    }
    let mut ordered = Vec::with_capacity(choice_num as usize);
    for idx in 0..(choice_num as usize) {
        let key = if use_one_based {
            (idx + 1) as i32
        } else if use_zero_based {
            idx as i32
        } else {
            gain_ids[idx]
        };
        ordered.push(*reward_map.get(&key)?);
    }
    Some(ordered)
}

unsafe fn mt_extract_live_event_choice_skills(
    sm: *const c_void,
    choice_num: i32,
) -> Option<Vec<Vec<MtEventChoiceSkill>>> {
    let ordered = mt_read_ordered_choice_reward_objs(sm, choice_num)?;
    let mut per_choice = Vec::with_capacity(choice_num as usize);
    for rew_obj in ordered {
        let mut skills = Vec::new();
        let br_arr = read_ptr_at(rew_obj, 16);
        if is_valid_user_ptr(br_arr) && seq_len(br_arr) > 0 {
            let br0 = seq_item(br_arr, 0);
            if is_valid_user_ptr(br0) {
                let gain_arr = read_ptr_at(br0, 16);
                if is_valid_user_ptr(gain_arr) {
                    let n = seq_len(gain_arr).min(32);
                    for i in 0..n {
                        let gp = seq_item(gain_arr, i);
                        if !is_valid_user_ptr(gp) {
                            continue;
                        }
                        let disp_id = read_obscured_int_at(gp, 16);
                        let e0 = read_obscured_int_at(gp, 36);
                        let e1 = read_obscured_int_at(gp, 56);
                        let e2 = read_obscured_int_at(gp, 76);
                        match disp_id {
                            6 | 58 if e0 > 0 => skills.push(MtEventChoiceSkill {
                                skill_id: e0,
                                disp_id,
                            }),
                            7 if e0 > 0 => skills.push(MtEventChoiceSkill {
                                skill_id: e0,
                                disp_id,
                            }),
                            31 if e1 > 0 => skills.push(MtEventChoiceSkill {
                                skill_id: e1,
                                disp_id,
                            }),
                            32 => {
                                if e1 > 0 {
                                    skills.push(MtEventChoiceSkill {
                                        skill_id: e1,
                                        disp_id,
                                    });
                                }
                                if e2 > 0 {
                                    skills.push(MtEventChoiceSkill {
                                        skill_id: e2,
                                        disp_id,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        per_choice.push(skills);
    }
    Some(per_choice)
}

#[derive(Clone, Debug, Default)]
struct MtEventSkillEvalRecord {
    turn: i32,
    story_id: i32,
    plan_id: i32,
    native_index: i32,
    ai_chosen: Option<i32>,
    final_idx: i32,
    mode: String,
    choice_tiers: Vec<u8>,
    choice_skills: Vec<Vec<(i32, i32, i32, bool)>>,
}

static MT_LAST_EVENT_SKILL_EVAL: std::sync::OnceLock<
    std::sync::Mutex<Option<MtEventSkillEvalRecord>>,
> = std::sync::OnceLock::new();

fn mt_record_event_skill_eval(rec: MtEventSkillEvalRecord) {
    if let Ok(mut g) = MT_LAST_EVENT_SKILL_EVAL
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
    {
        *g = Some(rec);
    }
}

fn mt_event_skill_diag_json() -> String {
    unsafe {
        if API.is_null() || get_image().is_null() {
            return r#"{"ok":false,"error":"image_null"}"#.to_string();
        }
        ensure_il2cpp_thread_attached();
        let read_res: Option<(
            MtOmakaseSkillPref,
            bool,
            Vec<String>,
            String,
            Vec<String>,
        )> = {
            let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
            let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
            if jmp != 0 {
                sigsegv_disarm();
                None
            } else {
                sigsegv_arm();
                let pref = mt_read_omakase_preference_skills();
                let mut has_run = false;
                let mut acq_ids: Vec<String> = Vec::new();
                let mut acq_type = String::new();
                let mut tips_json: Vec<String> = Vec::new();
                let image = get_image();
                let wdm_cls = find_class(
                    image,
                    to_cstr("Gallop").as_ptr(),
                    to_cstr("WorkDataManager").as_ptr(),
                );
                if !wdm_cls.is_null() {
                    let wdm = get_singleton(wdm_cls);
                    if is_valid_user_ptr(wdm) {
                        let sm = read_ptr_at(wdm, 96);
                        if is_valid_user_ptr(sm) {
                            let chara = read_ptr_at(sm, 88);
                            if is_valid_user_ptr(chara)
                                && get_object_class_name(chara).contains("WorkSingleModeCharaData")
                            {
                                has_run = true;
                                let st = mt_read_chara_skill_state(chara);
                                let mut acq: Vec<i32> = st.acquired_ids.iter().copied().collect();
                                acq.sort_unstable();
                                acq_ids = acq.iter().map(|x| x.to_string()).collect();
                                acq_type = st.acquired_elem_type;
                                let mut tips: Vec<((i32, i32), i32)> =
                                    st.tips_by_group_rarity.iter().map(|(&k, &v)| (k, v)).collect();
                                tips.sort_by_key(|&(k, _)| k);
                                tips_json = tips
                                    .into_iter()
                                    .map(|((gid, rar), lv)| {
                                        format!(r#"{{"group":{gid},"rarity":{rar},"lv":{lv}}}"#)
                                    })
                                    .collect();
                            }
                        }
                    }
                }
                sigsegv_disarm();
                Some((pref, has_run, acq_ids, acq_type, tips_json))
            }
        };
        let Some((pref, has_run, acq_ids, acq_type, tips_json)) = read_res else {
            return r#"{"ok":false,"error":"sigsegv_recovered"}"#.to_string();
        };
        let pref_ids: Vec<String> = pref.skill_ids.iter().map(|x| x.to_string()).collect();
        let last_eval_json = MT_LAST_EVENT_SKILL_EVAL
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .map(|ev| {
                let tiers_s: Vec<String> = ev.choice_tiers.iter().map(|t| t.to_string()).collect();
                let choices_s: Vec<String> = ev
                    .choice_skills
                    .iter()
                    .map(|cs| {
                        let items: Vec<String> = cs
                            .iter()
                            .map(|&(sid, did, lv, acq)| {
                                format!(
                                    r#"{{"skill_id":{sid},"disp_id":{did},"tip_lv":{lv},"acquired":{acq}}}"#
                                )
                            })
                            .collect();
                        format!("[{}]", items.join(","))
                    })
                    .collect();
                let ai_s = match ev.ai_chosen {
                    Some(c) => c.to_string(),
                    None => "null".to_string(),
                };
                format!(
                    r#"{{"turn":{},"story_id":{},"plan_id":{},"native_index":{},"ai_chosen":{},"final_idx":{},"mode":"{}","choice_tiers":[{}],"choice_skills":[{}]}}"#,
                    ev.turn,
                    ev.story_id,
                    ev.plan_id,
                    ev.native_index,
                    ai_s,
                    ev.final_idx,
                    json_escape(&ev.mode),
                    tiers_s.join(","),
                    choices_s.join(",")
                )
            })
            .unwrap_or_else(|| "null".to_string());

        format!(
            r#"{{"ok":true,"plan_id":{},"plan_class":"{}","pref_elem_type":"{}","pref_skill_ids":[{}],"has_active_run":{},"acquired_elem_type":"{}","acquired_skill_ids":[{}],"skill_tips":[{}],"last_eval":{}}}"#,
            pref.plan_id,
            json_escape(&pref.plan_class),
            json_escape(&pref.elem_type),
            pref_ids.join(","),
            has_run,
            json_escape(&acq_type),
            acq_ids.join(","),
            tips_json.join(","),
            last_eval_json
        )
    }
}

unsafe fn decode_choice_branch_values(
    branch_obj: *const c_void,
    cur_stats: [i32; 5],
    is_ill: bool,
    skill_state: Option<&MtCharaSkillState>,
) -> Option<[i32; 10]> {'''

OLD_HINT_CASES = r'''            // id=6/58: 技能灵感 Lv +e1 ; id=7: 直接获得技能
            6 | 58 => v[6] += e1.max(1),
            7 => v[6] += 5,'''

NEW_HINT_CASES = r'''            // id=6/58: 技能灵感 Lv +e1 ; id=7: 直接获得技能（已学=0，未满 Lv5 截断防溢出虚高）
            6 | 58 => {
                let gain = e1.max(1);
                let eff_gain = match skill_state {
                    Some(st) if e0 > 0 => {
                        if st.is_acquired(e0) {
                            0
                        } else {
                            let cur_lv = st.tip_level(e0).clamp(0, 5);
                            (5 - cur_lv).min(gain).max(0)
                        }
                    }
                    _ => gain,
                };
                v[6] += eff_gain;
            }
            7 => {
                let eff_gain = match skill_state {
                    Some(st) if e0 > 0 && st.is_acquired(e0) => 0,
                    _ => 5,
                };
                v[6] += eff_gain;
            }'''

OLD_LIVE_STORY_BODY = r'''    // 读取 WorkSingleModeData+440 EventChoiceRewardDict (Dictionary<ObscuredInt, EventChoiceReward>)
    let dict = read_ptr_at(sm, 440);
    if !is_valid_user_ptr(dict) {
        return None;
    }
    let count = read_int_at(dict, 0x20);
    let entries = read_ptr_at(dict, 0x18);
    if count <= 0 || count > 32 || !is_valid_user_ptr(entries) {
        return None;
    }
    // Entry<ObscuredInt, EventChoiceReward> 布局：+0x00 hashCode(i32), +0x04 next(i32), +0x08 ObscuredInt(20B), +0x20 val(ptr) => stride=0x28
    let mut reward_map: std::collections::HashMap<i32, *mut c_void> =
        std::collections::HashMap::new();
    let arr_len = seq_len(entries).min(64);
    let base = entries as *const u8;
    for i in 0..arr_len {
        let e_ptr = base.add(0x20 + i * 0x28);
        let hash_code = std::ptr::read_unaligned::<i32>(e_ptr as *const i32);
        if hash_code < 0 {
            continue;
        }
        let key_val = read_obscured_int_at(e_ptr as *const c_void, 0x08);
        let val_ptr = std::ptr::read_unaligned::<*mut c_void>(e_ptr.add(0x20) as *const *mut c_void);
        if !is_valid_user_ptr(val_ptr) {
            continue;
        }
        let vk = std::ptr::read_unaligned::<*mut c_void>(val_ptr as *const *mut c_void);
        if !is_valid_user_ptr(vk) || !get_class_name_from_pointer(vk).contains("EventChoiceReward") {
            continue;
        }
        reward_map.insert(key_val, val_ptr);
    }
    if reward_map.len() < (choice_num as usize) {
        return None;
    }

    // 自动匹配键口径：优先 1..=N（Cygames 标准 selectIndex），其次 0..N，其次 EVENT_CHOICES[i].gain_id
    let gain_ids: Vec<i32> = {
        let _lock = EVENT_STATE_MUTEX.lock();
        EVENT_CHOICES.iter().map(|c| c.gain_id).collect()
    };
    let use_one_based = (1..=choice_num).all(|k| reward_map.contains_key(&k));
    let use_zero_based = !use_one_based && (0..choice_num).all(|k| reward_map.contains_key(&k));
    let use_gain_id = !use_one_based
        && !use_zero_based
        && gain_ids.len() >= (choice_num as usize)
        && (0..(choice_num as usize)).all(|i| reward_map.contains_key(&gain_ids[i]));
    if !use_one_based && !use_zero_based && !use_gain_id {
        return None;
    }

    let mut choice_groups: Vec<String> = Vec::with_capacity(choice_num as usize);
    for idx in 0..(choice_num as usize) {
        let key = if use_one_based {
            (idx + 1) as i32
        } else if use_zero_based {
            idx as i32
        } else {
            gain_ids[idx]
        };
        let Some(&rew_obj) = reward_map.get(&key) else {
            return None;
        };
        let br_arr = read_ptr_at(rew_obj, 16); // _branchRewardArray: EventChoiceBranchReward[]
        if !is_valid_user_ptr(br_arr) {
            return None;
        }
        let br_len = seq_len(br_arr);
        if br_len == 0 || br_len > 8 {
            return None;
        }
        let ok_vals = decode_choice_branch_values(seq_item(br_arr, 0), cur_stats, is_ill)?;
        let ok_json = format!(
            r#"{{"Values":[{},{},{},{},{},{},{},{},{},{}]}}"#,
            ok_vals[0], ok_vals[1], ok_vals[2], ok_vals[3], ok_vals[4],
            ok_vals[5], ok_vals[6], ok_vals[7], ok_vals[8], ok_vals[9]
        );
        let fail_part = if br_len >= 2 {
            if let Some(ng_vals) = decode_choice_branch_values(seq_item(br_arr, 1), cur_stats, is_ill) {'''

NEW_LIVE_STORY_BODY = r'''    let skill_state = if is_valid_user_ptr(chara) {
        Some(mt_read_chara_skill_state(chara))
    } else {
        None
    };
    let ordered_objs = mt_read_ordered_choice_reward_objs(sm, choice_num)?;
    let mut choice_groups: Vec<String> = Vec::with_capacity(choice_num as usize);
    for (idx, rew_obj) in ordered_objs.into_iter().enumerate() {
        let br_arr = read_ptr_at(rew_obj, 16); // _branchRewardArray: EventChoiceBranchReward[]
        if !is_valid_user_ptr(br_arr) {
            return None;
        }
        let br_len = seq_len(br_arr);
        if br_len == 0 || br_len > 8 {
            return None;
        }
        let ok_vals = decode_choice_branch_values(
            seq_item(br_arr, 0),
            cur_stats,
            is_ill,
            skill_state.as_ref(),
        )?;
        let ok_json = format!(
            r#"{{"Values":[{},{},{},{},{},{},{},{},{},{}]}}"#,
            ok_vals[0], ok_vals[1], ok_vals[2], ok_vals[3], ok_vals[4],
            ok_vals[5], ok_vals[6], ok_vals[7], ok_vals[8], ok_vals[9]
        );
        let fail_part = if br_len >= 2 {
            if let Some(ng_vals) = decode_choice_branch_values(
                seq_item(br_arr, 1),
                cur_stats,
                is_ill,
                skill_state.as_ref(),
            ) {'''


# ---------------------------------------------------------------------------
# 3. story_try_choice_hook_handler 改造（接入偏好技能 Tier2/Tier1 + AI 裁决）
# ---------------------------------------------------------------------------
OLD_STORY_HOOK = r'''/// Hook 3：StoryViewProxy.TryChoice(index: i32) -> bool（全事件 AI 接管：优先本地剧本规则，全部其余事件读原生 EventChoiceRewardDict 实时估值）
extern "C" fn story_try_choice_hook_handler(proxy: *mut c_void, index: i32) -> bool {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let trampoline = interceptor_get_trampoline(story_try_choice_hook_handler as usize);
        if trampoline == 0 {
            ura_log(1, "story_try_choice: trampoline not found");
            return false;
        }
        type FnTryChoice = unsafe extern "C" fn(*mut c_void, i32) -> bool;
        let original: FnTryChoice = std::mem::transmute(trampoline);

        let mut final_idx = index;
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
        }
        original(proxy, final_idx)
    }));
    result.unwrap_or(false)
}'''

NEW_STORY_HOOK = r'''unsafe fn mt_run_event_ai_decision(
    story_id: i32,
    choice_num: i32,
) -> Option<(i32, bool, bool, bool, u128, i32)> {
    if !matsuri_bridge::ready() {
        return None;
    }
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
    let (fr, has_live_story, is_after_training, cur_turn) = ev_frame?;
    if fr.is_empty() || fr.contains("\"error\"") {
        return None;
    }
    let t0 = std::time::Instant::now();
    if let Ok(Some((chosen, search_backed))) = matsuri_bridge::decide_event(&fr) {
        let ev_ms = t0.elapsed().as_millis();
        let c = chosen as i32;
        if c >= 0 && c < choice_num {
            return Some((c, has_live_story, is_after_training, search_backed, ev_ms, cur_turn));
        }
    }
    None
}

/// Hook 3：StoryViewProxy.TryChoice(index: i32) -> bool
/// 全事件 AI 接管（ci_patch21 对齐 plugin4win）：
///   1) 400015024 固定选吾妻
///   2) 优先命中 Omakase 计划偏好技能（Tier2 新技能 > Tier1 未满 Lv5 升级）
///   3) 无偏好命中或并列时交 matsuri 事件引擎实时估值（含已学/满级 Hint 折扣）
extern "C" fn story_try_choice_hook_handler(proxy: *mut c_void, index: i32) -> bool {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let trampoline = interceptor_get_trampoline(story_try_choice_hook_handler as usize);
        if trampoline == 0 {
            ura_log(1, "story_try_choice: trampoline not found");
            return false;
        }
        type FnTryChoice = unsafe extern "C" fn(*mut c_void, i32) -> bool;
        let original: FnTryChoice = std::mem::transmute(trampoline);

        let mut final_idx = index;
        if matsuri_bridge::is_enabled()
            && !matsuri_bridge::is_observe_only()
            && is_valid_user_ptr(proxy)
        {
            let story_id = {
                let _lock = EVENT_STATE_MUTEX.lock();
                EVENT_STORY_ID
            };
            let choice_num = {
                let get_num_addr =
                    PROXY_GET_CHOICE_NUM_ADDR.load(std::sync::atomic::Ordering::Acquire);
                if get_num_addr != 0 {
                    type FnGetNum = unsafe extern "C" fn(*mut c_void) -> i32;
                    let f: FnGetNum = std::mem::transmute(get_num_addr);
                    f(proxy)
                } else {
                    0
                }
            };
            if story_id > 0 && choice_num > 1 {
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
                    mt_record_event_skill_eval(MtEventSkillEvalRecord {
                        turn: cur_turn,
                        story_id,
                        plan_id: 0,
                        native_index: index,
                        ai_chosen: None,
                        final_idx,
                        mode: "fixed_azuma".to_string(),
                        choice_tiers: Vec::new(),
                        choice_skills: Vec::new(),
                    });
                    let hits = EVENT_OVERRIDE_HITS
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        + 1;
                    ura_log(
                        3,
                        &format!(
                            "story_try_choice FIXED #{hits}: sid={story_id} orig={index} -> azuma={final_idx} (n={choice_num})"
                        ),
                    );
                } else {
                    let n_choices = choice_num as usize;
                    let (cur_turn, pref, choice_tiers, diag_skills) = {
                        let _lock = READ_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
                        let jmp = sys_sigsetjmp(SIGSEGV_JMP_BUF.as_mut_ptr(), 1);
                        if jmp != 0 {
                            sigsegv_disarm();
                            (
                                -1,
                                MtOmakaseSkillPref::default(),
                                vec![0u8; n_choices],
                                vec![Vec::new(); n_choices],
                            )
                        } else {
                            sigsegv_arm();
                            let (t, _) = mt_peek_turn_fast();
                            let pref = mt_read_omakase_preference_skills();
                            let pref_set: std::collections::HashSet<i32> =
                                pref.skill_ids.iter().copied().collect();
                            let mut tiers = vec![0u8; n_choices];
                            let mut dskills: Vec<Vec<(i32, i32, i32, bool)>> =
                                vec![Vec::new(); n_choices];
                            let image = get_image();
                            if !image.is_null() {
                                let wdm_cls = find_class(
                                    image,
                                    to_cstr("Gallop").as_ptr(),
                                    to_cstr("WorkDataManager").as_ptr(),
                                );
                                if !wdm_cls.is_null() {
                                    let wdm = get_singleton(wdm_cls);
                                    if is_valid_user_ptr(wdm) {
                                        let sm = read_ptr_at(wdm, 96);
                                        if is_valid_user_ptr(sm) {
                                            let chara = read_ptr_at(sm, 88);
                                            if is_valid_user_ptr(chara) {
                                                if let Some(per_choice) =
                                                    mt_extract_live_event_choice_skills(
                                                        sm, choice_num,
                                                    )
                                                {
                                                    let skill_state =
                                                        mt_read_chara_skill_state(chara);
                                                    for (c_idx, skills) in
                                                        per_choice.into_iter().enumerate()
                                                    {
                                                        if c_idx >= n_choices {
                                                            break;
                                                        }
                                                        let mut tier = 0u8;
                                                        for ev_sk in skills {
                                                            let acq = skill_state
                                                                .is_acquired(ev_sk.skill_id);
                                                            let lv = skill_state
                                                                .tip_level(ev_sk.skill_id);
                                                            dskills[c_idx].push((
                                                                ev_sk.skill_id,
                                                                ev_sk.disp_id,
                                                                lv,
                                                                acq,
                                                            ));
                                                            if !acq
                                                                && lv < 5
                                                                && pref_set
                                                                    .contains(&ev_sk.skill_id)
                                                            {
                                                                let tv = if lv == 0 { 2 } else { 1 };
                                                                if tv > tier {
                                                                    tier = tv;
                                                                }
                                                            }
                                                        }
                                                        tiers[c_idx] = tier;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            sigsegv_disarm();
                            (t, pref, tiers, dskills)
                        }
                    };

                    let max_tier = choice_tiers.iter().copied().max().unwrap_or(0);
                    let top_choices: Vec<i32> = if max_tier > 0 {
                        choice_tiers
                            .iter()
                            .enumerate()
                            .filter(|&(_, &t)| t == max_tier)
                            .map(|(i, _)| i as i32)
                            .collect()
                    } else {
                        Vec::new()
                    };

                    if top_choices.len() == 1 {
                        final_idx = top_choices[0];
                        let mode = if max_tier == 2 {
                            "pref_tier2"
                        } else {
                            "pref_tier1"
                        };
                        matsuri_bridge::record_event_override(
                            cur_turn,
                            story_id,
                            final_idx as usize,
                            mode,
                        );
                        mt_record_event_skill_eval(MtEventSkillEvalRecord {
                            turn: cur_turn,
                            story_id,
                            plan_id: pref.plan_id,
                            native_index: index,
                            ai_chosen: None,
                            final_idx,
                            mode: mode.to_string(),
                            choice_tiers: choice_tiers.clone(),
                            choice_skills: diag_skills,
                        });
                        let hits = EVENT_OVERRIDE_HITS
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                            + 1;
                        ura_log(
                            3,
                            &format!(
                                "story_try_choice PREF #{hits}: T{cur_turn} sid={story_id} plan={} mode={mode} tiers={choice_tiers:?} orig={index} -> pref={final_idx} (n={choice_num})",
                                pref.plan_id
                            ),
                        );
                    } else if top_choices.len() > 1 {
                        if top_choices.contains(&index) {
                            final_idx = index;
                            let mode = "pref_tie_native";
                            matsuri_bridge::record_event_override(
                                cur_turn,
                                story_id,
                                final_idx as usize,
                                mode,
                            );
                            mt_record_event_skill_eval(MtEventSkillEvalRecord {
                                turn: cur_turn,
                                story_id,
                                plan_id: pref.plan_id,
                                native_index: index,
                                ai_chosen: None,
                                final_idx,
                                mode: mode.to_string(),
                                choice_tiers: choice_tiers.clone(),
                                choice_skills: diag_skills,
                            });
                            let hits = EVENT_OVERRIDE_HITS
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                + 1;
                            ura_log(
                                3,
                                &format!(
                                    "story_try_choice PREF_TIE #{hits}: T{cur_turn} sid={story_id} plan={} mode={mode} tiers={choice_tiers:?} orig={index} -> native={final_idx}",
                                    pref.plan_id
                                ),
                            );
                        } else {
                            let ai_res = mt_run_event_ai_decision(story_id, choice_num);
                            let ai_c = ai_res.map(|x| x.0);
                            let (chosen, mode) = match ai_c {
                                Some(c) if top_choices.contains(&c) => (c, "pref_tie_ai"),
                                _ => (top_choices[0], "pref_tie_first"),
                            };
                            final_idx = chosen;
                            matsuri_bridge::record_event_override(
                                cur_turn,
                                story_id,
                                final_idx as usize,
                                mode,
                            );
                            mt_record_event_skill_eval(MtEventSkillEvalRecord {
                                turn: cur_turn,
                                story_id,
                                plan_id: pref.plan_id,
                                native_index: index,
                                ai_chosen: ai_c,
                                final_idx,
                                mode: mode.to_string(),
                                choice_tiers: choice_tiers.clone(),
                                choice_skills: diag_skills,
                            });
                            let hits = EVENT_OVERRIDE_HITS
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                + 1;
                            ura_log(
                                3,
                                &format!(
                                    "story_try_choice PREF_TIE #{hits}: T{cur_turn} sid={story_id} plan={} mode={mode} tiers={choice_tiers:?} orig={index} ai={ai_c:?} -> {final_idx}",
                                    pref.plan_id
                                ),
                            );
                        }
                    } else {
                        let ai_res = mt_run_event_ai_decision(story_id, choice_num);
                        let ai_c = ai_res.map(|x| x.0);
                        if let Some((c, has_live_story, is_after_training, search_backed, ev_ms, ev_turn)) =
                            ai_res
                        {
                            final_idx = c;
                            let hits = EVENT_OVERRIDE_HITS
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                + 1;
                            ura_log(
                                3,
                                &format!(
                                    "story_try_choice OVERRIDE #{hits}: T{ev_turn} sid={story_id} live={has_live_story} after={is_after_training} search={search_backed} orig={index} -> ai={final_idx} (n={choice_num}, {ev_ms}ms)"
                                ),
                            );
                        }
                        let mode = if pref.skill_ids.is_empty() {
                            "ai_no_pref"
                        } else {
                            "ai_no_match"
                        };
                        mt_record_event_skill_eval(MtEventSkillEvalRecord {
                            turn: cur_turn,
                            story_id,
                            plan_id: pref.plan_id,
                            native_index: index,
                            ai_chosen: ai_c,
                            final_idx,
                            mode: mode.to_string(),
                            choice_tiers,
                            choice_skills: diag_skills,
                        });
                    }
                }
            }
        }
        original(proxy, final_idx)
    }));
    result.unwrap_or(false)
}'''


# ---------------------------------------------------------------------------
# 4. HTTP 端点注册 /api/ai/eventskill
# ---------------------------------------------------------------------------
OLD_EP_LIST = '    "/api/ai/offsets",'
NEW_EP_LIST = '    "/api/ai/offsets",\n    "/api/ai/eventskill",'

OLD_ROUTE = r'''    } else if path == "/api/ai/offsets" {
        mt_offsets_json()'''

NEW_ROUTE = r'''    } else if path == "/api/ai/offsets" {
        mt_offsets_json()
    } else if path == "/api/ai/eventskill" {
        mt_event_skill_diag_json()'''


def main() -> int:
    s = open(PATH, encoding="utf-8").read()
    before = len(s)

    try:
        s = replace_exact(s, OLD_MTOFFSETS, NEW_MTOFFSETS, "MtOffsets struct")
        s = replace_exact(s, OLD_MTOFFSETS_INIT, NEW_MTOFFSETS_INIT, "mt_offsets init")
        s = replace_exact(s, OLD_DECODE_SIG, NEW_HELPERS_AND_DECODE_SIG, "decode_choice_branch_values sig")
        s = replace_exact(s, OLD_HINT_CASES, NEW_HINT_CASES, "decode_choice_branch_values hint discount")
        s = replace_exact(s, OLD_LIVE_STORY_BODY, NEW_LIVE_STORY_BODY, "build_live_story_json body")
        s = replace_exact(s, OLD_STORY_HOOK, NEW_STORY_HOOK, "story_try_choice_hook_handler")
        s = replace_exact(s, OLD_EP_LIST, NEW_EP_LIST, "endpoint list /api/ai/eventskill")
        s = replace_exact(s, OLD_ROUTE, NEW_ROUTE, "HTTP route /api/ai/eventskill")
    except RuntimeError as e:
        return _fail(str(e))

    open(PATH, "w", encoding="utf-8").write(s)
    print(f"patched {PATH}: {before} -> {len(s)} bytes")

    for needle in (
        "fn mt_read_omakase_preference_skills",
        "fn mt_read_chara_skill_state",
        "fn mt_extract_live_event_choice_skills",
        "fn mt_event_skill_diag_json",
        "/api/ai/eventskill",
        "pref_tier2",
        "pref_tie_native",
    ):
        hits = sum(1 for line in s.splitlines() if needle in line)
        print(f"  {needle}: {hits}")
        if hits == 0:
            return _fail(f"补丁后仍缺 {needle}")

    print("ci_patch21: all anchors ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
