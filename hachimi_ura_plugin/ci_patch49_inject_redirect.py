#!/usr/bin/env python3
"""ci_patch49 —— 把 resp_inject（响应注入）+ url_redirect（请求层 URL 改写）接进 lib.rs。

前置：build-so.yml 的补丁链（ci_patch.py … ci_patch25.py, ci_patch41.py）已应用。

改动（全部带 `ci_patch49` 标记，可重复执行）：
  1. mod resp_inject; mod url_redirect;
  2. ENDPOINTS / BOOT_SAFE_EXACT 里登记 /api/inject/* 与 /api/redirect/*
  3. handle_http 的 k_batch::dispatch 之前插入两行 dispatch
  4. decompress_response_hook_handler 返回前按 PENDING_URL 顶掉 body（resp_inject）
  5. post_hook_handler：无条件登记 PENDING_URL；命中 url_redirect 时把 url 换成新 Il2CppString 再调 original
  6. hachimi_init_v3：start_http_server() 之后立刻 reload 两份配置
"""
import pathlib
import sys

SRC = pathlib.Path("src/lib.rs")
text = SRC.read_text(encoding="utf-8", errors="surrogateescape")
orig_len = len(text)
changed = []


def must(cond, msg):
    if not cond:
        print("::error::ci_patch49: " + msg)
        sys.exit(1)


# ---------------------------------------------------------------- 1) mod
if "mod resp_inject;" not in text:
    anchor = "mod meta_hint;"
    must(text.count(anchor) >= 1, "anchor not found: mod meta_hint;")
    text = text.replace(anchor, anchor + "\nmod resp_inject;\nmod url_redirect;", 1)
    changed.append("mod(+2)")

# ---------------------------------------------------------------- 2) ENDPOINTS
endpoints = [
    "/api/inject/status",
    "/api/inject/reload",
    "/api/inject/toggle",
    "/api/inject/rule",
    "/api/inject/seed",
    "/api/inject/pending/clear",
    "/api/redirect/status",
    "/api/redirect/reload",
    "/api/redirect/toggle",
    "/api/redirect/config",
]
if "ci_patch49 endpoints" not in text:
    head = text.find("const ENDPOINTS: &[&str] = &[")
    must(head >= 0, "const ENDPOINTS not found")
    tail = text.find("\n];", head)
    must(tail >= 0, "ENDPOINTS end not found")
    ins = "\n    // ci_patch49 endpoints"
    for p in endpoints:
        ins += '\n    "%s",' % p
    text = text[:tail] + ins + text[tail:]
    changed.append("ENDPOINTS(+%d)" % len(endpoints))

# ---------------------------------------------------------------- 2b) BOOT_SAFE
if "ci_patch49 boot-safe" not in text:
    head = text.find("const BOOT_SAFE_EXACT: &[&str] = &[")
    must(head >= 0, "BOOT_SAFE_EXACT not found")
    tail = text.find("];", head)
    must(tail >= 0, "BOOT_SAFE_EXACT end not found")
    ins = "\n            // ci_patch49 boot-safe"
    for p in endpoints:
        ins += '\n            "%s",' % p
    text = text[:tail] + ins + "\n        " + text[tail:]
    changed.append("BOOT_SAFE(+%d)" % len(endpoints))

# ---------------------------------------------------------------- 3) handle_http dispatch
if "ci_patch49 dispatch" not in text:
    anchor = (
        '    let body = if let Some(r) = k_batch::dispatch(&path, &full_uri) { r } '
        'else if path == "/debug/global_metadata_probe" {'
    )
    must(text.count(anchor) == 1, "handle_http k_batch anchor count != 1")
    repl = (
        "    // ci_patch49 dispatch: 响应注入 + URL 重定向的自有路由（静态状态，开机阶段也可用）\n"
        "    let body = if let Some(r) = resp_inject::dispatch(&path, &full_uri, req) {\n"
        "        r\n"
        "    } else if let Some(r) = url_redirect::dispatch(&path, &full_uri, req) {\n"
        "        r\n"
        "    } else if let Some(r) = k_batch::dispatch(&path, &full_uri) {\n"
        "        r\n"
        '    } else if path == "/debug/global_metadata_probe" {'
    )
    text = text.replace(anchor, repl, 1)
    changed.append("dispatch")

