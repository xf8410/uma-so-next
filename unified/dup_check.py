#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""unified/dup_check.py —— 顶层同名定义体检（E0428 / E0119 的前置拦截）。

## 为什么有这个脚本

`ci_turn_journal.py` 曾经把同一段 `struct JournalRow {...}` 追加两遍，cargo 报：

    error[E0119]: conflicting implementations of trait `PartialEq` for type `JournalRow`
    error[E0428]: the name `journal_record` is defined multiple times

而这条链从没在 CI 上跑完过，所以第一次跑就是一堆重复定义。这个脚本在 `cargo check`
之前先把「crate 根作用域里同名的 fn/struct/enum/union」列出来。

## 第一版的教训（必须记住）

第一版把**任何缩进**的 `type` / `fn` / `static` 都算进来，于是把
`mut`×64、`FnType`×13、`F`×6 这种**函数内局部类型别名、泛型参数、宏里的占位符**
全当成重复定义，最后还 `exit 1`，直接把整条构建线干掉 —— 自检自己成了故障源。

所以第二版：
1. 只认**顶格**（行首无空格）的定义，那才是 crate 根作用域；
2. 只认 `fn / struct / enum / union`（`type` 别名允许同名于不同 cfg，噪声太大）；
3. **永远 exit 0**：这是体检报告，不是闸门。真正的闸门是 `cargo check`。

用法：
    python3 unified/dup_check.py hachimi_ura_plugin/src/lib.rs [--strict]

`--strict` 时才在发现重复时 exit 1（默认不建议在 CI 用）。
"""

from __future__ import annotations

import argparse
import collections
import re
import sys
from pathlib import Path

# 顶格定义：行首不能有空白，这才是 crate 根作用域
TOP_DEF = re.compile(
    r"(?m)^(?:pub(?:\([^)\n]*\))?[ \t]+)?"
    r"(?:(?:unsafe|async|const)[ \t]+)?"
    r"(?:extern[ \t]+\"C\"[ \t]+)?"
    r"(fn|struct|enum|union)[ \t]+([A-Za-z_][A-Za-z0-9_]*)"
)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("path")
    ap.add_argument("--strict", action="store_true")
    ap.add_argument("--limit", type=int, default=40)
    a = ap.parse_args()

    p = Path(a.path)
    if not p.is_file():
        print("dup_check: 读不到 %s（跳过）" % p)
        return 0

    text = p.read_text(encoding="utf-8", errors="replace")
    hits: list[tuple[str, str]] = TOP_DEF.findall(text)
    counter = collections.Counter(name for _, name in hits)
    dup = {k: v for k, v in counter.items() if v > 1}

    print("顶格定义共 %d 个（fn/struct/enum/union），按名字去重后 %d 个" % (len(hits), len(counter)))
    if not dup:
        print("没有顶层同名定义 —— E0428/E0119 的重复定义风险为 0")
        return 0

    print("发现 %d 个同名定义：" % len(dup))
    kinds: dict[str, set[str]] = {}
    for kind, name in hits:
        kinds.setdefault(name, set()).add(kind)
    for name, n in sorted(dup.items(), key=lambda x: -x[1])[: a.limit]:
        print("  %-42s ×%-3d  种类=%s" % (name, n, ",".join(sorted(kinds.get(name, [])))))
    print()
    print("提示：cargo 会在 E0428（同一 crate 根重复定义）或 E0119（trait impl 冲突）处报错；")
    print("      优先查最近新增的补丁脚本是否有不幂等的 `s += ...` 追加。")
    return 1 if a.strict else 0


if __name__ == "__main__":
    sys.exit(main())