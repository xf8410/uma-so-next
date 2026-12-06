#!/usr/bin/env python3
"""Stage the pinned Matsuri revision, then fill missing Android master data.

⚠️ 这里**不再自己 checkout**。

旧版把上游 rev 写死在脚本里（753b9d6），每次跑都 `git checkout` 回去 ——
workflow 上一步刚按 `MATSURI_REV` 拉好的新版本会被它无声退回旧版，
于是构建全绿、产物里却是旧引擎（3.32.0 第一次构建就是这么翻车的）。

现在只做校验：HEAD 必须等于 workflow 传进来的 `MATSURI_REV`，不等就直接失败。
"""
import json
import os
import shutil
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent / 'vendor' / 'matsuri'
DATA = HERE.parent / 'vendor' / 'gamedata'

# 本地手跑时的兜底值；CI 用 env 覆盖。改这里之前先改 workflow 的 MATSURI_REV。
DEFAULT_PIN = '2ea4fecea772ca3f439fab07231ca7130baad5c3'
PIN = os.environ.get('MATSURI_REV', DEFAULT_PIN)


def git(*args):
    return subprocess.check_output(['git', '-C', str(ROOT), *args], text=True).strip()


def main():
    head = git('rev-parse', 'HEAD')
    if head != PIN:
        raise RuntimeError(
            f'vendor/matsuri HEAD={head}，期望 {PIN}。'
            '请先跑 workflow 的 "vendor matsuri + engine" 步骤（或手动 fetch 该 sha），'
            '不要在数据补丁里偷偷切换版本。'
        )

    recorded_sub = git('rev-parse', 'HEAD:umaai_next')
    try:
        sub_head = git('-C', 'umaai_next', 'rev-parse', 'HEAD')
    except subprocess.CalledProcessError:
        sub_head = ''
    if sub_head != recorded_sub:
        raise RuntimeError(
            f'vendor/matsuri/umaai_next HEAD={sub_head or "(缺失)"}，'
            f'期望子模块记录的 {recorded_sub}。'
        )
    print('Android Matsuri:', head)
    print('umaai_next     :', sub_head)

    for name in ('constants.json', 'umaDB.json', 'cardDB.json', 'events.json', 'text_data_dict.json', 'manifest.json'):
        src = ROOT / 'data' / name
        if not src.is_file() or not src.stat().st_size:
            src = ROOT / 'umaai_next' / 'gamedata' / name
        if not src.is_file() or not src.stat().st_size:
            raise ValueError(f'empty {src}')
        shutil.copyfile(src, DATA / name)

    extra = json.loads((HERE / 'extra_gamedata.json').read_text(encoding='utf-8'))
    for name, section in [('cardDB.json', 'cards'), ('text_data_dict.json', 'text_data_6')]:
        path = DATA / name
        obj = json.loads(path.read_text(encoding='utf-8'))
        dest = obj if section == 'cards' else obj.setdefault('6', {})
        for key, value in extra.get(section, {}).items():
            dest.setdefault(key, value)
        if section == 'cards' and '30323' not in dest:
            raise ValueError('card 30323 missing')
        path.write_text(json.dumps(obj, ensure_ascii=False), encoding='utf-8')


if __name__ == '__main__':
    main()
