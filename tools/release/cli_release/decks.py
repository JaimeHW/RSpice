"""Deck execution, option precedence, diagnostics, study and report checks."""

import csv
import io
import json
import re

from .reports import junit, summary, tap
from .runner import ROOT, catalog_names, decode, digest, near, require, version


def operating_point(text, voltage):
    rows = list(csv.reader(io.StringIO(text), strict=True))
    require(rows[0] == ["signal", "value"] and len(rows) == 3, "wrong OP table")
    values = {name.upper(): float(value) for name, value in rows[1:]}
    near(values["V(OUT)"], voltage)
    near(values["I(V1)"], -voltage / 1000)


def interface(suite):
    with suite.case("version") as c:
        suite.tool = version(c.invoke("--version", config=None))
        require(suite.expected.items() <= suite.tool.items(), f"expected {suite.expected}")
        lines = c.invoke("--version --verbose", config=None).splitlines()
        require(version(lines[0]) == suite.tool, "verbose identity changed the version line")
        state = "enabled" if suite.build == "catalog" else "disabled"
        require(f"generated-veriloga-catalog: {state}" in lines, "incorrect verbose feature state")
    with suite.case("health") as c:
        doc = c.json("health --json", None)
        require(doc["ready"] is True and doc["status"] == "ready" and doc["mode"] == "readiness",
                "readiness failed")
        for name in ("configuration", "parser", "solver"):
            require(doc["checks"][name]["status"] == "pass", f"{name} probe failed")
        near(doc["checks"]["solver"]["output_voltage"], 1)
    with suite.case("capabilities") as c:
        caps = c.json("capabilities --json", "rspice.capabilities")
        c.record["scope"] = caps["scope"]
        c.record["workflows"] = {w["id"]: w["support"]["status"] for w in caps["workflows"]}
        analyses = {a["id"]: a["execution"]["status"] for a in caps["analyses"]}
        require(len(analyses) == len(caps["analyses"]) and all(
            analyses[k] == "supported" for k in ("implicit-op", "op", "ac", "dc", "tran", "noise")
        ), "missing basic analysis or duplicate ID")
        workflows = {w["id"]: w["support"] for w in caps["workflows"]}
        require(workflows["study_files"]["status"] == "partial", "wrong study scope")
        text = c.invoke("capabilities")
        require(all(f"version {v}" in source for v in (2, 3)
                    for source in (text, workflows["study_files"]["reason"])),
                "capabilities must describe both study input versions")
        require(caps["generated_veriloga_catalog"] is (suite.build == "catalog"),
                "advertised catalog differs from selected build")
        study = caps["study"]
        require(study["input_version"] == 3 and study["input_versions"] == [2, 3]
                and study["result_version"] == study["summary_version"] == 1,
                "study input and retained results have separate contracts")
        pz = next(w for w in caps["workflows"] if w["id"] == "pz-study")
        require(pz["methods"]["delay-pade"]["status"] == "approximate", "incorrect delay scope")
        models = caps["generated_veriloga_models"]
        suite.models = models["names"]
        require(suite.models == (catalog_names() if suite.build == "catalog" else []),
                "linked model list differs from the selected catalog")
        require(("bsimsoi_va" in models["names"]) is (suite.build == "catalog"),
                "model inventory disagrees with the B4SOI fixture")
    with suite.case("run_help") as c:
        help_text = c.invoke("run --help")
        for token in ("--summary", "--report-format", "--allow-failed-meas", "--allow-nonfinite",
                      "--hdl-timing-checks", "--hdl-path-delays", "--timeout"):
            require(token in help_text, f"missing help for {token}")
        require(len(re.findall(r"(?im)\brspice(?:\.exe)?\s+run\s+.*?\.(?:cir|sp|net)\b", help_text)) >= 2
                and re.search(r"(?im)^.*\bsolver\b.*:$", help_text), "missing grouped help and examples")
    with suite.case("stdin", "op.cir") as c:
        c.invoke("run - --summary - -o bias.csv -f csv", stdin=c.read("op.cir"))
        summary(c, "-", [True])
        operating_point(c.read("bias.csv"), 1)
    with suite.case("output_dash", "op.cir") as c:
        c.invoke("run op.cir -o - -f csv -q")
        require(not (c.path / "-").exists(), "created a literal dash file")
        operating_point(c.out, 1)
        c.invoke("run op.cir -o - -f csv --summary -", 2, reason="stdout|stream")
        require(not c.out and not (c.path / "-").exists(), "competing payloads wrote output")
    with suite.case("catalog", "b4soi.sp") as c:
        command = "run b4soi.sp --spice-dialect ngspice"
        if suite.build == "lean":
            c.invoke(command, 80, reason="veriloga-model-bsimsoi-va")
        else:
            text = c.invoke(command)
            require("bsimsoi_va" in text and re.search(r"I\(VD\) = -[\d.]+e-7", text),
                    "B4SOI operating point missing or wrong")
    if suite.packaged:
        return
    for name, command, pattern in [("models", "models", "unrecognized subcommand 'models'"),
                                   ("meas_flag", "run op.cir --meas", "unexpected argument '--meas'")]:
        with suite.case(name, "op.cir b4soi.sp meas_pass.cir") as c:
            c.invoke(command, 2, reason=pattern)
            if name == "models":
                info = c.json("info b4soi.sp --models --json", "rspice.info")
                require(info["models"] == ["NS"], "missing model inspection")
            else:
                output = c.invoke("run meas_pass.cir --meas-file measures.json")
                require("VMAX" in output, "default measurement missing")
                data = c.document(c.read("measures.json"), "rspice.measurements")
                near(data["measurements"][0]["value"], 1)
            for path in ("README.md", "crates/rspice-cli/README.md"):
                manual = (ROOT / path).read_text(encoding="utf8")
                if name == "meas_flag":
                    # --meas belongs only to results measure. Check deck-run
                    # examples including shell continuations independently.
                    manual = manual.replace("\\\n", " ")
                    manual = "\n".join(re.findall(r"\brspice\b[^\n]*?\brun\b[^\n]*", manual))
                forbidden = r"rspice models\b" if name == "models" else r"(?<![\w-])--meas(?![\w-])"
                require(not re.search(forbidden, manual), f"{path} still advertises {command}")
    with suite.case("docs") as c:
        caps = c.json("capabilities --json", "rspice.capabilities")
        for path in ("README.md", "crates/rspice-cli/README.md"):
            manual = (ROOT / path).read_text(encoding="utf8")
            table = manual.split("<!-- CLI commands from Clap -->")[1].split("<!-- end CLI commands -->")[0]
            require(re.findall(r"(?m)^\| `(?:rspice )?([\w-]+)`", table) == caps["commands"],
                    f"{path} command inventory differs from executable")
            for term in ("--features generated-veriloga-catalog", "--version --verbose",
                         "--models --json", "--meas-file"):
                require(term in manual, f"{path} missing {term}")
        config = manual.split("## Configuration file")[1].split("```toml")[1].split("```")[0]
        require(not re.search(r"(?m)^max_timestep\s*=", config), "maximum timestep defaults to unset")
        c.write("documented.toml", config)
        help_text = c.invoke("run --help")
        for heading in ("Solver", "HDL", "RF and analog analyses", "Verification exceptions",
                        "Storage and output", "Reporting", "Diagnostics"):
            require(f"{heading}:" in help_text, f"missing help group {heading}")
        deck = re.search(r"(?ms)^  (\* RC circuit.*?^  \.end)$", help_text).group(1)
        c.write("demo.cir", deck.replace("\n  ", "\n") + "\n")
        local, ci = re.findall(r"(?m)^  rspice (run demo\.cir .*)$", help_text)
        c.invoke(local, config="documented.toml")
        require(c.read("demo.csv").startswith("time,"), "local example did not write CSV")
        c.invoke(ci, config="documented.toml")
        require(c.document(c.out)["passed"] and "PEAK" in c.read("checks.xml"), "invalid CI example")
        help_text = c.invoke("study --help")
        require("version 2" in help_text and "version 3" in help_text,
                "study help does not name both schema versions")
        for shell in ("bash", "zsh", "fish", "elvish", "powershell"):
            script = c.invoke("completions " + shell)
            require(all(name in script for name in caps["commands"]), f"incomplete {shell} completions")


