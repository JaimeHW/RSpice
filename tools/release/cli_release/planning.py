"""Check that preparation is observable, deterministic and side-effect free."""
import re

from .runner import digest, near, require

PLAN = "rspice.run.plan"
SUMMARY = "rspice.run.summary"


def cases(suite):
    with suite.case("isolation") as c:
        c.write("deck.cir", "temperature\nV1 out 0 1\nR1 out 0 1k\n.op\n.meas op t param='TEMP'\n.end\n")
        c.write("ci.toml", "[simulation]\ntemperature=43.0\n")
        c.write(".rspicerc", "invalid=[")
        hostile = {"RSPICE_TEMPERATURE": "99", "RSPICE_INCLUDE_PATH": "untrusted",
                   "RSPICE_LIBRARY_PATH": "untrusted", "RSPICE_MAX_BATCH_RUNS": "broken",
                   "RSPICE_SOLVER": "private-solver-value", "NGSPICE_INPUT_DIR": "untrusted"}
        run = "run deck.cir --summary -"
        def temperature(data):
            return data["runs"][0]["measurements"][0]["value"]
        protected = c.json("--isolated " + run, SUMMARY, config=None, env=hostile)
        require("private-solver-value" not in c.out + c.err, "ambient setting disclosed")
        clean = c.json("--isolated " + run, SUMMARY, config=None)
        require(protected["plan_digest"] == clean["plan_digest"], "ambient values changed isolated plan")
        near(temperature(clean), temperature(protected))
        explicit = c.json("--isolated " + run, SUMMARY, config="ci.toml", env=hostile)
        near(temperature(explicit), 43)
        normal = c.json(run, SUMMARY, config="ci.toml", env={"RSPICE_TEMPERATURE": "99"})
        near(temperature(normal), 99)

    with suite.case("dry_run", "corner.cir corners.lib mixed.cir talker.va") as c:
        c.write("axes.cir", "conditional\n.param p=1\nV1 out 0 {p}\nR1 out 0 1k\n"
                ".if (p>1)\nR2 out y 1k\nR3 y 0 1k\n.endif\n.step param p list 1 2\n"
                ".op\n.meas op voltage max V(out)\n.assert rail expr='V(out)' max=3 level=error\n.end\n")
        c.replace("corner.cir", "max=6", "max=9")
        for name, flags in [("axes", ""), ("corner", "--corners tt,ss -j 2 --corner-lib corners.lib")]:
            cmd = f"--isolated run {name}.cir {flags} -o {name}.csv -f csv --summary -"
            before = set(c.path.iterdir())
            plan = c.json(cmd + " --dry-run", PLAN)
            require(plan["schema_version"] == 1 and plan["status"] == "planned" and
                    set(c.path.iterdir()) == before, "dry run published artifacts or wrong status")
            run = c.json(cmd, SUMMARY)
            require(plan["plan_digest"] == run["plan_digest"] and
                    plan["reproducibility"] == run["reproducibility"] and
                    plan["execution"] == run["execution"], "execution settings differ from plan")
            require(plan["expected_checks"] == run["expected_checks"] and
                    plan["expected_checks"]["assertions"] == run["counts"]["assertions"] == 2 and
                    plan["expected_checks"]["measurements"] == run["counts"]["measurements"],
                    "required checks differ from execution")
            def identity(data):
                return [(r["name"], r["coordinate"], [a["id"] for a in r["analyses"]]) for r in data["runs"]]
            require(identity(plan) == identity(run) and len(plan["runs"]) == 2, "incorrect identities")
            outputs = {entry["path"] for entry in plan["outputs"]}
            require(len(run["outputs"]) >= 2 and set(run["outputs"]) <= outputs,
                    "published artifact was not planned")
            if name == "axes":
                require([run["axes"][0]["value"] for run in plan["runs"]] == [1, 2], "bad step values")
        c.replace("talker.va", '#(1:2:3) $display("t=%0t", $time);', '$fatal(1,"unexpected execution");')
        before = set(c.path.iterdir())
        plan = c.json("--isolated run mixed.cir --dry-run --summary - -o wave.csv -f csv "
                      "--timings time.json --meas-file measures.json", PLAN)
        require(set(c.path.iterdir()) == before and plan["reproducibility"]["dynamic_work"]
                and "unexpected execution" not in c.err + c.out, "dry run executed HDL or published output")

    with suite.case("reproducible") as c:
        for root in ("a", "b"):
            (c.path / root).mkdir()
            c.write(root + "/ci.toml", "[simulation]\ntemperature=44.0\n")
            c.write(root + "/device.inc", ".model rm R(RSH=1000)\n")
            c.write(root + "/value.inc", ".param k=1\n")
            c.write(root + "/deck.cir", "seed\n.include value.inc\n.include device.inc\n"
                    "V1 out 0 {k}\nR1 out 0 rm L=1 W=1\n.op\n.end\n")
        def prepare(root):
            plan = c.json(f"--isolated run {root}/deck.cir --dry-run --summary - --seed 77 "
                          "--monte-carlo 3 --reltol 1e-6", PLAN, config=root + "/ci.toml",
                          env={"RSPICE_PRIVATE": "unrelated-token", "PRIVATE_TOKEN": "unrelated-token"})
            require("unrelated-token" not in c.err + c.out and re.fullmatch("[0-9a-f]{64}", plan["plan_digest"]),
                    "volatile data in plan or incorrect digest")
            info = plan["reproducibility"]
            files = {d["path"]: d["sha256"] for d in info["dependencies"]}
            for file in ("device.inc", "value.inc", "deck.cir", "ci.toml"):
                require(files[file] == digest(c.path / root / file), "incorrect dependency digest")
            settings = info["settings"][plan["runs"][0]["settings_id"]]
            near(settings["temperature_c"], 44)
            near(settings["numerics"]["reltol"], 1e-6)
            require(settings["seeds"]["monte_carlo"][0]["seed"] == 77
                    and info["features"]["generated_veriloga_catalog"] is (suite.build == "catalog")
                    and info["configuration"]["files"] == ["ci.toml"], "settings missing from plan")
            return plan["plan_digest"]
        original = prepare("a")
        require(prepare("b") == original, "directory or process ID changed digest")
        c.replace("b/value.inc", "k=1", "k=2")
        changed = prepare("b")
        require(changed != original, "changed include not detected")
        c.replace("b/device.inc", "RSH=1000", "RSH=2000")
        require(prepare("b") not in (original, changed), "changed model not detected")


