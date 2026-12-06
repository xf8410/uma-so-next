#!/usr/bin/env python3
"""CI 侧补丁 23：用新版 TrainingPartnerRepository 重建 personDistribution（游戏线程内）。

## 背景（2026-11-29 游戏内容更新后）

游戏版本号仍是 2.33.2，但 `lastUpdateTime=2026-11-29 22:30`，类结构变了：

- `SingleModeCommandInfoData` 整个类不存在了（`dumpclass` → class_not_found）
  `CommandInfoArray` 的元素换成 `WorkCommandInfo`：
      +16 CommandType  +36 CommandId  +56 PointUpInfoList  +64 IsRecommend  +76 OverdriveEnergyNum
  **里面没有 TrainingPartnerArray / TipsEventPartnerArray** —— 旧代码读的就是这两个。
- 训练伙伴搬到独立层（`/il2cpp/methods?name=SingleModeTrainingPartnerRepository` 实测）：
      Get()                          -> IReadOnlyList<ISingleModeTrainingPartnerEntity>  (静态 0 参)
      Get(TrainingCommandId)         -> 同上
      ConvertToTrainingCommandIdList -> IReadOnlyList<TrainingCommandId>
  Entity（普通 Int32，非 Obscured）：
      +24 PartnerId   +28 EvaluationValue(羁绊)   +32 TrainingCommandId(训练位)

后果：`baseGame.personDistribution` 输出 `[[-1×5]×5]`，matsuri 看不到任何羁绊/人头，
只能按属性值排序 → 死磕一个属性、不追多人头、不懂外出提心情。

## 做法

1. 采集：在 **游戏线程** 的 `mt_weight_for_arg` hook 里（800ms 节流）调用
   `SingleModeTrainingPartnerRepository.Get()`，遍历 `IReadOnlyList`（List<T> 或数组布局），
   读每个 entity 的 +24/+28/+32，按 TrainingCommandId 归到 5 个训练位，生成 5×5 矩阵快照。
   —— 绝不在 HTTP/后台线程调（2026-11-30 09:59 那次 `invoke_static` 就是这么把进程搞崩的，
   tombstone_18 的 #09–#13 全在 libhachimi_ura.so）。
2. 应用：两条入口都套 `mt_fix_person_dist(frame)`
   · worker：`let decision = match matsuri_bridge::decide(&frame) {`（4 空格，1 处）
   · HTTP `/api/ai/decide`：`let t0 = ...; match matsuri_bridge::decide(&frame) {`（12 空格）
   替换的是帧文本里的 `"personDistribution":[...]` 那一段（纯字符串操作，不改其它字段）。
3. 诊断：前 6 次采集把 `count / 每行填充数 / 矩阵` 打到 ura.log（`partner_dist #N`）。

失败即回退：取不到 Repository / 列表为空 / 解析不出来 → 不改帧，行为与现在一致。
"""

import sys

PATH = "src/lib.rs"

HELPER_ANCHOR = "const MT_SUPPRESS_WEIGHT: i32 = -50_000;"

