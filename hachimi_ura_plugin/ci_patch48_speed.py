#!/usr/bin/env python3
"""加速接线: 每个 rng_consumption_probe::install(); 后装 speed hooks(once守卫,默认关)。"""
import sys, pathlib
SRC=pathlib.Path("src/lib.rs"); text=SRC.read_text(encoding="utf-8",errors="surrogateescape")
if "ura_speed_v1" not in text:
    anchor="rng_consumption_probe::install();"
    if anchor not in text: sys.exit("anchor not found rng install")
    text=text.replace(anchor, anchor+"\n                install_speed_hooks_once(); // ura_speed_v1")
    # on_game_initialized 路径缩进不同,上面 replace 已覆盖全部出现
    SRC.write_text(text,encoding="utf-8",errors="surrogateescape")
    print("ci_patch48_speed ok")
else:
    print("ci_patch48_speed already")
