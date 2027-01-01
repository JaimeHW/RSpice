#!/usr/bin/env python3
"""Run the optimized browser WASM JIT solver gate in headless Chromium, Firefox or WebKit."""

from __future__ import annotations

import argparse
import functools
import http.server
import math
import pathlib
import re
import subprocess
import shutil
import tempfile
import threading
import urllib.parse

EXPECTED_STAMPS = 20000
# An independent release contract: changing the compiler ABI also requires
# reviewing the worker qualification expectations.
# ABI 10 integers, ABI 11 checked derivatives, ABI 12 product ratios,
# ABI 13 simulator queries, ABI 14 sums and ABI 15 integral derivatives
# are exercised by an independent secondary module against the actual worker.
# ABI 15 reviewed 2026-09-11 against 6ad3a073f, which added the site-aware
# integral derivative helpers: scalar opcode 480 and slice opcode 481.
# 2026-09-12: 2964cdc82 joined the site-aware time-derivative helper, scalar
# opcode 482, to that same ABI 15 helper set without a note of its own, and the
# fixture had never enumerated it. It does now, which is one more check.
# ABI 16 (2026-09-13) adds immutable evaluation inputs and grows the header
# from 168 to 176 bytes. ABI 17 adds checked SSA array-index opcode 3, tested
# with both tie directions, i64::MIN, non-finite, out-of-bounds and overflow.
# ABI 18 adds mixed delay actions (483/484); ABI 19 adds table derivative
# application (402). Reviewed against the pre-refactor 43d4d30c9 contract:
# the header, operand region and helper signatures are unchanged. These
# stateful actions must refuse the fixture's missing runtime session.
# ABI 20 adds discrete-value validation (341): a validity lane of exactly one
# and a finite value are required. The fixture checks preservation of signed
# zero and refusal of unavailable values, malformed validity and nonfinite
# values. Frame layout and helper signatures remain unchanged.
# ABI 21 adds second and third spline derivative actions (403 and 404).
# Both use the two operands of 402 and require a runtime session.
# ABI 22 adds the table grid slice (405), with its dimension and order.
# ABI 23 adds the SPICE expression functions from opcode 4096 on the unary,
# binary and slice entry points; an extended-range derivative that leaves
# the ordinary doubles reports status -3.
# ABI 24 adds the framed derivative slice (485). The integral payload
# includes a fourth operand for the column, within the existing frame.
# ABI 25 adds idtmod (operator 7) to 485. Six operands and the column
# fit the same frame. Check missing state and bounds, then prove that the
# fixture detects a worker which silently drops just this tangent.
# ABI 27 adds a remainder quotient and a scaled exponential tail.
# ABI 28 adds tangent products, comparisons and checked readbacks.
EXPECTED_WASM_JIT_ABI_VERSION = 28
EXPECTED_ABI_CHECKS = 92

# The page runs on a real clock, so the runner cannot bound it with
# --virtual-time-budget and read the DOM afterwards: a virtual clock reports a
# stamp cost of zero and races past the page's own timeout. It reports its
# verdict here instead, and this is how long the whole startup -- a 17 MB
# module fetched, compiled and instantiated, then two models compiled -- is
# allowed to take on a cold runner.
VERDICT_TIMEOUT_SECONDS = 180.0
VERDICT_PATH = "/rspice-qualification"

# Six to nine times what a stamp costs in each browser on a desktop PC: about
# 3 us in Chromium, 4 us in WebKit and 11 us in Firefox. Firefox alone read 8 to
# 27 us on hosted runners over four nights in which its cost on one PC did not
# change, so a tighter ceiling would measure the runner. This is for a stamp
# that became many times slower. It cannot see a capability bound through a
# JavaScript wrapper, which adds about a tenth; the worker takes those from the
# module's own exports, and the kernel probe refuses a model that stopped fusing.
MAX_NANOSECONDS_PER_STAMP = {"chromium": 25000.0, "webkit": 25000.0, "firefox": 100000.0}

