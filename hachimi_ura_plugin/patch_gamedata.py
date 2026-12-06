#!/usr/bin/env python3
"""Stage the pinned Matsuri revision, then fill missing Android master data."""
import json
from pathlib import Path
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent / 'vendor' / 'matsuri'
DATA = HERE.parent / 'vendor' / 'gamedata'
PIN = '753b9d6ed5b8be133f4aaf5dbcd704f4e4610ad9'


def git(*args):
    return subprocess.check_output(['git', '-C', str(ROOT), *args], text=True).strip()


def main():
    if git('rev-parse', 'HEAD') != PIN:
        git('fetch', '--depth=1', 'origin', PIN)
        git('checkout', '--detach', PIN)
    git('submodule', 'update', '--init', '--depth=1', 'umaai_next')
    if git('rev-parse', 'HEAD') != PIN or git('-C', 'umaai_next', 'rev-parse', 'HEAD') != git('rev-parse', 'HEAD:umaai_next'):
        raise RuntimeError('unexpected Matsuri or engine checkout')
    print('Android Matsuri:', PIN)
    for name in ('constants.json', 'umaDB.json', 'cardDB.json', 'events.json', 'text_data_dict.json', 'manifest.json'):
        src = ROOT / 'data' / name
        if not src.is_file() or not src.stat().st_size:
            src = ROOT / 'umaai_next' / 'gamedata' / name
        if not src.stat().st_size:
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