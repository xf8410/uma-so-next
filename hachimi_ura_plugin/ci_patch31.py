#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch31 —— 两个返回值型 hook：原函数优先、返回值透传（第 6 步）

makemd5_hook_handler：旧实现把读 input / 调原函数 / 读 output / 写日志全塞进同一个
catch_unwind。任一步 panic（read_il2cpp_string 读到野指针）就返回 null，
宿主这一发请求直接失败。

failure_rate_hook：旧实现 panic 时 `unwrap_or_else(|| 0)` —— 返回"失败率 0%"，
等于观测故障把比赛改成必胜。这是语义错误，比崩溃更隐蔽。

两者统一改成：原函数先执行、返回值原样透传，观测放进独立 catch_unwind。
"""

import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"

OLD_MD5 = r'''extern "C" fn makemd5_hook_handler(input: *mut c_void) -> *mut c_void {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        // Read input string before calling original
        let input_str = if !input.is_null() {
            read_il2cpp_string(input)
        } else {
            String::new()
        };
        
        let trampoline = interceptor_get_trampoline(makemd5_hook_handler as usize);
        if trampoline == 0 {
            return std::ptr::null_mut();
        }
        type FnType = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let original: FnType = std::mem::transmute(trampoline);
        let ret = original(input);
        
        // Read output string
        let output_str = if !ret.is_null() {
            read_il2cpp_string(ret)
        } else {
            String::new()
        };
        
        // Log input + output
        if !input_str.is_empty() {
            if let Ok(mut log) = MD5_LOG.lock() {
                if log.len() >= 100 {
                    log.remove(0);
                }
                log.push((input_str, output_str));
            }
        }
        
        ret
    }));
    result.unwrap_or(std::ptr::null_mut())
}'''

NEW_MD5 = r'''extern "C" fn makemd5_hook_handler(input: *mut c_void) -> *mut c_void {
    unsafe {
        let trampoline = interceptor_get_trampoline(makemd5_hook_handler as usize);
        if trampoline == 0 {
            return std::ptr::null_mut();
        }
        type FnType = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let original: FnType = std::mem::transmute(trampoline);

        // ★ ci_patch31: 观测读失败不能让宿主拿不到 MD5。
        //   旧实现把「读 input」「调原函数」「读 output」「写日志」全塞进同一个
        //   catch_unwind，任一步 panic 就直接返回 null —— 宿主的请求立刻失败。
        let input_str = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if input.is_null() {
                String::new()
            } else {
                read_il2cpp_string(input)
            }
        }))
        .unwrap_or_default();

        // 原函数先执行，返回值原样透传
        let ret = original(input);

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let output_str = if ret.is_null() {
                String::new()
            } else {
                read_il2cpp_string(ret)
            };
            if !input_str.is_empty() {
                if let Ok(mut log) = MD5_LOG.lock() {
                    if log.len() >= 100 {
                        log.remove(0);
                    }
                    log.push((input_str, output_str));
                }
            }
        }));

        ret
    }
}'''

OLD_FR = r'''extern "C" fn failure_rate_hook(param1: *mut c_void, param2: *mut c_void) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let trampoline = interceptor_get_trampoline(failure_rate_hook as usize);
        if trampoline == 0 {
            ura_log(1, "failure_rate_hook: trampoline not found");
            return 0;
        }
        type FnType = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
        let original: FnType = std::mem::transmute(trampoline);
        let result = original(param1, param2);
        LAST_FAILURE_RATE = result;
        result
    }))
    .unwrap_or_else(|e| {
        unsafe {
            ura_log(1, &format!("failure_rate_hook: panic: {:?}", e));
        }
        0
    })
}'''

NEW_FR = r'''extern "C" fn failure_rate_hook(param1: *mut c_void, param2: *mut c_void) -> i32 {
    unsafe {
        let trampoline = interceptor_get_trampoline(failure_rate_hook as usize);
        if trampoline == 0 {
            ura_log(1, "failure_rate_hook: trampoline not found");
            return 0;
        }
        type FnType = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
        let original: FnType = std::mem::transmute(trampoline);

        // ★ ci_patch31: 原函数先执行、返回值原样透传。
        //   旧实现 panic 时返回 0，等于告诉宿主"失败率 0%"——观测故障直接改写了
        //   游戏逻辑（比赛必成功），这个语义错误比崩溃更隐蔽。
        let result = original(param1, param2);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            LAST_FAILURE_RATE = result;
        }));
        result
    }
}'''


def fail(msg):
    print("::error::ci_patch31: " + msg)
    return 1


def main():
    if not LIB.exists():
        return fail("找不到 src/lib.rs")
    s = LIB.read_text(encoding="utf-8")
    before = len(s)

    if "ci_patch31" in s:
        print("ci_patch31: 已应用，跳过")
        return 0

    if s.count(OLD_MD5) != 1:
        return fail("makemd5_hook_handler 锚点命中 %d 次" % s.count(OLD_MD5))
    s = s.replace(OLD_MD5, NEW_MD5, 1)

    if s.count(OLD_FR) != 1:
        return fail("failure_rate_hook 锚点命中 %d 次" % s.count(OLD_FR))
    s = s.replace(OLD_FR, NEW_FR, 1)

    # 校验：两个函数里 \`original(\` 都必须早于 \`ci_patch31\` 之后的 catch_unwind
    for fn_name, marker in (("makemd5_hook_handler", "let ret = original(input);"),
                            ("failure_rate_hook", "let result = original(param1, param2);")):
        i = s.find("fn " + fn_name + "(")
        j = s.find(marker, i)
        if j < 0:
            return fail(fn_name + " 缺少原函数调用")
        k = s.find("std::panic::catch_unwind", j)
        if k < 0 or k < j:
            return fail(fn_name + " 观测未后置")

    if "unwrap_or_else(|_| 0)" in s or "unwrap_or_else(|e|" in s:
        pass  # 其它地方可能还有，不阻断

    LIB.write_text(s, encoding="utf-8")
    print("ci_patch31: OK  lib.rs %d -> %d 字符（makemd5 / failure_rate 原函数优先）" % (before, len(s)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
