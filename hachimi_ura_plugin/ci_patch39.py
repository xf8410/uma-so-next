#!/usr/bin/env python3
import argparse
import os
from pathlib import Path
import re
import stat
import sys
import tempfile


def report(level, message):
    text = str(message).replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
    print(f"::{level}::ci_patch39: {text}", flush=True)


WORKER = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^()\n]*\))?\s+)?(?:unsafe\s+)?"
                    r"fn\s+mt_start_worker\s*\(\s*\)\s*\{")
RECOMPUTE = re.compile(
    r"(?m)^[ \t]*(?:pub(?:\([^()\n]*\))?\s+)?unsafe\s+fn\s+mt_recompute\s*\("
    r"\s*peek_turn\s*:\s*i32\s*,\s*peek_epoch\s*:\s*i32\s*,"
    r"\s*peek_hash\s*:\s*u64\s*,?\s*\)\s*\{"
)
GATE = re.compile(
    r"(?m)^[ \t]*if\s+identity\s*\.\s*uma\s*==\s*0\s*\|\|\s*"
    r"identity\s*\.\s*cards\s*\.\s*len\s*\(\s*\)\s*!=\s*6\s*\{"
)
SPAWN = re.compile(r"\bspawn\s*\(\s*(?:move\s*)?\|\s*\|\s*(?:unsafe\s*)?\{")
LOOP = re.compile(r"(?m)^[ \t]*loop\s*\{")
NEXT_FN = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^()\n]*\))?\s+)?"
                     r"(?:unsafe\s+)?fn\s+[A-Za-z_]\w*")
IDLE = re.compile(
    r"(?m)^[ \t]*if\s+[^;{}\n]+\{(?=\s*"
    r"(?:(?:std::)?thread::)?sleep\s*\([^;{}]*\)\s*;\s*continue\s*;)"
)


def unique(text, pattern, label, start=0, end=None):
    matches = list(pattern.finditer(text, start, len(text) if end is None else end))
    report("warning", f"{label} matches={len(matches)}")
    return matches[0] if len(matches) == 1 else None


def counter_edit(text, match, name, newline):
    if match is None:
        return None
    marker = "// ci_patch39: " + name
    pos = match.end()
    if re.match(r"[ \t]*\r?\n[ \t]*" + re.escape(marker) + r"[ \t]*\r?$",
                text[pos:], re.MULTILINE):
        return None
    line_start = text.rfind("\n", 0, match.start()) + 1
    indent = re.match(r"[ \t]*", text[line_start:]).group() + "    "
    counter = "CI_PATCH39_" + name.upper()
    lines = [
        marker,
        f"static {counter}: ::std::sync::atomic::AtomicUsize =",
        "    ::std::sync::atomic::AtomicUsize::new(0);",
        f"{counter}.fetch_add(1, ::std::sync::atomic::Ordering::Relaxed);",
    ]
    addition = "".join(newline + indent + line for line in lines)
    if not text[pos:].startswith(("\n", "\r\n")):
        addition += newline + indent
    return pos, addition


def patch(text):
    newline = "\r\n" if "\r\n" in text else "\n"
    anchors = []
    worker = unique(text, WORKER, "mt_start_worker")
    if worker:
        following = NEXT_FN.search(text, worker.end())
        end = following.start() if following else len(text)
        closure = unique(text, SPAWN, "worker closure", worker.end(), end)
        if closure:
            anchors.append((closure, "worker_start"))
            loop = unique(text, LOOP, "worker loop", closure.end(), end)
            if loop:
                anchors.append((loop, "worker_loop"))
                idle = unique(text, IDLE, "idle branch", loop.end(), end)
                anchors.append((idle, "worker_idle"))

    signature = unique(text, RECOMPUTE, "mt_recompute [three arguments]")
    gate = unique(text, GATE, "identity gate [whole source]")
    if signature and gate:
        if gate.start() > signature.end():
            anchors.append((gate, "identity_not_ready"))
        else:
            report("warning", "identity gate precedes mt_recompute; skipping gate")

    edits = [counter_edit(text, match, name, newline) for match, name in anchors]
    for pos, addition in sorted((edit for edit in edits if edit), reverse=True):
        text = text[:pos] + addition + text[pos:]
    return text


def locate(root):
    candidates = []
    for parent, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if d not in {".git", "target", "node_modules"}]
        for name in files:
            if not name.endswith(".rs"):
                continue
            path = Path(parent, name)
            if path.is_symlink():
                continue
            data = path.read_bytes()
            if b"mt_start_worker" in data and b"mt_recompute" in data:
                text = data.decode("utf-8")
                if WORKER.search(text) or RECOMPUTE.search(text):
                    candidates.append(path)
    if len(candidates) != 1:
        report("warning", f"Rust source candidates={len(candidates)}; source left unchanged")
        return None
    return candidates[0]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("source", nargs="?", type=Path, default=Path("."))
    args = parser.parse_args()
    try:
        path = locate(args.source) if args.source.is_dir() else args.source
        if path is None:
            return 0
        path = path.resolve(strict=True)
        original = path.read_bytes().decode("utf-8")
        updated = patch(original)
        if updated == original:
            return 0
        mode = stat.S_IMODE(path.stat().st_mode)
        tmp = None
        try:
            with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as out:
                tmp = Path(out.name)
                out.write(updated.encode("utf-8"))
            tmp.chmod(mode)
            tmp.replace(path)
        finally:
            if tmp is not None and tmp.exists():
                tmp.unlink()
        return 0
    except (OSError, UnicodeError) as exc:
        report("error", exc)
        return 1


if __name__ == "__main__":
    sys.exit(main())