# 小黑板赛道存储探针（722 接线版）

日期：2026-12-23。状态：**已接线、CI 编译验证、未真机验证、未发布**。
分支基于 `feat/722-offsets-20261223`（bf117a37），版本 3.32.1。
冒烟别用主号。完整方案与验收清单见赛道项目 `PROBE-WIRING.md`。

## 接线点（722 实物，静态）

版本口径：722 = versionCode 722 / versionName 2.34.0（日服 Android）。
`libil2cpp.so` SHA-256 门禁值见 `hachimi_ura_plugin/src/offsets_722.rs`。
运行时按名解析为主，RVA 表仅作哈希门禁后的对照。

- **C1 主捕获**：既有 `Gallop.HttpHelper.DecompressResponse(1)` sniff
  trampoline 的观察者回调（ci_patch43 单点注入，不新增同址 hook）。
  原函数先行、返回值原样透传；观察者自读全量 byte[]（既有 sniff 读取
  截断 64KiB），仅含 `race_scenario` 键的响应分块拷贝入队。
- **C2 对照**：`StandaloneSimulator.RaceSimulateData.Deserialize(1)`
  按名解析 hook，仅配置开启时安装。签名静态/实例未实证：三参透传，
  arg0/arg1 双候选做 maps 可读 + 数组头校验，只记长度+SHA-256 前缀+
  命中参数位，不拷贝内容。冒烟日志可反推签名。
- C3/C4 不接线。

## 开关、熔断、脱敏（fail-closed）

- **默认关**：`Download/uma_so/race_capture.json` 不存在/解析失败 = 关。
  `{"enabled": true, "mode": "probe", "max_files": 200, "max_total_bytes": 536870912}`
  `mode=probe` 只打长度+哈希+顶层键名（msgpack/JSON 解析），不落盘内容；
  `mode=capture` 三段落盘（字段映射未确认前整场丢弃，见 TODO）。
  改配置需重启游戏；18765 不提供远程开采集。
- **哈希门禁**：开启时后台线程核 maps 中 `libil2cpp.so` 文件 SHA-256
  与门禁值一致且 C1 已 hook，才激活；不符整体禁用、游戏照常。
  若 so 为 apk 内映射（路径非 .so 文件），哈希不可验 → 禁用，
  `/race-capture/status` 的 `gate_detail` 留痕。
- **熔断**：连续失败 5 次自动禁用；队列 64 条/32MiB，满则丢弃计数，
  不阻塞游戏线程。单段 ≤12MiB、拷贝分块 ≤64KiB。
- **脱敏**：落盘前默认脱敏（viewer_id/sid/token 等），失败整场丢弃；
  日志永不打比赛内容。落盘 `Download/uma_so/races/`，用户离线转发，
  插件不持 token、不出站、不新增端口（18765/18766 不变）。

## 18765 端点（已登记 ENDPOINTS）

- `GET /race-capture/status` — enabled/mode/active/门禁/命中计数/队列/races 文件数
- `POST /race-capture/disable` — 临时关（内存开关；无 enable）
- `GET /race-capture/manifest` — manifest.jsonl（文件名+哈希+长度，无内容）

## 冒烟期望（probe 模式，别用主号）

配置 `enabled:true, mode:"probe"` 打一场低风险比赛，
`Download/uma_so/log/ura.log` 应出现：

```
[race_capture] gate ok ...
[race_capture] probe c1 hit len=<n> sha256=<前16hex> keys=[..., "race_scenario", ...]
[race_capture] probe c2 hit arg<0|1> len=<n> sha256=<前16hex>
```

`races/` 不应出现 txt。对不上先停，带日志对账，不进 capture。

## 未接线 TODO 边界

- 三段字段映射未实物确认：除 `race_scenario` 外两段响应字段名未知，
  `extract_capture` 现 fail-closed 返回 Err，capture 模式不可用；
  须 probe 键名清单对账后填映射（或改走宿主类字段偏移读取）。
