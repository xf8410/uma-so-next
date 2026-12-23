#!/usr/bin/env python3
"""把 race_capture 探针（722）接进 lib.rs。单点注入，幂等。

  1. `mod offsets_722;` 后加 `mod race_capture;`
  2. ENDPOINTS 表登记三端点（先登记再派发，端口仍 18765）
  3. handle_http 解析出 path/full_uri 后加 race_capture::dispatch
     （与 ci_patch42 watch_fault 同款活链头部插入，boot gate 之前，
       状态端点不碰游戏内存）
  4. DecompressResponse trampoline 原函数返回后加 C1 观察者回调
     （不新增同址 hook；先透传后观察，返回值原样）
  5. install_api_sniff_hooks 尾部：登记 C1 hook 状态；
     仅配置开启时按名解析并安装 C2 Deserialize 对照 hook

探针默认关：配置 Download/uma_so/race_capture.json 不存在/解析失败 = 关，
C2 不安装、C1 观察者 no-op。方案见 docs/RACE-CAPTURE-PROBE.md。
"""
import re
import sys
import pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []

# --- 1. mod 声明 ---
if "mod race_capture;" not in text:
    anchor = "mod offsets_722;"
    if anchor not in text:
        sys.exit("anchor not found: mod offsets_722;")
    text = text.replace(anchor, anchor + "\nmod race_capture;", 1)
    changed.append("mod race_capture")

# --- 2. ENDPOINTS 登记 ---
if '"/race-capture/status"' not in text:
    anchor = '    "/update/status",\n];'
    if anchor not in text:
        sys.exit("anchor not found: ENDPOINTS tail")
    repl = (
        '    "/update/status",\n'
        '    "/race-capture/status",\n'
        '    "/race-capture/disable",\n'
        '    "/race-capture/probe-on",\n'
        '    "/race-capture/probe-off",\n'
        '    "/race-capture/manifest",\n'
        '];'
    )
    text = text.replace(anchor, repl, 1)
    changed.append("endpoints registered")

# --- 3. handle_http dispatch（full_uri 解析后，watch_fault 块之前）---
if "race_capture::dispatch" not in text:
    m = re.search(
        r"fn\s+handle_http\s*\([^)]*\)\s*(?:->[^{]+)?\{.*?(let\s+full_uri\s*=[^;]+;)",
        text,
        re.S,
    )
    if not m:
        sys.exit("anchor not found: fn handle_http(...) + let full_uri = ...;")
    block = (
        "\n    if let Some(_rc) = crate::race_capture::dispatch(&path, req) {\n"
        "        let _rc_resp = format!(\n"
        '            "HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\n'
        'Content-Length: {}\\r\\nConnection: close\\r\\n\\r\\n{}",\n'
        "            _rc.len(), _rc\n"
        "        );\n"
        "        let _ = stream.write_all(_rc_resp.as_bytes());\n"
        "        return;\n"
        "    }"
    )
    insert_at = m.end(1)
    text = text[:insert_at] + block + text[insert_at:]
    changed.append("handle_http dispatch")

# --- 4. C1 观察者（DecompressResponse 原函数返回后）---
if "race_capture::on_decompress_response_ptr" not in text:
    anchor = "        let decompressed = original(data);"
    if text.count(anchor) != 1:
        sys.exit(f"anchor not unique: decompress original call ({text.count(anchor)})")
    repl = (
        anchor
        + "\n        crate::race_capture::on_decompress_response_ptr(decompressed as usize);"
    )
    text = text.replace(anchor, repl, 1)
    changed.append("c1 observer")

# --- 5. install_api_sniff_hooks 尾部：C1 登记 + C2 按名安装（仅配置开启）---
if "race_capture::note_c1_hooked" not in text:
    anchor = "    }\n}\n\n// ★ v3.24.2: Story event choice hook"
    if text.count(anchor) != 1:
        sys.exit(f"anchor not unique: install_api_sniff_hooks tail ({text.count(anchor)})")
    block = """    }

    // race_capture 探针 (722, 默认关): 登记 C1 状态; 仅配置开启时装 C2 对照 hook
    crate::race_capture::note_c1_hooked(DECOMPRESS_RESPONSE_ADDR != 0);
    if crate::race_capture::enabled_config() && !crate::race_capture::c2_hooked() {
        let sim_class = get_class(
            umamusume,
            to_cstr("StandaloneSimulator").as_ptr(),
            to_cstr("RaceSimulateData").as_ptr(),
        );
        if sim_class.is_null() {
            set_hook_status("race_capture.c2", "failed: class_not_found");
        } else {
            let addr = get_method_addr(
                sim_class as usize,
                to_cstr("Deserialize").as_ptr(),
                1,
            );
            if addr != 0
                && interceptor_hook(
                    addr,
                    crate::race_capture::deserialize_hook_handler as usize,
                )
            {
                crate::race_capture::note_c2_hooked(addr);
                set_hook_status("race_capture.c2", &format!("hooked@0x{:x}", addr));
            } else {
                set_hook_status("race_capture.c2", "failed: resolve_or_hook");
            }
        }
    }
}

// ★ v3.24.2: Story event choice hook"""
    text = text.replace(anchor, block, 1)
    changed.append("c2 install + c1 note")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch43:", ", ".join(changed) if changed else "already applied")
