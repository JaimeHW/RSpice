"""Independent evidence checks for waveform conversion, comparison and promotion."""

import math
import re
import shutil
import statistics
import xml.etree.ElementTree as ET

from .reports import junit, summary
from .runner import decode, digest, near, number, require
from .signals import RC, STEP, events, first_step, noise, store, table


# The 10 ns ceiling in chunks.cir includes three shorter startup
# intervals. Keep the row and resource limits independent of the output.
CHUNK_ROWS = 10_004


def check_chunk_response(rows):
    """Closed-form zero-state response of the 1 kΩ, 1 µF low-pass filter."""
    tau = 1e-3
    omega = math.tau * 1000
    x = omega * tau
    previous = None
    for t, vin, vout, source, resistor, capacitor in rows:
        if previous is None:
            near(t, 0.0)
        else:
            require(0 < t - previous <= 1.000001e-8, "invalid chunk time grid")
        previous = t
        drive = math.sin(omega * t)
        response = (drive - x * math.cos(omega * t) + x * math.exp(-t / tau)) / (1 + x*x)
        current = (drive - response) / 1000
        near(vin, drive)
        near(vout, response, 1e-9)
        near(source, -current)
        near(resistor, current)
        near(capacitor, current)


def comparison(c, command, *, signals, points=None, passed=True, bless=False):
    doc = c.json(f"compare {command} --json", "rspice.comparison", 0 if passed else 3,
                 reason="compar|differ|mismatch|signal")
    require(doc["passed"] is passed and doc["accepted"] is passed and doc["blessed"] is bless,
            "wrong comparison verdict")
    if not bless:
        require(doc["comparison_passed"] is passed, "comparison and acceptance disagree")
        if passed:
            require(doc["num_differences"] == 0 and not doc["differences"] and not doc["problems"],
                    "reported differences on a match")
        else:
            require(doc["num_differences"] or doc["problems"], "failure without evidence")
    else:
        evidence = doc["approval"]
        require(evidence["verified"] and not doc["comparison_passed"]
                and evidence["projection"] == doc["projection"]
                and evidence["new_sha256"] == digest(c.path / command.split()[1])
                and evidence["source_coverage"]["matched"]["count"] >= signals,
                "missing or inconsistent verification of promoted data")
    # v1 counts the axis. A selection covering only the axis is not a signal match.
    count = doc["num_signals"] if "num_signals" in doc else doc["num_variables"] - 1
    c.record.update(signals=count, points=doc["num_points"])
    require(count == signals and (not passed or doc["num_points"] > 0),
            f"expected {signals} dependent signals, got {count}")
    if points is not None:
        require(doc["num_points"] == points, f"expected {points} points")
    return doc


def quickstart(suite):
    with suite.case("quickstart", "rc.sp", "rc") as c:
        c.invoke("run rc.sp -o rc.h5 -f hdf5 --summary - --report-format junit "
                 "--report-file rc.xml --timeout 60")
        doc = summary(c, "rc.sp", [True], measures=[("VPEAK", 4.999773, True, 1e-4),
                                                    ("RISETIME", 2.197212e-4, True, 1e-7)])
        junit(c.read("rc.xml"), checks=[("VPEAK", True), ("RISETIME", True)])
        [receipt] = doc["stores"]
        rows = store(c.path / "rc.rsr")
        require(receipt["path"] == "rc.rsr" and receipt["rows"] == rows
                and receipt["stopped"] is None and doc["outputs"] == ["rc.h5"],
                "incorrect RC output or store receipt")
        with (c.path / "rc.h5").open("rb") as f:
            require(f.read(8) == b"\x89HDF\r\n\x1a\n", "invalid HDF5 signature")
        c.record["rows"] = rows
    with suite.case("quick_convert", group="rc") as c:
        c.invoke("convert rc.h5 rc.csv --to csv")
        c.invoke("convert rc.rsr exact.csv --to csv")
        rows = table(c.read("rc.csv"), RC, store(c.path / "rc.rsr"))
        require(rows == table(c.read("exact.csv"), RC), "HDF5 and exact store differ")
        near(rows[0][0], 0)
        near(rows[-1][0], 1e-3)
        near(rows[-1][2], 4.999773, 1e-4)
        for _, source, out, iv, ir, ic in rows:
            near(ir, (source - out) / 1000, 1e-10)
            near(iv, -ir, 1e-10)
            near(ic, ir, 1e-10)
        c.record["rows"] = len(rows)
    with suite.case("quick_compare", group="rc") as c:
        rows = table(c.read("rc.csv"), RC)
        comparison(c, "rc.h5 rc.csv", signals=5, points=len(rows))
        require(rows[0][0] < rows[-1][0], "empty time range")


