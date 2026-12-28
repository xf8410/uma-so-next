> **本仓定位**：`uma-so-next` 是合并线验证仓 —— 以 `uma-so@v3.30.8`（184 条路由）为基线，
> 补入 `hlpatch@v3.28.2-recovery.3` 的 K 批次数据面（继承 / 因子 / 落盘 / 内省），
> 编译验证通过后转私有。AI 侧由 omakase + `matsuri_bridge` 接管，不移植旧 AI 端点。
>
> **当前版本：3.33.2**。版本号只在 `hachimi_ura_plugin/Cargo.toml` 写一次，
> 升版跑 `python3 tools/version.py bump minor`；CI 校验清单 / README / tag 三处一致。
>
> 新增内容：`hachimi_ura_plugin/src/k_batch.rs`（+5 个支撑模块）、`ci_patch41.py`（单点注入）。
> 3.33.0：AI 引擎升到 umaai-matsuri 0.4.1；omakase `GetBaseWeight` 仍由 Matsuri 决策接管全部 15 槽（5 训练 / 5 稽古 / 休息 / 友人出行 / 普通外出 / 保健室 / 比赛），新增嵌入 APEX/D-ARC 蒸馏与教诲头权重、`cardSkillPool.json` 技能池。见 `docs/AI_ENGINE.md`。未真机验证，别用主号。
> 3.33.1：修复 `/il2cpp/classes` 全量枚举对每个类调用 `get_singleton`（Hachimi `il2cpp_get_singleton_like_instance`）导致日服 2.34.0 在 `ura-http-1` 线程空指针闪退；单例探测仍走 `/singletons` 固定类列表。未真机验证，别用主号。
> 3.33.2：恢复在线 AI 搜索的 Matsuri 完整版默认：search_n 8192、group_size 1024、threads 自动、advice/event 搜索开启、wait 预算 60000ms（原 128/32/4/false/false/1500ms 的轻量默认）。8192 搜索会明显变慢；可用 `ai_search.txt` 降配。未真机验证，别用主号。
> 3.32.14：加速接线修正（ura_speed_v3，默认关）。剧情真入口改钩 `StoryTimelineController.GetTimeScaleByHighSpeedType(bool,bool)`，删 StoryView 死钩与 `GetHighSpeedPlayDuration` 死钩（旧时长文件退役，duration3f 端点 deprecated）；全部 TimeScale 改官方值乘系数 `min(10,max(orig,orig*k))` 不常数替换，`speed_x.txt` 语义改系数 k（默认 1.5 安全档、阶梯 1.5→2→3、钳 [1,4]，旧文件写 5/10 须重写）；新增 Tag 训练两类 `get_MotionSpeed` 乘系数；DOTween 全局单独钳顶 2、慢动作 0.2 不冲、500ms watcher 重写防协程/重置写回。见 `docs/SPEED.md`。未真机验证，别用主号。
> 3.32.13：事件奖励运行时采集 `event_reward.rs` + `ci_patch47_event_reward.py`，`/event-reward-on` 独立开关（默认关）双写 hachimi/event-reward + Download/uma_so/event-reward，每事件一文件记全部选项 display_id/effect_values 原样，语义离线对账不猜，见 `docs/EVENT-REWARD.md`。未真机验证，别用主号。
> 3.32.11：UAF（scenario 7）育成帧生产者 `uaf_frame.rs` + `ci_patch45.py`，`/uaf-on` 独立开关双写 hachimi/uaf + Download/uma_so/uaf，首帧对账补齐人头/Buff/凉花/rankGain 映射、raw_scenario 保留，见 `docs/UAF-FRAME.md`。未真机验证，别用主号。

# uma-so

URA / Hachimi SO 插件的**公开源码唯一真源**与育成数据落库点。

## 为什么有这个仓

原 `uma-shiyanshi/hlpatch` 累计 74 条分支、100 个 release（v3.24.22 → v3.28.15），
大部分是历史发布线、诊断线、备份线，源码与二进制混在一起，翻不动也合不动。
本仓把**能跑的源码明文**收进来，版本线收敛为三条，历史版本只留归档引用。

## 目录

```
hachimi_ura_plugin/     现役插件源码（3.31.0；基线 = uma-so v3.30.8）
vendor/                 对照基线（3.28.16 全功能版 lib.rs，含未合并功能）
docs/                   合并判读、清理记录、端点契约
tools/                  导出/归档脚本与契约
data/runs/              对局数据（育成结束自动落库，蒸馏原料）
data/distill/           蒸馏集（由 runs 汇总）
.github/workflows/      合并线、数据汇总、构建
```

## 版本线

| 线 | 版本 | 内容 | 状态 |
|---|---|---|---|
| 合并线 `main` | **3.31.0** | v3.30.8 全量（184 路由）+ K 批次数据面（71 路由） | 当前构建线 |
| 基线 | v3.30.8 | `uma-so` 主线，184 条路由 | 只读参照 |
| 归档 | ≤ v3.30.7 | 历史发布 | 只留 tag |

版本规则见 `docs/VERSIONING.md`：一处定义、一次升级、三处校验。

## 合并规则

1. 只用 `merge-lines.yml` 做三方合并，冲突文件作为 artifact 上传，人工解决后 PR。
2. 合并后必须过三道门：`cargo check`（CI）→ 设备 selftest（`/debug/selftest`）→ 育成 10 局不崩。
3. 任何 hook 新增前，核对 Hachimi-Edge 的 178 个 umamusume hook，禁止与 `MasterDataManager` / `MasterSingleModeTurn` / `TimeUtil` 同址。

## 数据管线

育成结束 → SO 导出 `run.json` → `data/runs/<YYYY-MM>/<run_id>.json` → 每日汇总 `data/distill/<date>.jsonl` → matsuri 离线蒸馏。
契约见 `tools/export_runs.md`。