def protection(suite):
    with suite.case("timeout", "rc.sp") as c:
        c.invoke("run rc.sp --timeout 1n --summary -", 124, reason="timed out|timeout")
        if c.out:
            doc = c.document(c.out)
            require(doc["passed"] is False and doc["aborted"] == "timeout", "wrong timeout summary")

    for name, command, files, outputs in (
        ("check_timings_alias", "check op.cir --timings op.cir", "op.cir", ""),
        ("run_timings_alias", "run op.cir --timings op.cir", "op.cir", ""),
        ("timings_result_alias", "run op.cir -o bias.csv -f csv --timings bias.csv", "op.cir", "bias.csv"),
        ("normal_result_alias", "run op.cir -o op.cir", "op.cir", ""),
        ("transcript_alias", "run mixed.cir -o wave.csv -f csv --report-format junit "
         "--report-file wave.hdl.log", "talker.va mixed.cir", "wave.csv wave.hdl.log"),
    ):
        with suite.case(name, files) as c:
            before = {p.name: digest(p) for p in c.path.iterdir()}
            try:
                c.invoke(command, 2, reason="overwrite|same|conflict|collision|destination|distinct")
            finally:
                after = {p.name: digest(p) for p in c.path.iterdir() if p.is_file()}
                c.record["files_preserved"] = before == after
            require(before == after, "an alias changed files")
            require(not any((c.path / f).exists() for f in outputs.split()), "alias was published")
    with suite.case("missing_timings_directory", "op.cir") as c:
        c.invoke("run op.cir --summary - --timings missing/t.json",
                 (0, 73, 74), reason="missing[/\\\\]t.json")
        if c.code == 0:
            summary(c, "op.cir", [True])
            require(decode(c.read("missing/t.json"))["schema"] == "rspice-timings/1", "missing timings")
        elif c.out:
            require(c.document(c.out)["passed"] is False, "success receipt before failed publication")

    output = "--summary reused.json --report-format junit --report-file reused.xml"
    previous = {}
    with suite.case("reuse_good", "op.cir", "reuse") as c:
        c.invoke("run op.cir " + output)
        summary(c, "op.cir", [True], text=c.read("reused.json"))
        previous = {f: digest(c.path / f) for f in ("reused.json", "reused.xml")}
        junit(c.read("reused.xml"), checks=[], invocation=c.invocation)
    with suite.case("reuse_bad", group="reuse") as c:
        c.invoke("run absent.cir " + output, 66, reason=r"absent\.cir")
        require(previous and all(digest(c.path / f) == v for f, v in previous.items()),
                "failed run replaced the previous evidence")


