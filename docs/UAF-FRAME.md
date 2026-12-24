# UAF 育成帧生产者（3.32.10，722/2.34.0）

UAF（scenario 7 / Sport）育成帧的 so 侧生产者：
`hachimi_ura_plugin/src/uaf_frame.rs`，由 `ci_patch45.py` 接进 lib.rs
（须在 ci_patch44 之后）。帧供同机 UAF 手机版 App 盯目录读帧，
文件桥、不用 18765 传帧、不联网。**未真机验证，别用主号。**

与 matsuri（scenario 15）的区别：UAF 没有既有活对象组装器可复用，
本生产者直接解析 `DecompressResponse` 信封组装；开关与 matsuri
分开（`/uaf-on` 独立配置 `uaf_frame.json`），端口仍 18765 只绑
本机，不增端口（18766 不动）。

## 触发与识别

1. 挂既有 `DecompressResponse` trampoline 观察者（紧跟
   matsuri_frame 观察者之后），不新增同址 hook；先透传原函数，
   观察者只读拷贝入队，游戏线程零 IO。
2. 候选标记：响应含 `sport_data_set`（UAF 独有数据集键，722
   反编译 `SingleModeSportDataSet` 实物），或响应本身即引擎帧
   `{baseGame, uaf_*}`。其余响应只计数不拷贝。
3. 信封定位：`data.chara_info` + `data.sport_data_set`
   （+ 可选 `data.home_info`）；Load/Start 响应 chara_info/home_info
   嵌在 `single_mode_load_common` / `single_mode_start_common` 下，
   同样识别。`chara_info.scenario_id != 7` 整帧拒绝。

## 映射口径（已知键映射，不确定键留 raw，不猜不编）

已映射（均有实物证据）：

| 帧键 | 来源 |
|---|---|
| `baseGame` | `chara_info` 同名字段：scenarioId=7、umaId=card_id、turn、vital/maxVital、motivation、fiveStatus（速/耐/力/根/智）、fiveStatusLimit、skillPt、playing_state、cardId=support_card_array 按 position 排序的 6 张 support_card_id |
| `uaf_trainingLevel[15]` | `sport_data_set.training_array` 15 项 sport_rank，色优先序（引擎 restore `levels[c*5+t]`）；command_id 21xx/22xx/23xx→颜色 1/2/3、个位 target 1..=5（master `single_mode_sport_sport_type` 全表） |
| `uaf_trainingColor[5]` | 当前槽颜色：`home_info.command_info_array` 与 `sport_data_set.command_info_array` 的 sport command_id 按 target 槽位交叉核对，冲突整帧拒绝，覆盖不满 5 槽不映射 |
| `uaf_winHistory[75]` | `competition_result_array` 在场才映射：compe_type 1..=5 五届序（master `single_mode_sport_competition`）× win_command_id_array 标胜 |
| `uaf_xiangtanRemain` | `item_id_array` 中咨询道具 id=6 的个数（722 `AVAILABLE_ITEM_ID=6`，每份一次），>3 拒绝 |

3.32.10 首帧对账补映射（真机 frame-t1-5 + App 日志实物）：
`personDistribution`=home 当前五槽 training_partner_array
（1..=6 转卡组位 0..=5，102/103/111 非卡编码，未知 id 不映射）；
`uaf_buffActivated`=三色等级总和/50 档、`uaf_buffNum`=
effected_stance_array 按 stance_id 百位 genre 汇总 remain_count；
`lianghua_*`=evaluation story_step/is_outing（无凉花卡 0/0）；
`uaf_rankGainIncreased`=上回合未训练，跨帧比 turn/等级
（中途首帧无证据进 missing，App 同步可由 raw 派生其余段）；
`persons`=evaluation 羁绊 + tips partner hint。
原始段仍保留 `raw_scenario`，status/manifest 逐帧明示 mapped/missing。

缺关键段整帧拒绝不写假帧：chara_info/sport_data_set 缺失、
scenario_id≠7、turn 不在 0..=77、support_card_array 非 6 张、
training_array 非 15 项全覆盖/重复、颜色来源冲突、脱敏复核不过。
拒绝记 `hachimi/uaf/rejects.jsonl`（原因+顶层键名+响应哈希前缀，
不记值）与 status `last_error`/`last_scenario_id`。

## 落盘与脱敏

双写 `Android/media/<pkg>/hachimi/uaf/`（优先）+
`Download/uma_so/uaf/`，原子改名 `frame-t{turn}-{seq}.json`
（seq 全局递增，不覆盖旧帧），两处都尝试、任一成功即算落盘，
status 分别计数 `written_primary`/`written_download`/
`written_scenario_7`；`manifest.jsonl` 跟随成功目录。
与上一已写帧逐字相同去重。输出白名单
`{baseGame, uaf_*, lianghua_*, personDistribution, persons,
skillHints, raw_scenario}` 并递归脱敏
（sid/viewer_id/owner_*/trained_chara_id 等，复用 race_capture
脱敏+全文复核，复核不过整帧丢弃）。

## 开关与状态（18765 只绑本机，端点先登记 ENDPOINTS 再派发）

- `GET /uaf-on`：一步开启（写配置 + 重读 + 过共用门禁 + 必要时
  重试 sniff 安装），与 `/matsuri-on` 分开、互不连带
- `GET /uaf-off`：关闭并持久化
- `GET /uaf/status`（别名 `/uaf-on/status`）：状态 JSON
  （enabled/active/gate_ok/分目录计数/written_scenario_7/
  last_scenario_id/last_mapped/last_missing/last_error）

默认关：`uaf_frame.json` 不存在/解析失败 = 关。连续失败 5 次
熔断自动禁用（同 race_capture 阈值），重新 `/uaf-on` 恢复。
共用 so 哈希门禁 + C1 hook 登记（`race_capture::gate_ok`）。

## 真机冒烟（小号，未真机验证别用主号）

1. 装 3.32.10 → 进游戏 → 浏览器开 `127.0.0.1:18765/uaf-on`
   → 开 `/uaf/status` 看 `active=true`、`gate_ok=true`；
2. 小号开一局 UAF（scenario 7）推进几回合；
3. 看 status `candidates/written/written_scenario_7` 增长，
   文件管理器查
   `Android/media/jp.co.cygames.umamusume/hachimi/uaf/frame-t*.json`
   与 `Download/uma_so/uaf/` 双写是否齐，`last_mapped` 是否含
   baseGame/uaf_trainingLevel，`last_missing` 应为空（中途首帧 rankGain 除外）；
4. 若 `written=0` 看 `last_error` 与 `rejects.jsonl` 的
   reason/keys 回报（首帧对账材料，不要改校验口径硬凑）；
5. 帧文件回传后先核 raw_scenario 定 lianghua/buff/person 映射，
   再过 App `validate_frame.py` 对账。

## 已知未证实项

- 上游在线帧协议扩展段键名待真机核对（本版按 uma-uaf-mobile
  帧格式与引擎 restore.rs 口径组装）。
- command_info_array 当前槽颜色口径、competition_result_array
  五届序、item_id_array 咨询计数均按 722/master 实物推导，
  未经真机首帧对账证实；raw_scenario 保留即为对账输入。
- lianghua stage1（已点击待解锁）与 stage0 在服务端字段上暂不可分，统一 stage0；is_outing/story_step>0 记 stage2。
- build-unified-so 线不含 race/matsuri/uaf 生产者（同现状），
  UAF 帧只在 build-so 产物中。
