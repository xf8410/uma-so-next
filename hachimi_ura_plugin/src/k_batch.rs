//! K 批次数据面：继承 / 因子 / 落盘 / 内省 / 运行时 hook。
//!
//! 来源：`uma-shiyanshi/hlpatch@v3.28.2-recovery.3`（2026-10-04，229 条路由）。
//! 该 tag 不在任何分支历史里，是这批功能唯一的载体，所以整段搬过来独立成模块，
//! 与 3.30 主线隔离：模块内同名函数不会和 crate 根的实现互相覆盖。
//!
//! 未移植（有意）：
//! - AI 侧 `/api/ai/ramen/*`、`/autoplay/*`、`/offline_auto/*`：已由 omakase + matsuri_bridge 取代
//! - 画面映射 `/api/frame`、`/api/frame_toggle`、`/api/touch`：直写 socket，且依赖 3.28 的 mirror 静态量
//! - 抓包写入队列（raw_writer）：3.30 有自己的 sniff 管线，不重复造
//!
//! 路由由 `dispatch()` 统一分发，lib.rs 里只加一个分支，不动既有代码。

#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]
#![allow(unused_variables)]
#![allow(unused_mut)]
#![allow(unused_imports)]
#![allow(dead_code)]

use crate::*;
use std::ffi::{c_char, c_void, CStr, CString};
use std::io::Write;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;

// 3.30 基线的 sniff hook 地址不叫这个名字；K 批次的 /api/hook/install 走这里时
// 地址为 0，安装会返回失败而不是装错位置。
#[allow(dead_code)]
static UNITY_COMPLETE_ADDR: usize = 0;

// ===== Unified observation endpoint A-stage =====
// The index is built once per game process. Addresses are stored as usize so the
// synchronized state never contains raw pointers shared between threads.
#[derive(Clone)]
struct MethodIndexEntry {
    method_info: usize,
    method_pointer: usize,
    namespace: String,
    declaring_type: String,
    method_name: String,
    return_type: String,
    parameter_names: Vec<Option<String>>,
    parameter_types: Vec<String>,
    flags: u32,
}

struct MethodIndexState {
    status: &'static str,
    error: String,
    entries: Vec<MethodIndexEntry>,
    image_class_count: u32,
    indexed_class_count: u32,
    indexed_method_count: usize,
    null_method_pointer_count: usize,
    duplicate_method_pointer_count: usize,
    generation: u64,
    started_at_ms: u64,
    heartbeat_at_ms: u64,
    worker_active: bool,
}

static METHOD_INDEX: Mutex<MethodIndexState> = Mutex::new(MethodIndexState {
    status: "empty",
    error: String::new(),
    entries: Vec::new(),
    image_class_count: 0,
    indexed_class_count: 0,
    indexed_method_count: 0,
    null_method_pointer_count: 0,
    duplicate_method_pointer_count: 0,
    generation: 0,
    started_at_ms: 0,
    heartbeat_at_ms: 0,
    worker_active: false,
});

fn method_index_now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_millis() as u64
}

fn percent_decode_component(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err("incomplete_percent_escape".to_string());
                }
                let hex = &input[index + 1..index + 3];
                let value = u8::from_str_radix(hex, 16)
                    .map_err(|_| "invalid_percent_escape".to_string())?;
                output.push(value);
                index += 3;
            }
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            value => {
                output.push(value);
                index += 1;
            }
        }
    }
    String::from_utf8(output).map_err(|_| "query_not_utf8".to_string())
}

fn parse_request_uri(request: &str) -> Result<String, String> {
    let line = request.lines().next().ok_or_else(|| "missing_request_line".to_string())?;
    let mut parts = line.split_whitespace();
    let method = parts.next().ok_or_else(|| "missing_http_method".to_string())?;
    let uri = parts.next().ok_or_else(|| "missing_request_uri".to_string())?;
    let version = parts.next().ok_or_else(|| "missing_http_version".to_string())?;
    if method.is_empty() || !version.starts_with("HTTP/") || parts.next().is_some() {
        return Err("invalid_request_line".to_string());
    }
    Ok(uri.to_string())
}

fn parse_query_pairs(uri: &str) -> Result<Vec<(String, String)>, String> {
    let query = match uri.split_once('?') {
        Some((_, value)) => value.split('#').next().unwrap_or(""),
        None => return Ok(Vec::new()),
    };
    let mut pairs = Vec::new();
    for item in query.split('&') {
        if item.is_empty() { continue; }
        let (raw_key, raw_value) = item.split_once('=').unwrap_or((item, ""));
        pairs.push((percent_decode_component(raw_key)?, percent_decode_component(raw_value)?));
    }
    Ok(pairs)
}

fn query_pair(pairs: &[(String, String)], name: &str) -> String {
    pairs.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()).unwrap_or_default()
}

fn parse_address(value: &str) -> Option<usize> {
    let trimmed = value.trim();
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        usize::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<usize>().ok()
    }
}

unsafe fn il2cpp_c_string(pointer: *const c_char) -> String {
    if pointer.is_null() { String::new() } else { CStr::from_ptr(pointer).to_string_lossy().into_owned() }
}

unsafe fn class_full_declaring_name(class: *mut c_void) -> String {
    if class.is_null() { return String::new(); }
    let get_name_ptr = resolve_il2cpp_symbol("il2cpp_class_get_name");
    let get_namespace_ptr = resolve_il2cpp_symbol("il2cpp_class_get_namespace");
    let get_declaring_ptr = resolve_il2cpp_symbol("il2cpp_class_get_declaring_type");
    if get_name_ptr.is_null() || get_namespace_ptr.is_null() || get_declaring_ptr.is_null() {
        return String::new();
    }
    let get_name: unsafe extern "C" fn(*mut c_void) -> *const c_char = std::mem::transmute(get_name_ptr);
    let get_namespace: unsafe extern "C" fn(*mut c_void) -> *const c_char = std::mem::transmute(get_namespace_ptr);
    let get_declaring: unsafe extern "C" fn(*mut c_void) -> *mut c_void = std::mem::transmute(get_declaring_ptr);
    let mut names = Vec::new();
    let mut current = class;
    let mut namespace = String::new();
    for _ in 0..64 {
        if current.is_null() { break; }
        names.push(il2cpp_c_string(get_name(current)));
        namespace = il2cpp_c_string(get_namespace(current));
        current = get_declaring(current);
    }
    names.reverse();
    let chain = names.join("/");
    if namespace.is_empty() { chain } else { format!("{}.{}", namespace, chain) }
}

unsafe fn find_class_by_full_declaring_name(requested: &str) -> *mut c_void {
    let image = get_image();
    if image.is_null() || requested.is_empty() { return ptr::null_mut(); }
    let (namespace, type_chain) = match requested.split_once('.') {
        Some((namespace, rest)) => (namespace, rest),
        None => ("", requested),
    };
    let mut names = type_chain.split('/');
    let outer = match names.next() { Some(value) if !value.is_empty() => value, _ => return ptr::null_mut() };
    let mut class = find_class(image, to_cstr(namespace).as_ptr(), to_cstr(outer).as_ptr());
    if class.is_null() { return ptr::null_mut(); }
    let nested_ptr = resolve_il2cpp_symbol("il2cpp_class_get_nested_types");
    let name_ptr = resolve_il2cpp_symbol("il2cpp_class_get_name");
    if names.clone().next().is_some() && (nested_ptr.is_null() || name_ptr.is_null()) { return ptr::null_mut(); }
    let get_nested: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void = std::mem::transmute(nested_ptr);
    let get_name: unsafe extern "C" fn(*mut c_void) -> *const c_char = std::mem::transmute(name_ptr);
    for requested_nested in names {
        let mut iterator = ptr::null_mut();
        let mut found: *mut c_void = ptr::null_mut();
        loop {
            let candidate = get_nested(class, &mut iterator);
            if candidate.is_null() { break; }
            if il2cpp_c_string(get_name(candidate)) == requested_nested {
                if !found.is_null() { return ptr::null_mut(); }
                found = candidate;
            }
        }
        if found.is_null() { return ptr::null_mut(); }
        class = found;
    }
    class
}

unsafe fn build_method_index(generation: u64) -> Result<Vec<MethodIndexEntry>, String> {
    let image = get_image();
    if image.is_null() { return Err("image_null".to_string()); }
    let symbols = [
        "il2cpp_image_get_class_count", "il2cpp_image_get_class", "il2cpp_class_get_methods",
        "il2cpp_method_get_name", "il2cpp_method_get_param_count", "il2cpp_method_get_param",
        "il2cpp_method_get_param_name", "il2cpp_method_get_return_type", "il2cpp_type_get_name",
        "il2cpp_method_get_flags", "il2cpp_method_get_class",
    ];
    let resolved: Vec<*mut c_void> = symbols.iter().map(|name| resolve_il2cpp_symbol(name)).collect();
    if let Some(index) = resolved.iter().position(|value| value.is_null()) {
        return Err(format!("missing_symbol:{}", symbols[index]));
    }
    let get_class_count: FnImageGetClassCount = std::mem::transmute(resolved[0]);
    let get_class: FnImageGetClass = std::mem::transmute(resolved[1]);
    let get_methods: FnClassGetMethods = std::mem::transmute(resolved[2]);
    let get_method_name: FnMethodGetName = std::mem::transmute(resolved[3]);
    let get_param_count: unsafe extern "C" fn(*const c_void) -> u32 = std::mem::transmute(resolved[4]);
    let get_param: unsafe extern "C" fn(*const c_void, u32) -> *const c_void = std::mem::transmute(resolved[5]);
    let get_param_name: unsafe extern "C" fn(*const c_void, u32) -> *const c_char = std::mem::transmute(resolved[6]);
    let get_return_type: unsafe extern "C" fn(*const c_void) -> *const c_void = std::mem::transmute(resolved[7]);
    let get_type_name: unsafe extern "C" fn(*const c_void) -> *const c_char = std::mem::transmute(resolved[8]);
    let get_flags: unsafe extern "C" fn(*const c_void, *mut u32) -> u32 = std::mem::transmute(resolved[9]);
    let get_method_class: unsafe extern "C" fn(*const c_void) -> *mut c_void = std::mem::transmute(resolved[10]);
    let mut entries = Vec::new();
    let class_count = get_class_count(image);
    {
        let mut state = METHOD_INDEX.lock().unwrap_or_else(|error| error.into_inner());
        if state.generation != generation { return Err("method_index_generation_superseded".to_string()); }
        state.image_class_count = class_count;
        state.heartbeat_at_ms = method_index_now_ms();
    }
    for class_index in 0..class_count {
        if class_index % 32 == 0 {
            let now = method_index_now_ms();
            let mut state = METHOD_INDEX.lock().unwrap_or_else(|error| error.into_inner());
            if state.generation != generation { return Err("method_index_generation_superseded".to_string()); }
            if now.saturating_sub(state.started_at_ms) > 180_000 { return Err("method_index_build_timeout".to_string()); }
            state.indexed_class_count = class_index;
            state.indexed_method_count = entries.len();
            state.heartbeat_at_ms = now;
        }
        let class = get_class(image, class_index);
        if class.is_null() { continue; }
        let mut iterator = ptr::null_mut();
        loop {
            let method_info = get_methods(class, &mut iterator);
            if method_info.is_null() { break; }
            let declaring_class = get_method_class(method_info);
            let declaring_type = class_full_declaring_name(declaring_class);
            let namespace = declaring_type.split_once('.').map(|(value, _)| value.to_string()).unwrap_or_default();
            let parameter_count = get_param_count(method_info);
            let mut parameter_names = Vec::with_capacity(parameter_count as usize);
            let mut parameter_types = Vec::with_capacity(parameter_count as usize);
            for parameter_index in 0..parameter_count {
                let parameter_type = get_param(method_info, parameter_index);
                parameter_types.push(if parameter_type.is_null() { "unresolved".to_string() } else { il2cpp_c_string(get_type_name(parameter_type)) });
                let parameter_name = il2cpp_c_string(get_param_name(method_info, parameter_index));
                parameter_names.push(if parameter_name.is_empty() { None } else { Some(parameter_name) });
            }
            let return_type_pointer = get_return_type(method_info);
            let return_type = if return_type_pointer.is_null() { "unresolved".to_string() } else { il2cpp_c_string(get_type_name(return_type_pointer)) };
            let mut iflags = 0u32;
            let flags = get_flags(method_info, &mut iflags);
            let method_pointer = if is_readable_range(method_info as usize, std::mem::size_of::<usize>()) {
                std::ptr::read_unaligned::<usize>(method_info as *const usize)
            } else { 0 };
            entries.push(MethodIndexEntry {
                method_info: method_info as usize,
                method_pointer,
                namespace,
                declaring_type,
                method_name: il2cpp_c_string(get_method_name(method_info)),
                return_type,
                parameter_names,
                parameter_types,
                flags,
            });
        }
    }
    entries.sort_by(|left, right| left.method_pointer.cmp(&right.method_pointer).then(left.method_info.cmp(&right.method_info)));
    Ok(entries)
}

unsafe fn ensure_method_index() -> Result<(), String> {
    let generation;
    {
        let mut state = METHOD_INDEX.lock().unwrap_or_else(|error| error.into_inner());
        match state.status {
            "ready" => return Ok(()),
            "building" => return Err("method_index_building".to_string()),
            "failed" => return Err(if state.error.is_empty() { "method_index_failed".to_string() } else { state.error.clone() }),
            _ => {}
        }
        state.generation = state.generation.saturating_add(1);
        generation = state.generation;
        state.status = "building";
        state.error.clear();
        state.entries.clear();
        state.image_class_count = 0;
        state.indexed_class_count = 0;
        state.indexed_method_count = 0;
        state.started_at_ms = method_index_now_ms();
        state.heartbeat_at_ms = state.started_at_ms;
        state.worker_active = true;
    }
    let spawn = std::thread::Builder::new()
        .name(format!("hlpatch-method-index-{}", generation))
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                build_method_index(generation)
            })).map_err(|_| "method_index_worker_panic".to_string()).and_then(|value| value);
            let mut state = METHOD_INDEX.lock().unwrap_or_else(|error| error.into_inner());
            if state.generation != generation { return; }
            state.worker_active = false;
            state.heartbeat_at_ms = method_index_now_ms();
            match result {
                Ok(entries) => {
                    let null_count = entries.iter().filter(|entry| entry.method_pointer == 0).count();
                    let mut duplicate_count = 0usize;
                    let mut previous = 0usize;
                    for entry in entries.iter().filter(|entry| entry.method_pointer != 0) {
                        if entry.method_pointer == previous { duplicate_count += 1; }
                        previous = entry.method_pointer;
                    }
                    state.indexed_class_count = state.image_class_count;
                    state.indexed_method_count = entries.len();
                    state.null_method_pointer_count = null_count;
                    state.duplicate_method_pointer_count = duplicate_count;
                    state.entries = entries;
                    state.error.clear();
                    state.status = "ready";
                }
                Err(error) => {
                    state.status = "failed";
                    state.error = error;
                }
            }
        });
    if let Err(error) = spawn {
        let mut state = METHOD_INDEX.lock().unwrap_or_else(|poison| poison.into_inner());
        if state.generation == generation {
            state.worker_active = false;
            state.status = "failed";
            state.error = format!("method_index_spawn_failed:{}", error);
        }
        return Err("method_index_spawn_failed".to_string());
    }
    let watchdog_generation = generation;
    let watchdog = std::thread::Builder::new()
        .name(format!("hlpatch-method-index-watchdog-{}", watchdog_generation))
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(181));
            let mut state = METHOD_INDEX.lock().unwrap_or_else(|error| error.into_inner());
            if state.generation == watchdog_generation && state.status == "building" {
                state.generation = state.generation.saturating_add(1);
                state.worker_active = false;
                state.status = "failed";
                state.error = "method_index_watchdog_timeout".to_string();
                state.heartbeat_at_ms = method_index_now_ms();
            }
        });
    if let Err(error) = watchdog {
        let mut state = METHOD_INDEX.lock().unwrap_or_else(|poison| poison.into_inner());
        if state.generation == generation {
            state.generation = state.generation.saturating_add(1);
            state.worker_active = false;
            state.status = "failed";
            state.error = format!("method_index_watchdog_spawn_failed:{}", error);
        }
        return Err("method_index_watchdog_spawn_failed".to_string());
    }
    Err("method_index_building".to_string())
}

fn method_index_status_endpoint(uri: &str) -> String {
    let retry = parse_query_pairs(uri).ok().map(|pairs| query_pair(&pairs, "retry") == "1").unwrap_or(false);
    if retry {
        let mut state = METHOD_INDEX.lock().unwrap_or_else(|error| error.into_inner());
        if state.status == "failed" && !state.worker_active {
            state.status = "empty";
            state.error.clear();
        }
    }
    if retry { let _ = unsafe { ensure_method_index() }; }
    let state = METHOD_INDEX.lock().unwrap_or_else(|error| error.into_inner());
    let now = method_index_now_ms();
    format!(r#"{{"ok":true,"status":"{}","generation":{},"worker_active":{},"started_at_ms":{},"heartbeat_at_ms":{},"heartbeat_age_ms":{},"classes_total":{},"classes_indexed":{},"methods_indexed":{},"error":{}}}"#,
        state.status, state.generation, state.worker_active, state.started_at_ms, state.heartbeat_at_ms,
        now.saturating_sub(state.heartbeat_at_ms), state.image_class_count, state.indexed_class_count,
        state.indexed_method_count, if state.error.is_empty() { "null".to_string() } else { format!("\"{}\"", json_escape(&state.error)) })
}

fn method_entry_json(entry: &MethodIndexEntry, upper_bound: Option<usize>) -> String {
    let parameters = entry.parameter_types.iter().enumerate().map(|(index, parameter_type)| {
        let name = entry.parameter_names.get(index).and_then(|value| value.as_ref())
            .map(|value| format!("\"{}\"", json_escape(value))).unwrap_or_else(|| "null".to_string());
        format!(r#"{{"index":{},"name":{},"type":"{}"}}"#, index, name, json_escape(parameter_type))
    }).collect::<Vec<_>>().join(",");
    let upper = upper_bound.map(|value| format!("\"0x{:x}\"", value)).unwrap_or_else(|| "null".to_string());
    format!(r#"{{"method_info":"0x{:x}","method_pointer":"0x{:x}","namespace":"{}","declaring_type":"{}","method":"{}","return_type":"{}","parameters":[{}],"flags":{},"static":{},"next_distinct_pointer_upper_bound":{},"boundary_kind":"upper_bound_estimate"}}"#,
        entry.method_info, entry.method_pointer, json_escape(&entry.namespace), json_escape(&entry.declaring_type),
        json_escape(&entry.method_name), json_escape(&entry.return_type), parameters, entry.flags,
        (entry.flags & 0x0010) != 0, upper)
}

unsafe fn il2cpp_method_by_addr(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) { Ok(value) => value, Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)) };
    let raw = query_pair(&pairs, "addr");
    let address = match parse_address(&raw) { Some(value) if value != 0 => value, _ => return r#"{"ok":false,"error":"invalid_or_missing_addr"}"#.to_string() };
    if let Err(error) = ensure_method_index() { return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)); }
    let state = match METHOD_INDEX.lock() { Ok(value) => value, Err(_) => return r#"{"ok":false,"error":"method_index_lock_poisoned"}"#.to_string() };
    let method_info_matches: Vec<&MethodIndexEntry> = state.entries.iter().filter(|entry| entry.method_info == address).collect();
    let exact_pointer_matches: Vec<&MethodIndexEntry> = state.entries.iter().filter(|entry| entry.method_pointer == address && entry.method_pointer != 0).collect();
    let (kind, matches): (&str, Vec<&MethodIndexEntry>) = if !method_info_matches.is_empty() {
        (if method_info_matches.len() == 1 { "exact_method_info" } else { "ambiguous" }, method_info_matches)
    } else if !exact_pointer_matches.is_empty() {
        (if exact_pointer_matches.len() == 1 { "exact_method_pointer" } else { "ambiguous" }, exact_pointer_matches)
    } else {
        let mut distinct: Vec<usize> = state.entries.iter().map(|entry| entry.method_pointer).filter(|value| *value != 0).collect();
        distinct.dedup();
        match distinct.binary_search(&address) {
            Ok(_) => ("none", Vec::new()),
            Err(position) if position > 0 && position < distinct.len() => {
                let start = distinct[position - 1];
                let candidates: Vec<&MethodIndexEntry> = state.entries.iter().filter(|entry| entry.method_pointer == start).collect();
                (if candidates.len() == 1 { "upper_bound_candidate" } else { "ambiguous" }, candidates)
            }
            _ => ("none", Vec::new()),
        }
    };
    let items = matches.iter().map(|entry| {
        let upper = state.entries.iter().map(|candidate| candidate.method_pointer).filter(|pointer| *pointer > entry.method_pointer).min();
        method_entry_json(entry, upper)
    }).collect::<Vec<_>>().join(",");
    format!(r#"{{"ok":true,"query":"0x{:x}","status":"{}","ambiguous":{},"matches":[{}],"index":{{"status":"{}","classes":{},"methods":{},"null_method_pointers":{},"duplicate_method_pointers":{}}}}}"#,
        address, kind, kind == "ambiguous", items, state.status, state.indexed_class_count,
        state.indexed_method_count, state.null_method_pointer_count, state.duplicate_method_pointer_count)
}