def validation(suite):
    for name in ("unsupported_only", "unsupported_beside_op", "unsupported_step"):
        with suite.case(name, name + ".cir") as c:
            c.invoke(f"run {name}.cir --summary - --report-format junit --report-file {name}.xml "
                     "-o invalid.csv -f csv", 69, reason=r"\.HBAC")
            require(c.error["line"] and c.error["capability"] and not list(c.path.glob("*.csv")),
                    "missing unsupported card or published an analysis")
            if c.out:
                require(c.document(c.out)["passed"] is False, "unsupported deck passed")
    for file, reason in (("control.cir", "unclosed|unterminated|endif"), ("tb.v", "HDL|Verilog")):
        with suite.case("check_" + file, file) as c:
            doc = c.json(f"check {file} --strict --json", "rspice.check", 65, reason=reason)
            require(doc["strict_valid"] is False and doc["errors"], "invalid input accepted")
            if file == "control.cir":
                require(c.error["line"] and "if" in c.error["message"].lower(), "missing if location")
            else:
                require("hdl" in (c.error["message"] + (c.error["suggestion"] or "")).lower(),
                        "no supported HDL route suggested")
        with suite.case("run_" + file, file) as c:
            c.invoke(f"run {file} --summary - -o invalid.csv -f csv", 65, reason=reason)
            require(not (c.path / "invalid.csv").exists(), "fabricated result")
            if c.out:
                require(c.document(c.out)["passed"] is False, "success on invalid source")
    if suite.packaged:
        return
    with suite.case("strict", "unsupported_beside_op.cir") as c:
        doc = c.json("check unsupported_beside_op.cir --strict --json", "rspice.check",
                     2, reason=r"\.HBAC")
        require(doc["strict_valid"] is False and any(
            w["code"] and w["line"] == 5 and ".HBAC" in w["message"]
            for w in doc["warnings"] + doc["errors"]
        ), "strict validation missed HBAC")
    with suite.case("converter_warnings", "clock.cir clock.v") as c:
        doc = c.json("check clock.cir --strict --json --converters", "rspice.check",
                     2, reason="supply|converter")
        warnings = " ".join(w["message"] for w in doc["warnings"] if w["code"])
        require(doc["strict_valid"] is False and "3.3" in warnings and "d2a" in warnings.lower()
                and any(item["kind"] == "d2a" for item in doc["converters"]), "missing D/A warning")


