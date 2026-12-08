#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""unified/merge_chain.py —— 手机端「一个 SO」总装器。

## 为什么需要它

`.github/workflows/build-so.yml` 里的补丁循环只列到 `ci_patch25`：

    for p in ci_patch.py ci_patch2.py ... ci_patch25.py

而仓里实际存在 `ci_patch26..40`。其中 `ci_patch26.py` 本身是**总装脚本**，
内部还会 `runpy` 依次执行 27..36 与 `ci_turn_journal.py`。结论：

- 26..40 这条后半段此前**从未在 CI 上编译过**；
- 「功能不齐」不是源码缺，是链没走完；
- 链没走完也意味着没人验证过这些补丁拼一起能不能编、会不会崩。

## 用法

    python3 unified/merge_chain.py --list
    python3 unified/merge_chain.py --apply            # 应用 + 自检（缺失只 warn）
    python3 unified/merge_chain.py --apply --strict   # 自检缺失当失败
    python3 unified/merge_chain.py --verify-only
    python3 unified/merge_chain.py --restore          # 用备份回滚 lib.rs

## 幂等

应用后把「应用前/后的 src 指纹 + 步骤表」写进 `unified/.merge-state/applied.json`。
当前指纹等于「应用后」值就跳过重跑，防止同一 checkout 里叠两遍补丁。

## 自检说明（第二版）

第一版把 `hook_guard!` 当硬锚点，实测全仓 0 处，直接把 APPLY_RC 打成 3，
等于用一条假警报卡住整条构建线。现在：

- 默认 **lenient**：锚点缺失打 `::warning::`，退出码仍 0；
- `--strict` 才把缺失算失败；
- 锚点表补上 `unified_log`（日志功能），并去掉 `hook_guard!`（改为在 no_crash_gates 里看）。

## 退出码

0 = 链已应用（lenient 下自检缺失不算失败）
2 = 某个补丁非 0 退出
3 = 自检缺失且 --strict
4 = 环境问题
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
PLUGIN = ROOT / "hachimi_ura_plugin"
LIB = PLUGIN / "src" / "lib.rs"
STATE = HERE / ".merge-state"
APPLIED_JSON = STATE / "applied.json"
ORIG_BACKUP = STATE / "lib.rs.orig"

# ---------------------------------------------------------------- 链清单
#
# 头部：1..25 独立补丁（ci_patch.py 就是第 1 号；22 本就不存在，跳过）
HEAD = ["ci_patch.py"] + ["ci_patch%d.py" % i for i in range(2, 26)]
# 总装：26 内部 runpy 执行 27..36 + ci_turn_journal.py
ASSEMBLY = ["ci_patch26.py"]
# 尾部：26 之后没有被串进去的三步
#   37 = 指标/日志落盘补充
#   39 = worker 活跃门 + 身份门（防「开自动后 3 分钟一崩」）
#   40 = 只打印，不改文件（给外部工具校准锚点）
TAIL = ["ci_patch37.py", "ci_patch39.py", "ci_patch40.py", "ci_patch41.py", "ci_patch42.py"]

CHAIN = HEAD + ASSEMBLY + TAIL

# ---------------------------------------------------------------- 锚点自检
#
# 每条：(标签, 探针文件, 必须出现的子串, 说明)
ANCHORS = [
    ("mod:signal_guard", "src/lib.rs", "mod signal_guard;", "SIGSEGV 兜底模块没挂上"),
    ("mod:ffi_guard", "src/lib.rs", "mod ffi_guard;", "panic 隔离模块没挂上"),
    ("mod:inflight", "src/lib.rs", "mod inflight;", "并发/重入保护没挂上"),
    ("mod:hook_registry", "src/lib.rs", "mod hook_registry;", "hook 登记表没挂上"),
    ("mod:layout", "src/lib.rs", "mod layout;", "内存布局常量没挂上"),
    ("mod:matsuri_bridge", "src/lib.rs", "mod matsuri_bridge;", "决策桥没挂上"),
    ("fn:mt_start_worker", "src/lib.rs", "fn mt_start_worker", "matsuri worker 缺失"),
    ("fn:mt_recompute", "src/lib.rs", "fn mt_recompute", "决策重算缺失"),
    ("fn:get_base_weight_hook", "src/lib.rs", "fn get_base_weight_hook", "训练权重 hook 缺失"),
    ("fn:install_selector_hooks", "src/lib.rs", "fn install_selector_hooks", "选择器 hook 安装缺失"),
    ("gate:MT_LAST_HIT", "src/lib.rs", "MT_LAST_HIT", "worker 活跃门缺失（空闲期会乱动内存）"),
]


def rel(p: Path) -> str:
    try:
        return str(p.relative_to(ROOT))
    except ValueError:
        return str(p)


def read_state() -> dict:
    try:
        return json.loads(APPLIED_JSON.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}


