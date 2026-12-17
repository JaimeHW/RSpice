"""Exercise the shipping page's keyboard controls and simulation worker across browser engines."""

import argparse
import functools
import http.server
import json
from pathlib import Path
import threading

from playwright.sync_api import expect, sync_playwright


def check(engine, url, output):
    browser = engine.launch()
    page = browser.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    report = {"engine": engine.name, "version": browser.version, "page_errors": errors}
    try:
        page.goto(url)
        page.wait_for_function("""() => {
            const overlay = document.getElementById("rspice_loading");
            return window.__RSPICE_SIM_WORKER_ERROR || (window.__RSPICE_SIM_WORKER_READY &&
                (!overlay || overlay.getAttribute("role") === "alert"));
        }""", timeout=120_000)
        status = page.evaluate("""async () => ({
            error: window.__RSPICE_SIM_WORKER_ERROR,
            jit: window.__RSPICE_WASM_JIT_CAPABILITY,
            adapter: !!(await navigator.gpu?.requestAdapter()),
            loading: document.getElementById("rspice_loading")?.textContent
        })""")
        report.update(status)
        jit = status.get("jit") or {}
        if status.get("error") or not jit.get("available") or jit.get("solverResult") != 15:
            raise AssertionError(f"Simulation worker failed to qualify: {status}")
        if "loading" in status and status["loading"] is not None:
            # A software runner without WebGPU can still exercise the production
            # worker and the semantic DOM. Never turn a module load error green.
            if status["adapter"] or "failed to create wgpu surface" not in status["loading"]:
                raise AssertionError(status["loading"])
            report["coverage_gap"] = "No WebGPU adapter. The workbench canvas was not exercised."
            print(f"::warning::{engine.name} {report['coverage_gap']}")
        button = page.locator("#rspice_spoken_feedback")
        expect(button).to_have_attribute("aria-pressed", "false")
        for enabled in ("true", "false"):
            button.press("Space")
            expect(button).to_have_attribute("aria-pressed", enabled)
            expect(page.locator("html")).to_have_attribute("data-rspice-spoken-feedback", enabled)
            if page.evaluate("localStorage.getItem('rspice.web.spoken-feedback')") != enabled:
                raise AssertionError("The keyboard change did not persist")
        if errors:
            raise AssertionError(errors)
        report["keyboard_and_worker"] = "passed"
    finally:
        print(json.dumps(report))
        (output / f"{engine.name}.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
        try:
            page.screenshot(path=output / f"{engine.name}.png")
        finally:
            browser.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--web-root", type=Path, default=Path("crates/rspice-app/web"))
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True)
    handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=args.web_root)
    failures = []
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server, sync_playwright() as api:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for engine in (api.firefox, api.webkit):
                try:
                    check(engine, f"http://127.0.0.1:{server.server_port}/", args.output)
                except Exception as error:
                    failures.append(f"{engine.name}: {error}")
        finally:
            server.shutdown()
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    main()
