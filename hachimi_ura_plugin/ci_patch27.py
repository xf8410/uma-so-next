#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch27 —— 请求体配对改成有界 FIFO（第 2 步）

问题（实测可复现）：`static PENDING_REQ_BODY: Mutex<Option<Vec<u8>>>` 是全局单槽，
压缩回调与发送回调不在同一线程。两个请求并发时后到的压缩输出覆盖先到的，
发送端把 A 的 body 记到 B 的请求上——抓包观测数据错配；并且 `lock().unwrap()`
一旦锁中毒就是 panic 穿过 extern "C"。

改法：换成 `inflight::BodyQueue`（有界 FIFO，容量 8）：
  * 压缩端 push，发送端 pop，保持“同一请求先压缩后发送”的先后关系
  * 满时丢最旧并计数，不再无界增长
  * 锁中毒走 into_inner，不 panic
  * 空队列时 pop 返回 None 并计 starved（原来是 unwrap_or_default，静默给空 body）

行为差异只有一处：错配时不再拿别人的 body，而是拿不到（或拿到更早的）。
观测字段 /api/sniff 里仍是原来的 JSON 结构，不新增端点。
"""

import re
import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"

DECL_OLD = "static PENDING_REQ_BODY: std::sync::Mutex<Option<Vec<u8>>> = std::sync::Mutex::new(None);"
DECL_NEW = (
    "// \u2605 ci_patch27: \u5168\u5c40\u5355\u69fd -> \u6709\u754c FIFO\uff08\u6a2a\u8de8\u7f29\u653e/\u53d1\u9001\u4e24\u4e2a\u56de\u8c03\uff09\n"
    "static PENDING_REQ_BODY: inflight::BodyQueue = inflight::BodyQueue::new(8);"
)

CLEAR_OLD = "*PENDING_REQ_BODY.lock().unwrap() = None;"
CLEAR_NEW = "PENDING_REQ_BODY.clear();"

PUSH_OLD = "*PENDING_REQ_BODY.lock().unwrap() = Some(body);"
PUSH_NEW = "PENDING_REQ_BODY.push(body);"

TAKE_OLD = "let body = PENDING_REQ_BODY.lock().unwrap().take().unwrap_or_default();"
TAKE_NEW = "let body = PENDING_REQ_BODY.pop().unwrap_or_default();"


def fail(msg):
    print("::error::ci_patch27: " + msg)
    return 1


def main():
    if not LIB.exists():
        return fail("找不到 src/lib.rs")
    s = LIB.read_text(encoding="utf-8")
    before = len(s)

    if "inflight::BodyQueue" in s:
        print("ci_patch27: 已应用，跳过")
        return 0

    # 声明
    if s.count(DECL_OLD) != 1:
        return fail("PENDING_REQ_BODY 声明锚点命中 %d 次" % s.count(DECL_OLD))
    s = s.replace(DECL_OLD, DECL_NEW, 1)

    # 清理
    n = s.count(CLEAR_OLD)
    if n != 1:
        return fail("清理锚点命中 %d 次" % n)
    s = s.replace(CLEAR_OLD, CLEAR_NEW, 1)

    # 压缩端入队
    n = s.count(PUSH_OLD)
    if n != 1:
        return fail("push 锚点命中 %d 次" % n)
    s = s.replace(PUSH_OLD, PUSH_NEW, 1)

    # 发送端出队
    n = s.count(TAKE_OLD)
    if n != 1:
        return fail("take 锚点命中 %d 次" % n)
    s = s.replace(TAKE_OLD, TAKE_NEW, 1)

    # 收尾：不允许残留旧写法
    for bad in ("PENDING_REQ_BODY.lock()", "PENDING_REQ_BODY.lock().unwrap()"):
        if bad in s:
            return fail("残留旧写法: " + bad)
    for need in ("inflight::BodyQueue", "PENDING_REQ_BODY.clear()", "PENDING_REQ_BODY.push(body)", "PENDING_REQ_BODY.pop()"):
        if need not in s:
            return fail("缺少: " + need)

    LIB.write_text(s, encoding="utf-8")
    print("ci_patch27: OK  lib.rs %d -> %d 字符（PENDING_REQ_BODY -> 有界 FIFO）" % (before, len(s)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