def verification(suite):
    """Source-checkout regressions for coordinate and task ownership."""
    with suite.case("implicit_meas") as c:
        reference = None
        for op in [".op", ""]:
            c.write("implicit.cir", "implicit\n.param p=1\nV1 out 0 {p}\nR1 out 0 1k\n"
                    ".if (p>1)\nR2 out y 1k\nR3 y 0 1k\n.endif\n.step param p list 1 2\n"
                    f"{op}\n.meas op voltage max V(out)\n.end\n")
            run = c.json("run implicit.cir --meas-file values.json --summary -", SUMMARY)
            values = c.document(c.read("values.json"), "rspice.measurements")["measurements"]
            require(len(values) == len(run["runs"]) == 2, "missing or duplicate measurements")
            observed = []
            for n, (point, value) in enumerate(zip(run["runs"], values), 1):
                require(value["name"] == "VOLTAGE" and value["run"] == point["name"] and
                        value["source"]["analysis_id"] == "op-001" and
                        len(point["measurements"]) == 1, "wrong measurement or run identity")
                near(value["value"], n)
                observed.append((point["name"], point["coordinate"], value["value"]))
            require(reference is None or reference == observed, "implicit OP changed labels or values")
            reference = observed

    with suite.case("study_dependencies", "wave.json study.cir") as c:
        import json
        from .runner import decode

        c.replace("study.cir", ".end", ".assert rail expr='V(out)' max=0.5 level=error\n.end")
        data = decode(c.read("wave.json"))
        data["tasks"].extend([
            {"id": "spectrum", "depends_on": ["wave"], "analysis": {"Fft": {"request": {
                "output": "V(out)", "points": 16, "window": "RECT", "start": 0.0, "stop": 1e-8}}}},
            {"id": "after", "depends_on": ["spectrum"], "analysis": "DcOp"},
            {"id": "independent", "analysis": {"Ac": {
                "start_freq": 1.0, "stop_freq": 1000.0, "points_per_unit": 5, "sweep": "Decade"}}}
        ])
        c.write("wave.json", json.dumps(data))
        summary = c.json("study run wave.json -o result.json --json", "rspice.study.run",
                         3, reason="rail|assert")
        saved = decode(c.read("result.json"))
        require(saved["success"] is summary["success"] is False and
                saved["task_outcomes"] == summary["task_outcomes"], "study verdict mismatch")
        tasks = {t["id"]: t for t in summary["task_outcomes"]}
        require(len(tasks) == len(summary["task_outcomes"]) == 4, "task inventory mismatch")
        for key, status, reason in [("wave", "failed", "rail"), ("spectrum", "skipped", "wave"),
                                    ("after", "skipped", "spectrum"), ("independent", "passed", "")]:
            require(tasks[key]["status"] == status and (not reason or reason in tasks[key]["reason"]),
                    f"wrong dependent status or reason for {key}")
