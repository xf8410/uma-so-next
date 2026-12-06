#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch32 —— 压缩 / 训练执行两个 hook：观测失败不挡业务（第 7 步）

compress_request_hook_handler：
  旧顺序是 read_il2cpp_byte_array(data) → original(data) → 记队列，全在同一
  catch_unwind 里。读取一旦 panic 就直接返回 null，宿主这一发请求作废。
  → 改成：原函数先执行，观测读与入队各自隔离。

exec_training_hook：
  纯转发型 hook 却把 original 调用包在 catch_unwind 里，守卫内 panic（例如
  interceptor_get_trampoline 的日志格式化）会让原方法不执行，训练流程断掉。
  → 直接转发，不再套守卫。

本补丁对 ci_patch27 之后的文本同样有效（双锚点）。
"""

import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"

OLD_COMPRESS_ORIG = r'''extern "C" fn compress_request_hook_handler(data: *mut c_void) -> *mut c_void {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let body = read_il2cpp_byte_array(data);
        let trampoline = interceptor_get_trampoline(compress_request_hook_handler as usize);
        if trampoline == 0 {
            return std::ptr::null_mut();
        }
        type FnType = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let original: FnType = std::mem::transmute(trampoline);
        let compressed = original(data);
        if !body.is_empty() && POST_ADDR != 0 {
            *PENDING_REQ_BODY.lock().unwrap() = Some(body);
            PENDING_COMPRESSED.store(compressed as u64, Ordering::Relaxed);
        }
        compressed
    }));
    result.unwrap_or_else(|e| {
        unsafe {
            ura_log(1, &format!("compress_hook panic: {:?}", e));
        }
        std::ptr::null_mut()
    })
}'''

OLD_COMPRESS_AFTER27 = r'''extern "C" fn compress_request_hook_handler(data: *mut c_void) -> *mut c_void {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let body = read_il2cpp_byte_array(data);
        let trampoline = interceptor_get_trampoline(compress_request_hook_handler as usize);
        if trampoline == 0 {
            return std::ptr::null_mut();
        }
        type FnType = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let original: FnType = std::mem::transmute(trampoline);
        let compressed = original(data);
        if !body.is_empty() && POST_ADDR != 0 {
            PENDING_REQ_BODY.push(body);
            PENDING_COMPRESSED.store(compressed as u64, Ordering::Relaxed);
        }
        compressed
    }));
    result.unwrap_or_else(|e| {
        unsafe {
            ura_log(1, &format!("compress_hook panic: {:?}", e));
        }
        std::ptr::null_mut()
    })
}'''

NEW_COMPRESS = r'''extern "C" fn compress_request_hook_handler(data: *mut c_void) -> *mut c_void {
    unsafe {
        let trampoline = interceptor_get_trampoline(compress_request_hook_handler as usize);
        if trampoline == 0 {
            return std::ptr::null_mut();
        }
        type FnType = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
        let original: FnType = std::mem::transmute(trampoline);

        // ★ ci_patch32: 观测读失败不能挡住压缩。
        //   旧实现先 read_il2cpp_byte_array 再整段包 catch_unwind：读取一旦 panic
        //   就返回 null，宿主这一发请求直接作废（丢观测是小事，丢请求是大事）。
        let body = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            read_il2cpp_byte_array(data)
        }))
        .unwrap_or_default();

        let compressed = original(data);

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !body.is_empty() && POST_ADDR != 0 {
                PENDING_REQ_BODY.push(body);
                PENDING_COMPRESSED.store(compressed as u64, Ordering::Relaxed);
            }
        }));

        compressed
    }
}'''

OLD_EXEC = r'''extern "C" fn exec_training_hook(param1: *mut c_void, param2: *mut c_void) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let trampoline = interceptor_get_trampoline(exec_training_hook as usize);
        if trampoline == 0 {
            ura_log(1, "exec_training_hook: trampoline not found");
            return;
        }
        type FnType = unsafe extern "C" fn(*mut c_void, *mut c_void);
        let original: FnType = std::mem::transmute(trampoline);
        original(param1, param2);
    }));
}'''

NEW_EXEC = r'''extern "C" fn exec_training_hook(param1: *mut c_void, param2: *mut c_void) {
    // ★ ci_patch32: 纯转发型 hook。transmute 不会 panic，不需要 catch_unwind 包住；
    //   旧写法万一在守卫内 panic，原方法就不再执行，训练流程直接断。
    unsafe {
        let trampoline = interceptor_get_trampoline(exec_training_hook as usize);
        if trampoline == 0 {
            ura_log(1, "exec_training_hook: trampoline not found");
            return;
        }
        type FnType = unsafe extern "C" fn(*mut c_void, *mut c_void);
        let original: FnType = std::mem::transmute(trampoline);
        original(param1, param2);
    }
}'''


def fail(msg):
    print("::error::ci_patch32: " + msg)
    return 1


def main():
    if not LIB.exists():
        return fail("找不到 src/lib.rs")
    s = LIB.read_text(encoding="utf-8")
    before = len(s)

    if "ci_patch32" in s:
        print("ci_patch32: 已应用，跳过")
        return 0

    replaced = False
    for cand in (OLD_COMPRESS_AFTER27, OLD_COMPRESS_ORIG):
        if s.count(cand) == 1:
            s = s.replace(cand, NEW_COMPRESS, 1)
            replaced = True
            break
    if not replaced:
        return fail("compress_request_hook_handler 锚点未命中（原版/27 版都试过）")

    if s.count(OLD_EXEC) != 1:
        return fail("exec_training_hook 锚点命中 %d 次" % s.count(OLD_EXEC))
    s = s.replace(OLD_EXEC, NEW_EXEC, 1)

    for need in ("ci_patch32", "let compressed = original(data);", "original(param1, param2);"):
        if need not in s:
            return fail("缺少: " + need)

    # 校验：压缩回调里原函数必须在 PENDING_REQ_BODY 之前
    i = s.find("fn compress_request_hook_handler(")
    j = s.find("let compressed = original(data);", i)
    k = s.find("PENDING_REQ_BODY.push(body);", i)
    if j < 0 or k < 0 or j > k:
        return fail("压缩回调顺序不正确")

    LIB.write_text(s, encoding="utf-8")
    print("ci_patch32: OK  lib.rs %d -> %d 字符（compress/exec_training 原函数优先）" % (before, len(s)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
