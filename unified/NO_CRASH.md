# 不闪退（NO CRASH）

闪退在这个仓不是玄学，历史日志（`docs/RUNTIME_FAULTS_LOG.md`、`docs/STABILITY_AUDIT_REPORT.md`、
`hachimi_ura_plugin/BUILD_NOTE.md`）里能归成四类，每一类都留下了可断言的代码痕迹。
`unified/no_crash_gates.py` 就是把这些痕迹变成 CI 断言：**断言不过，不出 so。**

---

## 一、四类崩溃 → 11 道门

| 崩溃现象（历史记录） | 机制 | 门禁 | FAIL 的后果 |
|---|---|---|---|
| 一旦 panic 就闪退 | panic 穿过 `extern "C"` → 宿主 abort | **G1** `panic = "unwind"`、**G2** 无 `process::abort`、**G5** hook 走 `hook_guard!` | panic 不可截 → 每崩必闪退 |
| 开自动后随机闪退 | 野对象 / 已释放 Character 的字段读 | **G7** 读前验 `WorkSingleModeCharaData` | SIGSEGV |
| 3 分钟一崩（连续） | worker 在标题画面就动游戏内存，每 3 秒重试 | **G6** `MT_LAST_HIT` 活跃门 + 具名线程 `matsuri-worker` | 崩溃循环 |
| 加新端点后崩 | 同一 route 注册两次，路由表 panic | **G8** 端点字面量去重（`--strict-route` 视为 FAIL） | 启动期就崩 |
| 崩了之后整个宿主挂掉 | 没有信号兜底，或兜底范围过大吞掉真断言 | **G3** 冷却 ≥300s、**G4** 只接管 SIGSEGV/SIGBUS、**G9** 模块真的被调用 | 要么全崩，要么真 bug 被掩盖 |
| （噪声监控） | 占位宏、Data::init 位置 | **G10** `todo!/unimplemented!`、**G11** `Data::init` 引用 | 只报 INFO/WARN |

`strict` 模式下任何 FAIL 都让 workflow 停在门禁步骤，**artifact 不会产出**。
`report` 模式会产出，但 `MANIFEST.txt` 里 `gate_mode` 一行写着实情，别当成已验证版本。

---

## 二、真机验收（编译通过 ≠ 不闪退）

```bash
# 0) 备份现役（不做这步别继续）
adb shell "su -c 'cp /data/adb/modules/*/lib/libhachimi_ura.so /sdcard/libhachimi_ura.bak.so'"
sha256sum libhachimi_ura.bak.so     # 记下来，回滚靠它

# 1) 换上新产物
adb push libhachimi_ura-unified-arm64.so <插件目录>/libhachimi_ura.so

# 2) 启动游戏，先看桥活着没
adb shell "curl -s 127.0.0.1:18765/health"

# 3) 自检（有 /debug/selftest 就跑）
adb shell "curl -s 127.0.0.1:18765/debug/selftest"

# 4) 功能探针
adb shell "curl -s 127.0.0.1:18765/summary | head -c 400"
adb shell "curl -s 127.0.0.1:18765/summary | grep -o festa | head -1"   # 只在剧本15 育成局内有效
```

**验收标准（缺一不算过）**

1. `/health` 返回的版本号 == MANIFEST 里的 commit/版本，不是缓存。
2. `/debug/selftest` 全绿。
3. **连做 10 局育成不崩**（这是唯一能证明「不闪退」的测试）。
4. 训练日志 `command_id` 连续，无重复/跳号。
5. 自动模式下至少跨过「标题画面 → 选马 → 训练 → 结算」四个界面各一次。

**回滚**

```bash
cp /sdcard/libhachimi_ura.bak.so <插件目录>/libhachimi_ura.so
# 或者源码侧：
python3 unified/merge_chain.py --restore
```

---

## 三、这套东西**保证不了**什么

1. **festa 读取的内存布局未真机实测**（3.28.16 那条线自述，且从未编译成功过）。
   移植过来的段能编过，不代表 `read_festa_dataset()` 读到的偏移是对的。
   2.33.2 里该数据已搬到 `SingleMode.ScenarioFesta.*`，BUILD_NOTE 已记「稽古估值偏低，补齐前不能当真」。
2. **IL2CPP 偏移会随游戏版本漂移**。so 一旦对上不认识的游戏版本，最稳的表现是「功能静默失效」，
   其次才是崩溃——`layout.rs` 的常量没有运行时校验的话，谁都挡不住。
3. **10 局不过关就说明还有第五类崩溃**。门禁只覆盖已知四类，新崩法需要回到
   `RUNTIME_FAULTS_LOG.md` 补一条断言，而不是靠「再试一次」。
4. **同时挂 10 个孤儿模块会增加互相干扰面积**。若 10 局里有偶发崩溃，
   先用 `attach_extra=false` 出保守版对比，二分定位是哪个模块带来的。