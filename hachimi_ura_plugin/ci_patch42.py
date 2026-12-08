#!/usr/bin/env python3
"""把 watch_fault（mprotect+SIGSEGV 写入捕获）接进 lib.rs。

接线方式与 ci_patch41（k_batch）完全一致，挂在 handle_http 的**活链头部**，
避免命中源码里多份「死链副本」（G8 已警告同端点重复注册 4 次）。

  1. 在 `mod meta_hint;` 之后加 `mod watch_fault;`（幂等）
  2. 在 `let body = if path == "/debug/global_metadata_probe" {` 之前插入
       if let Some(r) = watch_fault::dispatch(&path, &full_uri) { r } else
"""
import sys, pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []

if "mod watch_fault;" not in text:
    anchor = "mod meta_hint;"
    if anchor not in text:
        sys.exit("anchor not found: mod meta_hint;")
    text = text.replace(anchor, anchor + "\nmod watch_fault;", 1)
    changed.append("mod watch_fault")

if "watch_fault::dispatch" not in text:
    anchor = 'let body = if path == "/debug/global_metadata_probe" {'
    if anchor not in text:
        sys.exit("anchor not found: route chain head")
    repl = ('let body = if let Some(r) = watch_fault::dispatch(&path, &full_uri) { r } '
            'else if path == "/debug/global_metadata_probe" {')
    text = text.replace(anchor, repl, 1)
    changed.append("dispatch branch")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch42:", ", ".join(changed) if changed else "already applied")
