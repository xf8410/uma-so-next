# CI 最近一次失败日志

- run: 47933883367
- sha: 2d335c12f32ffbd53db0653f4d7bc12879265c45

## 大小
```
```
## cargo error
```
329:error[E0599]: no method named `get_name` found for struct `class_full::Api` in the current scope
330-   --> src/class_full.rs:115:27
331-    |
332- 25 | struct Api {
333-    | ---------- method `get_name` not found for this struct
334-...
335-115 |         let name = cstr(a.get_name(cls));
336-    |                           ^^^^^^^^ field, not a method
337-    |
338-help: to call the function pointer stored in `get_name`, surround the field access with parentheses
339-    |
--
343:error[E0599]: no method named `get_ns` found for struct `class_full::Api` in the current scope
344-   --> src/class_full.rs:116:25
345-    |
346- 25 | struct Api {
347-    | ---------- method `get_ns` not found for this struct
348-...
349-116 |         let ns = cstr(a.get_ns(cls));
350-    |                         ^^^^^^ field, not a method
351-    |
352-help: to call the function pointer stored in `get_ns`, surround the field access with parentheses
353-    |
--
357:error[E0599]: no method named `get_token` found for struct `class_full::Api` in the current scope
358-   --> src/class_full.rs:117:23
359-    |
360- 25 | struct Api {
361-    | ---------- method `get_token` not found for this struct
362-...
363-117 |         let token = a.get_token(cls);
364-    |                       ^^^^^^^^^ field, not a method
365-    |
366-help: to call the function pointer stored in `get_token`, surround the field access with parentheses
367-    |
--
371:error[E0599]: no method named `get_flags` found for struct `class_full::Api` in the current scope
372-   --> src/class_full.rs:118:23
373-    |
374- 25 | struct Api {
375-    | ---------- method `get_flags` not found for this struct
376-...
377-118 |         let flags = a.get_flags(cls);
378-    |                       ^^^^^^^^^ field, not a method
379-    |
380-help: to call the function pointer stored in `get_flags`, surround the field access with parentheses
381-    |
--
385:error[E0599]: no method named `is_generic` found for struct `class_full::Api` in the current scope
386-   --> src/class_full.rs:119:28
387-    |
388- 25 | struct Api {
389-    | ---------- method `is_generic` not found for this struct
390-...
391-119 |         let is_generic = a.is_generic(cls);
392-    |                            ^^^^^^^^^^ field, not a method
393-    |
394-help: to call the function pointer stored in `is_generic`, surround the field access with parentheses
395-    |
--
399:error[E0599]: no method named `get_parent` found for struct `class_full::Api` in the current scope
400-   --> src/class_full.rs:121:23
401-    |
402- 25 | struct Api {
403-    | ---------- method `get_parent` not found for this struct
404-...
405-121 |             let p = a.get_parent(cls);
406-    |                       ^^^^^^^^^^ field, not a method
407-    |
408-help: to call the function pointer stored in `get_parent`, surround the field access with parentheses
409-    |
--
413:error[E0599]: no method named `get_name` found for struct `class_full::Api` in the current scope
414-   --> src/class_full.rs:122:60
415-    |
416- 25 | struct Api {
417-    | ---------- method `get_name` not found for this struct
418-...
419-122 |             if p.is_null() { String::new() } else { cstr(a.get_name(p)) }
420-    |                                                            ^^^^^^^^ field, not a method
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

For more information about this error, try `rustc --explain E0599`.
warning: `hachimi_ura` (lib) generated 31 warnings
warning: hachimi_ura@3.32.0: SO embedded AI: umaai-matsuri=2ea4fecea772ca3f439fab07231ca7130baad5c3 umaai-next=2f34bbf46f89731404d7a78b5be5b154608b1ac3
error: could not compile `hachimi_ura` (lib) due to 27 previous errors; 31 warnings emitted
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
