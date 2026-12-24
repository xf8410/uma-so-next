# 倍率加速开关（speed，3.32.14 / ura_speed_v3）

默认关。未真机验证，别用主号，先小号默认档一局。

## 用法

- `GET /speed-on`：开启（剧情/训练/Tag/比赛快进/动画 setter/DOTween 全局/降载同开）。
- `GET /speed-off`：关闭，DOTween 恢复快照。
- `GET /speed/status`：`coefficient`（系数 k）、`ts_hits` / `story_hits` / `tag_hits` /
  `all_hits` / `dotween_rewrites` 计数、`hard_cap=10`、`dotween_cap=2`。
- `/api/speed/timescale[/on|/off]` 与 `/speed-*` 同一开关（含 DOTween 互锁）。
- `/api/speed/duration3f*`：deprecated。`GetHighSpeedPlayDuration` 在 722 零调用方
  死函数，钩与旧时长文件已删，命中只返回提示。

## 系数语义（与 3.32.13 不同，旧文件须重写）

`/sdcard/Download/uma_so/speed_x.txt` 写**系数 k**，不是绝对倍率：
结果 = `min(10, max(orig, orig*k))`，永不慢于官方。默认 k=1.5（文件缺失/非法时），
阶梯 1.5 → 2 → 3，k 钳 [1,4]；旧版写的 5/10 会被钳到 4，先删文件或改写 1.5 再开。
改文件后最多 10 秒缓存生效；剧情只在换 block/档位刷新时重算，block 中途改 k 不生效。

官方 orig 与 k=1.5 时的结果：

| 层 | 官方 orig | k=1.5 |
|---|---|---|
| 剧情本体（X4） | 8 | 10（硬顶） |
| GrandLive（X4） | 6 | 9 |
| event/race wipe 段 | 2 | 3 |
| 剧情非高速 | 1 | 1.5 |
| 训练 cut（X4） | 2×cutLength（墙钟 0.5s） | 墙钟约 0.33s |
| 继承等 cut（X4） | 3 | 4.5 |
| Tag 训练（超高速门开/关） | 2 / 1 | 3 / 1.5 |
| 比赛快进 x4 档（手动按） | 4 | 6 |
| DOTween 全局（UI） | 1 | 1.5（单独钳顶 2） |

训练长 cut 官方 orig 本身 >10（cutLength>5s）时原样透传不减速，硬顶只顶插件增量。

## 接线点（722 实物）

- 剧情真入口 `StoryTimelineController.GetTimeScaleByHighSpeedType(bool,bool)`
  private static，签名 `(i32,i32,MethodInfo*)->f32`。旧 `StoryViewController`
  两钩已删：无参只驱动选项 UI、带参 0 调用方死钩。
- `SingleModeUtils.GetTrainingCutTimeScale(cutLength)` / `GetCutTimeScale()`，
  补 `MethodInfo*` 透传，返回值乘系数。
- Tag：`SingleModeMainViewTagTrainingCutInPlayer.get_MotionSpeed` 与 Pioneer 版
  `SingleModePioneerTagTrainingCutInPlayer.get_MotionSpeed` 返回值乘系数，
  官方超高速门控语义保留。文字延迟与粒子速度不走此钩，高 k 时残留延迟成瓶颈。
- DOTween：`DG.Tweening.DOTween.timeScale` 静态字段单独钳顶 2，防与训练/剧情
  实例 timeScale 叠乘 40–80（叠乘上限 20）。慢动作协程置 0.2 一帧后写回 1：
  当前值 <0.99 时不冲，500ms watcher 在开启期间重写（协程写回/软件重置同理）；
  关闭先关开关再恢复快照，慢动作中关闭不冲 0.2。
- 保留 3.32.13 的动画 setter 乘系数（0 暂停透传）、比赛快进只动 x4 档、
  CySpring/观众/LipSync/粒子/后期/特效池降载，全部默认关、关时透传。

## 真机验证清单（小号）

1. 删/改写旧 `speed_x.txt` 为 `1.5`（或删文件用默认），装包进主页，
   `GET /speed/status` 应 `marker=ura_speed_v3`、`coefficient=1.5`、未开启。
2. `GET /speed-on` 后育成一局：剧情本体/wipe 转场、训练 cut 墙钟约 0.33s、
   Tag cutin、选项正常停住可手动选；`story_hits`/`tag_hits` 应增长。
3. 进出育成主界面/开始界面（慢动作协程触发点）后 UI 动画仍快，
   `dotween_rewrites` 增长属正常重写；弹窗开/关与转场 Fade 不露未加载画面。
4. 比赛手动按 x4 快进应约 6 倍感，x2/OFF 不变；技能特写与本体不脱节到卡死。
5. `GET /speed-off` 后剧情/训练/UI 恢复官方速度；闪退或卡选项退一档
   （k 改小一阶）并记录 `story_hits/tag_hits/all_hits` 与场景。
