#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch45 —— 给 masterdb 开一条**独立的可写通道** `/mdb/exec`。

## 为什么要新增端点，而不是改 `/mdb/raw`

`/mdb/raw` 现在有两道限制（都在 `fn mdb_raw_query` 里）：

1. `!sql.to_uppercase().starts_with("SELECT")` → `only_select_allowed`
2. 关键词黑名单 `DROP/DELETE/INSERT/UPDATE/ALTER/ATTACH/DETACH/PRAGMA` 用
   `upper.contains(...)` 判定 —— 这有误伤：`SELECT * FROM t WHERE note='UPDATE'` 也会被拦

要挖洞就得能写，但把只读端点改成可写会让「只想看数据」的场景也承担风险。
所以这里**新开一个端点**，语义分开：

| 端点 | 语义 | 开关 |
|---|---|---|
| `/mdb/raw?sql=` | 只读，原样保留 | 无 |
| `/mdb/exec?sql=` | 可写（多语句 `execute_batch`） | 必须存在 `mdb_write.flag` 文件 |

flag 文件路径（存在其一即开）：
- `/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/mdb_write.flag`
- `/sdcard/Download/uma_so/mdb_write.flag`

想关掉就把文件删了 —— 不用重编 so。

## 锚点（都在 main 的 lib.rs 上核过）

| # | 锚点 | 做什么 |
|---|---|---|
| 1 | `\\n    "/mdb/raw",\\n`（端点总表） | 追加 `"/mdb/exec",` |
| 2 | `    } else if path.starts_with("/mdb/raw") {` | 前面插 `/mdb/exec` 分支 |
| 3 | `fn mdb_raw_query(` 的文档注释行 | 在函数前插入 `mdb_exec_allowed` + `mdb_exec_query` |

## 用法

    touch /sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/mdb_write.flag
    curl -s '127.0.0.1:18765/mdb/exec?sql=UPDATE gacha_data SET disp_order=1 WHERE id=10001'

退出码：0 = 已应用或本来就是；1 = 锚点找不到（打印诊断）
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "hachimi_ura_plugin" / "src" / "lib.rs"

MARK = "// ci_patch45:"
LIST_OLD = '\n    "/mdb/raw",\n'
LIST_NEW = '\n    "/mdb/raw",\n    "/mdb/exec",\n'
ROUTE_ANCHOR = '    } else if path.starts_with("/mdb/raw") {'
FN_ANCHOR = 'fn mdb_raw_query('

ROUTE_NEW = '''    } else if path.starts_with("/mdb/exec") {
        // ci_patch45: masterdb 可写通道（需 mdb_write.flag，删文件即关）
        let sql_exec = parse_query(&full_uri, "sql");
        mdb_exec_query(&sql_exec)
''' + ROUTE_ANCHOR

FUNCS = '''// ci_patch45: masterdb 可写通道（与只读的 /mdb/raw 隔离）
fn mdb_exec_allowed() -> bool {
    std::path::Path::new(
        "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/mdb_write.flag",
    )
    .exists()
        || std::path::Path::new("/sdcard/Download/uma_so/mdb_write.flag").exists()
}

fn mdb_exec_query(sql: &str) -> String {
    if sql.is_empty() {
        return r#"{"ok":false,"error":"missing ?sql= parameter"}"#.to_string();
    }
    if !mdb_exec_allowed() {
        return r#"{"ok":false,"error":"write_disabled","hint":"touch /sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/mdb_write.flag"}"#
            .to_string();
    }
    let mdb_path = match find_mdb_path() {
        Some(p) => p,
        None => return r#"{"ok":false,"error":"mdb_not_found"}"#.to_string(),
    };
    let conn = match Connection::open_with_flags(&mdb_path, OpenFlags::SQLITE_OPEN_READ_WRITE) {
        Ok(c) => c,
        Err(e) => {
            return format!(
                r#"{{"ok":false,"error":"open_failed","detail":"{}"}}"#,
                json_escape(&format!("{}", e))
            )
        }
    };
    match conn.execute_batch(sql) {
        Ok(()) => {
            let changes = conn.changes();
            format!(r#"{{"ok":true,"applied":true,"changes":{}}}"#, changes)
        }
        Err(e) => format!(
            r#"{{"ok":false,"error":"exec_failed","detail":"{}"}}"#,
            json_escape(&format!("{}", e))
        ),
    }
}

'''


def diagnose(text: str) -> str:
    out = ["候选诊断："]
    for pat, label in [
        (r'(?m)^\s*"/mdb/[a-z_/]+",\s*$', "/mdb 端点表项"),
        (r'(?m)^.*path\.starts_with\("/mdb/[a-z_]+"\).*$', "/mdb 分发分支"),
        (r'(?m)^.*fn mdb_raw_query.*$', "mdb_raw_query 定义"),
        (r'(?m)^.*fn find_mdb_path.*$', "find_mdb_path 定义"),
    ]:
        hits = re.findall(pat, text)
        out.append("  %-22s %d 处 %s" % (label, len(hits), [h.strip()[:60] for h in hits[:3]]))
    return "\n".join(out)


def patch(text: str) -> tuple[str, list[str]]:
    log: list[str] = []
    if MARK in text and '"/mdb/exec",' in text:
        log.append("已应用，跳过")
        return text, log

    if text.count(LIST_OLD) != 1:
        raise ValueError("端点表锚点出现 %d 次" % text.count(LIST_OLD))
    text = text.replace(LIST_OLD, LIST_NEW, 1)
    log.append("端点表: 已加 /mdb/exec")

    if text.count(ROUTE_ANCHOR) != 1:
        raise ValueError("分发锚点出现 %d 次" % text.count(ROUTE_ANCHOR))
    text = text.replace(ROUTE_ANCHOR, ROUTE_NEW, 1)
    log.append("分发: 已插 /mdb/exec 分支")

    if text.count(FN_ANCHOR) != 1:
        raise ValueError("函数锚点出现 %d 次" % text.count(FN_ANCHOR))
    text = text.replace(FN_ANCHOR, FUNCS + FN_ANCHOR, 1)
    log.append("函数: 已插 mdb_exec_allowed / mdb_exec_query")

    return text, log


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args()

    if not LIB.is_file():
        print("::error::ci_patch45: 找不到 %s" % LIB)
        return 1

    text = LIB.read_text(encoding="utf-8", errors="surrogateescape")
    try:
        new, log = patch(text)
    except ValueError as e:
        print("::error::ci_patch45: %s" % e)
        print(diagnose(text))
        return 1

    for l in log:
        print("  " + l)

    if a.dry_run:
        print("dry-run：%d → %d 字节" % (len(text), len(new)))
        return 0
    if new == text:
        print("已是应用状态。")
        return 0
    LIB.write_text(new, encoding="utf-8", errors="surrogateescape")
    print("patched src/lib.rs: %d -> %d bytes" % (len(text), len(new)))
    return 0


if __name__ == "__main__":
    sys.exit(main())