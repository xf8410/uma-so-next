#!/usr/bin/env python3
"""把 watch_fault（mprotect+SIGSEGV 写入捕获）接进 lib.rs。

做法：**直接插到 handle_http 函数体最前面**，不依赖任何路由链副本
（源码里存在多份死链副本，锚在链上会被 LTO 剥掉，产物里看不到端点）。

  1. 在 `mod meta_hint;` 之后加 `mod watch_fault;`（幂等）
  2. 在 `fn handle_http(...) {` 的 `{` 之后插入
       if let Some(r) = crate::watch_fault::dispatch(&path, &full_uri) { return r; }
"""
import re, sys, pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []

# 1) mod
if "mod watch_fault;" not in text:
    anchor = "mod meta_hint;"
    if anchor not in text:
        sys.exit("anchor not found: mod meta_hint;")
    text = text.replace(anchor, anchor + "\nmod watch_fault;", 1)
    changed.append("mod watch_fault")

# 2) 函数体最前面
if "watch_fault::dispatch" not in text:
    m = re.search(r"fn\s+handle_http\s*\([^)]*\)\s*(->[^{]+)?\{", text)
    if not m:
        sys.exit("anchor not found: fn handle_http(...) {")
    ins = ('\n    if let Some(_wf) = crate::watch_fault::dispatch(&path, &full_uri) { return _wf; }')
    text = text[: m.end()] + ins + text[m.end():]
    changed.append("handle_http 首行 dispatch")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch42:", ", ".join(changed) if changed else "already applied")

# trigger build-so (path filter)

# ci-logs-trigger

# probe2-trigger