def studies(suite):
    from . import planning
    planning.cases(suite)
    if not suite.packaged:
        planning.verification(suite)

    for v in (1, 2):
        with suite.case(f"study_v{v}", "study.json study.cir") as c:
            if v == 1:
                c.replace("study.json", '"schema_version": 2', '"schema_version": 1')
            doc = c.json("study plan study.json --json", "rspice.study.plan", 65 if v == 1 else 0,
                         reason="version 1.*versions are 2 and 3")
            require(doc["valid"] is (v == 2), "wrong study verdict")
            if v == 2:
                require(doc["study_schema_version"] == 2 and doc["task_count"] == 1
                        and doc["study_id"] == decode(c.read("study.json"))["id"]
                        and [t["id"] for t in doc["tasks"]] == ["bias"], "wrong task graph")
    with suite.case("study_assert", "study.cir wave.json") as c:
        c.replace("study.cir", ".end", ".assert rail expr='V(out)' max=0.5 level=error\n.end")
        doc = c.json("study run wave.json -o study-result.json --json", "rspice.study.run",
                     3, reason="rail|assert")
        require(doc["success"] is False, "study with a failed check succeeded")
        result = c.document(c.read("study-result.json"), "rspice.study.results")
        [run] = result["results"]["runs"]
        [task] = run["analyses"]
        [check] = task["checks"]["assertions"]
        require(task["label"] == "wave" and check["name"] == "rail" and check["level"] == "error",
                "wrong task or assertion")
        [violation] = check["violations"]
        near(violation["start"], 0)
        near(violation["extreme"], 1)


