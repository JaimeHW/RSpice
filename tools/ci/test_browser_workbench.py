"""Coordinate and evidence-integrity regressions for real-browser qualification."""

import gzip
import json
from pathlib import Path
import tempfile
import unittest
import functools
import http.server
import threading
import urllib.request
from unittest.mock import Mock, patch

from browser_workbench import WorkbenchBrowser, controls, unsaved
from check_browser_workbench import (
    points_kept_before_stop, results_storage, run_saved_project, segments_named, stored_window_pair,
    verify_clock_rejection, verify_exported_samples, verify_quota_stop,
)
from check_browser_release import ReleaseHandler, stage_release, startup_ready, verify_worker_urls
from check_wasm_jit_browser import qualification_worker
from share_wasm_functions import name_by_body


class BrowserWorkbenchTests(unittest.TestCase):
    def test_clock_failure_requires_the_matching_error_and_retained_editable_draft(self):
        def snapshot(error="Review update could not be timestamped: clock unavailable",
                     draft="Retained reply", role="multilineTextInput"):
            bounds = {"x0": 0, "y0": 0, "x1": 100, "y1": 20}
            return {"tree": {"tree": {"root": 1}, "nodes": [
                [1, {"role": "window", "properties": {"children": [2, 3]}}],
                [2, {"role": "label", "properties": {"bounds": bounds, "value": error}}],
                [3, {"role": role, "properties": {"bounds": bounds, "value": draft}}],
            ]}}

        verify_clock_rejection(snapshot(), "Review update", "Retained reply")
        for change in ({"error": "Review update published"},
                       {"error": "Model validation could not be timestamped: clock unavailable"},
                       {"draft": ""}, {"draft": "Changed reply"}, {"role": "label"}):
            with self.subTest(change=change), self.assertRaises(AssertionError):
                verify_clock_rejection(snapshot(**change), "Review update", "Retained reply")

    def test_packaged_headers_apply_to_pages_and_assets(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "_headers").write_text("/*\n  Content-Security-Policy: script-src 'self' 'wasm-unsafe-eval'\n/assets/*\n  Cache-Control: public, max-age=3600\n", encoding="utf-8")
            (root / "assets").mkdir()
            (root / "assets/probe.js").write_text("export const probe = true;", encoding="utf-8")
            (root / "page.html").write_text("<!doctype html>", encoding="utf-8")
            handler = functools.partial(ReleaseHandler, directory=str(root))
            with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
                for path, cached in (("/assets/probe.js?v=1", True), ("/page.html", False)):
                    thread = threading.Thread(target=server.handle_request)
                    thread.start()
                    try:
                        with urllib.request.urlopen(f"http://127.0.0.1:{server.server_port}{path}", timeout=5) as response:
                            self.assertEqual(response.headers["Content-Security-Policy"], "script-src 'self' 'wasm-unsafe-eval'")
                            self.assertEqual(response.headers.get("Cache-Control"), "public, max-age=3600" if cached else None)
                    finally:
                        thread.join(timeout=5)

    def test_static_canvas_is_not_successful_application_startup(self):
        ready = {"canvas": True, "loading": False, "worker_ready": True}
        self.assertTrue(startup_ready(ready))
        for changed in ({"canvas": False}, {"loading": True}, {"worker_ready": False}):
            self.assertFalse(startup_ready({**ready, **changed}))
        with self.assertRaisesRegex(AssertionError, "startup failed"):
            startup_ready({**ready, "error": "startup failed"})

    def test_ui_compression_names_only_defined_functions_in_body_order(self):
        # One imported function, then three functions returning 2, 1 and 1.
        module = (b"\0asm\x01\0\0\0"
                  b"\x01\x05\x01\x60\0\x01\x7f"
                  b"\x02\x07\x01\x01m\x01f\0\0"
                  b"\x03\x04\x03\0\0\0"
                  b"\x0a\x10\x03\x04\0\x41\x02\x0b\x04\0\x41\x01\x0b\x04\0\x41\x01\x0b")
        # An unrelated custom section large enough for a two-byte size.
        extra = b"\0\x80\x01\x01x" + bytes(126)
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "ui.wasm"
            named = Path(directory) / "named.wasm"
            source.write_bytes(module + b"\0\x05\x04name" + extra)
            name_by_body(source, named)
            self.assertEqual(named.read_bytes(), module + extra +
                             b"\0\x29\x04name\x01\x22\x03"
                             b"\x01\x09f00000002\x02\x09f00000000\x03\x09f00000001")
            source.write_bytes(module[:-1])
            with self.assertRaisesRegex(ValueError, "Truncated"):
                name_by_body(source, named)

    def test_staged_release_binds_the_compressed_worker_and_bootstrap_to_one_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory)
            package = source / "pkg"
            package.mkdir()
            (source / "index.html").write_text('<script>load("__RSPICE_ASSET_ROOT__")</script>')
            for file in ("import-worker.js", "preview-worker.js", "simulation-worker.js", "wasm-loader.js"):
                (source / file).write_bytes(file.encode())
            for name in ("rspice-ui", "rspice-ui-worker", "rspice-ui-import-worker"):
                (package / (name + ".js")).write_bytes(b"binding")
                (package / (name + "_bg.wasm")).write_bytes(name.encode())

            def stage(name):
                root = source / name
                stage_release(source, root)
                cohort = json.loads((root / "build.json").read_text())["ide_executable_asset_sha256"]
                site = root / "ide" / "assets" / cohort
                self.assertIn("/ide/assets/" + cohort, (root / "ide/index.html").read_text())
                self.assertIn("'sha256-", (root / "_headers").read_text())
                self.assertEqual(gzip.decompress((site / "rspice-ui-worker_bg.wasm.gz").read_bytes()),
                                 b"rspice-ui-worker")
                return "https://example.test/ide/assets/" + cohort + "/"

            previous = stage("before")
            (source / "simulation-worker.js").write_text("changed")
            current = stage("after")
            with self.assertRaisesRegex(AssertionError, "packaged asset cohort"):
                verify_worker_urls({"simulation_worker": previous + "simulation-worker.js"}, current)

    def test_release_workers_share_the_exact_packaged_cohort(self):
        base = "https://example.test/ide/assets/" + "a" * 64 + "/"
        state = {"simulation_worker": base + "simulation-worker.js"}
        verify_worker_urls(state, base)
        for key in state:
            for value in (None, state[key].replace("/ide/assets/", "/assets/"),
                          state[key].replace("a" * 64, "b" * 64)):
                with self.assertRaises(AssertionError):
                    verify_worker_urls({**state, key: value}, base)

    def test_worker_qualification_finds_development_and_immutable_modules(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for prefix, compressed in (("", False), ("ide/assets/" + "a" * 64, True)):
                assets = root / prefix
                package = assets if compressed else assets / "pkg"
                package.mkdir(parents=True, exist_ok=True)
                worker = assets / "simulation-worker.js"
                wasm = package / ("rspice-ui-worker_bg.wasm.gz" if compressed else "rspice-ui-worker_bg.wasm")
                for path in (worker, assets / "wasm-loader.js", package / "rspice-ui-worker.js", wasm):
                    path.write_bytes(b"fixture")
                relative = worker.relative_to(root)
                self.assertEqual(qualification_worker(root, str(relative)), relative)
                wasm.unlink()
                with self.assertRaisesRegex(ValueError, "missing"):
                    qualification_worker(root, str(relative))
            with self.assertRaisesRegex(ValueError, "inside the served tree"):
                qualification_worker(root, "../simulation-worker.js")

    def test_diagnostic_collection_cannot_erase_the_original_console_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            browser = WorkbenchBrowser.__new__(WorkbenchBrowser)
            browser.output = Path(directory)
            failure = {"level": "SEVERE", "message": "original worker failure"}
            browser.call = Mock(side_effect=[[failure], []])
            browser.script = Mock(side_effect=[[], []])
            for _ in range(2):
                with self.assertRaisesRegex(AssertionError, "original worker failure"):
                    browser.assert_no_errors()
            self.assertEqual(json.loads((browser.output / "console.json").read_text()), [failure])

    def test_nested_control_transforms_preserve_exact_node_identity(self):
        root, parent, child = 2**63, 2**63 + 1, 2**63 + 2
        snapshot = {"tree": {"tree": {"root": root}, "nodes": [
            [root, {"role": "window", "properties": {
                "children": [parent], "transform": [2, 0, 0, 2, 0, 0]}}],
            [parent, {"role": "group", "properties": {
                "children": [child], "transform": [1, 0, 0, 1, 10, 20]}}],
            [child, {"role": "button", "actions": 1, "properties": {
                "label": "Save project", "transform": [0, 1, -1, 0, 0, 0],
                "bounds": {"x0": 0, "y0": 0, "x1": 10, "y1": 20}}}],
        ]}}
        observed = controls(json.loads(json.dumps(snapshot)))
        self.assertEqual(len(observed), 1)
        self.assertEqual(observed[0]["id"], str(child))
        self.assertEqual(observed[0]["label"], "Save project")
        self.assertEqual(observed[0]["center"], (0, 50))

    def test_unsaved_state_checks_documents_and_the_project_save(self):
        bounds = {"x0": 0, "y0": 0, "x1": 100, "y1": 20}

        def snapshot(*descriptions, save="Save (Ctrl+Alt+S) \u00b7 no unsaved changes", pending=False):
            nodes = [{"role": "tab", "properties": {
                "bounds": bounds, "label": "design", "description": description}}
                     for description in descriptions]
            if save:
                nodes.append({"role": "button", "properties": {"bounds": bounds, "label": save}})
            if pending:
                nodes.append({"role": "dialog", "properties": {
                    "bounds": bounds, "label": "Browser file operation"}})
            return {"tree": {"tree": {"root": 1}, "nodes": [
                [1, {"role": "window", "properties": {"children": list(range(2, len(nodes) + 2))}}],
                *enumerate(nodes, 2),
            ]}}

        self.assertTrue(unsaved(snapshot("Unsaved changes.")))
        self.assertTrue(unsaved(snapshot("Unsaved changes. Press Delete to close.")))
        self.assertFalse(unsaved(snapshot("Press Delete to close.")))
        self.assertFalse(unsaved(snapshot("Pinned primary document.")))
        # One dirty document among clean ones leaves the project unsaved.
        self.assertTrue(unsaved(snapshot("Pinned primary document.", "Unsaved changes.")))
        # A run can change a project without editing its clean schematic tab.
        clean = "Pinned primary document."
        dirty = "Save (Ctrl+Alt+S) \u00b7 unsaved changes in this project"
        self.assertTrue(unsaved(snapshot(clean, save=dirty)))
        self.assertTrue(unsaved(snapshot(clean, save=dirty, pending=True)))
        self.assertTrue(unsaved(snapshot(clean, pending=True)))
        self.assertFalse(unsaved(snapshot(clean, save="Save \u00b7 no unsaved changes")))
        for save in (None, "Save \u00b7 unknown"):
            with self.subTest(save=save), self.assertRaisesRegex(AssertionError, "Save button"):
                unsaved(snapshot(clean, save=save))

    def test_an_absent_saved_state_fails_rather_than_reading_as_saved(self):
        # The regression this guards: the status bar's Saved segment was
        # deleted, every reader of it silently became "not unsaved", and the
        # assertions that a failed operation had not dirtied the project could
        # no longer fire. A missing observable is a failure, never a pass.
        snapshot = {"tree": {"tree": {"root": 1}, "nodes": [
            [1, {"role": "window", "properties": {"children": [2]}}],
            [2, {"role": "button", "properties": {
                "bounds": {"x0": 0, "y0": 0, "x1": 10, "y1": 20},
                "label": "Save", "description": "File"}}],
        ]}}
        with self.assertRaisesRegex(AssertionError, "whether the project is saved"):
            unsaved(snapshot)

    def test_duplicate_or_cyclic_controls_are_not_click_authority(self):
        snapshot = {"tree": {"tree": {"root": 1}, "nodes": [
            [1, {"role": "window", "properties": {"children": [1]}}],
        ]}}
        with self.assertRaisesRegex(AssertionError, "repeats a node"):
            controls(snapshot)

    def test_retained_artifacts_cannot_satisfy_a_new_run(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            (output / "previous-result.json").write_text("{}", encoding="utf-8")
            with self.assertRaises(FileExistsError):
                WorkbenchBrowser(output, output, driver="unused")

    def test_the_saved_run_is_read_from_the_saved_project(self):
        window = {"segment": "ab" * 32, "column": 1, "column_rows": 2, "first": 0, "rows": 2}
        project = {"workspace": {"project": {"id": "source", "name": "Source", "revision": 1}},
                   "simulation_results": {"runs": [{"success": True, "lifecycle": "completed",
                       "analyses": [{"success": True, "waveforms": [
                           {"name": "V(out)", "x": {**window, "column": 0}, "y": window}]}]}]}}
        raw = json.dumps(project)
        with tempfile.TemporaryDirectory() as directory:
            browser = Mock(output=Path(directory))
            with (patch("check_browser_workbench.choose_command") as choose,
                  patch("check_browser_workbench.edit_transient") as edit,
                  patch("check_browser_workbench.controls", return_value=[{"label": "Run 1 complete · 0.198 s", "value": ""}]),
                  patch("check_browser_workbench.unsaved", return_value=False),
                  patch("check_browser_workbench.canonical_projects",
                        return_value={"source.rspiceproj": raw}) as read):
                result = run_saved_project(browser)
            # An untouched plan would run an operating point for this steady circuit, so the
            # check edits the plan's transient before Run.
            edit.assert_called_once_with(browser, ("Max step", "1u"))
            # Run no longer moves the reader, so the outcome is read on the
            # Simulation workspace; the run is then read from the saved project.
            self.assertEqual([call.args[1] for call in choose.call_args_list],
                             ["Open Simulate workspace", "Save"])
            read.assert_called_once_with(browser)
            self.assertEqual(result, {"worker_run": "passed", "waveforms": {"V(out)": 2}})
            self.assertEqual((Path(directory) / "saved-project-results.rspiceproj").read_text("utf-8"), raw)
        for saved in ({}, {"a.rspiceproj": raw, "b.rspiceproj": raw}):
            with self.subTest(saved=sorted(saved)), tempfile.TemporaryDirectory() as directory:
                with (patch("check_browser_workbench.choose_command"),
                      patch("check_browser_workbench.edit_transient"),
                      patch("check_browser_workbench.controls", return_value=[{"label": "Run 1 complete", "value": ""}]),
                      patch("check_browser_workbench.unsaved", return_value=False),
                      patch("check_browser_workbench.canonical_projects", return_value=saved),
                      self.assertRaisesRegex(AssertionError, "Expected one saved browser project")):
                    run_saved_project(Mock(output=Path(directory)))

    def test_results_storage_is_the_run_list_statement_and_only_one(self):
        def rendered(memory, kept):
            return [{"label": "Runs kept", "value": "20"}, {"label": "In memory", "value": memory},
                    {"label": "Browser storage", "value": kept}]

        memory = "1.2 MiB of 32 MiB in this page's memory"
        kept = "4.0 KiB kept in this browser's storage"
        statement = f"{memory} \u00b7 {kept}"
        self.assertEqual(results_storage(rendered(memory, kept)), statement)
        self.assertIsNone(results_storage(rendered(memory, kept)[:2]))
        held = "another tab holds this project's results store, so results do not survive a reload"
        with self.assertRaisesRegex(AssertionError, "twice"):
            results_storage([*rendered(memory, kept), {"label": "Browser storage", "value": held}])
        painted = {"label": "Browser storage", "value": "4.0 KiB kept", "role": "textRun"}
        self.assertEqual(results_storage([*rendered(memory, kept), painted]), statement)

    def test_a_saved_run_names_its_segments_and_samples_in_the_file_fail(self):
        window = {"segment": "ab" * 32, "column": 1, "column_rows": 3, "first": 0, "rows": 3}
        project = {"simulation_results": {"runs": [{"analyses": [{"waveforms": [
            {"name": "V(out)", "x": {**window, "column": 0}, "y": window}]}]}]}}
        self.assertEqual(segments_named(project), {"ab" * 32})
        project["simulation_results"]["runs"][0]["analyses"][0]["waveforms"][0]["y"] = [1.0, 2.0]
        with self.assertRaisesRegex(AssertionError, "not a stored window"):
            segments_named(project)

    def test_a_waveform_reads_its_axis_and_values_from_one_segment(self):
        window = {"segment": "ab" * 32, "column": 2, "column_rows": 4, "first": 1, "rows": 3}
        axis = {**window, "column": 0}
        self.assertTrue(stored_window_pair(axis, window))
        for x, y in ((window, window), (axis, {**window, "segment": "cd" * 32}),
                     (axis, {**window, "rows": 2}), ({**axis, "rows": 1}, {**window, "rows": 1}),
                     (axis, {**window, "column_rows": 3}), ([0.0, 1e-3], [5.0, 5.0])):
            self.assertFalse(stored_window_pair(x, y))

    def test_exported_samples_must_hold_the_authored_output_to_the_end_of_the_run(self):
        exported = ("time,V(out),I(V1)\n0,5,0\n0.0005,5,0\n0.001,5.0000001,0\n"
                    '# RSpiceTableLayoutV2,"{""columns"":[]}"\n')
        self.assertEqual(verify_exported_samples(exported),
                         {"signals": ["V(out)", "I(V1)"], "rows": 3})
        for wrong in ("time,V(out)\n0,5\n", "time,V(out)\n0,5\n0.0005,5\n0.0009,5\n",
                      "time,V(out)\n0,5\n0.001,5\n0.0005,5\n", "time,V(out)\n0,5\n0.0005,4.9\n0.001,5\n",
                      "time,I(V1)\n0,5\n0.0005,5\n0.001,5\n"):
            with self.assertRaises(AssertionError):
                verify_exported_samples(wrong)

    def test_a_quota_stop_reports_a_grouped_partial_count(self):
        def read(count):
            return points_kept_before_stop(f"storage is full; {count} points kept (979.6 KiB)")

        self.assertEqual(read("405,504"), 405504)
        self.assertEqual(read("12"), 12)
        for invalid in ("0", "1,000,000", "40,55", "405,,504"):
            with self.subTest(invalid=invalid), self.assertRaises(AssertionError):
                read(invalid)

    def test_a_quota_stop_must_keep_rows_that_read_back_within_the_quota(self):
        kept = {"chunks": 3, "full": True, "record": {"rows": 524288},
                "checked": {"op": "checked", "len": 9 << 20}}
        self.assertEqual(verify_quota_stop(kept, 24 << 20)["rows_kept"], 524288)
        for wrong in ({**kept, "full": False}, {**kept, "record": {"rows": 0}},
                      {**kept, "checked": {"op": "failed", "reason": "damaged"}},
                      {"error": "QuotaExceededError"}):
            with self.assertRaises(AssertionError):
                verify_quota_stop(wrong, 24 << 20)
        with self.assertRaisesRegex(AssertionError, "more than the quota"):
            verify_quota_stop(kept, 8 << 20)


if __name__ == "__main__":
    unittest.main()
