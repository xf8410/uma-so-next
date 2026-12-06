# AI 决策引擎（umaai-matsuri）版本锁定与升级

## 当前锁定

| 项 | 值 |
|---|---|
| 引擎仓 | https://github.com/umaai-project/umaai-matsuri |
| 锁定 rev | `2ea4fecea772ca3f439fab07231ca7130baad5c3` |
| 引擎版本 | **0.3.0**（2026-12-06） |
| 引擎子模块 | https://github.com/umaai-project/umaai-next |
| 子模块 rev | `2f34bbf46f89731404d7a78b5be5b154608b1ac3` |
| 插件版本 | 3.32.0 |

两个 rev 写在 `.github/workflows/build-so.yml` 的 `vendor matsuri + engine` 步骤 `env` 里。

## 为什么要锁

之前 CI 是 `git clone --depth 1`，直接吃上游 HEAD。后果：

- 同一个 commit 的插件，今天编和明天编的 AI 不是同一个；
- 上游一改配置默认值（比如这次 `[search.darc] enabled` 从 `false` 改成 `true`），插件行为会无声变化；
- 出问题无法复现，只能猜"是不是上游又动了"。

现在按 sha 浅拉取，构建可复现。`git fetch --depth 1 origin <sha>` 在 GitHub 上可用，已实测。

## 0.3.0 带进来什么

从上一版（`753b9d6`，2026-12-02）到 `2ea4fec`，共 24 个提交：

| 类别 | 变化 | 对插件的影响 |
|---|---|---|
| **数据** | 马娘适性数据并入比赛表（`umaDB.json` +2784 行） | 决策开始按适性选赛，不再只看赛程 |
| **配置** | `[trainer].min_race_aptitude = 4`（D 以下不能参赛） | 自选赛更保守，减少"跑不赢的 G1" |
| **搜索** | `[search].scheme = "race"`（自适应 CRN 配对 Racing） | 同样 `search_n` 下方差更低 |
| **搜索** | `[search.darc].enabled` 默认 `false → true` | 右尾保护默认开启，运气差时更稳 |
| **规则** | 比赛等级表计入 Pre-OP；无 grade 的自选赛不限等级 | 出道期比赛选择变化 |
| **修复** | 教诲窗口与跨强制赛回推错配（T11/35/59 定档） | 教诲接管更准 |
| **性能** | 十几项 rollout/估值优化（非蒸馏 2×） | 同样耗时能多跑搜索 |

配置项本身不用改插件代码：`matsuri_config.toml` 走 `MatsuriConfig::parse` 整体解析，
新增字段自动生效；`ai_config.toml` 走 `toml::from_str` 进引擎结构体，字段对不上会直接编译失败。

## 接口面

**这次不需要改 `matsuri_bridge.rs`。** 桥接层只用到这几个稳定面：

```rust
matsuri_ai::session::{ensure_data, OnlineSession, TrainerKind}
matsuri_ai::OnlineTurnOutput
matsuri_core::config::MatsuriConfig
matsuri_core::data::MatsuriData
matsuri_core::game::Action
matsuri_core::MAX_TURN
```

0.3.0 没有动这些签名，`cargo check --features matsuri` 直接过。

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
| 内嵌进 `.so` | `vendor/matsuri/data/{scenario_matsuri.json, matsuri_config.toml, distilled.toml, ai_config.toml}` |
| 落到 `vendor/gamedata/` | `constants.json` `umaDB.json` `cardDB.json` `events.json` `text_data_dict.json` `manifest.json` |
| 运行时可覆盖 | `/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/matsuri_data/`（`MatsuriConfig` / `distilled` 可热替换） |

`vendor/gamedata` 由 CI 从 `vendor/matsuri/data` 或 `vendor/matsuri/umaai_next/gamedata` 复制，
再跑 `hachimi_ura_plugin/patch_gamedata.py` 补卡/补马。
