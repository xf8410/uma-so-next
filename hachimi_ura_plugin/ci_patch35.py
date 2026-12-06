#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch35 —— /health 暴露本轮加固的内部计数（第 10 步）

26–34 这九步加了预算、页权限自检、队列、panic 隔离，但外部看不到它们是否在工作。
没有观测点的加固等于没加固：装没装上都只能靠猜。

本步在 /health 响应里追加一个 refactor 对象：

    "refactor":{"hooks_installed":6,"hooks_rejected":0,"hook_page_violations":0,
                "http_workers":4,"http_dropped":0,"http_max_depth":1,"http_queue_depth":0,
                "panics":0,"body_queue":{"depth":0,"pushed":12,"dropped":0,"starved":1}}

既有字段（status / version / endpoints）一个不动，数组语义不变。
"""

import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"

A = "        s.push_str(r#\"\",\"endpoints\":[\"#);\n        s.push_str(&endpoint_list_json());\n        s.push_str(\"]}\");\n        s"
N = "        s.push_str(r#\"\",\"endpoints\":[\"#);\n        s.push_str(&endpoint_list_json());\n        // ★ ci_patch35: 把本轮加固的内部计数挂到 /health（只加字段，既有字段一个不动）\n        s.push_str(\"],\\\"refactor\\\":{\");\n        s.push_str(&format!(\n            \"\\\"hooks_installed\\\":{},\\\"hooks_rejected\\\":{},\\\"hook_page_violations\\\":{},\\\"http_workers\\\":{},\\\"http_dropped\\\":{},\\\"http_max_depth\\\":{},\\\"http_queue_depth\\\":{},\\\"panics\\\":{},\\\"body_queue\\\":{}\",\n            HOOK_INSTALLED.load(std::sync::atomic::Ordering::Relaxed),\n            HOOK_REJECTED.load(std::sync::atomic::Ordering::Relaxed),\n            HOOK_PAGE_VIOLATIONS.load(std::sync::atomic::Ordering::Relaxed),\n            HTTP_WORKERS,\n            HTTP_DROPPED.load(std::sync::atomic::Ordering::Relaxed),\n            HTTP_MAX_DEPTH.load(std::sync::atomic::Ordering::Relaxed),\n            HTTP_JOBS.q.lock().map(|g| g.len()).unwrap_or(0),\n            ffi_guard::PANICS.load(std::sync::atomic::Ordering::Relaxed),\n            PENDING_REQ_BODY.stats_json(),\n        ));\n        s.push_str(\"}}\");\n        s"


def fail(msg):
    print("::error::ci_patch35: " + msg)
    return 1


def main():
    if not LIB.exists():
        return fail("找不到 src/lib.rs")
    s = LIB.read_text(encoding="utf-8")
    before = len(s)

    if "ci_patch35" in s:
        print("ci_patch35: 已应用，跳过")
        return 0

    if s.count(A) != 1:
        return fail("/health 构造锚点命中 %d 次" % s.count(A))
    s = s.replace(A, N, 1)

    # 校验 Rust 源码中的字段，保留引号前的反斜杠。
    for need in (
        "ci_patch35",
        r'],\"refactor\":{',
        r'\"hooks_installed\":{}',
        r'\"hook_page_violations\":{}',
        r'\"body_queue\":{}',
    ):
        if need not in s:
            return fail("缺少: " + need)

    LIB.write_text(s, encoding="utf-8")
    print("ci_patch35: OK  lib.rs %d -> %d 字符（/health 加 refactor 观测块）" % (before, len(s)))
    return 0


if __name__ == "__main__":
    sys.exit(main())