HELPER = r'''
// ===== 训练伙伴（2.33.2 2026-11-29 更新后的新结构）=====
//
// 旧版：CommandInfo 里挂 TrainingPartnerArray（已随 SingleModeCommandInfoData 一起消失）
// 新版：SingleModeTrainingPartnerRepository.Get() -> IReadOnlyList<ISingleModeTrainingPartnerEntity>
//       entity: +24 PartnerId / +28 EvaluationValue(羁绊) / +32 TrainingCommandId(训练位)
static MT_PARTNER_DIST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static MT_PARTNER_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MT_PARTNER_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MT_PARTNER_LOG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(6);

/// TrainingCommandId -> 训练位 0..4（速 耐 力 根 智）
fn mt_partner_axis(cmd: i32) -> Option<usize> {
    match cmd {
        101 | 601 | 1101 | 2101 | 5101 => Some(0),
        105 | 602 | 1102 | 2102 | 5102 => Some(1),
        102 | 603 | 1103 | 2103 | 5103 => Some(2),
        103 | 604 | 1104 | 2104 | 5104 => Some(3),
        106 | 605 | 1105 | 2105 | 5105 => Some(4),
        _ => None,
    }
}

/// 伙伴 id -> personDistribution 里的协议 id（与 ci_patch14 的映射保持一致）
fn mt_partner_pid(pid: i32) -> Option<i32> {
    if (1..=6).contains(&pid) {
        Some(pid - 1)
    } else if pid == 102 {
        Some(6)
    } else if pid == 103 {
        Some(7)
    } else if pid >= 1000 {
        Some(pid)
    } else {
        None
    }
}

/// 在【游戏线程】调用 Repository.Get() 并生成 5x5 快照
unsafe fn mt_collect_partners() -> Option<String> {
    use std::sync::atomic::Ordering::Relaxed;
    let image = get_image();
    if image.is_null() {
        return None;
    }
    let cls = find_class_by_short_name(image, "SingleModeTrainingPartnerRepository");
    if cls.is_null() {
        return None;
    }
    let get_method_ptr = resolve_il2cpp_symbol("il2cpp_class_get_method_from_name");
    let invoke_ptr = resolve_il2cpp_symbol("il2cpp_runtime_invoke");
    if get_method_ptr.is_null() || invoke_ptr.is_null() {
        return None;
    }
    // Android(aarch64) 的 c_char 是 u8，与 CString::as_ptr() 的类型保持一致
    type FnGet = unsafe extern "C" fn(*mut c_void, *const u8, i32) -> *const c_void;
    type FnInvoke =
        unsafe extern "C" fn(*const c_void, *mut c_void, *mut *mut c_void, *mut *mut c_void) -> *mut c_void;
    let get_method: FnGet = std::mem::transmute(get_method_ptr);
    let invoke: FnInvoke = std::mem::transmute(invoke_ptr);
    let name = to_cstr("Get");
    let mi = get_method(cls, name.as_ptr(), 0);
    if mi.is_null() {
        return None;
    }
    let mut exc: *mut c_void = std::ptr::null_mut();
    let list = invoke(mi, std::ptr::null_mut(), std::ptr::null_mut(), &mut exc);
    if list.is_null() || !exc.is_null() {
        return None;
    }
    let klass = std::ptr::read_unaligned::<*mut c_void>(list as *const *mut c_void);
    if klass.is_null() {
        return None;
    }
    let kname = get_class_name_from_pointer(klass);
    // List<T>：+0x10 _items / +0x18 _size；数组：+0x18 max_length / +0x20 data
    let is_list = kname.starts_with("System.Collections.Generic.List");
    let is_array = kname.contains("[]");
    if !is_list && !is_array {
        return None;
    }
    let count = if is_list {
        read_int_at(list as *const c_void, IL2CPP_LIST_COUNT_OFF as i32)
    } else {
        let n = std::ptr::read_unaligned::<usize>((list as *const u8).add(0x18) as *const usize);
        if n > 4096 { -1 } else { n as i32 }
    };
    if count <= 0 || count > 64 {
        return None;
    }
    let items: *const u8 = if is_list {
        std::ptr::read_unaligned::<*mut c_void>((list as *const u8).add(0x10) as *const *mut c_void)
            as *const u8
    } else {
        (list as *const u8).add(0x20)
    };
    if items.is_null() {
        return None;
    }

    let mut dist: [[i32; 5]; 5] = [[-1; 5]; 5];
    let mut filled: [usize; 5] = [0; 5];
    let mut seen = 0u32;
    for i in 0..count as usize {
        let ep = std::ptr::read_unaligned::<*mut c_void>(items.add(i * 8) as *const *mut c_void);
        if ep.is_null() {
            continue;
        }
        let pid = read_int_at(ep as *const c_void, 24);
        let cmd = read_int_at(ep as *const c_void, 32);
        let Some(axis) = mt_partner_axis(cmd) else { continue };
        let Some(proto) = mt_partner_pid(pid) else { continue };
        let slot = filled[axis];
        if slot < 5 && !dist[axis].contains(&proto) {
            dist[axis][slot] = proto;
            filled[axis] = slot + 1;
            seen += 1;
        }
    }
    if seen == 0 {
        return None;
    }

    let rows: Vec<String> = (0..5)
        .map(|a| {
            let cells: Vec<String> = dist[a].iter().map(|v| v.to_string()).collect();
            format!("[{}]", cells.join(","))
        })
        .collect();
    let json = format!("[{}]", rows.join(","));

    let n = MT_PARTNER_N.fetch_add(1, Relaxed) + 1;
    if MT_PARTNER_LOG.fetch_sub(1, Relaxed) > 0 {
        ura_log(
            3,
            &format!(
                "partner_dist #{n}: repo_count={count} filled={seen} rows={:?} | {json}",
                filled
            ),
        );
    }
    Some(json)
}

/// 帧后处理：把 "personDistribution":[...] 换成伙伴快照（纯字符串替换）
fn mt_fix_person_dist(frame: String) -> String {
    let snap = match MT_PARTNER_DIST.lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    let Some(json) = snap else { return frame };
    let key = "\"personDistribution\":";
    let Some(pos) = frame.find(key) else {
        return frame;
    };
    let start = pos + key.len();
    let bytes = frame.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i] != b'[' {
        i += 1;
    }
    if i >= bytes.len() {
        return frame;
    }
    let mut depth = 0i32;
    let mut end = i;
    while end < bytes.len() {
        match bytes[end] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        end += 1;
    }
    if end >= bytes.len() || depth != 0 {
        return frame;
    }
    let mut out = String::with_capacity(frame.len() + json.len());
    out.push_str(&frame[..i]);
    out.push_str(&json);
    out.push_str(&frame[end + 1..]);
    out
}

'''

