"""Qualify packaged UI startup."""

import argparse
import base64
import gzip
import hashlib
import http.server
import json
import os
import fnmatch
from pathlib import Path
import re
import subprocess
import urllib.parse

from browser_workbench import WorkbenchBrowser, wait_for


def stage_release(source, root):
    """Build a disposable static-host fixture from the uninstrumented production images."""
    assets = {name: (source / name).read_bytes()
              for name in ("simulation-worker.js", "import-worker.js", "wasm-loader.js")}
    for module in ("rspice-ui", "rspice-ui-worker", "rspice-ui-import-worker"):
        assets[module + ".js"] = (source / "pkg" / (module + ".js")).read_bytes()
        wasm = module + "_bg.wasm"
        assets[wasm + ".gz"] = gzip.compress((source / "pkg" / wasm).read_bytes(), compresslevel=6, mtime=0)
    identity = hashlib.sha256()
    for name, data in sorted(assets.items()):
        identity.update(name.encode("ascii") + b"\0" + hashlib.sha256(data).digest())
    cohort = identity.hexdigest()
    page = (source / "index.html").read_text(encoding="utf-8")
    if page.count("__RSPICE_ASSET_ROOT__") != 1:
        raise ValueError("Expected exactly one release asset placeholder")
    page = page.replace("__RSPICE_ASSET_ROOT__", f"/ide/assets/{cohort}")
    # Authorize the exact inline bootstrap scripts and Wasm compilation. The
    # compressed files are fetched as bytes and decompressed by wasm-loader.js.
    hashes = " ".join("'sha256-" + base64.b64encode(hashlib.sha256(body.encode()).digest()).decode() + "'"
                      for body in re.findall(r"<script[^>]*>(.*?)</script>", page, re.S))
    headers = ("/*\n  Content-Security-Policy: default-src 'self'; worker-src 'self'; "
               f"script-src 'self' 'wasm-unsafe-eval' {hashes}; "
               "style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:\n"
               "/ide/assets/*\n  Cache-Control: public, max-age=31536000, immutable\n")
    root.mkdir(parents=True)
    target = root / "ide" / "assets" / cohort
    target.mkdir(parents=True)
    for name, data in assets.items():
        (target / name).write_bytes(data)
    (root / "ide/index.html").write_text(page, encoding="utf-8", newline="\n")
    (root / "_headers").write_text(headers, encoding="utf-8")
    (root / "build.json").write_text(json.dumps({"ide_executable_asset_sha256": cohort}), encoding="utf-8")


class ReleaseHandler(http.server.SimpleHTTPRequestHandler):
    def end_headers(self):
        # Reproduce the packaged static-host headers, especially the CSP. A
        # permissive local server cannot qualify runtime startup under that policy.
        rules = (Path(self.directory) / "_headers").read_text(encoding="utf-8")
        for name, value in release_headers(rules, urllib.parse.urlsplit(self.path).path):
            self.send_header(name, value)
        super().end_headers()


def release_headers(rules, path):
    matching = False
    result = []
    for line in rules.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if not line[0].isspace():
            matching = fnmatch.fnmatchcase(path, line.strip())
        elif matching:
            name, separator, value = line.strip().partition(":")
            if not separator or not name or not value.strip():
                raise ValueError("Invalid packaged response header: " + line)
            result.append((name, value.strip()))
    return result


def startup_ready(state):
    if state.get("error"):
        raise AssertionError(state["error"])
    return bool(state.get("canvas") and not state.get("loading") and state.get("worker_ready"))


def verify_worker_urls(state, asset_url):
    if state.get("simulation_worker") != asset_url + "simulation-worker.js":
        raise AssertionError("simulation_worker is not bound to the packaged asset cohort: "
                             f"{state.get('simulation_worker')}")


def read_startup(browser):
    return browser.script("""
        const canvas = document.getElementById('rspice_canvas');
        const loading = document.getElementById('rspice_loading');
        return {
            canvas: !!canvas && canvas.width > 0 && canvas.height > 0,
            loading: !!loading,
            error: window.__RSPICE_SIM_WORKER_ERROR ||
                (loading?.getAttribute('role') === 'alert' ? loading.textContent : null),
            worker_ready: window.__RSPICE_SIM_WORKER_READY === true,
            simulation_worker: window.__RSPICE_SIM_WORKER_URL,
            jit: document.documentElement.getAttribute('data-rspice-wasm-jit-status'),
            jit_capability: window.__RSPICE_WASM_JIT_CAPABILITY,
            width: innerWidth, height: innerHeight,
        };
    """)


