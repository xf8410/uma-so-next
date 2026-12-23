# matsuri 育成帧生产者（3.32.6，722/2.34.0）

骏大祭（scenario 15）育成帧 `{festa, baseGame}` 的 so 侧生产者：
`hachimi_ura_plugin/src/matsuri_frame.rs`，由 `ci_patch44.py` 接进 lib.rs
（须在 ci_patch43 之后）。帧供同机 matsuri 手机版 App 盯目录读帧算推荐，
文件桥、不用 18765 传帧、不联网。**未真机验证，别用主号。**

## 复用 race_capture 赛道存储机制

不另起一套，直接复用 3.32.5 capture 已通的机制：

| 机制 | 复用点 |
|---|---|
| 目录候选/分区存储 | `race_capture::matsuri_dir_candidates`：`Android/media/<pkg>/hachimi/matsuri` 优先 + `Download/uma_so/matsuri` 双写 |
| 网页开关 | 同 race_capture：插件把 `matsuri_frame.json` 写进 hachimi 文件夹并立即重读，用户不用建文件 |
| status | 同口径 JSON：enabled/active/gate_ok/计数/目录/config_detail |
| 原子写 | `race_capture::write_atomic`（tmp → ≤64KiB 分块写 → fsync → rename，不覆盖） |
| 脱敏 | `race_capture::redact_json_value` 递归抹 viewer_id/token 等 |
| 响应解析 | `race_capture::body_to_json_value`（msgpack/JSON 双路，解析失败 fail-closed） |
| 门禁 | 共用 so 哈希门禁 + C1 hook 登记（`race_capture::gate_ok`），matsuri-on 不连带开启 race capture |

## 触发与组装（fail-closed，不猜字段）

1. 挂既有 `DecompressResponse` trampoline 观察者（紧跟 race_capture
   观察者之后），不新增同址 hook；先透传原函数，观察者只读拷贝入队，
   游戏线程零 IO。
2. 育成响应识别只用已证实信封：`data.chara_info` + `data.*_data_set`
   （derived_export/k_batch 既有解析口径），或响应本身即
   `{festa, baseGame}`。其余响应只计数不拷贝。
3. **原始响应 → 帧的字段映射未经真机证实，不从响应体猜字段组装。**
   组装复用既有已实测的 `build_matsuri_frame()`（活对象直读，与
   matsuri 决策栈同源，ci_patch44 注册函数指针）；工作线程延迟 700ms
   调用（等游戏把响应应用到 WorkData），校验不过间隔 500ms 重试，
   共 3 次，仍不过整帧拒绝。
4. 帧校验按 FRAME-RECONCILIATION + game6356 整局 138 帧口径：
   `scenarioId=15`、`turn` 0–77、`islegal!=false`、`festa.acts` 恰
   5 条且 actType 1–5 不重复、`maxActLevel=10`、`cardId` 恰 6。
   任一不合不写帧，只在 `hachimi/matsuri/rejects.jsonl` 记原因 +
   顶层键名 + 响应哈希前缀（不记值），供首帧对账。
5. 与上一已写帧逐字相同则去重不写（防响应未应用完读到旧状态）。
   输出只保留 `{festa, baseGame}` 两段（剥 notes 等附加键）并脱敏。

落盘：`frame-t{turn}-{seq}.json`（seq 全局递增，同回合多帧靠 seq
区分），两目录都尝试原子写，任一成功即算落盘，status 分别计数
`written_primary` / `written_download`；`manifest.jsonl` 跟随成功目录
（优先 hachimi/matsuri）。

## 开关与状态（18765 只绑本机，端点先登记 ENDPOINTS 再派发）

- `GET /matsuri-on`：一步开启（写配置 + 重读 + 过门禁 + 必要时重试
  sniff 安装）
- `GET /matsuri-off`：关闭并持久化
- `GET /matsuri/status`（别名 `/matsuri-on/status`）：状态 JSON

默认关：`matsuri_frame.json` 不存在/解析失败 = 关。连续失败 5 次
熔断自动禁用（同 race_capture 阈值），重新 `/matsuri-on` 恢复。

## 真机冒烟（小号）

1. 装 3.32.6 → 进游戏 → 开 `/matsuri-on` → 开 `/matsuri/status`
   看 `active=true`、`builder_registered=true`、`gate_ok=true`；
2. 开一局骏大祭（scenario 15）推进几回合；
3. 看 status `candidates/written` 增长，文件管理器查
   `Android/media/jp.co.cygames.umamusume/hachimi/matsuri/frame-t*.json`
   与 `Download/uma_so/matsuri/` 双写是否齐；
4. 若 `written=0` 看 `last_error` 与 `rejects.jsonl` 的 reason/keys
   回报（这是首帧对账材料，不要改校验口径硬凑）；
5. 帧文件回传后过 `validate_frame.py` 对账，再喂桌面 `handle_frame`。

## 已知未证实项

- 响应应用延迟 700ms/重试口径未经真机证实，去重可能吞掉同状态的
  合法中间帧（事件帧）；首局 manifest/rejects 对账后调整。
- `build_matsuri_frame` 字段偏移为既有实测口径（722 字段偏移未漂），
  但帧文件形态（文件桥）本身未真机验证。
- 原始响应字段映射仍未证实：本版不做响应直组装，rejects 的键名
  清单是下一步对账输入。