def study_scope(suite):
    import json

    with suite.case("study_scope", "study.json wave.json") as c:
        doc = decode(c.read("study.json"))
        doc["schema_version"] = 3
        doc["circuit"]["models"] = [{"path": "load.va", "module": "Load", "alias": "sink"}]
        doc["tasks"] = [{"id": "response", "analysis": {"Ac": {
            "start_freq": 1, "stop_freq": 1000, "points_per_unit": 5, "sweep": "Decade"}}}]
        c.write("study.cir", "Loaded divider\n.param RIN=1000\n"
                "V1 in 0 DC 1 AC 1\nR1 in out {RIN}\nX1 out 0 sink\n.end\n")
        c.write("load.va", '`include "values.vh"\nmodule Load(p,n); inout p,n; electrical p,n; '
                "analog I(p,n)<+V(p,n)/`R; endmodule\n")
        c.write("values.vh", "`define R 1000.0\n")

        def save(axis):
            doc["axis"] = axis
            c.write("study.json", json.dumps(doc))

        def samples(name, expected):
            header, *rows = csv.reader(io.StringIO(c.read(name)), strict=True)
            if rows and rows[-1][0] == "# RSpiceTableLayoutV2":
                layout = decode(rows.pop()[1])
                require([v["name"] for v in layout["columns"]] == header, "wrong exported layout")
            require(header == expected and rows, f"wrong or missing sampled table in {name}")
            return rows

        values = [1000, 3000]
        save(dict(kind="sweep", parameter="RIN", values=values))
        plan = c.json("study plan study.json --json", "rspice.study.plan")
        require(plan["study_schema_version"] == 3 and plan["task_count"] == plan["point_count"] == 2,
                "study graph did not expand")
        [binding] = plan["models"]["bindings"]
        require(binding["module"] == "Load" and binding["alias"] == "sink"
                and re.fullmatch(r"[a-f0-9]{64}", binding["artifact_digest"])
                and {s["sha256"] for s in plan["models"]["sources"]}
                == {digest(c.path / name) for name in ("load.va", "values.vh")},
                "missing compiled model closure")
        summary = c.json("study run study.json -o index.json --json", "rspice.study.run")
        index = c.document(c.read("index.json"), "rspice.study.index")
        require(index["success"] is summary["success"] is True and index["axis"] == doc["axis"]
                and len(index["points"]) == 2, "missing study point")
        tasks = []
        for point, planned, ohms in zip(index["points"], plan["points"], values, strict=True):
            name = point["path"]
            require(point["sha256"] == digest(c.path / name), "study point digest mismatch")
            saved = c.document(c.read(name), "rspice.study.results")
            preparation = saved["preparation"]
            near(preparation["coordinate"]["value"], ohms)
            require(preparation["snapshot_digest"] == planned["snapshot_digest"]
                    and preparation["models"] == plan["models"], "executed another preparation")
            [task] = saved["task_outcomes"]
            tasks.append((name, task, ohms))
        for name, task, ohms in tasks:
            view = c.json(["results", "inspect", name, "--json"], "rspice.results.inspect")
            [section] = view["sections"]
            require(view["remeasurable"] is False and section["name"] == task["id"] == "response"
                    and section["instance_id"] == task["instance_id"] and section["status"] == "passed"
                    and section["rows"] == 16, "wrong retained task")
            c.invoke(["convert", name, "gain.csv", "--section", "response",
                      "--variables", "V(out)", "--to", "csv"])
            rows = samples("gain.csv", ["frequency", "Re(V(OUT))", "Im(V(OUT))"])
            require(len(rows) == 16, "missing complex study samples")
            for i, (frequency, real, imag) in enumerate(rows):
                near(float(frequency), 10 ** (i / 5), 1e-5)
                near(float(real), 1000 / (1000 + ohms))
                near(float(imag), 0)

        c.write("one.toml", "[resources]\nmax_batch_runs = 1\n")
        c.invoke("study plan study.json", 75, config="one.toml", reason="batch")
        c.write("device.lib", ".lib slow\n.param C=1p\n.endl slow\n"
                ".lib fast\n.param C=2p\n.endl fast\n")
        save(dict(kind="corner", library="device.lib", sections=["slow", "fast"]))
        corners = c.json("study plan study.json --json", "rspice.study.plan")
        require([p["coordinate"]["section"] for p in corners["points"]] == ["slow", "fast"],
                "wrong corner sections")
        save(dict(kind="monte_carlo", start=1, trials=2, seed=42, parameters=["RIN"],
                  distribution="uniform", spread=0.1))
        mc = c.json("study plan study.json --json", "rspice.study.plan")
        draws = [p["coordinate"] for p in mc["points"]]
        require([d["trial"] for d in draws] == [1, 2]
                and all(900 <= d["parameters"]["RIN"] <= 1100 for d in draws),
                "wrong Monte Carlo range or draw")
        del doc["axis"]
        c.write("study.json", json.dumps(doc))
        before = digest(c.path / "values.vh")
        c.invoke("study run study.json -o values.vh", 2, reason="overwrite source")
        require(before == digest(c.path / "values.vh"), "replaced model header")
        doc["circuit"]["models"][0]["module"] = "Missing"
        c.write("study.json", json.dumps(doc))
        c.invoke("study check study.json", 65, reason="Missing")

        doc["circuit"]["models"][0]["module"] = "Load"
        doc["tasks"] = decode(c.read("wave.json"))["tasks"]
        c.write("study.json", json.dumps(doc))
        c.replace("study.cir", ".end", ".assert rail expr='V(out)' max=0.3 level=error\n.end")
        c.json("study run study.json -o failed.json --json", "rspice.study.run",
               3, reason="rail|assert")
        retained = c.document(c.read("failed.json"), "rspice.study.results")
        [failed] = c.json("results inspect failed.json --json", "rspice.results.inspect")["sections"]
        require(failed["name"] == "wave" and failed["status"] == "failed" and failed["reason"]
                == retained["task_outcomes"][0]["reason"], "lost study verification failure")
        c.invoke("convert failed.json wave.csv --section wave --variables V(out) --to csv")
        rows = samples("wave.csv", ["time", "V(OUT)"])
        require("failed verification" in c.err.lower() and len(rows) == failed["rows"] > 1,
                "missing failed waveform or warning")
        for _, sample in rows:
            near(float(sample), 0.5, 1e-9)


