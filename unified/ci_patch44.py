#!/usr/bin/env python3
import os
import re
import stat
import sys
import tempfile
from pathlib import Path

FLAGS = re.MULTILINE
EOL = r"(?P<eol>\r?\n)"
HB = r"^(?P<indent>[ \t]*)crate::unified_log::heartbeat\(\);[ \t]*" + EOL
GUARD = (
    r"^[ \t]*if[ \t]+__ul_now\.saturating_sub\([ \t]*"
    r"UL_HB_LAST\.load\([ \t]*Relaxed[ \t]*\)[ \t]*\)"
    r"[ \t]*>[ \t]*60_000[ \t]*\{[ \t]*(?://[^\r\n]*)?\r?\n"
)
HOOK = r"^    crate::unified_log::chain_panic_hook\(\);[ \t]*" + EOL
INIT = r"^(?:pub(?:\([^()\r\n]*\))?[ \t]+)?fn[ \t]+init_crash_handler\([ \t]*\)[ \t\r\n]*\{"

HB_BLOCK = """{
    let sg = crate::signal_guard::stats();
    let left = if crate::signal_guard::in_cooldown() { sg.cooldown_left_ms } else { 0 };
    crate::unified_log::log_signal_stats(sg.recoveries, sg.last_sig, left, sg.armed);
}"""

INIT_BLOCK = """    // ci_patch44: 首次把 signal_guard 拉进调用链，先只读状态 → 统一日志可见
    {
        let sg = crate::signal_guard::stats();
        crate::unified_log::info(
            "signal_guard",
            &format!(
                "armed={} cooldown_left_ms={} recoveries={} last_sig={}",
                sg.armed, sg.cooldown_left_ms, sg.recoveries, sg.last_sig
            ),
        );
    }"""


def matches(pattern, text, start=0, end=None):
    return list(re.compile(pattern, FLAGS).finditer(
        text, start, len(text) if end is None else end
    ))


def require_one(label, hits, text, hint=0):
    if len(hits) == 1:
        return hits[0]
    positions = [m.start() for m in hits[:3]] or [max(0, hint)]
    details = []
    for pos in positions:
        excerpt = text[max(0, pos - 180):pos + 260]
        details.append(f"第 {text.count(chr(10), 0, pos) + 1} 行附近：{excerpt!r}")
    raise ValueError(f"锚点 {label}：出现 {len(hits)} 次\n" + "\n".join(details))


def patch(text):
    hbs = matches(HB, text)
    if len(hbs) > 1:
        # 只允许守卫与 heartbeat 之间有空行、行注释或时间戳更新。
        gap = re.compile(
            r"(?:[ \t]*(?://[^\r\n]*|UL_HB_LAST\.store\([ \t]*__ul_now,"
            r"[ \t]*Relaxed[ \t]*\);[ \t]*(?://[^\r\n]*)?)?\r?\n)*"
        )
        guards = matches(GUARD, text)
        candidates = [
            h for h in hbs if any(
                g.end() <= h.start() and gap.fullmatch(text, g.end(), h.start())
                for g in guards
            )
        ]
        hb = require_one(f"紧跟 UL_HB_LAST 的 heartbeat（全文件 {len(hbs)} 处）",
                         candidates, text, hbs[0].start())
        print(f"heartbeat 出现 {len(hbs)} 次，已定位紧跟 UL_HB_LAST 的调用。", file=sys.stderr)
    else:
        hb = require_one("heartbeat", hbs, text, text.find("UL_HB_LAST"))

    init = require_one("fn init_crash_handler()", matches(INIT, text),
                       text, text.find("init_crash_handler"))
    # 只接受已知布局：顶层函数的收尾括号独占一行且顶格。
    boundary = re.compile(r"^(?:\}|(?=\S)[^\s/])", FLAGS).search(text, init.end())
    closing = r"^\}[ \t]*(?://[^\r\n]*)?(?=\r?$)"
    ends = (matches(closing, text, boundary.start(), text.find("\n", boundary.start())
                    if "\n" in text[boundary.start():] else len(text))
            if boundary else [])
    end = require_one("init_crash_handler 顶格收尾 }", ends, text,
                      boundary.start() if boundary else init.end())
    hook = require_one("init_crash_handler 内 chain_panic_hook", matches(
        HOOK, text, init.end(), end.start()), text, end.start())
    tail = text[hook.end():end.start()]
    require_one("chain_panic_hook 后仅有空白直到函数末尾",
                matches(r"\A[ \t\r\n]*\Z", tail), text, hook.end())

    inserts = [
        (hb.end(), "".join(hb["indent"] + line + hb["eol"] for line in HB_BLOCK.splitlines())),
        (hook.end(), "".join(line + hook["eol"] for line in INIT_BLOCK.splitlines())),
    ]
    for pos, block in sorted(inserts, reverse=True):
        text = text[:pos] + block + text[pos:]
    return text


def main():
    base = Path(__file__).resolve().parent
    cands = [
        base / "src" / "lib.rs",
        base.parent / "src" / "lib.rs",
        base.parent / "hachimi_ura_plugin" / "src" / "lib.rs",
    ]
    path = next((p for p in cands if p.is_file()), None)
    if path is None:
        raise ValueError("ci_patch44: 找不到 lib.rs，试过: " + ", ".join(str(p) for p in cands))
    path = path.resolve()
    options = dict(encoding="utf-8", errors="surrogateescape", newline="")
    with path.open("r", **options) as src:
        original = src.read()
        before = os.fstat(src.fileno())
    if "// ci_patch44:" in original:
        print("已应用")
        return
    updated = patch(original)
    tmp = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False,
                                         prefix=".ci_patch44-", **options) as dst:
            tmp = dst.name
            dst.write(updated)
            dst.flush()
            os.fchmod(dst.fileno(), stat.S_IMODE(before.st_mode))
            os.fsync(dst.fileno())
        now = path.stat()
        if any(getattr(now, k) != getattr(before, k)
               for k in ("st_dev", "st_ino", "st_size", "st_ctime_ns", "st_mtime_ns")):
            raise ValueError("src/lib.rs 在处理期间发生变化，未替换")
        os.replace(tmp, path)
        tmp = None
    finally:
        if tmp is not None:
            os.unlink(tmp)
    print("已应用")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError) as exc:
        print(f"ci_patch44: {exc}", file=sys.stderr)
        sys.exit(1)