unsafe fn il2cpp_method_detail(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) { Ok(value) => value, Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)) };
    let namespace = query_pair(&pairs, "namespace");
    let declaring_type = query_pair(&pairs, "declaring_type");
    let method = query_pair(&pairs, "method");
    let parameter_text = query_pair(&pairs, "parameter_types");
    if declaring_type.is_empty() || method.is_empty() { return r#"{"ok":false,"error":"missing_declaring_type_or_method"}"#.to_string(); }
    let parameter_types: Vec<String> = if parameter_text.is_empty() { Vec::new() } else { parameter_text.split(',').map(|value| value.trim().to_string()).collect() };
    if let Err(error) = ensure_method_index() { return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)); }
    let state = match METHOD_INDEX.lock() { Ok(value) => value, Err(_) => return r#"{"ok":false,"error":"method_index_lock_poisoned"}"#.to_string() };
    let matches: Vec<&MethodIndexEntry> = state.entries.iter().filter(|entry| {
        (namespace.is_empty() || entry.namespace == namespace) && entry.declaring_type == declaring_type &&
        entry.method_name == method && entry.parameter_types == parameter_types
    }).collect();
    let status = if matches.is_empty() { "none" } else if matches.len() == 1 { "exact" } else { "ambiguous" };
    let items = matches.iter().map(|entry| {
        let upper = state.entries.iter().map(|candidate| candidate.method_pointer).filter(|pointer| *pointer > entry.method_pointer).min();
        method_entry_json(entry, upper)
    }).collect::<Vec<_>>().join(",");
    format!(r#"{{"ok":true,"status":"{}","ambiguous":{},"matches":[{}]}}"#, status, status == "ambiguous", items)
}

unsafe fn il2cpp_nested_types(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) { Ok(value) => value, Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)) };
    let requested = query_pair(&pairs, "type");
    if requested.is_empty() { return r#"{"ok":false,"error":"missing_type"}"#.to_string(); }
    let class = find_class_by_full_declaring_name(&requested);
    if class.is_null() { return format!(r#"{{"ok":false,"error":"class_not_found_or_ambiguous","type":"{}"}}"#, json_escape(&requested)); }
    let nested_ptr = resolve_il2cpp_symbol("il2cpp_class_get_nested_types");
    if nested_ptr.is_null() { return r#"{"ok":false,"error":"il2cpp_class_get_nested_types_unavailable"}"#.to_string(); }
    let get_nested: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void = std::mem::transmute(nested_ptr);
    let mut iterator = ptr::null_mut();
    let mut items = Vec::new();
    loop {
        let nested = get_nested(class, &mut iterator);
        if nested.is_null() { break; }
        items.push(format!(r#"{{"type":"{}","class_pointer":"0x{:x}"}}"#, json_escape(&class_full_declaring_name(nested)), nested as usize));
    }
    format!(r#"{{"ok":true,"requested":"{}","direct_only":true,"count":{},"nested_types":[{}]}}"#, json_escape(&requested), items.len(), items.join(","))
}

unsafe fn il2cpp_enum_values_capability(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) { Ok(value) => value, Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)) };
    let requested = query_pair(&pairs, "type");
    if requested.is_empty() { return r#"{\"ok\":false,\"error\":\"missing_type\"}"#.to_string(); }
    let required = ["il2cpp_class_get_fields", "il2cpp_field_get_flags", "il2cpp_field_static_get_value"];
    let available: Vec<bool> = required.iter().map(|name| !resolve_il2cpp_symbol(name).is_null()).collect();
    format!(r#"{{"ok":true,"requested":"{}","value_status":"unresolved","integer_values":null,"declaration_order_inference":false,"runtime_api":{{"il2cpp_class_get_fields":{},"il2cpp_field_get_flags":{},"il2cpp_field_static_get_value":{}}}}}"#,
        json_escape(&requested), available[0], available[1], available[2])
}

// ===== Unified observation persistent storage B-stage =====
static STORAGE_SESSION_ID: Mutex<Option<String>> = Mutex::new(None);
static STORAGE_LAST_FLUSH_MS: AtomicU64 = AtomicU64::new(0);
static STORAGE_LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn storage_set_error(error: &str) {
    if let Ok(mut value) = STORAGE_LAST_ERROR.lock() {
        *value = Some(error.to_string());
    }
}

fn storage_clear_error() {
    if let Ok(mut value) = STORAGE_LAST_ERROR.lock() { *value = None; }
}


// 全局观测记录先追加到当前会话的NDJSON，再允许调用方更新内存索引。
// 每行以换行符作为完整提交边界；读取方不得把无换行的尾部当作完整记录。
static GLOBAL_OBSERVATION_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static GLOBAL_OBSERVATION_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn append_global_observation(
    observation_type: &str,
    completeness: &str,
    payload_json: &str,
    critical: bool,
) -> Result<(String, u64, u64), String> {
    let _write_guard = GLOBAL_OBSERVATION_WRITE_LOCK
        .lock().map_err(|_| "global_observation_write_lock_poisoned".to_string())?;
    let session_id = ensure_observation_session()?;
    let sequence = GLOBAL_OBSERVATION_SEQUENCE.fetch_add(1, Ordering::SeqCst).saturating_add(1);
    let timestamp_ms = sniff_timestamp_ms();
    let session_directory = observation_storage_root().join("sessions").join(&session_id);
    std::fs::create_dir_all(&session_directory)
        .map_err(|error| format!("create_global_observation_dir:{}", error))?;
    let journal_path = session_directory.join("timeline.ndjson");
    let line = format!(
        r#"{{"session_id":"{}","sequence":{},"timestamp_ms":{},"type":"{}","completeness":"{}","payload":{}}}\n"#,
        json_escape(&session_id), sequence, timestamp_ms, json_escape(observation_type),
        json_escape(completeness), payload_json
    );
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&journal_path)
        .map_err(|error| format!("open_global_observation_journal:{}", error))?;
    std::io::Write::write_all(&mut file, line.as_bytes())
        .map_err(|error| format!("append_global_observation:{}", error))?;
    if critical {
        file.sync_data().map_err(|error| format!("sync_global_observation:{}", error))?;
    }
    let byte_length = file.metadata().map_err(|error| format!("stat_global_observation:{}", error))?.len();
    drop(file);
    let connection = open_observation_storage()?;
    connection.execute(
        "INSERT OR REPLACE INTO observation_files(
             session_id, relative_path, content_type, byte_length, sha256, created_at_ms
         ) VALUES(?1, 'timeline.ndjson', 'application/x-ndjson', ?2, NULL, ?3)",
        rusqlite::params![session_id, byte_length as i64, timestamp_ms as i64],
    ).map_err(|error| format!("index_global_observation:{}", error))?;
    STORAGE_LAST_FLUSH_MS.store(timestamp_ms, Ordering::Release);
    storage_clear_error();
    Ok((session_id, sequence, timestamp_ms))
}

// ===== Protocol multi-section event timeline O-stage =====
#[derive(Default)]
struct ProtocolSectionScan {
    turn_panel_paths: Vec<String>,
    event_paths: Vec<String>,
    choice_prompt_paths: Vec<String>,
    choice_result_paths: Vec<String>,
    training_paths: Vec<String>,
    choice_index: Option<i64>,
    story_id: Option<i64>,
    event_id: Option<i64>,
    decode_error: Option<String>,
}

#[derive(Clone)]
struct PendingProtocolChoice {
    request_id: u64,
    choice_index: i64,
    story_id: Option<i64>,
    event_id: Option<i64>,
    submitted_at_ms: u64,
}

static PROTOCOL_PENDING_CHOICE: Mutex<Option<PendingProtocolChoice>> = Mutex::new(None);

fn msgpack_read_u16(data: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*data.get(offset)?, *data.get(offset + 1)?]))
}
fn msgpack_read_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *data.get(offset)?, *data.get(offset + 1)?, *data.get(offset + 2)?, *data.get(offset + 3)?,
    ]))
}
fn msgpack_read_u64(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_be_bytes([
        *data.get(offset)?, *data.get(offset + 1)?, *data.get(offset + 2)?, *data.get(offset + 3)?,
        *data.get(offset + 4)?, *data.get(offset + 5)?, *data.get(offset + 6)?, *data.get(offset + 7)?,
    ]))
}

fn msgpack_string_at(data: &[u8], offset: &mut usize) -> Result<Option<String>, String> {
    let marker = *data.get(*offset).ok_or_else(|| "unexpected_eof_string_marker".to_string())?;
    *offset += 1;
    let length = match marker {
        0xa0..=0xbf => usize::from(marker & 0x1f),
        0xd9 => { let value = *data.get(*offset).ok_or_else(|| "unexpected_eof_str8".to_string())?; *offset += 1; usize::from(value) },
        0xda => { let value = msgpack_read_u16(data, *offset).ok_or_else(|| "unexpected_eof_str16".to_string())?; *offset += 2; usize::from(value) },
        0xdb => { let value = msgpack_read_u32(data, *offset).ok_or_else(|| "unexpected_eof_str32".to_string())?; *offset += 4; value as usize },
        _ => { *offset -= 1; return Ok(None); }
    };
    let end = offset.checked_add(length).ok_or_else(|| "string_length_overflow".to_string())?;
    let bytes = data.get(*offset..end).ok_or_else(|| "unexpected_eof_string_data".to_string())?;
    *offset = end;
    Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
}

fn protocol_classify_key(scan: &mut ProtocolSectionScan, path: &str, key: &str, integer: Option<i64>) {
    let lower = key.to_ascii_lowercase();
    let full_path = if path.is_empty() { key.to_string() } else { format!("{}.{}", path, key) };
    let push_once = |list: &mut Vec<String>, value: &str| {
        if !list.iter().any(|item| item == value) { list.push(value.to_string()); }
    };
    if lower == "choice_index" || lower == "select_index" || lower == "selected_index" {
        if let Some(value) = integer { scan.choice_index = Some(value); }
    }
    if lower == "story_id" { if let Some(value) = integer { scan.story_id = Some(value); } }
    if lower == "event_id" { if let Some(value) = integer { scan.event_id = Some(value); } }

    if lower.contains("home_info") || lower.contains("command_info") || lower == "turn" || lower.ends_with("_turn") {
        push_once(&mut scan.turn_panel_paths, &full_path);
    }
    if lower.contains("training") || lower.contains("command_info") {
        push_once(&mut scan.training_paths, &full_path);
    }
    if lower.contains("choice_result") || lower.contains("event_result") || lower.contains("select_result") {
        push_once(&mut scan.choice_result_paths, &full_path);
    }
    if lower.contains("choice") && !lower.contains("result") && lower != "choice_index" {
        push_once(&mut scan.choice_prompt_paths, &full_path);
    }
    if (lower.contains("event") || lower.contains("story")) && !lower.contains("result") {
        push_once(&mut scan.event_paths, &full_path);
    }
}

fn msgpack_walk_value(
    data: &[u8], offset: &mut usize, path: &str, scan: &mut ProtocolSectionScan, depth: usize,
) -> Result<Option<i64>, String> {
    if depth > 512 { return Err("msgpack_nesting_exceeds_512".to_string()); }
    let marker = *data.get(*offset).ok_or_else(|| "unexpected_eof_value".to_string())?;
    if marker <= 0x7f { *offset += 1; return Ok(Some(i64::from(marker))); }
    if marker >= 0xe0 { *offset += 1; return Ok(Some(i64::from(marker as i8))); }
    if matches!(marker, 0xa0..=0xbf | 0xd9 | 0xda | 0xdb) {
        let _ = msgpack_string_at(data, offset)?;
        return Ok(None);
    }
    *offset += 1;
    match marker {
        0x80..=0x8f => {
            let count = usize::from(marker & 0x0f);
            msgpack_walk_map(data, offset, path, scan, depth + 1, count)?;
        }
        0x90..=0x9f => {
            let count = usize::from(marker & 0x0f);
            for index in 0..count {
                let child = format!("{}[{}]", path, index);
                msgpack_walk_value(data, offset, &child, scan, depth + 1)?;
            }
        }
        0xc0 | 0xc2 | 0xc3 => {}
        0xc4 => { let n = usize::from(*data.get(*offset).ok_or_else(|| "unexpected_eof_bin8".to_string())?); *offset += 1; *offset = offset.checked_add(n).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_bin8_data".to_string())?; }
        0xc5 => { let n = usize::from(msgpack_read_u16(data, *offset).ok_or_else(|| "unexpected_eof_bin16".to_string())?); *offset += 2; *offset = offset.checked_add(n).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_bin16_data".to_string())?; }
        0xc6 => { let n = msgpack_read_u32(data, *offset).ok_or_else(|| "unexpected_eof_bin32".to_string())? as usize; *offset += 4; *offset = offset.checked_add(n).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_bin32_data".to_string())?; }
        0xca => { *offset = offset.checked_add(4).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_float32".to_string())?; }
        0xcb => { *offset = offset.checked_add(8).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_float64".to_string())?; }
        0xcc => { let value = *data.get(*offset).ok_or_else(|| "unexpected_eof_uint8".to_string())?; *offset += 1; return Ok(Some(i64::from(value))); }
        0xcd => { let value = msgpack_read_u16(data, *offset).ok_or_else(|| "unexpected_eof_uint16".to_string())?; *offset += 2; return Ok(Some(i64::from(value))); }
        0xce => { let value = msgpack_read_u32(data, *offset).ok_or_else(|| "unexpected_eof_uint32".to_string())?; *offset += 4; return Ok(Some(i64::from(value))); }
        0xcf => { let value = msgpack_read_u64(data, *offset).ok_or_else(|| "unexpected_eof_uint64".to_string())?; *offset += 8; return Ok(i64::try_from(value).ok()); }
        0xd0 => { let value = *data.get(*offset).ok_or_else(|| "unexpected_eof_int8".to_string())? as i8; *offset += 1; return Ok(Some(i64::from(value))); }
        0xd1 => { let value = msgpack_read_u16(data, *offset).ok_or_else(|| "unexpected_eof_int16".to_string())? as i16; *offset += 2; return Ok(Some(i64::from(value))); }
        0xd2 => { let value = msgpack_read_u32(data, *offset).ok_or_else(|| "unexpected_eof_int32".to_string())? as i32; *offset += 4; return Ok(Some(i64::from(value))); }
        0xd3 => { let value = msgpack_read_u64(data, *offset).ok_or_else(|| "unexpected_eof_int64".to_string())? as i64; *offset += 8; return Ok(Some(value)); }
        0xdc => { let count = usize::from(msgpack_read_u16(data, *offset).ok_or_else(|| "unexpected_eof_array16".to_string())?); *offset += 2; for index in 0..count { let child = format!("{}[{}]", path, index); msgpack_walk_value(data, offset, &child, scan, depth + 1)?; } }
        0xdd => { let count = msgpack_read_u32(data, *offset).ok_or_else(|| "unexpected_eof_array32".to_string())? as usize; *offset += 4; for index in 0..count { let child = format!("{}[{}]", path, index); msgpack_walk_value(data, offset, &child, scan, depth + 1)?; } }
        0xde => { let count = usize::from(msgpack_read_u16(data, *offset).ok_or_else(|| "unexpected_eof_map16".to_string())?); *offset += 2; msgpack_walk_map(data, offset, path, scan, depth + 1, count)?; }
        0xdf => { let count = msgpack_read_u32(data, *offset).ok_or_else(|| "unexpected_eof_map32".to_string())? as usize; *offset += 4; msgpack_walk_map(data, offset, path, scan, depth + 1, count)?; }
        0xd4 => { *offset = offset.checked_add(2).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_fixext1".to_string())?; }
        0xd5 => { *offset = offset.checked_add(3).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_fixext2".to_string())?; }
        0xd6 => { *offset = offset.checked_add(5).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_fixext4".to_string())?; }
        0xd7 => { *offset = offset.checked_add(9).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_fixext8".to_string())?; }
        0xd8 => { *offset = offset.checked_add(17).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_fixext16".to_string())?; }
        0xc7 => { let n = usize::from(*data.get(*offset).ok_or_else(|| "unexpected_eof_ext8".to_string())?); *offset += 1; *offset = offset.checked_add(n + 1).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_ext8_data".to_string())?; }
        0xc8 => { let n = usize::from(msgpack_read_u16(data, *offset).ok_or_else(|| "unexpected_eof_ext16".to_string())?); *offset += 2; *offset = offset.checked_add(n + 1).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_ext16_data".to_string())?; }
        0xc9 => { let n = msgpack_read_u32(data, *offset).ok_or_else(|| "unexpected_eof_ext32".to_string())? as usize; *offset += 4; *offset = offset.checked_add(n + 1).filter(|end| *end <= data.len()).ok_or_else(|| "unexpected_eof_ext32_data".to_string())?; }
        0xc1 => return Err("reserved_msgpack_marker_c1".to_string()),
        _ => return Err(format!("unsupported_msgpack_marker_{:02x}", marker)),
    }
    Ok(None)
}

fn msgpack_walk_map(
    data: &[u8], offset: &mut usize, path: &str, scan: &mut ProtocolSectionScan, depth: usize, count: usize,
) -> Result<(), String> {
    for _ in 0..count {
        let key_start = *offset;
        let key = match msgpack_string_at(data, offset)? {
            Some(value) => value,
            None => {
                *offset = key_start;
                msgpack_walk_value(data, offset, path, scan, depth + 1)?;
                format!("<non_string_key@{}>", key_start)
            }
        };
        let child_path = if path.is_empty() { key.clone() } else { format!("{}.{}", path, key) };
        let integer = msgpack_walk_value(data, offset, &child_path, scan, depth + 1)?;
        protocol_classify_key(scan, path, &key, integer);
    }
    Ok(())
}

fn scan_protocol_sections(payload: &[u8]) -> ProtocolSectionScan {
    let mut scan = ProtocolSectionScan::default();
    let mut offset = 0usize;
    if let Err(error) = msgpack_walk_value(payload, &mut offset, "", &mut scan, 0) {
        scan.decode_error = Some(format!("{}@{}", error, offset));
    } else if offset != payload.len() {
        scan.decode_error = Some(format!("trailing_bytes:{}", payload.len() - offset));
    }
    scan
}

fn string_array_json(values: &[String]) -> String {
    values.iter().map(|value| format!("\"{}\"", json_escape(value))).collect::<Vec<_>>().join(",")
}

fn optional_i64_json(value: Option<i64>) -> String {
    value.map(|item| item.to_string()).unwrap_or_else(|| "null".to_string())
}

fn persist_protocol_semantic_timeline(
    direction: &str, request_id: u64, url: &str, relative_base: &str, payload: &[u8],
) -> Result<(), String> {
    let scan = scan_protocol_sections(payload);
    let mut visibility = "not_applicable";
    let linked_request_id: Option<u64> = None;
    let linked_choice_index: Option<i64> = None;

    if direction == "request" {
        if let Some(choice_index) = scan.choice_index {
            let pending = PendingProtocolChoice {
                request_id, choice_index, story_id: scan.story_id, event_id: scan.event_id,
                submitted_at_ms: sniff_timestamp_ms(),
            };
            let mut state = PROTOCOL_PENDING_CHOICE.lock()
                .map_err(|_| "pending_protocol_choice_lock_poisoned".to_string())?;
            *state = Some(pending);
            visibility = "choice_submitted";
        }
    } else if direction == "response" && !scan.choice_result_paths.is_empty() {
        let pending = PROTOCOL_PENDING_CHOICE.lock()
            .map_err(|_| "pending_protocol_choice_lock_poisoned".to_string())?.take();
        if let Some(choice) = pending {
            visibility = "post_choice_pre_ui";
            // Temporal proximity alone does not prove this response belongs to that choice.
            let _ = choice;
            visibility = "temporal_choice_preceded_response_correlation_unknown";
        } else {
            visibility = "received_without_observed_choice_request";
        }
    }

    let decode_error = scan.decode_error.as_ref()
        .map(|value| format!("\"{}\"", json_escape(value))).unwrap_or_else(|| "null".to_string());
    let payload_json = format!(
        r#"{{"direction":"{}","request_id":{},"url":"{}","relative_base":"{}","payload_length":{},"decoder":"messagepack_recursive","decode_error":{},"sections":{{"turn_panel":{{"present":{},"paths":[{}]}},"event_declaration":{{"present":{},"paths":[{}]}},"choice_prompt":{{"present":{},"paths":[{}]}},"choice_result":{{"present":{},"paths":[{}]}},"training_home_info":{{"present":{},"paths":[{}]}}}},"choice_index":{},"story_id":{},"event_id":{},"linked_choice_request_id":{},"linked_choice_index":{},"visibility":"{}","all_sections_are_nonexclusive":true}}"#,
        json_escape(direction), request_id, json_escape(url), json_escape(relative_base), payload.len(), decode_error,
        !scan.turn_panel_paths.is_empty(), string_array_json(&scan.turn_panel_paths),
        !scan.event_paths.is_empty(), string_array_json(&scan.event_paths),
        !scan.choice_prompt_paths.is_empty(), string_array_json(&scan.choice_prompt_paths),
        !scan.choice_result_paths.is_empty(), string_array_json(&scan.choice_result_paths),
        !scan.training_paths.is_empty(), string_array_json(&scan.training_paths),
        optional_i64_json(scan.choice_index), optional_i64_json(scan.story_id), optional_i64_json(scan.event_id),
        optional_i64_json(linked_request_id.map(|value| value as i64)), optional_i64_json(linked_choice_index),
        visibility
    );
    append_global_observation("protocol_multisection", "complete", &payload_json, true).map(|_| ())
}

fn persist_protocol_observation_boundary(
    direction: &str,
    request_id: u64,
    url: &str,
    relative_base: &str,
    headers_length: usize,
    payload_length: usize,
) -> Result<(), String> {
    let payload = format!(
        r#"{{"direction":"{}","request_id":{},"url":"{}","relative_base":"{}","headers_length":{},"payload_length":{},"request_identity":"observer_capture_id","response_correlation":"unknown","headers_representation":"bounded_preview"}}"#,
        json_escape(direction), request_id, json_escape(url), json_escape(relative_base),
        headers_length, payload_length
    );
    append_global_observation("protocol_exchange_part", "complete", &payload, true).map(|_| ())
}

fn persist_protocol_capture(direction: &str, request_id: u64, url: &str, headers: &[u8], payload: &[u8]) -> Result<(), String> {
    let session_id = ensure_observation_session()?;
    let now = sniff_timestamp_ms();
    let suffix = format!("{}-{}", request_id, now);
    let relative_base = format!("protocol/{}/{}", direction, suffix);
    let session_dir = observation_storage_root().join("sessions").join(&session_id);
    let target_dir = session_dir.join(&relative_base);
    std::fs::create_dir_all(&target_dir).map_err(|error| format!("create_protocol_dir:{}", error))?;
    let files: [(&str, &[u8], &str); 3] = [
        ("url.txt", url.as_bytes(), "text/plain; charset=utf-8"),
        ("headers.raw", headers, "application/octet-stream"),
        ("payload.bin", payload, "application/octet-stream"),
    ];
    for (name, bytes, _) in &files {
        let temporary = target_dir.join(format!("{}.tmp", name));
        let mut file = std::fs::File::create(&temporary)
            .map_err(|error| format!("create_protocol_file:{}:{}", name, error))?;
        std::io::Write::write_all(&mut file, bytes)
            .map_err(|error| format!("write_protocol_file:{}:{}", name, error))?;
        file.sync_data().map_err(|error| format!("sync_protocol_file:{}:{}", name, error))?;
        drop(file);
        std::fs::rename(&temporary, target_dir.join(name))
            .map_err(|error| format!("commit_protocol_file:{}:{}", name, error))?;
    }
    let mut connection = open_observation_storage()?;
    let transaction = connection.transaction().map_err(|error| format!("protocol_index_transaction:{}", error))?;
    for (name, bytes, content_type) in &files {
        let relative = format!("{}/{}", relative_base, name);
        transaction.execute(
            "INSERT OR REPLACE INTO observation_files(session_id, relative_path, content_type, byte_length, sha256, created_at_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![session_id, relative, content_type, bytes.len() as i64, k_file_sha256(bytes), now as i64],
        ).map_err(|error| format!("index_protocol_file:{}:{}", name, error))?;
    }
    transaction.commit().map_err(|error| format!("commit_protocol_index:{}", error))?;
    persist_protocol_observation_boundary(
        direction, request_id, url, &relative_base, headers.len(), payload.len()
    )?;
    // Preserve raw evidence first. Derived decoding runs only through the
    // explicitly paginated, depth/node/byte-bounded export path.
    append_global_observation("protocol_decode_deferred","raw_saved",&serde_json::json!({
        "relative_base":relative_base,"reason":"decode_on_bounded_export","payload_bytes":payload.len()
    }).to_string(),true)?;
    storage_clear_error();
    Ok(())
}

fn observation_storage_root() -> std::path::PathBuf {
    if let Ok(command_line) = std::fs::read("/proc/self/cmdline") {
        let package_bytes = command_line.split(|byte| *byte == 0).next().unwrap_or(&[]);
        if let Ok(package_name) = std::str::from_utf8(package_bytes) {
            if !package_name.is_empty() {
                return std::path::PathBuf::from("/data/user/0")
                    .join(package_name)
                    .join("files")
                    .join("hlpatch-observations");
            }
        }
    }
    std::path::PathBuf::from("/data/user/0/jp.co.cygames.umamusume/files/hlpatch-observations")
}

fn observation_storage_db_path() -> std::path::PathBuf {
    observation_storage_root().join("index.sqlite")
}

fn open_observation_storage() -> Result<Connection, String> {
    let root = observation_storage_root();
    std::fs::create_dir_all(root.join("sessions")).map_err(|error| format!("create_sessions_dir:{}", error))?;
    std::fs::create_dir_all(root.join("blobs")).map_err(|error| format!("create_blobs_dir:{}", error))?;
    let db_path = observation_storage_db_path();
    let connection = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    ).map_err(|error| format!("open_index:{}", error))?;
    connection.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=FULL;
         PRAGMA foreign_keys=ON;
         CREATE TABLE IF NOT EXISTS storage_meta(
             key TEXT PRIMARY KEY NOT NULL,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS observation_sessions(
             session_id TEXT PRIMARY KEY NOT NULL,
             process_id INTEGER NOT NULL,
             process_start_token TEXT NOT NULL DEFAULT '',
             plugin_version TEXT NOT NULL,
             started_at_ms INTEGER NOT NULL,
             last_flush_ms INTEGER NOT NULL,
             state TEXT NOT NULL,
             recovered_after_restart INTEGER NOT NULL DEFAULT 0,
             root_path TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS observation_files(
             file_id INTEGER PRIMARY KEY AUTOINCREMENT,
             session_id TEXT NOT NULL,
             relative_path TEXT NOT NULL,
             content_type TEXT NOT NULL,
             byte_length INTEGER NOT NULL,
             sha256 TEXT,
             created_at_ms INTEGER NOT NULL,
             UNIQUE(session_id, relative_path),
             FOREIGN KEY(session_id) REFERENCES observation_sessions(session_id)
         );
         CREATE INDEX IF NOT EXISTS idx_observation_files_session_id_file_id
             ON observation_files(session_id, file_id);"
    ).map_err(|error| format!("initialize_schema:{}", error))?;
    let has_start_token = connection.prepare("PRAGMA table_info(observation_sessions)")
        .and_then(|mut statement| statement.query_map([], |row| row.get::<_, String>(1))
            .map(|rows| rows.filter_map(Result::ok).any(|name| name == "process_start_token")))
        .unwrap_or(false);
    if !has_start_token {
        connection.execute("ALTER TABLE observation_sessions ADD COLUMN process_start_token TEXT NOT NULL DEFAULT ''", [])
            .map_err(|error| format!("migrate_process_start_token:{}", error))?;
    }
    Ok(connection)
}

fn observation_process_start_token() -> String {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let start_ticks = stat.rsplit_once(')').map(|(_, tail)| tail.split_whitespace().nth(19).unwrap_or("")).unwrap_or("");
    format!("{}:{}", std::process::id(), start_ticks)
}

fn ensure_observation_session() -> Result<String, String> {
    if let Ok(value) = STORAGE_SESSION_ID.lock() {
        if let Some(session_id) = value.as_ref() {
            return Ok(session_id.clone());
        }
    }
    let connection = open_observation_storage()?;
    let now = sniff_timestamp_ms();
    let process_id = std::process::id();
    let process_start_token = observation_process_start_token();
    let session_id = format!("{}-{}", now, process_id);
    let root_text = observation_storage_root().to_string_lossy().into_owned();
    connection.execute(
        "UPDATE observation_sessions
         SET state='interrupted', recovered_after_restart=1
         WHERE state='open' AND process_start_token<>?1",
        rusqlite::params![process_start_token],
    ).map_err(|error| format!("recover_previous_sessions:{}", error))?;
    connection.execute(
        "INSERT INTO observation_sessions(
             session_id, process_id, process_start_token, plugin_version, started_at_ms,
             last_flush_ms, state, recovered_after_restart, root_path
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'open', 0, ?7)",
        rusqlite::params![session_id, process_id as i64, process_start_token, PLUGIN_VERSION, now as i64, now as i64, root_text],
    ).map_err(|error| format!("insert_session:{}", error))?;
    let session_directory = observation_storage_root().join("sessions").join(&session_id);
    if let Err(error) = std::fs::create_dir_all(&session_directory) {
        let _ = connection.execute("DELETE FROM observation_sessions WHERE session_id=?1", rusqlite::params![session_id]);
        return Err(format!("create_session_dir:{}", error));
    }
    let session_json = format!(
        r#"{{"session_id":"{}","process_id":{},"plugin_version":"{}","started_at_ms":{},"state":"open","recovered_after_restart":false,"root_path":"{}"}}"#,
        json_escape(&session_id), process_id, json_escape(PLUGIN_VERSION), now, json_escape(&root_text)
    );
    if let Err(error) = std::fs::write(session_directory.join("session.json"), session_json.as_bytes()) {
        let _ = connection.execute("DELETE FROM observation_sessions WHERE session_id=?1", rusqlite::params![session_id]);
        let _ = std::fs::remove_dir_all(&session_directory);
        return Err(format!("write_session_json:{}", error));
    }
    if let Err(error) = connection.execute(
        "INSERT OR REPLACE INTO observation_files(
             session_id, relative_path, content_type, byte_length, sha256, created_at_ms
         ) VALUES(?1, 'session.json', 'application/json', ?2, NULL, ?3)",
        rusqlite::params![session_id, session_json.as_bytes().len() as i64, now as i64],
    ) {
        let _ = connection.execute("DELETE FROM observation_sessions WHERE session_id=?1", rusqlite::params![session_id]);
        let _ = std::fs::remove_dir_all(&session_directory);
        return Err(format!("index_session_json:{}", error));
    }
    STORAGE_LAST_FLUSH_MS.store(now, Ordering::Relaxed);
    let mut state = STORAGE_SESSION_ID.lock().map_err(|_| "storage_session_lock_poisoned".to_string())?;
    *state = Some(session_id.clone());
    Ok(session_id)
}

fn storage_status_endpoint() -> String {
    let root = observation_storage_root();
    let db_path = observation_storage_db_path();
    let session = ensure_observation_session();
    if let Err(error) = session.as_ref() { storage_set_error(error); }
    let current_session = session.ok();
    let writable_probe_path = root.join(".write_probe");
    let writable = std::fs::write(&writable_probe_path, b"hlpatch-storage-probe")
        .and_then(|_| std::fs::remove_file(&writable_probe_path)).is_ok();
    let error = STORAGE_LAST_ERROR.lock().ok().and_then(|value| value.clone());
    let session_json = current_session.as_ref().map(|value| format!("\"{}\"", json_escape(value))).unwrap_or_else(|| "null".to_string());
    let error_json = error.map(|value| format!("\"{}\"", json_escape(&value))).unwrap_or_else(|| "null".to_string());
    format!(
        r#"{{"ok":{},"schema_version":1,"root_path":"{}","index_path":"{}","writable":{},"current_session_id":{},"last_flush_ms":{},"last_error":{},"storage_format":{{"index":"sqlite","timeline":"ndjson","payloads":"raw_files"}}}}"#,
        writable && current_session.is_some(), json_escape(&root.to_string_lossy()),
        json_escape(&db_path.to_string_lossy()), writable, session_json,
        STORAGE_LAST_FLUSH_MS.load(Ordering::Relaxed), error_json
    )
}

fn storage_sessions_endpoint(uri: &str) -> String {
    let pairs=match parse_query_pairs(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let limits=match bounded_pages::Limits::parse(&pairs){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let after=match bounded_pages::parameter(&pairs,"after_session_id"){Ok(v)=>v.unwrap_or(""),Err(e)=>return k_json_error(&e)};
    if after.len()>128 || !after.bytes().all(|c|c.is_ascii_alphanumeric()||b"._-".contains(&c)){return k_json_error("invalid_after_session_id");}
    if let Err(error)=ensure_observation_session(){return k_json_error(&error);}
    let connection=match open_observation_storage(){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let mut statement=match connection.prepare(
        "SELECT CASE WHEN length(CAST(session_id AS BLOB))<=128 THEN session_id ELSE NULL END,
         process_id,CASE WHEN length(CAST(plugin_version AS BLOB))<=128 THEN plugin_version ELSE NULL END,
         started_at_ms,last_flush_ms,CASE WHEN length(CAST(state AS BLOB))<=64 THEN state ELSE NULL END,
         recovered_after_restart,CASE WHEN length(CAST(root_path AS BLOB))<=1024 THEN root_path ELSE NULL END
         FROM observation_sessions WHERE session_id>?1 ORDER BY session_id LIMIT ?2"
    ){Ok(v)=>v,Err(e)=>return k_json_error(&format!("prepare_sessions:{}",e))};
    let rows=match statement.query_map(rusqlite::params![after,(bounded_pages::MAX_RECORDS+1) as i64],|row| {
        let id=row.get::<_,String>(0)?;
        let record=serde_json::json!({"session_id":id,"process_id":row.get::<_,i64>(1)?,"plugin_version":row.get::<_,String>(2)?,
            "started_at_ms":row.get::<_,i64>(3)?,"last_flush_ms":row.get::<_,i64>(4)?,"state":row.get::<_,String>(5)?,
            "recovered_after_restart":row.get::<_,i64>(6)?!=0,"root_path":row.get::<_,String>(7)?});
        Ok((serde_json::json!(id),record))
    }){Ok(v)=>v,Err(e)=>return k_json_error(&format!("query_sessions:{}",e))};
    let records=match rows.collect::<Result<Vec<_>,_>>(){Ok(v)=>v,Err(e)=>return k_json_error(&format!("invalid_or_oversized_session_index:{}",e))};
    drop(statement);drop(connection);
    match bounded_pages::encode(serde_json::json!({"ordering":"session_id"}),"sessions","after_session_id",serde_json::json!(after),records,false,limits){Ok(v)=>v,Err(e)=>k_json_error(&e)}
}

fn storage_session_endpoint(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)),
    };
    let session_id = query_pair(&pairs, "id");
    if session_id.is_empty() { return r#"{"ok":false,"error":"missing_id"}"#.to_string(); }
    let connection = match open_observation_storage() {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)),
    };
    let result = connection.query_row(
        "SELECT process_id, plugin_version, started_at_ms, last_flush_ms,
                state, recovered_after_restart, root_path
         FROM observation_sessions WHERE session_id=?1",
        rusqlite::params![session_id],
        |row| Ok(format!(
            r#"{{"ok":true,"session":{{"session_id":"{}","process_id":{},"plugin_version":"{}","started_at_ms":{},"last_flush_ms":{},"state":"{}","recovered_after_restart":{},"root_path":"{}"}}}}"#,
            json_escape(&session_id), row.get::<_, i64>(0)?, json_escape(&row.get::<_, String>(1)?),
            row.get::<_, i64>(2)?, row.get::<_, i64>(3)?, json_escape(&row.get::<_, String>(4)?),
            row.get::<_, i64>(5)? != 0, json_escape(&row.get::<_, String>(6)?)
        )),
    );
    match result {
        Ok(value) => value,
        Err(rusqlite::Error::QueryReturnedNoRows) => r#"{"ok":true,"session":null,"status":"none"}"#.to_string(),
        Err(error) => format!(r#"{{"ok":false,"error":"query_session:{}"}}"#, json_escape(&error.to_string())),
    }
}

fn storage_flush_endpoint() -> String {
    // 3.30 基线没有 recovery 线的抓包写入队列（raw_writer），这里只做落盘侧 flush：
    // WAL checkpoint + 会话时间戳更新。writer 字段保留为 null，保持响应结构兼容。
    let session_id = match ensure_observation_session() {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)),
    };
    let connection = match open_observation_storage() {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)),
    };
    let now = sniff_timestamp_ms();
    if let Err(error) = connection.execute_batch("PRAGMA wal_checkpoint(FULL);") {
        let detail = format!("checkpoint:{}", error); storage_set_error(&detail);
        return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&detail));
    }
    if let Err(error) = connection.execute(
        "UPDATE observation_sessions SET last_flush_ms=?1 WHERE session_id=?2",
        rusqlite::params![now as i64, session_id],
    ) {
        let detail = format!("update_flush:{}", error); storage_set_error(&detail);
        return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&detail));
    }
    STORAGE_LAST_FLUSH_MS.store(now, Ordering::Relaxed);
    storage_clear_error();
    serde_json::json!({"ok":true,"drained":true,"checkpoint":"full",
        "session_id":session_id,"last_flush_ms":now,
        "capture_paused":false,"complete":true,"writer":null}).to_string()
}

fn storage_recover_endpoint() -> String {
    let connection = match open_observation_storage() {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)),
    };
    let process_start_token = observation_process_start_token();
    let recovered = match connection.execute(
        "UPDATE observation_sessions
         SET state='interrupted', recovered_after_restart=1
         WHERE state='open' AND process_start_token<>?1",
        rusqlite::params![process_start_token],
    ) {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"recover:{}"}}"#, json_escape(&error.to_string())),
    };
    match ensure_observation_session() {
        Ok(session_id) => format!(r#"{{"ok":true,"recovered_session_count":{},"current_session_id":"{}"}}"#, recovered, json_escape(&session_id)),
        Err(error) => format!(r#"{{"ok":false,"error":"{}","recovered_session_count":{}}}"#, json_escape(&error), recovered),
    }
}

// ===== Unified inheritance pair compatibility C-stage =====
fn inherit_pair_compat_endpoint(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)),
    };
    if pairs.iter().filter(|(key, _)| key == "chara_id_a").count() != 1 || pairs.iter().filter(|(key, _)| key == "chara_id_b").count() != 1 { return r#"{\"ok\":false,\"error\":\"missing_or_duplicate_character_key\"}"#.to_string(); }
    let chara_id_a = match query_pair(&pairs, "chara_id_a").parse::<i32>() {
        Ok(value) if value > 0 => value,
        _ => return r#"{"ok":false,"error":"invalid_or_missing_chara_id_a"}"#.to_string(),
    };
    let chara_id_b = match query_pair(&pairs, "chara_id_b").parse::<i32>() {
        Ok(value) if value > 0 => value,
        _ => return r#"{"ok":false,"error":"invalid_or_missing_chara_id_b"}"#.to_string(),
    };
    let mdb_path = match find_mdb_path() {
        Some(value) => value,
        None => return r#"{"ok":false,"error":"mdb_not_found"}"#.to_string(),
    };
    let connection = match Connection::open_with_flags(&mdb_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"mdb_open_failed","detail":"{}"}}"#, json_escape(&error.to_string())),
    };
    for (label, value) in [("chara_id_a", chara_id_a), ("chara_id_b", chara_id_b)] {
        let exists = connection.query_row("SELECT EXISTS(SELECT 1 FROM chara_data WHERE id=?1)", rusqlite::params![value], |row| row.get::<_, i64>(0));
        match exists { Ok(1) => {}, Ok(_) => return format!(r#"{{\"ok\":false,\"error\":\"character_not_found\",\"field\":\"{}\",\"value\":{}}}"#, label, value), Err(error) => return format!(r#"{{\"ok\":false,\"error\":\"character_validation_failed\",\"detail\":\"{}\"}}"#, json_escape(&error.to_string())) }
    }
    let mut statement = match connection.prepare(
        "SELECT DISTINCT r.relation_type, r.relation_point
         FROM succession_relation r
         INNER JOIN succession_relation_member a
             ON a.relation_type = r.relation_type AND a.chara_id = ?1
         INNER JOIN succession_relation_member b
             ON b.relation_type = r.relation_type AND b.chara_id = ?2
         ORDER BY r.relation_type, r.relation_point"
    ) {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"pair_query_prepare_failed","detail":"{}"}}"#, json_escape(&error.to_string())),
    };
    let mapped = match statement.query_map(rusqlite::params![chara_id_a, chara_id_b], |row| {
        Ok((row.get::<_, i32>(0)?, row.get::<_, i32>(1)?))
    }) {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"pair_query_failed","detail":"{}"}}"#, json_escape(&error.to_string())),
    };
    let mut relation_items = Vec::new();
    let mut base_compatibility = 0i64;
    for row in mapped {
        let (relation_type, relation_point) = match row {
            Ok(value) => value,
            Err(error) => return format!(r#"{{"ok":false,"error":"pair_row_decode_failed","detail":"{}"}}"#, json_escape(&error.to_string())),
        };
        base_compatibility += i64::from(relation_point);
        relation_items.push(format!(
            r#"{{"relation_type":{},"relation_point":{},"chara_id_a_member":true,"chara_id_b_member":true}}"#,
            relation_type, relation_point
        ));
    }
    format!(
        r#"{{"ok":true,"source":"current_mdb","calculation":"sum_shared_succession_relation_points","chara_id_a":{},"chara_id_b":{},"shared_relation_count":{},"base_compatibility":{},"shared_relations":[{}],"race_bonus":null,"specific_trained_chara_adjustments":null,"runtime_consumer_result":null,"scope":"character_pair_base_only"}}"#,
        chara_id_a, chara_id_b, relation_items.len(), base_compatibility, relation_items.join(",")
    )
}

