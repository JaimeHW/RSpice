"""Replay a pinned multi-file RTL testbench with RSpice or check its trace with Icarus.

The caller supplies the SHA-256 of a separately reviewed JSON manifest. Its ordered
sources include the wrapper that binds parameters, applies stimulus and prints every
observation. Only the listed, hash-checked files are staged, including headers and
memory images. Pass --iverilog only for workloads with no assertion obligations.
"""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import subprocess
import tempfile


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def unique(pairs):
    result = {}
    for name, value in pairs:
        require(name not in result, f"duplicate key {name}")
        result[name] = value
    return result


def checked_bytes(path, expected):
    data = path.read_bytes()
    require(hashlib.sha256(data).hexdigest() == expected, f"checksum mismatch for {path}")
    return data


def relative(name):
    path = PurePosixPath(name)
    require(path.parts and path.as_posix() == name and ".." not in path.parts
            and re.fullmatch(r"[\w.][\w./+-]*", name)
            and all(not part.endswith(".") for part in path.parts), f"invalid input path {name!r}")
    return path


def lines(values):
    return type(values) is list and all(type(x) is str and not re.search(r"[\r\n]", x) for x in values)


def stage(manifest, seal, dest):
    spec = json.loads(checked_bytes(manifest, seal), object_pairs_hook=unique)
    require(type(spec["schema"]) is int and spec["schema"] == 1, "unknown manifest")
    require(re.fullmatch(r"[a-zA-Z_]\w*", spec["top"]), "bad top")
    require(type(spec["seed"]) is int and 0 <= spec["seed"] < 2**64, "invalid seed")
    require(type(spec["end_tick"]) is int and spec["end_tick"] >= 0, "invalid end tick")
    require(type(spec["parameters"]) is dict, "missing wrapper parameters")
    sources = spec["sources"]
    hashes = spec["sha256"]
    require(lines(sources) and sources and len(set(sources)) == len(sources)
            and set(sources) <= hashes.keys(), "missing or repeated sources")
    require(all(name.endswith((".sv", ".v")) for name in sources), "non-HDL root")
    require(lines(spec["defines"]) and all(re.fullmatch(r"[a-zA-Z_]\w*(?:=[^\s\x00]+)?", d)
            for d in spec["defines"]), "invalid define")
    args = spec.get("plusargs", [])
    require(lines(args) and all(re.fullmatch(r"\+[^\s\x00]+", a) for a in args), "bad plusarg")
    require(lines(spec["expected"]) and spec["expected"], "no expected observations")
    checks = spec["checks"]
    require(type(checks["properties"]) is list and type(checks["mutations"]) is list
            and checks["mutations"], "missing checks")
    diagnostics = checks.get("diagnostics", [])
    require(type(diagnostics) is list and lines(checks.get("stderr", []))
            and bool(checks.get("fault")) == bool(diagnostics) == bool(checks.get("stderr")),
            "incomplete failure expectation")
    failures = [p["label"] for p in checks["properties"] if p["failed"]]
    require(set(failures) == ({checks["fault"]} if diagnostics else set()),
            "unexpected failing assertion")
    claimed = {"report.json", "run.vvp"}
    for name, expected in hashes.items():
        path = relative(name)
        require(name.casefold() not in claimed, f"ambiguous input {name}")
        claimed.add(name.casefold())
        data = checked_bytes(manifest.parent / path, expected)
        output = dest / path
        output.parent.mkdir(parents=True, exist_ok=True)
        with output.open("xb") as file:
            file.write(data)
    require(lines(spec["include_dirs"]), "bad include directories")
    for name in spec["include_dirs"]:
        require((dest / relative(name)).is_dir(), f"missing header directory {name}")
    return spec


def compare(actual, expected):
    for i, (got, want) in enumerate(zip(actual, expected), 1):
        if got != want:
            raise ValueError(f"line {i} got {got!r}, expected {want!r}")
    require(len(actual) == len(expected), f"expected {len(expected)} lines, got {len(actual)}")


def check_trace(spec, trace):
    expected = spec["expected"]
    compare(trace, expected)
    for label, index, field, replacement in spec["checks"]["mutations"]:
        words = trace[index].split(" ")
        require(type(replacement) is str and words[field] != replacement, f"invalid mutation {label}")
        words[field] = replacement
        # Exercise the actual comparator without copying long simulation transcripts.
        try:
            compare([" ".join(words)], [expected[index]])
        except ValueError:
            continue
        raise ValueError(f"missed mutation {label}")


def fields(actual, expected):
    for key, want in expected.items():
        got = actual[key]
        require(type(got) is type(want) and got == want, f"{key} got {got!r}, expected {want!r}")


