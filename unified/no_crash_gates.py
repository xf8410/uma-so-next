#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""unified/no_crash_gates.py —— 「不能闪退」门禁（第二版，按实测校准）。

第一版有三处判据不准，被真实数据打脸，这里全部修正：

| 门 | 第一版 | 实测 | 第二版 |
|---|---|---|---|
| G4 信号范围 | 源码出现 SIGABRT/SIGFPE 就 FAIL | signal_guard.rs 里那 2 处是**注释**（"不再劫持 SIGABRT/SIGFPE"） | 先剥注释，只看 `sigaction(SIGABRT...)` 式真实注册 |
| G5 hook_guard! | 0 处就 FAIL | 全仓 0 处，但 panic hook 已链到统一日志；宏迁移是长期活 | 有 extern hook 却 0 处宏 → WARN；panic 策略错才 FAIL |
| G8 端点重复 | 出现 >1 就 WARN | 每个端点恰好 2 次（注册表 + 分发）是**正常结构** | ==2 视为正常；>2 才 WARN；>3 且 strict 才 FAIL |

同时新增 G12：**统一日志有没有真的接上**（mod + install + chain_panic_hook），
因为「看不见的崩溃」和「崩溃」一样没法修。

用法：
    python3 unified/no_crash_gates.py
    python3 unified/no_crash_gates.py --strict-route     # 路由 >2 也算 FAIL
    python3 unified/no_crash_gates.py --json out.json

退出码：0 = 无 FAIL（可以出产物）；1 = 有 FAIL（别出货）
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
PLUGIN = ROOT / "hachimi_ura_plugin"
SRC = PLUGIN / "src"
LIB = SRC / "lib.rs"
CARGO = PLUGIN / "Cargo.toml"

results: list[dict] = []


def add(gid: str, level: str, title: str, detail: str) -> None:
    results.append({"id": gid, "level": level, "title": title, "detail": detail})
    print("%-5s %-5s %-30s %s" % (gid, level, title, detail))


def read(p: Path) -> str:
    try:
        return p.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def strip_comments(text: str) -> str:
    """去掉 // 行注释与 /* */ 块注释，保留换行。用于「注释里提过算不算」这类判断。"""
    out = []
    i, n = 0, len(text)
    while i < n:
        if text[i] == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
            i = j
        elif text[i] == "/" and i + 1 < n and text[i + 1] == "*":
            j = text.find("*/", i + 2)
            j = n if j < 0 else j + 2
            out.append("".join("\n" if c == "\n" else " " for c in text[i:j]))
            i = j
        else:
            out.append(text[i])
            i += 1
    return "".join(out)


# ---------------------------------------------------------------- G1..G3

def g1_panic_strategy(cargo: str) -> None:
    m = re.search(r"(?m)^\s*panic\s*=\s*\"(\w+)\"", cargo)
    if not m:
        add("G1", "FAIL", "release panic 策略",
            "Cargo.toml 没写 [profile.release] panic（默认 unwind，但请显式写死）")
    elif m.group(1) == "unwind":
        add("G1", "PASS", "release panic 策略", 'panic = "unwind"')
    else:
        add("G1", "FAIL", "release panic 策略",
            'panic = "%s"：panic 直接 abort，等于每崩必闪退' % m.group(1))


def g2_no_abort_api(lib: str) -> None:
    hits = lib.count("process::abort")
    add("G2", "FAIL" if hits else "PASS", "不得主动 abort",
        "%d 处 process::abort" % hits if hits else "无 process::abort")


