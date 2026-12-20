"""Validate checks from evidence, independently of the simulator's aggregate."""

import re
from xml.etree import ElementTree

from .runner import near, require


def summary(case, deck, verdicts, *, text=None, measures=(), assertions=(), hdl=None):
    """Measurement tuples are (name, value, pass, [abs tolerance]). Assertion tuples
    hold (analysis, target, violating extreme or None for a passing check).
    """
    doc = case.document(case.out if text is None else text)
    require(doc["netlist"] == deck, f"wrong netlist, expected {deck}")
    passed = case.code == 0
    require(doc["passed"] is passed and doc["status"] == ("passed" if passed else "failed"),
            "summary disagrees with exit")
    runs = doc["runs"]
    require(len(runs) == len(verdicts) > 0, "wrong number of runs")
    names = [run["name"] for run in runs]
    require(all(names) and len(set(names)) == len(names), "missing or repeated run identity")
    found = [m for run in runs for m in run["measurements"]]
    require(len(found) == len(measures), f"expected {len(measures)} measurements, got {len(found)}")
    for item, (name, value, ok, *tol) in zip(found, measures):
        require(item["name"] == name and item["passed"] is ok, f"wrong measurement {item!r}")
        near(item["value"], value, *tol)
    if measures:
        case.record["measurements"] = [[item["name"], item["value"]] for item in found]

    checks = doc["assertions"]
    require(len(checks) == len(assertions), f"expected {len(assertions)} assertions, got {len(checks)}")
    for index, (item, (analysis, target, extreme)) in enumerate(zip(checks, assertions)):
        require(item["name"].lower() == "rail" and item["level"] == "error"
                and item["analysis"] == analysis and item["target"].lower() == target.lower()
                and item["error"] is None and item["passed"] is (extreme is None),
                f"missing or misattributed rail check {index + 1}")
        require(len(item["violations"]) == int(extreme is not None), "wrong violation count")
        if extreme is not None:
            near(item["violations"][0]["extreme"], extreme)
        if len(runs) > 1:
            label = item["run"]
            require(label and label in names[index], f"unbound check at {names[index]}")
    if len(runs) > 1 and checks:
        require(len({a["run"] for a in checks}) == len(runs), "missing assertion coordinate")

    failures = [entry for entry in doc["hdl_diagnostics"] if entry["severity"] in ("error", "fatal")]
    require(len(failures) == int(hdl is not None), "missing or unexpected HDL failure")
    if hdl:
        severity, message, file, time = hdl
        failure = failures[0]
        require(failure["severity"] == severity and failure["text"] == message
                and failure["file"].endswith(file) and failure["line"] > 0 and failure["scope"],
                "wrong HDL diagnostic or location")
        near(failure["time"], time, 1e-15)
    actual = [run["passed"] for run in runs]
    case.record["runs"] = list(zip(names, actual))
    require(all(type(v) is bool for v in actual) and actual == verdicts,
            f"expected run verdicts {verdicts}, got {actual}")
    for key, expected in {
        "runs": len(runs), "passed_runs": sum(verdicts), "failed_runs": verdicts.count(False),
        "measurements": len(found), "passed_measurements": sum(m[2] for m in measures),
        "failed_measurements": sum(not m[2] for m in measures), "assertions": len(checks),
        "failed_assertions": sum(a[2] is not None for a in assertions),
        "outputs": len(doc["outputs"]),
    }.items():
        require(type(doc["counts"][key]) is int and doc["counts"][key] == expected,
                f"incorrect {key} count")
    return doc


