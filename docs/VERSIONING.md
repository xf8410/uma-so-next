# 版本号规则

## 一句话

版本号只在 `hachimi_ura_plugin/Cargo.toml` 的 `version` 写一次，其他任何地方都不许再写字面量。

## 为什么要立这条规矩

`uma-so` 的 `v3.30.1` 到 `v3.30.8` 八个 tag，`Cargo.toml` 一直停在 `3.30.0`。
结果是：

- `/health` 永远回 `"version":"3.30.0"`，装的是 3.30.8 也看不出来；
- 产物名 `libhachimi_ura-3.30.0-<sha>.so` 八个版本重名，只能靠 sha 区分；
- 查问题时"版本对不上"变成了常态。

所以升版必须是一次动作，不是靠人记着改多处。

## 唯一来源

```
hachimi_ura_plugin/Cargo.toml  →  version = "x.y.z"
        │
        ├─ lib.rs  env!("CARGO_PKG_VERSION")  →  /health 的 "version"
        ├─ CI     读它决定产物名              →  libhachimi_ura-<版本>-<sha>.so
        └─ README 的「当前版本」标记行          →  由脚本同步
```

## 怎么升版

```bash
python3 tools/version.py bump patch   # 3.31.0 → 3.31.1，修 bug
python3 tools/version.py bump minor   # 3.31.0 → 3.32.0，加功能/加路由
python3 tools/version.py bump major   # 3.31.0 → 4.0.0，破坏兼容
python3 tools/version.py set 3.31.0   # 直接指定
python3 tools/version.py check        # 校验，CI 每次都跑
```

`bump` / `set` 会同时改 `Cargo.toml` 与 `README.md` 的标记行，然后提示你提交。

## CI 校验什么

`build-so` 在编译前后各有一道门：

1. **清单自洽**：`Cargo.toml` 是合法 semver，README 标记行与之一致；
2. **无残留硬编码**：`build.rs`、workflow、`unified/*.py` 里出现 `x.y.z` 字面量直接红；
3. **产物自证**：编完从 `.so` 里 grep 版本串，必须等于 `Cargo.toml` 的值；
4. **tag 对齐**：tag 触发且 tag 形如 `v*` 时，tag 必须等于 `v<版本>`。

## 不动的历史记录

以下文件里的旧版本号是**事实记录**，不是当前版本，不要改：

- `docs/` 下的编年史、故障日志、合并记录（`CI_LAST_ERROR.md` 是 CI 自动写的失败快照）
- `cdn/live-facts.json` 里的运行期观测来源
- `docs/ARCHIVE_RELEASES.md` 的发布归档

判断标准：这句话描述的是"当时发生了什么"还是"现在是什么"。前者保留，后者必须派生。
