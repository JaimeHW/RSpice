"""Point, analysis and testbench outcomes that hardware CI depends on."""

import re
from collections import Counter

from .decks import operating_point
from .reports import junit, summary, tap, validate_shape
from .runner import ROOT, decode, near, require

RAIL = ("op", "V(out)", 1)


def prepare_error(c):
    c.write("hdl_error.cir", c.read("mixed.cir"))
    c.replace("talker.va", '", $time);', '", $time);\n    #1 $error("mismatch");')


def reports(suite):
    for name in ("rail", "step_implicit", "step_explicit", "meas_fail", "meas_pass", "hdl_error"):
        deck = name + ".cir"
        with suite.case(name, "mixed.cir talker.va" if name == "hdl_error" else deck) as c:
            count = 2 if name.startswith("step_") else 1
            passed = name == "meas_pass"
            if name == "hdl_error":
                prepare_error(c)
                token, reason = "mismatch", "hdl"
                expected = {"hdl": ("error", "mismatch", "talker.va", 3e-9)}
            elif name.startswith("meas_"):
                token = reason = "VMAX"
                expected = {"measures": [("VMAX", 1, passed)]}
            else:
                token = reason = "rail"
                expected = {"assertions": [RAIL] * count}
            c.invoke(f"run {deck} --summary - --report-format junit --report-file checks.xml",
                     0 if passed else 3, reason=reason)
            summary(c, deck, [passed] * count, **expected)
            junit(c.read("checks.xml"), checks=[(token, passed)] * count, runs=count,
                  failed_runs=0 if passed else count)

    for name, token in (("rail", "rail"), ("hdl_error", "mismatch"), ("meas_fail", "VMAX")):
        with suite.case(name + "_tap", "mixed.cir talker.va" if name == "hdl_error" else name + ".cir") as c:
            if name == "hdl_error":
                prepare_error(c)
            c.invoke(f"run {name}.cir --report-format tap --report-file checks.tap", 3)
            tap(c.read("checks.tap"), token)

    for jobs in (1, 2):
        with suite.case(f"corners_{jobs}", "corner.cir corners.lib") as c:
            c.invoke(f"run corner.cir --corners tt,ss -j {jobs} --corner-lib corners.lib "
                     "--summary corners.json -o corner.csv -f csv", 3, reason="rail")
            doc = summary(c, "corner.cir", [True, False], text=c.read("corners.json"),
                          assertions=[("op", "V(out)", None), ("op", "V(out)", 7.5)])
            require(doc["execution"]["workers"] == jobs and len(doc["outputs"]) == 2,
                    "wrong corner count or schedule")
            for name, voltage, status in (("tt", 5, "PASS"), ("ss", 7.5, "FAIL")):
                [file] = [f for f in doc["outputs"] if name in f]
                rows = dict(row.split(",") for row in c.read(file).splitlines())
                near(float(rows["V(OUT)"]), voltage)
                require(re.search(rf"\b{name}\b.*\b{status}\b", c.out, re.I),
                        f"wrong {name} status in text output")

    with suite.case("duplicate_cases", "twice.cir") as c:
        c.invoke("run twice.cir --report-format junit --report-file twice.xml --summary -",
                 3, reason="PEAK")
        doc = summary(c, "twice.cir", [False], measures=[("PEAK", 1, True), ("PEAK", 2, False)])
        first, second = doc["runs"][0]["measurements"]
        sources = [item.get("source") for item in (first, second)]
        require(all(isinstance(source, dict) and source.get("kind") == "measurement"
                    and source.get("analysis_id") for source in sources)
                and sources[0]["analysis_id"] != sources[1]["analysis_id"]
                and sources[0]["occurrence"] != sources[1]["occurrence"],
                "missing PEAK identities")
        junit(c.read("twice.xml"), checks=[("PEAK", True), ("PEAK", False)], failed_runs=1)


