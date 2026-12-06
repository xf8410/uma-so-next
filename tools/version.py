#!/usr/bin/env python3
"""版本号单一来源工具。

规则（本仓唯一约定）：
    版本号只在 hachimi_ura_plugin/Cargo.toml 的 `version` 字段定义一次。
    其他任何地方都不许再写字面量，要么读它，要么由本脚本同步。

用法：
    python3 tools/version.py get                 # 打印当前版本
    python3 tools/version.py bump patch|minor|major
    python3 tools/version.py set 3.31.0
    python3 tools/version.py check               # CI 门禁：不一致就退出 1

bump/set 会同步：
    - hachimi_ura_plugin/Cargo.toml         （权威源）
    - README.md 的 `当前版本：**x.y.z**`     （人读入口）

check 会校验：
    1. Cargo.toml 版本符合 semver
    2. README 标记行与 Cargo.toml 一致
    3. build.rs / workflow / unified 脚本里没有残留的版本字面量
    4. 若 HEAD 上有 v* tag，tag 必须等于 v<version>
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = ROOT / "hachimi_ura_plugin" / "Cargo.toml"
README = ROOT / "README.md"
SEMVER = re.compile(r"^\d+\.\d+\.\d+$")

# 只扫“活”文件；docs/ 与 cdn/ 是历史记录，里面的旧版本号是事实，不改。
LIVE_NO_LITERAL = [
    ROOT / "hachimi_ura_plugin" / "build.rs",
    ROOT / ".github" / "workflows" / "build-so.yml",
]
# 只扫会进构建链的补丁脚本；port_festa/merge_chain 等一次性迁移工具里的
# 旧版本号是历史坐标，不在此列。
LIVE_NO_LITERAL_GLOB = ["unified/ci_patch*.py"]


def fail(msg: str) -> None:
    print(f"version check FAILED: {msg}", file=sys.stderr)
    sys.exit(1)


def read_version() -> str:
    text = CARGO.read_text(encoding="utf-8")
    m = re.search(r'(?m)^version = "([^"]+)"', text)
    if not m:
        fail(f"{CARGO} 里找不到 version 字段")
    return m.group(1)


def write_version(new: str) -> None:
    text = CARGO.read_text(encoding="utf-8")
    text, n = re.subn(r'(?m)^version = "[^"]+"', f'version = "{new}"', text, count=1)
    if n != 1:
        fail("Cargo.toml version 行替换失败")
    CARGO.write_text(text, encoding="utf-8")

    if README.exists():
        rtext = README.read_text(encoding="utf-8")
        rtext, rn = re.subn(r"(当前版本：\**)[0-9]+\.[0-9]+\.[0-9]+", rf"\g<1>{new}", rtext)
        if rn:
            README.write_text(rtext, encoding="utf-8")
        else:
            print("warn: README 里没有 `当前版本：**x.y.z**` 标记行，未同步", file=sys.stderr)


def bump(kind: str) -> str:
    cur = read_version()
    major, minor, patch = (int(x) for x in cur.split("."))
    if kind == "major":
        major, minor, patch = major + 1, 0, 0
    elif kind == "minor":
        minor, patch = minor + 1, 0
    elif kind == "patch":
        patch += 1
    else:
        fail(f"未知的升级类型 {kind}（只接受 patch/minor/major）")
    return f"{major}.{minor}.{patch}"


def check() -> None:
    cur = read_version()
    if not SEMVER.match(cur):
        fail(f"Cargo.toml 的 version 不是 x.y.z：{cur}")

    # 只认当前主版本系列的字面量，避免把游戏版本 2.33.2、crate 版本 0.31 误判。
    major = cur.split(".")[0]
    literal = re.compile(rf"(?<![\d.]){major}\.\d+\.\d+(?![\d.])")

    if README.exists():
        m = re.search(r"当前版本：\**([0-9]+\.[0-9]+\.[0-9]+)", README.read_text(encoding="utf-8"))
        if not m:
            fail("README 缺少 `当前版本：**x.y.z**` 标记行")
        if m.group(1) != cur:
            fail(f"README 写的是 {m.group(1)}，Cargo.toml 是 {cur}")

    targets = list(LIVE_NO_LITERAL)
    for pat in LIVE_NO_LITERAL_GLOB:
        targets.extend(sorted(ROOT.glob(pat)))
    for path in targets:
        if not path.exists():
            continue
        for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if "version-literal-ok" in line:
                continue
            for hit in literal.findall(line):
                fail(f"{path.relative_to(ROOT)}:{lineno} 硬编码了版本 {hit}；请改读 Cargo.toml")

    # tag 校验只在 CI 的 tag 触发下有意义，本地无 tag 时跳过。
    try:
        tag = subprocess.run(
            ["git", "describe", "--tags", "--exact-match", "HEAD"],
            cwd=ROOT, capture_output=True, text=True, check=False,
        ).stdout.strip()
    except OSError:
        tag = ""
    if tag.startswith("v") and tag != f"v{cur}":
        fail(f"tag {tag} 与 Cargo.toml 版本 {cur} 不一致")

    print(f"version check OK: {cur}" + (f" (tag {tag})" if tag else ""))


def main() -> None:
    if len(sys.argv) < 2:
        print(__doc__)
        sys.exit(2)
    cmd = sys.argv[1]
    if cmd == "get":
        print(read_version())
    elif cmd == "bump":
        if len(sys.argv) != 3:
            fail("用法：version.py bump patch|minor|major")
        new = bump(sys.argv[2])
        write_version(new)
        print(new)
    elif cmd == "set":
        if len(sys.argv) != 3 or not SEMVER.match(sys.argv[2]):
            fail("用法：version.py set x.y.z")
        write_version(sys.argv[2])
        print(sys.argv[2])
    elif cmd == "check":
        check()
    else:
        print(__doc__)
        sys.exit(2)


if __name__ == "__main__":
    main()