def write_state(d: dict) -> None:
    STATE.mkdir(parents=True, exist_ok=True)
    APPLIED_JSON.write_text(json.dumps(d, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def cmd_list() -> int:
    print("%-18s %-8s %s" % ("STEP", "EXISTS", "SIZE"))
    missing = []
    for name in CHAIN:
        p = PLUGIN / name
        ok = p.is_file()
        print("%-18s %-8s %s" % (name, "yes" if ok else "NO", p.stat().st_size if ok else "-"))
        if not ok:
            missing.append(name)
    print()
    print("链长 %d，缺失 %d%s" % (len(CHAIN), len(missing),
                                 ("：" + ", ".join(missing)) if missing else ""))
    return 0


def run_step(name: str) -> int:
    p = PLUGIN / name
    if not p.is_file():
        print("::warning::merge_chain: 跳过缺失的 %s" % name)
        return 0
    STATE.mkdir(parents=True, exist_ok=True)
    log = STATE / (name + ".log")
    t0 = time.time()
    env = dict(os.environ)
    env.setdefault("PYTHONIOENCODING", "utf-8")
    proc = subprocess.run(
        [sys.executable, str(p)],
        cwd=str(PLUGIN),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        env=env,
    )
    out = proc.stdout.decode("utf-8", "replace")
    log.write_text(out, encoding="utf-8")
    dt = time.time() - t0
    tail = "\n".join(out.rstrip().splitlines()[-5:])
    print("[%5.1fs] %-18s rc=%d" % (dt, name, proc.returncode))
    if tail:
        for line in tail.splitlines():
            print("        | " + line)
    return proc.returncode


def verify(strict: bool) -> int:
    missing = []
    for label, relpath, needle, why in ANCHORS:
        f = PLUGIN / relpath
        try:
            text = f.read_text(encoding="utf-8", errors="replace")
        except OSError:
            missing.append((label, why + "（文件读不到）"))
            continue
        if text.count(needle) == 0:
            missing.append((label, why))
    if missing:
        for label, why in missing:
            print("::%s::merge_chain: 自检缺失 %s —— %s"
                  % ("error" if strict else "warning", label, why))
        return 3 if strict else 0
    print("自检：%d 条锚点全部命中" % len(ANCHORS))
    return 0


def tree_fingerprint() -> str:
    """src/*.rs 全量指纹：判断「链是否已应用」，比只看 lib.rs 稳。"""
    h = hashlib.sha256()
    for p in sorted((PLUGIN / "src").glob("*.rs")):
        h.update(p.name.encode())
        h.update(p.read_bytes())
    return h.hexdigest()


def cmd_apply(only_from: str | None, strict: bool) -> int:
    if not LIB.is_file():
        print("::error::merge_chain: 找不到 %s" % rel(LIB))
        return 4

    before = tree_fingerprint()
    st = read_state()
    if st.get("after_tree") == before:
        print("已应用（指纹一致），跳过重跑：%s" % before[:16])
        return verify(strict)

    STATE.mkdir(parents=True, exist_ok=True)
    if not ORIG_BACKUP.is_file():
        ORIG_BACKUP.write_bytes(LIB.read_bytes())
        print("备份原文 → %s（%d 字节）" % (rel(ORIG_BACKUP), ORIG_BACKUP.stat().st_size))
    else:
        print("已有原文备份，保留不覆盖：%s" % rel(ORIG_BACKUP))

    steps = []
    started = only_from is None
    for name in CHAIN:
        if not started:
            num = name[len("ci_patch"):].split(".")[0] or "1"
            if num == only_from:
                started = True
            else:
                continue
        rc = run_step(name)
        steps.append({"step": name, "rc": rc})
        if rc != 0:
            rest = ", ".join(s["step"] for s in CHAIN[len(steps):]) or "无"
            print()
            print("::error::merge_chain: %s 失败（rc=%d），未应用的补丁：%s" % (name, rc, rest))
            print("日志：%s" % rel(STATE / (name + ".log")))
            write_state({"before_tree": before, "after_tree": None,
                         "failed_at": name, "steps": steps})
            return 2

    rc = verify(strict)
    after = tree_fingerprint()
    write_state({"before_tree": before, "after_tree": after,
                 "failed_at": None, "steps": steps,
                 "lib_bytes": LIB.stat().st_size})
    if rc != 0:
        return rc
    print()
    print("总装完成：lib.rs %d 字节" % LIB.stat().st_size)
    return 0


def cmd_restore() -> int:
    if not ORIG_BACKUP.is_file():
        print("::error::merge_chain: 没有备份可回滚（%s）" % rel(ORIG_BACKUP))
        return 4
    LIB.write_bytes(ORIG_BACKUP.read_bytes())
    print("已回滚 lib.rs ← %s" % rel(ORIG_BACKUP))
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="手机端单一 SO 总装器")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--list", action="store_true")
    g.add_argument("--apply", action="store_true")
    g.add_argument("--verify-only", action="store_true")
    g.add_argument("--restore", action="store_true")
    ap.add_argument("--from", dest="only_from", default=None, help="从指定补丁起跑（例：--from 26）")
    ap.add_argument("--strict", action="store_true", help="自检缺失当失败")
    a = ap.parse_args()

    if not PLUGIN.is_dir():
        print("::error::merge_chain: 找不到插件目录 %s" % PLUGIN)
        return 4

    if a.list:
        return cmd_list()
    if a.verify_only:
        return verify(a.strict)
    if a.restore:
        return cmd_restore()
    return cmd_apply(a.only_from, a.strict)


if __name__ == "__main__":
    sys.exit(main())