def publication(suite):
    with suite.case("cancel_publish", "op.cir meas_fail.cir") as c:
        c.replace("op.cir", ".end", ".tran 1p 1u 0 1p\n.end")
        for interrupt, code, status, category in (
                (False, 124, "timed_out", "timeout"), (True, 130, "interrupted", "cancellation")):
            deadline = 10 if interrupt else 0.25
            c.invoke(f"run op.cir --timeout {deadline} --no-store --summary stop.json "
                     "--meas-file stop-meas.json --report-file stop.xml --report-format junit",
                     code, interrupt=interrupt, reason="timed out|interrupt")
            require("Simulation complete" not in c.out, "announced premature success")
            doc = c.document(c.read("stop.json"), "rspice.run.summary")
            require(doc["status"] == status and doc["accepted"] is False
                    and doc["runs"][-1]["error_details"]["category"] == category,
                    "missing cancellation reason")
            report = c.document(c.read("stop-meas.json"), "rspice.measurements")
            require(report["accepted"] is False and report["failed"] == 1
                    and report["measurements"][-1]["name"] == "__rspice_run_status__",
                    "missing cancellation in measurements")
            junit(c.read("stop.xml"), checks=[("__rspice_run_status__", False)],
                  failed_runs=1, invocation=c.invocation)
        c.invoke("run meas_fail.cir --summary - --timings missing/time.json", 3, reason="vmax")
        require(not c.out and c.error["publication"]["exit_code"] == 73 and
                c.error["publication"]["code"] == "output_commit_failed",
                "publication failure hid primary verification cause")
    with suite.case("io_reuse", "op.cir") as c:
        destinations = ["time.json", "checks.xml", "measure.json", "receipt.json"]

        def run(files, *args, **kwargs):
            timings, checks, measurements, receipt = files
            c.invoke(f"run op.cir --timings {timings} --report-file {checks} --report-format junit "
                     f"--meas-file {measurements} --summary {receipt}", *args, **kwargs)

        run(destinations)
        summary(c, "op.cir", [True], text=c.read("receipt.json"))
        junit(c.read("checks.xml"), checks=[], invocation=c.invocation)
        c.document(c.read("measure.json"), "rspice.measurements")
        require(decode(c.read("time.json"))["run_id"] == c.invocation, "unmatched timing record")
        prior = {path: digest(c.path / path) for path in destinations}
        c.record["prior_sha256"] = prior
        for i, name in enumerate(destinations):
            broken = destinations.copy()
            broken[i] = "missing/" + name
            run(broken, 73, reason=re.escape(name))
            require(not (c.path / broken[i]).exists() and "Simulation complete" not in c.out,
                    "published a premature success")
            require(prior == {path: digest(c.path / path) for path in destinations},
                    f"prior group changed on failure staging {name}")


