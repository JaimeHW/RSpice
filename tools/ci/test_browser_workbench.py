"""Coordinate and evidence-integrity regressions for real-browser qualification."""

import json
import hashlib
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
    results_storage, run_with_saved_provider, segments_named, stored_window_pair, verify_checkpoint,
    verify_clock_rejection, verify_exported_samples, verify_quota_stop, verify_recovery_copy,
    wait_for_checkpoint_publication,
)
from check_browser_release import ReleaseHandler, startup_ready, verify_worker_urls
from check_wasm_jit_browser import qualification_worker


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
                       {"error": "Project checkpoint could not be timestamped: clock unavailable"},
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

    def test_unsaved_state_is_read_from_the_tab_that_publishes_it(self):
        bounds = {"x0": 0, "y0": 0, "x1": 100, "y1": 20}

        def snapshot(*descriptions):
            identities = range(2, 2 + len(descriptions))
            return {"tree": {"tree": {"root": 1}, "nodes": [
                [1, {"role": "window", "properties": {"children": list(identities)}}],
                *([identity, {"role": "tab", "properties": {
                    "bounds": bounds, "label": "design", "description": description}}]
                  for identity, description in zip(identities, descriptions)),
            ]}}

        self.assertTrue(unsaved(snapshot("Unsaved changes.")))
        self.assertTrue(unsaved(snapshot("Unsaved changes. Press Delete to close.")))
        self.assertFalse(unsaved(snapshot("Press Delete to close.")))
        self.assertFalse(unsaved(snapshot("Pinned primary document.")))
        # One dirty document among clean ones leaves the project unsaved.
        self.assertTrue(unsaved(snapshot("Pinned primary document.", "Unsaved changes.")))

    def test_an_absent_saved_state_fails_rather_than_reading_as_saved(self):
        # The regression this guards: the status bar's Saved segment was
        # deleted, every reader of it silently became "not unsaved", and the
        # assertions that a failed operation had not dirtied the project could
        # no longer fire. A missing observable is a failure, never a pass.
        snapshot = {"tree": {"tree": {"root": 1}, "nodes": [
            [1, {"role": "window", "properties": {"children": [2]}}],
            [2, {"role": "button", "properties": {
                "bounds": {"x0": 0, "y0": 0, "x1": 10, "y1": 20},
                "label": "Save all", "description": "Writes every open document."}}],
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

    def test_checkpoint_evidence_requires_fresh_time_exact_bytes_and_one_pair(self):
        raw = b'{"version":1,"workspace":{"project":{"id":"source","name":"Source","revision":1}}}'
        manifest = {"schema_version": 2, "reason": "manual", "pinned": False, "created_unix_ms": 105,
                    "project_id": "source", "project_name": "Source", "project_revision": 1,
                    "snapshot_byte_len": len(raw), "snapshot_digest": hashlib.sha256(raw).hexdigest()}
        records = {"checkpoint.manifest": json.dumps(manifest), "checkpoint.snapshot": list(raw)}
        self.assertEqual(verify_checkpoint(records, 100, 110)[1], raw)
        for changed, start, end in (
            ({**records, "checkpoint.snapshot": list(raw + b" ")}, 100, 110),
            ({**records, "checkpoint.snapshot": list(raw.replace(b"1", b"2"))}, 100, 110),
            ({**records, "old.manifest": json.dumps(manifest)}, 100, 110),
            ({"checkpoint.manifest": json.dumps(manifest), "wrong.snapshot": list(raw)}, 100, 110),
            (records, 106, 110), (records, 100, 104),
        ):
            with self.subTest(records=changed, start=start, end=end):
                with self.assertRaises(AssertionError):
                    verify_checkpoint(changed, start, end)

    def test_saved_provider_waits_for_manifest_after_snapshot_publication(self):
        decision = {"provider": "retained"}
        window = {"segment": "ab" * 32, "column": 1, "column_rows": 2, "first": 0, "rows": 2}
        project = {"workspace": {"project": {"id": "source", "name": "Source", "revision": 1}},
                   "execution_context": {"model_resolution_records": [decision]},
                   "simulation_results": {"runs": [{"success": True, "lifecycle": "completed",
                       "analyses": [{"success": True, "waveforms": [
                           {"name": "V(out)", "x": {**window, "column": 0}, "y": window}]}]}]}}
        raw = json.dumps(project).encode("utf-8")
        manifest = {"schema_version": 2, "reason": "manual", "pinned": False, "created_unix_ms": 105,
                    "project_id": "source", "project_name": "Source", "project_revision": 1,
                    "snapshot_byte_len": len(raw), "snapshot_digest": hashlib.sha256(raw).hexdigest()}
        before = {"old.manifest": "old manifest", "old.snapshot": [1, 2, 3]}
        snapshot_only = {**before, "new.snapshot": list(raw)}
        published = {**snapshot_only, "new.manifest": json.dumps(manifest)}
        with tempfile.TemporaryDirectory() as directory:
            browser = Mock(output=Path(directory))
            with (patch("check_browser_workbench.choose_command") as choose,
                  patch("check_browser_workbench.edit_transient") as edit,
                  patch("check_browser_workbench.controls", return_value=[{"label": "Run 1 complete · 0.198 s", "value": ""}]),
                  patch("check_browser_workbench.time.time_ns", return_value=105_000_000),
                  patch("check_browser_workbench.checkpoint_records",
                        side_effect=[before, before, snapshot_only, published]) as read):
                result = run_with_saved_provider(browser, decision)
            # An untouched plan would run an operating point for this steady circuit, so the
            # check edits the plan's transient before Run.
            edit.assert_called_once_with(browser, ("Max step", "1u"))
            # Run no longer moves the reader, so the outcome is read on the
            # Simulation workspace the check opens before the History page.
            self.assertEqual([call.args[1] for call in choose.call_args_list],
                             ["Open Simulate workspace", "History"])
            self.assertEqual(read.call_count, 4)
            self.assertEqual(result, {"worker_run": "passed", "waveforms": {"V(out)": 2}})
            self.assertEqual((Path(directory) / "model-provider-results.rspiceproj").read_bytes(), raw)

    def test_checkpoint_wait_rejects_missing_publication_and_old_manifests(self):
        before = {"old.manifest": "old manifest", "old.snapshot": [1, 2, 3]}
        for current in (before, {**before, "new.snapshot": [4, 5, 6]}):
            with self.subTest(current=current):
                with (patch("check_browser_workbench.checkpoint_records", return_value=current),
                      self.assertRaisesRegex(AssertionError, "Timed out waiting for checkpoint publication")):
                    wait_for_checkpoint_publication(Mock(), before, "checkpoint publication", timeout=0)

    def test_recovery_copy_requires_new_identity_and_exact_content(self):
        import copy
        original = {"workspace": {"project": {"id": "88ab3c24-8fbd-4317-82eb-f512fd0ab512", "path": None},
                                  "circuit": {"resistance": "10k"}}}
        recovered = copy.deepcopy(original)
        recovered["workspace"]["project"].update(
            id="2438fdce-9c26-4e7b-9a0c-6e6dfec6c23b", path="recovered.rspiceproj")
        verify_recovery_copy(original, recovered, "recovered.rspiceproj")
        for wrong in (original, {**recovered, "unexpected": True}):
            with self.assertRaises(AssertionError):
                verify_recovery_copy(original, wrong, "recovered.rspiceproj")
        recovered["workspace"]["circuit"]["resistance"] = "1k"
        with self.assertRaises(AssertionError):
            verify_recovery_copy(original, recovered, "recovered.rspiceproj")
        self.assertEqual(original["workspace"]["circuit"]["resistance"], "10k")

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
