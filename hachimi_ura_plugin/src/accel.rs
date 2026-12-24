//! ===== 加速五件套开关（accel，默认关）=====
//!
//! 端点（端口仍 18765，不增不减；18766 不动）：
//!   GET /accel-on     开启：应用官方设置 + 武装剧情/比赛官方跳过路径
//!   GET /accel-off    关闭：停用跳过路径 + 还原开启前的设置快照
//!   GET /accel/status 状态（/accel-status 为别名）
//!
//! 五件套与实现口径（722 实物，见 docs/ACCEL.md）：
//!   1. 超高速跳过：ApplicationSettingSaveLoader.IsEnableSuperHighSpeedSkip=true
//!      （官方设置位 setter；同时关 IsEnableStorySkipPopup 确认弹窗）。
//!      口径冲突：722 实物中超高速会对 master 表配置的故事自动选选项
//!      （StoryManager.IsSkipChoiceOnSuperHighSpeedMode +
//!      StoryViewController.SelectChoiceOnSuperHighSpeedMode），与合并稿
//!      「到选项停 / off101=false」冲突，off101 在 722 元数据 0 命中。
//!      本模块决策点保留优先：accel 开启时拦截
//!      SelectChoiceOnSuperHighSpeedMode（不调原函数），选项留给用户。
//!      该拦截的真机行为（时间线是否正常停在选项）待验，见 status.warnings。
//!   2. 剧情跳过：武装后在 StoryViewController.UpdateView 中、时间线更新中
//!      且非剧本专属选择事件时，调用官方 StoryViewController.SkipStory()
//!      （与手动按跳过按钮同一条路；SkipStory 自身停在下一个选项
//!      StartWaitInput，不跳事件段、不伪造 ack）。每段只调一次，
//!      时间线停更（等选项）后复位，用户选完下一段再跳。
//!   3. 吃面设置位：IsSkipSingleCookDishPerformance=true +
//!      IsSkipServingPracticeForScenarioRamen=true（ObscuredBool 属性，
//!      按 ACTk 布局构造并读回校验，校验不过在 status 如实报错）。
//!   4. 比赛跳过：武装后在 RaceManagerReplayBase.UpdateModel 中，
//!      仅普通比赛（实例类名 RaceManagerReplay）且 RaceState==Race 时，
//!      调用官方 OnClickSkipButton() 一次。故事比赛
//!      （RaceManagerStoryReplay，中途有 PauseRaceForChoice 决策点）
//!      明确排除；结算跳过不自动（留手动确认）。
//!   5. 帧率/画质：GameFrameRate=FrameRate60(1) + GameQuality=Light(1)
//!      （官方设置位；Light 在场景切换时由游戏映射到
//!      Light_StoryRace/Light_General 等，帧率设置位消费点有限，
//!      可能需切场景/重启才生效，真机待验）。
//!
//! 红线：只调官方设置与官方跳过入口；不跳事件段、不伪造 ack、
//! 不改请求、不自动选选项/不自动代玩，决策点一律保留给用户。
//! 设置改动走属性 setter + ForceSave（Obscured 存档禁止裸内存写），
//! 开启前快照、关闭时还原。全部动作默认关，未真机验证，别用主号。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Mutex;

/// 编译产物哨兵：CI 在 .so 中检查，确认 accel 模块真被链入。
#[no_mangle]
pub static URA_ACCEL_MARKER: [u8; 12] = *b"ura_accel_v1";

static ENABLED: AtomicBool = AtomicBool::new(false);
/// 0=无待办 1=待应用开启设置 2=待还原关闭设置（主线程回调消费）
static PENDING: AtomicU8 = AtomicU8::new(0);
static SETTINGS_APPLIED: AtomicBool = AtomicBool::new(false);

static STORY_SKIPS: AtomicU64 = AtomicU64::new(0);
static RACE_SKIPS: AtomicU64 = AtomicU64::new(0);
static CHOICE_AUTO_BLOCKED: AtomicU64 = AtomicU64::new(0);

