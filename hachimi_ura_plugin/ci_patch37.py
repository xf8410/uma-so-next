#!/usr/bin/env python3
import os
import re
import stat
import sys
import tempfile
from pathlib import Path


ERROR = "::error::ci_patch37:"
WARNING = "::warning::ci_patch37:"
SITE = "/* ci_patch37: use install result */"
GUARD = """            // ci_patch37: preserve the last installation result
            if status.starts_with("resolved@")
                && (e.1.starts_with("hooked@") || e.1 == "failed:interceptor")
            {
                return;
            }
"""
SETTER = """fn set_hook_status(name: &str, status: &str) {
    hook_log(&format!("hook[{}] = {}", name, status));
    if let Ok(mut g) = HOOK_STATUS.lock() {
        if let Some(e) = g.iter_mut().find(|(n, _)| n == name) {
            e.1 = status.to_string();
        } else {
            g.push((name.to_string(), status.to_string()));
        }
    }
}"""
LOG = '    hook_log(&format!("hook[{}] = {}", name, status));\n'
PATCHED_SETTER = (
    SETTER.replace(LOG, "")
    .replace("            e.1 =", GUARD + "            e.1 =")[:-1]
    + LOG
    + "}"
)

# Token offsets let us preserve the original hook arguments and ignore examples
# in comments and literals. Whitespace and comments are not significant tokens.
TOKEN = re.compile(
    r'(?P<skip>\s+|//[^\n]*)|(?P<block>/\*)|'
    r'(?P<raw>(?:br|cr|r)(?P<hashes>\#*)")|'
    r'(?P<string>(?:b|c)?"(?:\\.|[^"\\])*")|'
    r"""(?:b)?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'|"""
    r'(?:r\#)?\w+|.',
    re.DOTALL,
)
COMMENT_EDGE = re.compile(r"/\*|\*/")
IDENT = re.compile(r"(?:r#)?[A-Za-z_]\w*\Z")
PAIRS = {"(": ")", "[": "]", "{": "}"}


def tokenize(source):
    words, starts, ends = [], [], []
    i = 0
    while i < len(source):
        m = TOKEN.match(source, i)
        end = m.end()
        if m.group("block"):
            depth = 1
            while depth:
                edge = COMMENT_EDGE.search(source, end)
                if edge is None:
                    raise ValueError("unterminated Rust block comment")
                depth += 1 if edge.group() == "/*" else -1
                end = edge.end()
        elif not m.group("skip"):
            if m.group("raw"):
                terminator = '"' + m.group("hashes")
                closing = source.find(terminator, end)
                if closing < 0:
                    raise ValueError("unterminated Rust raw string")
                end = closing + len(terminator)
            words.append(source[i:end])
            starts.append(i)
            ends.append(end)
        i = end
    return words, starts, ends


def arguments(words, opening):
    if words[opening:opening + 1] != ["("]:
        raise ValueError("expected call parentheses")
    stack, args = [], []
    start = opening + 1
    for j in range(start, len(words)):
        token = words[j]
        if token in PAIRS:
            stack.append(PAIRS[token])
        elif token in (")", "]", "}"):
            if not stack and token == ")":
                if start != j:
                    args.append((start, j))
                return args, j
            if not stack or stack.pop() != token:
                break
        elif token == "," and not stack:
            args.append((start, j))
            start = j + 1
    raise ValueError("unbalanced call delimiters")


def transform(source):
    words, starts, ends = tokenize(source)
    edits = []
    setters = [i for i in range(len(words))
               if words[i:i + 2] == ["fn", "set_hook_status"]]
    if len(setters) != 1:
        raise ValueError(f"expected one set_hook_status definition, found {len(setters)}")
    pos = starts[setters[0]]
    if source.startswith(SETTER, pos):
        edits.append((pos, pos + len(SETTER), PATCHED_SETTER))
    elif not source.startswith(PATCHED_SETTER, pos):
        raise ValueError("unexpected set_hook_status body; no changes written")

    for i, word in enumerate(words):
        if word != "install_hook_safe" or words[i + 1:i + 2] != ["("]:
            continue
        if i and words[i - 1] == "fn":
            continue
        if i and words[i - 1] == "if" and source[ends[i - 1]:starts[i]].strip() == SITE:
            continue
        try:
            if not i or words[i - 1] not in ("{", "}", ";"):
                raise ValueError("installation is not a standalone statement")
            hook, close = arguments(words, i + 1)
            if len(hook) != 4 or words[close + 1:close + 4] != [";", "set_hook_status", "("]:
                raise ValueError("no immediately paired status statement")
            status, last = arguments(words, close + 3)
            if len(status) != 2 or words[last + 1:last + 2] != [";"]:
                raise ValueError("unexpected status statement")
            a, b = status[0]
            if b != a + 1 or not words[a].startswith('"'):
                raise ValueError("diagnostic key is not a string literal")
            key = words[a]
            a, b = status[1]
            fmt = words[a:b]
            if fmt[:4] != ["&", "format", "!", "("]:
                raise ValueError("status is not a format expression")
            fields, end = arguments(words, a + 3)
            if len(fields) != 2 or end != b - 1:
                raise ValueError("unexpected format arguments")
            p, q = fields[0]
            addr = words[slice(*fields[1])]
            if words[p:q] != ['"resolved@0x{:x}"']:
                raise ValueError("status is not resolved@0x{:x}")
            if len(addr) != 1 or not IDENT.fullmatch(addr[0]) or addr != words[slice(*hook[1])]:
                raise ValueError("cannot verify that both statements use the same address")

            # Branch on the original bool, using the actual diagnostic key at
            # this site. No global name mapping or hook-body rewrite is needed.
            edits.extend([
                (starts[i], starts[i], "if " + SITE + " "),
                (starts[close + 1], ends[close + 1], " {"),
                (starts[p], ends[p], '"hooked@0x{:x}"'),
                (ends[last + 1], ends[last + 1],
                 ' } else { set_hook_status(' + key + ', "failed:interceptor"); }'),
            ])
        except ValueError as exc:
            line = source.count("\n", 0, starts[i]) + 1
            print(f"{WARNING} src/lib.rs:{line}: {exc}; skipped", file=sys.stderr)

    for start, stop, replacement in sorted(edits, reverse=True):
        source = source[:start] + replacement + source[stop:]
    return source


def main():
    target = Path(__file__).resolve().parent / "src" / "lib.rs"
    tmp = None
    try:
        original = target.read_bytes()
        crlf = b"\r\n" in original
        if crlf and b"\n" in original.replace(b"\r\n", b""):
            raise ValueError("mixed line endings; no changes written")
        source = original.decode("utf-8").replace("\r\n", "\n")
        patched = transform(source)
        if patched != source:
            data = (patched.replace("\n", "\r\n") if crlf else patched).encode("utf-8")
            with tempfile.NamedTemporaryFile(dir=target.parent, delete=False) as out:
                tmp = Path(out.name)
                out.write(data)
            tmp.chmod(stat.S_IMODE(target.stat().st_mode))
            os.replace(tmp, target)
            tmp = None
        return 0
    except (OSError, ValueError) as exc:
        print(f"{ERROR} {target}: {exc}", file=sys.stderr)
        return 1
    finally:
        if tmp is not None:
            try:
                tmp.unlink()
            except OSError as exc:
                print(f"{WARNING} cannot remove {tmp}: {exc}", file=sys.stderr)


if __name__ == "__main__":
    sys.exit(main())