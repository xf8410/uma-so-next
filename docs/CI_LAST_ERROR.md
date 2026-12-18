# CI 最近一次失败日志

- run: 50252061571
- sha: 2f036a34949b1852b55bf39d5540460650234fa3

## 大小
```
so_size=
```
## cargo error
```
```
## cargo 尾部
```
      |          +++

warning: direct cast of function item into an integer
  --> src/watch_fault.rs:56:39
   |
56 |             sa.sa_sigaction = handler as usize;
   |                                       ^^^^^^^^
   |
help: first cast to a pointer `as *const ()`
   |
56 |             sa.sa_sigaction = handler as *const () as usize;
   |                                       ++++++++++++

warning: `sys_siglongjmp` redeclares `siglongjmp` with a different signature
    --> src/lib.rs:1582:5
     |
1582 |     #[link_name = "siglongjmp"]
     |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^ this signature doesn't match the previous declaration
     |
    ::: src/signal_guard.rs:27:5
     |
  27 |     #[link_name = "siglongjmp"]
     |     --------------------------- `siglongjmp` previously declared here
     |
     = note: expected `unsafe extern "C" fn(*mut u8, i32) -> !`
                found `unsafe extern "C" fn(*const u8, i32) -> !`
     = note: `#[warn(clashing_extern_declarations)]` on by default

warning: `hachimi_ura` (lib) generated 215 warnings (run `cargo fix --lib -p hachimi_ura` to apply 100 suggestions)
    Finished `release` profile [optimized] target(s) in 1m 46s
```
## patch 尾部
```
ci_patch23: all anchors ok
patched src/matsuri_bridge.rs: 36289 -> 37698 bytes
  need_init blocks: 1
  init-ok blocks: 1
patched src/lib.rs: 1259484 -> 1260075 bytes
  bridge pub fn config_digest: 1
  bridge MATSURI_CFG_OVERRIDE: 3
  bridge distilled_overlay: 2
  lib MT_CFG_DIGEST: 3
  lib cfg_changed: 2
ci_patch24: all anchors ok
ci_patch25: embedded-only AI; file-based manual weights disabled
ci_patch27: OK  lib.rs 1258302 -> 1258282 字符（PENDING_REQ_BODY -> 有界 FIFO）
ci_patch28: OK  lib.rs 1258282 -> 1259717 字符（安装预算 24 + 页权限自检）
ci_patch29: OK  lib.rs 1259717 -> 1262260 字符（4 worker + 队列 32 + 503 背压）
ci_patch30: OK  lib.rs 1262260 -> 1262469 字符（事件 hook 改为原函数优先）
ci_patch31: OK  lib.rs 1262469 -> 1262687 字符（makemd5 / failure_rate 原函数优先）
ci_patch32: OK  lib.rs 1262687 -> 1262877 字符（compress/exec_training 原函数优先）
ci_patch33: OK  lib.rs 1262877 -> 1262786 字符（training hook 原函数优先）
ci_patch34: OK
ci_patch35: OK  lib.rs 1263707 -> 1264618 字符（/health 加 refactor 观测块）
ci_patch36: OK  lib.rs 1264618 -> 1265036 字符，auth_capture.rs 14441 -> 14479 字符
ci_turn_journal: 应用完成
ci_patch41: ['mod k_batch(+5)', 'dispatch branch']
ci_patch42: handle_http 解析 full_uri 后 dispatch
```
## verify 尾部
```
```