// 解析到的方法地址（0=未解析；解析失败一律 fail-closed，不猜偏移）
static SKIP_STORY_ADDR: AtomicUsize = AtomicUsize::new(0);
static IS_UPDATE_TIMELINE_ADDR: AtomicUsize = AtomicUsize::new(0);
static GET_STORY_PROXY_ADDR: AtomicUsize = AtomicUsize::new(0);
static UNIQUE_SELECT_ADDR: AtomicUsize = AtomicUsize::new(0);
static RACE_STATE_ADDR: AtomicUsize = AtomicUsize::new(0);
static RACE_SKIP_CLICK_ADDR: AtomicUsize = AtomicUsize::new(0);

// hook 安装标记（可重试：失败不 latch，下次 init_once 再试）
static HOOK_STORY_UPDATE: AtomicBool = AtomicBool::new(false);
static HOOK_SELECT_CHOICE: AtomicBool = AtomicBool::new(false);
static HOOK_RACE_UPDATE: AtomicBool = AtomicBool::new(false);

// 每段/每场只跳一次的实例标记
static LAST_STORY_INSTANCE: AtomicUsize = AtomicUsize::new(0);
static STORY_SEGMENT_DONE: AtomicBool = AtomicBool::new(false);
static LAST_RACE_INSTANCE: AtomicUsize = AtomicUsize::new(0);
static RACE_SKIP_DONE: AtomicBool = AtomicBool::new(false);
static IN_HOOK: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Settings {
    super_high_speed: bool,
    story_skip_popup: bool,
    cook_skip: bool,
    ramen_skip: bool,
    game_frame_rate: i32,
    game_quality: i32,
}

struct Status {
    snapshot: Option<Settings>,
    current: Option<Settings>,
    last_error: &'static str,
    apply_count: u64,
    restore_count: u64,
}

static STATUS: Mutex<Status> = Mutex::new(Status {
    snapshot: None,
    current: None,
    last_error: "",
    apply_count: 0,
    restore_count: 0,
});

fn set_error(code: &'static str) {
    if let Ok(mut s) = STATUS.lock() {
        s.last_error = code;
    }
    unsafe {
        super::set_hook_status("accel", code);
    }
}

// ---------------------------------------------------------------------------
// IL2CPP 解析小工具（按名解析，不硬编码 RVA/偏移）
// ---------------------------------------------------------------------------

unsafe fn resolve_class(namespace: &str, name: &str) -> *mut c_void {
    let image = super::get_image();
    if image.is_null() {
        return std::ptr::null_mut();
    }
    let class = super::find_class(
        image,
        super::to_cstr(namespace).as_ptr(),
        super::to_cstr(name).as_ptr(),
    );
    if !class.is_null() {
        return class;
    }
    super::find_class_by_short_name(image, name)
}

unsafe fn resolve_method(class: *mut c_void, name: &str, param_count: i32) -> usize {
    if class.is_null() || super::API.is_null() {
        return 0;
    }
    match (*super::API).il2cpp_get_method_addr_fn {
        Some(f) => f(class as usize, super::to_cstr(name).as_ptr(), param_count),
        None => 0,
    }
}

unsafe fn resolve_and_store(
    slot: &AtomicUsize,
    namespace: &str,
    class_name: &str,
    method: &str,
    param_count: i32,
) -> usize {
    let existing = slot.load(Ordering::Acquire);
    if existing != 0 {
        return existing;
    }
    let class = resolve_class(namespace, class_name);
    let addr = resolve_method(class, method, param_count);
    if addr != 0 {
        slot.store(addr, Ordering::Release);
    }
    addr
}

// ---------------------------------------------------------------------------
// ObscuredBool（ACTk 布局：key 字节@0 + hidden i32@4 + fake@8 +
// fakeActive@9 + inited@10，共 12 字节；以 16 字节寄存器对传递，
// AAPCS 下与 12 字节结构体同走 x 寄存器对，读回校验兜底）
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct ObscuredBoolBlob {
    words: [u64; 2],
}

