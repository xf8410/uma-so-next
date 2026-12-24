#!/usr/bin/env python3
"""把 event_reward 事件奖励运行时采集接进 lib.rs。单点注入，幂等。

须在 ci_patch45/46 之后运行：
  1. `mod uaf_frame;` 后加 `mod event_reward;`
  2. ENDPOINTS 表登记 /event-reward-on /event-reward-off
     /event-reward/status（端口仍 18765，不增不减；18766 不动）
  3. handle_http 中 uaf_frame::dispatch 之前加 event_reward::dispatch
  4. DecompressResponse trampoline 中 uaf_frame 观察者之后加
     event_reward 观察者（不新增同址 hook，先透传后观察）
  5. install 尾部 uaf_frame::init_once 之后初始化（默认关）

方案见 docs/EVENT-REWARD.md。未真机验证，别用主号。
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


if "mod event_reward;" not in text:
    replace_once(
        "mod uaf_frame;",
        "mod uaf_frame;\nmod event_reward;",
        "mod event_reward",
    )

if '"/event-reward-on"' not in text:
    # ci_patch46_accel 已在表尾登记 accel 三端点, 锚点取表尾最后一行
    for tail in ('    "/accel-status",\n];', '    "/uaf/status",\n];'):
        if text.count(tail) == 1:
            replace_once(
                tail,
                tail[:-3]
                + '    "/event-reward-on",\n'
                '    "/event-reward-off",\n'
                '    "/event-reward/status",\n'
                '];',
                "endpoints registered",
            )
            break
    else:
        sys.exit("anchor not found: ENDPOINTS tail")

if "event_reward::dispatch" not in text:
    anchor = "    if let Some(_uf) = crate::uaf_frame::dispatch(&path, req) {"
    block = (
        "    if let Some(_er) = crate::event_reward::dispatch(&path, req) {\n"
        "        let _er_resp = format!(\n"
        '            "HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\n'
        'Content-Length: {}\\r\\nConnection: close\\r\\n\\r\\n{}",\n'
        "            _er.len(), _er\n"
        "        );\n"
        "        let _ = stream.write_all(_er_resp.as_bytes());\n"
        "        return;\n"
        "    }\n"
    )
    replace_once(anchor, block + anchor, "handle_http dispatch")

if "event_reward::on_decompress_response_ptr" not in text:
    anchor = "        crate::uaf_frame::on_decompress_response_ptr(decompressed as usize);"
    replace_once(
        anchor,
        anchor
        + "\n        crate::event_reward::on_decompress_response_ptr(decompressed as usize);",
        "decompress observer",
    )

if "event_reward::init_once" not in text:
    anchor = "    let _ = crate::uaf_frame::init_once();"
    replace_once(
        anchor,
        anchor + "\n    let _ = crate::event_reward::init_once();",
        "event_reward init",
    )

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch47_event_reward:", ", ".join(changed) if changed else "already applied")
