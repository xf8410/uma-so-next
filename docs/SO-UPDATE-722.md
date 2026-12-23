# so 插件更新到 722：偏移 + 采集核心移植 + CI 构建方案

日期：2026-12-23。只读静态分析与方案落盘，未运行/安装游戏，未执行 so，未真机验证，未推送仓库（推送需用户放行）。
版本口径：722 = versionCode 722 / versionName 2.34.0（日服 Android）；719 = 2.33.5。

## 0. 先找到的“全功能合并”仓库（历史数据核对）

用户提示“所有版本所有分支，有个仓库所有功能合并”。实查 GitHub（2026-12-23 只读）：

| 仓库 | 定位（README/描述实读） | 结论 |
|---|---|---|
| **`xf8410/uma-so-next`** | “URA SO 合并线：3.30 基线 + K 批次数据面（继承/因子/落盘/内省）”；README：以 `uma-so@v3.30.8`（184 路由）为基线，补入 `hlpatch@v3.28.2-recovery.3` K 批次（71 路由），当前版本 **3.32.0**，`ci_patch41.py` 单点注入，`hachimi_ura_plugin/src/k_batch.rs` +5 支撑模块 | **这就是全功能合并线，现役更新目标** |
| `xf8410/uma-so` | “URA SO 公开源码 + 版本合并基线 + 育成数据落库管线（唯一真源）”；原 `uma-shiyanshi/hlpatch` 74 分支/100 release（v3.24.22→v3.28.15）收敛三线，`vendor/` 有 3.28.16 全功能版 lib.rs（含未合并功能） | 合并基线/真源，非现役构建线 |
| `xf8410/uma-so-versions` | 92 个插件 so 全版本 + 5 个 libil2cpp 分段（本地历史盘点，单分支） | 全版本归档，不是功能合并源码 |
| `uma-shiyanshi/hlpatch` | 历史源头，分支/release 混杂 | 不再直接改 |

历史分支账（本地 `OLD-VERSION-DATA.md`）：uma-so-next 19 分支（含 `feat/ai-0.3.0`、`feat/prefix-native`、`feat/url-redirect`、`pr/restore-unified` 等）；uma-so 3 分支；hlpatch 6 分支。**更新只动 uma-so-next main 合并线，不回头合旧分支**；旧分支功能若缺，先查 K 批次/vendor 对照再决定，不整分支 merge。

## 1. 722 偏移结论（实物）

来源：`uma-722-decompile/OFFSET-UPDATE.md`、`V722-HOOK-TABLE.md` 及两份 TSV（静态解析 metadata722 + ELF 重定位，未真机）。
`libil2cpp_722.so` SHA-256 `beb7a3850ce3669b1770f9d1be6e8302aa81c5354d6bf06e6aeb59037077e271`。

- **字段偏移没漂**：重点类 196 字段 + 扩覆盖 227 字段，722=719，漂移 0。719 字段偏移原样沿用。
- **方法 RVA 全漂**：delta 随代码区变化（+0x29220 ~ +0x3d470），禁止单一 delta 外推，逐方法用 TSV `rva722`。
- **空槽/接口无 RVA**：HttpHelper 8 个泛型空槽、StandaloneSimulator 接口等须运行时按名/泛型实例解析。
- 插件本就是 Hachimi 按名运行时解析（历史纪律：按名 > 重 dump 查表 > AOB > 硬编码 RVA+哈希门禁），所以 722 更新**不是改一堆硬编码地址**，而是：①按名解析名单核对 722 仍存在；②RVA 表作对照/fallback 且哈希门禁 fail-closed；③新增 race_scenario 采集点。

### 采集/sniff 五点 + 场景点（722 RVA 实读）

| 点 | 类.方法（参数个数） | index722 | RVA722 |
|---|---|---:|---|
| 压缩请求 | `Gallop.HttpHelper.CompressRequest` (1) | 174942 | `0x98f7dc8` |
| 解压响应 | `Gallop.HttpHelper.DecompressResponse` (1) | 174943 | `0x98f8024` |
| 网络发送 | `Cute.Http.WWWRequest.Post` (3) | 339251 | `0x4b3c14c` |
| MD5 | `Gallop.Cryptographer.MakeMd5` (1) | 172683 | `0x9887fac` |
| 哈希 | `Gallop.Cryptographer.ComputeHash` (1) | 172682 | `0x988a0d8` |
| 场景解压 | `Gallop.CompressUtil.UnCompress` (1) | 112918 | `0x8e3a62c` |
| 回放反序列化 | `StandaloneSimulator.RaceSimulateData.Deserialize` (1) | 1313 | `0x74adcdc` |

新增：`Gallop.HttpHelper.AddRoutingHeader` index 174955 / RVA `0x98f7b88`（719 无此方法，sniff 链注意别漏）。
`race_scenario` 宿主 42 类偏移未漂：`Gallop.RaceSerializedParam`@56、`SingleModeRaceStartResponse+CommonResponse`@24、`RoomMatchRaceStartResponse+CommonResponse`@16、`RaceResultInfo`@48、`SingleModeLoadCommon`@80（全表 `v722-offset-update.json`）。

