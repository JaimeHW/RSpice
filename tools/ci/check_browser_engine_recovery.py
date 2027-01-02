#!/usr/bin/env python3
"""Qualify browser worker startup failure, queued-run termination and UI retry.

The first real worker WASM response is held until a deck is queued, then fails
with HTTP 503. Later requests receive the unmodified production worker assets.
All application actions use real keyboard/pointer input and read-only observation.
"""

from __future__ import annotations

import argparse
import hashlib
import http.server
import json
import math
from pathlib import Path
import threading
from urllib.parse import urlsplit

from browser_workbench import WorkbenchBrowser, controls, wait_for
from check_browser_workbench import canonical_projects, choose_command

DECK = "* Engine recovery analytic check\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n"


class WorkerLoadFault:
    def __init__(self):
        self.requested = threading.Event()
        self.release = threading.Event()
        self.lock = threading.Lock()
        self.requests = []

    def handler(self):
        fault = self

        class Handler(http.server.SimpleHTTPRequestHandler):
            def do_GET(self):
                if urlsplit(self.path).path == "/pkg/rspice-ui-worker_bg.wasm":
                    with fault.lock:
                        first = not fault.requests
                        record = {"path": self.path, "status": None}
                        fault.requests.append(record)
                    if first:
                        fault.requested.set()
                        released = fault.release.wait(120)
                        record["released"] = released
                        record["status"] = 503
                        try:
                            self.send_error(503, "Controlled worker initialization failure")
                        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError) as error:
                            # Terminating a loading worker can close its HTTP
                            # connection before this held response is written.
                            record["connection_closed"] = str(error)
                        return
                    record["status"] = 200
                super().do_GET()

        return Handler


def has_control(browser, label):
    return any(control["label"] == label for control in controls(browser.snapshot()))


def texts(snapshot):
    """What the screen says: each control's label, and the words of plain text,
    which has them as its value."""
    return {control["value"] if control["role"] == "label" else control["label"]
            for control in controls(snapshot)}


def stop_label(browser):
    """The Stop control's name while a run is active: the verb and its key."""
    labels = [control["label"] for control in controls(browser.snapshot())
              if control["role"] == "button" and control["label"].startswith("Stop ")]
    return labels[0] if len(labels) == 1 else None


def run_deck_label(browser):
    """The run control while a deck is what Run runs, named for that deck."""
    labels = [control["label"] for control in controls(browser.snapshot())
              if control["role"] == "button" and control["label"].startswith("Run the deck ")]
    if len(labels) != 1:
        raise AssertionError(f"Expected one Run naming the deck; got {labels}")
    return labels[0]


def has_run_deck(browser):
    return any(control["label"].startswith("Run the deck ")
               for control in controls(browser.snapshot()))


def author_deck(browser):
    browser.click("Netlist", "button")
    # The browser has no file system: New deck makes a deck the project keeps
    # as text and puts it in front of the editor.
    choose_command(browser, "New deck")
    wait_for(lambda: has_control(browser, "Deck editor"), "the new deck's editor")
    browser.click("Deck editor", "multilineTextInput")
    browser.keys("a", ("\ue009",))
    browser.snapshot()
    browser.keys(DECK)
    browser.capture("authored-deck")


def check_console(browser, fault):
    entries = browser.console_entries()
    errors = browser.script("return window.__rspiceQualificationErrors || []")
    for entry in entries:
        if entry["level"] != "SEVERE":
            continue
        expected = any(record["status"] == 503
                       and browser.origin + record["path"] in entry["message"]
                       and "503" in entry["message"] for record in fault.requests)
        if not expected:
            errors.append(entry["message"])
    if errors:
        raise AssertionError("Unexpected browser errors: " + "\n".join(errors))


