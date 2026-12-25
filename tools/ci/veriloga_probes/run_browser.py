"""Run after cargo build -p rspice-veriloga --lib --locked --features wasm-jit --target wasm32-unknown-unknown.

Use an isolated CARGO_TARGET_DIR. Pass the absolute path to a Chromium headless shell.
The compiler, dispatch path and emitted modules run inside Chromium. The minimal
bridge counts import calls, so elapsed times include tracing overhead.
"""
import http.server
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading
from functools import partial

HERE = Path(__file__).resolve().parent
TARGET = Path(os.environ["CARGO_TARGET_DIR"]).resolve()
DEPS = TARGET / "wasm32-unknown-unknown" / "debug" / "deps"


def library(name):
    candidates = list(DEPS.glob(f"lib{name}-*.rlib"))
    if len(candidates) != 1:
        raise ValueError(f"Expected one {name} in {DEPS}, got {candidates}")
    return f"{name}={candidates[0]}"


def main():
    os.environ.update(CARGO_PKG_NAME="browser", CARGO_PKG_VERSION="0.1.0", CARGO_MANIFEST_DIR=str(HERE))
    with tempfile.TemporaryDirectory(dir=TARGET) as temp:
        output = Path(temp)
        raw = output / "raw.wasm"
        subprocess.run([
            "rustc", "--edition", "2024", "--crate-type", "cdylib",
            "--target", "wasm32-unknown-unknown", "-C", "link-arg=-zstack-size=8388608",
            "-L", f"dependency={TARGET / 'debug' / 'deps'}",
            "-L", f"dependency={DEPS}", "--extern", library("rspice_veriloga"),
            "--extern", library("wasm_bindgen"), str(HERE / "browser.rs"), "-o", str(raw),
        ], check=True)
        subprocess.run(["wasm-bindgen", "--target", "web", "--out-name", "probe",
                        "--out-dir", temp, str(raw)], check=True)
        shutil.copy(HERE / "browser.html", output / "index.html")
        with http.server.ThreadingHTTPServer(
                ("127.0.0.1", 0), partial(http.server.SimpleHTTPRequestHandler, directory=temp)) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                result = subprocess.run([
                    sys.argv[1], "--headless", "--disable-gpu", "--no-first-run",
                    "--enable-features=WebAssemblyUnlimitedSyncCompilation",
                    "--dump-dom", f"http://127.0.0.1:{server.server_port}/",
                ], capture_output=True, text=True, timeout=180, check=True)
            finally:
                server.shutdown()
        body = re.search("<body>(.*)</body>", result.stdout, re.S)
        if not body or not body[1].startswith("["):
            raise RuntimeError(result.stdout[:1000] + result.stderr[:1000])
        print(body[1])
        if any(sample["requests"] for sample in json.loads(body[1])[1:]):
            raise RuntimeError("Warmed stamps unexpectedly requested Rust allocations")


if __name__ == "__main__":
    main()