COLLECT_OLD = "    MT_LAST_HIT.store(wb_now_ms(), Relaxed);"

COLLECT_NEW = r'''    MT_LAST_HIT.store(wb_now_ms(), Relaxed);

    // ★ ci_patch23：在游戏线程（本 hook 就在这里跑）采集训练伙伴分布，800ms 节流。
    // 绝不能在 HTTP / worker 线程调 Repository.Get()（会把进程搞崩）。
    {
        let now = wb_now_ms();
        let last = MT_PARTNER_AT.load(Relaxed);
        if last == 0 || now.saturating_sub(last) >= 800 {
            MT_PARTNER_AT.store(now, Relaxed);
            if let Some(snap) = mt_collect_partners() {
                if let Ok(mut g) = MT_PARTNER_DIST.lock() {
                    *g = Some(snap);
                }
            }
        }
    }'''

DECIDE_OLD = "    let decision = match matsuri_bridge::decide(&frame) {"

# HTTP /api/ai/decide 路由里的调用（12 空格缩进，没有 let decision =）
DECIDE_HTTP_OLD = """                let t0 = std::time::Instant::now();
                match matsuri_bridge::decide(&frame) {"""

DECIDE_HTTP_NEW = """                let frame = mt_fix_person_dist(frame);
                let t0 = std::time::Instant::now();
                match matsuri_bridge::decide(&frame) {"""

DECIDE_NEW = r'''    let frame = mt_fix_person_dist(frame);
    let decision = match matsuri_bridge::decide(&frame) {'''


def _fail(msg: str) -> int:
    print(f"::error::ci_patch23: {msg}")
    return 1


def main() -> int:
    s = open(PATH, encoding="utf-8").read()
    before = len(s)

    if s.count(HELPER_ANCHOR) != 1:
        return _fail(f"MT_SUPPRESS_WEIGHT anchor count={s.count(HELPER_ANCHOR)}")
    s = s.replace(HELPER_ANCHOR, HELPER_ANCHOR + "\n" + HELPER, 1)

    if s.count(COLLECT_OLD) != 1:
        return _fail(f"MT_LAST_HIT anchor count={s.count(COLLECT_OLD)}")
    s = s.replace(COLLECT_OLD, COLLECT_NEW, 1)

    cnt = s.count(DECIDE_OLD)
    if cnt < 1:
        return _fail(f"decide() anchor count={cnt}")
    print(f"  decide() anchor: {cnt} 处")
    s = s.replace(DECIDE_OLD, DECIDE_NEW)

    cnt_http = s.count(DECIDE_HTTP_OLD)
    if cnt_http < 1:
        return _fail(f"decide() http anchor count={cnt_http}")
    print(f"  decide() http anchor: {cnt_http} 处")
    s = s.replace(DECIDE_HTTP_OLD, DECIDE_HTTP_NEW)

    open(PATH, "w", encoding="utf-8").write(s)
    print(f"patched {PATH}: {before} -> {len(s)} bytes")

    for needle in (
        "fn mt_collect_partners",
        "fn mt_fix_person_dist",
        "partner_dist #",
        "mt_fix_person_dist(frame)",
    ):
        hits = sum(1 for line in s.splitlines() if needle in line)
        print(f"  {needle}: {hits}")
        if hits == 0:
            return _fail(f"补丁后仍缺 {needle}")

    print("ci_patch23: all anchors ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())