fn obscured_bool_blob(value: bool) -> ObscuredBoolBlob {
    let key: u8 = 0xA7;
    let hidden: i32 = (value as i32) ^ (key as i32);
    let mut bytes = [0u8; 16];
    bytes[0] = key;
    bytes[4..8].copy_from_slice(&hidden.to_le_bytes());
    bytes[8] = value as u8; // fakeValue
    bytes[9] = 1; // fakeValueActive
    bytes[10] = 1; // inited
    ObscuredBoolBlob {
        words: [
            u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
        ],
    }
}

fn obscured_bool_value(blob: ObscuredBoolBlob) -> bool {
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&blob.words[0].to_le_bytes());
    bytes[8..16].copy_from_slice(&blob.words[1].to_le_bytes());
    let key = bytes[0] as i32;
    let hidden = i32::from_le_bytes(bytes[4..8].try_into().unwrap());
    (hidden ^ key) != 0
}

// ---------------------------------------------------------------------------
// 设置读写（主线程回调内执行；走官方 setter + ForceSave）
// ---------------------------------------------------------------------------

unsafe fn save_loader() -> *mut c_void {
    // SaveDataManager : MonoSingleton<SaveDataManager>，SaveLoader 属性
    // 返回 ApplicationSettingSaveLoader。三路取实例，任一成功即可。
    let class = resolve_class("Gallop", "SaveDataManager");
    if class.is_null() {
        return std::ptr::null_mut();
    }
    let mut manager: *const c_void = super::get_singleton(class);
    if manager.is_null() {
        let get_instance = resolve_method(class, "get_Instance", 0);
        if get_instance != 0 {
            type F = unsafe extern "C" fn() -> *mut c_void;
            let f: F = std::mem::transmute(get_instance);
            manager = f();
        }
    }
    if manager.is_null() {
        if let Some(get_field) = (*super::API).il2cpp_get_field_from_name_fn {
            let field = get_field(class, super::to_cstr("_instance").as_ptr());
            if !field.is_null() {
                if let Some(get_static) = (*super::API).il2cpp_get_static_field_value_fn {
                    let mut value: *mut c_void = std::ptr::null_mut();
                    get_static(field, &mut value as *mut *mut c_void as *mut c_void);
                    manager = value;
                }
            }
        }
    }
    if manager.is_null() {
        return std::ptr::null_mut();
    }
    let get_loader = resolve_method(class, "get_SaveLoader", 0);
    if get_loader != 0 {
        type F = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let f: F = std::mem::transmute(get_loader);
        let loader = f(manager as *mut c_void);
        if !loader.is_null() {
            return loader;
        }
    }
    // 字段名实物拼写为 _applicationSettingSaveLoder（少一个 a）
    super::read_field_ptr(manager, class, "_applicationSettingSaveLoder") as *mut c_void
}

struct LoaderMethods {
    get_super: usize,
    set_super: usize,
    get_popup: usize,
    set_popup: usize,
    get_cook: usize,
    set_cook: usize,
    get_ramen: usize,
    set_ramen: usize,
    get_frame_rate: usize,
    set_frame_rate: usize,
    get_quality: usize,
    set_quality: usize,
    force_save: usize,
    save: usize,
}

unsafe fn loader_methods() -> Option<LoaderMethods> {
    let class = resolve_class("Gallop", "ApplicationSettingSaveLoader");
    if class.is_null() {
        return None;
    }
    let m = LoaderMethods {
        get_super: resolve_method(class, "get_IsEnableSuperHighSpeedSkip", 0),
        set_super: resolve_method(class, "set_IsEnableSuperHighSpeedSkip", 1),
        get_popup: resolve_method(class, "get_IsEnableStorySkipPopup", 0),
        set_popup: resolve_method(class, "set_IsEnableStorySkipPopup", 1),
        get_cook: resolve_method(class, "get_IsSkipSingleCookDishPerformance", 0),
        set_cook: resolve_method(class, "set_IsSkipSingleCookDishPerformance", 1),
        get_ramen: resolve_method(class, "get_IsSkipServingPracticeForScenarioRamen", 0),
        set_ramen: resolve_method(class, "set_IsSkipServingPracticeForScenarioRamen", 1),
        get_frame_rate: resolve_method(class, "get_GameFrameRate", 0),
        set_frame_rate: resolve_method(class, "set_GameFrameRate", 1),
        get_quality: resolve_method(class, "get_GameQuality", 0),
        set_quality: resolve_method(class, "set_GameQuality", 1),
        force_save: resolve_method(class, "ForceSave", 0),
        save: resolve_method(class, "Save", 0),
    };
    if m.get_super == 0
        || m.set_super == 0
        || m.get_popup == 0
        || m.set_popup == 0
        || m.get_cook == 0
        || m.set_cook == 0
        || m.get_ramen == 0
        || m.set_ramen == 0
        || m.get_frame_rate == 0
        || m.set_frame_rate == 0
        || m.get_quality == 0
        || m.set_quality == 0
    {
        return None;
    }
    Some(m)
}

