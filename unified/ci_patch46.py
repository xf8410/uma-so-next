#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch46 —— 给 so 加「发包」能力：`/net/send`（哑管道）。

## 为什么是哑管道

`ureq` 已经在依赖里，但只用于两处 GET（拉表格），`msgpack` 编码能力为 0。
要做"发包协议版本"，有两条路：

A. 在 so 里实现 msgpack 编码器 + 各接口的请求结构 → 工作量大、和游戏版本强耦合
B. **哑管道**：so 只负责「按给定 URL / 方法 / 头 / 原始 body 发出去，并把原始响应回传」
   body 由外部生成（node/python 甚至手写 hex）→ 版本无关、改协议不用重编 so

这里选 B。之后要发 `exec_command` / `race_out` / `get_choice_reward`，只需把 msgpack 字节
写成文件或 hex 传进来即可。

## 端点

    GET /net/send?url=<URL>&method=POST&h=<K:V;K:V>&body_file=<path>
    GET /net/send?url=<URL>&method=POST&h=...&body_hex=<hex>

- `method` 缺省 POST
- `h` 用分号分隔的 `K:V`，常用于 `SID:...;APP-VER:2.33.2;RES-VER:...;ViewerID:...`
- `body_file` 优先于 `body_hex`（长 body 用文件，避开 URL 长度限制）
- 默认带 UnityWebRequest 的 User-Agent（服务端有时按 UA 分流）

返回：

    {"ok":true,"status":200,"req_bytes":413,"resp_bytes":16613,
     "resp_hex":"…(最多 8KB hex)","resp_text":"…(最多 600 字符, 非 UTF-8 用 \\uFFFD)",
     "resp_headers":[["content-type","application/x-msgpack"], …]}

## 开关

必须存在 `net_send.flag`（与 `/mdb/exec` 一致的风格，删文件即关）：

    touch /sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/net_send.flag

## 锚点（45 应用之后仍然唯一）

| # | 锚点 | 做什么 |
|---|---|---|
| 1 | `\\n    "/mdb/exec",\\n`（45 之后）或 `\\n    "/mdb/raw",\\n`（45 之前） | 加 `/net/send` 表项 |
| 2 | `    } else if path.starts_with("/mdb/exec") {` 或 `...("/mdb/raw")` | 前面插分支 |
| 3 | `fn mdb_exec_allowed(` 或 `fn mdb_raw_query(` | 前面插函数 |

退出码：0 = 已应用或本来就是；1 = 锚点找不到（打印诊断）
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "hachimi_ura_plugin" / "src" / "lib.rs"

MARK = "// ci_patch46:"

# 表项锚点：优先 45 之后的位置，否则退回 raw
LIST_ANCHORS = ['\n    "/mdb/exec",\n', '\n    "/mdb/raw",\n']
ROUTE_ANCHORS = ['    } else if path.starts_with("/mdb/exec") {',
                 '    } else if path.starts_with("/mdb/raw") {']
FN_ANCHORS = ["fn mdb_exec_allowed(", "fn mdb_raw_query("]

ROUTE_NEW = '''    } else if path.starts_with("/net/send") {
        // ci_patch46: 哑管道发包（需 net_send.flag）
        net_send_query(&full_uri)
'''

