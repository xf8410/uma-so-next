#!/usr/bin/env python3
"""CI 侧补丁 24：matsuri_config.toml / distilled.toml 运行期 overlay（改文件即生效，不用重编 so）。

## 为什么

`src/matsuri_bridge.rs` 里：

    const MATSURI_CFG: &str = include_str!("../../vendor/matsuri/data/matsuri_config.toml");
    const DISTILLED_CFG: &str = include_str!("../../vendor/matsuri/data/distilled.toml");
    ...
    let mut mat_cfg = MatsuriConfig::parse(MATSURI_CFG, None)   // ← 第二参恒为 None

「训练员权重 / 卡组档 / 融合预设 / GA 冠军参数」全在这两个内嵌文件里，改一次就要
重编 so + UmaPatcher 重打包 APK。而引擎的 `MatsuriConfig::parse(base, overlay: Option<&str>)`
（`matsuri-core/src/config.rs:237` 实测签名）本来就支持深合并覆盖层，bridge 只是没传。

## 做法

bridge（src/matsuri_bridge.rs）：
  1. 新增两个 overlay 路径常量（Android/data/.../uma_so/ 下，无需权限）
  2. `parse(MATSURI_CFG, overlay.as_deref())`：文件存在就读、解析失败/缺失自动回退内嵌
  3. `distilled.toml` 同样先读 overlay，再 `toml::from_str`；失败回退内嵌
  4. 新增 `pub fn config_digest() -> u64`：对两个 overlay 文件的 (mtime, len) 做哈希，
     文件都不存在返回 0 —— 供 lib 判断"配置是否换过"

lib（src/lib.rs）：
  5. 新增 `MT_CFG_DIGEST: AtomicU64`
  6. `need_init` 增加一条：`digest != 0 && digest != MT_CFG_DIGEST.load(Acquire)`
  7. `matsuri_bridge::init(...)` 成功后把当前 digest 存进去（失败不存 → 下回合重试）

效果：换权重 = 把 `matsuri_config.toml` / `distilled.toml` 推到
`/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/` →
下一回合 worker 检测到 digest 变化 → 重建 session → 生效。静态标定继续走
`weight_override.txt`（优先级最高），两者不冲突。
"""

import sys

PATH_BRIDGE = "src/matsuri_bridge.rs"
PATH_LIB = "src/lib.rs"

# ---------- bridge ----------

CONST_ANCHOR = '''pub const SEARCH_CFG_PATH: &str =
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/ai_search.txt";'''

CONST_NEW = '''pub const SEARCH_CFG_PATH: &str =
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/ai_search.txt";

// ★ ci_patch24：运行期覆盖层（不存在则回退内嵌默认，零风险）
pub const MATSURI_CFG_OVERRIDE: &str =
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/matsuri_config.toml";
pub const DISTILLED_CFG_OVERRIDE: &str =
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/distilled.toml";

/// 两个 overlay 文件的指纹（mtime + len）。都为 0 表示没有任何 overlay。
pub fn config_digest() -> u64 {
    let mut acc: u64 = 0xcbf2_9ce4_8422_2325;
    for path in [MATSURI_CFG_OVERRIDE, DISTILLED_CFG_OVERRIDE] {
        if let Ok(meta) = std::fs::metadata(path) {
            let len = meta.len();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            acc ^= len.wrapping_mul(1_000_003).wrapping_add(mtime);
            acc = acc.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }
    acc
}'''

PARSE_OLD = '''    let mut mat_cfg = MatsuriConfig::parse(MATSURI_CFG, None)
        .map_err(|e| format!("MatsuriConfig::parse: {e}"))?;'''

PARSE_NEW = '''    // ★ ci_patch24：优先用运行期 overlay（改文件即生效，缺失/坏掉回退内嵌）
    let cfg_overlay = std::fs::read_to_string(MATSURI_CFG_OVERRIDE)
        .ok()
        .filter(|t| !t.trim().is_empty());
    let mut mat_cfg = MatsuriConfig::parse(MATSURI_CFG, cfg_overlay.as_deref())
        .map_err(|e| format!("MatsuriConfig::parse: {e}"))?;'''

DIST_OLD = '''    let distilled_loaded = match toml::from_str(DISTILLED_CFG) {'''

DIST_NEW = '''    // ★ ci_patch24：distilled.toml 同样支持 overlay
    let distilled_overlay = std::fs::read_to_string(DISTILLED_CFG_OVERRIDE)
        .ok()
        .filter(|t| !t.trim().is_empty());
    let distilled_src: &str = distilled_overlay.as_deref().unwrap_or(DISTILLED_CFG);
    let distilled_loaded = match toml::from_str(distilled_src) {'''

