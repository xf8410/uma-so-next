# AI 决策引擎（umaai-matsuri）版本锁定与升级

## 当前锁定

| 项 | 值 |
|---|---|
| 引擎仓 | https://github.com/umaai-project/umaai-matsuri |
| 锁定 rev | `8a168395849a14c0a198d23142d45cdebee95d04` |
| 引擎版本 | **0.4.1**（2026-12-24） |
| 引擎子模块 | https://github.com/umaai-project/umaai-next |
| 子模块 rev | `1c3e95ddcaea5459536d7b3a665f6a81d0ef827a` |
| 插件版本 | 3.33.0 |

两个 rev 写在 `.github/workflows/build-so.yml` 的 `vendor matsuri + engine` 步骤 `env` 里。

## 为什么要锁

之前 CI 是 `git clone --depth 1`，直接吃上游 HEAD。后果：

- 同一个 commit 的插件，今天编和明天编的 AI 不是同一个；
- 上游一改配置默认值（比如这次 `[search.darc] enabled` 从 `false` 改成 `true`），插件行为会无声变化；
- 出问题无法复现，只能猜"是不是上游又动了"。

现在按 sha 浅拉取，构建可复现。`git fetch --depth 1 origin <sha>` 在 GitHub 上可用，已实测。

## 0.4.1 带进来什么

从 0.3.0（`2ea4fec`，2026-12-06）到 0.4.1（`8a16839`，2026-12-24）：

| 类别 | 变化 | 对插件的影响 |
|---|---|---|
| **搜索/排序** | 默认启用 APEX 指数效用排序（`[search.apex] enabled = true`）；D-ARC 默认关闭 | 候选排序更偏高分尾部；`candidate_scores` 走 `display_score`，仍是官方分口径 |
| **权重文件** | `distilled.toml` 拆为 `distilled_apex.toml` / `distilled_darc.toml`；新增教诲宏观排序头 `advice_head_apex.toml` / `advice_head_darc.toml` | 桥接层按搜索方案嵌入并加载对应权重 |
| **估值** | 终局技能分改两段凹函数，新增 `cardSkillPool.json` 静态技能池；`[score.skill_eval]` | 必须把技能池随 `.so` 嵌入并落到数据根，否则技能估值退化 |
| **接口** | `MatsuriConfig.distilled` 改为 `Option<Arc<DistilledPolicy>>`，新增 `advice_head` / `rollout_*` / `apex` / `sau` 等字段 | 桥接层改为 `Arc` + `parse_toml`，通过 `apex.is_enabled()` 选择权重 |
| **数据/规则** | 适性表、比赛等级、事件与教诲修正（含 1093/1075/1115 强制休息等） | 跟随上游数据，不再单独打补丁 |

`matsuri_config.toml` 走 `MatsuriConfig::parse` 整体解析；`ai_config.toml` 走 `toml::from_str`
进引擎结构体，字段对不上会直接编译失败。

## 接口面

桥接层只用到这几个稳定面（0.4.1 均保持）：

```rust
matsuri_ai::session::{ensure_data, OnlineSession, TrainerKind}
matsuri_ai::OnlineTurnOutput
matsuri_core::config::MatsuriConfig
matsuri_core::data::MatsuriData
matsuri_core::game::Action
matsuri_core::MAX_TURN
```

0.4.1 未动这些函数签名，但改了权重字段类型与资产集合，桥接层已同步适配：
`MatsuriData::load(DATA_ROOT)` 载入剧本与技能池，`distilled_*` / `advice_head_*` 按 APEX / D-ARC
方案解析后分别写入 `mat_cfg.distilled` / `mat_cfg.advice_head`。

## 下次升级怎么走

1. 取上游新 rev：

   ```bash
   git ls-remote https://github.com/umaai-project/umaai-matsuri.git HEAD
   git -C <matsuri> ls-tree HEAD umaai_next     # 拿子模块 rev
   ```

2. 改 `build-so.yml` 里 `MATSURI_REV` / `UMAI_NEXT_REV` 两行。
3. 本地先验：

   ```bash
   # vendor 到最新，跑完整补丁链，然后
   cargo check --features matsuri
   ```

   > x86_64 上会报一处 `get_method(cls, name.as_ptr(), 0)` 的 `*const i8` / `*const u8`
   > 不匹配 —— 这是 Android `c_char = u8`、Linux `c_char = i8` 的差异，**CI 编 Android 不会报**，
   > 本地验证时加 `as *const u8` 即可，不要提交这个改动。

4. 版本号 `python3 tools/version.py bump minor`。
5. 推分支 → CI 双产物 → 换装验证。

## 运行时数据从哪来

| 用途 | 来源 |
|---|---|
| 内嵌进 `.so` | `vendor/matsuri/data/{scenario_matsuri.json, cardSkillPool.json, matsuri_config.toml, ai_config.toml, distilled_apex.toml, distilled_darc.toml, advice_head_apex.toml, advice_head_darc.toml}` |
| 落到 `vendor/gamedata/` | `constants.json` `umaDB.json` `cardDB.json` `events.json` `text_data_dict.json` `manifest.json` |
| 展开到运行时 | `/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/matsuri_data/`（so 内嵌资产在首次使用时原子展开；`ci_patch25` 后配置为内嵌单源） |

`vendor/gamedata` 由 CI 从 `vendor/matsuri/data` 或 `vendor/matsuri/umaai_next/gamedata` 复制，
再跑 `hachimi_ura_plugin/patch_gamedata.py` 补卡/补马。
