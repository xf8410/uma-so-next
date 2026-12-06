# SO 功能合并总账（MERGE MATRIX）

范围：`xf8410` 名下与 **Android SO 插件**直接相关的仓。PC 线（`uma-so-pc`）按要求排除，
其余 60+ 个仓（matsuri 策略、3D 资源、报告存档、UI 原型、语料归档）不含 SO 功能，
不参与合并，只在此登记归类。

分三档：**A 已并入 / B 排除或不需要 / C 待回收**。

---

## A. 并入「一个 SO」的功能（来源 → 落点）

| # | 功能 | 来源仓 / 分支 / 文件 | 并入方式 | 验证手段 |
|---|---|---|---|---|
| A1 | 插件主体（hook 安装、育成观测、`/summary`、`/api/*`） | `uma-so` `main`，`hachimi_ura_plugin/src/lib.rs`（3.29.1，≈25k 行） | 直接作基线 | `cargo check` + 门禁 |
| A2 | 补丁链 1..25（RNG 探针、登录器观测、matsuri 骨架等） | `uma-so` `hachimi_ura_plugin/ci_patch*.py` | `merge_chain.py` 按序执行 | 每步日志 + 锚点自检 |
| A3 | 补丁链 26..40：模块声明总装、worker 活跃门、身份门、诊断打印 | 同上（26 内部再跑 27..36 + `ci_turn_journal.py`） | 同上（**此前从未被 CI 跑过**） | G6 活跃门断言 |
| A4 | `signal_guard`（SIGSEGV/SIGBUS 兜底、600s 冷却、链式转发旧处置） | `src/signal_guard.rs` | `mod` 声明 + 调用点 | G3 G4 G9 |
| A5 | `ffi_guard`（panic 隔离、`hook_guard!`：先原函数后观测、定长日志环） | `src/ffi_guard.rs` | 同上 | G5 |
| A6 | `inflight`（并发/重入保护） | `src/inflight.rs` | `mod` 声明 | check |
| A7 | `hook_registry`（hook 登记与去重） | `src/hook_registry.rs` | `mod` 声明 | check |
| A8 | `layout`（IL2CPP 偏移常量） | `src/layout.rs` | `mod` 声明 | check |
| A9 | 因子选择屏编号（`factor_index_badge`） | 原 `workbench/factor-select-badge`；另有 `vendor/factor_index_badge_3.28.13_select_badge.rs` | **孤儿模块试挂**（此前未挂 `mod`） | attach + check |
| A10 | RNG 消费点插桩 | `src/rng_consumption_probe.rs`（原 `workbench/rng-consumption-probe-3.29.1`） | 孤儿模块试挂 | attach + check |
| A11 | 竞技/比赛筛选 | `src/race_filter.rs` | 孤儿模块试挂 | attach + check |
| A12 | 登录认证观测（不含凭证外发） | `src/auth_capture.rs` | 孤儿模块试挂 | attach + check |
| A13 | 注册明文观测 | `src/signup_plaintext.rs` | 孤儿模块试挂 | attach + check |
| A14 | keychain 来源观测 | `src/keychain_source_observer.rs` | 孤儿模块试挂 | attach + check |
| A15 | 协议发送发现 | `src/protocol_send_discovery.rs` | 孤儿模块试挂 | attach + check |
| A16 | 训练动画跳过 | `src/training_anim_skip.rs` | 孤儿模块试挂 | attach + check |
| A17 | 异步决策器 | `src/decisor_async.rs` | 孤儿模块试挂 | attach + check |
| A18 | matsuri 评分器 | `src/matsuri_scorer.rs` | 孤儿模块试挂 | attach + check |
| A19 | matsuri 桥（帧→局面→决策→`/api/ai/deck`） | `src/matsuri_bridge.rs`（37 KB） | 链内 `mod matsuri_bridge` + `--features matsuri` | check + G6 |
| A20 | festa（剧本 15 / 祭典杯）注入与 `/summary` 的 festa 字段 | `uma-festa-so-build` `hachimi_ura_plugin/src/lib.rs`（3.28.16 全量快照，1.04 MB）；同源快照亦见 `uma-so` `vendor/lib_3.28.16_reshooks.rs`（1.05 MB） | `port_festa.py` item 级抽取 + 依赖闭包 | `grep -c festa` + check（**尽力而为**） |
| A21 | 调试端点 / summary 落文件 | 同 A20 的 3.28.16 段 | 随 A20 闭包一并搬 | check |
| A22 | 育成数据落库（`run.json` → `data/runs`） | `uma-so` `tools/`、`docs/export_runs.md` | 不动代码，靠运行时导出 | 真机 |