unsafe fn read_settings(loader: *mut c_void, m: &LoaderMethods) -> Settings {
    type GetBool = unsafe extern "C" fn(*mut c_void) -> bool;
    type GetInt = unsafe extern "C" fn(*mut c_void) -> i32;
    type GetObscured = unsafe extern "C" fn(*mut c_void) -> ObscuredBoolBlob;
    let get_super: GetBool = std::mem::transmute(m.get_super);
    let get_popup: GetBool = std::mem::transmute(m.get_popup);
    let get_cook: GetObscured = std::mem::transmute(m.get_cook);
    let get_ramen: GetObscured = std::mem::transmute(m.get_ramen);
    let get_frame_rate: GetInt = std::mem::transmute(m.get_frame_rate);
    let get_quality: GetInt = std::mem::transmute(m.get_quality);
    Settings {
        super_high_speed: get_super(loader),
        story_skip_popup: get_popup(loader),
        cook_skip: obscured_bool_value(get_cook(loader)),
        ramen_skip: obscured_bool_value(get_ramen(loader)),
        game_frame_rate: get_frame_rate(loader),
        game_quality: get_quality(loader),
    }
}

unsafe fn write_settings(loader: *mut c_void, m: &LoaderMethods, s: &Settings) {
    type SetBool = unsafe extern "C" fn(*mut c_void, bool);
    type SetInt = unsafe extern "C" fn(*mut c_void, i32);
    type SetObscured = unsafe extern "C" fn(*mut c_void, ObscuredBoolBlob);
    let set_super: SetBool = std::mem::transmute(m.set_super);
    let set_popup: SetBool = std::mem::transmute(m.set_popup);
    let set_cook: SetObscured = std::mem::transmute(m.set_cook);
    let set_ramen: SetObscured = std::mem::transmute(m.set_ramen);
    let set_frame_rate: SetInt = std::mem::transmute(m.set_frame_rate);
    let set_quality: SetInt = std::mem::transmute(m.set_quality);
    set_super(loader, s.super_high_speed);
    set_popup(loader, s.story_skip_popup);
    set_cook(loader, obscured_bool_blob(s.cook_skip));
    set_ramen(loader, obscured_bool_blob(s.ramen_skip));
    set_frame_rate(loader, s.game_frame_rate);
    set_quality(loader, s.game_quality);
    // 落盘：ForceSave 优先，Save 兜底（官方路径）
    let save_addr = if m.force_save != 0 { m.force_save } else { m.save };
    if save_addr != 0 {
        type SaveFn = unsafe extern "C" fn(*mut c_void) -> bool;
        let save: SaveFn = std::mem::transmute(save_addr);
        let _ = save(loader);
    }
}

fn settings_match(a: &Settings, b: &Settings) -> bool {
    a.super_high_speed == b.super_high_speed
        && a.story_skip_popup == b.story_skip_popup
        && a.cook_skip == b.cook_skip
        && a.ramen_skip == b.ramen_skip
        && a.game_frame_rate == b.game_frame_rate
        && a.game_quality == b.game_quality
}