VERDICT: dict[str, str] = {}
VERDICT_ARRIVED = threading.Event()


class QualificationHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, _format: str, *_args: object) -> None:
        pass

    def do_GET(self) -> None:  # noqa: N802 - http.server's spelling
        parsed = urllib.parse.urlparse(self.path)
        fixtures = {
            "/wasm-jit-qualification.html": pathlib.Path(__file__).resolve().with_name("wasm-jit-qualification.html"),
            "/wasm-jit-abi-probe.mjs": pathlib.Path(__file__).resolve().with_name("wasm_jit_abi_probe.mjs"),
        }
        if parsed.path in fixtures:
            source = fixtures[parsed.path]
            payload = source.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8" if source.suffix == ".html" else "text/javascript; charset=utf-8")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if parsed.path != VERDICT_PATH:
            super().do_GET()
            return
        VERDICT.update(
            {key: values[0] for key, values in urllib.parse.parse_qs(parsed.query).items()}
        )
        self.send_response(204)
        self.end_headers()
        VERDICT_ARRIVED.set()


def read_nanoseconds_per_stamp(reported: str | None) -> float:
    if reported is None:
        raise SystemExit("browser WASM JIT qualification reported no stamp timing")
    try:
        nanoseconds = float(reported)
    except ValueError as error:
        raise SystemExit("browser WASM JIT qualification reported an invalid stamp timing") from error
    if not math.isfinite(nanoseconds) or nanoseconds <= 0.0:
        raise SystemExit(
            "browser WASM JIT qualification reported a nonpositive or nonfinite stamp cost, which "
            "means the measurement did not run rather than that it was fast"
        )
    return nanoseconds


def find_chromium() -> str:
    for candidate in (
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "chrome",
    ):
        executable = shutil.which(candidate)
        if executable:
            return executable
    # CI runs this on Linux, but a gate is only useful if it can be reproduced
    # where the code is written, so the desktop install locations count too.
    for installed in (
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "C:/Program Files/Google/Chrome/Application/chrome.exe",
        "C:/Program Files (x86)/Google/Chrome/Application/chrome.exe",
    ):
        path = pathlib.Path(installed)
        if path.is_file():
            return str(path)
    raise SystemExit("Chrome/Chromium is required for the browser WASM JIT qualification")


def qualification_assets(worker: pathlib.Path) -> dict[str, pathlib.Path]:
    release = worker.parent.parent.name == "assets" and re.fullmatch(r"[0-9a-f]{64}", worker.parent.name)
    package = worker.parent if release else worker.parent / "pkg"
    return {
        "loader": worker.parent / "wasm-loader.js",
        "bindings": package / "rspice-ui-worker.js",
        "wasm": package / ("rspice-ui-worker_bg.wasm.gz" if release else "rspice-ui-worker_bg.wasm"),
    }


def qualification_worker(web_root: pathlib.Path, worker_path: str) -> pathlib.Path:
    web_root = web_root.resolve()
    worker = (web_root / worker_path).resolve()
    if not worker.is_relative_to(web_root):
        raise ValueError("qualification worker must stay inside the served tree")
    required = (worker, *qualification_assets(worker).values())
    missing = [str(path) for path in required if not path.is_file()]
    if missing:
        raise ValueError("browser WASM JIT qualification is missing: " + ", ".join(missing))
    return worker.relative_to(web_root)