def streams(suite):
    from .signals import RC, store, table

    with suite.case("streams", "op.cir mixed.cir talker.va sweep.cir") as c:
        name = "résultat Ω 1.cir"
        c.write(name, c.read("op.cir"))
        c.invoke(["run", name, "-o", "-", "-f", "csv"])
        operating_point(c.out, 1)
        c.invoke("run op.cir -o ./- -f csv -q")
        operating_point(c.read("-"), 1)
        before = digest(c.path / "-")
        for command in ("run op.cir -f raw", "run sweep.cir -f csv",
                        "run op.cir -f tsv --meas-file -"):
            c.invoke(command + " -o -", 2, reason="stdout|stream")
            require(not c.out and digest(c.path / "-") == before, "conflict wrote a payload")
        c.replace("talker.va", '$display("t=%0t", $time);',
                  '$display("hello"); $error("failed test");')
        c.invoke("run mixed.cir -o - -f csv --timings -", 3, reason=r"\$error")
        records = [c.document(line) for line in c.err.splitlines()]
        for expected in ("hello", "failed test"):
            require(any(doc.get("diagnostic", {}).get("code") == "hdl" and
                        expected in doc["diagnostic"]["message"] for doc in records),
                    "missing typed HDL text")
        [timing] = [doc for doc in records if doc.get("schema") == "rspice.timings"]
        require(timing["timings"]["run_id"] == c.invocation and "error" in records[-1],
                "missing or uncorrelated timing and fatal records")
        require(c.out.startswith("time,") and "hello" not in c.out
                and not (c.path / "-.hdl.log").exists() and digest(c.path / "-") == before,
                "HDL contaminated the payload or wrote dash artifacts")
    if suite.packaged:
        return
    with suite.case("storage", "rc.sp chunks.cir") as c:
        # Redirect all supported temporary-directory variables into this case.
        tmp = c.path / "scratch space"
        tmp.mkdir()
        env = {key: str(tmp) for key in ("TMP", "TEMP", "TMPDIR")}
        doc = c.json("run rc.sp -o transient.csv -f csv --summary -", "rspice.run.summary")
        [receipt] = doc["stores"]
        count = store(c.path / "transient.rsr")
        require(receipt["rows"] == count and receipt["bytes"] > 0 and receipt["digest"]
                and receipt["stopped"] is None, "missing complete store receipt")
        expected = table(c.read("transient.csv"), RC, count)
        c.record["store"] = receipt
        c.invoke("run rc.sp -o - -f csv --summary stream.json", env=env)
        require(table(c.out, RC, count) == expected and not any(tmp.glob(".rspice-store-*")),
                "temporary stream run changed results or leaked a store")
        require(c.document(c.read("stream.json"), "rspice.run.summary")["stores"] == []
                and not (c.path / "-.rsr").exists(), "unexpected persistent stdout store")
        c.invoke("run rc.sp -o clean.csv -f csv --no-store")
        require(not (c.path / "clean.rsr").exists() and table(c.read("clean.csv"), RC) == expected,
                "--no-store retained a store or changed samples")
        c.invoke("run chunks.cir -o split.csv -f csv --checkpoint state --tran-stop 25u")
        near(table(c.read("split.csv"), RC)[-1][0], 25e-6)
        require((c.path / "state").stat().st_size > 0, "missing checkpoint")
        c.invoke("run chunks.cir -o split.csv -f csv --resume state")
        rows = table(c.read("split.csv"), RC, store(c.path / "split.rsr"))
        near(rows[0][0], 0)
        near(rows[-1][0], 100e-6)
        segment = c.path / "split.rsr/runs/000000.rsr"
        with segment.open("r+b") as file:
            file.truncate(segment.stat().st_size * 3 // 4)
        c.invoke("--error-format json convert split.rsr recovered.csv --to csv")
        notes = [c.document(line) for line in c.err.splitlines()]
        require(any(doc.get("diagnostic", {}).get("code") == "results_store_unverified"
                    for doc in notes), "a truncated store lacked a recovery warning")
        partial = table(c.read("recovered.csv"), RC)
        require(len(partial) < len(rows) and rows[:len(partial)] == partial,
                "recovery returned more than the intact prefix")
        c.record["recovered_rows"] = len(partial)


def native_netlist(suite):
    with suite.case("native_netlist", "bench.rspiceproj vendor.inc params.inc") as c:
        # Change the saved root so ignoring the explicit top cannot pass.
        project = decode(c.read("bench.rspiceproj"))
        project["workspace"]["project"]["top_cell"] = "load"
        c.write("bench.rspiceproj", json.dumps(project))
        export = "--isolated netlist bench.rspiceproj -o test.cir"
        top = export + " --top user/top/schematic"
        doc = c.json(top + " --summary -", "rspice.project.netlist")
        deck = c.read("test.cir").splitlines()
        require(doc["schema_version"] == 1 and doc["top"] == "user/top/schematic"
                and doc["deck"]["sha256"] == digest(c.path / "test.cir")
                and doc["project"]["sha256"] == digest(c.path / "bench.rspiceproj"),
                "incorrect exported deck or source identity")
        require([edge["requested"] for edge in doc["includes"]] == ["vendor.inc", "params.inc"]
                and any("dkit" in card.lower() and ".model" in card.lower() for card in deck)
                and doc["models"] and doc["model_sources"], "missing model or include closure")
        bindings = {b["instance"]: b for b in doc["bindings"]}
        placed = bindings["/Xload/Xgain"]["hdl"]
        [hdl] = doc["hdl"]
        require(placed["module"] == hdl["module"] == "gain" and placed["alias"] == hdl["alias"]
                and digest(c.path / hdl["path"]) == hdl["files"][0]["sha256"],
                "missing HDL binding or wrong HDL bytes")
        require(any(row.get("component") == 12 and row["cell_view"] == "user/load/schematic"
                    and deck[row["line"] - 1].split() == ["Xgain", "p", "n", hdl["alias"]]
                    for row in doc["source_map"]), "subcircuit instance missing from source map")
        c.invoke("--isolated run test.cir --format csv -o op.csv")
        values = {name.upper(): float(value) for name, value in list(csv.reader(c.read("op.csv").splitlines()))[1:]}
        near(values["V(OUT)"], 0.5)
        near(values["V(IN)"], 1.0)
        c.invoke(top + " --summary params.inc", 2, reason="source")
        c.invoke(export + " --top user/missing/schematic", 65, reason="missing")
        (c.path / "params.inc").unlink()
        c.invoke(top, 65, reason="params.inc")
        c.write("params.inc", ".param vscale=1\n")
        child = project["workspace"]["schematic_buffers"]["user/load/schematic"]
        child["components"][2]["library_cell"]["cell"] = "broken_gain"
        c.write("bench.rspiceproj", json.dumps(project))
        c.invoke(top, 65, reason="user/broken_gain/veriloga")
        require(digest(c.path / "test.cir") == doc["deck"]["sha256"]
                and not (c.path / "test.cir.json").exists(), "failed export replaced artifacts")
