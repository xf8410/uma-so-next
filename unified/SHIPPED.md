# 出货记录：一个 SO（手机 arm64）

## 1. 成品

| 项 | 值 |
|---|---|
| 构建 | `build-unified-so` run `47349683275` · commit `8179cc23` · **success** |
| artifact | `libhachimi_ura-unified-8179cc2`（4.68 MB zip） |
| 内含 | `libhachimi_ura-unified-arm64.so` + `MANIFEST.txt` + `GATES.txt` + `GATES.json` + `CHAIN.txt` + `PATCH42.txt` + `MODULES.txt` + `DUP.txt`（+ `FESTA_REPORT.md` 若有） |
| 目标 | 仅 `aarch64-linux-android`（PC 线 `uma-so-pc` 按你的要求不收） |
| 特征 | `--features matsuri`，`panic = "unwind"`，链 1→40 全量 |

手机上下载：GitHub App / 浏览器 → 仓库 **Actions** → `build-unified-so` → 最新一次（8179cc23）→ 底部 **Artifacts** → 点 `libhachimi_ura-unified-8179cc2` 下载 zip → 用文件管理器解压。

## 2. 这一次到底合了什么

- **补丁链 1→40 走完**（此前 CI 只到 25）。链 29 步全部 `rc=0`。
- **修掉链上唯一的真编译错误**：`ci_turn_journal.py` 不幂等，把
  `struct JournalRow` 追加两遍 → `E0119 conflicting implementations of trait PartialEq`
  → 顺带 `E0428`。修法：脚本开头加幂等守卫（已有 `JournalRow` 就 `sys.exit(0)`）。
- **日志功能接入**（你要求的"把所有 bug 都输出"）：新增 `src/unified_log.rs` + `unified/ci_patch42.py`：
  - `init_crash_handler()` 开口 `install()`，收尾 `chain_panic_hook()`（旧 `crash_sig.log` 照写，不抢 hook）
  - worker 每 60 s 写一条心跳自检（线程数 / fd / RSS / ring / panic 数 / 写入错误）
  - panic 带 `文件:行:列`；`URA_LOG_BT=1` 时附 backtrace
  - 4 MiB 轮转，单行截断 1 KiB，重入保护 + `catch_unwind`，日志自己不 panic
- **12 道门禁**全跑（`G1..G12`），本次 `FAIL=0`：
  `G1` unwind · `G2` 无 abort · `G3` 600s 冷却 · `G4` 不劫持 SIGABRT · `G6` worker 活跃门 ·
  `G7` 48 处 `WorkSingleModeCharaData` 校验 · `G12` 日志接入 — 全 PASS。

## 3. 装到手机

```bash
# 1) 备份现役（不做这步别继续）
adb shell "cp <插件目录>/libhachimi_ura.so /sdcard/libhachimi_ura.bak.so"
sha256sum libhachimi_ura.bak.so        # 记下来

# 2) 换上新 so
adb push libhachimi_ura-unified-arm64.so <插件目录>/libhachimi_ura.so

# 3) 看日志（这就是"所有 bug 都输出"的落点）
adb shell "tail -100 /sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/diag.log"
#   手机没有 adb：文件管理器 → Android/data/jp.co.cygames.umamusume/files/uma_so/diag.log
#   兜底路径：/sdcard/Download/hachimi_ura_logs/diag.log

# 4) 桥自检
adb shell "curl -s 127.0.0.1:18765/health"
adb shell "curl -s 127.0.0.1:18765/debug/selftest"
```

**验收标准**：`/health` 版本对得上 MANIFEST；`diag.log` 里有 `boot` 横幅且每 60 s 一条 `hb`；
连做 10 局育成不崩；训练日志 `command_id` 连续。

回滚：`cp /sdcard/libhachimi_ura.bak.so <插件目录>/libhachimi_ura.so`。

## 4. 还没解决的三件事（如实记）

1. **`hook_guard!` 仍是 0 处**（44 个 `extern "C"` hook 是裸调用）。目前靠 `panic = "unwind"` +
   链接到统一日志的 panic hook + 旧 SIGSEGV 兜底顶着；要真正隔离每个 hook 的 panic，得逐个迁移，
   不是一次能改完的。
2. **`signal_guard` 仍是「挂着没接」**（0 处调用）：实际跑的仍是 `init_crash_handler()` 里那套旧
   sigaction。它有 `CRASH_SIG`/`crash_sig.log` 记录，但没有 600 s 冷却与链式转发。
3. **festa 段**：`lib.rs` 里本来就有 89 处 `festa` 命中、`install_festa_advice_and_event_hooks` 也在，
   所以"整个 festa 缺失"的判断不成立；但 3.28.16 那条线的 `read_festa_dataset()` 内存布局
   自述未真机实测，2.33.2 里数据已搬到 `SingleMode.ScenarioFesta.*` —— **稽古估值偏低这件事没变**，
   补齐前别拿稽古决策当真。

## 5. 本次排障踩的坑（下次别再踩）

| 坑 | 现象 | 教训 |
|---|---|---|
| 自检写成硬闸门 | 第一版把 `hook_guard!` 当锚点，0 处就 `APPLY_RC=3` | 自检只报不拦，闸门交给 `cargo check` |
| heredoc 版 dup 检查 | 把函数内局部类型别名 `mut/FnType/F` 当重复定义并 `exit 1` | 只认顶格 `fn/struct/enum/union`，且永不 fail |
| cargo 带色码 | 自诊里 `grep '^error'` 全空，真错误 `E0119` 都抓不到 | CI 一律 `--color never` |
| 手机读不全 CI 日志 | 30 KB 以上直接被截断 | 失败自诊 `commit` 成 `unified/.logs/ci-<sha>.txt` |
| `paths` + `paths-ignore` 同用 | 运行显示「没有 job」（startup_failure） | 只用 `paths`，`.logs` 天然不在里面 |
| detached HEAD 下 `git push` | "You are not currently on a branch." | `git push origin HEAD:refs/heads/main` |

## 6. 用 GPT 复核的部分

`gpt-6.2-astra` 静态审计了 `unified_log.rs` 与 `ci_patch42.py`，结论与实测一致：
- `Write` 已导入、`f.write_all` 后无重复可变借用、`format!` 花括号已转义、`OnceLock`/`let-else`/
  `Backtrace` 在 rustc 1.97.1 上均可用 —— 无需改动；
- 提醒两点已确认成立：chain 插入要求函数体 `}` 独占一行（本仓成立）；heartbeat 在 idle 分支之前
  所以空闲时也会记账（可接受，本来就是心跳）。