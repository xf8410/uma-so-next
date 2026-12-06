#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch42 —— 把 `unified_log` 接进 lib.rs（日志功能落地）。

用户要求：「做个日志功能，把所有 bug 都输出」。本补丁做四件事，全部幂等、事务性
（先在内存里改完，四步都成功才落盘，绝不半改）：

1. `mod unified_log;` —— 挂上模块（锚点跟 ci_patch26 一样用 `mod ui_rename;` 之后）。
2. `init_crash_handler()` 开口处调 `unified_log::install()`：
   初始化文件/环/计时。**此时不碰 panic hook**，因为该函数下面几行就要 set_hook。
3. `init_crash_handler()` 收尾处调 `chain_panic_hook()`：
   把统一日志链到既有 hook 前面——旧的 `crash_sig.log` 照写，新的 `diag.log` 也写。
4. `mt_start_worker()` 的 `loop` 里插 60 秒心跳：每次写一条自检摘要
   （目录/字节/丢包/panic 数/线程/fd/RSS）并 flush。

为什么心跳放 worker：worker 已经有活跃门，标题画面时它在 wait，不会频繁触达；
放主线程会拖帧，放 hook 里会拖训练逻辑。

用法：
    python3 unified/ci_patch42.py           # 应用到仓内 hachimi_ura_plugin/src/lib.rs
    python3 unified/ci_patch42.py --dry-run # 只报告会改哪里

退出码：0 = 已应用或本来就是应用状态；1 = 锚点找不到（会打印候选行，别瞎猜）
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "hachimi_ura_plugin" / "src" / "lib.rs"

MARK_MOD = "mod unified_log;"
MARK_INSTALL = "// ci_patch42: install"
MARK_CHAIN = "// ci_patch42: chain"
MARK_HB = "// ci_patch42: heartbeat"

MOD_ANCHOR = "mod ui_rename;\n"

INSTALL_BLOCK = """    // ci_patch42: install —— 统一日志（文件/环/计时），此处不碰 panic hook
    let _ulog_path = crate::unified_log::install();
    crate::unified_log::info("boot", &format!("unified_log 就绪: {}", _ulog_path));
"""

CHAIN_BLOCK = """    // ci_patch42: chain —— 把统一日志链到上面的 panic hook（旧 crash_sig.log 保留）
    crate::unified_log::chain_panic_hook();
"""

HB_BLOCK = """                // ci_patch42: heartbeat —— 每 60s 一条自检摘要进统一日志
                {
                    static UL_HB_LAST: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    let __ul_now = wb_now_ms();
                    if __ul_now.saturating_sub(UL_HB_LAST.load(Relaxed)) > 60_000 {
                        UL_HB_LAST.store(__ul_now, Relaxed);
                        crate::unified_log::heartbeat();
                    }
                }
"""

# worker 里这一行唯一存在，且缩进固定 16 空格
HB_ANCHOR_RE = re.compile(r"(?m)^(?P<indent>[ \t]+)let last = MT_LAST_HIT\.load\(Relaxed\);")


def find_fn_span(text: str, name: str) -> tuple[int, int] | None:
    """返回 [fn 起始, 函数体结束] 的偏移；用花括号配平，跳过字符串与注释。"""
    m = re.search(r"(?m)^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?(?:unsafe[ \t]+)?fn[ \t]+%s[ \t]*\([^)]*\)[^{;]*\{"
                  % re.escape(name), text)
    if not m:
        return None
    start = m.start()
    i = m.end() - 1  # 指向 '{'
    depth = 0
    n = len(text)
    while i < n:
        c = text[i]
        if c == '"':
            i += 1
            while i < n:
                if text[i] == "\\":
                    i += 2
                    continue
                if text[i] == '"':
                    break
                i += 1
        elif c == "'":
            # 字符字面量或生命周期：只跳 3 字符以内的
            mm = re.match(r"'(?:\\.|[^'\\])'", text[i:i + 4])
            if mm:
                i += mm.end() - 1
        elif c == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            i = n if j < 0 else j
            continue
        elif c == "/" and i + 1 < n and text[i + 1] == "*":
            j = text.find("*/", i + 2)
            i = n if j < 0 else j + 1
        elif c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return start, i
        i += 1
    return None


