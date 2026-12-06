# CI 最近一次失败日志

- run: 47674454703
- sha: e838e9d54307a055e07c00b267df25253e4708e8

## 大小
```
```
## cargo error
```
```
## cargo 尾部
```
```
## patch 尾部
```
  decide() anchor: 1 处
  decide() http anchor: 1 处
patched src/lib.rs: 1260131 -> 1267032 bytes
  fn mt_collect_partners: 1
  fn mt_fix_person_dist: 1
  partner_dist #: 1
  mt_fix_person_dist(frame): 2
ci_patch23: all anchors ok
patched src/matsuri_bridge.rs: 35851 -> 37260 bytes
  need_init blocks: 1
  init-ok blocks: 1
patched src/lib.rs: 1267032 -> 1267623 bytes
  bridge pub fn config_digest: 1
  bridge MATSURI_CFG_OVERRIDE: 3
  bridge distilled_overlay: 2
  lib MT_CFG_DIGEST: 3
  lib cfg_changed: 2
ci_patch24: all anchors ok
ci_patch25: embedded-only AI; file-based manual weights disabled
ci_patch27: OK  lib.rs 1265850 -> 1265830 字符（PENDING_REQ_BODY -> 有界 FIFO）
ci_patch28: OK  lib.rs 1265830 -> 1267265 字符（安装预算 24 + 页权限自检）
ci_patch29: OK  lib.rs 1267265 -> 1269808 字符（4 worker + 队列 32 + 503 背压）
ci_patch30: OK  lib.rs 1269808 -> 1270017 字符（事件 hook 改为原函数优先）
ci_patch31: OK  lib.rs 1270017 -> 1270235 字符（makemd5 / failure_rate 原函数优先）
::error::ci_patch32: compress_request_hook_handler 锚点未命中（原版/27 版都试过）
```
## verify 尾部
```
```
