#!/usr/bin/env python3
"""Compress a browser module as rspice.app serves it.

7-Zip's deflate finds about 5 % that gzip -9 misses, and the page inflates it
with the same DecompressionStream.
"""

from __future__ import annotations

import argparse
import gzip
import os
from pathlib import Path
import shutil
import subprocess


def seven_zip() -> str:
    installed = Path(os.environ.get("ProgramFiles", "")) / "7-Zip" / "7z.exe"
    program = shutil.which("7z") or shutil.which("7zz") or shutil.which(installed)
    if program is None:
        raise RuntimeError("7-Zip compresses the browser modules; install it or put 7z on PATH")
    return program


def pack(module: bytes) -> bytes:
    """`module` as a gzip member that depends on nothing but its bytes."""
    member = subprocess.run(
        [seven_zip(), "a", "-tgzip", "-mx=9", "-mmt=2", "-si", "-so", "module"],
        input=module,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=True,
    ).stdout
    # Leave out the name and the time that 7-Zip writes.
    if member[:3] != b"\x1f\x8b\x08" or member[3] & ~0x08:
        raise RuntimeError("7-Zip wrote an unexpected gzip header")
    body = member.index(b"\0", 10) + 1 if member[3] else 10
    member = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff" + member[body:]
    if gzip.decompress(member) != module:
        raise RuntimeError("7-Zip's output does not inflate to the module")
    return member


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("module", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.write_bytes(pack(args.module.read_bytes()))


if __name__ == "__main__":
    main()
