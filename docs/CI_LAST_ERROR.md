# CI 最近一次失败日志

- run: 50249838967
- sha: da880eca98d87ae7e5a2eebe75cff07d989889b1

## 大小
```
```
## cargo error
```
160:error[E0599]: no variant, associated function, or constant named `ChooseFusion` found for enum `Action` in the current scope
161-   --> src/matsuri_bridge.rs:341:43
162-    |
163-341 |         Action::AssignAdvice(_) | Action::ChooseFusion(_) => TAG_ADVICE,
164-    |                                           ^^^^^^^^^^^^ variant, associated function, or constant not found in `Action`
165-
166-warning: value assigned to `visibility` is never read
167-   --> src/k_batch.rs:770:13
168-    |
169-770 |             visibility = "post_choice_pre_ui";
170-    |             ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ this value is reassigned later and never used
--
394:error: could not compile `hachimi_ura` (lib) due to 1 previous error; 31 warnings emitted
```
## cargo 尾部
```

warning: value assigned to `all_events_count` is never read
     --> src/lib.rs:28387:37
      |
28387 |       let mut all_events_count: i32 = 0;
      |                                       ^ this value is reassigned later and never used
...
28426 | /             all_events_count = conn
28427 | |                 .query_row("SELECT COUNT(*) FROM single_mode_story_data", [], |r| {
28428 | |                     r.get(0)
28429 | |                 })
28430 | |                 .unwrap_or(0);
      | |_____________________________- `all_events_count` is overwritten here before the previous value is read

warning: unused variable: `ds_class`
     --> src/lib.rs:28916:9
      |
28916 |     let ds_class = get_class_from_object(ds_obj);
      |         ^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_ds_class`

warning: unused variable: `is_literal`
     --> src/lib.rs:29940:13
      |
29940 |         let is_literal = match field_get_flags {
      |             ^^^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_is_literal`

For more information about this error, try `rustc --explain E0599`.
warning: `hachimi_ura` (lib) generated 31 warnings
warning: hachimi_ura@3.32.0: SO embedded AI: umaai-matsuri=2ea4fecea772ca3f439fab07231ca7130baad5c3 umaai-next=2f34bbf46f89731404d7a78b5be5b154608b1ac3
error: could not compile `hachimi_ura` (lib) due to 1 previous error; 31 warnings emitted
```
## patch 尾部
```
  mt_fix_person_dist(frame): 2
ci_patch23: all anchors ok
patched src/matsuri_bridge.rs: 36199 -> 37608 bytes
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
```
## verify 尾部
```
```
