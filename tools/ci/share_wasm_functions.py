#!/usr/bin/env python3
"""Leave one copy of each function that a browser module repeats.

Generic code and generated device models compile to many equal functions, and
the linker keeps every copy. Binaryen's wasm-opt (version 130) takes them out
without changing what the remaining code computes. Run this between
wasm-bindgen and pack_wasm.py, for CI's images and for the site's.
"""

from __future__ import annotations

import argparse
import io
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


# What the compiler and wasm-bindgen write into the modules.
FEATURES = (
    "mutable-globals",
    "sign-ext",
    "bulk-memory",
    "nontrapping-float-to-int",
    "simd",
    "multivalue",
    "reference-types",
)


def read_u32(stream) -> int:
    """Read a WebAssembly unsigned LEB128 integer."""
    value = 0
    for shift in range(0, 35, 7):
        byte = stream.read(1)
        if not byte:
            raise ValueError("Truncated WebAssembly integer")
        value |= (byte[0] & 127) << shift
        if byte[0] < 128 and value < 1 << 32:
            return value
    raise ValueError("Invalid WebAssembly integer")


def u32(value: int) -> bytes:
    if value < 128:
        return bytes([value])
    return bytes([128 | (value & 127)]) + u32(value >> 7)


def read_block(stream) -> bytes:
    length = read_u32(stream)
    data = stream.read(length)
    if len(data) != length:
        raise ValueError("Truncated WebAssembly block")
    return data


def block(data: bytes) -> bytes:
    return u32(len(data)) + data


def name_by_body(module: Path, output: Path) -> None:
    """Give the UI's functions temporary names in bytewise order of their bodies.

    Deflate can reuse bytes only within a 32 KiB window. Adjacent functions
    with a common prefix give it much more to reuse. Only the debug names
    change here. Binaryen does the actual reordering, including updating all
    references, then strips the names.
    """
    with module.open("rb") as source, output.open("wb") as target:
        header = source.read(8)
        if header != b"\0asm\x01\0\0\0":
            raise ValueError("Expected a WebAssembly module")
        target.write(header)
        imported = 0
        name_section = b""
        while tag := source.read(1):
            data = read_block(source)
            section = io.BytesIO(data)
            if tag == b"\0" and read_block(section) == b"name":
                continue
            if tag == b"\x02":
                # wasm-bindgen's UI imports only functions. Their indices
                # precede the functions defined in the code section.
                imported = read_u32(section)
                for _ in range(imported):
                    read_block(section)  # module
                    read_block(section)  # field
                    if section.read(1) != b"\0":
                        raise ValueError("Expected only function imports in the browser UI")
                    read_u32(section)  # type index
            if tag == b"\x0a":
                count = read_u32(section)
                bodies = [read_block(section) for _ in range(count)]
                names = [b""] * count
                for rank, index in enumerate(sorted(range(count), key=bodies.__getitem__)):
                    names[index] = u32(imported + index) + block(f"f{rank:08d}".encode("ascii"))
                # A custom "name" section with just the function names subsection.
                functions = u32(count) + b"".join(names)
                name_section = b"\0" + block(block(b"name") + b"\x01" + block(functions))
            target.write(tag + block(data))
        target.write(name_section)


def share_functions(module: Path, *, similar: bool = False) -> None:
    """Rewrite `module` with one copy of each repeated function.

    With `similar`, functions that differ only in constants or in what they
    call also become one, which takes those as arguments. That saves far more
    in generated device code, but costs an indirect call each time, and needs
    a browser with typed function references and tail calls.
    """
    program = shutil.which("wasm-opt")
    if program is None:
        raise RuntimeError("Binaryen's wasm-opt shares the browser modules' functions; put version 130 on PATH")
    features = FEATURES + (("gc", "tail-call") if similar else ())
    with tempfile.TemporaryDirectory() as scratch:
        source = module
        if not similar:
            source = Path(scratch) / "named.wasm"
            name_by_body(module, source)
        subprocess.run(
            [
                program,
                str(source),
                "-o",
                str(module),
                *(f"--enable-{feature}" for feature in features),
                # Functions become equal once those they call are one: look until none do.
                "--shrink-level=1",
                "--duplicate-function-elimination",
                *(["--merge-similar-functions"] if similar else []),
                "--dce",
                "--remove-unused-module-elements",
                *([] if similar else ["--reorder-functions-by-name"]),
                "--strip-debug",
            ],
            # Each of its threads holds functions of its own in memory.
            env={**os.environ, "BINARYEN_CORES": "1"},
            check=True,
        )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("module", type=Path)
    parser.add_argument("--similar", action="store_true", help="also share functions that differ only in constants")
    args = parser.parse_args()
    before = args.module.stat().st_size
    share_functions(args.module, similar=args.similar)
    print(f"{args.module.name}: {before} -> {args.module.stat().st_size} bytes")


if __name__ == "__main__":
    main()