/// 主线程执行：应用开启设置（先快照）或还原快照。返回是否完成。
unsafe fn apply_pending_on_main_thread() {
    let action = PENDING.swap(0, Ordering::AcqRel);
    if action == 0 {
        return;
    }
    init_once();
    let loader = save_loader();
    if loader.is_null() {
        PENDING.store(action, Ordering::Release);
        set_error("save_loader_unavailable_retry_pending");
        return;
    }
    let methods = match loader_methods() {
        Some(m) => m,
        None => {
            PENDING.store(action, Ordering::Release);
            set_error("setting_methods_unresolved_retry_pending");
            return;
        }
    };
    if action == 1 {
        // 开启：先快照原始设置（已有快照不覆盖），再写五件套目标值
        let before = read_settings(loader, &methods);
        if let Ok(mut s) = STATUS.lock() {
            if s.snapshot.is_none() {
                s.snapshot = Some(before);
            }
        }
        let target = Settings {
            super_high_speed: true,
            story_skip_popup: false,
            cook_skip: true,
            ramen_skip: true,
            game_frame_rate: 1, // GraphicSettings.GameFrameRate.FrameRate60
            game_quality: 1,    // GraphicSettings.GameQuality.Light
        };
        write_settings(loader, &methods, &target);
        let after = read_settings(loader, &methods);
        let ok = settings_match(&after, &target);
        SETTINGS_APPLIED.store(ok, Ordering::Release);
        if let Ok(mut s) = STATUS.lock() {
            s.current = Some(after);
            s.apply_count += 1;
            s.last_error = if ok { "" } else { "settings_readback_mismatch" };
        }
        super::set_hook_status(
            "accel",
            if ok { "applied" } else { "applied_readback_mismatch" },
        );
    } else {
        // 关闭：还原快照；无快照则只读回现状，不乱改用户设置
        let snapshot = STATUS.lock().ok().and_then(|s| s.snapshot);
        match snapshot {
            Some(original) => {
                write_settings(loader, &methods, &original);
                let after = read_settings(loader, &methods);
                let ok = settings_match(&after, &original);
                SETTINGS_APPLIED.store(false, Ordering::Release);
                if let Ok(mut s) = STATUS.lock() {
                    s.current = Some(after);
                    s.restore_count += 1;
                    if ok {
                        s.snapshot = None;
                        s.last_error = "";
                    } else {
                        s.last_error = "restore_readback_mismatch";
                    }
                }
                super::set_hook_status(
                    "accel",
                    if ok { "restored" } else { "restore_readback_mismatch" },
                );
            }
            None => {
                let current = read_settings(loader, &methods);
                SETTINGS_APPLIED.store(false, Ordering::Release);
                if let Ok(mut s) = STATUS.lock() {
                    s.current = Some(current);
                    s.last_error = "";
                }
                super::set_hook_status("accel", "off_no_snapshot");
            }
        }
    }
}

extern "C" fn apply_cb() {
    // 主线程回调：异常绝不穿过 IL2CPP 边界
    let _ = std::panic::catch_unwind(|| unsafe {
        apply_pending_on_main_thread();
    });
}

fn schedule_apply() -> bool {
    unsafe {
        if super::API.is_null() {
            return false;
        }
        let schedule = match (*super::API).il2cpp_schedule_on_thread_fn {
            Some(f) => f,
            None => return false,
        };
        let get_main = match (*super::API).il2cpp_get_main_thread_fn {
            Some(f) => f,
            None => return false,
        };
        let main = get_main();
        if main.is_null() {
            return false;
        }
        schedule(main, apply_cb);
        true
    }
}

// ---------------------------------------------------------------------------
// 官方跳过路径 hooks（默认关；ENABLED=false 时全部透传原函数）
// ---------------------------------------------------------------------------

extern "C" fn story_update_hook(this: *mut c_void) {
    unsafe {
        let trampoline = super::interceptor_get_trampoline(story_update_hook as usize);
        if trampoline != 0 {
            type F = unsafe extern "C" fn(*mut c_void);
            let original: F = std::mem::transmute(trampoline);
            original(this);
        }
        if !ENABLED.load(Ordering::Acquire) || this.is_null() {
            return;
        }
        if IN_HOOK.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            story_maybe_skip(this);
        }));
        IN_HOOK.store(false, Ordering::Release);
    }
}