常量文件已落盘：同目录 `offsets_722.rs`（含 so 哈希门禁、采集点表、race_scenario/RaceSimulateData 字段偏移）。参数个数按 TSV 实读修正（多为 1，Post 为 3）。

## 2. 采集核心移植（race_store → uma-so-next）

现有核心（2026-12-22 交付，宿主自测 60/60）：`race_store.h/.cpp`（C++17 零依赖，614+264 行）三段格式/脱敏 fail-closed/16MiB 上限/上传队列限速熔断；`HOOK-INTEGRATION.md` 闪退隔离骨架。插件是 Rust（`hachimi_ura_plugin/lib.rs` 约 2.61 万行 + k_batch.rs），两条移植路线：

- **推荐 Rust 重写薄层**：只移植校验/脱敏/队列语义到新模块 `race_capture.rs`（约数百行），复用插件已有 ureq+TLS 出站、18765 日志面。理由：CI 补丁链（ci_patch41.py 单点注入）已是 Rust 注入模式，FFI 混 C++ 要改构建链、增体积与崩溃面。
- 备选 FFI：`race_store.cpp` 进 CMake/ build.rs。仅当 Rust 重写与自测对账不过时用。

移植清单（按顺序，每步可独立验证）：
1. `offsets_722.rs` 入 `hachimi_ura_plugin/src/`，启动时核 so 哈希 + 按名解析五点与 RVA 对照，不一致禁用采集（fail-closed），游戏照常。
2. C1 探针：DecompressResponse 后解析响应 msgpack 的 `race_scenario` 字段，只打长度+哈希日志（不打内容），确认 42 宿主哪类命中。次选 Deserialize 入口。
3. 接队列：游戏线程只做 ≤64KiB 分块拷贝+入队零 IO；工作线程上传；连续失败 5 次自动禁用；采集默认关。历史闪退教训全保留（长度先校验、逐块可读、catch_unwind 不穿 IL2CPP、不覆盖信号处理器、限速熔断）。
4. 上传：用户已定跳过中继、数据发 Muse 直接上传私有仓 `xf8410/uma-race-data`。插件侧因此**先不接中继 secret**，采集落本地文件/经 18765 导出由用户转发；中继 Worker（`uma-race-relay`，configured:false）保留不填 secret、不删。token 绝不硬编码进 so。
5. 端点/hook 登记：新增观测面先登记 routes.json 再写代码（历史纪律），端口只用 18765/18766，不新增；hook 新增前核 Hachimi-Edge 178 hook 同址（README 合并规则 3）。

## 3. CI 构建方案（本机不能构建）

本机无 cargo/NDK，且 uma-so-next 克隆仓触发执行风险检查，只读/纯文本推送、CI 云端构建。方案：

1. 改动以纯文本经 GitHub API 推 uma-so-next 新分支（不直接推 main），文件：`src/offsets_722.rs`、`src/race_capture.rs`、ci_patch 注入点、routes.json 登记、版本 bump（Cargo.toml 一处，`tools/version.py bump minor`，CI 校验清单/README/tag 三处一致）。
2. CI 门禁沿用仓库三道门：`cargo check`（CI）→ 设备 selftest（`/debug/selftest`）→ 育成 10 局不崩；外加本批：host 自测对账 race_store 60 项语义、so 字符串检查（race_scenario 真进产物、补丁链真被编译，防假账）。
3. CI 产物 .so 回读哈希/大小，发布前无密钥扫描；真机冒烟别用主号：核 so 哈希 → /health 自证 → hookdiag hits（installed≠生效）→ 低风险单场探针只打长度/哈希 → 确认后开采集 → 数据发 Muse 入库验收（本地解码器解三段）。
4. 回滚：保留 3.32.0 产物与 tag，新版闪退关采集开关/回退旧 so，不反复试。

## 4. 未完成 / 待用户放行

- 未推送 uma-so-next、未触发 CI、未真机验证（运行时 methodPointers 是否被保护改写未知）。
- 推送与 CI 需用户明确放行（仓库执行风险）；放行后按 §3 分支推送。
- 真实 race_scenario 样本仍为零，C1 探针命中后才有第一份。
- 风险：违反 TOS、别用主号；18765 只绑本机不转发（加速器/VPN 冲突已确认，离线存数据转发最稳）。

## 产物

- 本报告 `SO-UPDATE-722.md`
- 常量 `offsets_722.rs`（同目录）
- 依据：`uma-722-decompile/OFFSET-UPDATE.md`、`V722-HOOK-TABLE.md`、`v722-offset-update-{methods,fields}.tsv`；`race-storage-phone/{DELIVERY,HOOK-INTEGRATION,relay-DELIVERY}.md`；`il2cpp/OFFSET-HISTORY-AND-HACHIMI.md`；GitHub 只读实查 uma-so/uma-so-next README 与描述（2026-12-23）。
