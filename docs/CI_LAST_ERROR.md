# CI 最近一次失败日志

- run: 47653840082
- sha: 8d8e846cd53ff9111cec6eca3a3fa2ebba9b9e04

## 大小
```
so_size=13659208
```
## cargo error
```
```
## cargo 尾部
```
warning: creating a mutable reference to mutable static
     --> src/lib.rs:29300:9
      |
29300 |         &mut ORIG_EXEC_TRAINING_PROLOGUE,
      |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ mutable reference to mutable static
      |
      = note: mutable references to mutable statics are dangerous; it's undefined behavior if any other pointer to the static is used or if any other reference is created for the static while the mutable reference lives
      = note: for more information, see <https://doc.rust-lang.org/edition-guide/rust-2024/static-mut-references.html>
help: use `&raw mut` instead to create a raw pointer
      |
29300 |         &raw mut ORIG_EXEC_TRAINING_PROLOGUE,
      |          +++

warning: `sys_siglongjmp` redeclares `siglongjmp` with a different signature
    --> src/lib.rs:1571:5
     |
1571 |     #[link_name = "siglongjmp"]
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

warning: `hachimi_ura` (lib) generated 214 warnings (run `cargo fix --lib -p hachimi_ura` to apply 99 suggestions)
    Finished `release` profile [optimized] target(s) in 3m 04s
```
## patch 尾部
```
  mt_fix_person_dist(frame): 2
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
```
## verify 尾部
```
ok: api/ai/toggle
ok: api/ai/observe
ok: debug/findclass
ok: api/push/read
ok: matsuri_data
ok: crash_sig.log
ok: handle_frame
ok: 候选动作为空
ok: 帧解析失败
ok: 守门
ok: matsuri-worker
ok: dataset_missing
ok: chara_class_mismatch
ok: sigsegv_recovered_in_worker
ok: il2cpp_thread_attach
ok: Android/data/jp.co.cygames.umamusume/files/uma_so/matsuri_data
ok: 30323
ok: 107501
ok: 100903
ok: 102903
ok: 110802
ok: festa_dataset_live
ok: stale_skips
ok: matsuri-rayon
ok: partner_dist #
ok: cfg_source
ok: get_filter_data_list
ok: is_usable_training
ok: blue_sparks
ok: stale_recomputes
ok: uma_remap:
ok: umaDB.json/
ok: pref_tier2
ok: omakase_command_null
ok: dict_null
ok: no_mdm_singleton
ok: weight_override.txt
ok: find_method_entry
ok: trampoline_miss
::error::so 里没有 0.3.0 引擎配置（vendor 未生效？）
```
