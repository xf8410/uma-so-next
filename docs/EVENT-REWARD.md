# 事件奖励运行时采集（3.32.12）

只读观察，不代选、不发包、不改响应。默认关，未真机验证，别用主号，小号冒烟。

## 采什么

服务端事件奖励 DTO 全字段原样：每个选项 `select_index` + 全部
`gain_param_array[{display_id, effect_value_0..2}]`，外加信封里能找到的
`scenario_id / turn / story_id / event_id`（找不到为 null，不编造）。
效果语义全在 `display_id` 编码里，本采集不猜干劲/体力/技能 Pt，
离线用 master `single_mode_event_choice_reward` 58 行类型表对账。

## 开关（18765，端口不增）

- 开：`http://127.0.0.1:18765/event-reward-on`
- 关：`http://127.0.0.1:18765/event-reward-off`
- 状态：`http://127.0.0.1:18765/event-reward/status`
  看 `enabled/active/gate_ok` 全 true、`written` 增长。

开关落盘 `event_reward.json`，重启游戏自动恢复（同 UAF/matsuri 口径）。

## 文件发哪些

双写两处，任一处即可：

- `Android/media/jp.co.cygames.umamusume/hachimi/event-reward/`
- `Download/uma_so/event-reward/`

每事件一文件 `event-reward-t<回合>-<序号>.json`（无回合信息时
`event-reward-<序号>.json`），另有 `manifest.jsonl` 索引、
`rejects.jsonl` 拒绝记录（只记原因+键名+哈希，不记值）。
发文件时：最新几个 `event-reward-*.json` + `manifest.jsonl` 一起发；
若 `written` 不涨，发 `/event-reward/status` 全文 + `rejects.jsonl`。

脱敏 fail-closed：写出前 redact + 全文复核，命中敏感键整文件拒绝计数。

## 小号冒烟步骤

1. 换 so 固定名版，进游戏主页开 `/event-reward-on`。
2. 开 `/event-reward/status` 确认 active true。
3. 小号进任意育成，触发带选项的剧情事件并自己选一项。
4. 回 status 看 `written` 是否增长，目录里是否有新
   `event-reward-*.json`，选项数与画面一致。
