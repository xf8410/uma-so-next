#!/usr/bin/env python3
"""v3.31.1 前缀捕获：native 探针 + CompressRequest 出口探针。

四处单点插入，全部幂等：
  1. 模块代码（native hook + 出口探针 + 两个端点）插在 capture_sqlcipher_key 之前
  2. ENDPOINTS 表加 /api/prefix/native、/api/prefix/probe
  3. 路由链加两个分支
  4. compress_request_hook_handler 里加出口探针调用

判据（出口探针）：len 必须精确 == 170（>=170 对线上体 dst 也成立，会假阳性），
且连续 3 次的 [4:36] 必须完全相同（前缀=服务器公钥常量）。
数组读取：长度 +0x18、数据 +0x20，不碰 bounds（一维数组 bounds 为 NULL）。
"""
import sys, pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []

MODULE = r'''
// ================= v3.31.1 前缀捕获模块 =================
static LZ4_CALLS: AtomicU64 = AtomicU64::new(0);
static LZ4_LAST_SRC_LEN: AtomicU64 = AtomicU64::new(0);
static LZ4_170_HITS: AtomicU64 = AtomicU64::new(0);
static LZ4_LAST_DECLARED: AtomicU64 = AtomicU64::new(0);
static LZ4_NON_PREFIX: AtomicU64 = AtomicU64::new(0);
static PREFIX_HITS: AtomicU64 = AtomicU64::new(0);
static PREFIX_REJECTS: AtomicU64 = AtomicU64::new(0);
static PREFIX_LATEST_HEX: Mutex<String> = Mutex::new(String::new());
static mut LZ4_COMPRESS_ADDR: usize = 0;
static mut LZ4_COMPRESS_TRAMPOLINE: usize = 0;

static PROBE_ENABLED: AtomicBool = AtomicBool::new(false);
static PROBE_HITS: AtomicU64 = AtomicU64::new(0);
static PROBE_LEN: AtomicU64 = AtomicU64::new(0);
static PROBE_HEAD: Mutex<String> = Mutex::new(String::new());
static PROBE_PUBKEY: Mutex<String> = Mutex::new(String::new());
static PROBE_TAIL20: Mutex<String> = Mutex::new(String::new());
static PROBE_EQ170: AtomicBool = AtomicBool::new(false);
static PROBE_SAME_PUBKEY: AtomicBool = AtomicBool::new(false);
static PROBE_PUBKEY_HISTORY: Mutex<Vec<String>> = Mutex::new(Vec::new());

type Lz4CompressExtFn =
    unsafe extern "C" fn(*const u8, *mut u8, libc::c_int, libc::c_int) -> libc::c_int;

unsafe extern "C" fn prefix_lz4_hook(
    src: *const u8,
    dst: *mut u8,
    src_len: libc::c_int,
    dst_cap: libc::c_int,
) -> libc::c_int {
    let tramp = LZ4_COMPRESS_TRAMPOLINE;
    let ret = if tramp != 0 {
        let f: Lz4CompressExtFn = std::mem::transmute(tramp);
        f(src, dst, src_len, dst_cap)
    } else {
        -1
    };
    LZ4_CALLS.fetch_add(1, Ordering::Relaxed);
    LZ4_LAST_SRC_LEN.store(src_len as u64, Ordering::Relaxed);
    if !src.is_null() && src_len >= 170 {
        // 实测：src = 170B 前缀 + msgpack，故 declared(166) != src_len-4，不能据此判否
        let head = std::slice::from_raw_parts(src, 4);
        let declared = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        LZ4_LAST_DECLARED.store(declared as u64, Ordering::Relaxed);
        if declared == 166 {
            LZ4_170_HITS.fetch_add(1, Ordering::Relaxed);
            let bytes = std::slice::from_raw_parts(src, 170);
            let probe = &bytes[4..12];
            let zeros = probe.iter().filter(|b| **b == 0).count();
            let ascii = probe.iter().filter(|b| (0x20..0x7f).contains(*b)).count();
            if zeros <= 2 && ascii <= 6 {
                let hex = hex_encode(bytes);
                if let Ok(mut g) = PREFIX_LATEST_HEX.lock() {
                    *g = hex;
                }
                PREFIX_HITS.fetch_add(1, Ordering::Relaxed);
            } else {
                PREFIX_REJECTS.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            LZ4_NON_PREFIX.fetch_add(1, Ordering::Relaxed);
        }
    }
    ret
}

unsafe fn install_prefix_capture() -> bool {
    if LZ4_COMPRESS_ADDR != 0 {
        return true;
    }
    let addr = resolve_module_symbol("libnative.so", "LZ4_compress_default_ext");
    if addr == 0 {
        set_hook_status("prefix.native", "failed:symbol_not_found");
        return false;
    }
    if !interceptor_hook(addr, prefix_lz4_hook as usize) {
        set_hook_status("prefix.native", "failed:hook_rejected");
        return false;
    }
    LZ4_COMPRESS_ADDR = addr;
    LZ4_COMPRESS_TRAMPOLINE = interceptor_get_trampoline(prefix_lz4_hook as usize);
    set_hook_status("prefix.native", "hooked");
    true
}

fn prefix_native_endpoint(uri: &str) -> String {
    unsafe {
        install_prefix_capture();
    }
    if parse_query(uri, "reset") == "1" {
        if let Ok(mut g) = PREFIX_LATEST_HEX.lock() {
            g.clear();
        }
        PREFIX_HITS.store(0, Ordering::Relaxed);
        PREFIX_REJECTS.store(0, Ordering::Relaxed);
        LZ4_CALLS.store(0, Ordering::Relaxed);
        LZ4_LAST_SRC_LEN.store(0, Ordering::Relaxed);
        LZ4_170_HITS.store(0, Ordering::Relaxed);
    }
    let hex = match PREFIX_LATEST_HEX.lock() {
        Ok(g) => g.clone(),
        Err(_) => String::new(),
    };
    let tail20 = if hex.len() >= 112 {
        format!("\"{}\"", &hex[72..112])
    } else {
        "null".to_string()
    };
    let hex_json = if hex.is_empty() {
        "null".to_string()
    } else {
        format!("\"{}\"", hex)
    };
    unsafe {
        format!(
            r#"{{"ok":{},"hooked":{},"addr":"0x{:x}","calls":{},"last_src_len":{},"last_declared":{},"non_prefix":{},"src_is_170":{},"hits":{},"rejects":{},"tail20":{},"hex":{}}}"#,
            !hex.is_empty(),
            LZ4_COMPRESS_ADDR != 0,
            LZ4_COMPRESS_ADDR,
            LZ4_CALLS.load(Ordering::Relaxed),
            LZ4_LAST_SRC_LEN.load(Ordering::Relaxed),
            LZ4_LAST_DECLARED.load(Ordering::Relaxed),
            LZ4_NON_PREFIX.load(Ordering::Relaxed),
            LZ4_LAST_SRC_LEN.load(Ordering::Relaxed) >= 170,
            PREFIX_HITS.load(Ordering::Relaxed),
            PREFIX_REJECTS.load(Ordering::Relaxed),
            tail20,
            hex_json,
        )
    }
}

fn probe_record_exit(out: &[u8]) {
    if !PROBE_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    // 合理性检查：长度异常一律跳过，避免读到非预期对象
    if out.len() < 88 || out.len() > 1_048_576 {
        return;
    }
    PROBE_HITS.fetch_add(1, Ordering::Relaxed);
    PROBE_LEN.store(out.len() as u64, Ordering::Relaxed);
    let head_n = out.len().min(16);
    if let Ok(mut g) = PROBE_HEAD.lock() {
        *g = hex_encode(&out[..head_n]);
    }
    PROBE_EQ170.store(out.len() == 170, Ordering::Relaxed);
    if out.len() >= 56 {
        let pubkey = hex_encode(&out[4..36]);
        let tail = hex_encode(&out[36..56]);
        if let Ok(mut g) = PROBE_PUBKEY.lock() {
            *g = pubkey.clone();
        }
        if let Ok(mut g) = PROBE_TAIL20.lock() {
            *g = tail;
        }
        if let Ok(mut h) = PROBE_PUBKEY_HISTORY.lock() {
            h.push(pubkey);
            if h.len() > 3 {
                h.remove(0);
            }
            let same = h.len() >= 3 && h.iter().all(|x| *x == h[0]);
            PROBE_SAME_PUBKEY.store(same, Ordering::Relaxed);
        }
    }
}

fn prefix_probe_endpoint(uri: &str) -> String {
    let on = parse_query(uri, "on");
    if on == "1" {
        PROBE_ENABLED.store(true, Ordering::Relaxed);
    } else if on == "0" {
        PROBE_ENABLED.store(false, Ordering::Relaxed);
    }
    if parse_query(uri, "reset") == "1" {
        PROBE_HITS.store(0, Ordering::Relaxed);
        PROBE_LEN.store(0, Ordering::Relaxed);
        PROBE_EQ170.store(false, Ordering::Relaxed);
        PROBE_SAME_PUBKEY.store(false, Ordering::Relaxed);
        if let Ok(mut g) = PROBE_HEAD.lock() { g.clear(); }
        if let Ok(mut g) = PROBE_PUBKEY.lock() { g.clear(); }
        if let Ok(mut g) = PROBE_TAIL20.lock() { g.clear(); }
        if let Ok(mut h) = PROBE_PUBKEY_HISTORY.lock() { h.clear(); }
    }
    let j = |m: &Mutex<String>| -> String {
        match m.lock() {
            Ok(g) if !g.is_empty() => format!("\"{}\"", *g),
            _ => "null".to_string(),
        }
    };
    let samples = PROBE_PUBKEY_HISTORY.lock().map(|h| h.len()).unwrap_or(0);
    format!(
        r#"{{"ok":true,"enabled":{},"hits":{},"len":{},"eq170":{},"same_pubkey_3":{},"samples":{},"head16":{},"pubkey32":{},"tail20":{}}}"#,
        PROBE_ENABLED.load(Ordering::Relaxed),
        PROBE_HITS.load(Ordering::Relaxed),
        PROBE_LEN.load(Ordering::Relaxed),
        PROBE_EQ170.load(Ordering::Relaxed),
        PROBE_SAME_PUBKEY.load(Ordering::Relaxed),
        samples,
        j(&PROBE_HEAD),
        j(&PROBE_PUBKEY),
        j(&PROBE_TAIL20),
    )
}
// ================= /v3.31.1 前缀捕获模块 =================

'''