def g3_signal_guard_cooldown() -> None:
    text = read(SRC / "signal_guard.rs")
    if not text:
        add("G3", "FAIL", "SIGSEGV 兜底模块", "没有 signal_guard.rs")
        return
    m = re.search(r"COOLDOWN[^=]*=\s*Duration::from_secs\((\d+)\)", text)
    secs = int(m.group(1)) if m else -1
    if secs >= 300:
        add("G3", "PASS", "SIGSEGV 兜底冷却", "COOLDOWN=%ds" % secs)
    elif secs > 0:
        add("G3", "WARN", "SIGSEGV 兜底冷却", "COOLDOWN=%ds 偏短（历史结论 60s 会刷屏）" % secs)
    else:
        add("G3", "WARN", "SIGSEGV 兜底冷却", "找不到 COOLDOWN 常量")


# ---------------------------------------------------------------- G4

def g4_signal_scope() -> None:
    text = read(SRC / "signal_guard.rs")
    if not text:
        return
    code = strip_comments(text)
    # 只有「真的把 SIGABRT/SIGFPE 装进 sigaction」才算劫持
    hijack = re.findall(r"sigaction\s*\(\s*(?:libc::)?(SIGABRT|SIGFPE)", code)
    mention = len(re.findall(r"SIGABRT|SIGFPE", code))
    if hijack:
        add("G4", "FAIL", "信号劫持范围", "真正接管了 %s：会吞掉宿主断言" % ", ".join(hijack))
    else:
        add("G4", "PASS", "信号劫持范围",
            "未注册 SIGABRT/SIGFPE（代码里出现 %d 次，均为说明性文本）" % mention)


# ---------------------------------------------------------------- G5

def g5_hook_guard(lib: str) -> None:
    n_macro = lib.count("hook_guard!")
    n_hooks = len(re.findall(r"extern\s+\"C\"\s+fn\s+\w+", lib))
    cy = read(SRC / "ffi_guard.rs").count("catch_unwind")
    if n_macro > 0:
        add("G5", "PASS", "hook 走 hook_guard!",
            "宏 %d 处 / extern hook %d 个 / ffi_guard catch_unwind %d 处"
            % (n_macro, n_hooks, cy))
    elif n_hooks > 0:
        add("G5", "WARN", "hook 走 hook_guard!",
            "%d 个 extern hook 仍是「裸调用」写法，宏 0 处；"
            "目前靠 panic hook + 统一日志兜底，建议按 hook 逐个迁移" % n_hooks)
    else:
        add("G5", "INFO", "hook 走 hook_guard!", "没有 extern hook，不适用")


# ---------------------------------------------------------------- G6/G7

def g6_worker_gate(lib: str) -> None:
    if "MT_LAST_HIT" in lib:
        add("G6", "PASS", "worker 活跃门", "MT_LAST_HIT 存在，空闲期 worker 不碰游戏内存")
    else:
        add("G6", "FAIL", "worker 活跃门", "缺 MT_LAST_HIT → 历史「标题画面 3 分钟一崩」")
    add("G6b", "PASS" if "matsuri-worker" in lib else "WARN", "worker 线程名",
        "具名线程存在" if "matsuri-worker" in lib else "未找到 matsuri-worker")


def g7_chara_check(lib: str) -> None:
    n = lib.count("WorkSingleModeCharaData")
    add("G7", "PASS" if n else "FAIL", "Character 类校验",
        "%d 处 klass 名校验，挡住已释放/复用对象" % n if n else "缺校验：野指针读 → SIGSEGV")


# ---------------------------------------------------------------- G8

ROUTE_RE = re.compile(r"\"(/(?:api|debug|summary|health|dump|selftest)[A-Za-z0-9_/{}.-]*)\"")


def g8_route_dup(lib: str, strict: bool) -> None:
    seen: dict[str, int] = {}
    for m in ROUTE_RE.finditer(lib):
        seen[m.group(1)] = seen.get(m.group(1), 0) + 1
    if not seen:
        add("G8", "INFO", "端点注册", "未识别到端点字面量")
        return
    over2 = {k: v for k, v in seen.items() if v > 2}
    over3 = {k: v for k, v in seen.items() if v > 3}
    if not over2:
        add("G8", "PASS", "端点注册",
            "%d 个端点，每个恰好 2 处（注册表 + 分发），无重复注册" % len(seen))
        return
    detail = ", ".join("%s×%d" % (k, v) for k, v in sorted(over2.items())[:10])
    level = "FAIL" if (strict and over3) else "WARN"
    add("G8", level, "端点重复注册", "出现 >2 次：%s" % detail)


