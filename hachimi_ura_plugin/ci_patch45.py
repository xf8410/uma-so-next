#!/usr/bin/env python3
"""把 uaf_frame UAF 育成帧生产者（scenario 7）接进 lib.rs。单点注入，幂等。

须在 ci_patch44 之后运行（锚点均为 44 注入后的文本）：
  1. `mod matsuri_frame;` 后加 `mod uaf_frame;`
  2. ENDPOINTS 表登记 /uaf-on /uaf-off /uaf/status
     （先登记再派发，端口仍 18765，不增不减；18766 不动）
  3. handle_http 中 matsuri_frame::dispatch 之前加 uaf_frame::dispatch
  4. DecompressResponse trampoline 中 matsuri_frame 观察者之后加
     uaf_frame 观察者（不新增同址 hook，先透传后观察）
  5. install_api_sniff_hooks 尾部 matsuri_frame::init_once 之后
     初始化 UAF 生产者（默认关，配置不存在 = 关）

方案见 docs/UAF-FRAME.md。未真机验证，别用主号。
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
if "mod uaf_frame;" not in text:
    replace_once(
        "mod matsuri_frame;",
        "mod matsuri_frame;\nmod uaf_frame;",
        "mod uaf_frame",
    )

# --- 2. ENDPOINTS 登记 ---
if '"/uaf-on"' not in text:
    replace_once(
        '    "/matsuri/status",\n];',
        '    "/matsuri/status",\n'
        '    "/uaf-on",\n'
        '    "/uaf-off",\n'
        '    "/uaf/status",\n'
        '];',
        "endpoints registered",
    )

# --- 3. handle_http dispatch（matsuri_frame dispatch 之前）---
if "uaf_frame::dispatch" not in text:
    anchor = "    if let Some(_mf) = crate::matsuri_frame::dispatch(&path, req) {"
    block = (
        "    if let Some(_uf) = crate::uaf_frame::dispatch(&path, req) {\n"
        "        let _uf_resp = format!(\n"
        '            "HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\n'
        'Content-Length: {}\\r\\nConnection: close\\r\\n\\r\\n{}",\n'
        "            _uf.len(), _uf\n"
        "        );\n"
        "        let _ = stream.write_all(_uf_resp.as_bytes());\n"
        "        return;\n"
        "    }\n"
    )
    replace_once(anchor, block + anchor, "handle_http dispatch")

# --- 4. 观察者（matsuri_frame 观察者之后，同一 trampoline）---
if "uaf_frame::on_decompress_response_ptr" not in text:
    anchor = "        crate::matsuri_frame::on_decompress_response_ptr(decompressed as usize);"
    replace_once(
        anchor,
        anchor
        + "\n        crate::uaf_frame::on_decompress_response_ptr(decompressed as usize);",
        "decompress observer",
    )

# --- 5. 初始化（install_api_sniff_hooks 尾部，matsuri init 之后）---
if "uaf_frame::init_once" not in text:
    anchor = "    let _ = crate::matsuri_frame::init_once();"
    replace_once(
        anchor,
        anchor + "\n    let _ = crate::uaf_frame::init_once();",
        "uaf init",
    )

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch45:", ", ".join(changed) if changed else "already applied")
