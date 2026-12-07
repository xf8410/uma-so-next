# CI 最近一次失败日志

- run: 47934249353
- sha: cc8fb4b3bbc58cae086044f015e16a4e75fed7ae

## 大小
```
```
## cargo error
```
329:error[E0308]: mismatched types
330-   --> src/class_full.rs:151:45
331-    |
332-151 |                 let mname = cstr((a.m_name)(m));
333-    |                                  ---------- ^ types differ in mutability
334-    |                                  |
335-    |                                  arguments to this function are incorrect
336-    |
337-    = note: expected raw pointer `*mut c_void`
338-               found raw pointer `*const c_void`
339-
340:error[E0308]: mismatched types
341-   --> src/class_full.rs:173:33
342-    |
343-173 |                     (a.m_token)(m),
344-    |                     ----------- ^ types differ in mutability
345-    |                     |
346-    |                     arguments to this function are incorrect
347-    |
348-    = note: expected raw pointer `*mut c_void`
349-               found raw pointer `*const c_void`
350-
--
579:error: could not compile `hachimi_ura` (lib) due to 2 previous errors; 31 warnings emitted
```
## cargo 尾部
```

warning: value assigned to `all_events_count` is never read
     --> src/lib.rs:28366:37
      |
28366 |       let mut all_events_count: i32 = 0;
      |                                       ^ this value is reassigned later and never used
...
28405 | /             all_events_count = conn
28406 | |                 .query_row("SELECT COUNT(*) FROM single_mode_story_data", [], |r| {
28407 | |                     r.get(0)
28408 | |                 })
28409 | |                 .unwrap_or(0);
      | |_____________________________- `all_events_count` is overwritten here before the previous value is read

warning: unused variable: `ds_class`
     --> src/lib.rs:28895:9
      |
28895 |     let ds_class = get_class_from_object(ds_obj);
      |         ^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_ds_class`

warning: unused variable: `is_literal`
     --> src/lib.rs:29919:13
      |
29919 |         let is_literal = match field_get_flags {
      |             ^^^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_is_literal`

For more information about this error, try `rustc --explain E0308`.
warning: `hachimi_ura` (lib) generated 31 warnings
warning: hachimi_ura@3.32.0: SO embedded AI: umaai-matsuri=2ea4fecea772ca3f439fab07231ca7130baad5c3 umaai-next=2f34bbf46f89731404d7a78b5be5b154608b1ac3
error: could not compile `hachimi_ura` (lib) due to 2 previous errors; 31 warnings emitted
```
## patch 尾部
```
  mt_fix_person_dist(frame): 2
ci_patch23: all anchors ok
patched src/matsuri_bridge.rs: 35851 -> 37260 bytes
  need_init blocks: 1
  init-ok blocks: 1
patched src/lib.rs: 1258686 -> 1259277 bytes
  bridge pub fn config_digest: 1
  bridge MATSURI_CFG_OVERRIDE: 3
  bridge distilled_overlay: 2
  lib MT_CFG_DIGEST: 3
  lib cfg_changed: 2
ci_patch24: all anchors ok
ci_patch25: embedded-only AI; file-based manual weights disabled
ci_patch27: OK  lib.rs 1257504 -> 1257484 字符（PENDING_REQ_BODY -> 有界 FIFO）
ci_patch28: OK  lib.rs 1257484 -> 1258919 字符（安装预算 24 + 页权限自检）
ci_patch29: OK  lib.rs 1258919 -> 1261462 字符（4 worker + 队列 32 + 503 背压）
ci_patch30: OK  lib.rs 1261462 -> 1261671 字符（事件 hook 改为原函数优先）
ci_patch31: OK  lib.rs 1261671 -> 1261889 字符（makemd5 / failure_rate 原函数优先）
ci_patch32: OK  lib.rs 1261889 -> 1262079 字符（compress/exec_training 原函数优先）
ci_patch33: OK  lib.rs 1262079 -> 1261988 字符（training hook 原函数优先）
ci_patch34: OK
ci_patch35: OK  lib.rs 1262909 -> 1263820 字符（/health 加 refactor 观测块）
ci_patch36: OK  lib.rs 1263820 -> 1264238 字符，auth_capture.rs 14441 -> 14479 字符
ci_turn_journal: 应用完成
ci_patch41: ['mod k_batch(+5)', 'dispatch branch']
```
## verify 尾部
```
```