// ===== Unified selected inheritance parents D-stage =====
unsafe fn inherit_selected_parent_runtime_endpoint() -> String {
    if API.is_null() {
        return r#"{"ok":false,"error":"api_null"}"#.to_string();
    }
    let image = get_image();
    if image.is_null() {
        return r#"{"ok":false,"error":"image_null"}"#.to_string();
    }
    let wdm_class = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkDataManager").as_ptr(),
    );
    if wdm_class.is_null() {
        return r#"{"ok":false,"error":"work_data_manager_class_not_found"}"#.to_string();
    }
    let wdm = get_singleton(wdm_class);
    if wdm.is_null() {
        return r#"{"ok":false,"error":"work_data_manager_instance_not_found"}"#.to_string();
    }
    let single_mode_class = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkSingleModeData").as_ptr(),
    );
    if single_mode_class.is_null() {
        return r#"{"ok":false,"error":"work_single_mode_data_class_not_found"}"#.to_string();
    }
    let single_mode = call_getter_ref(wdm_class, wdm, "get_SingleMode");
    if single_mode.is_null() {
        return r#"{"ok":false,"error":"single_mode_instance_not_found"}"#.to_string();
    }
    let chara_class = find_class(
        image,
        to_cstr("Gallop").as_ptr(),
        to_cstr("WorkSingleModeCharaData").as_ptr(),
    );
    if chara_class.is_null() {
        return r#"{"ok":false,"error":"work_single_mode_chara_data_class_not_found"}"#.to_string();
    }
    let chara = call_getter_ref(single_mode_class, single_mode, "get_Character");
    if chara.is_null() {
        return r#"{"ok":false,"error":"single_mode_character_instance_not_found"}"#.to_string();
    }
    let succession_info_class = find_class_by_short_name(image, "SuccessionCharaInfo");
    if succession_info_class.is_null() {
        return r#"{"ok":false,"error":"succession_chara_info_class_not_found"}"#.to_string();
    }

    let target_card_id = call_getter_int(chara_class, chara, "get_CardId");
    let target_chara_id = call_getter_int(chara_class, chara, "get_CharaId");
    let first = call_getter_ref(
        chara_class,
        chara,
        "get_SuccessionTrainedCharaInfoFirst",
    );
    let second = call_getter_ref(
        chara_class,
        chara,
        "get_SuccessionTrainedCharaInfoSecond",
    );

    let render_slot = |slot: &str, info: *mut c_void| -> String {
        if info.is_null() {
            return format!(
                r#"{{"slot":"{}","selected":false,"trained_chara_id":null,"trained_chara_record":null}}"#,
                slot
            );
        }
        let trained_chara_id = call_getter_obscured_int(
            succession_info_class,
            info,
            "get_TrainedCharaId",
        );
        format!(
            r#"{{"slot":"{}","selected":true,"trained_chara_id":{},"trained_chara_record":null}}"#,
            slot, trained_chara_id
        )
    };

    format!(
        r#"{{"ok":true,"source":"current_work_single_mode_character","scope":"selected_parent_ids_only","target":{{"card_id":{},"chara_id":{}}},"parents":[{},{}],"trained_chara_record_resolution":null,"ancestor_tree":null,"pair_compatibility":null,"race_bonus":null,"runtime_consumer_result":null,"id_semantics":"trained_chara_id","getter_decode":"obscured_int_runtime_invoke_path","runtime_validation":"executed"}}"#,
        target_card_id,
        target_chara_id,
        render_slot("first", first),
        render_slot("second", second),
    )
}

// ===== Unified runtime correction E-stage =====
// ===== Unified pre-release correction F-stage =====
// ===== Unified release-gate correction G-stage =====
// ===== Unified response-header capture H-stage =====
// ===== Unified selected-parent multi-source resolver I-stage =====
unsafe fn find_exact_instance_method(
    class: *mut c_void,
    name: &str,
    parameter_types: &[&str],
) -> *const c_void {
    let get_methods_ptr = resolve_il2cpp_symbol("il2cpp_class_get_methods");
    let get_name_ptr = resolve_il2cpp_symbol("il2cpp_method_get_name");
    let get_param_count_ptr = resolve_il2cpp_symbol("il2cpp_method_get_param_count");
    let get_param_ptr = resolve_il2cpp_symbol("il2cpp_method_get_param");
    let get_type_name_ptr = resolve_il2cpp_symbol("il2cpp_type_get_name");
    if class.is_null() || get_methods_ptr.is_null() || get_name_ptr.is_null()
        || get_param_count_ptr.is_null() || get_param_ptr.is_null() || get_type_name_ptr.is_null() {
        return ptr::null();
    }
    let get_methods: FnClassGetMethods = std::mem::transmute(get_methods_ptr);
    let get_name: FnMethodGetName = std::mem::transmute(get_name_ptr);
    let get_param_count: unsafe extern "C" fn(*const c_void) -> u32 = std::mem::transmute(get_param_count_ptr);
    let get_param: unsafe extern "C" fn(*const c_void, u32) -> *const c_void = std::mem::transmute(get_param_ptr);
    let get_type_name: unsafe extern "C" fn(*const c_void) -> *const c_char = std::mem::transmute(get_type_name_ptr);
    let mut iterator = ptr::null_mut();
    let mut found: *const c_void = ptr::null();
    loop {
        let method = get_methods(class, &mut iterator);
        if method.is_null() { break; }
        if il2cpp_c_string(get_name(method)) != name || get_param_count(method) as usize != parameter_types.len() { continue; }
        let mut exact = true;
        for (index, expected) in parameter_types.iter().enumerate() {
            let parameter = get_param(method, index as u32);
            if parameter.is_null() || il2cpp_c_string(get_type_name(parameter)) != *expected { exact = false; break; }
        }
        if exact {
            if !found.is_null() { return ptr::null(); }
            found = method;
        }
    }
    found
}

unsafe fn invoke_parent_store_get(store_class: *mut c_void, store: *mut c_void, trained_chara_id: i32) -> *mut c_void {
    let method = find_exact_instance_method(store_class, "Get", &["System.Int32", "System.Boolean"]);
    let invoke_ptr = resolve_il2cpp_symbol("il2cpp_runtime_invoke");
    if method.is_null() || invoke_ptr.is_null() { return ptr::null_mut(); }
    let invoke: unsafe extern "C" fn(*const c_void, *mut c_void, *mut *mut c_void, *mut *mut c_void) -> *mut c_void = std::mem::transmute(invoke_ptr);
    let mut id = trained_chara_id;
    let mut all = true;
    let mut arguments = [
        (&mut id as *mut i32).cast::<c_void>(),
        (&mut all as *mut bool).cast::<c_void>(),
    ];
    let mut exception = ptr::null_mut();
    let result = invoke(method, store, arguments.as_mut_ptr(), &mut exception);
    if exception.is_null() { result } else { ptr::null_mut() }
}

unsafe fn selected_parent_record_json(
    slot: &str,
    trained_chara_id: i32,
    own_store_class: *mut c_void,
    own_store: *mut c_void,
    succession_store_class: *mut c_void,
    succession_store: *mut c_void,
    record_class: *mut c_void,
) -> String {
    let mut source = "not_found";
    let mut record = if own_store.is_null() { ptr::null_mut() } else {
        invoke_parent_store_get(own_store_class, own_store, trained_chara_id)
    };
    if !record.is_null() { source = "trained_chara_data"; }
    if record.is_null() && !succession_store.is_null() {
        record = invoke_parent_store_get(succession_store_class, succession_store, trained_chara_id);
        if !record.is_null() { source = "succession_only_chara_data"; }
    }
    if record.is_null() {
        return format!(r#"{{"slot":"{}","trained_chara_id":{},"resolved":false,"source":"{}","record":null}}"#,
            slot, trained_chara_id, source);
    }
    // Runtime MethodInfo says Id/CardId return System.Int32, while CharaId returns ObscuredInt.
    let id = call_getter_int(record_class, record, "get_Id");
    let card_id = call_getter_int(record_class, record, "get_CardId");
    let chara_id = call_getter_obscured_int(record_class, record, "get_CharaId");
    // Boolean return values are boxed with one payload byte at object + 0x10.
    let boxed_bool = |method_name: &str| -> bool {
        let boxed = call_getter_ref(record_class, record, method_name);
        !boxed.is_null() && std::ptr::read_unaligned::<u8>((boxed as *const u8).add(16)) != 0
    };
    let is_player = boxed_bool("get_IsPlayer");
    let is_rental = boxed_bool("get_IsRental");
    let is_others = boxed_bool("get_IsOthers");
    let is_succession_only = boxed_bool("get_IsSuccessionOnly");
    format!(r#"{{"slot":"{}","trained_chara_id":{},"resolved":true,"source":"{}","record":{{"id":{},"card_id":{},"chara_id":{},"is_player":{},"is_rental":{},"is_others":{},"is_succession_only":{}}}}}"#,
        slot, trained_chara_id, source, id, card_id, chara_id, is_player, is_rental, is_others, is_succession_only)
}