def diagnose(text: str) -> str:
    out = ["候选诊断（复制这些行给补丁作者校准锚点）："]
    for pat, label in [
        (r"(?m)^[ \t]*fn[ \t]+init_crash_handler[^\n]*", "init_crash_handler"),
        (r"(?m)^[ \t]*fn[ \t]+mt_start_worker[^\n]*", "mt_start_worker"),
        (r"(?m)^[ \t]*let last = MT_LAST_HIT[^\n]*", "MT_LAST_HIT 读取行"),
        (r"(?m)^[ \t]*mod [a-z_]+;", "mod 声明"),
    ]:
        hits = re.findall(pat, text)
        out.append("  %-22s %d 处 %s" % (label, len(hits), hits[:3]))
    return "\n".join(out)


def patch(text: str, dry: bool) -> tuple[str, list[str]]:
    log: list[str] = []
    changed = False

    # ---- 1. mod ----
    if MARK_MOD in text:
        log.append("mod: 已存在，跳过")
    else:
        if text.count(MOD_ANCHOR) != 1:
            raise ValueError("mod 锚点 %r 出现 %d 次（应为 1）" % (MOD_ANCHOR.strip(), text.count(MOD_ANCHOR)))
        text = text.replace(MOD_ANCHOR, MOD_ANCHOR + "mod unified_log;\n", 1)
        changed = True
        log.append("mod: 已挂上 mod unified_log;")

    # ---- 2 & 3. init_crash_handler ----
    span = find_fn_span(text, "init_crash_handler")
    if span is None:
        raise ValueError("找不到 init_crash_handler 的函数体")
    start, end = span

    if MARK_INSTALL in text[start:end]:
        log.append("install: 已存在，跳过")
    else:
        i = text.index("{", start) + 1
        text = text[:i] + "\n" + INSTALL_BLOCK + text[i:]
        changed = True
        log.append("install: 已插入函数开头")
        span = find_fn_span(text, "init_crash_handler")
        start, end = span

    if MARK_CHAIN in text[start:end]:
        log.append("chain: 已存在，跳过")
    else:
        end = text.index("}", _last_line_start(text, end)) if False else end
        # 在函数体最后一个 '}' 之前插入
        insert_at = end
        # 回退到该行行首
        line_start = text.rfind("\n", 0, insert_at) + 1
        text = text[:line_start] + CHAIN_BLOCK + text[line_start:]
        changed = True
        log.append("chain: 已插入函数末尾")

    # ---- 4. worker 心跳 ----
    if MARK_HB in text:
        log.append("heartbeat: 已存在，跳过")
    else:
        m = HB_ANCHOR_RE.search(text)
        if not m:
            raise ValueError("找不到 worker 里的 `let last = MT_LAST_HIT.load(Relaxed);`")
        indent = m.group("indent")
        block = HB_BLOCK.replace("                ", indent, 1)
        # 多行块统一按目标缩进重排
        lines = [l[len("                "):] if l.startswith(" " * 16) else l for l in block.splitlines(True)]
        block = "".join(indent + l if l.strip() else l for l in lines)
        text = text[:m.start()] + block + text[m.start():]
        changed = True
        log.append("heartbeat: 已插入 worker loop（%d 个字符）" % len(block))

    return text, log


def _last_line_start(text: str, pos: int) -> int:  # 兼容占位，未被使用
    return text.rfind("\n", 0, pos) + 1


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args()

    if not LIB.is_file():
        print("::error::ci_patch42: 找不到 %s" % LIB)
        return 1
    text = LIB.read_text(encoding="utf-8", errors="surrogateescape")
    try:
        new, log = patch(text, a.dry_run)
    except ValueError as e:
        print("::error::ci_patch42: %s" % e)
        print(diagnose(text))
        return 1

    for l in log:
        print("  " + l)

    if a.dry_run:
        print("dry-run：未写文件（%d → %d 字节）" % (len(text), len(new)))
        return 0
    if new == text:
        print("已是应用状态，无需改动。")
        return 0
    LIB.write_text(new, encoding="utf-8", errors="surrogateescape")
    print("patched src/lib.rs: %d -> %d bytes" % (len(text), len(new)))
    return 0


if __name__ == "__main__":
    sys.exit(main())