def inputs(suite):
    for name in ("flag", "deck", "env"):
        with suite.case("temp_" + name, "hot.cir") as c:
            if name == "deck":
                c.replace("hot.cir", ".if", ".options temp=125\n.if")
            env = {"RSPICE_TEMPERATURE": "125"} if name == "env" else {}
            flag = "--temp 125" if name == "flag" else ""
            c.invoke(f"run hot.cir {flag} -o hot.csv -f csv", 3, reason="rail", env=env)
            operating_point(c.read("hot.csv"), 1.2)

    for name in ("override", "literal"):
        with suite.case("define_" + name, "define.cir") as c:
            if name == "literal":
                c.replace("define.cir", "k=2", "k=3")
            flag = "-D k=3" if name == "override" else ""
            c.invoke(f"run define.cir {flag} --summary -", 3, reason="rail")
            summary(c, "define.cir", [True, True, False],
                    measures=[("VAL", v, True) for v in (3, 6, 9)],
                    assertions=[("op", "V(out)", v) for v in (None, None, 9)])
    for name in ("ascending", "descending"):
        with suite.case("dc_" + name, "dc.cir") as c:
            if name == "descending":
                c.replace("dc.cir", "0 1 0.1", "1 0 -0.1")
            c.invoke("run dc.cir --summary -", 3, reason="rail")
            doc = summary(c, "dc.cir", [False], assertions=[("dc", "V(out)", 1)])
            span = doc["assertions"][0]["violations"][0]
            low, high = sorted([span["start"], span["end"]])
            near(low, 0.6)
            near(high, 1)
    with suite.case("dc_derived", "param.cir") as c:
        c.invoke("run param.cir --summary -", 3, reason="rail")
        summary(c, "param.cir", [False], assertions=[("dc", "p*2", 6)],
                measures=[(key, 6, True) for key in ("EXPECTED", "ACTUAL", "DIRECT")])