# 1) 模块
if "v3.31.1 前缀捕获模块" not in text:
    anchor = "unsafe fn capture_sqlcipher_key("
    if anchor not in text:
        sys.exit("anchor not found: capture_sqlcipher_key")
    text = text.replace(anchor, MODULE + anchor, 1)
    changed.append("module")

# 2) 端点表
for ep in ["/api/prefix/native", "/api/prefix/probe"]:
    if f'"{ep}"' not in text:
        anchor = '    "/api/sniff",'
        if anchor not in text:
            sys.exit("anchor not found: ENDPOINTS /api/sniff")
        text = text.replace(anchor, f'    "{ep}",\n' + anchor, 1)
        changed.append(f"endpoint {ep}")

# 3) 路由
if 'path == "/api/prefix/native"' not in text:
    anchor = '    } else if path == "/api/sniff" {'
    if anchor not in text:
        sys.exit("anchor not found: router /api/sniff")
    repl = ('    } else if path == "/api/prefix/probe" {\n'
            '        prefix_probe_endpoint(&full_uri)\n'
            '    } else if path == "/api/prefix/native" {\n'
            '        prefix_native_endpoint(&full_uri)\n' + anchor)
    text = text.replace(anchor, repl, 1)
    changed.append("router")

# 4) 出口探针调用
if "probe_record_exit(&out)" not in text:
    anchor = "        let compressed = original(data);"
    if anchor not in text:
        sys.exit("anchor not found: compress handler")
    repl = (anchor + "\n"
            "        if !compressed.is_null() {\n"
            "            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {\n"
            "                let out = read_il2cpp_byte_array(compressed);\n"
            "                probe_record_exit(&out);\n"
            "            }));\n"
            "        }")
    text = text.replace(anchor, repl, 1)
    changed.append("exit probe")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print(f"ci_patch42: {changed or 'already applied'}")