def capture(browser, name, state):
    (browser.output / f"{name}.json").write_text(json.dumps(state, indent=2), encoding="utf-8")
    image = browser.call("GET", "/screenshot")
    (browser.output / f"{name}.png").write_bytes(base64.b64decode(image, validate=True))


def open_page(browser, url, width, height):
    # Startup cases are independent pages. Retain earlier tabs instead of
    # navigating away from an unsaved project or bypassing its unload guard.
    context = browser.call("POST", "/window/new", {"type": "tab"})
    browser.call("POST", "/window", {"handle": context["handle"]})
    browser.cdp("Emulation.setDeviceMetricsOverride", {
        "width": width, "height": height, "deviceScaleFactor": 1, "mobile": False})
    browser.navigate(url)


def release_inputs(root):
    inputs = {"_headers": hashlib.sha256((root / "_headers").read_bytes()).hexdigest()}
    for path in sorted((root / "ide").rglob("*")):
        if path.is_symlink():
            raise ValueError(f"release input must not be a symlink: {path}")
        if path.is_file():
            inputs[path.relative_to(root).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
    return inputs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", type=Path, help="Stage a production build into a new --web-root")
    parser.add_argument("--web-root", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--driver", default=os.environ.get("CHROMEDRIVER"))
    parser.add_argument("--browser", default=os.environ.get("CHROME"))
    parser.add_argument("--software-webgpu", action="store_true")
    args = parser.parse_args()
    if args.stage:
        stage_release(args.stage, args.web_root)
    build = json.loads((args.web_root / "build.json").read_text(encoding="utf-8"))
    identity = build.get("ide_executable_asset_sha256", "")
    if not re.fullmatch(r"[0-9a-f]{64}", identity):
        raise ValueError("release must name an immutable IDE asset cohort")
    inputs = release_inputs(args.web_root)
    report = {"schema_version": 2, "build": build, "inputs": inputs, "viewports": [],
              "qualification_source_sha": subprocess.check_output(
                  ["git", "-C", str(Path(__file__).resolve().parents[2]), "rev-parse", "HEAD"],
                  text=True).strip(),
              "scope": "UI startup at emulated viewports",
              "software_webgpu": args.software_webgpu,
              "harness": {name: hashlib.sha256(Path(__file__).with_name(name).read_bytes()).hexdigest()
                          for name in ("check_browser_release.py", "browser_workbench.py")}}
    with WorkbenchBrowser(args.web_root, args.output, args.driver, args.browser,
                          args.software_webgpu, request_handler=ReleaseHandler,
                          navigate_on_start=False) as browser:
        try:
            report["browser"] = browser.capabilities
            asset_url = f"{browser.origin}/ide/assets/{identity}/"
            for label, width, height in (("desktop", 1280, 900), ("portrait", 820, 1180), ("compact", 390, 844)):
                open_page(browser, browser.origin + "/ide/", width, height)

                def ready():
                    state = read_startup(browser)
                    return state if startup_ready(state) else None

                state = wait_for(ready, f"{label} packaged UI startup", timeout=120)
                verify_worker_urls(state, asset_url)
                if state["jit"] != "qualified":
                    raise AssertionError(f"packaged worker did not qualify its JIT: {state}")
                browser.assert_no_errors()
                capture(browser, label, state)
                report["viewports"].append({"label": label, **state})
            report["webgpu"] = browser.webgpu_adapter()
            if inputs != release_inputs(args.web_root):
                raise AssertionError("Packaged inputs changed during browser qualification")
            report["status"] = "passed"
        except BaseException as error:
            report["status"] = "failed"
            report["error"] = str(error)
            report["diagnostic_errors"] = []
            for collect in (lambda: capture(browser, "failure", read_startup(browser)), browser.assert_no_errors):
                try:
                    collect()
                except Exception as diagnostic_error:
                    report["diagnostic_errors"].append(str(diagnostic_error))
            raise
        finally:
            (browser.output / "release.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps({"status": report["status"], "evidence": str(browser.output)}))


if __name__ == "__main__":
    main()