def hdl(suite):
    for time, mode in enumerate(("min", "typ", "max"), 1):
        if not suite.enabled("delay_" + mode):
            continue
        with suite.case("delay_" + mode, "min.cir talker.va") as c:
            c.invoke(f"run min.cir -q --hdl-delay-select {mode}")
            require(c.out.strip() == f"t={time}", f"expected t={time}, got {c.out[:100]}")
    for variant in ("default", "override"):
        if not suite.enabled("paths_" + variant):
            continue
        with suite.case("paths_" + variant, "paths.cir paths.va") as c:
            if variant == "override":
                c.replace("paths.cir", ".tran", ".options hdl_path_delays=0\n.tran")
            c.invoke("run paths.cir --hdl-path-delays yes -q")
            require([s for s in c.out.splitlines() if s.startswith("y=1")] == ["y=1 t=4"],
                    f"wrong delayed transition {c.out[:100]}")
        with suite.case("timing_" + variant, "setup.cir check.va") as c:
            if variant == "override":
                c.replace("setup.cir", ".tran", ".options hdl_timing_checks=0\n.tran")
            c.invoke("run setup.cir --hdl-timing-checks yes", 3)
            require("$setup" in c.err and "$error at 2 ns" in c.err and "setup violation" in c.err,
                    "wrong setup violation")
    with suite.case("wrapped_hdl", "wrapped.cir tb.v") as c:
        c.invoke("run wrapped.cir --summary -", 3)
        summary(c, "wrapped.cir", [False], hdl=("error", "failed", "tb.v", 0))
    for name, flags in (("plain", ""), ("file", "-o fatal.csv -f csv")):
        with suite.case("fatal_" + name, "fatal.cir trial.va") as c:
            c.invoke(f"run fatal.cir --summary - {flags}", 3)
            doc = summary(c, "fatal.cir", [False], hdl=("fatal", "trial failed", "trial.va", 2e-9))
            require(len(doc["outputs"]) == int(bool(flags)) and not list(c.path.glob("*tran-002*")),
                    "incorrect post-fatal output set")
            analyses = doc["runs"][0]["analyses"]
            require(len(analyses) == 2 and analyses[1]["status"] == "skipped"
                    and "fatal" in analyses[1]["reason"].lower(), "missing skip after fatal")
    for trial, jobs in enumerate((1, 2, 2, 2, 2, 2)):
        if not suite.enabled(f"parallel_{trial}"):
            continue
        with suite.case(f"parallel_{trial}", "parallel.cir trial.va") as c:
            c.invoke(f"run parallel.cir -j {jobs} -q --summary parallel.json", 3)
            c.record["sibling_completions"] = c.out.splitlines().count("passed")
            require(Counter(c.out.splitlines()) == Counter({"case=0": 2, "passed": 2, "case=1": 1}),
                    "missing or repeated sibling work")
            doc = summary(c, "parallel.cir", [True, False], text=c.read("parallel.json"),
                          hdl=("fatal", "trial failed", "trial.va", 2e-9))
            require(doc["execution"]["workers"] == jobs and "violation" in doc["runs"][1]["name"],
                    "wrong variant identity or schedule")


    inputs = "clock.cir clock.v design.v selftest.v source.vh bench.f fatal.v tb.v runaway.v"
    with suite.case("digital_cli", inputs) as c:
        bench = "hdl run --top selftest -I include -DEXPECTED=0 --hdl-delay-select max"
        (c.path / "include").mkdir()
        (c.path / "source.vh").rename(c.path / "include/source.vh")
        commands = [(9, "design.v selftest.v"), (9, "-f bench.f"), (15, "-f bench.f")]
        draws = []
        for seed, files in commands:
            text = c.invoke(f"{bench} --seed {seed} {files} +EXPECT=1 +EXPECT=0 -q")
            match = re.fullmatch(r"expect=1\nat=4000 random=(-?\d+)\nPASS", text.strip())
            require(match, f"wrong plusarg, timing or verdict: {text[:160]}")
            draws.append(match[1])
        require(draws[0] == draws[1] != draws[2], "seed or file-list disagreement")
        schema = "rspice.hdl.summary"
        failed = c.json(f"{bench} -f bench.f --summary -", schema, 3, reason="expected")
        require(failed["accepted"] is False and failed["hdl_failures"] == 1
                and failed["hdl_diagnostics"][0]["line"] == 14
                and failed["hdl_diagnostics"][0]["file"].endswith("selftest.v"),
                "macro not applied or failed check missing source")
        for file, reason, tick in (("fatal.v", "bad clock", 2000), ("tb.v", "failed", 0)):
            result = c.json(f"hdl run --top tb {file} --summary - "
                            "--report-format junit --report-file suite.xml",
                            schema, 3, reason=reason)
            require(result["accepted"] is False and result["hdl_failures"] == 1
                    and result["end_tick"] == tick
                    and result["hdl_diagnostics"][0]["file"] == file,
                    "wrong failing bench verdict or attribution")
            junit(c.read("suite.xml"), checks=[(reason, False)], failed_runs=1,
                  invocation=c.invocation)
        absent = c.json("hdl run --top missing clock.v --summary -", schema, 65, reason="missing")
        require(absent["passed"] is False and absent["error_details"]["code"] ==
                "hdl.invalid_input" and absent["end"] is None, "missing top was accepted")
        runaway = c.json("hdl run --top tb runaway.v --timeout 0.2 --summary -",
                         schema, 124, reason="timeout|timed out")
        require(runaway["passed"] is False and runaway["status"] == "timed_out",
                "infinite clock timeout lost")
        for time, tick in (("1n", 1000), ("1.9999n", 1000), ("2n", 2000)):
            stop = c.json(f"hdl run --top tb runaway.v --end-time {time} --summary -", schema)
            require(stop["end"] == "end_time" and stop["end_tick"] == tick
                    and stop["passed"] is True, "wrong fractional stop boundary")
        direct = c.json("hdl run --top tb clock.v --summary - --vcd direct.vcd", schema)
        require(direct["passed"] is True and direct["end_tick"] == 4, "wrong clock end")
        c.invoke("run clock.cir -o mixed.vcd -f vcd")
        for filename in ("direct.vcd", "mixed.vcd"):
            vcd = c.read(filename)
            require(re.search(r"\$timescale\s+1\s*ns\s+\$end", vcd)
                    and re.search(r"(?i)\$var \w+ 1 ! clk \$end", vcd)
                    and re.findall(r"(?m)^(?:#\d+|[01xz]!)$", vcd) ==
                    ["#0", "0!", "#2", "1!", "#4", "0!"], f"incorrect clock in {filename}")


