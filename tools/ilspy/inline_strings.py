"""Collect obfuscated string ids from decompiled C#, or inline decrypted ones.

Usage:
    python3 -I tools/ilspy/inline_strings.py ids <src_dir> <ids.txt>
    python3 -I tools/ilspy/inline_strings.py inline <src_dir> <strings.tsv> <out_dir>

`ids` writes every distinct id used as `_E1EF._E070(<id>)`. `inline`
copies the tree to <out_dir> replacing each call with the decrypted C#
string literal (output stays under re-cache/).
"""

import base64
import os
import re
import sys

CALL = re.compile(r"_E1EF\._E070\((\d+)\)")


def walk(src):
    for root, _, files in os.walk(src):
        for f in files:
            if f.endswith(".cs"):
                yield os.path.join(root, f)


def cmd_ids(src, out):
    ids = set()
    for p in walk(src):
        with open(p, encoding="utf-8") as fh:
            ids.update(int(m) for m in CALL.findall(fh.read()))
    with open(out, "w") as fh:
        fh.write("\n".join(str(i) for i in sorted(ids)) + "\n")
    print(f"{len(ids)} ids")


def literal(s):
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"').replace("\r", "\\r").replace("\n", "\\n").replace("\t", "\\t") + '"'


def cmd_inline(src, tsv, out):
    table = {}
    with open(tsv, encoding="utf-8") as fh:
        for line in fh:
            line = line.rstrip("\r\n")
            if "\t" not in line:
                continue
            i, v = line.split("\t", 1)
            if not v.startswith("!"):
                table[int(i)] = base64.b64decode(v).decode("utf-8", "replace")
    n = 0
    for p in walk(src):
        rel = os.path.relpath(p, src)
        with open(p, encoding="utf-8") as fh:
            text = fh.read()
        text, k = CALL.subn(lambda m: literal(table[int(m.group(1))]) if int(m.group(1)) in table else m.group(0), text)
        n += k
        dst = os.path.join(out, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        with open(dst, "w", encoding="utf-8") as fh:
            fh.write(text)
    print(f"inlined {n} calls ({len(table)} strings)")


if __name__ == "__main__":
    if len(sys.argv) >= 4 and sys.argv[1] == "ids":
        cmd_ids(sys.argv[2], sys.argv[3])
    elif len(sys.argv) >= 5 and sys.argv[1] == "inline":
        cmd_inline(sys.argv[2], sys.argv[3], sys.argv[4])
    else:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
