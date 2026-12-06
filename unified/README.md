# unified —— 手机端「一个 SO」

目标只有一句话：**把手上所有 Android SO 功能装进同一个 `libhachimi_ura.so`，装进手机后不闪退。**

PC 线（`uma-so-pc`）明确排除，本目录所有东西只服务 `aarch64-linux-android`。

## 一、为什么之前「合不起来」

不是没人写代码，是三条断点：

| 断点 | 事实 | 后果 |
|---|---|---|
| 补丁链没走完 | `build-so.yml` 的循环只列到 `ci_patch25`，可仓里有 `ci_patch26..40` | 26 之后的功能（含 `ci_patch39` 的 worker 活跃门）从未被编译过一次 |
| 模块躺着没编译 | `src/` 有 18 个 `.rs`，`lib.rs` 只 `mod` 了 7 个 | 没写 `mod` 的文件完全不进 so，等于「代码在、功能不在」 |
| festa 在另一条线 | 3.28.16 的 festa 段只存在于 `uma-festa-so-build` 的全量快照 | 主线 so 的 `/summary` 永远没有祭典杯数据 |

## 二、这套东西怎么用

```bash
# 1) 总装：把补丁链 1→40 走完（幂等，失败即停，可回滚）
python3 unified/merge_chain.py --apply

# 2) 看谁躺着没编译
python3 unified/mod_attach.py --list-orphans

# 3) 逐个试挂（挂一个 → cargo check → 失败自动 detach）
python3 unified/mod_attach.py --attach factor_index_badge
( cd hachimi_ura_plugin && cargo check --target aarch64-linux-android ) \
  || python3 unified/mod_attach.py --detach factor_index_badge

# 4) festa 段移植（默认 dry-run，只出报告）
python3 unified/port_festa.py --src /tmp/festa_lib.rs
python3 unified/port_festa.py --src /tmp/festa_lib.rs --apply

# 5) 不闪退门禁（11 道，任一 FAIL 别出货）
python3 unified/no_crash_gates.py

# 回滚
python3 unified/merge_chain.py --restore
```

CI 里这一整套由 `.github/workflows/build-unified-so.yml` 串起来，手动触发即可：

| 输入 | 默认 | 说明 |
|---|---|---|
| `matsuri` | `false` | 编入 matsuri 决策栈（要 vendor 上游 + gamedata，慢） |
| `festa` | `true` | 从 `uma-festa-so-build` 拉 3.28.16 源码做 item 级移植 |
| `attach_extra` | `true` | 逐个试挂孤儿模块（慢，但功能全） |
| `gate_mode` | `strict` | `strict` = 门禁 FAIL 不出产物；`report` = 出产物但清单标 UNVERIFIED |

产物：`libhachimi_ura-unified-<commit>.zip`，内含
`libhachimi_ura-unified-arm64.so` + `MANIFEST.txt` + `GATES.txt` + `CHAIN.txt` + `MODULES.txt` + `FESTA_REPORT.md`。

## 三、文件分工

| 文件 | 干什么 | 关键保证 |
|---|---|---|
| `merge_chain.py` | 补丁链 1→40 总装 | 幂等（按 src 指纹判定）、备份原文、失败停点明确、收尾锚点自检 |
| `mod_attach.py` | 孤儿模块挂载 | 幂等、锚点缺失拒绝盲插、可 detach 回滚 |
| `port_festa.py` | festa 段移植 | 词法遮罩防字符串骗括号、依赖闭包、目标已有同名跳过、未解析引用出报告 |
| `no_crash_gates.py` | 不闪退门禁 | 11 道断言，见 `NO_CRASH.md` |
| `MERGE_MATRIX.md` | 仓库/功能来源总账 | 谁贡献了什么、哪些明确不并 |
| `NO_CRASH.md` | 门禁与真机验收 | 装机流程 + 回滚 + 已知不保证项 |

## 四、诚实边界

- 本目录**不改** `hachimi_ura_plugin/src/*.rs`，所有改动发生在 CI 运行时（干净 checkout 上）。
- festa 移植是**尽力而为**：3.28.16 与 3.29.1 差异大，未解析的引用不会硬塞，报告里列清楚。
- 编译通过 ≠ 游戏里不崩。真机验收（10 局育成）这一步没法自动化，见 `NO_CRASH.md`。