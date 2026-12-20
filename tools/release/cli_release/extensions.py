"""Source-only checks for CLI workflows beyond the fixed archive contract."""

from .reports import summary
from .runner import near, require
from .signals import RC, store, table


def remeasure(suite):
    with suite.case("remeasure", "rc.sp") as c:
        c.invoke("run rc.sp -o wave.csv -f csv --summary -")
        live = summary(c, "rc.sp", [True], measures=[("VPEAK", 4.999773, True, 1e-4),
                                                     ("RISETIME", 2.197212e-4, True, 1e-7)])
        (c.path / "rc.sp").unlink()
        n = store(c.path / "wave.rsr")
        index = c.json("results inspect wave.rsr --json", "rspice.results.inspect")
        [section] = index["sections"]
        require(index["remeasurable"] and section["fidelity"] == "accepted_rows"
                and section["rows"] == n and section["axis"]["unit"] == "s"
                and "V(OUT)" in {s["name"].upper() for s in section["signals"]},
                "stored evidence or units missing")
        peak = "vpeak MAX V(out) FROM=0 TO=1m"
        rise = "risetime TRIG V(out) VAL=0.5 RISE=1 TARG V(out) VAL=4.5 RISE=1"
        report = c.json(["results", "measure", "wave.rsr", "--meas", peak, "--meas", rise,
                         "--json"], "rspice.results.measure")
        require(report["passed"] and report["measured"] == 2 and report["verified"] == 0
                and len(report["measurements"]) == 2, "missing results or false verification")
        for a, b, unit in zip(report["measurements"], live["runs"][0]["measurements"], ["V", "s"]):
            require(a["passed"] and a["unit"] == unit and a["name"] == b["name"]
                    and a["value"] == b["value"], "remeasurement differs from the live value")
        c.invoke("results derive wave.rsr --expression V(in)-V(out) -o plot.csv")
        plotted = table(c.read("plot.csv"), ("time", "V(in)-V(out)"), n)
        for (time, drop), (t, source, out, *_) in zip(plotted, table(c.read("wave.csv"), RC, n)):
            require(time == t, "derived grid differs")
            near(drop, source - out)
        for source, body, reason in [("wave.csv", peak, "accepted|store"),
                                     ("wave.rsr", "v MAX V(absent)", "absent|signal|probe"),
                                     ("wave.rsr", "v MAX V(out) TO=2m", "outside|interval")]:
            c.invoke(["results", "measure", source, "--meas", body], 3, reason=reason)
        c.record.update(rows=n, remeasured=True)
