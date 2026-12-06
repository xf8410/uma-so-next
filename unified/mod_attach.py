#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""unified/mod_attach.py —— 把 src/ 里「躺着但没被编译」的模块逐个挂进 lib.rs。

## 背景

`hachimi_ura_plugin/src/` 下有 18 个 .rs，但 lib.rs 只声明了补丁链给定的那几个
（`ui_rename`、`matsuri_bridge`、`signal_guard`、`ffi_guard`、`inflight`、
`hook_registry`、`layout`）。其余文件——`factor_index_badge`、`rng_consumption_probe`、
`race_filter`、`auth_capture`、`decisor_async`、`matsuri_scorer`、
`keychain_source_observer`、`protocol_send_discovery`、`signup_plaintext`、
`training_anim_skip`——**不写 `mod` 就完全不参与编译**，等同于「功能没合进来」。

## 为什么不做「一次性全挂」

一次全挂上去，`cargo check` 一炸，你不知道是谁炸的，只能整条链回退，
于是又回到「只敢跑验证过的那几个模块」。正确做法是**逐个试挂 + 编译验证 + 失败回滚**，
workflow 就是按这个粒度循环调用的：

    python3 unified/mod_attach.py --attach factor_index_badge
    cargo check --target aarch64-linux-android || python3 unified/mod_attach.py --detach factor_index_badge

这样最终清单里每个 `attached` 都经过一次真实编译。

## 用法

    python3 unified/mod_attach.py --list-orphans           # 谁躺着没编译
    python3 unified/mod_attach.py --attach NAME            # 挂上（幂等）
    python3 unified/mod_attach.py --detach NAME            # 撤下（幂等）
    python3 unified/mod_attach.py --list-attached          # 当前声明表

退出码：0 成功 / 2 参数错或文件不存在 / 3 锚点异常（无法安全插入）
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
PLUGIN = ROOT / "hachimi_ura_plugin"
SRC = PLUGIN / "src"
LIB = SRC / "lib.rs"

MOD_DECL = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?mod[ \t]+([A-Za-z_][A-Za-z0-9_]*)[ \t]*;")
# 与 ci_patch26 用的锚点保持一致：紧跟在 ui_rename 之后插入，位置稳定、离 use 块远
PRIMARY_ANCHOR = "mod ui_rename;\n"
# 找不到主锚点时退而求其次：插在第一条 mod 声明之前
FALLBACK_ANCHOR_RE = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?mod[ \t]+[A-Za-z_][A-Za-z0-9_]*[ \t]*;\n")


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


def declared(text: str) -> list[str]:
    return MOD_DECL.findall(text)


def module_files() -> dict[str, Path]:
    out = {}
    for p in sorted(SRC.glob("*.rs")):
        if p.stem == "lib":
            continue
        out[p.stem] = p
    return out


def orphans() -> list[str]:
    text = read(LIB)
    have = set(declared(text))
    return [m for m in module_files() if m not in have]


def cmd_list_orphans() -> int:
    text = read(LIB)
    have = declared(text)
    files = module_files()
    miss = [m for m in files if m not in set(have)]
    print("lib.rs 已声明 %d 个模块：%s" % (len(have), ", ".join(have)))
    print()
    print("src/ 下共 %d 个文件，未声明 %d 个：" % (len(files), len(miss)))
    for m in miss:
        p = files[m]
        uses = text.count(m + "::")
        print("  - %-28s %7d 字节   被 lib.rs 引用 %d 次%s"
              % (m, p.stat().st_size, uses, "  ← 明显是漏挂" if uses else ""))
    if not miss:
        print("  （无，全部已挂载）")
    return 0


def cmd_list_attached() -> int:
    have = declared(read(LIB))
    for m in have:
        p = SRC / (m + ".rs")
        print("%-24s %s" % (m, ("src/" + m + ".rs") if p.is_file() else "（无对应文件）"))
    return 0


def attach(name: str) -> int:
    if not (SRC / (name + ".rs")).is_file():
        print("::error::mod_attach: 没有 src/%s.rs" % name)
        return 2
    text = read(LIB)
    if name in declared(text):
        print("already declared: mod %s;" % name)
        return 0
    line = "mod %s;\n" % name
    if text.count(PRIMARY_ANCHOR) >= 1:
        text = text.replace(PRIMARY_ANCHOR, PRIMARY_ANCHOR + line, 1)
    else:
        m = FALLBACK_ANCHOR_RE.search(text)
        if not m:
            print("::error::mod_attach: lib.rs 里既没有 %r 也没有任何 mod 声明，拒绝盲插"
                  % PRIMARY_ANCHOR.strip())
            return 3
        text = text[:m.start()] + line + text[m.start():]
    LIB.write_text(text, encoding="utf-8")
    print("attached: mod %s;" % name)
    return 0


def detach(name: str) -> int:
    text = read(LIB)
    pat = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?mod[ \t]+%s[ \t]*;\r?\n" % re.escape(name))
    new, n = pat.subn("", text)
    if n == 0:
        print("not declared: mod %s;" % name)
        return 0
    LIB.write_text(new, encoding="utf-8")
    print("detached: mod %s;（删除 %d 行）" % (name, n))
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="把未编译的模块挂进 lib.rs")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--list-orphans", action="store_true")
    g.add_argument("--list-attached", action="store_true")
    g.add_argument("--attach", metavar="NAME")
    g.add_argument("--detach", metavar="NAME")
    a = ap.parse_args()

    if not LIB.is_file():
        print("::error::mod_attach: 找不到 %s" % LIB)
        return 2
    if a.list_orphans:
        return cmd_list_orphans()
    if a.list_attached:
        return cmd_list_attached()
    if a.attach:
        return attach(a.attach)
    return detach(a.detach)


if __name__ == "__main__":
    sys.exit(main())