# ---------- lib ----------

SIG_ANCHOR = "const MT_SUPPRESS_WEIGHT: i32 = -50_000;"

SIG_NEW = '''const MT_SUPPRESS_WEIGHT: i32 = -50_000;

// ★ ci_patch24：上次 init 用的 overlay 配置指纹（0 = 从未用 overlay）
static MT_CFG_DIGEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);'''

NEED_OLD = '''    let need_init = !matsuri_bridge::ready()
        || MT_ID_KEY
            .lock()
            .map(|g| g.as_str() != key.as_str())
            .unwrap_or(true);'''

NEED_NEW = '''    // ★ ci_patch24：overlay 配置（matsuri_config.toml / distilled.toml）换过也要重建
    let cfg_digest = matsuri_bridge::config_digest();
    let cfg_changed =
        cfg_digest != 0 && cfg_digest != MT_CFG_DIGEST.load(std::sync::atomic::Ordering::Acquire);
    let need_init = !matsuri_bridge::ready()
        || cfg_changed
        || MT_ID_KEY
            .lock()
            .map(|g| g.as_str() != key.as_str())
            .unwrap_or(true);'''

STORE_OLD = '''    if need_init {
        match matsuri_bridge::init(identity.uma, &identity.cards, 61444) {
            Ok(()) => {
                if let Ok(mut g) = MT_ID_KEY.lock() {
                    *g = key;
                }
            }'''

STORE_NEW = '''    if need_init {
        match matsuri_bridge::init(identity.uma, &identity.cards, 61444) {
            Ok(()) => {
                if let Ok(mut g) = MT_ID_KEY.lock() {
                    *g = key;
                }
                // ★ ci_patch24：重建成功后记住这次的配置指纹（失败不记 → 下回合重试）
                MT_CFG_DIGEST.store(matsuri_bridge::config_digest(), std::sync::atomic::Ordering::Release);
            }'''


def _fail(msg: str) -> int:
    print(f"::error::ci_patch24: {msg}")
    return 1


def main() -> int:
    b = open(PATH_BRIDGE, encoding="utf-8").read()
    bb = len(b)
    if b.count(CONST_ANCHOR) != 1:
        return _fail(f"SEARCH_CFG_PATH anchor count={b.count(CONST_ANCHOR)}")
    b = b.replace(CONST_ANCHOR, CONST_NEW, 1)
    if b.count(PARSE_OLD) != 1:
        return _fail(f"MatsuriConfig::parse anchor count={b.count(PARSE_OLD)}")
    b = b.replace(PARSE_OLD, PARSE_NEW, 1)
    if b.count(DIST_OLD) != 1:
        return _fail(f"distilled parse anchor count={b.count(DIST_OLD)}")
    b = b.replace(DIST_OLD, DIST_NEW, 1)
    open(PATH_BRIDGE, "w", encoding="utf-8").write(b)
    print(f"patched {PATH_BRIDGE}: {bb} -> {len(b)} bytes")

    s = open(PATH_LIB, encoding="utf-8").read()
    lb = len(s)
    if s.count(SIG_ANCHOR) != 1:
        return _fail(f"MT_SUPPRESS_WEIGHT anchor count={s.count(SIG_ANCHOR)}")
    s = s.replace(SIG_ANCHOR, SIG_NEW, 1)
    n_need = s.count(NEED_OLD)
    if n_need < 1:
        return _fail(f"need_init anchor count={n_need}")
    s = s.replace(NEED_OLD, NEED_NEW)
    print(f"  need_init blocks: {n_need}")
    n_store = s.count(STORE_OLD)
    if n_store < 1:
        return _fail(f"init-ok anchor count={n_store}")
    s = s.replace(STORE_OLD, STORE_NEW)
    print(f"  init-ok blocks: {n_store}")
    open(PATH_LIB, "w", encoding="utf-8").write(s)
    print(f"patched {PATH_LIB}: {lb} -> {len(s)} bytes")

    for needle in ("pub fn config_digest", "MATSURI_CFG_OVERRIDE", "distilled_overlay"):
        c = sum(1 for line in b.splitlines() if needle in line)
        print(f"  bridge {needle}: {c}")
        if c == 0:
            return _fail(f"bridge 补丁后仍缺 {needle}")
    for needle in ("MT_CFG_DIGEST", "cfg_changed"):
        c = sum(1 for line in s.splitlines() if needle in line)
        print(f"  lib {needle}: {c}")
        if c == 0:
            return _fail(f"lib 补丁后仍缺 {needle}")

    print("ci_patch24: all anchors ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())