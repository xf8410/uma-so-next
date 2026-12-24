#!/usr/bin/env python3
"""把 accel（加速五件套开关，默认关）接进 lib.rs。单点注入，幂等。

锚点按「main 与后续功能分支合并后都成立」选，避免与并行线冲突：
  1. `mod watch_fault;` 后加 `mod accel;`（无则退到 `mod meta_hint;`）
  2. ENDPOINTS 表尾（`];` + `fn endpoint_list_json` 之前）登记
     /accel-on /accel-off /accel/status /accel-status
     （先登记再派发，端口仍 18765，不增不减；18766 不动）
  3. handle_http 解析出 path/full_uri 后加 accel::dispatch
     （与 watch_fault 同层，在 boot gate 之前；dispatch 只翻开关+
     投递主线程回调，HTTP 线程不碰 IL2CPP）
  4. 每个 `rng_consumption_probe::install();` 后加 accel::init_once();
     （覆盖 on_game_initialized 与 fallback 两条初始化路径，幂等可重试）

方案见 docs/ACCEL.md。未真机验证，别用主号。
"""
import re
import sys
import pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []

# --- 1. mod 声明 ---
if "mod accel;" not in text:
    for anchor in ("mod watch_fault;", "mod meta_hint;"):
        if anchor in text:
            text = text.replace(anchor, anchor + "\nmod accel;", 1)
            changed.append("mod accel")
            break
    else:
        sys.exit("anchor not found: mod watch_fault; / mod meta_hint;")

# --- 2. ENDPOINTS 登记 ---
if '"/accel-on"' not in text:
    m = re.search(r"\n\];\n\nfn endpoint_list_json", text)
    if not m:
        sys.exit("anchor not found: ENDPOINTS tail + fn endpoint_list_json")
    block = (
        '\n    "/accel-on",'
        '\n    "/accel-off",'
        '\n    "/accel/status",'
        '\n    "/accel-status",'
    )
    text = text[: m.start()] + block + text[m.start() :]
    changed.append("endpoints registered")

# --- 3. handle_http dispatch（full_uri 解析后，boot gate 之前）---
if "accel::dispatch" not in text:
    m = re.search(
        r"fn\s+handle_http\s*\([^)]*\)\s*(?:->[^{]+)?\{.*?(let\s+full_uri\s*=[^;]+;)",
        text,
        re.S,
    )
    if not m:
        sys.exit("anchor not found: fn handle_http(...) + let full_uri = ...;")
    block = (
        "\n    if let Some(_accel) = crate::accel::dispatch(&path, &full_uri) {\n"
        "        let _accel_resp = format!(\n"
        '            "HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\n'
        'Content-Length: {}\\r\\nConnection: close\\r\\n\\r\\n{}",\n'
        "            _accel.len(), _accel\n"
        "        );\n"
        "        let _ = stream.write_all(_accel_resp.as_bytes());\n"
        "        return;\n"
        "    }"
    )
    insert_at = m.end(1)
    text = text[:insert_at] + block + text[insert_at:]
    changed.append("handle_http dispatch")

# --- 4. 初始化（每个 rng_consumption_probe::install(); 之后）---
if "accel::init_once" not in text:
    anchor = "rng_consumption_probe::install();"
    count = text.count(anchor)
    if count == 0:
        sys.exit("anchor not found: rng_consumption_probe::install();")
    text = text.replace(anchor, anchor + "\n                crate::accel::init_once();")
    changed.append(f"accel init x{count}")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch46_accel:", ", ".join(changed) if changed else "already applied")
