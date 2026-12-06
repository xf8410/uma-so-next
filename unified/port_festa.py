#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""unified/port_festa.py —— 把 3.28.16 合并线里的 festa（剧本 15 / 祭典杯）段
自动抽取、移植进 3.29.1 单文件 lib.rs。

## 为什么不能直接合文件

两条线都是一万五千行以上的单文件 lib.rs：
- `uma-so` 主线：3.29.1 基线 + 40 个补丁（RNG 探针、matsuri 决策、signal_guard…）
- `uma-festa-so-build`：3.28.16 全量快照（含 festa 注入，从未编译成功过）

逐行三方合并的冲突量等于重写。真正可行的粒度是 **顶层 item**：
把「和 festa 有关的那一组函数/结构体」连同它们的依赖闭包整体搬过来，
其余一概不碰。

## 抽取算法

1. 词法遮罩：把注释、字符串、字符字面量、raw string 全部替换成空格（长度不变），
   后续括号配平不会被 `"}"` 这种字面量骗到。
2. 顶层 item 切块：在遮罩上按「深度 0 且行首是 item 关键字」切，item 归属紧邻的
   `#[attr]` / `///` 行。
3. 种子：名字或正文含 `festa`（不分大小写）的 item。
4. 依赖闭包：种子引用的标识符若也是本文件顶层 item（或某个 impl 的方法），递归纳入。
5. 去重：目标 lib.rs 里已有同名 item 的，不搬（避免重复定义）。
6. 报告：搬了什么、跳过什么、哪些标识符在两边都找不到定义（这部分必须人看，
   很可能是 3.28.16 独有的私有辅助或别的模块里的东西）。

## 用法

    python3 unified/port_festa.py --src /tmp/festa_lib.rs --dry-run
    python3 unified/port_festa.py --src /tmp/festa_lib.rs --apply

默认 dry-run：只出报告不写文件。`--apply` 才落地，落地内容追加在 lib.rs 末尾，
带醒目的分隔注释块，便于事后 grep / 回滚。

退出码：0 = 有东西可搬（或已搬完）/ 2 = 源文件读不到 / 3 = 一个 festa item 都没找到
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
LIB = ROOT / "hachimi_ura_plugin" / "src" / "lib.rs"
REPORT = HERE / ".festa" / "report.md"

RUST_KEYWORDS = set("""as break const continue crate dyn else enum extern false fn for if impl in let
loop match mod move mut pub ref return self Self static struct super trait true type unsafe use
where while async await union macro_rules yield box try""".split())

ITEM_RE = re.compile(
    r"(?m)^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?"
    r"(?:(?:default|const|async|unsafe|extern[ \t]+\"C\")[ \t]+)*"
    r"(fn|struct|enum|union|static|const|impl|trait|type|mod|use)[ \t]+"
    r"([A-Za-z_][A-Za-z0-9_]*)"
)
IMPL_FN_RE = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?(?:unsafe[ \t]+)?fn[ \t]+([A-Za-z_][A-Za-z0-9_]*)")
IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
ATTR_LINE_RE = re.compile(r"(?m)^[ \t]*(?:#\[[^\n]*\]|///[^\n]*|//![^\n]*)[ \t]*$")


