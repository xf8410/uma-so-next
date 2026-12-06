#!/usr/bin/env python3
"""把 K 批次数据面接进 lib.rs。

只做两件事，都是单点插入，不改动既有代码：
  1. 在 PLUGIN_VERSION 之后加 `mod k_batch;`
  2. 在 handle_http 的路由链最前面加一个分发分支

幂等：重复执行不会重复插入。
"""
import sys, pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []

# --- 1. mod 声明 ---
if "mod k_batch;" not in text:
    anchor = 'const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");'
    if anchor not in text:
        sys.exit("anchor not found: PLUGIN_VERSION")
    mods = ("mod bounded_pages;\nmod derived_export;\nmod observation_queue;\n"
            "mod observer_limits;\nmod hook_abi;\nmod k_batch;")
    text = text.replace(anchor, anchor + "\n" + mods, 1)
    changed.append("mod k_batch(+5)")

# --- 2. 路由分发 ---
if "k_batch::dispatch" not in text:
    anchor = 'let body = if path == "/debug/global_metadata_probe" {'
    if anchor not in text:
        sys.exit("anchor not found: route chain head")
    repl = ('let body = if let Some(r) = k_batch::dispatch(&path, &full_uri) { r } '
            'else if path == "/debug/global_metadata_probe" {')
    text = text.replace(anchor, repl, 1)
    changed.append("dispatch branch")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print(f"ci_patch41: {changed or 'already applied'}")
