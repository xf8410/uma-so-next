#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch33 —— 训练回调：原函数优先、返回值透传（第 8 步）

training_hook_handler 旧实现：
  1) 先 ACTION_STATE.lock() 写状态；
  2) 再取 trampoline 调原函数；
  3) 整段包在 catch_unwind 里，panic 时 unwrap_or_else 返回 null。

锁中毒或状态写入 panic 时，原函数根本没被调用，而返回值是 null ——
宿主的训练结果对象丢失，表现为训练回合"点了没反应"。
"""

import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"

OLD = r'''extern "C" fn training_hook_handler(
    this: *mut c_void,
    turn_info: *mut c_void,
    sub_id: i32,
    result_type: i32,
) -> *mut c_void {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        unsafe {
            if let Ok(mut state) = ACTION_STATE.lock() {
                state.training_result = result_type;
                state.training_sub_id = sub_id;
                state.command_id = sub_id;
                state.sequence += 1;
            }

            // Use trampoline — no unhook/rehook needed
            let trampoline = interceptor_get_trampoline(training_hook_handler as usize);
            if trampoline == 0 {
                ura_log(1, "training_hook: trampoline not found");
                return std::ptr::null_mut();
            }
            type FnType = unsafe extern "C" fn(*mut c_void, *mut c_void, i32, i32) -> *mut c_void;
            let original: FnType = std::mem::transmute(trampoline);
            original(this, turn_info, sub_id, result_type)
        }
    }))
    .unwrap_or_else(|e| {
        unsafe {
            ura_log(1, &format!("training_hook: panic caught: {:?}", e));
        }
        std::ptr::null_mut()
    })
}'''

NEW = r'''extern "C" fn training_hook_handler(
    this: *mut c_void,
    turn_info: *mut c_void,
    sub_id: i32,
    result_type: i32,
) -> *mut c_void {
    unsafe {
        let trampoline = interceptor_get_trampoline(training_hook_handler as usize);
        if trampoline == 0 {
            ura_log(1, "training_hook: trampoline not found");
            return std::ptr::null_mut();
        }
        type FnType = unsafe extern "C" fn(*mut c_void, *mut c_void, i32, i32) -> *mut c_void;
        let original: FnType = std::mem::transmute(trampoline);

        // ★ ci_patch33: 状态记录放观测区，原函数走业务区。
        //   旧写法先拿 ACTION_STATE 锁再调原函数，整段包在 catch_unwind 里：
        //   锁中毒或状态写入 panic 就直接返回 null，训练结果丢失。
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut state) = ACTION_STATE.lock() {
                state.training_result = result_type;
                state.training_sub_id = sub_id;
                state.command_id = sub_id;
                state.sequence += 1;
            }
        }));

        original(this, turn_info, sub_id, result_type)
    }
}'''


def fail(msg):
    print("::error::ci_patch33: " + msg)
    return 1


def main():
    if not LIB.exists():
        return fail("找不到 src/lib.rs")
    s = LIB.read_text(encoding="utf-8")
    before = len(s)

    if "ci_patch33" in s:
        print("ci_patch33: 已应用，跳过")
        return 0

    if s.count(OLD) != 1:
        return fail("training_hook_handler 锚点命中 %d 次" % s.count(OLD))
    s = s.replace(OLD, NEW, 1)

    i = s.find("fn training_hook_handler(")
    j = s.find("original(this, turn_info, sub_id, result_type)", i)
    k = s.find("ACTION_STATE.lock()", i)
    if j < 0 or k < 0 or k > j:
        return fail("顺序不正确：原函数应在状态记录之后执行，且状态记录必须在观测区")

    LIB.write_text(s, encoding="utf-8")
    print("ci_patch33: OK  lib.rs %d -> %d 字符（training hook 原函数优先）" % (before, len(s)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