def digital(suite):
    for a, b in (("x", "x"), ("0", "1"), ("x", "z")):
        with suite.case("vcd_" + a + b, "x.vcd") as c:
            for value in {a, b} - {"x"}:
                c.write(value + ".vcd", c.read("x.vcd").replace("x!", value + "!"))
            doc = comparison(c, f"{a}.vcd {b}.vcd --abstol 0 --reltol 0", signals=1, passed=a == b)
            require(doc["projection"] == "native_events" and not doc["losses"],
                    "digital comparison must retain four-state events")
            if a != b:
                [difference] = doc["differences"]
                require("clk" in difference["variable"] and difference["tick"] == 1,
                        "wrong digital mismatch location")
                for side, value in (("result", a), ("golden", b)):
                    actual = difference[side]
                    require(actual == value or (value.isdigit() and actual == int(value)),
                            f"lost logic state {value}")
    with suite.case("vcd_names", "x.vcd") as c:
        c.write("case.vcd", c.read("x.vcd").replace("clk", "CLK"))
        doc = comparison(c, "case.vcd x.vcd", signals=0, passed=False)
        require(any("clk" in msg for msg in doc["problems"]), "missing scoped clock identity")
    with suite.case("axis_bless", "axis.csv") as c:
        c.invoke("compare axis.csv axis-golden.csv --bless --json", 3, reason="no dependent signals")
        require(not (c.path / "axis-golden.csv").exists(), "published a scale-only golden")
    with suite.case("axis_compare", "actual.csv axis.csv") as c:
        doc = comparison(c, "actual.csv axis.csv", signals=0, passed=False)
        require("no dependent signals" in " ".join(doc["problems"]).lower(), "wrong coverage error")
    if suite.packaged:
        return
    with suite.case("vcd_semantics") as c:
        header = ("$timescale 1 ns $end\n$scope module top $end\n"
                  "$var wire 2 ! bus [1:0] $end\n$var wire 2 ! alias [1:0] $end\n"
                  "$var real 64 @ level $end\n$upscope $end\n$enddefinitions $end\n")
        data = "#0\nbxx !\nr0 @\n#1\nbz0 !\nb11 !\nr1 @\n"
        c.write("ref.vcd", header + data)
        actual = header.replace("1 ns", "1 ps") + "#0\nr0 @\nbxx !\n#1000\nr1 @\nbz0 !\nbz0 !\nb11 !\n"
        c.write("actual.vcd", actual)
        pair = "actual.vcd ref.vcd"
        comparison(c, pair, signals=2)
        comparison(c, pair + " --variables top.alias", signals=1)
        for old, new in (("top", "other"), ("alias", "Alias"), ("[1:0]", "[0:1]"),
                         ("bxx", "bxz"), ("bz0 !\nbz0 !\n", ""), ("r1 @", "r1.5 @")):
            c.write("actual.vcd", actual.replace(old, new))
            doc = c.json(f"compare {pair} --json", "rspice.comparison", 3, reason="comparison")
            require(doc["accepted"] is False and (doc["problems"] or doc["differences"]),
                    f"no failure evidence for {old}")
        comparison(c, pair + " --abstol 0.5", signals=2)
        c.write("actual.vcd", actual.replace("wire 2", "wire 3").replace("[1:0]", "[2:0]"))
        comparison(c, pair, signals=1, passed=False)
        tail = "".join(f"#{n}\nb{n % 2} !\n" for n in range(2, 10002))
        c.write("ref.vcd", header + data + tail)
        c.write("actual.vcd", header + data + tail.rstrip().rsplit("\n", 1)[0] + "\nbzz !\n")
        doc = comparison(c, pair, signals=2, passed=False)
        require(doc["differences"][0]["tick"] == 10001, "lost last transition")
    with suite.case("lossy", "x.vcd") as c:
        c.invoke("convert x.vcd projected.csv --to csv")
        c.invoke("compare x.vcd projected.csv", 2, reason="sampled|four-state")
        doc = comparison(c, "x.vcd projected.csv --lossy-table", signals=1)
        require(doc["projection"] == "lossy_table" and doc["losses"]
                and "X" in str(doc["losses"]) and "Z" in str(doc["losses"]), "undisclosed state loss")
        original = c.read("projected.csv")
        c.invoke("compare x.vcd projected.csv --lossy-table --bless", 2)
        require(c.read("projected.csv") == original, "lossy approval replaced a reference")
    with suite.case("select_convert", "clk.csv") as c:
        c.invoke("convert clk.csv picked.csv --to csv --variables clk")
        require(table(c.read("picked.csv"), ("time", "D(clk)")) == [(0, 0), (1, 1)], "wrong clk")
    with suite.case("select_compare", "clk.csv") as c:
        doc = comparison(c, "clk.csv clk.csv --variables clk", signals=1, points=2)
        require(doc["coverage"]["matched"]["names"] == ["D(clk)"], "wrong selected clock")
    with suite.case("selector_conflicts", "rc_step.raw rc_step.log") as c:
        c.write("probes.csv", "time,D(clk),D(CLK),V(x),I(x)\n0,0,1,2,3\n")
        c.write("ref.csv", "time,D(clk),D(CLK),V(x),I(x),V(missing)\n0,0,0,2,3,4\n")
        doc = comparison(c, "probes.csv ref.csv --variables clk", signals=1)
        coverage = doc["coverage"]
        require(coverage["matched"]["names"] == ["D(clk)"]
                and "D(CLK)" in coverage["excluded"]["names"], "lost HDL case")
        doc = comparison(c, "probes.csv ref.csv --ignore-missing", signals=4, passed=False)
        require(doc["differences"][0]["variable"] == "D(CLK)"
                and doc["coverage"]["missing_from_result"]["names"] == ["V(missing)"],
                "wrong excluded or missing probes")
        for alias in ("x", "Clk"):
            doc = comparison(c, f"probes.csv probes.csv --variables {alias}", signals=0, passed=False)
            require("ambiguous" in " ".join(doc["problems"]), "ambiguous selector accepted")
            c.invoke(f"convert probes.csv bad.csv --to csv --variables {alias}", 2, reason="ambiguous")
            require(not (c.path / "bad.csv").exists(), "ambiguous selection published")
        c.invoke("compare rc_step.raw rc_step.raw --section 4", 1)
        require("missing or ambiguous" in c.err, "bad section diagnostic")