- C2 签名（静态/实例、入参类型）未实证，双候选校验为探针设计，
  以冒烟日志 arg 位为准。
- 哈希门禁在 apk 内映射场景不可验（见上），可能需偏移提取跟进。
- 文件名现按 UTC 拆分，与 race_store 本地时区约定待对账；
  manifest `captured_at_ms` 为准。
- host 自测为子集（CI 不跑 host test），未补齐 race_store 60 项等价覆盖。
- build-unified-so 失败未定案，本分支只走 build-so；
  分支构建不发布（publish 仅 main/tag），产物走 CI artifact 快照核对。
- 真机验证清单（默认关验证、冒烟、单场、批量）未执行；
  TOS/封号风险不可量化，只读采集仍违反 TOS，别用主号。

## 3.32.5 capture 版（2026-12-23 晚）
真机命中实证：c1_hits=13、c1_race_hits=2、c2_hits=2（3.32.4，722）。
- 网页开关：`GET /race-capture/capture-on` 写 mode:capture 到 hachimi 文件夹
  并立即生效（重试 sniff/HUD 安装）；`/capture-off` 关闭持久化。
- C1 赛道包落盘：响应体 msgpack/JSON 解析 + 递归脱敏（viewer_id/token 等）
  -> `hachimi/races/yy-MM-dd HH-mm-ss-fff race.json`，manifest 追加一行。
  解析失败 fail-closed 计数，不落原始二进制。
- HUD 数值采样：hook `HorseRaceInfoReplay.get_RunMotionSpeed`，10Hz/马
  读 distance/lane/speed/hp/max_hp/order/phase/used_skill_ids
  -> `hachimi/races/*-hud.jsonl`（30s 无新行换文件）。
- status 新增 hud_hooked/hud_hits/hud_written/hud_detail。
操作：装 3.32.5 -> 进游戏 -> 开 capture-on -> 开 status 看
active/hud_hooked true -> 跑练习比赛 -> hachimi/races 看 race.json + hud.jsonl。
别用主号，未真机验证。

## 3.32.7 脱敏键表修复（2026-12-23 夜）

首份真实 race.json（3.32.5，东京 2400 练习赛）全字段扫描更正：
`sid`×1、`viewer_id`×19、`owner_viewer_id`×53、`trainer_name`×9
实测值均为 `[REDACTED]`（原报告把非空误计为未脱敏）；
真漏项为 `owner_name`×5、`owner_trainer_name`×5（非空）与
`trained_chara_id` 家族（trained×18、owner_trained 非空×10、
partner_trained×5）。旧 race.json 仍含 owner 名字与原始实例 ID，
**禁止入仓/外发**，批量采集前必须换 3.32.7。

3.32.7 修复（race_capture.rs，matsuri 帧共用同一脱敏函数）：
- 抹除键表补 `owner_name`/`owner_trainer_name`/`trainer_name`/
  `user_name`/`circle_name`（长键在前）；
- `trained_chara_id` 家族与 `single_mode_chara_id` 改进程内盐哈希
  `tc:<24hex>`：同进程同 ID 同哈希保同文件 join，盐不落盘、
  跨进程不可关联、小整数不可枚举反推；0/空/null 原样保留；
- 字符串内嵌 JSON 递归脱敏（深度上限 16）；
- 落盘前全文复核 `verify_redacted_text`（普通形+转义形键），
  任一敏感键值非 `[REDACTED]`/`tc:`/空/0/null 即
  `redact_verify_failed` 整场丢弃（fail-closed）；
- 文本段脱敏（redact_section）同步键表，引号值取到闭合引号
  （名字含空格不漏后半截）；
- CI 产物哨兵升 `ura_race_capture_v4` 并查
  `owner_trainer_name`/`owner_name`/`trained_chara_id`/
  `redact_verify_failed` 字符串真链入 .so。
未真机验证，别用主号；新采第一份须再做全字段扫描复核后才可入仓。
