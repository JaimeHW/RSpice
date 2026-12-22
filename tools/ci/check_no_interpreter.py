#!/usr/bin/env python3
"""Fail when a build with the JIT ran anything on an interpreter.

The `vm-census` feature counts every interpreter evaluation, and each test
process appends its table to the file RSPICE_VM_CENSUS names. Constants folded
while a source compiles ("compile: ...") are the only ones a JIT build has.
Library unit tests are left out: they run the interpreters on purpose, as the
reference the compiled code is held to. So is a call that a test file makes
itself, which the census places in that file.
"""

import re
import sys
from pathlib import Path


def interpreted(census):
    """The rows of runtime evaluations, each after its process's name."""
    processes, rows, name = 0, [], ""
    for line in census.splitlines():
        if header := re.match(r"== vm census: .* \((.*)\)$", line):
            name = re.split(r"[/\\]", header[1])[-1]
            processes += 1
        elif (re.match(r" *\d+  (?!compile: )", line) and not name.startswith("rspice_core")
              and not re.search(r"[/\\]tests[/\\]\S+\.rs:\d+:", line)):
            rows.append(f"{name}: {' '.join(line.split())}")
    if not processes:
        raise ValueError("no test process recorded a census")
    return rows


if __name__ == "__main__":
    found = interpreted(Path(sys.argv[1]).read_text(encoding="utf-8"))
    print(*found, sep="\n")
    sys.exit(f"{len(found)} places ran an interpreter in a build with the JIT" if found else 0)