def compare_checks(suite):
    with suite.case("compare_policy") as c:
        c.write("actual.csv", "time,V(out),I(src)\n0,50,1\n1,1.25,2\n2,2.5,2.125\n")
        c.write("golden.csv", "time,V(out),I(src)\n0,1,1\n1,1,2\n2,2,2\n")
        old = digest(c.path / "golden.csv")
        pair = "actual.csv golden.csv --policy limits.toml --abstol 0.125 --reltol 0"
        base = ('schema_version=1\nrequired=["I(src)"]\n[[signal]]\nname="V(out)"\n'
                'unit="V"\naxis_unit="s"\n')
        for absolute, relative, passed in ((0.5, 0, True), (0, 0.25, True),
                                           (0.499, 0, False), (0, 0.249, False)):
            c.write("limits.toml", base + f"start=1\nstop=2\nabstol={absolute}\nreltol={relative}\n")
            doc = comparison(c, pair, signals=2, passed=passed)
            a, b = doc["checks"]
            require(a["status"] == ("passed" if passed else "failed") and a["matched_points"] == 2
                    and a["tested_range"] == [1, 2] and a["ignored_points"] == 1
                    and a["max_coordinate"] == 2 and a["max_abs_diff"] == 0.5
                    and a["max_rel_diff"] == 0.25 and b["abstol"] == 0.125,
                    "incorrect applied window, deviation or fallback tolerance")
        for rule, reason in (("start=3", "overlap"), ('section="absent"', "required signal")):
            c.write("limits.toml", base + rule)
            doc = comparison(c, pair, signals=2, passed=False)
            require(reason in str(doc["problems"]), "missing policy failure")
        c.write("limits.toml", 'schema_version=1\nrequired=["I(missing)"]')
        c.invoke("compare actual.csv actual.csv --policy limits.toml --ignore-missing", 3,
                 reason="required signal")
        c.invoke("compare actual.csv bootstrap.csv --policy limits.toml --bless", 2)
        require(not (c.path / "bootstrap.csv").exists(), "policy implicitly approved a golden")
        for rule, reason in (("start=2\nstop=1", "ordered"), ("reltol=nan", "finite"),
                             ('[[signal]]\nname="V(out)"', "duplicate")):
            c.write("limits.toml", base + rule)
            c.invoke("compare " + pair, 78, reason=reason)
        require(digest(c.path / "golden.csv") == old, "policy changed the golden")

    with suite.case("compare_junit", "rc_step.raw rc_step.log") as c:
        c.write("actual.csv", "time,V(a&b),I(src)\n0,9,1\n1,2,2\n")
        c.write("golden.csv", "time,V(a&b),I(src)\n0,1,1\n1,2,2\n")
        for source, flags, failed, skipped in (("golden", "", 0, 0), ("actual", "", 1, 0),
                                                ("actual", "--fail-fast", 1, 1)):
            cmd = f"{source}.csv golden.csv --report-format junit --report-file checks.xml {flags}"
            doc = comparison(c, cmd, signals=2 - skipped, passed=not failed)
            suite_node = ET.fromstring(c.read("checks.xml")).find("testsuite")
            require(suite_node is not None and suite_node.get("run_id") == doc["run_id"]
                    and suite_node.get("tests") == "2" and suite_node.get("failures") == str(failed)
                    and suite_node.get("skipped") == str(skipped), "wrong JUnit comparison totals")
            cases = suite_node.findall("testcase")
            require(len(cases) == len(doc["checks"]) == 2
                    and len({case.get("classname") for case in cases}) == 2,
                    "missing or duplicated JUnit case")
            for case, check in zip(cases, doc["checks"]):
                require(case.get("name") == check["signal"]
                        and decode(case.findtext("system-out")) == check
                        and (case.find("failure") is not None) == (check["status"] == "failed")
                        and (case.find("skipped") is not None) == (check["status"] == "skipped"),
                        "JUnit case differs from JSON evidence")
        pair = "rc_step.raw rc_step.raw --variables V(out)"
        names = comparison(c, pair, signals=3)["sections"]["matched"]["names"]
        c.write("limits.toml", f'schema_version=1\n[[signal]]\nname="V(out)"\n'
                f'section="{names[1]}"\nunit="V"\naxis_unit="s"\nabstol=0.25')
        doc = comparison(c, pair + " --policy limits.toml --report-format junit --report-file steps.xml",
                         signals=3)
        checks = doc["checks"]
        cases = ET.fromstring(c.read("steps.xml")).findall(".//testcase")
        require([check["section"] for check in checks] == names
                and [check["section_index"] for check in checks] == [1, 2, 3]
                and [check["rule"] for check in checks] == [None, 1, None]
                and checks[1]["abstol"] == 0.25 and len(cases) == 3
                and len({case.get("classname") for case in cases}) == 3
                and [decode(case.findtext("system-out")) for case in cases] == checks,
                "a scoped rule or JUnit case leaked into a different RAW step")