# ---------------------------------------------------------------- 词法遮罩
def mask(text: str) -> str:
    out = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        # 行注释
        if c == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
            i = j
            continue
        # 块注释
        if c == "/" and i + 1 < n and text[i + 1] == "*":
            j = text.find("*/", i + 2)
            j = n if j < 0 else j + 2
            out.append("".join("\n" if ch == "\n" else " " for ch in text[i:j]))
            i = j
            continue
        # raw string: r"..." / r#"..."# / br#"..."#
        m = re.match(r'b?r(#*)"', text[i:i + 24])
        if m and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            hashes = m.group(1)
            close = '"' + hashes
            j = text.find(close, i + m.end())
            j = n if j < 0 else j + len(close)
            out.append("".join("\n" if ch == "\n" else " " for ch in text[i:j]))
            i = j
            continue
        # 普通字符串（含 b"..."）
        if c == '"' or (c == "b" and i + 1 < n and text[i + 1] == '"'):
            start = i
            if c == "b":
                i += 1
            i += 1
            while i < n:
                if text[i] == "\\":
                    i += 2
                    continue
                if text[i] == '"':
                    i += 1
                    break
                i += 1
            out.append("".join("\n" if ch == "\n" else " " for ch in text[start:i]))
            continue
        # 字符字面量（区分生命周期）
        if c == "'":
            m = re.match(r"'\\(?:x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f]{1,6}\}|.)'", text[i:i + 12]) \
                or re.match(r"'(?:[^'\\\n])'", text[i:i + 4])
            if m:
                out.append(" " * m.end())
                i += m.end()
                continue
            out.append(c)
            i += 1
            continue
        out.append(c)
        i += 1
    return "".join(out)


# ---------------------------------------------------------------- item 切块
class Item:
    __slots__ = ("keyword", "name", "start", "end", "text", "names")

    def __init__(self, keyword, name, start, end, text, names):
        self.keyword = keyword
        self.name = name
        self.start = start
        self.end = end
        self.text = text
        self.names = names  # 该 item 对外提供的全部名字（impl 含方法名）


def top_level_items(text: str, masked: str) -> list[Item]:
    # 先算每行起始偏移
    starts = [0]
    for m in re.finditer("\n", masked):
        starts.append(m.end())
    # 行级别深度
    depth = 0
    line_depth = []
    for s in starts:
        line_depth.append(depth)
        ln = masked.find("\n", s)
        ln = len(masked) if ln < 0 else ln
        for ch in masked[s:ln]:
            if ch in "{([":
                depth += 1
            elif ch in "})]":
                depth = max(0, depth - 1)
        if ln >= len(masked):
            break

    # 候选起点行：深度 0 且行首匹配 item 关键字
    cand = []
    for idx, s in enumerate(starts):
        if idx >= len(line_depth):
            break
        if line_depth[idx] != 0:
            continue
        seg = masked[s:s + 160]
        if ITEM_RE.match(seg):
            cand.append(s)
    if not cand:
        return []

    # 把紧邻的属性/文档注释行吞进 item 起点
    row_of = {}
    for idx, s in enumerate(starts):
        row_of[s] = idx
    items: list[Item] = []
    for k, s in enumerate(cand):
        end = cand[k + 1] if k + 1 < len(cand) else len(text)
        begin = s
        # 向上吞属性行
        r = row_of.get(s)
        while r is not None and r > 0:
            prev = starts[r - 1]
            line = masked[prev:starts[r]]
            if ATTR_LINE_RE.match(line):
                begin = prev
                r -= 1
            else:
                break
        chunk = text[begin:end]
        m = ITEM_RE.search(masked[begin:end])
        if not m:
            continue
        keyword, name = m.group(1), m.group(2)
        names = {name}
        if keyword == "impl":
            names |= set(IMPL_FN_RE.findall(masked[begin:end]))
        items.append(Item(keyword, name, begin, end, chunk, names))
    return items


def idents(text: str, masked: str) -> set[str]:
    # 用遮罩取标识符，避免把字符串里的词当成引用
    return {w for w in IDENT_RE.findall(masked) if w not in RUST_KEYWORDS}


