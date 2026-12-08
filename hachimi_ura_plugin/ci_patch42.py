#!/usr/bin/env python3
"""把 watch_fault（mprotect+SIGSEGV 写入捕获）接进 lib.rs。

与 ci_patch41（k_batch）同款：挂在 handle_http 的**活链头部**。
注意执行顺序：ci_patch41 在本脚本之前运行，会把
  `let body = if path == "/debug/global_metadata_probe" {`
改写成
  `let body = if let Some(r) = k_batch::dispatch(&path, &full_uri) { r } else if path == "..." {`
因此本脚本优先锚定 **k_batch 那一段**，并对两种形态都兼容。
"""
import sys, pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []

# 1) mod 声明
if "mod watch_fault;" not in text:
    anchor = "mod meta_hint;"
    if anchor not in text:
        sys.exit("anchor not found: mod meta_hint;")
    text = text.replace(anchor, anchor + "\nmod watch_fault;", 1)
    changed.append("mod watch_fault")

# 2) 活链头部注入（兼容 ci_patch41 之前/之后两种形态）
if "watch_fault::dispatch" not in text:
    kb = 'if let Some(r) = k_batch::dispatch(&path, &full_uri) { r }'
    probe = 'let body = if path == "/debug/global_metadata_probe" {'
    wf = 'if let Some(r) = watch_fault::dispatch(&path, &full_uri) { r }'
    if kb in text:
        text = text.replace(kb, wf + " else " + kb, 1)
        changed.append("dispatch(k_batch 前)")
    elif probe in text:
        repl = 'let body = ' + wf + ' else if path == "/debug/global_metadata_probe" {'
        text = text.replace(probe, repl, 1)
        changed.append("dispatch(probe 前)")
    else:
        sys.exit("anchor not found: 活链头部（k_batch / global_metadata_probe 均未命中）")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch42:", ", ".join(changed) if changed else "already applied")