def sections(suite):
    compare_checks(suite)
    with suite.case("noise", "noise.cir", "noise") as c:
        c.invoke("run noise.cir -f ascii -o noise.raw")
        text = c.read("noise.raw")
        c.record["integrated_noise"] = noise(text)
        header, last = text.rstrip().rsplit("\n", 1)
        fields = last.split()
        fields[1] = "9.0e-7"
        c.write("changed.raw", header + "\n" + "\t".join(fields) + "\n")
    for name, flags in (("auto", ""), ("totals", "--section 2")):
        with suite.case("noise_" + name, group="noise") as c:
            doc = comparison(c, f"changed.raw noise.raw --abstol 0 --reltol 0 {flags}",
                             signals=4 if name == "auto" else 2, passed=False)
            [item] = doc["differences"]
            require("v(onoise_total)" in item["variable"], "wrong noise quantity")
            require(item["section"] == "Integrated Noise", "wrong noise section")
            require([d["num_points"] for d in doc["sections"]["details"]]
                    == ([3, 1] if name == "auto" else [1]), "lost noise grids")
            near(item["result"], 9e-7, 1e-18)
            near(item["golden"], noise(c.read("noise.raw")), 1e-18)
    with suite.case("step_convert", "rc_step.raw rc_step.log", "steps") as c:
        c.invoke("convert rc_step.raw steps.raw --to ascii")
        raw = c.read("steps.raw")
        require(re.search(r"(?im)^Flags:.*\bstepped\b", raw)
                and re.search(r"(?im)^No. Points:\s*105$", raw), "missing steps or flags")
        require(c.read("steps.log").splitlines() ==
                [".step r=1000", ".step r=2000", ".step r=4000"], "lost step assignments")
    for source in ("rc_step", "steps"):
        with suite.case("extract_" + source, group="steps") as c:
            c.invoke(f"convert {source}.raw {source}.csv --to csv --section 1")
            rows = table(c.read(source + ".csv"), STEP, 55)
            require(rows == first_step(c.path / "rc_step.raw"), "first step differs from LTspice input")
            c.record["rows"] = len(rows)
    with suite.case("step_compare", group="steps") as c:
        doc = comparison(c, "rc_step.raw rc_step.csv --section 1", signals=5, points=55)
        require(str(doc["section"]) == "1", "wrong RAW section")
        require(doc["sections"]["excluded_result"]["count"] == 2
                and "r=1000" in doc["sections"]["matched"]["names"][0], "wrong step coverage")