def check_properties(checks, actual):
    require(type(actual) is list, "invalid properties")
    records = {(p["scope"], p["label"]): p for p in actual}
    require(len(records) == len(actual) == len(checks["properties"]), "wrong property count")
    for prop in checks["properties"]:
        key = prop["scope"], prop["label"]
        require(key in records, f"missing assertion {key}")
        got = dict(records.pop(key))
        got["file"] = got["file"].replace("\\", "/")
        want = dict(prop)
        if "file" not in want:
            want["file"] = checks["root"]
        if prop["kind"] == "immediate" or (prop["kind"] == "assume" and prop["edge"] is None):
            want.setdefault("clock", None)
            require(want["clock"] is None and prop["edge"] is None, f"clock on immediate check {key}")
        else:
            require(isinstance(want.get("clock"), str) and want["clock"]
                    and isinstance(got.get("clock"), str), f"missing clock {key}")
            if "." not in want["clock"]:
                got["clock"] = got["clock"].split(".")[-1]
        required = {"line", "scope", "label", "file", "kind", "clock", "edge", "samples",
                    "disabled", "vacuous", "attempts", "passed", "failed", "pending", "canceled"}
        require(required <= want.keys(), f"incomplete assertion expectation {key}")
        fields(got, want)


def check_run(spec, proc, report):
    checks = spec["checks"]
    errors = checks.get("diagnostics", [])
    ok = not errors
    require(proc.returncode == (0 if ok else 3), f"exit {proc.returncode} {proc.stderr[-400:]}")
    compare(proc.stderr.splitlines(), checks.get("stderr", []))
    fields(report, dict(schema="rspice.hdl.summary", schema_version=1, passed=ok, accepted=ok,
                        status="passed" if ok else "failed", error=None, hdl_failures=len(errors),
                        end="finish", finish_level=spec.get("finish_level", 0),
                        **{k: spec[k] for k in ("top", "sources", "seed", "end_tick")}))
    fields(report["omitted_hdl"], dict(records=0, errors=0, fatals=0))
    for channel in ("diagnostics", "transcript"):
        fields(report["hdl_output"][channel], dict(dropped_records=0, dropped_bytes=0))
    analysis, = report["analyses"]
    fields(analysis, dict(status="completed" if ok else "failed", kind="hdl",
                          nonfinite=False, hdl_failures=len(errors)))
    actual = report["hdl_diagnostics"]
    require(len(actual) == len(errors), "wrong diagnostic count")
    for diag, want in zip(actual, errors):
        require({"severity", "scope", "file", "line", "tick", "text"} <= want.keys()
                and want["severity"] == "error", "incomplete expected diagnostic")
        fields(dict(diag, file=diag["file"].replace("\\", "/")), want)
    check_properties(checks, report.get("properties", []))
    trace = proc.stdout.splitlines()
    if ok:
        require(trace and re.fullmatch(rf"Testbench {spec['top']} completed in \d+\.\d+s\.", trace.pop()),
                "missing completion")
    check_trace(spec, trace)


def replay(manifest, seal, rspice, timeout=120):
    with tempfile.TemporaryDirectory(prefix="rspice_rtl_") as tmp:
        dest = Path(tmp)
        spec = stage(manifest, seal, dest)
        inputs = ["-I" + name for name in spec["include_dirs"]]
        inputs.extend("-D" + name for name in spec["defines"])
        inputs.extend(spec["sources"])
        args = spec.get("plusargs", [])
        top = spec["top"]

        def invoke(argv):
            return subprocess.run(argv, cwd=dest, capture_output=True, timeout=timeout,
                                  stdin=subprocess.DEVNULL, text=True, encoding="utf-8")

        if rspice is None:
            require(not spec["checks"]["properties"] and not spec["checks"].get("fault"),
                    "Icarus cannot verify assertion accounting")
            build = invoke(["iverilog", "-g2012", "-s", top, "-o", "run.vvp", *inputs])
            require(build.returncode == 0 and not build.stderr and not build.stdout,
                    f"unexpected compiler result {build.returncode} {build.stderr[-400:]}")
            proc = invoke(["vvp", "-N", "run.vvp", *args])
            require(proc.returncode == 0 and not proc.stderr, f"vvp {proc.returncode} {proc.stderr[-400:]}")
            check_trace(spec, proc.stdout.splitlines())
        else:
            proc = invoke([str(rspice.resolve()), "--isolated", "hdl", "run", "--systemverilog",
                           "--top", top, "--summary", "report.json", "--seed", str(spec["seed"]),
                           *inputs, *args])
            report = json.loads((dest / "report.json").read_bytes(), object_pairs_hook=unique)
            check_run(spec, proc, report)
        return len(spec["expected"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("sha256")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--rspice", type=Path)
    mode.add_argument("--iverilog", action="store_true")
    args = parser.parse_args()
    count = replay(args.manifest, args.sha256, args.rspice)
    print(f"verified {count} observations")
