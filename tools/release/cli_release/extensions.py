"""Source-only checks for CLI workflows beyond the fixed archive contract."""

from .reports import summary
from .runner import decode, near, require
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


def spectrum_subset(suite):
    with suite.case("spectrum_subset") as c:
        c.write("tone.cir", """Tone
V1 out 0 SIN(0 1 1k)
R1 out 0 1k
.options fft fftout=1
.tran 1u 1m
.fft v(out) np=8 format=unorm window=rect
.fft i(V1) np=16 window=hann freq=2k fmin=1k
.end
""")
        c.invoke("run tone.cir -o tone.json -f json")
        [source] = c.path.glob("*.fft.json")
        full = decode(c.read(source.name))
        base = f"convert {source.name} band.json --to json --fft-subset"
        c.invoke(base + " --variables fft-002 --start 1k --stop 4k")
        text = c.read("band.json")
        band = decode(text)
        [selected] = band["results"]
        original = full["results"][1]
        require(band["schema"] == "rspice.fft.subset" and band["schema_version"] == 1
                and band["partial"] is True and band["original_result_count"] == 2
                and selected["original_bin_count"] == 9 and selected["original"]["metrics"] is None,
                "missing subset identity or retained a full-transform metric")
        for key in ("analysis_id", "ordinal", "signal", "sampling", "transform", "source"):
            require(selected["original"][key] == original[key], f"wrong FFT {key}")
        bins = selected["spectrum"]["bins"]
        require(bins == original["spectrum"]["bins"][1:5]
                and [b["frequency_hz"] for b in bins] == [1000, 2000, 3000, 4000],
                "selected bins changed grid or normalization")
        doc = c.json("results inspect band.json --json", "rspice.results.inspect")
        [section] = doc["sections"]
        require(section["fidelity"] == "partial_spectrum" and section["rows"] == 4
                and section["name"] == "fft-002", "inspection lost subset identity")
        for command in ("convert band.json out.json --to json", "compare band.json band.json",
                        "compare band.json out.json --bless"):
            c.invoke("--error-format json " + command, 1)
            err = c.document(c.err)["error"]
            require(err["category"] == "conversion" and "partial FFT" in err["message"]
                    and not (c.path / "out.json").exists(), "partial FFT accepted for full use")
        c.invoke(base + " --variables fft-002 --start 20k", 2, reason="bins")
        require(c.read("band.json") == text, "empty selection replaced the previous subset")
        c.record.update(first_bin=bins[0]["index"], last_bin=bins[-1]["index"])