# ---------------------------------------------------------------- 4) decompress hook
if "ci_patch49 resp_inject" not in text:
    anchor = (
        "        decompressed\n"
        "    }\n"
        "}\n"
        "\n"
        "// ★ v3.23.3: Hook handler for WWWRequest.Post"
    )
    must(text.count(anchor) == 1, "decompress tail anchor count != 1")
    repl = (
        "        // ci_patch49 resp_inject: 解压后的响应体是回到 C# 的唯一出口；按 URL 顶掉 body\n"
        "        let mut out = decompressed;\n"
        "        let inject = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {\n"
        "            let url = PENDING_URL\n"
        "                .lock()\n"
        "                .map(|g| g.clone())\n"
        "                .unwrap_or_default();\n"
        "            resp_inject::maybe_override(&url)\n"
        "        }));\n"
        "        if let Ok(Some(body)) = inject {\n"
        "            out = resp_inject::apply(decompressed, &body);\n"
        "        }\n"
        "        out\n"
        "    }\n"
        "}\n"
        "\n"
        "// ★ v3.23.3: Hook handler for WWWRequest.Post"
    )
    text = text.replace(anchor, repl, 1)
    changed.append("decompress_inject")

# ---------------------------------------------------------------- 5) post hook
if "ci_patch49 url_redirect" not in text:
    anchor = (
        "        let req_headers = read_string_dict(headers);\n"
        "\n"
        "        if SNIFF_ENABLED.load(Ordering::Relaxed) {"
    )
    must(text.count(anchor) == 1, "post header anchor count != 1")
    repl = (
        "        // ci_patch49 url_redirect: 无条件登记当前 URL（resp_inject 用），命中配置则改写请求 URL\n"
        "        *PENDING_URL.lock().unwrap() = game_url.clone().unwrap_or_default();\n"
        "        let redirect_ptr: *const c_void = game_url\n"
        "            .as_ref()\n"
        "            .and_then(|u| {\n"
        "                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {\n"
        "                    url_redirect::maybe_rewrite(u)\n"
        "                }))\n"
        "                .ok()\n"
        "                .flatten()\n"
        "            })\n"
        "            .and_then(|nu| {\n"
        "                let p = zh_string_keepalive(&nu);\n"
        "                if p.is_null() {\n"
        "                    None\n"
        "                } else {\n"
        "                    Some(p as *const c_void)\n"
        "                }\n"
        "            })\n"
        "            .unwrap_or(std::ptr::null());\n"
        "\n"
        "        let req_headers = read_string_dict(headers);\n"
        "\n"
        "        if SNIFF_ENABLED.load(Ordering::Relaxed) {"
    )
    text = text.replace(anchor, repl, 1)

    anchor2 = (
        "        let _ = this;\n"
        "        original(this, url, post_data, headers)\n"
    )
    must(text.count(anchor2) == 1, "post tail anchor count != 1")
    repl2 = (
        "        let _ = this;\n"
        "        if redirect_ptr.is_null() {\n"
        "            original(this, url, post_data, headers)\n"
        "        } else {\n"
        "            original(this, redirect_ptr, post_data, headers)\n"
        "        }\n"
    )
    text = text.replace(anchor2, repl2, 1)
    changed.append("post_redirect")

# ---------------------------------------------------------------- 6) init
if "ci_patch49 init" not in text:
    anchor = "    start_http_server();\n"
    must(text.count(anchor) == 1, "start_http_server anchor count != 1")
    repl = (
        "    start_http_server();\n"
        "    // ci_patch49 init: 启动即装（/tool/start 早于任何人工操作）\n"
        "    let _ = resp_inject::reload();\n"
        "    let _ = url_redirect::reload();\n"
    )
    text = text.replace(anchor, repl, 1)
    changed.append("init")

# ---------------------------------------------------------------- 自检
for k in [
    "mod resp_inject;",
    "mod url_redirect;",
    "resp_inject::dispatch(&path, &full_uri, req)",
    "url_redirect::dispatch(&path, &full_uri, req)",
    "resp_inject::maybe_override(&url)",
    "resp_inject::apply(decompressed, &body)",
    "url_redirect::maybe_rewrite(u)",
    "zh_string_keepalive(&nu)",
    "resp_inject::reload();",
    "url_redirect::reload();",
    "/api/redirect/config",
    "/api/inject/seed",
]:
    must(k in text, "self-check missing: " + k)

SRC.write_text(text, encoding="utf-8", errors="surrogateescape")
print("ci_patch49: %s  lib.rs %d -> %d chars" % (
    ", ".join(changed) if changed else "已应用，跳过",
    orig_len,
    len(text),
))