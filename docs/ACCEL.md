# 加速五件套开关（accel）

默认关。端口仍 18765（不增不减），18766 不动。未真机验证，别用主号。

## 用法

- `GET /accel-on`：开启。应用官方设置（开启前快照）+ 武装剧情/比赛官方跳过路径。
- `GET /accel-off`：关闭。停用跳过路径 + 还原开启前的设置快照。
- `GET /accel/status`（别名 `/accel-status`）：开关、设置读回、hook/解析状态、计数、警告。

## 五件套与口径（722 实物）

1. **超高速跳过**：`ApplicationSettingSaveLoader.IsEnableSuperHighSpeedSkip=true`
   （官方设置位 setter），同时 `IsEnableStorySkipPopup=false` 关跳过确认弹窗。
   - 口径冲突（真机待验）：合并稿称超高速「到选项停、选项闸 off101=false」；
     722 实物是 `StoryManager.IsSkipChoiceOnSuperHighSpeedMode` 置位后
     `StoryViewController.SelectChoiceOnSuperHighSpeedMode()` 按 master 表
     `MasterSingleModeSelectSkip.AutoSelectedIndex` 自动选选项，off101 在
     722 元数据 0 命中、语义未核实。
   - 本实现决策点保留优先：accel 开启时拦截
     `SelectChoiceOnSuperHighSpeedMode`（不调原函数，计数
     `choice_auto_blocked`），选项留给用户。拦截后时间线是否正常停在
     选项、语音/暂停状态是否正常，须真机验（status.warnings 已标注）。
2. **剧情跳过**：`StoryViewController.UpdateView` 中时间线更新中
   （`get_IsUpdateTimeline`）且非剧本专属选择事件
   （`StoryViewProxy.GetIsScenarioUniqueSelectEvent`，拉面招揽/传奇 buff
   等决策点）时，调用官方 `StoryViewController.SkipStory()` 一次/段。
   SkipStory 自身停在下一个选项（`StartWaitInput`），不跳事件段、
   不伪造 ack；守卫解析不到时 fail-closed，剧情自动跳过整体停用。
3. **吃面设置位**：`IsSkipSingleCookDishPerformance=true` +
   `IsSkipServingPracticeForScenarioRamen=true`。两项是 ObscuredBool
   属性，按 ACTk 布局（key@0/hidden@4/fake@8/fakeActive@9/inited@10）
   构造并读回校验；校验不过 status 如实报 `settings_readback_mismatch`。
4. **比赛跳过**：`RaceManagerReplayBase.UpdateModel` 中，仅普通比赛
   （实例类名 `RaceManagerReplay`）且 `RaceState==Race` 时调用官方
   `OnClickSkipButton()` 一次/场（与手动按跳过按钮、官方 auto 的
   StartedRaceSkipAction 同一入口）。故事比赛
   `RaceManagerStoryReplay` 中途有 `PauseRaceForChoice` 决策点，
   明确排除；结算跳过不自动，留手动确认。
5. **帧率/画质**：`GameFrameRate=FrameRate60(1)` +
   `GameQuality=Light(1)`（官方设置位）。Light 在场景切换时由游戏
   映射到 Light_StoryRace/Light_General 等；帧率设置位消费点有限
   （722 实读主要在 Live 侧），可能需切场景/重启才生效，真机待验。

## 红线与安全

- 只调官方设置与官方跳过入口；不跳事件段、不伪造 ack、不改请求
  内容/次数、不自动选选项、不自动代玩，决策点一律保留给用户。
- 设置走属性 setter + `ForceSave`（Obscured 存档禁止裸内存写）；
  开启前快照、关闭还原；无快照时关闭不乱改用户设置。
- HTTP 线程只翻开关并投递主线程回调，设置读写与 hook 安装在主线程/
  游戏线程；方法按名解析，解析不到 fail-closed，不猜 RVA/偏移。
- hook 在 accel 关闭时全部透传原函数。倍率加速是独立开关
  `/speed-on|off`（默认关，系数语义），见 `docs/SPEED.md`；
  duration3f 死钩已删、端点 deprecated。

## 真机验证清单（小号）

1. 装包后先 `GET /accel/status`：hooks/resolved 应全 true，
   enabled=false，settings_applied=false。
2. `GET /accel-on` 后看 status：settings_applied=true，
   current 五项为目标值；游戏设置页核对超高速/吃面/60帧/轻量画质。
3. 剧情：进一段带选项的育成事件，确认自动跳到选项并停住、
   选项可手动选、选完下一段继续跳；`choice_auto_blocked` 计数
   与超高速自动选是否被拦、画面是否卡住，逐项记录。
4. 拉面剧本：做面/吃面/端面演出是否归零，招揽买卖选择是否保留。
5. 比赛：普通比赛开赛后自动跳过到结算；故事比赛不自动跳、
   中途选项正常暂停；结算页手动确认。
6. `GET /accel-off`：设置还原为开启前快照，剧情/比赛不再自动跳。
7. 帧率：开关弹窗/切场景后观察实际帧率，确认 GameFrameRate
   设置位生效条件（立即/切场景/重启）。
