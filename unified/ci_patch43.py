#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch43 —— 版本号三处对齐 + 新增 `/debug/unified` 自证端点。

## 为什么

用户的原话：**「版本号不代表一切，而且内置版本号和外部版本号你并没有帮我同步更新，
你应该注意功能，而不是版本号。」**

拆成两件正事：

1. **版本三处对齐**（改一处就全变，不靠人记）：
   - 外部：`Cargo.toml` 的 `version`（全仓唯一来源）
   - 内置：`lib.rs` 的 `PLUGIN_VERSION = env!("CARGO_PKG_VERSION")` → `/health` 的 `"version"`
   - 构建：`build.rs` 注入 `URA_BUILD`（git 短 sha）→ 本补丁新增 `BUILD_ID` 常量
   于是 `/health` 里能同时看到 `"version":"<Cargo.toml 的值>","build":"<sha>"`。

2. **功能自证**：新增 `/debug/unified`，一次把「这个 so 到底带了什么」吐出来：
   版本 / 构建 / 日志目录与计数 / selfcheck 摘要 / 最近 30 条日志。
   同名文件换了没换、日志功能在不在，看这一个端点就知道，不用比版本号。

## 锚点（都在 main 的 lib.rs 上核过）

| # | 锚点 | 做什么 |
|---|---|---|
| 1 | `const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");` | 后面加 `BUILD_ID` |
| 2 | `s.push_str(&endpoint_list_json());` + `s.push_str("]}");` | /health 补 build / log_dir / counters |
| 3 | `    } else if path == "/" \|\| path == "/health" {` | 前面插 `/debug/unified` 分支 |
| 4 | `\\n            "/health",\\n`（12 空格，启动白名单） | 加白名单项 |
| 5 | `\\n    "/health",\\n`（4 空格，端点总表） | 加端点表项 |

**4 必须排在 5 前面**：12 空格那行包含 4 空格写法的子串，顺序反了会误替换。

## 用法

    python3 unified/ci_patch43.py --dry-run
    python3 unified/ci_patch43.py

退出码：0 = 已应用或本来就是；1 = 锚点找不到（会打印候选诊断）
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "hachimi_ura_plugin" / "src" / "lib.rs"

MARK = "// ci_patch43:"
VERSION_ANCHOR = 'const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");'

BUILD_ID_BLOCK = '''
/// 构建标识：git 短 sha，由 build.rs 的 `cargo:rustc-env=URA_BUILD` 注入；
/// 源码包没有 .git 时回退 "dev"。与 `PLUGIN_VERSION` 一起出现在 /health 与 /debug/unified。
const BUILD_ID: &str = match option_env!("URA_BUILD") {
    Some(v) => v,
    None => "dev",
};
// ci_patch43: build-id
'''

HEALTH_OLD = '''        s.push_str(&endpoint_list_json());
        s.push_str("]}");'''

HEALTH_NEW = '''        s.push_str(&endpoint_list_json());
        s.push_str(r#"","build":""#);
        s.push_str(BUILD_ID);
        s.push_str(r#"","log_dir":""#);
        s.push_str(&crate::unified_log::dir_path());
        s.push_str(r#"","counters":"#);
        s.push_str(&crate::unified_log::counters_json());
        s.push_str(r#"","unified":true}}"#);
        s
        // ci_patch43: health'''

HEALTH_ROUTE_ANCHOR = '''    } else if path == "/" || path == "/health" {'''

UNIFIED_ROUTE = '''    } else if path == "/debug/unified" {
        // ci_patch43: 自证端点 —— 版本 / 构建 / 日志 / 自检，一次看完
        let sc = crate::unified_log::selfcheck();
        let lt = crate::unified_log::tail(30);
        let esc = |s: &str| -> String {
            s.replace('\\\\', "/").replace('"', "'").replace('\\n', " | ").replace('\\r', "")
        };
        format!(
            r#"{{"ok":true,"version":"{}","build":"{}","counters":{},"selfcheck":"{}","last30":"{}"}}"#,
            PLUGIN_VERSION,
            BUILD_ID,
            crate::unified_log::counters_json(),
            esc(&sc),
            esc(&lt)
        )
''' + HEALTH_ROUTE_ANCHOR

