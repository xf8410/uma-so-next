#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch36：观测记录改存原始字节，在读取端按需生成 hex。"""

import sys
from pathlib import Path

SRC = Path(__file__).resolve().parent / "src"
LIB = SRC / "lib.rs"
AUTH = SRC / "auth_capture.rs"

A_STRUCT = "struct UnityRequestObservation {"
N_STRUCT = A_STRUCT

A_FIELD = "    body_size: usize,\n    body_hex: String,"
N_FIELD = "    body_size: usize,\n    /// \u539f\u59cb\u5b57\u8282\uff1ahex \u6539\u5230\u7aef\u70b9\u8bf7\u6c42\u65f6\u624d\u751f\u6210\uff0c\u5199\u5165\u7aef\u4e0d\u518d\u9010\u5b57\u8282\u5206\u914d\n    body: std::sync::Arc<[u8]>,"

A_WRITE = """    let (body_size, body_hex, content_type) = if upload.is_null() {\n        (0, String::new(), String::new())\n    } else {\n        let upload_class = get_class_from_object(upload);\n        let data = if upload_class.is_null() {\n            ptr::null_mut()\n        } else {\n            call_getter_on_instance(upload_class, upload, "get_data")\n        };\n        let body_bytes = read_il2cpp_byte_array(data);\n        let body_hex = body_bytes.iter().map(|b| format!("{:02x}", b)).collect::<String>();\n        (\n            body_bytes.len(),\n            body_hex,\n            unity_get_string(upload, "get_contentType"),\n        )\n    };"""

N_WRITE = """    // \u2605 ci_patch36: \u5199\u5165\u7aef\u53ea\u5b58\u539f\u59cb\u5b57\u8282\uff0c\u4e0d\u518d\u9010\u5b57\u8282 format!\n    let (body_size, body, content_type) = if upload.is_null() {\n        (0usize, std::sync::Arc::from(&[][..]), String::new())\n    } else {\n        let upload_class = get_class_from_object(upload);\n        let data = if upload_class.is_null() {\n            ptr::null_mut()\n        } else {\n            call_getter_on_instance(upload_class, upload, "get_data")\n        };\n        let body_bytes = read_il2cpp_byte_array(data);\n        let n = body_bytes.len();\n        (\n            n,\n            std::sync::Arc::from(body_bytes.into_boxed_slice()),\n            unity_get_string(upload, "get_contentType"),\n        )\n    };"""

A_ITEM = "        body_size,\n        body_hex,\n        content_type,"
N_ITEM = "        body_size,\n        body,\n        content_type,"

A_READ = """        let entries = UNITY_OBSERVATIONS.lock().map(|g| {\n        g.iter().filter(|x| x.id > after_id).map(|x| format!(\n            r#"{{"id":{},"timestamp_ms":{},"method":"{}","path":"{}","body_size":{},"body_hex":"{}","content_type":"{}"}}"#,\n            x.id, x.timestamp_ms, json_escape(&x.method), json_escape(&x.path),\n            x.body_size, x.body_hex, json_escape(&x.content_type)\n        )).collect::<Vec<_>>()\n    }).unwrap_or_default();"""

N_READ = """        // \u2605 ci_patch36: \u9501\u5185\u53ea clone Arc\uff0c\u5e8f\u5217\u5316\u4e0e hex \u7f16\u7801\u653e\u5230\u9501\u5916\n        let snapshot: Vec<UnityRequestObservation> = UNITY_OBSERVATIONS\n            .lock()\n            .map(|g| g.iter().filter(|x| x.id > after_id).cloned().collect())\n            .unwrap_or_default();\n        let entries = snapshot\n            .iter()\n            .map(|x| format!(\n                r#"{{"id":{},"timestamp_ms":{},"method":"{}","path":"{}","body_size":{},"body_hex":"{}","content_type":"{}"}}"#,\n                x.id,\n                x.timestamp_ms,\n                json_escape(&x.method),\n                json_escape(&x.path),\n                x.body_size,\n                ffi_guard::body_to_hex(&x.body[..], x.body.len()),\n                json_escape(&x.content_type)\n            ))\n            .collect::<Vec<_>>();"""

A_AUTH = "seen[i] = Some((o.id, o.body_size, o.body_hex.clone()));"
N_AUTH = "seen[i] = Some((o.id, o.body_size, crate::ffi_guard::body_to_hex(&o.body[..], o.body.len())));"


def fail(msg):
    print("::error::ci_patch36: " + msg)
    return 1


def patch_once(text, name, old, new):
    old_count = text.count(old)
    new_count = text.count(new)
    if (old_count, new_count) == (0, 1):
        return text
    if (old_count, new_count) == (1, 0):
        return text.replace(old, new, 1)
    raise ValueError("%s 锚点异常：旧块 %d 处，新块 %d 处（合计应为一处）"
                     % (name, old_count, new_count))


def patch_lib(text):
    if text.count(N_STRUCT) != 1:
        raise ValueError("UnityRequestObservation 结构体声明应命中一次")

    # 兼容旧版补丁已执行的工作树，只修复目标结构体紧邻的重复 derive。
    derive = "#[derive(Clone)]\n"
    text = text.replace(derive + derive + N_STRUCT, derive + N_STRUCT, 1)
    if derive + N_STRUCT not in text or derive + derive + N_STRUCT in text:
        raise ValueError("UnityRequestObservation 的 #[derive(Clone)] 状态异常")

    start = text.index(N_STRUCT) + len(N_STRUCT)
    end = text.find("\n}", start)
    if end == -1:
        raise ValueError("找不到 UnityRequestObservation 结构体结尾")
    fields = patch_once(text[start:end], "field", A_FIELD, N_FIELD)
    if "body_hex: String" in fields or N_FIELD not in fields:
        raise ValueError("UnityRequestObservation 原始字节字段校验失败")
    text = text[:start] + fields + text[end:]

    for name, old, new in (("write", A_WRITE, N_WRITE),
                           ("item", A_ITEM, N_ITEM),
                           ("read", A_READ, N_READ)):
        text = patch_once(text, name, old, new)
    return text


def main():
    try:
        for path in (LIB, AUTH):
            if not path.is_file():
                return fail("找不到 src/" + path.name)

        lib_before = LIB.read_text(encoding="utf-8")
        auth_before = AUTH.read_text(encoding="utf-8")
        lib_after = patch_lib(lib_before)
        auth_after = patch_once(auth_before, "auth_capture.rs handshake", A_AUTH, N_AUTH)

        if lib_after == lib_before and auth_after == auth_before:
            print("ci_patch36: 已应用，跳过")
            return 0

        if lib_after != lib_before:
            LIB.write_text(lib_after, encoding="utf-8")
        if auth_after != auth_before:
            AUTH.write_text(auth_after, encoding="utf-8")
    except (OSError, ValueError) as exc:
        return fail(str(exc))

    print("ci_patch36: OK  lib.rs %d -> %d 字符，auth_capture.rs %d -> %d 字符"
          % (len(lib_before), len(lib_after), len(auth_before), len(auth_after)))
    return 0


if __name__ == "__main__":
    sys.exit(main())