def run_browser(engine: str, url: str) -> bool:
    if engine != "chromium":
        from playwright.sync_api import sync_playwright

        with sync_playwright() as playwright:
            with getattr(playwright, engine).launch() as browser:
                page = browser.new_page()
                page.goto(url)
                return VERDICT_ARRIVED.wait(timeout=VERDICT_TIMEOUT_SECONDS)

    # Chromium's children can write the profile back while it is being deleted;
    # the verdict comes from the worker, not from this scratch directory.
    with tempfile.TemporaryDirectory(
        prefix="rspice-wasm-jit-chrome-", ignore_cleanup_errors=True
    ) as profile:
        browser = subprocess.Popen(
            [
                find_chromium(),
                "--headless=new",
                "--no-sandbox",
                "--disable-gpu",
                "--disable-dev-shm-usage",
                "--disable-background-networking",
                "--disable-default-apps",
                "--disable-extensions",
                "--disable-sync",
                "--metrics-recording-only",
                "--mute-audio",
                "--no-first-run",
                f"--user-data-dir={profile}",
                url,
            ],
            stdout=subprocess.DEVNULL,
            # Nothing reads browser stderr while waiting for the verdict. An
            # unread pipe can fill and block Chromium before it sends one.
            stderr=subprocess.DEVNULL,
            text=True,
        )
        try:
            return VERDICT_ARRIVED.wait(timeout=VERDICT_TIMEOUT_SECONDS)
        finally:
            browser.terminate()
            try:
                browser.wait(timeout=15)
            except subprocess.TimeoutExpired:
                browser.kill()
                browser.wait()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--browser", choices=("chromium", "firefox", "webkit"), default="chromium",
        help="Firefox and WebKit use the nightly Playwright installation",
    )
    parser.add_argument(
        "--web-root",
        type=pathlib.Path,
        default=pathlib.Path("crates/rspice-app/web"),
    )
    parser.add_argument("--worker-path", default="simulation-worker.js",
                        help="worker relative to the served tree, including an immutable release directory")
    args = parser.parse_args()
    web_root = args.web_root.resolve()
    try:
        worker = qualification_worker(web_root, args.worker_path)
    except ValueError as error:
        raise SystemExit(str(error)) from error

    handler = functools.partial(QualificationHandler, directory=str(web_root))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    qualification_query = urllib.parse.urlencode(
        {"expectedAbi": EXPECTED_WASM_JIT_ABI_VERSION, "expectedAbiChecks": EXPECTED_ABI_CHECKS,
         "worker": "/" + worker.as_posix(),
         **{name: "/" + path.relative_to(web_root).as_posix()
            for name, path in qualification_assets(web_root / worker).items()}}
    )
    url = (
        f"http://127.0.0.1:{server.server_port}/wasm-jit-qualification.html"
        f"?{qualification_query}"
    )
    try:
        delivered = run_browser(args.browser, url)
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)

    if not delivered:
        raise SystemExit(
            "browser WASM JIT qualification reported no verdict within "
            f"{VERDICT_TIMEOUT_SECONDS}s; the worker never finished starting up"
        )

    expected = {
        "status": "qualified",
        "abi": str(EXPECTED_WASM_JIT_ABI_VERSION),
        "abiChecks": str(EXPECTED_ABI_CHECKS),
        "solverResult": "15",
        "contributions": "3",
        "jacobians": "14",
        "stamps": str(EXPECTED_STAMPS),
    }
    mismatched = {
        key: VERDICT.get(key) for key, value in expected.items() if VERDICT.get(key) != value
    }
    if mismatched:
        raise SystemExit(
            "browser WASM JIT qualification failed "
            f"(expected {expected}, got {VERDICT}): {VERDICT.get('message', '')}"
        )

    nanoseconds = read_nanoseconds_per_stamp(VERDICT.get("nsPerStamp"))
    ceiling = MAX_NANOSECONDS_PER_STAMP[args.browser]
    if nanoseconds > ceiling:
        raise SystemExit(
            f"browser WASM JIT stamp cost regressed: {nanoseconds:.1f} ns/stamp "
            f"in {args.browser} exceeds the {ceiling} ns ceiling, many times its usual cost."
        )
    print(
        f"{args.browser} WASM JIT qualification passed: ABI {EXPECTED_WASM_JIT_ABI_VERSION}, "
        f"{EXPECTED_ABI_CHECKS} independent ABI checks, solver result 15, "
        f"3 contributions, 14 Jacobian entries, {nanoseconds:.1f} ns/stamp"
    )


if __name__ == "__main__":
    main()
