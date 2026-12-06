# CI 最近一次失败日志

- run: 47612773999
- sha: 594813efe6b88f69db2dc95f44d9a3a5ec9614af

## 大小
```
```
## cargo error
```
309:error[E0425]: cannot find function `guard_busy_json` in this scope
310-     --> src/lib.rs:24518:30
311-      |
312-24518 |             Err(_) => return guard_busy_json(),
313-      |                              ^^^^^^^^^^^^^^^ not found in this scope
314-
315-warning: unnecessary `unsafe` block
316-   --> src/hook_registry.rs:105:18
317-    |
318-105 |         let ok = unsafe { be.install(target as *mut c_void, repl, &mut orig as *mut _) };
319-    |                  ^^^^^^ unnecessary `unsafe` block
--
527:error: could not compile `hachimi_ura` (lib) due to 1 previous error; 29 warnings emitted
```
## cargo 尾部
```

warning: value assigned to `all_events_count` is never read
     --> src/lib.rs:28081:37
      |
28081 |       let mut all_events_count: i32 = 0;
      |                                       ^ this value is reassigned later and never used
...
28120 | /             all_events_count = conn
28121 | |                 .query_row("SELECT COUNT(*) FROM single_mode_story_data", [], |r| {
28122 | |                     r.get(0)
28123 | |                 })
28124 | |                 .unwrap_or(0);
      | |_____________________________- `all_events_count` is overwritten here before the previous value is read

warning: unused variable: `ds_class`
     --> src/lib.rs:28610:9
      |
28610 |     let ds_class = get_class_from_object(ds_obj);
      |         ^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_ds_class`

warning: unused variable: `is_literal`
     --> src/lib.rs:29634:13
      |
29634 |         let is_literal = match field_get_flags {
      |             ^^^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_is_literal`

For more information about this error, try `rustc --explain E0425`.
warning: `hachimi_ura` (lib) generated 29 warnings
warning: hachimi_ura@3.30.0: SO embedded AI: umaai-matsuri=753b9d6ed5b8be133f4aaf5dbcd704f4e4610ad9 umaai-next=b2a97bcfd9b3a7ea715aa2b9504875f88e1542db
error: could not compile `hachimi_ura` (lib) due to 1 previous error; 29 warnings emitted
```
## patch 尾部
```
  partner_dist #: 1
  mt_fix_person_dist(frame): 2
ci_patch23: all anchors ok
patched src/matsuri_bridge.rs: 35851 -> 37260 bytes
  need_init blocks: 1
  init-ok blocks: 1
patched src/lib.rs: 1245187 -> 1245778 bytes
  bridge pub fn config_digest: 1
  bridge MATSURI_CFG_OVERRIDE: 3
  bridge distilled_overlay: 2
  lib MT_CFG_DIGEST: 3
  lib cfg_changed: 2
ci_patch24: all anchors ok
ci_patch25: embedded-only AI; file-based manual weights disabled
ci_patch27: OK  lib.rs 1244005 -> 1243985 字符（PENDING_REQ_BODY -> 有界 FIFO）
ci_patch28: OK  lib.rs 1243985 -> 1245420 字符（安装预算 24 + 页权限自检）
ci_patch29: OK  lib.rs 1245420 -> 1247963 字符（4 worker + 队列 32 + 503 背压）
ci_patch30: OK  lib.rs 1247963 -> 1248172 字符（事件 hook 改为原函数优先）
ci_patch31: OK  lib.rs 1248172 -> 1248390 字符（makemd5 / failure_rate 原函数优先）
ci_patch32: OK  lib.rs 1248390 -> 1248580 字符（compress/exec_training 原函数优先）
ci_patch33: OK  lib.rs 1248580 -> 1248489 字符（training hook 原函数优先）
ci_patch34: OK
ci_patch35: OK  lib.rs 1249410 -> 1250321 字符（/health 加 refactor 观测块）
ci_patch36: OK  lib.rs 1250321 -> 1250739 字符，auth_capture.rs 14441 -> 14479 字符
ci_turn_journal: 应用完成
```
## verify 尾部
```
```