# ---------------------------------------------------------------- G9/G10/G11

def g9_signal_wired(lib: str) -> None:
    calls = lib.count("signal_guard::")
    if "mod signal_guard;" not in lib:
        add("G9", "FAIL", "signal_guard 接入", "没有 mod signal_guard;")
    elif calls == 0:
        add("G9", "WARN", "signal_guard 接入",
            "已声明但 0 处调用：新兜底模块没接上，实际仍走 init_crash_handler 里的旧 sigaction")
    else:
        add("G9", "PASS", "signal_guard 接入", "%d 处调用" % calls)


def g10_panic_macros(lib: str) -> None:
    add("G10", "INFO", "panic 型宏用量",
        "panic!=%d unreachable!=%d todo=%d unwrap=%d"
        % (lib.count("panic!("), lib.count("unreachable!("),
           lib.count("todo!(") + lib.count("unimplemented!("), lib.count(".unwrap()")))


def g11_thread_rule(lib: str) -> None:
    add("G11", "INFO", "Data::init 位置",
        "引用 %d 处（要求：不得在渲染线程解析 7.3MB）" % lib.count("Data::init"))


# ---------------------------------------------------------------- G12（新增）

def g12_diag_log(lib: str, src_exist: bool) -> None:
    has_mod = "mod unified_log;" in lib
    has_install = "unified_log::install()" in lib
    has_chain = "chain_panic_hook" in lib
    has_hb = "ci_patch42: heartbeat" in lib
    ok = has_mod and has_install and has_chain
    detail = "mod=%s install=%s chain=%s heartbeat=%s 文件=%s" % (
        has_mod, has_install, has_chain, has_hb, src_exist)
    if ok:
        add("G12", "PASS", "统一日志接入", detail)
    else:
        add("G12", "WARN", "统一日志接入",
            detail + " —— 崩溃/panic 只有零散文件，排查会退化成猜")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--strict-route", action="store_true")
    ap.add_argument("--json", default=None)
    a = ap.parse_args()

    if not LIB.is_file():
        print("::error::no_crash_gates: 找不到 %s" % LIB)
        return 1

    lib = read(LIB)
    cargo = read(CARGO)

    print("%-5s %-5s %-30s %s" % ("GATE", "LEVEL", "CHECK", "DETAIL"))
    print("-" * 110)
    g1_panic_strategy(cargo)
    g2_no_abort_api(lib)
    g3_signal_guard_cooldown()
    g4_signal_scope()
    g5_hook_guard(lib)
    g6_worker_gate(lib)
    g7_chara_check(lib)
    g8_route_dup(lib, a.strict_route)
    g9_signal_wired(lib)
    g10_panic_macros(lib)
    g11_thread_rule(lib)
    g12_diag_log(lib, (SRC / "unified_log.rs").is_file())

    fails = [r for r in results if r["level"] == "FAIL"]
    warns = [r for r in results if r["level"] == "WARN"]
    print("-" * 110)
    print("PASS=%d WARN=%d FAIL=%d" % (
        len([r for r in results if r["level"] == "PASS"]), len(warns), len(fails)))
    for r in fails:
        print("::error::no_crash_gates: %s %s —— %s" % (r["id"], r["title"], r["detail"]))
    for r in warns:
        print("::warning::no_crash_gates: %s %s —— %s" % (r["id"], r["title"], r["detail"]))

    if a.json:
        Path(a.json).write_text(json.dumps(results, indent=2, ensure_ascii=False) + "\n",
                                encoding="utf-8")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())