unsafe fn story_maybe_skip(this: *mut c_void) {
    let instance = this as usize;
    if LAST_STORY_INSTANCE.swap(instance, Ordering::AcqRel) != instance {
        STORY_SEGMENT_DONE.store(false, Ordering::Release);
    }
    let is_update_addr = IS_UPDATE_TIMELINE_ADDR.load(Ordering::Acquire);
    let skip_addr = SKIP_STORY_ADDR.load(Ordering::Acquire);
    if is_update_addr == 0 || skip_addr == 0 {
        return; // fail-closed：解析不到就不跳
    }
    type GetBool = unsafe extern "C" fn(*mut c_void) -> bool;
    let is_update: GetBool = std::mem::transmute(is_update_addr);
    if !is_update(this) {
        // 时间线停更（等选项/等输入）：复位，下一段可再跳
        STORY_SEGMENT_DONE.store(false, Ordering::Release);
        return;
    }
    if STORY_SEGMENT_DONE.load(Ordering::Acquire) {
        return;
    }
    // 剧本专属选择事件（拉面招揽/传奇 buff 等决策点）不跳；
    // 守卫解析不到时 fail-closed，剧情自动跳过整体停用。
    let proxy_addr = GET_STORY_PROXY_ADDR.load(Ordering::Acquire);
    let unique_addr = UNIQUE_SELECT_ADDR.load(Ordering::Acquire);
    if proxy_addr == 0 || unique_addr == 0 {
        return;
    }
    type GetPtr = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    let get_proxy: GetPtr = std::mem::transmute(proxy_addr);
    let proxy = get_proxy(this);
    if proxy.is_null() {
        return;
    }
    let is_unique: GetBool = std::mem::transmute(unique_addr);
    if is_unique(proxy) {
        return;
    }
    STORY_SEGMENT_DONE.store(true, Ordering::Release);
    STORY_SKIPS.fetch_add(1, Ordering::AcqRel);
    type SkipFn = unsafe extern "C" fn(*mut c_void);
    let skip: SkipFn = std::mem::transmute(skip_addr);
    skip(this);
}

extern "C" fn select_choice_hook(this: *mut c_void) {
    unsafe {
        if ENABLED.load(Ordering::Acquire) {
            // 决策点保留：超高速自动选选项在 accel 开启时拦截，
            // 不调原函数，选项留给用户手动选（真机行为待验）。
            CHOICE_AUTO_BLOCKED.fetch_add(1, Ordering::AcqRel);
            return;
        }
        let trampoline = super::interceptor_get_trampoline(select_choice_hook as usize);
        if trampoline != 0 {
            type F = unsafe extern "C" fn(*mut c_void);
            let original: F = std::mem::transmute(trampoline);
            original(this);
        }
    }
}

extern "C" fn race_update_hook(this: *mut c_void) {
    unsafe {
        let trampoline = super::interceptor_get_trampoline(race_update_hook as usize);
        if trampoline != 0 {
            type F = unsafe extern "C" fn(*mut c_void);
            let original: F = std::mem::transmute(trampoline);
            original(this);
        }
        if !ENABLED.load(Ordering::Acquire) || this.is_null() {
            return;
        }
        if IN_HOOK.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            race_maybe_skip(this);
        }));
        IN_HOOK.store(false, Ordering::Release);
    }
}

unsafe fn race_maybe_skip(this: *mut c_void) {
    // 仅普通比赛：故事比赛（RaceManagerStoryReplay）中途有选项决策点，排除。
    if super::get_object_class_name(this) != "RaceManagerReplay" {
        return;
    }
    let state_addr = RACE_STATE_ADDR.load(Ordering::Acquire);
    let click_addr = RACE_SKIP_CLICK_ADDR.load(Ordering::Acquire);
    if state_addr == 0 || click_addr == 0 {
        return;
    }
    type GetInt = unsafe extern "C" fn(*mut c_void) -> i32;
    let get_state: GetInt = std::mem::transmute(state_addr);
    // RaceDefine.RaceState: Null=-1 Init=0 MemberList=1 GateIn=2
    // WaitStartDash=3 Race=4 OverRun=5 ...
    if get_state(this) != 4 {
        return;
    }
    let instance = this as usize;
    if LAST_RACE_INSTANCE.load(Ordering::Acquire) == instance
        && RACE_SKIP_DONE.load(Ordering::Acquire)
    {
        return;
    }
    LAST_RACE_INSTANCE.store(instance, Ordering::Release);
    RACE_SKIP_DONE.store(true, Ordering::Release);
    RACE_SKIPS.fetch_add(1, Ordering::AcqRel);
    type ClickFn = unsafe extern "C" fn(*mut c_void);
    let click: ClickFn = std::mem::transmute(click_addr);
    click(this);
}

