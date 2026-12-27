#!/usr/bin/env python3
"""Print the messages of Rust sources as C, for versions of xgettext that do not know Rust.

Finds `tr("…")`, `trf("…", …)` and `trn("one", "many", …)` with literal strings. Any other argument is an error,
because it would silently stay untranslated.
"""
import re
import sys

STRING = r'"((?:[^"\\]|\\.)*)"'
CALL = re.compile(rf'(?<![\w.])(tr|trf|trn)\(\s*(?:{STRING}(?:\s*,\s*{STRING})?)?', re.S)


def literal(text):
    # A backslash at the end of a line swallows the indentation of the next one.
    return '"' + re.sub(r"\\\n\s*", "", text).replace("\n", "\\n") + '"'


failed = False
for path in sys.argv[1:]:
    with open(path, encoding="utf-8") as file:
        source = file.read()
    for call in CALL.finditer(source):
        number = source.count("\n", 0, call.start()) + 1
        line = source.splitlines()[number - 1]
        name, one, many = call.groups()
        if re.search(r"\bfn $", source[:call.start()]) or line.lstrip().startswith("//"):
            continue
        if one is None or (name == "trn" and many is None):
            print(f"{path}:{number}: not a literal: {line.strip()}", file=sys.stderr)
            failed = True
            continue
        print(f'#line {number} "{path}"')
        print("/* xgettext:no-c-format */")
        print(f"ngettext({literal(one)}, {literal(many)}, n);" if name == "trn" else f"gettext({literal(one)});")
sys.exit(failed)