def stores(suite):
    with suite.case("event_run", "events.cir", "events") as c:
        c.invoke("run events.cir -o events.vcd -f vcd")
        c.record["rows"] = store(c.path / "events.rsr", events=True)
        c.record["transitions"] = events(c.read("events.vcd"))[0]
    for name, flag in (("bless", "--bless"), ("recheck", "")):
        with suite.case("event_" + name, group="events") as c:
            doc = comparison(c, f"events.rsr event-golden.vcd {flag}", signals=2, bless=bool(flag))
            require(doc["projection"] == "native_events"
                    and doc["coverage"]["matched"]["count"] == 2, "wrong store projection")
            require(events(c.read("events.vcd")) == events(c.read("event-golden.vcd")),
                    "published VCD differs from original")
    with suite.case("chunk_run", "chunks.cir tiny.toml", "chunks") as c:
        c.invoke("run chunks.cir -o full.csv -f csv")
        rows = table(c.read("full.csv"), RC, CHUNK_ROWS)
        check_chunk_response(rows)
        require(store(c.path / "full.rsr") == len(rows), "incomplete source")
        near(rows[-1][0], 1e-4)
        c.record["rows"] = len(rows)
    if not suite.packaged:
        promotion_and_limits(suite)
    store_failures(suite)


def promotion_and_limits(suite):
    with suite.case("promotion_roundtrip", "rc.sp x.vcd") as c:
        c.invoke("run rc.sp -o source.csv -f csv")
        rows = len(table(c.read("source.csv"), RC))
        c.write("source.s2p", "# Hz S RI R 50\n1 0 0 2 0 0 3 0 0\n")

        def approve(source, golden, signals, points=None):
            pair = f"{source} {golden} --abstol 0 --reltol 0"
            before = digest(c.path / golden) if (c.path / golden).exists() else None
            doc = comparison(c, f"{pair} --bless", signals=signals, points=points, bless=True)
            evidence = doc["approval"]
            require(evidence["old_sha256"] == before, "incorrect predecessor hash")
            replay = comparison(c, pair, signals=signals, points=points)
            require(replay["projection"] == evidence["projection"] and replay["approval"] is None,
                    "ordinary recheck has a different projection or approved the result")

        for extension in ("csv", "tsv", "json", "h5", "raw"):
            golden = "reference." + extension
            approve("source.rsr", golden, 5, rows)
            approve(golden, "copy." + extension, 5, rows)
        c.write("changed.csv", ",".join(RC) + "\n0,0,12,0,0,0\n")
        approve("source.csv", "changed.csv", 5)
        approve("x.vcd", "reference.vcd", 1)
        approve("source.s2p", "reference.s2p", 10)  # Four complex entries and two impedances.
        for source, golden, status, reason in [
            ("source.rsr", "reference.s2p", 2, "touchstone"),
            ("source.rsr", "reference.vcd", 3, "trace|event"),
        ]:
            before = digest(c.path / golden)
            c.invoke(f"compare {source} {golden} --bless", status, reason=reason)
            require(digest(c.path / golden) == before, "unsupported promotion changed prior data")
    with suite.case("limit_boundary", group="chunks") as c:
        count = CHUNK_ROWS * len(RC)
        c.record["values"] = count
        for source in ("full.rsr", "full.csv"):
            for limit in (count, count - 1):
                c.write("limit.toml", f"[resources]\nmax_external_data_values={limit}\n")
                for command in (f"convert {source} limited.csv --to csv --variables out --stop 1n",
                                f"compare {source} full.csv",
                                f"compare {source} limited.csv --bless"):
                    previous = "time,V(OUT)\n0,17\n"
                    c.write("limited.csv", previous)
                    if limit == count:
                        c.invoke(command, config="limit.toml")
                    else:
                        c.invoke(command, 75, config="limit.toml", reason="external_data_values")
                        require(c.error["limit"] == limit and c.error["requested"] > limit
                                and c.read("limited.csv") == previous, "incorrect total budget")


