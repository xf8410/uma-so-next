# 开关持久化与门禁自恢复（3.32.11）

## 真机问题
重启游戏后 `/uaf/status`：`enabled:true active:false gate_ok:false hits:0 written:0`，推进回合仍无帧。

## 根因（代码实读）
- 开关本身已落盘：`/uaf-on` 写 `uaf_frame.json`，重启后 enabled 恢复为 true，不是开关没保存。
- 真 bug：matsuri/uaf 单开时，重启恢复只起工作线程，没人启动共用 hash 门禁线程、没重试 C1 hook；门禁只在 race capture 开启或手动再开 `/uaf-on`/`/matsuri-on` 时才启动。于是 gate_ok 永远 false，观察者在计数前直接丢弃，hits 恒 0、无帧。
- 次要隐患：配置只写首个成功候选、读取首个可读候选，旧候选文件可影子覆盖新开关状态。

## 修复
- matsuri/uaf `reload_config` 在 enabled 时调用 `ensure_gate_for_frame()`：启动 hash 门禁 + C1 未 hook 时重试 sniff 安装。status 访问同样自愈。
- 三开关配置全部候选原子落盘（tmp+fsync+rename），读取按 mtime 最新选，防旧文件影子。
- 观察者 hits 先计数；enabled 但门禁未过期间缓存最新候选响应（仅内存一份），门禁通过后 worker 立即补帧，中途开启不用等下一回合的下一帧才开始。
- 合入 main 线加速五件套（accel，默认关 `/accel-on|off|status`），固定名发布加远端 digest 一致校验。

## 验证口径
- CI 双绿 + 固定名与带版本名同大小同 SHA-256。
- 真机待验（小号）：开 `/uaf-on` 后重启游戏，不再开任何开关，直接推进一回合，`/uaf/status` 应 enabled/active/gate_ok 均为 true 且 written 增长；关闭 AI App 不应关帧开关。