def waivers(suite):
    with suite.case("waivers", "meas_fail.cir") as c:
        c.write("both.cir", c.read("meas_fail.cir").replace(
            ".end", ".assert rail expr='V(out)' max=0.5 level=error\n.end"))
        for deck, ok, options in (
            ("meas_fail.cir", True, "--allow-failed-meas"),
            ("meas_fail.cir", False, "--allow-nonfinite"),
            ("both.cir", False, "--allow-failed-meas --allow-nonfinite"),
        ):
            c.invoke(f"run {deck} {options} --summary -", 0 if ok else 3, reason="VMAX|rail")
            doc = summary(c, deck, [False], measures=[("VMAX", 1, False)],
                          assertions=[("tran", "V(out)", 1)] if deck == "both.cir" else [])
            require(doc["accepted"] is ok and doc["raw_passed"] is False
                    and doc["runs"][0]["accepted"] is ok
                    and doc["waivers"]["allow_nonfinite"]["analyses"] == 0
                    and doc["waivers"]["allow_failed_meas"]["measurements"]
                    == int("--allow-failed-meas" in options), "wrong run waiver scope")

        c.write("golden.csv", "time,V(out),V(ref)\n0,1,2\n1,2,3\n")
        c.write("short.csv", "time,V(out)\n0,1\n")
        for flags, ok in (("--ignore-missing", False), ("--allow-truncated", False),
                          ("--ignore-missing --allow-truncated", True)):
            doc = c.json(f"compare short.csv golden.csv --json {flags}", "rspice.comparison",
                         0 if ok else 3, reason="compar|differ|mismatch|signal")
            require(doc["raw_passed"] is False and doc["accepted"] is ok
                    and doc["waived_count"] == len(flags.split())
                    and {w["option"] for w in doc["waived_problems"]} == set(flags.split())
                    and doc["coverage"]["matched"]["names"] == ["V(out)"],
                    "wrong comparison waiver scope")
        for candidate in ("time,V(out)\n0,9\n", "time,I(new)\n0,1\n"):
            c.write("short.csv", candidate)
            doc = c.json("compare short.csv golden.csv --json --ignore-missing --allow-truncated",
                         "rspice.comparison", 3, reason="compar|differ|mismatch|signal")
            require(doc["raw_passed"] is False and doc["accepted"] is False,
                    "waived a numeric difference or empty coverage")


def contracts(suite):
    schema = decode((ROOT / "crates/rspice-cli/schemas/run-summary-v7.schema.json")
                    .read_text(encoding="utf8"))
    with suite.case("efficiency", "efficiency.cir") as c:
        for kind in ("junit", "tap"):
            c.invoke(f"run efficiency.cir -q --report-format {kind} --report-file checks.{kind} "
                     "--summary - --meas-file report.json", 3, reason="energy checksum")
            doc = summary(c, "efficiency.cir", [False])
            validate_shape(doc, schema)
            [entry] = doc["runs"][0]["efficiency"]
            require(doc["counts"]["failed_efficiency"] == 1 and "xspice" in entry["error"].lower(),
                    "missing energy checksum evidence")
            report = c.document(c.read("report.json"), "rspice.measurements")
            require(report["accepted"] is False and report["runs"][0]["failures"] == ["energy checksum"],
                    "measurement artifact omits energy failure")
            if kind == "junit":
                junit(c.read("checks.junit"), checks=[("energy checksum", False)], failed_runs=1,
                      invocation=c.invocation)
            else:
                tap(c.read("checks.tap"), "energy checksum")
    with suite.case("schema", "rc.sp") as c:
        c.invoke("run rc.sp --summary - --meas-file measure.json")
        doc = summary(c, "rc.sp", [True], measures=[("VPEAK", 4.999773, True, 1e-4),
                                                   ("RISETIME", 2.197212e-4, True, 1e-7)])
        validate_shape(doc, schema)
        measurements = c.document(c.read("measure.json"), "rspice.measurements")
        for counts in (doc["counts"], measurements):
            require(counts["measured"] == 2 and counts["verified"] == 0, "invented limits")
        for rows in (doc["runs"][0]["measurements"], measurements["measurements"]):
            require([(r["name"], r["unit"], r["classification"]) for r in rows] ==
                    [("VPEAK", "V", "measured"), ("RISETIME", "s", "measured")],
                    "missing observation units or classification")
