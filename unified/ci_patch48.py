#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch48 —— 抓 170B 前缀（hook libnative 的 LZ4 加密入口）+ 自查端点。

## 背景

基线 lib.rs（3.30 系列）里 `LZ4_compress_default_ext` 字符串 0 命中 —— 它没有挂 LZ4。
所以拿不到 src（170B 前缀 + msgpack），也就拿不到 A1/A4/UDID/random。

本 patch 用现成的 `resolve_module_symbol("libnative.so", "LZ4_compress_default_ext")`
+ `interceptor_hook` 挂上去，在游戏每次发包时采样一次。

## 端点

    GET /api/prefix          → {"ok":true,"len":170,"declared":166,"sid":"...","hex":"...","wire_len":N,"wire":"..."}
    GET /api/prefix/diag     → hooked / hook_addr / armed / calls / hit_166 / hit_116 / prefix_len
    GET /api/prefix/reset    → 重新武装（采样一次性，命中后 disarm）

## 锚点

| # | 锚点 | 做什么 |
|---|---|---|
| 1 | `\\n    "/mdb/raw",\\n` | 加 3 个表项 |
| 2 | `    } else if path.starts_with("/mdb/raw") {` | 前插 3 个分支 |
| 3 | `fn mdb_raw_query(` | 前插整套函数 |
| 4 | `unsafe fn install_api_sniff_hooks() {` | 函数体开头插 `px_install();` |