FUNCS = '''// ci_patch46: 通用发包（哑管道）—— body 由外部生成，这里只发出去并回传原始响应
fn net_send_allowed() -> bool {
    std::path::Path::new(
        "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/net_send.flag",
    )
    .exists()
        || std::path::Path::new("/sdcard/Download/uma_so/net_send.flag").exists()
}

fn net_hex_decode(s: &str) -> Vec<u8> {
    let b = s.trim().as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = (b[i] as char).to_digit(16);
        let lo = (b[i + 1] as char).to_digit(16);
        if let (Some(h), Some(l)) = (hi, lo) {
            out.push(((h << 4) | l) as u8);
        }
        i += 2;
    }
    out
}

fn net_hex_encode(data: &[u8], max_bytes: usize) -> String {
    const T: &[u8] = b"0123456789abcdef";
    let n = data.len().min(max_bytes);
    let mut s = String::with_capacity(n * 2);
    for &b in &data[..n] {
        s.push(T[(b >> 4) as usize] as char);
        s.push(T[(b & 0x0f) as usize] as char);
    }
    s
}

fn net_send_query(full_uri: &str) -> String {
    if !net_send_allowed() {
        return r#"{"ok":false,"error":"net_send_disabled","hint":"touch /sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/net_send.flag"}"#
            .to_string();
    }
    let url = parse_query(full_uri, "url");
    if url.is_empty() {
        return r#"{"ok":false,"error":"missing ?url= parameter"}"#.to_string();
    }
    let mut method = parse_query(full_uri, "method");
    if method.is_empty() {
        method = "POST".to_string();
    }
    method = method.to_uppercase();

    let body_file = parse_query(full_uri, "body_file");
    let body_hex = parse_query(full_uri, "body_hex");
    let mut body: Vec<u8> = Vec::new();
    if !body_file.is_empty() {
        match std::fs::read(&body_file) {
            Ok(b) => body = b,
            Err(e) => {
                return format!(
                    r#"{{"ok":false,"error":"body_file_read","detail":"{}"}}"#,
                    json_escape(&format!("{}", e))
                )
            }
        }
    } else if !body_hex.is_empty() {
        body = net_hex_decode(&body_hex);
    }

    let mut req = ureq::request(&method, &url);
    req = req.set(
        "User-Agent",
        "UnityPlayer/2022.3.62f1 (UnityWebRequest/1.0, libcurl/8.5.0-DEV)",
    );
    let hkv = parse_query(full_uri, "h");
    if !hkv.is_empty() {
        for pair in hkv.split(';') {
            if let Some((k, v)) = pair.split_once(':') {
                let k = k.trim();
                if !k.is_empty() {
                    req = req.set(k, v.trim());
                }
            }
        }
    }

    let result = if method == "GET" || method == "HEAD" {
        req.call()
    } else {
        req.send_bytes(&body)
    };

    let (status, resp) = match result {
        Ok(r) => (r.status(), r),
        Err(ureq::Error::Status(code, r)) => (code, r),
        Err(e) => {
            return format!(
                r#"{{"ok":false,"error":"send_failed","detail":"{}"}}"#,
                json_escape(&format!("{}", e))
            )
        }
    };

    let mut headers: Vec<String> = Vec::new();
    for name in resp.headers_names() {
        if let Some(v) = resp.header(&name) {
            headers.push(format!(
                r#"["{}","{}"]"#,
                json_escape(&name),
                json_escape(v)
            ));
        }
    }

    let mut buf: Vec<u8> = Vec::new();
    {
        use std::io::Read;
        let mut reader = resp.into_reader();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > 65536 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    let text_preview: String = String::from_utf8_lossy(&buf)
        .chars()
        .take(600)
        .collect();
    format!(
        r#"{{"ok":true,"status":{},"req_method":"{}","req_url":"{}","req_bytes":{},"resp_bytes":{},"resp_hex":"{}","resp_text":"{}","resp_headers":[{}]}}"#,
        status,
        json_escape(&method),
        json_escape(&url),
        body.len(),
        buf.len(),
        net_hex_encode(&buf, 8192),
        json_escape(&text_preview),
        headers.join(",")
    )
}

'''


def find_one(text: str, anchors: list[str], label: str) -> tuple[str, int]:
    for a in anchors:
        n = text.count(a)
        if n == 1:
            return a, n
        if n > 1:
            raise ValueError("%s 锚点 %r 出现 %d 次（应为 1）" % (label, a.strip()[:50], n))
    raise ValueError("%s 锚点全部未命中：%s" % (label, anchors))


def diagnose(text: str) -> str:
    out = ["候选诊断："]
    for pat, label in [
        (r'(?m)^\s*"/mdb/[a-z_/]+",\s*$', "/mdb 表项"),
        (r'(?m)^.*path\.starts_with\("/mdb/[a-z_]+"\).*$', "/mdb 分支"),
        (r'(?m)^.*fn mdb_[a-z_]+\(.*$', "mdb 函数"),
        (r'(?m)^\s*"/net/[a-z_/]+",\s*$', "/net 表项"),
    ]:
        hits = re.findall(pat, text)
        out.append("  %-16s %d 处 %s" % (label, len(hits), [h.strip()[:50] for h in hits[:3]]))
    return "\n".join(out)


def patch(text: str) -> tuple[str, list[str]]:
    log: list[str] = []
    if MARK in text and '"/net/send",' in text:
        log.append("已应用，跳过")
        return text, log

    list_anchor, _ = find_one(text, LIST_ANCHORS, "端点表")
    text = text.replace(list_anchor, list_anchor + '    "/net/send",\n', 1)
    log.append("端点表: 已加 /net/send（锚点 %r）" % list_anchor.strip())

    route_anchor, _ = find_one(text, ROUTE_ANCHORS, "分发")
    text = text.replace(route_anchor, ROUTE_NEW + route_anchor, 1)
    log.append("分发: 已插 /net/send 分支")

    fn_anchor, _ = find_one(text, FN_ANCHORS, "函数")
    text = text.replace(fn_anchor, FUNCS + fn_anchor, 1)
    log.append("函数: 已插 net_send_allowed / net_send_query")

    return text, log


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args()

    if not LIB.is_file():
        print("::error::ci_patch46: 找不到 %s" % LIB)
        return 1

    text = LIB.read_text(encoding="utf-8", errors="surrogateescape")
    try:
        new, log = patch(text)
    except ValueError as e:
        print("::error::ci_patch46: %s" % e)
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