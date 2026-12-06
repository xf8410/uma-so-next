#!/usr/bin/env python3
"""Attach native helper modules and execute the ordered Android patch chain."""
import runpy
import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / 'src' / 'lib.rs'
MODS = ['signal_guard', 'ffi_guard', 'inflight', 'hook_registry', 'layout']
ANCHOR = 'mod ui_rename;\n'
CHAIN = tuple('ci_patch%d.py' % i for i in range(27, 37)) + ('ci_turn_journal.py',)


def main():
    src = LIB.read_text(encoding='utf-8')
    for name in MODS:
        if not (LIB.parent / (name + '.rs')).is_file():
            raise ValueError('missing module: ' + name)
    if 'mod signal_guard;' not in src:
        if src.count(ANCHOR) != 1:
            raise ValueError('missing or ambiguous module anchor')
        src = src.replace(ANCHOR, ANCHOR + ''.join('mod %s;\n' % m for m in MODS), 1)
        LIB.write_text(src, encoding='utf-8')
    for name in CHAIN:
        try:
            runpy.run_path(str(LIB.parent.parent / name), run_name='__main__')
        except SystemExit as e:
            if e.code not in (0, None):
                raise
    return 0


if __name__ == '__main__':
    sys.exit(main())