#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch30 —— 事件选项 hook：原函数必调（第 5 步）

旧实现把「记录玩家选择」和「调用原方法」放在同一个 catch_unwind 闭包里：

    extern "C" fn event_choice_hook_handler(..) {
        let _ = catch_unwind(|| unsafe {
            { 加锁、写全局、记录 pending }
            ura_log(..);
            let trampoline = interceptor_get_trampoline(..);
            let original: FnChoice = transmute(trampoline);
            original(this, choice_index, param2);   // ← 在闭包最后
        });
    }

只要观测那几步 panic（EVENT_STATE_MUTEX 中毒、EVENT_CHOICES 越界、ura_log 里字符串拼接），
catch_unwind 吞掉 panic 的同时也把原方法调用一起跳过了 —— 宿主的事件选项状态机
停在那一屏，表现为"游戏卡住不动"。

本步把顺序改成：先调原方法，再观测。观测 panic 只丢观测，业务不受影响。
导出符号、参数、日志文案都没动。
"""

import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"

OLD = r'''extern "C" fn event_choice_hook_handler(
    this: *mut c_void,
    choice_index: i32,
    _param2: *mut c_void,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let choices_count = {
            let _lock = EVENT_STATE_MUTEX.lock();
            EVENT_SELECTED_IDX = choice_index;
            let choice = if choice_index >= 0 {
                EVENT_CHOICES.get(choice_index as usize).cloned()
            } else {
                None
            };
            if let Ok(mut pending) = EVENT_PENDING_RESULT.lock() {
                *pending = Some(PendingEventSelection {
                    captured_at: sniff_timestamp(),
                    generation: EVENT_GENERATION,
                    story_id: EVENT_STORY_ID,
                    chara_id: EVENT_CHARA_ID,
                    selected_idx_raw: choice_index,
                    choice,
                });
            }
            EVENT_CHOICES.len()
        };

        ura_log(
            3,
            &format!(
                "Event choice: index={} choices_count={}",
                choice_index, choices_count
            ),
        );

        let trampoline = interceptor_get_trampoline(event_choice_hook_handler as usize);
        if trampoline == 0 {
            ura_log(1, "event_choice_hook: trampoline not found");
            return;
        }
        type FnChoice = unsafe extern "C" fn(*mut c_void, i32, *mut c_void);
        let original: FnChoice = std::mem::transmute(trampoline);
        original(this, choice_index, _param2);
    }));
}'''

NEW = r'''extern "C" fn event_choice_hook_handler(
    this: *mut c_void,
    choice_index: i32,
    _param2: *mut c_void,
) {
    // ★ ci_patch30: 原函数先执行。旧实现把「记录选择」和「调用原方法」塞进同一个
    //   catch_unwind 闭包：观测代码一旦 panic（锁中毒、越界），原方法就再也不会被调用，
    //   宿主的选项状态机就卡死在那一屏。
    unsafe {
        let trampoline = interceptor_get_trampoline(event_choice_hook_handler as usize);
        if trampoline == 0 {
            ura_log(1, "event_choice_hook: trampoline not found");
        } else {
            type FnChoice = unsafe extern "C" fn(*mut c_void, i32, *mut c_void);
            let original: FnChoice = std::mem::transmute(trampoline);
            original(this, choice_index, _param2);
        }
    }

    // ★ ci_patch30: 观测后置——panic 只丢观测，不影响宿主
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let choices_count = {
            let _lock = EVENT_STATE_MUTEX.lock();
            EVENT_SELECTED_IDX = choice_index;
            let choice = if choice_index >= 0 {
                EVENT_CHOICES.get(choice_index as usize).cloned()
            } else {
                None
            };
            if let Ok(mut pending) = EVENT_PENDING_RESULT.lock() {
                *pending = Some(PendingEventSelection {
                    captured_at: sniff_timestamp(),
                    generation: EVENT_GENERATION,
                    story_id: EVENT_STORY_ID,
                    chara_id: EVENT_CHARA_ID,
                    selected_idx_raw: choice_index,
                    choice,
                });
            }
            EVENT_CHOICES.len()
        };

        ura_log(
            3,
            &format!(
                "Event choice: index={} choices_count={}",
                choice_index, choices_count
            ),
        );
    }));
}'''


def fail(msg):
    print("::error::ci_patch30: " + msg)
    return 1


def main():
    if not LIB.exists():
        return fail("找不到 src/lib.rs")
    s = LIB.read_text(encoding="utf-8")
    before = len(s)

    if "ci_patch30" in s:
        print("ci_patch30: 已应用，跳过")
        return 0

    n = s.count(OLD)
    if n != 1:
        return fail("event_choice_hook_handler 锚点命中 %d 次（应为 1）" % n)
    s = s.replace(OLD, NEW, 1)

    # 校验顺序：原方法调用必须出现在 catch_unwind 之前
    body_start = s.find("fn event_choice_hook_handler(")
    body_end = s.find("\n}\n", body_start)
    body = s[body_start:body_end]
    i_call = body.find("original(this, choice_index, _param2);")
    i_guard = body.find("std::panic::catch_unwind")
    if i_call < 0 or i_guard < 0 or i_call > i_guard:
        return fail("顺序不正确：原方法应在 catch_unwind 之前")
    if body.count("original(this, choice_index, _param2);") != 1:
        return fail("原方法调用次数不为 1")

    LIB.write_text(s, encoding="utf-8")
    print("ci_patch30: OK  lib.rs %d -> %d 字符（事件 hook 改为原函数优先）" % (before, len(s)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