def run(browser, fault, cancel_startup=False):
    wait_for(lambda: browser.script("return !document.getElementById('rspice_loading')"),
             "the real workbench", 120)
    if not fault.requested.is_set():
        raise AssertionError("The real worker did not request its WASM module")
    if "Engine starting" not in texts(browser.snapshot()):
        raise AssertionError("An uninitialized worker was not reported as Engine starting")
    browser.capture("starting")
    author_deck(browser)
    browser.click(run_deck_label(browser), "button")
    wait_for(lambda: stop_label(browser), "the queued manual deck")
    if "Engine starting" not in texts(browser.snapshot()):
        raise AssertionError("A queued request advertised progress before worker initialization")
    browser.capture("queued-before-failure")
    if cancel_startup:
        browser.click(stop_label(browser), "button")
    fault.release.set()
    # A failed engine announces its severity before its state; a stopped one has none.
    retry_label = "Engine stopped" if cancel_startup else "Error: Engine unavailable"
    wait_for(lambda: has_control(browser, retry_label), "retirement of the initial worker")
    wait_for(lambda: has_run_deck(browser), "termination of the queued run")
    browser.capture("retired")
    browser.click(retry_label, "button")
    # A ready engine has no status cell: the retry and starting cells leave, and
    # the worker publishes its own readiness.
    def ready():
        return (not texts(browser.snapshot()) & {retry_label, "Engine starting"}
                and browser.script("return window.__RSPICE_SIM_WORKER_READY === true"))

    wait_for(ready, "explicit engine retry", 120)
    if stop_label(browser):
        raise AssertionError("Retrying engine startup queued a simulation")
    if not browser.script("return window.__RSPICE_SIM_WORKER_READY === true"):
        raise AssertionError("Retry did not publish actual worker readiness")
    if browser.script("return document.documentElement.getAttribute('data-rspice-wasm-jit-status')") != "qualified":
        raise AssertionError("The replacement worker did not publish its JIT qualification")
    browser.capture("recovered")
    # One press checks the deck and runs it again.
    browser.click(run_deck_label(browser), "button")

    # A finished run is a done task on the Runs tab. The run ends on the
    # Netlist, and an operating point alone opens no Plot page, so the Runs
    # tab may be closed. Press the tab until the row shows: a press opens the
    # dock on its page wherever the reader stands and changes nothing on an
    # open one.
    def completed():
        shown = controls(browser.snapshot())
        if any(control["label"].startswith("Run: 2, ") and "State: Done" in control["label"]
               for control in shown):
            return True
        runs = next((control for control in shown
                     if control["label"] == "Runs" or control["label"].startswith("Runs, ")),
                    None)
        if runs:
            try:
                browser.click(runs["label"], runs["role"])
            except AssertionError:
                pass  # The tab's count changed between the two frames.
        return False

    wait_for(completed, "the recovered run's results")
    browser.capture("completed")
    # The runs are read back from the project's first save. Headless Chrome has
    # no save picker to answer, so the check takes it away and the save falls
    # back to the browser's own storage.
    browser.record_input("file_picker_unavailable")
    browser.script("window.__rspiceOriginalSavePicker = window.showSaveFilePicker; window.showSaveFilePicker = undefined;")
    try:
        choose_command(browser, "Save", group="File")
        files = wait_for(lambda: canonical_projects(browser) or None, "the project saved with its runs")
    finally:
        browser.script("window.showSaveFilePicker = window.__rspiceOriginalSavePicker; delete window.__rspiceOriginalSavePicker;")
        browser.record_input("file_picker_restored")
    if len(files) != 1:
        raise AssertionError(f"Expected one saved browser project, found {sorted(files)}")
    raw = next(iter(files.values()))
    (browser.output / "saved-project.rspiceproj").write_bytes(raw.encode("utf-8"))
    project = json.loads(raw)
    runs = sorted(project["simulation_results"]["runs"], key=lambda run: run["id"])
    if ([run["id"] for run in runs] != [1, 2]
            or [run["success"] for run in runs] != [False, True]):
        raise AssertionError("Expected one unsuccessful run followed by one successful retry")
    failed, completed = runs
    initial_lifecycle = "aborted" if cancel_startup else "failed"
    if failed["lifecycle"] != initial_lifecycle or completed["lifecycle"] != "completed":
        raise AssertionError("Worker failure/retry did not preserve terminal run lifecycles")
    if not cancel_startup and (len(failed["analyses"]) != 1 or not failed["analyses"][0].get("error_message")):
        raise AssertionError("The failed request did not retain one diagnostic analysis")
    if len(completed["analyses"]) != 1:
        raise AssertionError("Retry duplicated or omitted an analysis")
    operating_point = completed["analyses"][0]["dc_op"]
    voltages = {value["name"]: value["value"] for value in operating_point["node_voltages"]}
    currents = {value["name"]: value["value"] for value in operating_point["branch_currents"]}
    if not math.isclose(voltages["V(IN)"], 1.0, rel_tol=0, abs_tol=1e-9):
        raise AssertionError(f"Recovered solver produced the wrong operating point: {voltages}")
    if not math.isclose(currents["I(V1)"], -0.001, rel_tol=0, abs_tol=1e-12):
        raise AssertionError(f"Recovered solver produced the wrong source current: {currents}")
    if len(fault.requests) != 2 or not fault.requests[0]["released"]:
        raise AssertionError(f"Unexpected worker request sequence: {fault.requests}")
    return {"initial_lifecycle": initial_lifecycle, "explicit_retry": "passed",
            "recovered_run": "passed", "node_voltages": voltages,
            "branch_currents": currents, "requests": fault.requests}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--web-root", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--driver")
    parser.add_argument("--browser")
    parser.add_argument("--software-webgpu", action="store_true")
    parser.add_argument("--cancel-startup", action="store_true",
                        help="Stop the queued run before releasing its delayed worker response")
    args = parser.parse_args()
    inputs = {str(path.relative_to(args.web_root)): hashlib.sha256(path.read_bytes()).hexdigest()
              for path in args.web_root.rglob("*") if path.is_file()}
    fault = WorkerLoadFault()
    with WorkbenchBrowser(args.web_root, args.output, args.driver, args.browser,
                          args.software_webgpu, fault.handler()) as browser:
        adapter = None
        try:
            adapter = browser.webgpu_adapter()
            result = run(browser, fault, args.cancel_startup)
            check_console(browser, fault)
            (browser.output / "result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
        except BaseException as error:
            failure = {"error": str(error), "diagnostic_errors": []}
            fault.release.set()
            for collect in (lambda: browser.capture("failure-ui"), lambda: check_console(browser, fault)):
                try:
                    collect()
                except Exception as diagnostic_error:
                    failure["diagnostic_errors"].append(str(diagnostic_error))
            (browser.output / "failure.json").write_text(json.dumps(failure, indent=2), encoding="utf-8")
            raise
        finally:
            fault.release.set()
            environment = {"inputs": inputs, "browser": browser.capabilities,
                           "webgpu": adapter,
                           "software_webgpu": args.software_webgpu, "requests": fault.requests,
                           "harness": {name: hashlib.sha256(Path(__file__).with_name(name).read_bytes()).hexdigest()
                                       for name in ("browser_workbench.py", "check_browser_workbench.py",
                                                    "check_browser_engine_recovery.py")}}
            (browser.output / "environment.json").write_text(json.dumps(environment, indent=2), encoding="utf-8")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
