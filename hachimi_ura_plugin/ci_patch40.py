#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch40 —— 只打印，不改文件。

用途：把 patch 链处理后的 lib.rs 里几个关键函数的真实文本打到 CI 日志，
让外部工具据此写准确的锚点（前几次 39 就是因为锚点凭记忆写而匹配失败）。

不修改任何文件；不会失败（除非读不到文件）。
"""

import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"
BRIDGE = Path(__file__).resolve().parent / "src" / "matsuri_bridge.rs"


def dump(path: Path, marker: str, lines_after: int, label: str) -> None:
    try:
        s = path.read_text(encoding="utf-8")
    except OSError as e:
        print("::warning::ci_patch40: 读不到 %s: %s" % (path, e))
        return
    i = s.find(marker)
    if i < 0:
        print("::warning::ci_patch40: %s 里找不到 %r" % (path.name, marker))
        return
    start = s.rfind("\n", 0, i) + 1
    chunk = s[start:].split("\n")[: lines_after]
    print("===== BEGIN %s (%s) =====" % (label, path.name))
    for n, line in enumerate(chunk, 1):
        print("%3d| %s" % (n, line))
    print("===== END %s =====" % label)


def main() -> int:
    dump(LIB, "fn mt_start_worker", 70, "mt_start_worker")
    dump(LIB, "unsafe fn mt_recompute", 170, "mt_recompute_full")
    dump(LIB, "fn mt_read_identity", 12, "mt_read_identity_head")
    dump(BRIDGE, "pub fn status_json", 30, "status_json")
    return 0


if __name__ == "__main__":
    sys.exit(main())