def junit(text, *, checks, runs=1, failed_runs=0, invocation=None):
    try:
        root = ElementTree.fromstring(text)
    except ElementTree.ParseError as error:
        raise ValueError(f"malformed JUnit: {error}") from error
    require(root.tag == "testsuites", "invalid JUnit root")
    cases = root.findall("./testsuite/testcase")
    require(len(cases) == runs + len(checks) and cases, "empty or incomplete JUnit")
    keys = [(item.attrib["classname"], item.attrib["name"]) for item in cases]
    require(len(set(keys)) == len(keys) and all(c and n for c, n in keys), "duplicate or empty JUnit ID")
    for suite in [root, *root.findall("testsuite")]:
        items = suite.findall(".//testcase")
        require(items and int(suite.attrib["tests"]) == len(items), "wrong JUnit test count")
        require(int(suite.attrib["failures"]) == len(suite.findall(".//failure")),
                "wrong JUnit failure count")
        require(not suite.findall(".//error") and not suite.findall(".//skipped")
                and int(suite.get("errors", 0)) == int(suite.get("skipped", 0)) == 0,
                "unexpected JUnit error or skip")
    if invocation:
        require(invocation == root.get("run_id") or any(
            node.get("name") in ("run_id", "rspice.run_id") and node.get("value") == invocation
            for node in root.findall(".//property")
        ), "JUnit does not identify this invocation")
    seen = [(item.attrib["name"], item.find("failure") is None) for item in cases]
    for token, passed in checks:
        index = next((i for i, (name, ok) in enumerate(seen)
                      if ok is passed and token.lower() in name.lower()), None)
        require(index is not None, f"missing JUnit check {token}, expected pass={passed}")
        seen.pop(index)
    require(all("simulation" in n.lower() for n, _ in seen)
            and sum(not ok for _, ok in seen) == failed_runs, "incorrect JUnit simulation outcome")


def tap(text, check):
    lines = text.strip().splitlines()
    require(lines[:1] == ["TAP version 13"], "missing TAP header")
    cases = []
    plans = []
    diagnostic = False
    for line in lines[1:]:
        if diagnostic:
            require(line.startswith("  "), "invalid TAP diagnostic")
            diagnostic = line != "  ..."
        elif line == "  ---" and cases:
            diagnostic = True
        elif match := re.fullmatch(r"1\.\.(\d+)", line):
            plans.append(int(match[1]))
        elif match := re.fullmatch(r"(not ok|ok) (\d+) - (.+)", line):
            require(int(match[2]) == len(cases) + 1 and not re.search(r"#\s*(?:skip|todo)", line, re.I),
                    "missing test number or waived TAP failure")
            cases.append((match[1], match[3]))
        elif line and not line.startswith("#"):
            raise ValueError(f"unexpected TAP line {line[:100]}")
    require(not diagnostic and plans == [len(cases)] and len(cases) == 2, "incomplete TAP plan")
    require(all(ok == "not ok" for ok, _ in cases) and check.lower() in cases[1][1].lower(),
            f"missing TAP failure for {check}")


def validate_shape(value, schema, path="$"):
    """Check the published schema's small vocabulary, failing on unfamiliar keywords."""
    known = {"$schema", "title", "enum", "const", "type", "required", "properties",
             "minItems", "minLength", "items"}
    require(not schema.keys() - known, f"{path}: unsupported schema keyword")
    if "const" in schema:
        require(type(value) is type(schema["const"]) and value == schema["const"],
                f"{path}: wrong contract or version")
    if "enum" in schema:
        require(value in schema["enum"], f"{path}: unknown enum value")
    if "type" in schema:
        expected = {"object": dict, "array": list, "string": str, "boolean": bool}[schema["type"]]
        require(type(value) is expected, f"{path}: expected {schema['type']}")
    if isinstance(value, dict):
        missing = set(schema.get("required", ())) - value.keys()
        require(not missing, f"{path}: missing {missing}")
        for name, child in schema.get("properties", {}).items():
            if name in value:
                validate_shape(value[name], child, f"{path}.{name}")
    elif isinstance(value, list):
        require(len(value) >= schema.get("minItems", 0), f"{path}: incomplete array")
        if "items" in schema:
            for index, item in enumerate(value):
                validate_shape(item, schema["items"], f"{path}[{index}]")
    elif isinstance(value, str):
        require(len(value) >= schema.get("minLength", 0), f"{path}: empty string")