退出码：0 = 已应用或本来就是；1 = 锚点缺失。
"""

from __future__ import annotations
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "hachimi_ura_plugin" / "src" / "lib.rs"
MARK = "// ci_patch48:"

LIST_ANCHOR = '\n    "/mdb/raw",\n'
LIST_NEW = '''
    "/api/prefix",
    "/api/prefix/diag",
    "/api/prefix/reset",
'''

ROUTE_ANCHOR = '    } else if path.starts_with("/mdb/raw") {'
ROUTE_NEW = '''    } else if path.starts_with("/api/prefix/reset") {
        // ci_patch48: 重新武装采样
        PX_ARMED.store(true, Ordering::Release);
        r#"{"ok":true,"armed":true}"#.to_string()
    } else if path.starts_with("/api/prefix/diag") {
        // ci_patch48: 抓取诊断
        px_diag()
    } else if path.starts_with("/api/prefix") {
        // ci_patch48: 读缓存的 170B 前缀 + wire
        px_read()
'''

FN_ANCHOR = "fn mdb_raw_query("
FUNCS = r'''// ci_patch48: 170B 前缀抓取（hook libnative 的 LZ4 加密入口）
static PX_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static mut PX_HOOK_ADDR: usize = 0;
static mut PX_LEN: usize = 0;
static mut PX_DECLARED: u32 = 0;
static mut PX_CALLS: u64 = 0;
static mut PX_HIT_166: u64 = 0;
static mut PX_HIT_116: u64 = 0;
static mut PX_PREFIX: [u8; 256] = [0u8; 256];
static mut PX_WIRE: [u8; 8192] = [0u8; 8192];
static mut PX_WIRE_LEN: usize = 0;

type PxLz4Fn = unsafe extern "C" fn(*const u8, *mut u8, i32, i32) -> i32;

unsafe extern "C" fn px_compress_hook(src: *const u8, dst: *mut u8, src_size: i32, dst_cap: i32) -> i32 {
    PX_CALLS = PX_CALLS.wrapping_add(1);
    let mut want: usize = 0;
    if !src.is_null() && src_size >= 4 {
        let declared = std::ptr::read_unaligned(src as *const u32);
        if declared == 166 {
            PX_HIT_166 = PX_HIT_166.wrapping_add(1);
            if src_size >= 170 { want = 170; }
        } else if declared == 116 {
            PX_HIT_116 = PX_HIT_116.wrapping_add(1);
            if src_size >= 120 { want = 120; }
        }
    }
    let tramp = interceptor_get_trampoline(px_compress_hook as usize);
    if tramp == 0 { return -1; }
    let f: PxLz4Fn = std::mem::transmute(tramp);
    let ret = f(src, dst, src_size, dst_cap);
    if want > 0 && !dst.is_null() && ret > 0
        && PX_ARMED.compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire).is_ok()
    {
        let n = want.min(256);
        std::ptr::copy_nonoverlapping(src, PX_PREFIX.as_mut_ptr(), n);
        PX_LEN = n;
        PX_DECLARED = std::ptr::read_unaligned(src as *const u32);
        let wl = (ret as usize).min(8192);
        std::ptr::copy_nonoverlapping(dst, PX_WIRE.as_mut_ptr(), wl);
        PX_WIRE_LEN = wl;
    }
    ret
}

unsafe fn px_install() {
    if PX_HOOK_ADDR != 0 { return; }
    let addr = resolve_module_symbol("libnative.so", "LZ4_compress_default_ext");
    if addr == 0 {
        set_hook_status("px.lz4", "symbol_not_found");
        return;
    }
    if interceptor_hook(addr, px_compress_hook as usize) {
        PX_HOOK_ADDR = addr;
        set_hook_status("px.lz4", &format!("hooked@0x{:x}", addr));
        ura_log(3, &format!("px: LZ4 hooked at 0x{:x}", addr));
    } else {
        set_hook_status("px.lz4", "interceptor_hook_failed");
    }
}

fn px_read() -> String {
    unsafe {
        if PX_LEN == 0 {
            return r#"{"ok":false,"error":"no_prefix_captured_yet","hint":"让游戏发一次请求，或先 /api/prefix/reset"}"#.to_string();
        }
        let p = std::slice::from_raw_parts(PX_PREFIX.as_ptr(), PX_LEN);
        let w = std::slice::from_raw_parts(PX_WIRE.as_ptr(), PX_WIRE_LEN);
        let sid = if PX_LEN >= 72 { hex_encode(&p[56..72]) } else { String::new() };
        format!(
            r#"{{"ok":true,"len":{},"declared":{},"sid":"{}","hex":"{}","wire_len":{},"wire":"{}"}}"#,
            PX_LEN, PX_DECLARED, sid, hex_encode(p), PX_WIRE_LEN, hex_encode(w)
        )
    }
}

fn px_diag() -> String {
    unsafe {
        format!(
            r#"{{"ok":true,"hooked":{},"hook_addr":"0x{:x}","armed":{},"calls":{},"declared_last":{},"hit_166":{},"hit_116":{},"prefix_len":{},"wire_len":{}}}"#,
            PX_HOOK_ADDR != 0, PX_HOOK_ADDR, PX_ARMED.load(Ordering::Acquire),
            PX_CALLS, PX_DECLARED, PX_HIT_166, PX_HIT_116, PX_LEN, PX_WIRE_LEN
        )
    }
}

fn mdb_raw_query('''

INSTALL_ANCHOR = "unsafe fn install_api_sniff_hooks() {"
INSTALL_NEW = "unsafe fn install_api_sniff_hooks() {\n    px_install(); // ci_patch48: 挂 LZ4 抓前缀"


def apply(text: str) -> str:
    if MARK in text:
        print("[48] 已应用，跳过")
        return text
    ok = 0
    if LIST_ANCHOR in text:
        text = text.replace(LIST_ANCHOR, LIST_ANCHOR + LIST_NEW, 1); ok += 1; print("[48] 表项 +3")
    else:
        print("[48] ✗ 表项锚点缺失")
    if ROUTE_ANCHOR in text:
        text = text.replace(ROUTE_ANCHOR, ROUTE_NEW + ROUTE_ANCHOR, 1); ok += 1; print("[48] 路由 +3")
    else:
        print("[48] ✗ 路由锚点缺失")
    if FN_ANCHOR in text:
        text = text.replace(FN_ANCHOR, FUNCS, 1); ok += 1; print("[48] 函数体插入")
    else:
        print("[48] ✗ 函数锚点缺失")
    if INSTALL_ANCHOR in text:
        text = text.replace(INSTALL_ANCHOR, INSTALL_NEW, 1); ok += 1; print("[48] 安装点插入")
    else:
        print("[48] ✗ 安装锚点缺失")
    print(f"[48] 完成 {ok}/4")
    return text


def main() -> int:
    if not LIB.exists():
        print(f"[48] 找不到 {LIB}")
        return 1
    src = LIB.read_text(encoding="utf-8")
    out = apply(src)
    if out != src:
        LIB.write_text(out, encoding="utf-8")
        print(f"[48] 已写入（{len(out)} 字符）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