BOOT_OLD = '\n            "/health",\n'
BOOT_NEW = '\n            "/health",\n            "/debug/unified",\n'

LIST_OLD = '\n    "/health",\n'
LIST_NEW = '\n    "/health",\n    "/debug/unified",\n'


def diagnose(text: str) -> str:
    out = ["候选诊断（把这些行贴给补丁作者校准锚点）："]
    checks = [
        (r'(?m)^.*PLUGIN_VERSION.*$', "PLUGIN_VERSION 行"),
        (r'(?m)^\s*s\.push_str\(&endpoint_list_json\(\);.*$', "endpoint_list_json 行"),
        (r'(?m)^.*path == "/" \|\| path == "/health".*$', "health 分发分支"),
        (r'(?m)^[ \t]*"/health",[ \t]*$', "/health 表项（含缩进）"),
        (r'(?m)^[ \t]*"/debug/[a-z_]+",[ \t]*$', "/debug 表项样例"),
    ]
    for pat, label in checks:
        hits = re.findall(pat, text)
        out.append("  %-24s %d 处  %s" % (label, len(hits), [h.strip()[:60] for h in hits[:4]]))
    return "\n".join(out)


def patch(text: str) -> tuple[str, list[str]]:
    log: list[str] = []

    if MARK in text and 'path == "/debug/unified"' in text:
        log.append("已应用（检测到 ci_patch43 标记与端点），跳过")
        return text, log

    # ---- 1. BUILD_ID ----
    if "const BUILD_ID:" in text:
        log.append("BUILD_ID: 已存在，跳过")
    else:
        if text.count(VERSION_ANCHOR) != 1:
            raise ValueError("PLUGIN_VERSION 锚点出现 %d 次（应为 1）" % text.count(VERSION_ANCHOR))
        text = text.replace(VERSION_ANCHOR, VERSION_ANCHOR + "\n" + BUILD_ID_BLOCK, 1)
        log.append("BUILD_ID: 已插入")

    # ---- 3. /debug/unified 分支 ----
    if 'path == "/debug/unified"' in text:
        log.append("端点分支: 已存在，跳过")
    else:
        if text.count(HEALTH_ROUTE_ANCHOR) != 1:
            raise ValueError("health 分发锚点出现 %d 次（应为 1）" % text.count(HEALTH_ROUTE_ANCHOR))
        text = text.replace(HEALTH_ROUTE_ANCHOR, UNIFIED_ROUTE, 1)
        log.append("端点分支: 已插入 /debug/unified")

    # ---- 4. 启动白名单（12 空格）——必须在 5 之前 ----
    if text.count(BOOT_OLD) != 1:
        raise ValueError("启动白名单锚点出现 %d 次（应为 1，12 空格）" % text.count(BOOT_OLD))
    text = text.replace(BOOT_OLD, BOOT_NEW, 1)
    log.append("启动白名单: 已加 /debug/unified")

    # ---- 5. 端点总表（4 空格）----
    if text.count(LIST_OLD) != 1:
        raise ValueError("端点总表锚点出现 %d 次（应为 1，4 空格）" % text.count(LIST_OLD))
    text = text.replace(LIST_OLD, LIST_NEW, 1)
    log.append("端点总表: 已加 /debug/unified")

    return text, log


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args()

    if not LIB.is_file():
        print("::error::ci_patch43: 找不到 %s" % LIB)
        return 1

    text = LIB.read_text(encoding="utf-8", errors="surrogateescape")
    try:
        new, log = patch(text)
    except ValueError as e:
        print("::error::ci_patch43: %s" % e)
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