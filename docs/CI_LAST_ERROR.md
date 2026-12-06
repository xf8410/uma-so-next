# CI 最近一次失败日志

- run: 47703369124
- sha: 2a5d3d7f78c8f460eebf61d37166985ae75f164a

## 大小
```
```
## cargo error
```
306:error[E0425]: cannot find value `LZ4_LAST_DECLARED` in this scope
307-     --> src/lib.rs:17749:9
308-      |
309-17749 |         LZ4_LAST_DECLARED.store(declared as u64, Ordering::Relaxed);
310-      |         ^^^^^^^^^^^^^^^^^ not found in this scope
311-
312:error[E0425]: cannot find value `LZ4_NON_PREFIX` in this scope
313-     --> src/lib.rs:17766:13
314-      |
315-17766 |             LZ4_NON_PREFIX.fetch_add(1, Ordering::Relaxed);
316-      |             ^^^^^^^^^^^^^^ not found in this scope
317-
318:error[E0425]: cannot find value `LZ4_LAST_DECLARED` in this scope
319-     --> src/lib.rs:17827:13
320-      |
321-17827 |             LZ4_LAST_DECLARED.load(Ordering::Relaxed),
322-      |             ^^^^^^^^^^^^^^^^^ not found in this scope
323-
324:error[E0425]: cannot find value `LZ4_NON_PREFIX` in this scope
325-     --> src/lib.rs:17828:13
326-      |
327-17828 |             LZ4_NON_PREFIX.load(Ordering::Relaxed),
328-      |             ^^^^^^^^^^^^^^ not found in this scope
329-
330-warning: unused doc comment
331-     --> src/lib.rs:12190:5
332-      |
333-12190 |       /// ★ v3.24.14: position → bond_threshold from MasterDB unique_effect
334-      |       ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
--
581:error: could not compile `hachimi_ura` (lib) due to 4 previous errors; 31 warnings emitted
```
## cargo 尾部
```

warning: value assigned to `all_events_count` is never read
     --> src/lib.rs:28560:37
      |
28560 |       let mut all_events_count: i32 = 0;
      |                                       ^ this value is reassigned later and never used
...
28599 | /             all_events_count = conn
28600 | |                 .query_row("SELECT COUNT(*) FROM single_mode_story_data", [], |r| {
28601 | |                     r.get(0)
28602 | |                 })
28603 | |                 .unwrap_or(0);
      | |_____________________________- `all_events_count` is overwritten here before the previous value is read

warning: unused variable: `ds_class`
     --> src/lib.rs:29089:9
      |
29089 |     let ds_class = get_class_from_object(ds_obj);
      |         ^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_ds_class`

warning: unused variable: `is_literal`
     --> src/lib.rs:30113:13
      |
30113 |         let is_literal = match field_get_flags {
      |             ^^^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_is_literal`

For more information about this error, try `rustc --explain E0425`.
warning: `hachimi_ura` (lib) generated 31 warnings
warning: hachimi_ura@3.32.0: SO embedded AI: umaai-matsuri=2ea4fecea772ca3f439fab07231ca7130baad5c3 umaai-next=2f34bbf46f89731404d7a78b5be5b154608b1ac3
error: could not compile `hachimi_ura` (lib) due to 4 previous errors; 31 warnings emitted
```
## patch 尾部
```
ci_patch23: all anchors ok
patched src/matsuri_bridge.rs: 35851 -> 37260 bytes
  need_init blocks: 1
  init-ok blocks: 1
patched src/lib.rs: 1257726 -> 1258317 bytes
  bridge pub fn config_digest: 1
  bridge MATSURI_CFG_OVERRIDE: 3
  bridge distilled_overlay: 2
  lib MT_CFG_DIGEST: 3
  lib cfg_changed: 2
ci_patch24: all anchors ok
ci_patch25: embedded-only AI; file-based manual weights disabled
ci_patch27: OK  lib.rs 1256544 -> 1256524 字符（PENDING_REQ_BODY -> 有界 FIFO）
ci_patch28: OK  lib.rs 1256524 -> 1257959 字符（安装预算 24 + 页权限自检）
ci_patch29: OK  lib.rs 1257959 -> 1260502 字符（4 worker + 队列 32 + 503 背压）
ci_patch30: OK  lib.rs 1260502 -> 1260711 字符（事件 hook 改为原函数优先）
ci_patch31: OK  lib.rs 1260711 -> 1260929 字符（makemd5 / failure_rate 原函数优先）
ci_patch32: OK  lib.rs 1260929 -> 1261119 字符（compress/exec_training 原函数优先）
ci_patch33: OK  lib.rs 1261119 -> 1261028 字符（training hook 原函数优先）
ci_patch34: OK
ci_patch35: OK  lib.rs 1261949 -> 1262860 字符（/health 加 refactor 观测块）
ci_patch36: OK  lib.rs 1262860 -> 1263278 字符，auth_capture.rs 14441 -> 14479 字符
ci_turn_journal: 应用完成
ci_patch41: ['mod k_batch(+5)', 'dispatch branch']
ci_patch42: ['module', 'endpoint /api/prefix/native', 'endpoint /api/prefix/probe', 'router', 'exit probe']
```
## verify 尾部
```
```