unsafe fn inherit_selected_parent_records_endpoint() -> String {
    if API.is_null() { return r#"{"ok":false,"error":"api_null"}"#.to_string(); }
    let image = get_image();
    if image.is_null() { return r#"{"ok":false,"error":"image_null"}"#.to_string(); }
    let wdm_class = find_class(image, to_cstr("Gallop").as_ptr(), to_cstr("WorkDataManager").as_ptr());
    let single_mode_class = find_class(image, to_cstr("Gallop").as_ptr(), to_cstr("WorkSingleModeData").as_ptr());
    let chara_class = find_class(image, to_cstr("Gallop").as_ptr(), to_cstr("WorkSingleModeCharaData").as_ptr());
    let own_store_class = find_class(image, to_cstr("Gallop").as_ptr(), to_cstr("WorkTrainedCharaData").as_ptr());
    let succession_store_class = find_class(image, to_cstr("Gallop").as_ptr(), to_cstr("WorkSuccessionOnlyCharaData").as_ptr());
    let record_class = find_class_by_short_name(image, "TrainedCharaData");
    let succession_info_class = find_class_by_short_name(image, "SuccessionCharaInfo");
    if wdm_class.is_null() || single_mode_class.is_null() || chara_class.is_null()
        || own_store_class.is_null() || succession_store_class.is_null()
        || record_class.is_null() || succession_info_class.is_null() {
        return r#"{"ok":false,"error":"required_class_not_found"}"#.to_string();
    }
    let wdm = get_singleton(wdm_class);
    if wdm.is_null() { return r#"{"ok":false,"error":"work_data_manager_instance_not_found"}"#.to_string(); }
    let single_mode = call_getter_ref(wdm_class, wdm, "get_SingleMode");
    let chara = call_getter_ref(single_mode_class, single_mode, "get_Character");
    if single_mode.is_null() || chara.is_null() { return r#"{"ok":false,"error":"single_mode_character_not_found"}"#.to_string(); }
    let own_store = call_getter_ref(wdm_class, wdm, "get_TrainedCharaData");
    let succession_store = call_getter_ref(wdm_class, wdm, "get_SuccessionOnlyCharaData");
    let first_info = call_getter_ref(chara_class, chara, "get_SuccessionTrainedCharaInfoFirst");
    let second_info = call_getter_ref(chara_class, chara, "get_SuccessionTrainedCharaInfoSecond");
    let first_id = if first_info.is_null() { 0 } else { call_getter_obscured_int(succession_info_class, first_info, "get_TrainedCharaId") };
    let second_id = if second_info.is_null() { 0 } else { call_getter_obscured_int(succession_info_class, second_info, "get_TrainedCharaId") };
    let first = selected_parent_record_json("first", first_id, own_store_class, own_store, succession_store_class, succession_store, record_class);
    let second = selected_parent_record_json("second", second_id, own_store_class, own_store, succession_store_class, succession_store, record_class);
    format!(r#"{{"ok":true,"scope":"selected_parent_record_multisource","lookup_order":["trained_chara_data","succession_only_chara_data"],"selected_temp_lookup":"via_succession_only_get_all_contract","selected_temp_runtime_hit":"pending_device_execution","parents":[{},{}],"ancestor_tree":null,"race_bonus":null,"full_compatibility":null,"runtime_validation":"pending_device_execution"}}"#, first, second)
}

// ===== Unified selected-parent multi-source resolver I-stage =====
// ===== Selected-parent runtime semantics J-stage =====
// ===== Unified K complete observation endpoints =====
fn k_json_error(error: &str) -> String {
    format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(error))
}

fn k_file_sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

fn storage_files_endpoint(uri: &str) -> String {
    let pairs=match parse_query_pairs(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let limits=match bounded_pages::Limits::parse(&pairs){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let session=match bounded_pages::parameter(&pairs,"session_id"){Ok(Some(v))=>v,_=>return k_json_error("missing_or_duplicate_session_id")};
    if session.is_empty()||session.len()>128||!session.bytes().all(|c|c.is_ascii_alphanumeric()||b"._-".contains(&c)){return k_json_error("invalid_session_id");}
    let after=match bounded_pages::unsigned(&pairs,"after_file_id",0){Ok(v) if v<=i64::MAX as u64=>v as i64,_=>return k_json_error("invalid_after_file_id")};
    let connection=match open_observation_storage(){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let mut statement=match connection.prepare(
        "SELECT file_id,CASE WHEN length(CAST(relative_path AS BLOB))<=1024 THEN relative_path ELSE NULL END,
         CASE WHEN length(CAST(content_type AS BLOB))<=256 THEN content_type ELSE NULL END,byte_length,
         CASE WHEN sha256 IS NULL OR length(CAST(sha256 AS BLOB))<=64 THEN sha256 ELSE '__oversized_hash__' END,created_at_ms
         FROM observation_files WHERE session_id=?1 AND file_id>?2 ORDER BY file_id LIMIT ?3"
    ){Ok(v)=>v,Err(e)=>return k_json_error(&format!("prepare_storage_files:{}",e))};
    let rows=match statement.query_map(rusqlite::params![session,after,(bounded_pages::MAX_RECORDS+1) as i64],|row| {
        let id=row.get::<_,i64>(0)?;let checksum=row.get::<_,Option<String>>(4)?;
        if checksum.as_deref()==Some("__oversized_hash__"){return Err(rusqlite::Error::InvalidQuery);}
        Ok((serde_json::json!(id),serde_json::json!({"file_id":id,"session_id":session,"relative_path":row.get::<_,String>(1)?,
            "content_type":row.get::<_,String>(2)?,"byte_length":row.get::<_,u64>(3)?,"sha256":checksum,"created_at_ms":row.get::<_,i64>(5)?})))
    }){Ok(v)=>v,Err(e)=>return k_json_error(&format!("query_storage_files:{}",e))};
    let records=match rows.collect::<Result<Vec<_>,_>>(){Ok(v)=>v,Err(e)=>return k_json_error(&format!("invalid_or_oversized_file_index:{}",e))};
    drop(statement);drop(connection);
    match bounded_pages::encode(serde_json::json!({"session_id":session,"ordering":"file_id"}),"files","after_file_id",serde_json::json!(after),records,false,limits){Ok(v)=>v,Err(e)=>k_json_error(&e)}
}

fn storage_download(uri: &str) -> String {
    let pairs=match parse_query_pairs(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let file_id=match query_pair(&pairs,"file_id").parse::<i64>(){Ok(v) if v>0=>v,_=>return k_json_error("invalid_or_missing_file_id")};
    let connection=match open_observation_storage(){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let record=connection.query_row(
        "SELECT session_id,relative_path,content_type,byte_length,sha256 FROM observation_files WHERE file_id=?1",
        rusqlite::params![file_id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,i64>(3)?,row.get::<_,Option<String>>(4)?)));
    match record {
        Ok((session,relative,content_type,length,sha)) => serde_json::json!({"ok":true,"schema_version":2,
            "representation":"raw_file_reference","file_id":file_id,"session_id":session,
            "relative_path":relative,"content_type":content_type,"byte_length":length,"sha256":sha,
            "range_byte_limit":observer_limits::RANGE_BYTES,
            "download_url":format!("/storage/read_range?file_id={}&offset=0&length={}",file_id,observer_limits::RANGE_BYTES)}).to_string(),
        Err(rusqlite::Error::QueryReturnedNoRows)=>k_json_error("file_not_found"),
        Err(e)=>k_json_error(&format!("query_file:{}",e)),
    }
}

unsafe fn k_resolve_method(uri: &str) -> Result<MethodIndexEntry,String> {
    let pairs=parse_query_pairs(uri)?;
    let requested=query_pair(&pairs,"declaring_type");
    let method_name=query_pair(&pairs,"method");
    let parameter_text=query_pair(&pairs,"parameter_types");
    if requested.is_empty()||method_name.is_empty(){return Err("missing_declaring_type_or_method".to_string());}
    let wanted:Vec<String>=if parameter_text.is_empty(){Vec::new()}else{parameter_text.split(',').map(|v|v.trim().to_string()).collect()};
    let class=find_class_by_full_declaring_name(&requested);
    if class.is_null(){return Err("class_not_found_or_ambiguous".to_string());}
    let names=["il2cpp_class_get_methods","il2cpp_method_get_name","il2cpp_method_get_param_count","il2cpp_method_get_param","il2cpp_type_get_name","il2cpp_method_get_return_type","il2cpp_method_get_flags"];
    let p:Vec<*mut c_void>=names.iter().map(|n|resolve_il2cpp_symbol(n)).collect();
    if let Some(i)=p.iter().position(|v|v.is_null()){return Err(format!("missing_symbol:{}",names[i]));}
    let get_methods:FnClassGetMethods=std::mem::transmute(p[0]);
    let get_name:FnMethodGetName=std::mem::transmute(p[1]);
    let get_count:unsafe extern "C" fn(*const c_void)->u32=std::mem::transmute(p[2]);
    let get_param:unsafe extern "C" fn(*const c_void,u32)->*const c_void=std::mem::transmute(p[3]);
    let get_type_name:unsafe extern "C" fn(*const c_void)->*const c_char=std::mem::transmute(p[4]);
    let get_return:unsafe extern "C" fn(*const c_void)->*const c_void=std::mem::transmute(p[5]);
    let get_flags:unsafe extern "C" fn(*const c_void,*mut u32)->u32=std::mem::transmute(p[6]);
    let mut iterator=ptr::null_mut();
    let mut matches=Vec::new();
    loop{
        let mi=get_methods(class,&mut iterator); if mi.is_null(){break;}
        if il2cpp_c_string(get_name(mi))!=method_name{continue;}
        let count=get_count(mi); let mut types=Vec::new();
        for i in 0..count{let t=get_param(mi,i);types.push(if t.is_null(){"unresolved".to_string()}else{il2cpp_c_string(get_type_name(t))});}
        if !wanted.is_empty()&&types!=wanted{continue;}
        let rt=get_return(mi);let mut iflags=0u32;let flags=get_flags(mi,&mut iflags);
        let pointer=if is_readable_range(mi as usize,std::mem::size_of::<usize>()){std::ptr::read_unaligned::<usize>(mi as *const usize)}else{0};
        matches.push(MethodIndexEntry{method_info:mi as usize,method_pointer:pointer,namespace:requested.split_once('.').map(|v|v.0.to_string()).unwrap_or_default(),declaring_type:requested.clone(),method_name:method_name.clone(),return_type:if rt.is_null(){"unresolved".to_string()}else{il2cpp_c_string(get_type_name(rt))},parameter_names:vec![None;types.len()],parameter_types:types,flags});
    }
    if matches.len()!=1{return Err(if matches.is_empty(){"method_not_found".to_string()}else{"method_ambiguous".to_string()});}
    Ok(matches.remove(0))
}

unsafe fn il2cpp_call_targets(uri: &str) -> String {
    let entry=match k_resolve_method(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    if entry.method_pointer==0{return k_json_error("method_pointer_null");}
    let pairs=match parse_query_pairs(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let instruction_limit=query_pair(&pairs,"instruction_limit").parse::<usize>().unwrap_or(1024).clamp(1,4096);
    let byte_len=instruction_limit*4;
    if !is_readable_range(entry.method_pointer,byte_len){return k_json_error("method_range_not_readable");}
    let code=std::slice::from_raw_parts(entry.method_pointer as *const u8,byte_len);
    let mut targets=Vec::new();
    for i in 0..instruction_limit{
        let off=i*4;let ins=u32::from_le_bytes([code[off],code[off+1],code[off+2],code[off+3]]);
        if ins&0xfc000000==0x94000000{
            let imm=((ins&0x03ffffff) as i32)<<6>>4;
            let target=(entry.method_pointer as isize+off as isize+imm as isize) as usize;
            targets.push(format!(r#"{{"instruction_offset":{},"instruction":"0x{:08x}","target_address":"0x{:x}"}}"#,off,ins,target));
        }
    }
    format!(r#"{{"ok":true,"resolution":"single_declaring_type_method","method":{},"instruction_limit":{},"direct_bl_count":{},"targets":[{}]}}"#,method_entry_json(&entry,None),instruction_limit,targets.len(),targets.join(","))
}

unsafe fn il2cpp_callers(uri: &str) -> String {
    let target=match k_resolve_method(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let pairs=match parse_query_pairs(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let cursor=query_pair(&pairs,"cursor").parse::<usize>().unwrap_or(0);
    let limit=query_pair(&pairs,"limit").parse::<usize>().unwrap_or(100).clamp(1,1000);
    let state=METHOD_INDEX.lock().unwrap_or_else(|e|e.into_inner());
    if state.status!="ready"{return format!(r#"{{"ok":false,"error":"method_index_not_ready","index_status":"{}","target":{}}}"#,state.status,method_entry_json(&target,None));}
    let mut out=Vec::new();let mut matched=0usize;
    for caller in &state.entries{
        if caller.method_pointer==0||!is_readable_range(caller.method_pointer,4096){continue;}
        let code=std::slice::from_raw_parts(caller.method_pointer as *const u8,4096);
        for i in 0..1024{let off=i*4;let ins=u32::from_le_bytes([code[off],code[off+1],code[off+2],code[off+3]]);if ins&0xfc000000!=0x94000000{continue;}let imm=((ins&0x03ffffff) as i32)<<6>>4;let dest=(caller.method_pointer as isize+off as isize+imm as isize) as usize;if dest==target.method_pointer{if matched>=cursor&&out.len()<limit{out.push(format!(r#"{{"caller":{},"instruction_offset":{}}}"#,method_entry_json(caller,None),off));}matched+=1;}}
    }
    format!(r#"{{"ok":true,"target":{},"cursor":{},"next_cursor":{},"total_direct_call_sites":{},"callers":[{}]}}"#,method_entry_json(&target,None),cursor,cursor+out.len(),matched,out.join(","))
}

unsafe fn il2cpp_type_detail(uri: &str) -> String {
    let pairs=match parse_query_pairs(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};let requested=query_pair(&pairs,"type");if requested.is_empty(){return k_json_error("missing_type");}
    let class=find_class_by_full_declaring_name(&requested);if class.is_null(){return k_json_error("class_not_found_or_ambiguous");}
    let fields=enumerate_class_fields(class);let methods=enumerate_class_methods(class);
    format!(r#"{{"ok":true,"requested":"{}","class_pointer":"0x{:x}","fields":{},"methods":{}}}"#,json_escape(&requested),class as usize,fields,methods)
}

unsafe fn il2cpp_object_dump(uri: &str) -> String {
    let pairs=match parse_query_pairs(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};let requested=query_pair(&pairs,"type");let address=match parse_address(&query_pair(&pairs,"address")){Some(v) if v!=0=>v,_=>return k_json_error("invalid_or_missing_address")};
    if requested.is_empty(){return k_json_error("missing_type");}let class=find_class_by_full_declaring_name(&requested);if class.is_null(){return k_json_error("class_not_found_or_ambiguous");}if !is_readable_range(address,16){return k_json_error("object_address_not_readable");}
    let field_ptr=resolve_il2cpp_symbol("il2cpp_class_get_fields");let name_ptr=resolve_il2cpp_symbol("il2cpp_field_get_name");let offset_ptr=resolve_il2cpp_symbol("il2cpp_field_get_offset");if field_ptr.is_null()||name_ptr.is_null()||offset_ptr.is_null(){return k_json_error("field_api_unavailable");}
    let get_fields:unsafe extern "C" fn(*mut c_void,*mut *mut c_void)->*mut c_void=std::mem::transmute(field_ptr);let get_name:unsafe extern "C" fn(*mut c_void)->*const c_char=std::mem::transmute(name_ptr);let get_offset:unsafe extern "C" fn(*mut c_void)->i32=std::mem::transmute(offset_ptr);
    let mut iterator=ptr::null_mut();let mut items=Vec::new();loop{let f=get_fields(class,&mut iterator);if f.is_null(){break;}let off=get_offset(f);if off<0{continue;}let p=address.saturating_add(off as usize);let readable=is_readable_range(p,8);let raw=if readable{format!("{:016x}",std::ptr::read_unaligned::<u64>(p as *const u64))}else{String::new()};items.push(format!(r#"{{"name":"{}","offset":{},"address":"0x{:x}","readable":{},"raw_u64_le_hex":"{}"}}"#,json_escape(&il2cpp_c_string(get_name(f))),off,p,readable,raw));}
    format!(r#"{{"ok":true,"type":"{}","object_address":"0x{:x}","depth":1,"field_count":{},"fields":[{}]}}"#,json_escape(&requested),address,items.len(),items.join(","))
}

// ===== Protocol archive reliability P-stage =====
#[derive(Default)]
struct ProtocolArchiveAudit {
    request_ids: std::collections::BTreeSet<u64>,
    response_ids: std::collections::BTreeSet<u64>,
    request_files: usize,
    response_files: usize,
    request_bytes: u64,
    response_bytes: u64,
    zero_length_files: Vec<String>,
    indexed_length_mismatches: Vec<String>,
}

fn protocol_path_request_id(relative_path: &str, direction: &str) -> Option<u64> {
    let prefix = format!("protocol/{}/", direction);
    let remainder = relative_path.strip_prefix(&prefix)?;
    let component = remainder.split('/').next()?;
    let numeric = if direction == "response" {
        component.split('-').next().unwrap_or(component)
    } else {
        component
    };
    numeric.parse::<u64>().ok()
}

fn protocol_archive_rows(session_id: &str) -> Result<Vec<(i64, String, String, i64, Option<String>, i64)>, String> {
    let connection = open_observation_storage()?;
    let mut statement = connection.prepare(
        "SELECT file_id,relative_path,content_type,byte_length,sha256,created_at_ms \
         FROM observation_files WHERE session_id=?1 AND relative_path LIKE 'protocol/%' \
         ORDER BY file_id"
    ).map_err(|error| format!("prepare_protocol_archive:{}", error))?;
    let mapped = statement.query_map(rusqlite::params![session_id], |row| Ok((
        row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
        row.get::<_, i64>(3)?, row.get::<_, Option<String>>(4)?, row.get::<_, i64>(5)?,
    ))).map_err(|error| format!("query_protocol_archive:{}", error))?;
    let mut rows = Vec::new();
    for row in mapped {
        rows.push(row.map_err(|error| format!("decode_protocol_archive:{}", error))?);
    }
    Ok(rows)
}

fn protocol_file_json(row: &(i64, String, String, i64, Option<String>, i64)) -> String {
    let sha = row.4.as_ref().map(|value| format!("\"{}\"", json_escape(value)))
        .unwrap_or_else(|| "null".to_string());
    format!(r#"{{"file_id":{},"relative_path":"{}","content_type":"{}","byte_length":{},"sha256":{},"created_at_ms":{},"download":"/storage/download?file_id={}"}}"#,
        row.0, json_escape(&row.1), json_escape(&row.2), row.3, sha, row.5, row.0)
}

fn protocol_exchange_export_endpoint(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) { Ok(value) => value, Err(error) => return k_json_error(&error) };
    let session_id = query_pair(&pairs, "session_id");
    if session_id.is_empty() { return k_json_error("missing_session_id"); }
    let request_id = match query_pair(&pairs, "request_id").parse::<u64>() {
        Ok(value) if value > 0 => value,
        _ => return k_json_error("invalid_or_missing_request_id"),
    };
    let rows = match protocol_archive_rows(&session_id) { Ok(value) => value, Err(error) => return k_json_error(&error) };
    let request: Vec<_> = rows.iter().filter(|row| protocol_path_request_id(&row.1, "request") == Some(request_id)).collect();
    let response: Vec<_> = rows.iter().filter(|row| protocol_path_request_id(&row.1, "response") == Some(request_id)).collect();
    let request_json = request.iter().map(|row| protocol_file_json(row)).collect::<Vec<_>>().join(",");
    let response_json = response.iter().map(|row| protocol_file_json(row)).collect::<Vec<_>>().join(",");
    format!(r#"{{"ok":true,"session_id":"{}","request_id":{},"paired":{},"request_file_count":{},"response_file_count":{},"request_files":[{}],"response_files":[{}]}}"#,
        json_escape(&session_id), request_id, !request.is_empty() && !response.is_empty(),
        request.len(), response.len(), request_json, response_json)
}

fn protocol_exchanges_export_endpoint(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) { Ok(value) => value, Err(error) => return k_json_error(&error) };
    let session_id = query_pair(&pairs, "session_id");
    if session_id.is_empty() { return k_json_error("missing_session_id"); }
    let after = query_pair(&pairs, "after_request_id").parse::<u64>().unwrap_or(0);
    let limit = query_pair(&pairs, "limit").parse::<usize>().unwrap_or(200).clamp(1, 1000);
    let rows = match protocol_archive_rows(&session_id) { Ok(value) => value, Err(error) => return k_json_error(&error) };
    let mut request_ids = std::collections::BTreeSet::new();
    let mut response_ids = std::collections::BTreeSet::new();
    for row in &rows {
        if let Some(value) = protocol_path_request_id(&row.1, "request") { request_ids.insert(value); }
        if let Some(value) = protocol_path_request_id(&row.1, "response") { response_ids.insert(value); }
    }
    let selected: Vec<u64> = request_ids.union(&response_ids).copied().filter(|value| *value > after).take(limit).collect();
    let items = selected.iter().map(|request_id| format!(
        r#"{{"request_id":{},"has_request":{},"has_response":{},"paired":{},"export":"/api/sniff/exchange?session_id={}&request_id={}"}}"#,
        request_id, request_ids.contains(request_id), response_ids.contains(request_id),
        request_ids.contains(request_id) && response_ids.contains(request_id),
        json_escape(&session_id), request_id
    )).collect::<Vec<_>>();
    let next = selected.last().copied().unwrap_or(after);
    format!(r#"{{"ok":true,"session_id":"{}","after_request_id":{},"next_request_id":{},"count":{},"exchanges":[{}]}}"#,
        json_escape(&session_id), after, next, items.len(), items.join(","))
}

fn protocol_archive_audit_endpoint(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) { Ok(value) => value, Err(error) => return k_json_error(&error) };
    let session_id = query_pair(&pairs, "session_id");
    if session_id.is_empty() { return k_json_error("missing_session_id"); }
    let rows = match protocol_archive_rows(&session_id) { Ok(value) => value, Err(error) => return k_json_error(&error) };
    let mut audit = ProtocolArchiveAudit::default();
    let session_root = observation_storage_root().join("sessions").join(&session_id);
    for row in &rows {
        let direction = if row.1.starts_with("protocol/request/") { "request" } else if row.1.starts_with("protocol/response/") { "response" } else { continue };
        if let Some(request_id) = protocol_path_request_id(&row.1, direction) {
            if direction == "request" { audit.request_ids.insert(request_id); audit.request_files += 1; audit.request_bytes = audit.request_bytes.saturating_add(row.3.max(0) as u64); }
            else { audit.response_ids.insert(request_id); audit.response_files += 1; audit.response_bytes = audit.response_bytes.saturating_add(row.3.max(0) as u64); }
        }
        if row.3 == 0 { audit.zero_length_files.push(row.1.clone()); }
        match std::fs::metadata(session_root.join(&row.1)) {
            Ok(metadata) if metadata.len() != row.3.max(0) as u64 => audit.indexed_length_mismatches.push(row.1.clone()),
            Err(_) => audit.indexed_length_mismatches.push(row.1.clone()),
            _ => {}
        }
    }
    let missing_response: Vec<u64> = audit.request_ids.difference(&audit.response_ids).copied().collect();
    let orphan_response: Vec<u64> = audit.response_ids.difference(&audit.request_ids).copied().collect();
    let u64_json = |values: &[u64]| values.iter().map(|value| value.to_string()).collect::<Vec<_>>().join(",");
    let path_json = |values: &[String]| values.iter().map(|value| format!("\"{}\"", json_escape(value))).collect::<Vec<_>>().join(",");
    format!(r#"{{"ok":true,"session_id":"{}","request_count":{},"response_count":{},"paired_count":{},"request_file_count":{},"response_file_count":{},"request_bytes":{},"response_bytes":{},"missing_response_ids":[{}],"orphan_response_ids":[{}],"zero_length_files":[{}],"indexed_length_mismatches":[{}]}}"#,
        json_escape(&session_id), audit.request_ids.len(), audit.response_ids.len(),
        audit.request_ids.intersection(&audit.response_ids).count(), audit.request_files, audit.response_files,
        audit.request_bytes, audit.response_bytes, u64_json(&missing_response), u64_json(&orphan_response),
        path_json(&audit.zero_length_files), path_json(&audit.indexed_length_mismatches))
}

fn k_observation_files(domain: &str, uri: &str) -> String {
    let pairs=match parse_query_pairs(uri){Ok(v)=>v,Err(e)=>return k_json_error(&e)};let requested_session=query_pair(&pairs,"session_id");let connection=match open_observation_storage(){Ok(v)=>v,Err(e)=>return k_json_error(&e)};
    let session_id=if requested_session.is_empty(){match ensure_observation_session(){Ok(v)=>v,Err(e)=>return k_json_error(&e)}}else{requested_session};
    let token=domain.replace('/',"_");let like=format!("%{}%",token);
    let mut statement=match connection.prepare("SELECT file_id,relative_path,content_type,byte_length,created_at_ms FROM observation_files WHERE session_id=?1 AND (relative_path LIKE ?2 OR relative_path LIKE '%protocol%') ORDER BY file_id") {Ok(v)=>v,Err(e)=>return k_json_error(&format!("prepare_domain_history:{}",e))};
    let rows=match statement.query_map(rusqlite::params![session_id,like],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?))){Ok(v)=>v,Err(e)=>return k_json_error(&format!("query_domain_history:{}",e))};
    let mut items=Vec::new();for row in rows{let(id,path,ct,len,created)=match row{Ok(v)=>v,Err(e)=>return k_json_error(&format!("decode_domain_history:{}",e))};items.push(format!(r#"{{"file_id":{},"relative_path":"{}","content_type":"{}","byte_length":{},"created_at_ms":{}}}"#,id,json_escape(&path),json_escape(&ct),len,created));}
    format!(r#"{{"ok":true,"domain":"{}","session_id":"{}","evidence_status":"observed_files","count":{},"files":[{}]}}"#,json_escape(domain),json_escape(&session_id),items.len(),items.join(","))
}

unsafe fn inherit_tree_endpoint() -> String { inherit_selected_parent_records_endpoint() }
fn factor_history_endpoint(uri:&str)->String{k_observation_files("factor/history",uri)}

fn k_domain_endpoint(path:&str,uri:&str)->String{
    match path{
        "/factor/history"=>factor_history_endpoint(uri),
        "/factor/stats"=>k_observation_files("factor/stats",uri),
        "/factor/probability_model"=>k_observation_files("factor/probability_model",uri),
        "/factor/breeding_advice"=>k_observation_files("factor/breeding_advice",uri),
        "/api/sniff/exchanges"=>protocol_exchanges_export_endpoint(uri),
        "/api/sniff/exchange"=>protocol_exchange_export_endpoint(uri),
        _=>k_observation_files(path.trim_start_matches('/'),uri),
    }
}
// ===== Unified K complete observation endpoints =====
// ===== Generated succession runtime L support fix =====
// ===== Generated succession runtime decoder L =====
unsafe fn l_array_objects(array: *mut c_void) -> Result<Vec<*mut c_void>, String> {
    if array.is_null() || !is_readable_range(array as usize + 0x18, 8) { return Err("array_not_readable".to_string()); }
    let len = std::ptr::read_unaligned::<usize>((array as usize + 0x18) as *const usize);
    if len > 10000 { return Err(format!("array_length_out_of_range:{}", len)); }
    if len > 0 && !is_readable_range(array as usize + 0x20, len * 8) { return Err("array_elements_not_readable".to_string()); }
    Ok((0..len).map(|i| std::ptr::read_unaligned::<*mut c_void>((array as usize + 0x20 + i * 8) as *const *mut c_void)).collect())
}

unsafe fn l_named_i32(object: *mut c_void, candidates: &[&str]) -> Option<i32> {
    if object.is_null() || !is_readable_range(object as usize, 8) { return None; }
    let class = std::ptr::read_unaligned::<*mut c_void>(object as *const *mut c_void);
    let gf=resolve_il2cpp_symbol("il2cpp_class_get_fields"); let gn=resolve_il2cpp_symbol("il2cpp_field_get_name"); let go=resolve_il2cpp_symbol("il2cpp_field_get_offset");
    if class.is_null() || gf.is_null() || gn.is_null() || go.is_null() { return None; }
    let get_fields: unsafe extern "C" fn(*mut c_void,*mut *mut c_void)->*mut c_void=std::mem::transmute(gf);
    let get_name: unsafe extern "C" fn(*mut c_void)->*const c_char=std::mem::transmute(gn);
    let get_offset: unsafe extern "C" fn(*mut c_void)->i32=std::mem::transmute(go);
    let mut it=ptr::null_mut();
    loop { let f=get_fields(class,&mut it); if f.is_null(){break;} let name=il2cpp_c_string(get_name(f)); if candidates.iter().any(|v|*v==name){let off=get_offset(f);if off>=0&&is_readable_range(object as usize+off as usize,4){return Some(std::ptr::read_unaligned::<i32>((object as usize+off as usize) as *const i32));}} }
    None
}

unsafe fn l_factor_json(factor_class:*mut c_void, object:*mut c_void)->String{
    format!(r#"{{"factor_id":{},"factor_lv":{}}}"#,call_getter_obscured_int(factor_class,object,"get_FactorId"),call_getter_obscured_int(factor_class,object,"get_FactorLv"))
}
unsafe fn l_race_json(race_class:*mut c_void, object:*mut c_void)->String{
    format!(r#"{{"turn":{},"program_id":{},"race_instance_id":{},"frame_order":{},"entry_num":{},"weather":{},"ground_condition":{},"running_style":{},"result_rank":{},"scenario_id":{}}}"#,
      call_getter_obscured_int(race_class,object,"get_Turn"),call_getter_obscured_int(race_class,object,"get_ProgramId"),call_getter_obscured_int(race_class,object,"get_RaceInstanceId"),call_getter_obscured_int(race_class,object,"get_FrameOrder"),call_getter_obscured_int(race_class,object,"get_EntryNum"),call_getter_obscured_int(race_class,object,"get_Weather"),call_getter_obscured_int(race_class,object,"get_GroundCondition"),call_getter_obscured_int(race_class,object,"get_RunningStyle"),call_getter_obscured_int(race_class,object,"get_ResultRank"),call_getter_obscured_int(race_class,object,"get_ScenarioId"))
}
unsafe fn generated_succession_runtime_endpoint()->String{
    if API.is_null(){return k_json_error("api_null");} let image=get_image();if image.is_null(){return k_json_error("image_null");}
    let wdm_class=find_class(image,to_cstr("Gallop").as_ptr(),to_cstr("WorkDataManager").as_ptr());
    let store_class=find_class(image,to_cstr("Gallop").as_ptr(),to_cstr("WorkSuccessionOnlyCharaData").as_ptr());
    let wrapper_class=find_class_by_short_name(image,"GenerateSuccessionCharaData"); let trained_class=find_class_by_short_name(image,"TrainedCharaData");let race_class=find_class_by_short_name(image,"RaceHistoryInfo");let factor_class=find_class_by_short_name(image,"FactorData");let support_class=find_class_by_full_declaring_name("Gallop.WorkTrainedCharaData/SupportCardData");
    if wdm_class.is_null()||store_class.is_null()||wrapper_class.is_null()||trained_class.is_null()||race_class.is_null()||factor_class.is_null()||support_class.is_null(){return k_json_error("required_class_not_found");}
    let wdm=get_singleton(wdm_class);if wdm.is_null(){return k_json_error("work_data_manager_instance_not_found");}let store=call_getter_ref(wdm_class,wdm,"get_SuccessionOnlyCharaData");if store.is_null(){return k_json_error("succession_only_store_not_found");}
    let list=call_getter_ref(store_class,store,"get_GeneratedList");if list.is_null()||!is_readable_range(list as usize+0x18,4){return k_json_error("generated_list_not_found");}let size=std::ptr::read_unaligned::<i32>((list as usize+0x18) as *const i32);if !(0..=100).contains(&size){return k_json_error("generated_list_size_out_of_range");}let items=std::ptr::read_unaligned::<*mut c_void>((list as usize+0x10) as *const *mut c_void);if items.is_null(){return k_json_error("generated_list_items_null");}
    let mut generated=Vec::new();for i in 0..size as usize{let wrapper=std::ptr::read_unaligned::<*mut c_void>((items as usize+0x20+i*8) as *const *mut c_void);if wrapper.is_null(){return k_json_error("generated_wrapper_null");}let position=std::ptr::read_unaligned::<i32>((wrapper as usize+0x10) as *const i32);let trained=call_getter_ref(wrapper_class,wrapper,"get_TrainedCharaData");if trained.is_null(){return k_json_error("trained_chara_null");}
      let factor_array=call_getter_ref(trained_class,trained,"get_FactorDataArray");let race_array=call_getter_ref(trained_class,trained,"get_SingleModeRaceResultArray");let support_array=call_getter_ref(trained_class,trained,"get_SupportCardArray");
      let factors=match l_array_objects(factor_array){Ok(v)=>v.into_iter().map(|x|l_factor_json(factor_class,x)).collect::<Vec<_>>(),Err(e)=>return k_json_error(&format!("factor_{}",e))};let races=match l_array_objects(race_array){Ok(v)=>v.into_iter().map(|x|l_race_json(race_class,x)).collect::<Vec<_>>(),Err(e)=>return k_json_error(&format!("race_{}",e))};let supports=match l_array_objects(support_array){Ok(v)=>v.into_iter().map(|x|format!(r#"{{"position":{},"support_card_id":{},"limit_break_count":{}}}"#,call_getter_obscured_int(support_class,x,"get_Position"),call_getter_obscured_int(support_class,x,"get_SupportCardId"),call_getter_obscured_int(support_class,x,"get_LimitBreakCount"))).collect::<Vec<_>>(),Err(e)=>return k_json_error(&format!("support_{}",e))};
      generated.push(format!(r#"{{"position":{},"card_id":{},"chara_id":{},"scenario_id":{},"single_total_race_num":{},"single_win_num":{},"proper":{{"ground_turf":{},"ground_dirt":{},"distance_short":{},"distance_mile":{},"distance_middle":{},"distance_long":{},"running_nige":{},"running_senko":{},"running_sashi":{},"running_oikomi":{}}},"factors":[{}],"support_cards":[{}],"races":[{}]}}"#,position,call_getter_int(trained_class,trained,"get_CardId"),call_getter_obscured_int(trained_class,trained,"get_CharaId"),call_getter_obscured_int(trained_class,trained,"get_ScenarioId"),call_getter_int(trained_class,trained,"get_SingleTotalRaceNum"),call_getter_obscured_int(trained_class,trained,"get_SingleWinNum"),call_getter_obscured_int(trained_class,trained,"get_ProperGroundTurf"),call_getter_obscured_int(trained_class,trained,"get_ProperGroundDirt"),call_getter_obscured_int(trained_class,trained,"get_ProperDistanceShort"),call_getter_obscured_int(trained_class,trained,"get_ProperDistanceMile"),call_getter_obscured_int(trained_class,trained,"get_ProperDistanceMiddle"),call_getter_obscured_int(trained_class,trained,"get_ProperDistanceLong"),call_getter_obscured_int(trained_class,trained,"get_ProperRunningStyleNige"),call_getter_obscured_int(trained_class,trained,"get_ProperRunningStyleSenko"),call_getter_obscured_int(trained_class,trained,"get_ProperRunningStyleSashi"),call_getter_obscured_int(trained_class,trained,"get_ProperRunningStyleOikomi"),factors.join(","),supports.join(","),races.join(",")));
    }
    format!(r#"{{"ok":true,"scope":"generated_succession_runtime_full","count":{},"storage_order":"generated_list_index","generated":[{}]}}"#,generated.len(),generated.join(","))
}
// ===== Generated succession runtime decoder L =====
// ===== Ramen/Hachimi global durable observation M-stage =====
// ===== Hachimi TextCommon final display observer N-stage =====
static mut TEXT_COMMON_SET_TEXT_ADDR: usize = 0;

// 先执行原始set_text，再读取同一TextCommon对象的get_text。
// 这样同时保存调用输入与该调用返回时组件实际持有的显示文本，不把输入值冒充最终汉化结果。


unsafe fn install_text_common_observer_hook() {
    set_hook_status("ui_text.text_common_set_text", "disabled: candidate preserves host text and localization hooks");
}

// ===== Protocol multi-section event timeline O-stage =====
// ===== Protocol archive reliability P-stage =====
// ===== Next-generation passive init and HookRegistry foundation =====
#[derive(Clone)]
struct FoundationHookRecord {
    hook_id: &'static str,
    role: &'static str,
    assembly: &'static str,
    namespace: &'static str,
    declaring_type: &'static str,
    method: &'static str,
    parameter_types: &'static [&'static str],
    return_type: &'static str,
    module_name: &'static str,
    target_address: usize,
}

struct FoundationInitStateData {
    phase: String,
    generation: u64,
    attempts: u64,
    first_observed_wall_clock_ms: u64,
    last_transition_wall_clock_ms: u64,
    last_transition_monotonic_ns: u64,
}

static FOUNDATION_INIT_STATE: Mutex<Option<FoundationInitStateData>> = Mutex::new(None);

fn foundation_monotonic_ns() -> u64 {
    unsafe {
        let mut value: libc::timespec = std::mem::zeroed();
        if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut value) != 0 {
            return 0;
        }
        (value.tv_sec.max(0) as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(value.tv_nsec.max(0) as u64)
    }
}

unsafe fn foundation_hook_records() -> Vec<FoundationHookRecord> {
    vec![
        FoundationHookRecord {
            hook_id: "protocol.compress_request", role: "core", assembly: "umamusume.dll",
            namespace: "Gallop", declaring_type: "HttpHelper", method: "CompressRequest",
            parameter_types: &["System.Byte[]"], return_type: "System.Byte[]",
            module_name: "libil2cpp.so", target_address: COMPRESS_REQUEST_ADDR,
        },
        FoundationHookRecord {
            hook_id: "protocol.decompress_response", role: "core", assembly: "umamusume.dll",
            namespace: "Gallop", declaring_type: "HttpHelper", method: "DecompressResponse",
            parameter_types: &["System.Byte[]"], return_type: "System.Byte[]",
            module_name: "libil2cpp.so", target_address: DECOMPRESS_RESPONSE_ADDR,
        },
        FoundationHookRecord {
            hook_id: "protocol.www_post", role: "core", assembly: "Cute.Http.Assembly.dll",
            namespace: "Cute.Http", declaring_type: "WWWRequest", method: "Post",
            parameter_types: &["System.String", "System.Byte[]", "System.Collections.Generic.Dictionary<System.String,System.String>"],
            return_type: "UnityEngine.Networking.UnityWebRequestAsyncOperation",
            module_name: "libil2cpp.so", target_address: POST_ADDR,
        },
        FoundationHookRecord {
            hook_id: "protocol.unity_send", role: "core", assembly: "UnityEngine.UnityWebRequestModule.dll",
            namespace: "UnityEngine.Networking", declaring_type: "UnityWebRequest", method: "SendWebRequest",
            parameter_types: &[], return_type: "UnityEngine.Networking.UnityWebRequestAsyncOperation",
            module_name: "libil2cpp.so", target_address: UNITY_SEND_ADDR,
        },
        FoundationHookRecord {
            hook_id: "protocol.unity_completion", role: "core", assembly: "UnityEngine.CoreModule.dll",
            namespace: "UnityEngine", declaring_type: "AsyncOperation", method: "InvokeCompletionEvent",
            parameter_types: &[], return_type: "System.Void",
            module_name: "libil2cpp.so", target_address: UNITY_COMPLETE_ADDR,
        },
        FoundationHookRecord {
            hook_id: "ui.text_common_set_text", role: "optional", assembly: "umamusume.dll",
            namespace: "Gallop", declaring_type: "TextCommon", method: "set_text",
            parameter_types: &["System.String"], return_type: "System.Void",
            module_name: "libil2cpp.so", target_address: TEXT_COMMON_SET_TEXT_ADDR,
        },
    ]
}

fn foundation_parameter_types_json(values: &[&str]) -> String {
    values.iter().map(|value| format!("\"{}\"", json_escape(value)))
        .collect::<Vec<_>>().join(",")
}

fn foundation_hook_record_json(record: &FoundationHookRecord) -> String {
    let address = if record.target_address == 0 {
        "null".to_string()
    } else {
        format!("\"0x{:x}\"", record.target_address)
    };
    let owner = if record.target_address == 0 { "null" } else { "\"hlpatch_legacy_chain\"" };
    let state = if record.target_address == 0 { "not_observed" } else { "legacy_installed_unverified" };
    format!(
        r#"{{"hook_id":"{}","role":"{}","key":{{"assembly":"{}","namespace":"{}","declaring_type":"{}","method":"{}","parameter_types":[{}],"return_type":"{}"}},"method_info":null,"target_address":{},"module_name":"{}","module_base":null,"module_generation":null,"mapping_permissions":null,"alignment_valid":{},"original_prologue_bytes":null,"current_prologue_bytes":null,"prologue_fingerprint":null,"external_hook_present":null,"owner":{},"install_generation":null,"install_state":"{}","trampoline_address":null,"call_count":null,"last_call_monotonic_ns":null,"last_error_stage":null,"last_error_raw":null}}"#,
        json_escape(record.hook_id), json_escape(record.role), json_escape(record.assembly),
        json_escape(record.namespace), json_escape(record.declaring_type), json_escape(record.method),
        foundation_parameter_types_json(record.parameter_types), json_escape(record.return_type), address,
        json_escape(record.module_name), record.target_address != 0 && record.target_address % 4 == 0,
        owner, state
    )
}

fn foundation_legacy_hook_errors() -> Vec<(String, String)> {
    HOOK_STATUS.lock().map(|values| {
        values.iter().filter(|(_, status)| status.starts_with("failed:"))
            .cloned().collect::<Vec<_>>()
    }).unwrap_or_default()
}

unsafe fn foundation_observed_phase(records: &[FoundationHookRecord]) -> (&'static str, &'static str) {
    if API.is_null() {
        return ("waiting_domain", "hachimi_api_null");
    }
    if (*API).il2cpp_get_assembly_image_fn.is_none() {
        return ("waiting_assemblies", "assembly_image_api_unavailable");
    }
    if !GAME_INITIALIZED.load(Ordering::Acquire) {
        return ("probing_core_types", "game_initialization_not_observed");
    }
    let core_total = records.iter().filter(|record| record.role == "core").count();
    let core_observed = records.iter().filter(|record| record.role == "core" && record.target_address != 0).count();
    if core_observed < core_total {
        if !foundation_legacy_hook_errors().is_empty() {
            return ("degraded", "legacy_core_hook_failure_observed");
        }
        return ("installing_core_hooks", "core_hook_address_not_observed");
    }
    ("installing_core_hooks", "core_hooks_not_registry_validated")
}

fn foundation_refresh_state(phase: &str) -> (u64, u64, u64, u64, u64) {
    let now_wall = sniff_timestamp_ms();
    let now_mono = foundation_monotonic_ns();
    let mut state = match FOUNDATION_INIT_STATE.lock() {
        Ok(value) => value,
        Err(poisoned) => poisoned.into_inner(),
    };
    match state.as_mut() {
        Some(value) => {
            value.attempts = value.attempts.saturating_add(1);
            if value.phase != phase {
                value.phase = phase.to_string();
                value.generation = value.generation.saturating_add(1);
                value.last_transition_wall_clock_ms = now_wall;
                value.last_transition_monotonic_ns = now_mono;
            }
        }
        None => {
            *state = Some(FoundationInitStateData {
                phase: phase.to_string(), generation: 1, attempts: 1,
                first_observed_wall_clock_ms: now_wall,
                last_transition_wall_clock_ms: now_wall,
                last_transition_monotonic_ns: now_mono,
            });
        }
    }
    let value = state.as_ref().unwrap();
    (value.generation, value.attempts, value.first_observed_wall_clock_ms,
     value.last_transition_wall_clock_ms, value.last_transition_monotonic_ns)
}

unsafe fn foundation_init_status_endpoint() -> String {
    let records = foundation_hook_records();
    let (phase, blocker) = foundation_observed_phase(&records);
    let (generation, attempts, first_wall, transition_wall, transition_mono) = foundation_refresh_state(phase);
    let core_total = records.iter().filter(|record| record.role == "core").count();
    let core_observed = records.iter().filter(|record| record.role == "core" && record.target_address != 0).count();
    let optional_total = records.iter().filter(|record| record.role == "optional").count();
    let optional_observed = records.iter().filter(|record| record.role == "optional" && record.target_address != 0).count();
    let source_commit = option_env!("HLPATCH_SOURCE_COMMIT")
        .map(|value| format!("\"{}\"", json_escape(value))).unwrap_or_else(|| "null".to_string());
    format!(
        r#"{{"ok":true,"foundation_mode":"passive_observation_only","phase":"{}","ready":false,"readiness_blocker":"{}","generation":{},"attempts":{},"first_observed_wall_clock_ms":{},"last_transition_wall_clock_ms":{},"last_transition_monotonic_ns":{},"hooks":{{"core_total":{},"core_legacy_address_observed":{},"core_registry_validated":0,"optional_total":{},"optional_legacy_address_observed":{}}},"capture_enabled":{},"fingerprints":{{"plugin_version":"{}","source_commit":{},"source_commit_error":{},"game_version":null,"game_version_error":"not_collected_in_foundation","resource_version":null,"resource_version_error":"not_collected_in_foundation","assembly_fingerprint":null,"assembly_fingerprint_error":"not_collected_in_foundation","mdb_sha256":null,"mdb_sha256_error":"not_collected_in_foundation","hook_registry_schema_version":1,"observation_schema_version":null}}}}"#,
        phase, blocker, generation, attempts, first_wall, transition_wall, transition_mono,
        core_total, core_observed, optional_total, optional_observed,
        SNIFF_ENABLED.load(Ordering::Acquire), json_escape(PLUGIN_VERSION), source_commit,
        if option_env!("HLPATCH_SOURCE_COMMIT").is_some() { "null" } else { "\"compile_time_source_commit_unavailable\"" }
    )
}

unsafe fn foundation_hook_registry_endpoint() -> String {
    let records = foundation_hook_records();
    let items = records.iter().map(foundation_hook_record_json).collect::<Vec<_>>().join(",");
    format!(
        r#"{{"ok":true,"schema_version":1,"ownership_model":"legacy_snapshot_not_yet_managed","resolve_validate_commit_active":false,"count":{},"hooks":[{}]}}"#,
        records.len(), items
    )
}

fn foundation_hook_diagnostics_endpoint() -> String {
    let errors = foundation_legacy_hook_errors();
    let items = errors.iter().map(|(hook, error)| format!(
        r#"{{"hook_id":"{}","stage":"legacy_install","raw_error":"{}"}}"#,
        json_escape(hook), json_escape(error)
    )).collect::<Vec<_>>().join(",");
    format!(
        r#"{{"ok":true,"schema_version":1,"diagnostic_source":"legacy_hook_status","failure_count":{},"failures":[{}]}}"#,
        errors.len(), items
    )
}

fn foundation_capture_status_endpoint() -> String {
    format!(
        r#"{{"ok":true,"hooks_installed":"reported_separately_by_registry","capture_enabled":{},"active_mode":"legacy_protocol_capture","capture_generation":null,"change_sequence":null,"control_status":"read_only_foundation"}}"#,
        SNIFF_ENABLED.load(Ordering::Acquire)
    )
}

// ===== Observation storage raw range export A1 =====
fn storage_range_error(stream: &mut std::net::TcpStream, status: &str, error: &str) {
    use std::io::Write;
    let body = format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(error));
    let response = format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status, body.len(), body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn storage_read_range(stream: &mut std::net::TcpStream, uri: &str) {
    use std::io::{Read, Seek, SeekFrom, Write};
    let pairs = match parse_query_pairs(uri) {
        Ok(value) => value,
        Err(error) => {
            storage_range_error(stream, "400 Bad Request", &error);
            return;
        }
    };
    if pairs.iter().filter(|(key, _)| key == "file_id").count() != 1
        || pairs.iter().filter(|(key, _)| key == "offset").count() != 1
        || pairs.iter().filter(|(key, _)| key == "length").count() != 1
    {
        storage_range_error(stream, "400 Bad Request", "missing_or_duplicate_range_parameter");
        return;
    }
    let file_id = match query_pair(&pairs, "file_id").parse::<i64>() {
        Ok(value) if value > 0 => value,
        _ => {
            storage_range_error(stream, "400 Bad Request", "invalid_file_id");
            return;
        }
    };
    let offset = match query_pair(&pairs, "offset").parse::<u64>() {
        Ok(value) => value,
        _ => {
            storage_range_error(stream, "400 Bad Request", "invalid_offset");
            return;
        }
    };
    let requested_length = match query_pair(&pairs, "length").parse::<u64>() {
        Ok(value) if value > 0 => value,
        _ => {
            storage_range_error(stream, "400 Bad Request", "invalid_length");
            return;
        }
    };
    let connection = match open_observation_storage() {
        Ok(value) => value,
        Err(error) => {
            storage_range_error(stream, "500 Internal Server Error", &error);
            return;
        }
    };
    let record = connection.query_row(
        "SELECT session_id,relative_path,byte_length FROM observation_files WHERE file_id=?1",
        rusqlite::params![file_id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
    );
    let (session_id, relative_path, indexed_length) = match record {
        Ok(value) => value,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            storage_range_error(stream, "404 Not Found", "file_not_found");
            return;
        }
        Err(error) => {
            storage_range_error(stream, "500 Internal Server Error", &format!("query_file:{}", error));
            return;
        }
    };
    if indexed_length < 0 {
        storage_range_error(stream, "500 Internal Server Error", "negative_indexed_length");
        return;
    }
    let session_root = observation_storage_root().join("sessions").join(&session_id);
    let target = session_root.join(&relative_path);
    let canonical_root = match session_root.canonicalize() {
        Ok(value) => value,
        Err(error) => {
            storage_range_error(stream, "500 Internal Server Error", &format!("canonical_session_root:{}", error));
            return;
        }
    };
    let canonical_target = match target.canonicalize() {
        Ok(value) => value,
        Err(error) => {
            storage_range_error(stream, "404 Not Found", &format!("canonical_file:{}", error));
            return;
        }
    };
    if !canonical_target.starts_with(&canonical_root) {
        storage_range_error(stream, "409 Conflict", "file_outside_session_root");
        return;
    }
    let mut file = match std::fs::File::open(&canonical_target) {
        Ok(value) => value,
        Err(error) => {
            storage_range_error(stream, "404 Not Found", &format!("open_file:{}", error));
            return;
        }
    };
    let actual_total = match file.metadata() {
        Ok(metadata) if metadata.is_file() => metadata.len(),
        Ok(_) => {
            storage_range_error(stream, "409 Conflict", "indexed_target_not_file");
            return;
        }
        Err(error) => {
            storage_range_error(stream, "500 Internal Server Error", &format!("file_metadata:{}", error));
            return;
        }
    };
    if actual_total != indexed_length as u64 {
        storage_range_error(stream, "409 Conflict", "indexed_length_mismatch");
        return;
    }
    if actual_total == 0 {
        if offset != 0 {
            storage_range_error(stream, "416 Range Not Satisfiable", "offset_out_of_range");
            return;
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 0\r\nAccept-Ranges: bytes\r\nX-HLPATCH-File-Id: {}\r\nX-HLPATCH-File-Length: 0\r\nX-HLPATCH-Range-Start: 0\r\nX-HLPATCH-Range-End-Exclusive: 0\r\nConnection: close\r\n\r\n",
            file_id
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.flush();
        return;
    }
    if offset >= actual_total {
        storage_range_error(stream, "416 Range Not Satisfiable", "offset_out_of_range");
        return;
    }
    let actual_length = requested_length.min(observer_limits::RANGE_BYTES).min(actual_total - offset);
    if let Err(error) = file.seek(SeekFrom::Start(offset)) {
        storage_range_error(stream, "500 Internal Server Error", &format!("seek_file:{}", error));
        return;
    }
    let header = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {}-{}/{}\r\nX-HLPATCH-File-Id: {}\r\nX-HLPATCH-File-Length: {}\r\nX-HLPATCH-Range-Start: {}\r\nX-HLPATCH-Range-End-Exclusive: {}\r\nConnection: close\r\n\r\n",
        actual_length, offset, offset + actual_length - 1, actual_total, file_id,
        actual_total, offset, offset + actual_length
    );
    if stream.write_all(header.as_bytes()).is_err() {
        return;
    }
    let mut remaining = actual_length;
    let mut buffer = [0u8; 65536];
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        let count = match file.read(&mut buffer[..want]) {
            Ok(0) => return,
            Ok(value) => value,
            Err(_) => return,
        };
        if stream.write_all(&buffer[..count]).is_err() {
            return;
        }
        remaining -= count as u64;
    }
    let _ = stream.flush();
}

// ===== Observation storage raw range export A1 =====
// ===== Ordered turn and event JSON export C1 =====
fn turn_event_msgpack_json(value: &rmpv::Value) -> String {
    match value {
        rmpv::Value::Nil => "null".to_string(),
        rmpv::Value::Boolean(value) => value.to_string(),
        rmpv::Value::Integer(value) => value.to_string(),
        rmpv::Value::F32(value) => {
            if value.is_finite() { value.to_string() } else { "null".to_string() }
        }
        rmpv::Value::F64(value) => {
            if value.is_finite() { value.to_string() } else { "null".to_string() }
        }
        rmpv::Value::String(value) => format!("\"{}\"", json_escape(value.as_str().unwrap_or(""))),
        rmpv::Value::Binary(value) => format!(
            r#"{{"messagepack_type":"binary","body_hex":"{}"}}"#,
            hex_encode(value),
        ),
        rmpv::Value::Array(values) => format!(
            "[{}]",
            values.iter().map(turn_event_msgpack_json).collect::<Vec<_>>().join(","),
        ),
        rmpv::Value::Map(values) => {
            let fields = values.iter().map(|(key, value)| {
                let key_text = match key {
                    rmpv::Value::String(text) => text.as_str().unwrap_or("").to_string(),
                    _ => turn_event_msgpack_json(key),
                };
                format!("\"{}\":{}", json_escape(&key_text), turn_event_msgpack_json(value))
            }).collect::<Vec<_>>();
            format!("{{{}}}", fields.join(","))
        }
        rmpv::Value::Ext(kind, value) => format!(
            r#"{{"messagepack_type":"ext","ext_type":{},"body_hex":"{}"}}"#,
            kind, hex_encode(value),
        ),
    }
}

fn turn_event_map_field<'a>(value: &'a rmpv::Value, name: &str) -> Option<&'a rmpv::Value> {
    match value {
        rmpv::Value::Map(fields) => fields.iter().find_map(|(key, value)| {
            match key {
                rmpv::Value::String(text) if text.as_str() == Some(name) => Some(value),
                _ => None,
            }
        }),
        _ => None,
    }
}

fn turn_event_selected_data(value: &rmpv::Value) -> Option<String> {
    let data = turn_event_map_field(value, "data")?;
    let fields = match data {
        rmpv::Value::Map(fields) => fields,
        _ => return None,
    };
    let has_chara = fields.iter().any(|(key, _)| {
        matches!(key, rmpv::Value::String(text) if text.as_str() == Some("chara_info"))
    });
    let has_data_set = fields.iter().any(|(key, _)| {
        matches!(key, rmpv::Value::String(text) if text.as_str().map(|value| value.ends_with("_data_set")).unwrap_or(false))
    });
    if !has_chara || !has_data_set {
        return None;
    }
    let selected = fields.iter().filter_map(|(key, value)| {
        let name = match key {
            rmpv::Value::String(text) => text.as_str()?,
            _ => return None,
        };
        if name == "chara_info" || name == "unchecked_event_array" || name.ends_with("_data_set") {
            Some(format!("\"{}\":{}", json_escape(name), turn_event_msgpack_json(value)))
        } else {
            None
        }
    }).collect::<Vec<_>>();
    Some(format!("{{{}}}", selected.join(",")))
}

fn storage_turn_event_jsons(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) {
        Ok(value) => value,
        Err(error) => return k_json_error(&error),
    };
    let request = match derived_export::Request::parse(&pairs) {
        Ok(value) => value,
        Err(error) => return k_json_error(&error),
    };
    let connection = match open_observation_storage() {
        Ok(value) => value,
        Err(error) => return k_json_error(&error),
    };
    let exists = connection.query_row(
        "SELECT 1 FROM observation_sessions WHERE session_id=?1",
        rusqlite::params![request.session_id], |_| Ok(()),
    );
    if matches!(exists, Err(rusqlite::Error::QueryReturnedNoRows)) {
        return k_json_error("session_not_found");
    }
    if let Err(error) = exists { return k_json_error(&format!("query_session:{}", error)); }
    // Index cursor and row limit are applied before opening or decoding any raw file.
    let mut statement = match connection.prepare(
        "SELECT file_id,session_id,relative_path,byte_length,sha256,created_at_ms FROM observation_files \
         WHERE session_id=?1 AND file_id>?2 AND relative_path LIKE 'protocol/response/%/payload.bin' \
         ORDER BY file_id LIMIT ?3"
    ) {
        Ok(value) => value,
        Err(error) => return k_json_error(&format!("prepare_responses:{}", error)),
    };
    let rows = match statement.query_map(
        rusqlite::params![request.session_id, request.after_file_id, (derived_export::MAX_SCANNED_FILES + 1) as i64],
        |row| Ok(derived_export::IndexedFile {
            file_id: row.get(0)?, session_id: row.get(1)?, relative_path: row.get(2)?,
            byte_length: row.get(3)?, sha256: row.get(4)?, created_at_ms: row.get(5)?,
        })
    ) {
        Ok(value) => value,
        Err(error) => return k_json_error(&format!("query_responses:{}", error)),
    };
    let indexed: Vec<derived_export::IndexedFile> = match rows.collect::<Result<_, _>>() {
        Ok(value) => value,
        Err(error) => return k_json_error(&format!("read_response_index:{}", error)),
    };
    // End the database statement/connection before filesystem work and JSON decoding.
    drop(statement);
    drop(connection);
    let session_root = observation_storage_root().join("sessions").join(&request.session_id);
    match derived_export::export_page(&session_root, &request, indexed, derived_export::decode_turn_event) {
        Ok(value) => value,
        Err(error) => k_json_error(&error),
    }
}

// ===== Ordered turn and event JSON export C1 =====
// ===== Exact single-method IL2CPP probe B1 =====
unsafe fn exact_method_probe(uri: &str) -> String {
    let pairs = match parse_query_pairs(uri) {
        Ok(value) => value,
        Err(error) => return format!(r#"{{"ok":false,"error":"{}"}}"#, json_escape(&error)),
    };
    let declaring_type = query_pair(&pairs, "declaring_type");
    let method_name = query_pair(&pairs, "method");
    if declaring_type.is_empty() || method_name.is_empty() {
        return r#"{"ok":false,"error":"missing_declaring_type_or_method"}"#.to_string();
    }
    let requested_parameter_count = if query_pair(&pairs, "parameter_count").is_empty() {
        None
    } else {
        match query_pair(&pairs, "parameter_count").parse::<u32>() {
            Ok(value) if value <= 64 => Some(value),
            _ => return r#"{"ok":false,"error":"invalid_parameter_count"}"#.to_string(),
        }
    };
    let requested_bytes = if query_pair(&pairs, "max_bytes").is_empty() {
        256usize
    } else {
        match query_pair(&pairs, "max_bytes").parse::<usize>() {
            Ok(value) if value >= 4 && value <= 512 => value,
            _ => return r#"{"ok":false,"error":"invalid_max_bytes"}"#.to_string(),
        }
    };
    let image = get_image();
    if image.is_null() {
        return r#"{"ok":false,"error":"image_null"}"#.to_string();
    }
    let class = find_class_by_short_name(image, &declaring_type);
    if class.is_null() {
        return r#"{"ok":false,"error":"declaring_type_not_found"}"#.to_string();
    }
    let get_methods_ptr = resolve_il2cpp_symbol("il2cpp_class_get_methods");
    let get_name_ptr = resolve_il2cpp_symbol("il2cpp_method_get_name");
    let get_param_count_ptr = resolve_il2cpp_symbol("il2cpp_method_get_param_count");
    let get_param_ptr = resolve_il2cpp_symbol("il2cpp_method_get_param");
    let get_return_ptr = resolve_il2cpp_symbol("il2cpp_method_get_return_type");
    let get_type_name_ptr = resolve_il2cpp_symbol("il2cpp_type_get_name");
    if get_methods_ptr.is_null() || get_name_ptr.is_null() || get_param_count_ptr.is_null()
        || get_param_ptr.is_null() || get_return_ptr.is_null() || get_type_name_ptr.is_null()
    {
        return r#"{"ok":false,"error":"required_il2cpp_symbol_missing"}"#.to_string();
    }
    let get_methods: FnClassGetMethods = std::mem::transmute(get_methods_ptr);
    let get_name: FnMethodGetName = std::mem::transmute(get_name_ptr);
    let get_param_count: unsafe extern "C" fn(*const c_void) -> u32 = std::mem::transmute(get_param_count_ptr);
    let get_param: unsafe extern "C" fn(*const c_void, u32) -> *const c_void = std::mem::transmute(get_param_ptr);
    let get_return: unsafe extern "C" fn(*const c_void) -> *const c_void = std::mem::transmute(get_return_ptr);
    let get_type_name: unsafe extern "C" fn(*const c_void) -> *const c_char = std::mem::transmute(get_type_name_ptr);

    let mut iterator = ptr::null_mut();
    let mut matches: Vec<*const c_void> = Vec::new();
    loop {
        let method_info = get_methods(class, &mut iterator);
        if method_info.is_null() {
            break;
        }
        if il2cpp_c_string(get_name(method_info)) != method_name {
            continue;
        }
        if let Some(expected) = requested_parameter_count {
            if get_param_count(method_info) != expected {
                continue;
            }
        }
        matches.push(method_info);
    }
    if matches.is_empty() {
        return r#"{"ok":false,"error":"method_not_found"}"#.to_string();
    }
    if matches.len() != 1 {
        let counts = matches.iter().map(|method_info| get_param_count(*method_info).to_string())
            .collect::<Vec<_>>().join(",");
        return format!(r#"{{"ok":false,"error":"ambiguous_method","match_count":{},"parameter_counts":[{}]}}"#, matches.len(), counts);
    }

    let method_info = matches[0];
    let method_pointer = if is_readable_range(method_info as usize, std::mem::size_of::<usize>()) {
        std::ptr::read_unaligned::<usize>(method_info as *const usize)
    } else {
        0
    };
    if method_pointer == 0 {
        return r#"{"ok":false,"error":"method_pointer_null"}"#.to_string();
    }
    let readable_bytes = (requested_bytes / 4) * 4;
    if readable_bytes == 0 || !is_readable_range(method_pointer, readable_bytes) {
        return r#"{"ok":false,"error":"method_bytes_not_readable"}"#.to_string();
    }
    let bytes = std::slice::from_raw_parts(method_pointer as *const u8, readable_bytes);
    let mut direct_calls = Vec::new();
    for offset in (0..readable_bytes).step_by(4) {
        let instruction = u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]]);
        if instruction & 0xfc00_0000 == 0x9400_0000 {
            let immediate = ((instruction & 0x03ff_ffff) as i32) << 6 >> 4;
            let target = (method_pointer as i64 + offset as i64 + immediate as i64) as usize;
            direct_calls.push(format!(r#"{{"offset":{},"target":"0x{:x}"}}"#, offset, target));
        }
    }
    let parameter_count = get_param_count(method_info);
    let mut parameter_types = Vec::with_capacity(parameter_count as usize);
    for index in 0..parameter_count {
        let parameter = get_param(method_info, index);
        parameter_types.push(if parameter.is_null() {
            "unresolved".to_string()
        } else {
            il2cpp_c_string(get_type_name(parameter))
        });
    }
    let return_pointer = get_return(method_info);
    let return_type = if return_pointer.is_null() {
        "unresolved".to_string()
    } else {
        il2cpp_c_string(get_type_name(return_pointer))
    };
    let parameters_json = parameter_types.iter()
        .map(|value| format!(r#""{}""#, json_escape(value)))
        .collect::<Vec<_>>().join(",");
    format!(
        r#"{{"ok":true,"scope":"exact_declaring_type_method","declaring_type":"{}","method":"{}","parameter_count":{},"parameter_types":[{}],"return_type":"{}","method_info":"0x{:x}","method_pointer":"0x{:x}","bounded_bytes_length":{},"bounded_bytes_complete":false,"bounded_bytes_hex":"{}","direct_bl_targets":[{}]}}"#,
        json_escape(&declaring_type), json_escape(&method_name), parameter_count, parameters_json,
        json_escape(&return_type), method_info as usize, method_pointer, readable_bytes,
        hex_encode(bytes), direct_calls.join(",")
    )
}

// ===== Exact single-method IL2CPP probe B1 =====
/// 辅助函数：IL2CPP类型枚举转可读名称
fn type_enum_to_name(te: u8) -> String {
    match te {
        1 => "void".to_string(),
        2 => "boolean".to_string(),
        3 => "char".to_string(),
        4 => "i1".to_string(),
        5 => "u1".to_string(),
        6 => "i2".to_string(),
        7 => "u2".to_string(),
        8 => "i4".to_string(),
        9 => "u4".to_string(),
        10 => "i8".to_string(),
        11 => "u8".to_string(),
        12 => "r4".to_string(),
        13 => "r8".to_string(),
        14 => "string".to_string(),
        17 => "ptr".to_string(),
        18 => "byref".to_string(),
        21 => "valuetype".to_string(),
        22 => "class".to_string(),
        24 => "array".to_string(),
        25 => "genericinst".to_string(),
        28 => "cmplx".to_string(),
        29 => "fnptr".to_string(),
        30 => "object".to_string(),
        _ => format!("type_{}", te),
    }
}

/// v3.22.89: /il2cpp/search_methods_page — 搜索方法名HTML页面（A-Z分组下载）
fn search_methods_page() -> String {
    let letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut btns = String::new();
    for ch in letters.chars() {
        btns.push_str(&format!(
            r#"<button class="g" onclick="goLetter('{}')">{}</button> "#,
            ch, ch
        ));
    }
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Search Methods</title><style>body{{font-family:system-ui;max-width:600px;margin:12px auto;padding:0 8px;background:#1a1a2e;color:#e0e0e0}}h1{{color:#4fc3f7;font-size:1.2em;margin:8px 0}}.g{{display:inline-block;margin:4px 2px;padding:8px 12px;background:#16213e;border:1px solid #333;border-radius:4px;color:#fff;cursor:pointer;font-size:14px;min-width:36px;text-align:center}}.g:disabled{{background:#555;color:#333;cursor:default}}.g.ok{{background:#2e7d32;border-color:#4caf50}}.g.run{{background:#e65100;border-color:#ff9800}}input{{width:100%;padding:8px;background:#16213e;border:1px solid #333;border-radius:4px;color:#fff;box-sizing:border-box;font-size:16px}}.p{{margin:8px 0;font-size:0.95em}}.ok{{color:#4caf50}}.err{{color:#ff5252}}#lst{{margin:8px 0;font-size:0.8em;color:#aaa;max-height:300px;overflow-y:auto}}</style></head><body><h1>IL2CPP Method Search</h1><input id="kw" placeholder="keyword (e.g. Motivation)" value="Motivation"><div style="margin:8px 0">{}</div><div class="p">Click a letter to search classes starting with that letter, or click ALL for all classes. Results download as JSON.</div><div class="p" id="pg">Ready</div><div id="lst"></div><script>function goLetter(ch){{var kw=document.getElementById("kw").value;if(!kw){{document.getElementById("pg").innerHTML='<span class="err">Enter a keyword first</span>';return;}}var btn=event.target;btn.disabled=true;btn.className="g run";var url="/il2cpp/search_methods_dl?keyword="+encodeURIComponent(kw)+"&letter="+ch;document.getElementById("pg").innerHTML='<span class="ok">Searching '+ch+'...</span>';fetch(url).then(r=>{{if(!r.ok)throw new Error("HTTP "+r.status);return r.blob();}}).then(blob=>{{var url2=URL.createObjectURL(blob);var a=document.createElement("a");a.href=url2;a.download="search_methods_"+ch+"_"+kw+".json";a.click();URL.revokeObjectURL(url2);btn.className="g ok";btn.disabled=false;document.getElementById("pg").innerHTML='<span class="ok">'+ch+': downloaded!</span>';}}).catch(e=>{{btn.className="g ok";btn.disabled=false;document.getElementById("pg").innerHTML='<span class="err">Error: '+e+'</span>';}});}}</script></body></html>"#,
        btns
    )
}

/// v3.22.89: /il2cpp/search_methods?keyword=X — 跨类搜索方法名
/// 遍历所有IL2CPP类的方法表，按方法名关键词过滤，返回匹配的类名+方法名
/// 用于定位やる気系数等散落在各类中的计算方法
unsafe fn il2cpp_search_methods(keyword: &str, letter: &str) -> String {
    if keyword.is_empty() {
        return r#"{"error":"missing ?keyword= parameter"}"#.to_string();
    }
    let image = get_image();
    if image.is_null() {
        return r#"{"error":"image_null"}"#.to_string();
    }

    // 解析IL2CPP API函数指针
    let get_count_fn = resolve_il2cpp_symbol("il2cpp_image_get_class_count");
    let get_class_fn = resolve_il2cpp_symbol("il2cpp_image_get_class");
    if get_count_fn.is_null() || get_class_fn.is_null() {
        return r#"{"error":"class_enum_api_not_found"}"#.to_string();
    }
    let get_count: FnImageGetClassCount = std::mem::transmute(get_count_fn);
    let get_class: FnImageGetClass = std::mem::transmute(get_class_fn);

    // 方法遍历API
    let get_methods_fn: Option<
        unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *const c_void,
    > = {
        let p = resolve_il2cpp_symbol("il2cpp_class_get_methods");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_name_fn: Option<unsafe extern "C" fn(*const c_void) -> *const c_char> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_name");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_param_count_fn: Option<unsafe extern "C" fn(*const c_void) -> u32> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_param_count");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_return_type_fn: Option<unsafe extern "C" fn(*const c_void) -> *const c_void> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_return_type");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_flags_fn: Option<unsafe extern "C" fn(*const c_void, *mut u32) -> u32> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_flags");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };

    if get_methods_fn.is_none() || method_get_name_fn.is_none() {
        return r#"{"error":"method_enum_api_not_found"}"#.to_string();
    }

    // 类名/命名空间读取
    let get_name_fn = resolve_il2cpp_symbol("il2cpp_class_get_name");
    let get_namespace_fn = resolve_il2cpp_symbol("il2cpp_class_get_namespace");

    let total = get_count(image);
    let search_lower = keyword.to_lowercase();
    let mut matched_methods: Vec<String> = Vec::new();
    let mut classes_with_hits: i32 = 0;
    let max_results = 200; // 限制最多200个方法结果

    for i in 0..total {
        let cls = get_class(image, i);
        if cls.is_null() {
            continue;
        }

        // 读取类名
        let class_name = if !get_name_fn.is_null() {
            let name_fn: FnClassGetName = std::mem::transmute(get_name_fn);
            let cstr = name_fn(cls);
            if cstr.is_null() {
                continue;
            }
            std::ffi::CStr::from_ptr(cstr)
                .to_string_lossy()
                .into_owned()
        } else {
            continue;
        };

        // 读取命名空间
        let namespace = if !get_namespace_fn.is_null() {
            let ns_fn: FnClassGetName = std::mem::transmute(get_namespace_fn);
            let cstr = ns_fn(cls);
            if cstr.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(cstr)
                    .to_string_lossy()
                    .into_owned()
            }
        } else {
            String::new()
        };

        // 按类名首字母过滤（letter参数，A-Z分组下载对策）
        if !letter.is_empty() {
            let first = class_name
                .chars()
                .next()
                .unwrap_or('_')
                .to_ascii_uppercase();
            let target = letter.chars().next().unwrap_or('_').to_ascii_uppercase();
            if first != target {
                continue;
            }
        }

        // 遍历该类的所有方法
        let mut iter: *mut c_void = ptr::null_mut();
        let mut class_hit = false;
        loop {
            let method_info = get_methods_fn.unwrap()(cls, &mut iter);
            if method_info.is_null() {
                break;
            }

            let method_name = {
                let name_ptr = method_get_name_fn.unwrap()(method_info);
                if name_ptr.is_null() {
                    "(null)".to_string()
                } else {
                    let cstr = CStr::from_ptr(name_ptr);
                    cstr.to_string_lossy().into_owned()
                }
            };

            // 跳过构造函数
            if method_name.starts_with('.') {
                continue;
            }

            // 关键词过滤（不区分大小写）
            if !method_name.to_lowercase().contains(&search_lower) {
                continue;
            }

            // 补充信息：参数数、返回类型、是否静态
            let param_count = method_get_param_count_fn
                .map(|f| f(method_info))
                .unwrap_or(0);
            let return_type_str = method_get_return_type_fn
                .map(|f| {
                    let rt = f(method_info);
                    if rt.is_null() {
                        "void".to_string()
                    } else {
                        let te = il2cpp_type_get_type_enum(rt);
                        type_enum_to_name(te)
                    }
                })
                .unwrap_or_else(|| "?".to_string());
            let is_static = method_get_flags_fn
                .map(|f| {
                    let mut iflags: u32 = 0;
                    let flags = f(method_info, &mut iflags);
                    (flags & 0x0010) != 0
                })
                .unwrap_or(false);

            matched_methods.push(format!(
                r#"{{"class":"{}","ns":"{}","method":"{}","params":{},"return_type":"{}","static":{}}}"#,
                class_name, namespace, json_escape(&method_name),
                param_count, return_type_str, is_static
            ));
            class_hit = true;

            if matched_methods.len() >= max_results {
                break;
            }
        }
        if class_hit {
            classes_with_hits += 1;
        }
        if matched_methods.len() >= max_results {
            break;
        }
    }

    format!(
        r#"{{"ok":true,"total_classes":{},"keyword":"{}","classes_with_hits":{},"method_hits":{},"methods":[{}]}}"#,
        total,
        json_escape(keyword),
        classes_with_hits,
        matched_methods.len(),
        matched_methods.join(",")
    )
}

unsafe fn il2cpp_search_float(value_str: &str) -> String {
    let value: f64 = match value_str.parse::<f64>() {
        Ok(v) => v,
        Err(_) => {
            return format!(
                r#"{{"error":"invalid_float","input":"{}"}}"#,
                json_escape(value_str)
            )
        }
    };

    // 获取umamusume.dll基址和大小
    // 通过il2cpp_get_assembly_image获取的image指针，再通过dlsym找到模块基址
    // 更可靠的方式：扫描/proc/self/maps找到umamusume.dll
    let mut base_addr: usize = 0;
    let mut text_size: usize = 0;

    // 读取/proc/self/maps找到umamusume.dll的内存映射
    if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
        for line in maps.lines() {
            if line.contains("umamusume") && line.contains("r-xp") {
                // 格式: start-end r-xp ... path
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.is_empty() {
                    continue;
                }
                let addr_parts: Vec<&str> = parts[0].split('-').collect();
                if addr_parts.len() != 2 {
                    continue;
                }
                if let Ok(start) = usize::from_str_radix(addr_parts[0], 16) {
                    if let Ok(end) = usize::from_str_radix(addr_parts[1], 16) {
                        // 取第一个可执行段作为代码段
                        if base_addr == 0 {
                            base_addr = start;
                            text_size = end - start;
                        }
                    }
                }
            }
        }
    }

    if base_addr == 0 || text_size == 0 {
        return r#"{"error":"cannot_find_umamusume_text_section"}"#.to_string();
    }

    // 限制搜索范围，避免越界（最大32MB代码段）
    if text_size > 32 * 1024 * 1024 {
        text_size = 32 * 1024 * 1024;
    }

    let base_ptr = base_addr as *const u8;
    let f32_bytes = value as f32; // 同时搜索f32和f64编码
    let f32_bits = f32_bytes.to_bits().to_le_bytes();
    let f64_bits = value.to_bits().to_le_bytes();

    let mut f32_matches = Vec::new();
    let mut f64_matches = Vec::new();

    // 搜索f32（4字节对齐）
    for off in (0..text_size.saturating_sub(4)).step_by(4) {
        let ptr = base_ptr.add(off);
        // 安全检查
        if (ptr as usize) < base_addr || (ptr as usize) >= base_addr + text_size {
            continue;
        }
        let b0 = std::ptr::read_unaligned::<u8>(ptr);
        let b1 = std::ptr::read_unaligned::<u8>(ptr.add(1));
        let b2 = std::ptr::read_unaligned::<u8>(ptr.add(2));
        let b3 = std::ptr::read_unaligned::<u8>(ptr.add(3));
        if b0 == f32_bits[0] && b1 == f32_bits[1] && b2 == f32_bits[2] && b3 == f32_bits[3] {
            f32_matches.push(off);
        }
    }

    // 搜索f64（8字节对齐）
    for off in (0..text_size.saturating_sub(8)).step_by(4) {
        let ptr = base_ptr.add(off);
        if (ptr as usize) < base_addr || (ptr as usize) >= base_addr + text_size {
            continue;
        }
        let b0 = std::ptr::read_unaligned::<u8>(ptr);
        let b1 = std::ptr::read_unaligned::<u8>(ptr.add(1));
        let b2 = std::ptr::read_unaligned::<u8>(ptr.add(2));
        let b3 = std::ptr::read_unaligned::<u8>(ptr.add(3));
        let b4 = std::ptr::read_unaligned::<u8>(ptr.add(4));
        let b5 = std::ptr::read_unaligned::<u8>(ptr.add(5));
        let b6 = std::ptr::read_unaligned::<u8>(ptr.add(6));
        let b7 = std::ptr::read_unaligned::<u8>(ptr.add(7));
        if b0 == f64_bits[0]
            && b1 == f64_bits[1]
            && b2 == f64_bits[2]
            && b3 == f64_bits[3]
            && b4 == f64_bits[4]
            && b5 == f64_bits[5]
            && b6 == f64_bits[6]
            && b7 == f64_bits[7]
        {
            f64_matches.push(off);
        }
    }

    // 限制输出数量
    let max_results = 50;
    f32_matches.truncate(max_results);
    f64_matches.truncate(max_results);

    let f32_json: Vec<String> = f32_matches
        .iter()
        .map(|&off| {
            format!(
                r#"{{"offset":"0x{:x}","abs_addr":"0x{:x}"}}"#,
                off,
                base_addr + off
            )
        })
        .collect();
    let f64_json: Vec<String> = f64_matches
        .iter()
        .map(|&off| {
            format!(
                r#"{{"offset":"0x{:x}","abs_addr":"0x{:x}"}}"#,
                off,
                base_addr + off
            )
        })
        .collect();

    format!(
        r#"{{"ok":true,"search_value":{},"f32_encoded":"0x{:08x}","f64_encoded":"0x{:016x}","base_addr":"0x{:x}","text_size":{},"f32_hits":{},"f64_hits":{},"f32_matches":[{}],"f64_matches":[{}]}}"#,
        value,
        (value as f32).to_bits(),
        value.to_bits(),
        base_addr,
        text_size,
        f32_json.len(),
        f64_json.len(),
        f32_json.join(","),
        f64_json.join(",")
    )
}

/// ★ v3.22.89: /il2cpp/search_int?values=800,900,1000,1100,1200
/// 在umamusume所有内存段（代码+只读数据+数据）中搜索整数千分比
/// 心情系数极可能是整数千分比（1200=1.2倍），硬编码在数据表或指令立即数中
/// 搜索所有umamusume段（含r-- data段，不只r-x代码段）
unsafe fn il2cpp_search_int(values_str: &str) -> String {
    // 解析逗号分隔的整数列表
    let values: Vec<u32> = values_str
        .split(',')
        .filter_map(|s| s.trim().parse::<u32>().ok())
        .collect();
    if values.is_empty() {
        return format!(
            r#"{{"error":"no_valid_integers","input":"{}"}}"#,
            json_escape(values_str)
        );
    }
    if values.len() > 20 {
        return r#"{"error":"too_many_values","max":20}"#.to_string();
    }

    let mut total_segments = 0usize;
    let mut total_scanned = 0usize;
    let mut all_matches: Vec<String> = Vec::new();

    // 读取/proc/self/maps，搜索所有umamusume段
    if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
        for line in maps.lines() {
            if !line.contains("umamusume") {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 5 {
                continue;
            }
            let addr_parts: Vec<&str> = parts[0].split('-').collect();
            if addr_parts.len() != 2 {
                continue;
            }
            let start = match usize::from_str_radix(addr_parts[0], 16) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let end = match usize::from_str_radix(addr_parts[1], 16) {
                Ok(e) => e,
                Err(_) => continue,
            };
            let size = end - start;
            let perms = parts[1];
            let mapping = parts.last().unwrap_or(&"");

            if size == 0 {
                continue;
            }
            total_segments += 1;
            total_scanned += size;

            // 限制单段最大扫描（避免超大段超时）
            let scan_size = if size > 256 * 1024 * 1024 {
                256 * 1024 * 1024
            } else {
                size
            };
            let base_ptr = start as *const u8;
            let mut matches_in_segment: Vec<String> = Vec::new();

            for &val in &values {
                if val == 0 {
                    continue;
                } // 跳过0，避免过多匹配
                let le_bytes = val.to_le_bytes();
                let mut found_in_seg = 0usize;

                for off in (0..scan_size.saturating_sub(4)).step_by(4) {
                    let ptr = unsafe { base_ptr.add(off) };
                    let addr = start + off;
                    if addr >= start + scan_size {
                        break;
                    }
                    // 逐字节比对
                    let b0 = unsafe { std::ptr::read_unaligned::<u8>(ptr) };
                    if b0 != le_bytes[0] {
                        continue;
                    }
                    let b1 = unsafe { std::ptr::read_unaligned::<u8>(ptr.add(1)) };
                    if b1 != le_bytes[1] {
                        continue;
                    }
                    let b2 = unsafe { std::ptr::read_unaligned::<u8>(ptr.add(2)) };
                    if b2 != le_bytes[2] {
                        continue;
                    }
                    let b3 = unsafe { std::ptr::read_unaligned::<u8>(ptr.add(3)) };
                    if b3 != le_bytes[3] {
                        continue;
                    }

                    found_in_seg += 1;
                    if found_in_seg > 100 {
                        break;
                    } // 每段每值最多100个匹配
                    matches_in_segment.push(format!(
                        r#"{{"value":{},"addr":"0x{:x}","offset":"0x{:x}"}}"#,
                        val, addr, off
                    ));
                }
            }

            if !matches_in_segment.is_empty() {
                all_matches.push(format!(
                    r#"{{"seg_start":"0x{:x}","seg_end":"0x{:x}","size":{},"perms":"{}","mapping":"{}","hits":{},"matches":[{}]}}"#,
                    start, end, size, perms, mapping,
                    matches_in_segment.len(),
                    matches_in_segment.join(",")
                ));
            }
        }
    }

    if total_segments == 0 {
        return r#"{"error":"cannot_find_umamusume_mapping"}"#.to_string();
    }

    let values_json: Vec<String> = values.iter().map(|v| v.to_string()).collect();
    format!(
        r#"{{"ok":true,"search_values":[{}],"total_segments":{},"total_scanned":{},"segments_with_hits":{},"segments":[{}]}}"#,
        values_json.join(","),
        total_segments,
        total_scanned,
        all_matches.len(),
        all_matches.join(",")
    )
}

/// ★ v3.22.91: /il2cpp/read_mem?addr=0x...&size=4096 (safe /proc/self/mem)
/// 读取任意映射内存地址的原始字节，返回hex dump+ASCII
/// 安全措施：验证地址在/proc/self/maps映射区域内，限制最大65536字节
fn il2cpp_read_mem(addr_str: &str, size_str: &str) -> String {
    let raw_addr = match usize::from_str_radix(
        addr_str.trim_start_matches("0x").trim_start_matches("0X"),
        16,
    ) {
        Ok(a) => a,
        Err(_) => {
            return format!(
                r#"{{"error":"invalid_addr","input":"{}"}}"#,
                json_escape(addr_str)
            )
        }
    };
    let size = size_str.parse::<usize>().unwrap_or(4096);
    if size == 0 || size > 65536 {
        return format!(r#"{{"error":"invalid_size","size":{},"max":65536}}"#, size);
    }
    // ★ v3.22.91: 自动检测偏移量模式。如果addr < 0x1000000，当作SO内偏移
    let mut addr = raw_addr;
    if raw_addr < 0x1000000 {
        if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
            for line in maps.lines() {
                if line.contains("umamusume") && line.contains("r-xp") {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if !parts.is_empty() {
                        let ap: Vec<&str> = parts[0].split('-').collect();
                        if ap.len() == 2 {
                            if let Ok(start) = usize::from_str_radix(ap[0], 16) {
                                addr = start + raw_addr;
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    // 验证地址范围在映射区域内
    if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
        let mut in_mapped = false;
        let mut seg_name = "";
        for line in maps.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 5 {
                continue;
            }
            let ap: Vec<&str> = parts[0].split('-').collect();
            if ap.len() != 2 {
                continue;
            }
            let seg_start = match usize::from_str_radix(ap[0], 16) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let seg_end = match usize::from_str_radix(ap[1], 16) {
                Ok(e) => e,
                Err(_) => continue,
            };
            if addr >= seg_start && (addr + size) <= seg_end {
                in_mapped = true;
                seg_name = parts.last().unwrap_or(&"");
                break;
            }
        }
        if !in_mapped {
            return format!(
                r#"{{"error":"addr_not_mapped","addr":"0x{:x}","size":{}}}"#,
                addr, size
            );
        }
        let _ = seg_name;
    } else {
        return r#"{"error":"cannot_read_maps"}"#.to_string();
    }

    // v3.22.91: 使用pipe+write系统调用安全读取内存
    // 内核copy_from_user在遇到不可读页时返回EFAULT，不会SIGSEGV
    let mut pipe_fds = [-1i32; 2];
    if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
        return r#"{"error":"pipe_failed"}"#.to_string();
    }
    let mut buf = vec![0u8; size];
    let mut total_read = 0usize;
    let page_size = 4096;
    for chunk_start in (0..size).step_by(page_size) {
        let chunk_len = if chunk_start + page_size <= size {
            page_size
        } else {
            size - chunk_start
        };
        let src = (addr + chunk_start) as *const libc::c_void;
        let ret = unsafe { libc::write(pipe_fds[1], src, chunk_len) };
        if ret > 0 {
            let n = ret as usize;
            let mut got = 0usize;
            while got < n {
                let r = unsafe {
                    libc::read(
                        pipe_fds[0],
                        buf[total_read..].as_mut_ptr() as *mut libc::c_void,
                        n - got,
                    )
                };
                if r <= 0 {
                    break;
                }
                got += r as usize;
            }
            total_read += n;
        }
        // ret <= 0: page unreadable, skip (leave as 0x00)
    }
    unsafe {
        libc::close(pipe_fds[0]);
        libc::close(pipe_fds[1]);
    }
    if total_read == 0 {
        return format!(
            r#"{{"error":"read_failed","addr":"0x{:x}","size":{},"bytes_read":0}}"#,
            addr, size
        );
    }
    let mut hex_lines: Vec<String> = Vec::new();
    for off in (0..total_read).step_by(16) {
        let remaining = total_read - off;
        let line_size = if remaining >= 16 { 16 } else { remaining };
        let mut hex = String::new();
        let mut ascii = String::new();
        for i in 0..line_size {
            let b = buf[off + i];
            hex.push_str(&format!("{:02x} ", b));
            ascii.push(if b >= 0x20 && b < 0x7f {
                b as char
            } else {
                '.'
            });
        }
        for _ in line_size..16 {
            hex.push_str("   ");
        }
        hex_lines.push(format!("0x{:08x}:  {} {}", off, hex, ascii));
    }
    format!(
        "addr: 0x{:x}\nsize: {}\nbytes_read: {}\n\n{}",
        addr,
        size,
        total_read,
        hex_lines.join("\n")
    )
}

/// D: /il2cpp/disassemble?class=XXX&method=YYY&bytes=2048
/// 反汇编IL2CPP方法的ARM64指令体，返回hex dump + 浮点常量扫描
/// 安全措施：验证methodPointer在umamusume.dll代码段内、4字节对齐检查、限制最大4096字节
unsafe fn il2cpp_disassemble(class_name: &str, method_name: &str, bytes_limit: usize) -> String {
    // 参数验证
    if class_name.is_empty() || method_name.is_empty() {
        return r#"{"error":"missing class or method parameter"}"#.to_string();
    }
    // 限制最大读取字节数防止闪退（最大4096字节，默认2048）
    let max_bytes: usize = 4096;
    let bytes_limit = if bytes_limit == 0 || bytes_limit > max_bytes {
        2048
    } else {
        bytes_limit
    };

    if API.is_null() {
        return r#"{"error":"api_null"}"#.to_string();
    }
    let image = match get_image() {
        img if !img.is_null() => img,
        _ => return r#"{"error":"image_null"}"#.to_string(),
    };

    // 找到目标类
    let class = find_class_by_short_name(image, class_name);
    if class.is_null() {
        return format!(r#"{{"error":"class_not_found","name":"{}"}}"#, class_name);
    }
    let real_class = get_class_name_from_pointer(class);

    // 解析IL2CPP API函数
    let get_methods_fn: Option<
        unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *const c_void,
    > = {
        let p = resolve_il2cpp_symbol("il2cpp_class_get_methods");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_name_fn: Option<unsafe extern "C" fn(*const c_void) -> *const c_char> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_name");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };

    if get_methods_fn.is_none() || method_get_name_fn.is_none() {
        return r#"{"error":"missing_il2cpp_api"}"#.to_string();
    }

    // 遍历类方法，找到目标方法
    let mut target_method_info: *const c_void = ptr::null();
    let mut iter: *mut c_void = ptr::null_mut();
    loop {
        let mi = get_methods_fn.unwrap()(class, &mut iter);
        if mi.is_null() {
            break;
        }
        let name_ptr = method_get_name_fn.unwrap()(mi);
        if !name_ptr.is_null() {
            let name = CStr::from_ptr(name_ptr).to_string_lossy();
            if name == method_name {
                target_method_info = mi;
                break;
            }
        }
    }

    if target_method_info.is_null() {
        return format!(
            r#"{{"error":"method_not_found","class":"{}","method":"{}"}}"#,
            json_escape(class_name),
            json_escape(method_name)
        );
    }

    // 读取methodPointer（MethodInfo结构体，methodPointer在offset 0）
    // IL2CPP MethodInfo布局：offset 0 = methodPointer (8字节指针，64位)
    let method_ptr =
        std::ptr::read_unaligned::<*const c_void>(target_method_info as *const *const c_void);

    if method_ptr.is_null() {
        return format!(
            r#"{{"error":"method_pointer_null","class":"{}","method":"{}"}}"#,
            json_escape(class_name),
            json_escape(method_name)
        );
    }

    let method_addr = method_ptr as usize;

    // 4字节对齐检查（ARM64指令必须是4字节对齐的）
    if method_addr % 4 != 0 {
        return format!(
            r#"{{"error":"pointer_not_aligned","method_addr":"0x{:x}"}}"#,
            method_addr
        );
    }

    // 安全校验：读取/proc/self/maps确认指针在umamusume.dll代码段内
    let mut code_start: usize = 0;
    let mut code_end: usize = 0;
    if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
        for line in maps.lines() {
            if line.contains("umamusume") {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.is_empty() {
                    continue;
                }
                let addr_parts: Vec<&str> = parts[0].split('-').collect();
                if addr_parts.len() != 2 {
                    continue;
                }
                if let Ok(start) = usize::from_str_radix(addr_parts[0], 16) {
                    if let Ok(end) = usize::from_str_radix(addr_parts[1], 16) {
                        // 合并所有umamusume段（代码段+只读数据段+literal pool）
                        if code_start == 0 || start < code_start {
                            code_start = start;
                        }
                        if end > code_end {
                            code_end = end;
                        }
                    }
                }
            }
        }
    }

    if code_start == 0 || method_addr < code_start || method_addr >= code_end {
        return format!(
            r#"{{"error":"pointer_outside_code_section","method_addr":"0x{:x}","code_start":"0x{:x}","code_end":"0x{:x}"}}"#,
            method_addr, code_start, code_end
        );
    }

    // 计算安全读取字节数（不超出代码段边界，4字节对齐）
    let available_bytes = code_end - method_addr;
    let safe_bytes = available_bytes.min(bytes_limit) & !3;
    if safe_bytes < 16 {
        return format!(
            r#"{{"error":"insufficient_code_bytes","available":{},"method_addr":"0x{:x}"}}"#,
            available_bytes, method_addr
        );
    }

    // 读取方法字节（逐字节read_unaligned，安全检查每个地址）
    let mut bytes = Vec::with_capacity(safe_bytes);
    let mut read_ok = true;
    for i in 0..safe_bytes {
        let byte_ptr = method_ptr as *const u8;
        let addr = byte_ptr as usize + i;
        // 每个字节都检查在代码段内
        if addr < code_start || addr >= code_end {
            read_ok = false;
            break;
        }
        let b = std::ptr::read_unaligned::<u8>(byte_ptr.add(i));
        bytes.push(b);
    }

    if !read_ok || bytes.len() < 16 {
        return r#"{"error":"read_failed"}"#.to_string();
    }

    let bytes_read = bytes.len();

    // 生成hex dump（每16字节一行，适合ARM64分析）
    let mut hex_lines = Vec::new();
    for (i, chunk) in bytes.chunks(16).enumerate() {
        let offset = i * 16;
        let hex: Vec<String> = chunk.iter().map(|b| format!("{:02x}", b)).collect();
        hex_lines.push(format!("{:04x}: {}", offset, hex.join(" ")));
    }

    // 扫描已知浮点常量（やる気系数候选值 + 常见训练系数）
    let known_floats: Vec<(&str, f32)> = vec![
        ("0.6", 0.6),
        ("0.75", 0.75),
        ("0.8", 0.8),
        ("0.9", 0.9),
        ("1.0", 1.0),
        ("1.1", 1.1),
        ("1.2", 1.2),
        ("1.3", 1.3),
        ("1.4", 1.4),
        ("1.5", 1.5),
        ("0.5", 0.5),
        ("2.0", 2.0),
        ("0.7", 0.7),
        ("1.05", 1.05),
        ("1.15", 1.15),
        ("1.25", 1.25),
    ];

    let mut found_constants = Vec::new();

    for (name, val) in &known_floats {
        let f32_bits = val.to_bits().to_le_bytes();
        let f64_val = *val as f64;
        let f64_bits = f64_val.to_bits().to_le_bytes();

        // 搜索f32字节模式（4字节步进，避免误报ARM64指令编码）
        for off in (0..bytes_read.saturating_sub(4)).step_by(4) {
            if bytes[off] == f32_bits[0]
                && bytes[off + 1] == f32_bits[1]
                && bytes[off + 2] == f32_bits[2]
                && bytes[off + 3] == f32_bits[3]
            {
                found_constants.push(format!(
                    r#"{{"name":"{}","type":"f32","offset":{},"hex":"{:02x}{:02x}{:02x}{:02x}"}}"#,
                    name, off, f32_bits[0], f32_bits[1], f32_bits[2], f32_bits[3]
                ));
            }
        }

        // 搜索f64字节模式（8字节，4字节步进）
        if bytes_read >= 8 {
            for off in (0..bytes_read.saturating_sub(8)).step_by(4) {
                if bytes[off..off + 8] == f64_bits[..] {
                    found_constants.push(format!(
                        r#"{{"name":"{}","type":"f64","offset":{},"hex":"{}"}}"#,
                        name,
                        off,
                        f64_bits
                            .iter()
                            .map(|b| format!("{:02x}", b))
                            .collect::<String>()
                    ));
                }
            }
        }
    }

    // 搜索RET指令（0xD65F03C0）标记函数边界
    let ret_bytes: [u8; 4] = [0xC0, 0x03, 0x5F, 0xD6]; // RET的little-endian编码
    let mut ret_offsets = Vec::new();
    for off in (0..bytes_read.saturating_sub(4)).step_by(4) {
        if bytes[off] == ret_bytes[0]
            && bytes[off + 1] == ret_bytes[1]
            && bytes[off + 2] == ret_bytes[2]
            && bytes[off + 3] == ret_bytes[3]
        {
            ret_offsets.push(off);
        }
    }

    let ret_json: Vec<String> = ret_offsets.iter().map(|&off| format!("{}", off)).collect();

    format!(
        r#"{{"ok":true,"class":"{}","real_class":"{}","method":"{}","method_addr":"0x{:x}","bytes_read":{},"code_section":"0x{:x}-0x{:x}","hex_dump":{},"ret_offsets":[{}],"found_constants":[{}]}}"#,
        json_escape(class_name),
        json_escape(&real_class),
        json_escape(method_name),
        method_addr,
        bytes_read,
        code_start,
        code_end,
        json_escape(&hex_lines.join("\n")),
        ret_json.join(","),
        found_constants.join(",")
    )
}

// v3.22.89: 按地址反汇编ARM64指令体（用于分析ExecTraining等方法的子函数调用目标）
// 安全措施：地址必须在umamusume.dll代码段内+4字节对齐+逐字节地址验证+大小限制+RET标记+浮点常量扫描
unsafe fn il2cpp_disassemble_addr(addr_str: &str, bytes_limit: usize) -> String {
    // ★ 先尝试作为绝对地址，失败则尝试作为偏移（base_addr + offset）
    let trimmed = addr_str.trim_start_matches("0x").trim_start_matches("0X");
    let addr_val = match usize::from_str_radix(trimmed, 16) {
        Ok(v) => v,
        Err(_) => {
            return format!(
                r#"{{"error":"invalid_addr_format","received":"{}","hint":"use hex like 0x7336296890"}}"#,
                addr_str
            )
        }
    };

    if addr_val == 0 {
        return r#"{"error":"addr_zero"}"#.to_string();
    }

    // ★ v3.22.91: 自动检测偏移量模式。如果addr < 0x1000000（16MB），当作SO内偏移，需先读取base_addr
    // 注意：search_float返回的abs_addr是绝对地址，不需要此转换；但用户手动传offset时走此路径
    let mut working_addr = addr_val;
    if addr_val < 0x1000000 {
        // 从/proc/self/maps获取umamusume的base_addr
        if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
            for line in maps.lines() {
                if line.contains("umamusume") && line.contains("r-xp") {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if !parts.is_empty() {
                        let addr_parts: Vec<&str> = parts[0].split('-').collect();
                        if addr_parts.len() == 2 {
                            if let Ok(start) = usize::from_str_radix(addr_parts[0], 16) {
                                working_addr = start + addr_val;
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    // 限制最大读取字节数防止闪退（最大4096字节，默认2048）
    let max_bytes: usize = 4096;
    let bytes_limit = if bytes_limit == 0 || bytes_limit > max_bytes {
        2048
    } else {
        bytes_limit
    };

    // 4字节对齐检查（ARM64指令必须是4字节对齐的）
    if working_addr % 4 != 0 {
        return format!(
            r#"{{"error":"addr_not_aligned","addr":"0x{:x}"}}"#,
            working_addr
        );
    }

    // 安全校验：读取/proc/self/maps确认地址在umamusume.dll代码段内
    let mut code_start: usize = 0;
    let mut code_end: usize = 0;
    if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
        for line in maps.lines() {
            if line.contains("umamusume") {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.is_empty() {
                    continue;
                }
                let addr_parts: Vec<&str> = parts[0].split('-').collect();
                if addr_parts.len() != 2 {
                    continue;
                }
                if let Ok(start) = usize::from_str_radix(addr_parts[0], 16) {
                    if let Ok(end) = usize::from_str_radix(addr_parts[1], 16) {
                        // 合并所有umamusume段
                        if code_start == 0 || start < code_start {
                            code_start = start;
                        }
                        if end > code_end {
                            code_end = end;
                        }
                    }
                }
            }
        }
    }

    if code_start == 0 || working_addr < code_start || working_addr >= code_end {
        return format!(
            r#"{{"error":"addr_outside_code_section","addr":"0x{:x}","code_start":"0x{:x}","code_end":"0x{:x}"}}"#,
            working_addr, code_start, code_end
        );
    }

    // 计算安全读取字节数（不超出代码段边界，4字节对齐）
    let available_bytes = code_end - working_addr;
    let safe_bytes = available_bytes.min(bytes_limit) & !3;
    if safe_bytes < 16 {
        return format!(
            r#"{{"error":"insufficient_code_bytes","available":{},"addr":"0x{:x}"}}"#,
            available_bytes, working_addr
        );
    }

    // 读取指令字节（逐字节read_unaligned，安全检查每个地址）
    let src_ptr = working_addr as *const u8;
    let mut bytes = Vec::with_capacity(safe_bytes);
    let mut read_ok = true;
    for i in 0..safe_bytes {
        let byte_addr = working_addr + i;
        // 每个字节都检查在代码段内
        if byte_addr < code_start || byte_addr >= code_end {
            read_ok = false;
            break;
        }
        let b = std::ptr::read_unaligned::<u8>(src_ptr.add(i));
        bytes.push(b);
    }

    if !read_ok || bytes.len() < 16 {
        return r#"{"error":"read_failed"}"#.to_string();
    }

    let bytes_read = bytes.len();

    // 生成hex dump（每16字节一行）
    let mut hex_lines = Vec::new();
    for (i, chunk) in bytes.chunks(16).enumerate() {
        let offset = i * 16;
        let hex: Vec<String> = chunk.iter().map(|b| format!("{:02x}", b)).collect();
        hex_lines.push(format!("{:04x}: {}", offset, hex.join(" ")));
    }

    // 扫描已知浮点常量（やる気系数候选值 + 常见训练系数）
    let known_floats: Vec<(&str, f32)> = vec![
        ("0.6", 0.6),
        ("0.75", 0.75),
        ("0.8", 0.8),
        ("0.9", 0.9),
        ("1.0", 1.0),
        ("1.1", 1.1),
        ("1.2", 1.2),
        ("1.3", 1.3),
        ("1.4", 1.4),
        ("1.5", 1.5),
        ("0.5", 0.5),
        ("2.0", 2.0),
        ("0.7", 0.7),
        ("1.05", 1.05),
        ("1.15", 1.15),
        ("1.25", 1.25),
        // 新增やる気系数相关整数（80/90/100/110/120的整数表示）
        ("80.0", 80.0),
        ("90.0", 90.0),
        ("100.0", 100.0),
        ("110.0", 110.0),
        ("120.0", 120.0),
    ];

    let mut found_constants = Vec::new();

    for (name, val) in &known_floats {
        let f32_bits = val.to_bits().to_le_bytes();
        let f64_val = *val as f64;
        let f64_bits = f64_val.to_bits().to_le_bytes();

        // 搜索f32字节模式（4字节步进）
        for off in (0..bytes_read.saturating_sub(4)).step_by(4) {
            if bytes[off] == f32_bits[0]
                && bytes[off + 1] == f32_bits[1]
                && bytes[off + 2] == f32_bits[2]
                && bytes[off + 3] == f32_bits[3]
            {
                found_constants.push(format!(
                    r#"{{"name":"{}","type":"f32","offset":{},"hex":"{:02x}{:02x}{:02x}{:02x}"}}"#,
                    name, off, f32_bits[0], f32_bits[1], f32_bits[2], f32_bits[3]
                ));
            }
        }

        // 搜索f64字节模式（8字节，4字节步进）
        if bytes_read >= 8 {
            for off in (0..bytes_read.saturating_sub(8)).step_by(4) {
                if bytes[off..off + 8] == f64_bits[..] {
                    found_constants.push(format!(
                        r#"{{"name":"{}","type":"f64","offset":{},"hex":"{}"}}"#,
                        name,
                        off,
                        f64_bits
                            .iter()
                            .map(|b| format!("{:02x}", b))
                            .collect::<String>()
                    ));
                }
            }
        }
    }

    // 搜索RET指令（0xD65F03C0）标记函数边界
    let ret_bytes: [u8; 4] = [0xC0, 0x03, 0x5F, 0xD6];
    let mut ret_offsets = Vec::new();
    for off in (0..bytes_read.saturating_sub(4)).step_by(4) {
        if bytes[off] == ret_bytes[0]
            && bytes[off + 1] == ret_bytes[1]
            && bytes[off + 2] == ret_bytes[2]
            && bytes[off + 3] == ret_bytes[3]
        {
            ret_offsets.push(off);
        }
    }

    // 搜索BL指令（ARM64相对跳转），提取调用目标地址
    let mut bl_targets = Vec::new();
    for off in (0..bytes_read.saturating_sub(4)).step_by(4) {
        let insn = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        // BL指令格式：100101xx xxxxxxxx xxxxxxxx xxxxxxxx (bit31-26=100101)
        if (insn >> 26) == 0b100101 {
            // 解码26位有符号偏移（单位：4字节）
            let imm26 = insn & 0x03FFFFFF;
            // 符号扩展26位到i64
            let offset = if imm26 & 0x02000000 != 0 {
                ((imm26 | 0xFC000000) as u32) as i32 as i64
            } else {
                imm26 as i64
            };
            let target = (working_addr as i64 + (off as i64) + (offset * 4)) as usize;
            bl_targets.push(format!(r#"{{"offset":{},"target":"0x{:x}"}}"#, off, target));
        }
    }

    // 搜索SCVTF指令（整数转浮点）和FMUL/FDIV等浮点运算
    let mut float_ops = Vec::new();
    for off in (0..bytes_read.saturating_sub(4)).step_by(4) {
        let insn = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        // SCVTF: 0001_1110_xxx0_0010_1100_0010_0000_0000 (多格式)
        let is_scvtf = (insn & 0x7F3FFC00) == 0x1E220000
            || (insn & 0x7F3FFC00) == 0x1E620000
            || (insn & 0x5F3FFC00) == 0x4E220000
            || (insn & 0x5F3FFC00) == 0x0E220000;
        // FMUL: 0001_1110_xx10_0000_xxxx_xxxx_xx00_0000
        let is_fmul = (insn & 0x7F20FC00) == 0x1E200800 || (insn & 0x7F20FC00) == 0x1E008400;
        // FDIV: 0001_1110_xx10_0000_xxxx_xxxx_xx00_1100
        let is_fdiv = (insn & 0x7F20FC00) == 0x1E200800 || (insn & 0x7F20FC00) == 0x1E008C00;
        // SDIV/UDIV: 0001_1010_101x_xxxx_0000_xx_xxxx_00001 / 0001_1010_100x_xxxx_0000_xx_xxxx_00001
        let is_sdiv = (insn & 0x7FE0FC00) == 0x1AC00C00;
        let is_udiv = (insn & 0x7FE0FC00) == 0x1AC00800;

        let op_type = if is_scvtf {
            Some("SCVTF")
        } else if is_fmul {
            Some("FMUL")
        } else if is_fdiv {
            Some("FDIV")
        } else if is_sdiv {
            Some("SDIV")
        } else if is_udiv {
            Some("UDIV")
        } else {
            None
        };

        if let Some(t) = op_type {
            float_ops.push(format!(
                r#"{{"offset":{},"type":"{}","hex":"{:02x}{:02x}{:02x}{:02x}"}}"#,
                off,
                t,
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3]
            ));
        }
    }

    let ret_json: Vec<String> = ret_offsets.iter().map(|&off| format!("{}", off)).collect();

    format!(
        r#"{{"ok":true,"addr":"0x{:x}","bytes_read":{},"code_section":"0x{:x}-0x{:x}","hex_dump":{},"ret_offsets":[{}],"found_constants":[{}],"bl_targets":[{}],"float_ops":[{}]}}"#,
        working_addr,
        bytes_read,
        code_start,
        code_end,
        json_escape(&hex_lines.join("\n")),
        ret_json.join(","),
        found_constants.join(","),
        bl_targets.join(","),
        float_ops.join(",")
    )
}

// v3.22.89: 暴力dump全部类的方法目录（类名+方法名+地址+签名+静态标记）
// 支持letter参数按A-Z分组，避免手机端一次性下载数据过大
unsafe fn il2cpp_dump_all_methods(letter: &str) -> String {
    let image = get_image();
    if image.is_null() {
        return r#"{"error":"image_null"}"#.to_string();
    }

    // 解析IL2CPP API函数指针
    let get_count_fn = resolve_il2cpp_symbol("il2cpp_image_get_class_count");
    let get_class_fn = resolve_il2cpp_symbol("il2cpp_image_get_class");
    if get_count_fn.is_null() || get_class_fn.is_null() {
        return r#"{"error":"class_enum_api_not_found"}"#.to_string();
    }
    let get_count: FnImageGetClassCount = std::mem::transmute(get_count_fn);
    let get_class: FnImageGetClass = std::mem::transmute(get_class_fn);

    // 方法遍历API
    let get_methods_fn: Option<
        unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *const c_void,
    > = {
        let p = resolve_il2cpp_symbol("il2cpp_class_get_methods");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_name_fn: Option<unsafe extern "C" fn(*const c_void) -> *const c_char> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_name");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_param_count_fn: Option<unsafe extern "C" fn(*const c_void) -> u32> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_param_count");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_return_type_fn: Option<unsafe extern "C" fn(*const c_void) -> *const c_void> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_return_type");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };
    let method_get_flags_fn: Option<unsafe extern "C" fn(*const c_void, *mut u32) -> u32> = {
        let p = resolve_il2cpp_symbol("il2cpp_method_get_flags");
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute(p))
        }
    };

    // 类名/命名空间读取
    let get_name_fn = resolve_il2cpp_symbol("il2cpp_class_get_name");
    let get_namespace_fn = resolve_il2cpp_symbol("il2cpp_class_get_namespace");

    if get_methods_fn.is_none() || method_get_name_fn.is_none() {
        return r#"{"error":"method_enum_api_not_found"}"#.to_string();
    }

    let total = get_count(image);
    let mut all_classes: Vec<String> = Vec::new();
    let mut total_methods: usize = 0;

    // letter参数：只dump指定首字母的类（A-Z分组），ALL或空=全部
    let filter_letter = letter.trim().to_uppercase();
    let do_filter = !filter_letter.is_empty() && filter_letter != "ALL";

    for i in 0..total {
        let cls = get_class(image, i);
        if cls.is_null() {
            continue;
        }

        // 读取类名
        let class_name = if !get_name_fn.is_null() {
            let name_fn: FnClassGetName = std::mem::transmute(get_name_fn);
            let cstr = name_fn(cls);
            if cstr.is_null() {
                continue;
            }
            std::ffi::CStr::from_ptr(cstr)
                .to_string_lossy()
                .into_owned()
        } else {
            continue;
        };

        // 读取命名空间
        let namespace = if !get_namespace_fn.is_null() {
            let ns_fn: FnClassGetName = std::mem::transmute(get_namespace_fn);
            let cstr = ns_fn(cls);
            if cstr.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(cstr)
                    .to_string_lossy()
                    .into_owned()
            }
        } else {
            String::new()
        };

        // 按首字母过滤
        if do_filter {
            let first = class_name
                .chars()
                .next()
                .unwrap_or('_')
                .to_ascii_uppercase();
            let target = filter_letter
                .chars()
                .next()
                .unwrap_or('_')
                .to_ascii_uppercase();
            if first != target {
                continue;
            }
        }

        // 检查是否枚举（枚举类没有有意义的方法）
        let is_enum_fn: Option<unsafe extern "C" fn(*const c_void) -> bool> = {
            let p = resolve_il2cpp_symbol("il2cpp_class_is_enum");
            if p.is_null() {
                None
            } else {
                Some(std::mem::transmute(p))
            }
        };
        let is_enum = is_enum_fn.map(|f| f(cls)).unwrap_or(false);

        // 遍历该类的所有方法
        let mut methods_arr: Vec<String> = Vec::new();
        let mut iter: *mut c_void = ptr::null_mut();
        loop {
            let method_info = get_methods_fn.unwrap()(cls, &mut iter);
            if method_info.is_null() {
                break;
            }

            let method_name = {
                let name_ptr = method_get_name_fn.unwrap()(method_info);
                if name_ptr.is_null() {
                    "(null)".to_string()
                } else {
                    let cstr = CStr::from_ptr(name_ptr);
                    cstr.to_string_lossy().into_owned()
                }
            };

            // 跳过构造函数(.ctor/.cctor)
            if method_name.starts_with('.') {
                continue;
            }

            // 读取methodPointer（MethodInfo offset 0）
            let method_ptr =
                std::ptr::read_unaligned::<*const c_void>(method_info as *const *const c_void);
            let method_addr = if method_ptr.is_null() {
                0usize
            } else {
                method_ptr as usize
            };

            // 参数数、返回类型、是否静态
            let param_count = method_get_param_count_fn
                .map(|f| f(method_info))
                .unwrap_or(0);
            let return_type_str = method_get_return_type_fn
                .map(|f| {
                    let rt = f(method_info);
                    if rt.is_null() {
                        "void".to_string()
                    } else {
                        let te = il2cpp_type_get_type_enum(rt);
                        type_enum_to_name(te)
                    }
                })
                .unwrap_or_else(|| "?".to_string());
            let is_static = method_get_flags_fn
                .map(|f| {
                    let mut iflags: u32 = 0;
                    let flags = f(method_info, &mut iflags);
                    (flags & 0x0010) != 0
                })
                .unwrap_or(false);

            methods_arr.push(format!(
                r#"{{"name":"{}","addr":"0x{:x}","params":{},"return_type":"{}","static":{}}}"#,
                json_escape(&method_name),
                method_addr,
                param_count,
                return_type_str,
                is_static
            ));
        }

        total_methods += methods_arr.len();

        // 即使没有方法也记录类信息（标记is_enum）
        if !methods_arr.is_empty() || !is_enum {
            all_classes.push(format!(
                r#"{{"class":"{}","ns":"{}","is_enum":{},"method_count":{},"methods":[{}]}}"#,
                json_escape(&class_name),
                json_escape(&namespace),
                is_enum,
                methods_arr.len(),
                methods_arr.join(",")
            ));
        }
    }

    format!(
        r#"{{"ok":true,"total_classes":{},"filtered_classes":{},"total_methods":{},"letter":"{}","classes":[{}]}}"#,
        total,
        all_classes.len(),
        total_methods,
        json_escape(&filter_letter),
        all_classes.join(",")
    )
}
// ===== 路由分发 =====
// 只认 K 批次自己的路径；未命中返回 None，交回 lib.rs 原有链路，保持 404 语义不变。
pub fn dispatch(path: &str, uri: &str) -> Option<String> {
    let body = match path {
        "/api/hook/events" => {
k_domain_endpoint(path, uri)
        }
        "/api/hook/install" => {
k_domain_endpoint(path, uri)
        }
        "/api/hook/list" => {
k_domain_endpoint(path, uri)
        }
        "/api/hook/remove" => {
k_domain_endpoint(path, uri)
        }
        "/api/sniff/exchange" => {
k_domain_endpoint(path, uri)
        }
        "/api/sniff/exchanges" => {
k_domain_endpoint(path, uri)
        }
        "/capture/status" => {
foundation_capture_status_endpoint()
        }
        "/factor/breeding_advice" => {
k_domain_endpoint(path, uri)
        }
        "/factor/candidates" => {
k_domain_endpoint(path, uri)
        }
        "/factor/finish_trace" => {
k_domain_endpoint(path, uri)
        }
        "/factor/history" => {
k_domain_endpoint(path, uri)
        }
        "/factor/probability_model" => {
k_domain_endpoint(path, uri)
        }
        "/factor/roll_trace" => {
k_domain_endpoint(path, uri)
        }
        "/factor/stats" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/candidates" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/cost_trace" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/factor_order" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/factor_priority" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/limits" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/probability_trace" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/race_reserve" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/race_validation" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/request" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/result" => {
k_domain_endpoint(path, uri)
        }
        "/generate_succession/runtime_full" => {
unsafe { generated_succession_runtime_endpoint() }
        }
        "/generate_succession/status" => {
k_domain_endpoint(path, uri)
        }
        "/hooks/diagnostics" => {
foundation_hook_diagnostics_endpoint()
        }
        "/hooks/registry" => {
unsafe { foundation_hook_registry_endpoint() }
        }
        "/il2cpp/call_targets" => {
unsafe { il2cpp_call_targets(uri) }
        }
        "/il2cpp/callers" => {
unsafe { il2cpp_callers(uri) }
        }
        "/il2cpp/enum_values" => {
unsafe { il2cpp_enum_values_capability(uri) }
        }
        "/il2cpp/exact_method" => {
unsafe { exact_method_probe(uri) }
        }
        "/il2cpp/method_by_addr" => {
unsafe { il2cpp_method_by_addr(uri) }
        }
        "/il2cpp/method_detail" => {
unsafe { il2cpp_method_detail(uri) }
        }
        "/il2cpp/method_index_status" => {
method_index_status_endpoint(uri)
        }
        "/il2cpp/nested_types" => {
unsafe { il2cpp_nested_types(uri) }
        }
        "/il2cpp/object_dump" => {
unsafe { il2cpp_object_dump(uri) }
        }
        "/il2cpp/type_detail" => {
unsafe { il2cpp_type_detail(uri) }
        }
        "/inherit/auto_select_trace" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/bonus_params" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/compat_trace" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/deck_runtime" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/deck_validate" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/event_trace" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/factor_table" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/factor_tree" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/friend_rental_context" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/full_compat" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/pair_compat" => {
inherit_pair_compat_endpoint(uri)
        }
        "/inherit/parent_records" => {
unsafe { inherit_selected_parent_records_endpoint() }
        }
        "/inherit/race_compat" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/race_history" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/relation_table" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/selected_parent_records" => {
unsafe { inherit_selected_parent_records_endpoint() }
        }
        "/inherit/selected_parent_runtime" => {
unsafe { inherit_selected_parent_runtime_endpoint() }
        }
        "/inherit/story_succession_flags" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/text_names" => {
k_domain_endpoint(path, uri)
        }
        "/inherit/tree" => {
unsafe { inherit_tree_endpoint() }
        }
        "/inherit/win_saddle_table" => {
k_domain_endpoint(path, uri)
        }
        "/runtime/init_status" => {
unsafe { foundation_init_status_endpoint() }
        }
        "/storage/audit" => {
protocol_archive_audit_endpoint(uri)
        }
        "/storage/capture_resume" => {
            // 3.30 基线没有 recovery 线的抓包队列；这里保持接口存在，writer 恒为 null。
            serde_json::json!({"ok":true,"writer":null,"note":"no_capture_queue_in_330"}).to_string()
        }
        "/storage/download" => {
storage_download(uri)
        }
        "/storage/files" => {
storage_files_endpoint(uri)
        }
        "/storage/flush" => {
storage_flush_endpoint()
        }
        "/storage/recover" => {
storage_recover_endpoint()
        }
        "/storage/session" => {
storage_session_endpoint(uri)
        }
        "/storage/sessions" => {
storage_sessions_endpoint(uri)
        }
        "/storage/status" => {
storage_status_endpoint()
        }
        "/storage/turn_event_jsons" => {
storage_turn_event_jsons(uri)
        }
        _ => return None,
    };
    Some(body)
}