def store_failures(suite):
    for name, command, output in (("csv", "convert full.csv c.tsv --to tsv", "c.tsv"),
                                  ("store", "convert full.rsr s.tsv --to tsv", "s.tsv"),
                                  ("compare", "compare full.rsr full.csv", None)):
        with suite.case("cap_" + name, group="chunks") as c:
            if output:
                c.write(output, "prior")
            c.invoke(command, 75, config="tiny.toml", reason="external_data_values")
            require(c.error["resource"] == "external_data_values" and c.error["limit"] == 10
                    and c.error["requested"] > 10, "wrong resource budget")
            require(not output or c.read(output) == "prior", "failed conversion replaced output")
    with suite.case("partial_bless", group="chunks") as c:
        require(store(c.path / "full.rsr") == CHUNK_ROWS, "missing complete source")
        shutil.copytree(c.path / "full.rsr", c.path / "partial.rsr")
        segment = c.path / "partial.rsr/runs/000000.rsr"
        with segment.open("r+b") as file:
            file.truncate(segment.stat().st_size * 3 // 4)
        golden = c.path / "prev.csv"
        shutil.copyfile(c.path / "full.csv", golden)
        table(c.read("prev.csv"), RC, CHUNK_ROWS)
        before = digest(golden)
        try:
            c.invoke("compare partial.rsr prev.csv --bless --json", 3, reason="no sound END|incomplete")
        finally:
            c.record["golden_preserved"] = golden.is_file() and digest(golden) == before
        require(c.record["golden_preserved"], "truncated golden replaced prior result")
        if c.out:
            doc = c.document(c.out, "rspice.comparison")
            require(doc["accepted"] is False and doc["blessed"] is False, "false approval")


def sweep(suite):
    with suite.case("sweep_perf", "sweep.cir") as c:
        samples = []
        for i in range(6):  # one untimed warm-up followed by five independent measurements
            c.invoke(f"run sweep.cir -q --timings t{i}.json")
            data = decode(c.read(f"t{i}.json"))
            op = data["operating_point"]
            require(data["schema"] == "rspice-timings/1" and data["command"] == "run"
                    and data["netlist"] == "sweep.cir" and op["solves"] == 128
                    and len(data["analyses"]) == 128 and data["circuit_builds"] > 0,
                    "incomplete timings or sweep")
            for analysis in data["analyses"]:
                require(analysis["analysis"] == "op" and analysis["operating_point"]["solves"] == 1,
                        "missing OP solve")
            if i:
                sample = {k: data[k] for k in ("total_wall_s", "preflight_s", "build_s", "circuit_builds")}
                sample.update(op_s=op["wall_s"], solves=op["solves"])
                require(all(number(value) >= 0 for value in sample.values()), "invalid timing")
                samples.append(sample)
        c.record["samples"] = samples
        c.record["median"] = {key: statistics.median(x[key] for x in samples) for key in samples[0]}