# ---------------------------------------------------------------- 主流程
def build_report(src_path: Path, apply: bool) -> int:
    try:
        src_raw = src_path.read_text(encoding="utf-8", errors="replace")
    except OSError as e:
        print("::error::port_festa: 读不到源文件 %s: %s" % (src_path, e))
        return 2
    dst_raw = LIB.read_text(encoding="utf-8", errors="replace")

    src_masked = mask(src_raw)
    dst_masked = mask(dst_raw)

    src_items = top_level_items(src_raw, src_masked)
    dst_items = top_level_items(dst_raw, dst_masked)

    provider: dict[str, Item] = {}
    for it in src_items:
        for nm in it.names:
            provider.setdefault(nm, it)
    dst_names = set()
    for it in dst_items:
        dst_names |= it.names

    hit = [it for it in src_items if "festa" in (it.name + it.text).lower()]
    if not hit:
        print("::error::port_festa: %s 里一个 festa item 都没找到" % src_path.name)
        return 3

    closure: dict[str, Item] = {}
    queue = [it for it in hit]
    seen = set()
    unresolved: set[str] = set()
    while queue:
        it = queue.pop()
        key = (it.start, it.end)
        if key in seen:
            continue
        seen.add(key)
        refs = idents(it.text, mask(it.text))
        for r in refs:
            if r in it.names:
                continue
            dep = provider.get(r)
            if dep is not None:
                queue.append(dep)
            elif r not in dst_names:
                unresolved.add(r)
        closure[it.name + "@%d" % it.start] = it

    picked = sorted(closure.values(), key=lambda x: x.start)
    to_port = [it for it in picked if not (set(it.names) & dst_names)]
    skipped = [it for it in picked if set(it.names) & dst_names]

    REPORT.parent.mkdir(parents=True, exist_ok=True)
    lines = []
    lines.append("# festa 移植报告\n")
    lines.append("- 源文件：`%s`（%d 字节）" % (src_path.name, len(src_raw)))
    lines.append("- 目标：`hachimi_ura_plugin/src/lib.rs`（%d 字节）" % len(dst_raw))
    lines.append("- 源里顶层 item：%d；目标里顶层 item：%d" % (len(src_items), len(dst_items)))
    lines.append("- festa 直接命中：%d；依赖闭包：%d；待移植：%d；目标已有跳过：%d"
                 % (len(hit), len(picked), len(to_port), len(skipped)))
    lines.append("")
    lines.append("## 待移植（%d）\n" % len(to_port))
    for it in to_port:
        lines.append("- `%s %s`（%d 字节）" % (it.keyword, it.name, len(it.text)))
    lines.append("")
    lines.append("## 目标已有同名、跳过（%d）\n" % len(skipped))
    for it in skipped:
        lines.append("- `%s %s`" % (it.keyword, it.name))
    lines.append("")
    lines.append("## 两边都找不到定义的引用（%d，需人工确认）\n" % len(unresolved))
    for r in sorted(unresolved)[:400]:
        lines.append("- `%s`" % r)
    text_report = "\n".join(lines) + "\n"
    REPORT.write_text(text_report, encoding="utf-8")
    print(text_report)

    if not apply:
        print("dry-run：未写 lib.rs。加 --apply 落地。")
        return 0

    if not to_port:
        print("没有需要新增的 item（目标已包含闭包内全部定义），lib.rs 未改动。")
        return 0

    banner = (
        "\n\n// =====================================================================\n"
        "// unified/port_festa.py —— 从 3.28.16 合并线移植的 festa（剧本 15）段\n"
        "// 来源：uma-festa-so-build/hachimi_ura_plugin/src/lib.rs\n"
        "// 生成时间：%s\n"
        "// 依赖闭包里未解析的引用见 unified/.festa/report.md，那部分没搬。\n"
        "// =====================================================================\n"
        % __import__("time").strftime("%Y-%m-%d %H:%M:%S")
    )
    body = "\n".join(it.text.rstrip() + "\n" for it in to_port)
    LIB.write_text(dst_raw + banner + body, encoding="utf-8")
    print("已追加 %d 个 item 到 lib.rs（+%d 字节）" % (len(to_port), len(banner) + len(body)))
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="移植 festa 段")
    ap.add_argument("--src", required=True, help="3.28.16 的 lib.rs 路径")
    ap.add_argument("--apply", action="store_true", help="真正写入 lib.rs")
    ap.add_argument("--dry-run", action="store_true", help="只出报告（默认行为）")
    a = ap.parse_args()
    if not LIB.is_file():
        print("::error::port_festa: 找不到目标 %s" % LIB)
        return 2
    return build_report(Path(a.src), apply=a.apply and not a.dry_run)


if __name__ == "__main__":
    sys.exit(main())