#!/usr/bin/env python3
"""把 watch_fault（mprotect+SIGSEGV 写入捕获）接进 lib.rs。

做法：**插到 handle_http 解析出 path / full_uri 之后**，不依赖任何路由链副本
（源码里存在多份死链副本，锚在链上会被 LTO 剥掉，产物里看不到端点）。

  1. 在 `mod meta_hint;` 之后加 `mod watch_fault;`（幂等）
  2. 在 `let full_uri = ...;` 之后插入 dispatch，命中后按 handle_http 的
     返回类型 () 直接写 HTTP 响应并 return（不能 `return String`）。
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

# 2) 在 handle_http 内解析出 path / full_uri 之后再分发（不能放在函数首行：
#    handle_http 返回 ()，且 path/full_uri 是读取请求后才定义的局部变量）
OLD_LINE = 'if let Some(_wf) = crate::watch_fault::dispatch(&path, &full_uri) { return _wf; }'
BLOCK = """    if let Some(_wf) = crate::watch_fault::dispatch(&path, &full_uri) {
        let _wf_resp = format!(
            "HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\nContent-Length: {}\\r\\nConnection: close\\r\\n\\r\\n{}",
            _wf.len(), _wf
        );
        let _ = stream.write_all(_wf_resp.as_bytes());
        return;
    }"""
if OLD_LINE in text:
    # 迁移旧版错误插入（若工作区已应用过旧脚本）
    text = text.replace('\n    ' + OLD_LINE, '\n' + BLOCK, 1)
    changed.append("迁移旧版 handle_http 首行 dispatch")
elif "watch_fault::dispatch" not in text:
    m = re.search(
        r"fn\s+handle_http\s*\([^)]*\)\s*(?:->[^{]+)?\{.*?(let\s+full_uri\s*=[^;]+;)",
        text,
        re.S,
    )
    if not m:
        sys.exit("anchor not found: fn handle_http(...) + let full_uri = ...;")
    insert_at = m.end(1)
    text = text[:insert_at] + "\n" + BLOCK + text[insert_at:]
    changed.append("handle_http 解析 full_uri 后 dispatch")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch42:", ", ".join(changed) if changed else "already applied")

# trigger build-so (path filter)

# ci-logs-trigger

# probe2-trigger
