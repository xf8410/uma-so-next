#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch28 —— 拦截器安装加预算与页权限自检（第 3 步）

故障 #9 的形态：开机一次装 14 个 hook，把 interceptor 的 4KB trampoline 页填满，
最后一个 hook 跨页 mprotect(0x2000)，把紧邻的宿主运行时引用表页从 rw- 改成 r--，
任意 Java 线程写入即 SEGV_ACCERR 闪退。当时的处置是"删掉 8 个 hook"——治了症，
没治病：再加回来就复发。

本步在安装器里加两道闸，不改任何调用点：
  1. 预算：已装数量达到 HOOK_BUDGET(24) 就拒绝安装并计数（历史峰值 14，留余量但封顶）
  2. 页权限自检：安装前后各读一次 /proc/self/maps，比对目标页与两侧各一页的权限位；
     不一致就记一条 error 日志（不阻断，避免 hook 框架本身保持 rwx 时误杀功能）

只用日志与计数，不改端点、不改导出符号。
"""

import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"

OLD_FN = """unsafe fn install_hook_safe(
    name: &str,
    method_addr: usize,
    handler_addr: usize,
    orig_prologue: &mut [u8; 16],
) -> bool {
    if method_addr == 0 {
        return false;
    }
    // \u2605 \u79fb\u9664 write_hook_bytes \u515c\u5e95\uff1a\u624b\u5199\u8df3\u8f6c\u6ca1\u6709 trampoline \u7ba1\u7406\uff0c
    //   \u4e00\u65e6 interceptor \u5931\u8d25\u5c31\u6539\u5199\u65b9\u6cd5\u5934 = \u5fc5\u5d29\u3002\u5931\u8d25\u5373\u4e0d\u88c5\u3002
    let _ = orig_prologue; // \u4fdd\u7559\u53c2\u6570\u7b7e\u540d\uff0c\u517c\u5bb9\u65e2\u6709\u8c03\u7528\u70b9
    if interceptor_hook(method_addr, handler_addr) {
        ura_log(
            3,
            &format!("{}: hooked at 0x{:x} (interceptor)", name, method_addr),
        );
        true
    } else {
        ura_log(
            1,
            &format!("{}: interceptor FAILED at 0x{:x} (no fallback)", name, method_addr),
        );
        false
    }
}"""

STATICS = '''
// ===== ci_patch28: 安装预算 + 页权限自检 =====
static HOOK_INSTALLED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HOOK_REJECTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HOOK_PAGE_VIOLATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// 上限：历史事故是 14 个把 trampoline 页撑满，这里封顶 24 并留 alert
const HOOK_BUDGET: usize = 24;

unsafe fn install_hook_safe(
    name: &str,
    method_addr: usize,
    handler_addr: usize,
    orig_prologue: &mut [u8; 16],
) -> bool {
    if method_addr == 0 {
        return false;
    }
    let _ = orig_prologue; // 保留参数签名，兼容既有调用点

    // \u2605 ci_patch28-1: 预算闸
    let n = HOOK_INSTALLED.load(std::sync::atomic::Ordering::Relaxed);
    if n >= HOOK_BUDGET {
        HOOK_REJECTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ura_log(
            1,
            &format!("{}: REJECTED (hook budget {} reached)", name, HOOK_BUDGET),
        );
        return false;
    }

    // \u2605 ci_patch28-2: 安装前后页权限快照（只比目标页与两侧各一页）
    let before = hook_registry::page_perms(method_addr, 16);
    let hooked = interceptor_hook(method_addr, handler_addr);

    if hooked {
        let after = hook_registry::page_perms(method_addr, 16);
        if !hook_registry::neighbor_pages_unchanged(&before, &after) {
            HOOK_PAGE_VIOLATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ura_log(
                1,
                &format!(
                    "{}: PAGE PERM CHANGED at 0x{:x} before={:?} after={:?}",
                    name, method_addr, before, after
                ),
            );
        }
        HOOK_INSTALLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ura_log(
            3,
            &format!(
                "{}: hooked at 0x{:x} (interceptor, total={})",
                name,
                method_addr,
                n + 1
            ),
        );
        true
    } else {
        ura_log(
            1,
            &format!("{}: interceptor FAILED at 0x{:x} (no fallback)", name, method_addr),
        );
        false
    }
}
'''


def fail(msg):
    print("::error::ci_patch28: " + msg)
    return 1


def main():
    if not LIB.exists():
        return fail("找不到 src/lib.rs")
    s = LIB.read_text(encoding="utf-8")
    before = len(s)

    if "ci_patch28-1" in s:
        print("ci_patch28: 已应用，跳过")
        return 0

    if s.count(OLD_FN) != 1:
        return fail("install_hook_safe 旧实现命中 %d 次（应为 1）" % s.count(OLD_FN))
    s = s.replace(OLD_FN, STATICS.lstrip("\n"), 1)

    for need in ("HOOK_BUDGET", "hook_registry::page_perms", "HOOK_PAGE_VIOLATIONS", "ci_patch28-1"):
        if need not in s:
            return fail("缺少: " + need)
    if "interceptor FAILED at 0x{:x} (no fallback)" not in s:
        return fail("失败分支日志被破坏")

    LIB.write_text(s, encoding="utf-8")
    print("ci_patch28: OK  lib.rs %d -> %d 字符（安装预算 24 + 页权限自检）" % (before, len(s)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
