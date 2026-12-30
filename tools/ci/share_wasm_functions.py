#!/usr/bin/env python3
"""Leave one copy of each function that a browser module repeats.

Generic code and generated device models compile to many equal functions, and
the linker keeps every copy. Binaryen's wasm-opt (version 130) takes them out
without changing what the remaining code computes. Run this between
wasm-bindgen and pack_wasm.py, for CI's images and for the site's.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import shutil
import subprocess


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
    subprocess.run(
        [
            program,
            str(module),
            "-o",
            str(module),
            *(f"--enable-{feature}" for feature in features),
            # Functions become equal once those they call are one: look until none do.
            "--shrink-level=1",
            "--strip-debug",
            "--duplicate-function-elimination",
            *(["--merge-similar-functions"] if similar else []),
            "--dce",
            "--remove-unused-module-elements",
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