> A9–A18 的共同问题：文件在 `src/` 里，但 `lib.rs` 从未 `mod` 它们，
> 因此**历史上一次都没进过 so**。这是「功能不齐」最容易漏掉的一半。

---

## B. 排除 / 不需要（附理由）

| 仓 | 内容 | 处置 |
|---|---|---|
| `uma-so-pc` | PC 端 Rust 源码（`src/`、`Cargo.toml`、`.cargo`） | **按要求排除**：只做手机 arm64 |
| `Dsh-so-Agora` | README 14 字节 + `ci/` `docs/` `tools/` 空的协调仓 | 无 SO 功能，不并 |
| `uma-headless-android` | 无头客户端研究、hachimi_ura 采集器、协议实测结论 | 研究仓，不含插件功能 |
| `uma-ref-hub` | 资料总台（分支总账、schema、诊断文档） | 文档仓 |
| `umamusume-ai-so-full-backup-20261108` / `uma-workspace-archive` / `fengqi-cloud-archive` | 历史全量备份（含脱敏对话、截图、分卷压缩） | 备份仓，需人工比对后才可能取用 |
| `uma-scenario15-archive` | 剧本 15 数据归档（明确标注不收录 SO 本体） | 数据仓 |
| `repo-atlas` / `xf8410-repos-panorama` / `fengqi-work-reports` / `hualuo-*` / `mx-view` / `matsuri-*` / `umaai-matsuri*` / `character-3d` / `duel-links-lite` / `ranko-love-archive` / `DeepseekHarness-Android` 等 | 与 SO 插件无关（工具、文档、策略、3D、站点） | 不并 |

---

## C. 待回收（合并的真正缺口）

| 缺口 | 事实 | 影响 |
|---|---|---|
| 装机 3.29.8 / 本地 3.29.12 的源码 | 不在任何公开分支（`docs/CONSOLIDATION_2026-11-25.md` 已记） | 当前基线只能是 3.29.1，3.29.8 之后的现场修复拿不回来 |
| 3.28.16 合并线从未成功编译过 | `uma-festa-so-build` README 自述：Actions 运行记录 0，`read_festa_dataset()` 内存布局未真机实测 | festa 段靠 item 移植续命，**可能编不过，也可能读不对** |

---

## 冲突与红线（合并时必须守）

1. **同址 hook 禁碰**：`MasterDataManager`、`MasterSingleModeTurn`、`TimeUtil`
   —— 与 Hachimi-Edge 的 178 个 umamusume hook 比过再动手。
2. **端点只注册一次**：`/api/*`、`/debug/*`、`/summary`、`/health` 与 `hlpatch_endpoints.txt` 对账，
   重复注册会在路由表里 panic（门禁 G8）。
3. **大头解析不上渲染线程**：`Data::init` 解析 7.3 MB 必须留在 worker（`matsuri-worker`）。
4. **worker 必须先过活跃门**：`MT_LAST_HIT` 最近 10 秒无命中就不许碰游戏内存（门禁 G6）。
5. **读 Character 字段前验 klass**：`WorkSingleModeCharaData`（门禁 G7）。
6. **panic 必须可被截住**：`panic = "unwind"` + `hook_guard!`（门禁 G1 G5）。
7. **信号兜底不许扩大**：只接管 SIGSEGV/SIGBUS，SIGABRT/SIGFPE 还给宿主（门禁 G4）。