// ---------------------------------------------------------------------------
// 安装（幂等可重试；解析失败不 latch）
// ---------------------------------------------------------------------------

pub fn init_once() {
    unsafe {
        if super::API.is_null() || (*super::API).interceptor == 0 {
            return;
        }
        // 先解析被调用方法（hook 本体 fail-closed 依赖这些地址）
        resolve_and_store(
            &SKIP_STORY_ADDR,
            "Gallop",
            "StoryViewController",
            "SkipStory",
            0,
        );
        resolve_and_store(
            &IS_UPDATE_TIMELINE_ADDR,
            "Gallop",
            "StoryViewController",
            "get_IsUpdateTimeline",
            0,
        );
        resolve_and_store(
            &GET_STORY_PROXY_ADDR,
            "Gallop",
            "StoryViewController",
            "get_AutoPlayProxy",
            0,
        );
        // 嵌套类 StoryViewController.StoryViewProxy
        if UNIQUE_SELECT_ADDR.load(Ordering::Acquire) == 0 {
            let image = super::get_image();
            if !image.is_null() {
                let proxy_class =
                    super::find_class_by_short_name(image, "StoryViewController/StoryViewProxy");
                let addr = resolve_method(proxy_class, "GetIsScenarioUniqueSelectEvent", 0);
                if addr != 0 {
                    UNIQUE_SELECT_ADDR.store(addr, Ordering::Release);
                }
            }
        }
        resolve_and_store(&RACE_STATE_ADDR, "Gallop", "RaceManager", "get_State", 0);
        resolve_and_store(
            &RACE_SKIP_CLICK_ADDR,
            "Gallop",
            "RaceManagerReplayBase",
            "OnClickSkipButton",
            0,
        );

        if !HOOK_STORY_UPDATE.load(Ordering::Acquire) {
            let class = resolve_class("Gallop", "StoryViewController");
            let addr = resolve_method(class, "UpdateView", 0);
            if addr != 0 && super::interceptor_hook(addr, story_update_hook as usize) {
                HOOK_STORY_UPDATE.store(true, Ordering::Release);
                super::set_hook_status("accel.story_update", "hooked");
            }
        }
        if !HOOK_SELECT_CHOICE.load(Ordering::Acquire) {
            let class = resolve_class("Gallop", "StoryViewController");
            let addr = resolve_method(class, "SelectChoiceOnSuperHighSpeedMode", 0);
            if addr != 0 && super::interceptor_hook(addr, select_choice_hook as usize) {
                HOOK_SELECT_CHOICE.store(true, Ordering::Release);
                super::set_hook_status("accel.select_choice_guard", "hooked");
            }
        }
        if !HOOK_RACE_UPDATE.load(Ordering::Acquire) {
            let class = resolve_class("Gallop", "RaceManagerReplayBase");
            let addr = resolve_method(class, "UpdateModel", 0);
            if addr != 0 && super::interceptor_hook(addr, race_update_hook as usize) {
                HOOK_RACE_UPDATE.store(true, Ordering::Release);
                super::set_hook_status("accel.race_update", "hooked");
            }
        }

        // 有待办设置且游戏已初始化：补投递主线程回调
        if PENDING.load(Ordering::Acquire) != 0
            && super::GAME_INITIALIZED.load(Ordering::Acquire)
        {
            let _ = schedule_apply();
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP dispatch（18765 既有端口；HTTP 线程只翻开关+投递，不碰 IL2CPP）
// ---------------------------------------------------------------------------

fn settings_json(s: &Option<Settings>) -> String {
    match s {
        Some(v) => format!(
            r#"{{"super_high_speed":{},"story_skip_popup":{},"cook_skip":{},"ramen_skip":{},"game_frame_rate":{},"game_quality":{}}}"#,
            v.super_high_speed,
            v.story_skip_popup,
            v.cook_skip,
            v.ramen_skip,
            v.game_frame_rate,
            v.game_quality
        ),
        None => "null".to_string(),
    }
}

pub fn status_json() -> String {
    let (snapshot, current, last_error, apply_count, restore_count) = match STATUS.lock() {
        Ok(s) => (s.snapshot, s.current, s.last_error, s.apply_count, s.restore_count),
        Err(_) => (None, None, "status_lock_poisoned", 0, 0),
    };
    format!(
        concat!(
            r#"{{"ok":true,"feature":"accel","enabled":{},"settings_applied":{},"pending":{},"#,
            r#""snapshot_taken":{},"snapshot":{},"current":{},"#,
            r#""hooks":{{"story_update":{},"select_choice_guard":{},"race_update":{}}},"#,
            r#""resolved":{{"skip_story":{},"is_update_timeline":{},"story_proxy":{},"unique_select_guard":{},"race_state":{},"race_skip_click":{}}},"#,
            r#""counters":{{"story_skips":{},"race_skips":{},"choice_auto_blocked":{},"apply_count":{},"restore_count":{}}},"#,
            r#""last_error":"{}","#,
            r#""warnings":["super_high_speed_auto_choice_conflict_choice_guard_on_device_unverified","#,
            r#""off101_unverified_in_722_metadata","frame_rate_setting_may_need_scene_switch_or_restart","#,
            r#""story_race_excluded_from_race_skip","result_skip_stays_manual","not_device_verified_do_not_use_main_account"],"#,
            r#""usage":"GET /accel-on|/accel-off|/accel/status (default off)"}}"#
        ),
        ENABLED.load(Ordering::Acquire),
        SETTINGS_APPLIED.load(Ordering::Acquire),
        PENDING.load(Ordering::Acquire),
        snapshot.is_some(),
        settings_json(&snapshot),
        settings_json(&current),
        HOOK_STORY_UPDATE.load(Ordering::Acquire),
        HOOK_SELECT_CHOICE.load(Ordering::Acquire),
        HOOK_RACE_UPDATE.load(Ordering::Acquire),
        SKIP_STORY_ADDR.load(Ordering::Acquire) != 0,
        IS_UPDATE_TIMELINE_ADDR.load(Ordering::Acquire) != 0,
        GET_STORY_PROXY_ADDR.load(Ordering::Acquire) != 0,
        UNIQUE_SELECT_ADDR.load(Ordering::Acquire) != 0,
        RACE_STATE_ADDR.load(Ordering::Acquire) != 0,
        RACE_SKIP_CLICK_ADDR.load(Ordering::Acquire) != 0,
        STORY_SKIPS.load(Ordering::Acquire),
        RACE_SKIPS.load(Ordering::Acquire),
        CHOICE_AUTO_BLOCKED.load(Ordering::Acquire),
        apply_count,
        restore_count,
        last_error,
    )
}

pub fn dispatch(path: &str, _full_uri: &str) -> Option<String> {
    match path {
        "/accel-on" => {
            ENABLED.store(true, Ordering::Release);
            PENDING.store(1, Ordering::Release);
            if unsafe { super::GAME_INITIALIZED.load(Ordering::Acquire) } {
                init_once();
                if !schedule_apply() {
                    set_error("schedule_on_main_thread_unavailable");
                }
            }
            Some(status_json())
        }
        "/accel-off" => {
            ENABLED.store(false, Ordering::Release);
            PENDING.store(2, Ordering::Release);
            if unsafe { super::GAME_INITIALIZED.load(Ordering::Acquire) } {
                if !schedule_apply() {
                    set_error("schedule_on_main_thread_unavailable");
                }
            }
            Some(status_json())
        }
        "/accel/status" | "/accel-status" => Some(status_json()),
        _ => None,
    }
}
