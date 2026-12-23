#!/usr/bin/env python3
"""把 matsuri_frame 育成帧生产者（3.32.6, scenario 15）接进 lib.rs。单点注入，幂等。

须在 ci_patch43 之后运行（锚点均为 43 注入后的文本）：
  1. `mod race_capture;` 后加 `mod matsuri_frame;`
  2. ENDPOINTS 表登记 /matsuri-on /matsuri-off /matsuri/status
     （先登记再派发，端口仍 18765，不增不减）
  3. handle_http 中 race_capture::dispatch 之前加 matsuri_frame::dispatch
  4. DecompressResponse trampoline 中 race_capture 观察者之后加
     matsuri_frame 观察者（不新增同址 hook，先透传后观察）
  5. install_api_sniff_hooks 尾部 note_c1_hooked 之后注册既有帧组装器
     build_matsuri_frame 并初始化生产者（默认关，配置不存在 = 关）

方案见 docs/MATSURI-FRAME.md。未真机验证，别用主号。
"""
import sys
import pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []


def replace_once(anchor, repl, tag):
    global text
    if text.count(anchor) != 1:
        sys.exit(f"anchor not unique: {tag} ({text.count(anchor)})")
    text = text.replace(anchor, repl, 1)
    changed.append(tag)


# --- 1. mod 声明 ---
if "mod matsuri_frame;" not in text:
    replace_once(
        "mod race_capture;",
        "mod race_capture;\nmod matsuri_frame;",
        "mod matsuri_frame",
    )

# --- 2. ENDPOINTS 登记 ---
if '"/matsuri-on"' not in text:
    replace_once(
        '    "/race-capture/manifest",\n];',
        '    "/race-capture/manifest",\n'
        '    "/matsuri-on",\n'
        '    "/matsuri-off",\n'
        '    "/matsuri/status",\n'
        '];',
        "endpoints registered",
    )

# --- 3. handle_http dispatch（race_capture dispatch 之前）---
if "matsuri_frame::dispatch" not in text:
    anchor = "    if let Some(_rc) = crate::race_capture::dispatch(&path, req) {"
    block = (
        "    if let Some(_mf) = crate::matsuri_frame::dispatch(&path, req) {\n"
        "        let _mf_resp = format!(\n"
        '            "HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\n'
        'Content-Length: {}\\r\\nConnection: close\\r\\n\\r\\n{}",\n'
        "            _mf.len(), _mf\n"
        "        );\n"
        "        let _ = stream.write_all(_mf_resp.as_bytes());\n"
        "        return;\n"
        "    }\n"
    )
    replace_once(anchor, block + anchor, "handle_http dispatch")

# --- 4. 观察者（race_capture 观察者之后，同一 trampoline）---
if "matsuri_frame::on_decompress_response_ptr" not in text:
    anchor = "        crate::race_capture::on_decompress_response_ptr(decompressed as usize);"
    replace_once(
        anchor,
        anchor
        + "\n        crate::matsuri_frame::on_decompress_response_ptr(decompressed as usize);",
        "decompress observer",
    )

# --- 5. 组装器注册 + 初始化（install_api_sniff_hooks 尾部）---
if "matsuri_frame::register_frame_builder" not in text:
    anchor = "    crate::race_capture::note_c1_hooked(DECOMPRESS_RESPONSE_ADDR != 0);"
    replace_once(
        anchor,
        anchor
        + "\n    crate::matsuri_frame::register_frame_builder(build_matsuri_frame);"
        + "\n    let _ = crate::matsuri_frame::init_once();",
        "builder register + init",
    )

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch44:", ", ".join(changed) if changed else "already applied")
