#!/usr/bin/env python3
"""把 mprotect + SIGSEGV 写入捕获（watch_fault）接进 lib.rs。

只做两件事，都是单点插入，不改动既有代码：
  1. 在 `mod meta_hint;` 之后加 `mod watch_fault;`
  2. 在 /debug/meta_hint 路由之前插入 /debug/wf_arm 与 /debug/wf_report 两个分支

幂等：重复执行不会重复插入。
"""
import sys, pathlib

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
changed = []

# --- 1. mod 声明 ---
if "mod watch_fault;" not in text:
    anchor = "mod meta_hint;"
    if anchor not in text:
        sys.exit("anchor not found: mod meta_hint;")
    text = text.replace(anchor, anchor + "\nmod watch_fault;", 1)
    changed.append("mod watch_fault")

# --- 2. 路由 ---
if "/debug/wf_arm" not in text:
    anchor = '} else if path.starts_with("/debug/meta_hint") {'
    if anchor not in text:
        sys.exit("anchor not found: meta_hint route")
    ins = (
        '} else if path.starts_with("/debug/wf_arm") {\n'
        '        let a = parse_query(&full_uri, "addr");\n'
        '        let l = parse_query(&full_uri, "len");\n'
        '        let wf_addr = u64::from_str_radix(a.trim_start_matches("0x"), 16).unwrap_or(0);\n'
        '        let wf_len = u64::from_str_radix(l.trim_start_matches("0x"), 16).unwrap_or(0x1000);\n'
        '        crate::watch_fault::arm(wf_addr, wf_len)\n'
        '    } else if path.starts_with("/debug/wf_report") {\n'
        '        crate::watch_fault::report()\n'
        '    ' + anchor
    )
    text = text.replace(anchor, ins, 1)
    changed.append("wf routes")

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch42:", ", ".join(changed) if changed else "already applied")
