"""Isolated execution, machine record identity and the frozen case inventory."""

import csv
import hashlib
import json
import math
import os
import re
import shutil
import signal
import subprocess
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

from . import ARCHIVE_IDS, IDS, NAMES

ROOT = Path(__file__).resolve().parents[3]
FIXTURES = ROOT / "crates/rspice-cli/tests/fixtures/cli_release"
LTSPICE = ROOT / "crates/rspice-core-base/tests/fixtures/ltspice"
CAPTURE_LIMIT = 2 << 20
CATEGORY = {2: "usage", 3: "verification", 65: "netlist", 66: "input_not_found",
            69: "capability", 73: "output_commit", 74: "io", 75: "resource_limit",
            78: "configuration", 80: "simulation", 124: "timeout", 130: "cancellation"}


def require(condition, message):
    # These checks must also execute under python -O.
    if not condition:
        raise ValueError(message)


def number(value):
    require(type(value) in (int, float) and math.isfinite(value), f"invalid number {value!r}")
    return value


def near(value, expected, tolerance=1e-12):
    require(abs(number(value) - expected) <= tolerance, f"expected {expected}, got {value!r}")


def decode(text):
    def unique(pairs):
        obj = dict(pairs)
        require(len(pairs) == len(obj), "duplicate JSON field")
        return obj

    doc = json.loads(text, object_pairs_hook=unique, parse_constant=lambda s: number(float(s)),
                     parse_float=lambda s: number(float(s)))
    require(isinstance(doc, dict) and doc, "expected a nonempty JSON object")
    return doc


def version(line):
    match = re.fullmatch(
        r"rspice (?P<version>\S+) \((?P<target>[\w.-]+), (?P<profile>\w+) build, "
        r"commit (?P<commit>[a-f0-9]{40})\)\n?", line
    )
    require(match, f"invalid --version {line[:200]!r}")
    return {"name": "rspice", **match.groupdict()}


def digest(path):
    state = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            state.update(chunk)
    return state.hexdigest()


def execute(command, folder, env, stdin, timeout=60, *, interrupt=False):
    """Drain both pipes concurrently, killing a noisy process before unbounded buffering."""
    def capture(stream):
        prefix = b""
        if interrupt and stream is proc.stdout:
            # The first progress line proves that the deck has been accepted
            # and the process has installed its cooperative interrupt handler.
            prefix = stream.readline(4096)
            require(b"operating point" in prefix.lower(), "did not enter the OP solver")
            proc.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGINT)
        data = prefix + stream.read(CAPTURE_LIMIT + 1 - len(prefix))
        if len(data) > CAPTURE_LIMIT:
            proc.kill()
            raise ValueError("process output exceeded capture limit")
        return data.decode("utf8").replace("\r\n", "\n")

    flags = subprocess.CREATE_NEW_PROCESS_GROUP if interrupt and os.name == "nt" else 0
    with subprocess.Popen(command, cwd=folder, env=env, stdin=subprocess.PIPE, creationflags=flags,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        with ThreadPoolExecutor(max_workers=2) as pool:
            stdout, stderr = (pool.submit(capture, pipe) for pipe in (proc.stdout, proc.stderr))
            try:
                # Only the small OP deck is ever sent to stdin.
                with proc.stdin:
                    proc.stdin.write(stdin.encode("utf8"))
                proc.wait(timeout=timeout)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
            return proc.returncode, stdout.result(), stderr.result()


def archive_environment(directory):
    """Keep compiler trees, user config and dynamic library overrides out of smoke runs."""
    env = {key: str(directory) for key in
           ("TMPDIR", "TMP", "TEMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA",
            "XDG_CONFIG_HOME", "XDG_CACHE_HOME")}
    if os.name == "nt":
        system = os.environ["SYSTEMROOT"]
        env.update(SYSTEMROOT=system, WINDIR=system, PATH=str(Path(system) / "System32"))
    else:
        env.update(PATH="/usr/bin:/bin", LC_ALL="C")
    return env


def catalog_names():
    manifest = ROOT / "crates/rspice-veriloga-models/manifest.txt"
    inventory = decode(manifest.read_text(encoding="utf8").split("\n", 1)[1])
    # The generated registry disambiguates models sharing a public name
    # with the source suffix used in the generated package directory.
    counts = Counter(device["public_model_name"] for device in inventory["devices"])
    names = []
    for device in inventory["devices"]:
        name = device["public_model_name"]
        if counts[name] > 1:
            name += "__" + device["folder_name"].rsplit("__", 1)[1]
        names.append(name)
    require(names and len(names) == len(set(names)) == inventory["device_count"],
            "incomplete model manifest")
    return sorted(names)


class Suite:
    def __init__(self, binary, directory, build, expected, *, packaged=False):
        self.binary = binary.resolve(strict=True)
        self.directory = directory
        self.build = build
        self.expected = expected
        self.packaged = packaged
        self.models = []
        self.schemas = {}
        self.tool = {}
        self.results = []
        self.run_ids = set()
        self.env = archive_environment(directory) if packaged else {
            k: v for k, v in os.environ.items() if not k.upper().startswith(("RSPICE_", "RUST_LOG"))
        }
        self.env["RSPICE_VERILOGA_CACHE_DIR"] = str(directory / "model cache")

    def enabled(self, name):
        return not self.packaged or IDS[name] in ARCHIVE_IDS

    @contextmanager
    def case(self, name, files="", group=None):
        # A producer and its consumers may explicitly name the same scratch
        # directory. No other case can read their results.
        require(self.enabled(name), f"undeclared archive case {name}")
        record = dict(id=IDS[name], name=name, commands=[], passed=False)
        self.results.append(record)
        path = self.directory / (group or IDS[name])
        try:
            path.mkdir(exist_ok=group is not None)
            (path / "clean.toml").write_bytes(b"")
            for filename in files.split():
                base = LTSPICE if filename.startswith("rc_step.") else FIXTURES
                shutil.copyfile(base / filename, path / filename)
            yield Case(self, path, record)
            require(record["commands"], "case did not execute")
            record["passed"] = True
        except (OSError, ValueError, csv.Error, KeyError, IndexError, TypeError, AttributeError,
                ArithmeticError, RecursionError,
                subprocess.TimeoutExpired) as error:
            record["failure"] = f"{type(error).__name__}: {error}"[:650]

    def report(self):
        report = dict(schema="rspice.cli.release", schema_version=1, build=self.build,
                      workflow_run=os.environ.get("GITHUB_RUN_ID"),
                      scope="archive" if self.packaged else "source",
                      features=["generated-veriloga-catalog"] if self.build == "catalog" else [],
                      models=self.models, schemas=self.schemas,
                      tool=self.tool, binary_sha256=digest(self.binary), cases=self.results,
                      passed=all(r["passed"] for r in self.results))
        validate_inventory(report, packaged=self.packaged)
        return report


def validate_inventory(report, *, packaged=False):
    require(len(NAMES) == len(set(NAMES)) == 93, "historical cases must contain 93 unique names")
    require(len(set(IDS.values())) == len(IDS), "duplicate release ID")
    required = IDS
    if packaged:
        require(len(ARCHIVE_IDS) == len(set(ARCHIVE_IDS)) == 85, "expected 85 archive IDs")
        required = {name: code for name, code in IDS.items() if code in ARCHIVE_IDS}
        require(sorted(required.values()) == list(ARCHIVE_IDS), "incomplete archive inventory")
    records = report["cases"]
    require(sorted((r["name"], r["id"]) for r in records) == sorted(required.items()),
            "missing, duplicated or substituted release case")
    for record in records:
        if record["passed"] is True:
            require(record["commands"] and "failure" not in record, "empty or failed case")
            for command in record["commands"]:
                require(type(command["exit"]) is int and isinstance(command["expected"], list)
                        and all(type(code) is int for code in command["expected"])
                        and command["exit"] in command["expected"],
                        f"{record['id']} unexpected exit")
        else:
            require(record["passed"] is False and record["failure"], "missing failure evidence")
    require(report["passed"] is all(r["passed"] for r in records), "incorrect aggregate verdict")


class Case:
    def __init__(self, suite, path, record):
        self.suite = suite
        self.path = path
        self.record = record
        self.error = None
        self.invocation = None

    def read(self, name):
        file = self.path / name
        require(file.stat().st_size <= 8 << 20, f"unexpectedly large {name}")
        return file.read_text(encoding="utf-8-sig")

    def write(self, name, text):
        (self.path / name).write_text(text, encoding="utf8")

    def replace(self, name, old, new):
        text = self.read(name)
        require(text.count(old) == 1, f"fixture {name} must contain {old!r} once")
        self.write(name, text.replace(old, new))

    def document(self, text, schema=None):
        obj = decode(text)
        if schema:
            require(obj["schema"] == schema, f"wrong schema, expected {schema}")
        require(type(obj["schema_version"]) is int and obj["schema_version"] > 0,
                "missing schema version")
        if name := obj.get("schema"):
            require(isinstance(name, str)
                    and self.suite.schemas.setdefault(name, obj["schema_version"]) == obj["schema_version"],
                    f"inconsistent schema version for {name}")
        require(self.suite.tool and isinstance(obj.get("tool"), dict)
                and self.suite.tool.items() <= obj["tool"].items(),
                "tool identity differs from --version")
        identity = obj["run_id"]
        require(isinstance(identity, str) and identity.strip(), "empty run ID")
        if self.invocation is None:
            require(identity not in self.suite.run_ids, "reused invocation ID")
            self.suite.run_ids.add(identity)
            self.invocation = identity
            self.record["commands"][-1]["run_id"] = identity
        require(identity == self.invocation, "mismatched invocation IDs")
        return obj

    def invoke(self, args, expected=0, *, reason=None, config="clean.toml", env=None, stdin="",
               interrupt=False):
        """Use fixed tokens. Neither the executable nor the scratch path goes through a shell."""
        exits = [expected] if isinstance(expected, int) else list(expected)
        flags = ["--config", config] if config else []
        if reason:
            flags += ["--error-format", "json"]
        argv = flags + (args.split() if isinstance(args, str) else list(args))
        entry = {"args": argv, "expected": exits}
        self.record["commands"].append(entry)
        if env:
            entry["settings"] = env
        if interrupt:
            entry["interrupt"] = "after OP start"
        self.invocation = self.error = None
        self.code, self.out, self.err = execute(
            [self.suite.binary, *argv], self.path, self.suite.env | (env or {}), stdin, interrupt=interrupt
        )
        entry["exit"] = self.code
        if self.err:
            entry["stderr"] = self.err.replace(str(self.path), "<scratch>")[:360]
        require(self.code in exits, f"expected exit {exits}, got {self.code}")
        if self.code and reason:
            docs = [self.document(line) for line in self.err.splitlines()]
            errors = [d["error"] for d in docs if "error" in d]
            require(len(errors) == 1, "expected one fatal diagnostic")
            self.error = error = errors[0]
            require(error["exit_code"] == self.code and error["category"] == CATEGORY[self.code],
                    f"wrong failure category for exit {self.code}")
            require(error["code"] and re.search(reason, error["message"], re.I),
                    f"wrong failure reason, expected /{reason}/")
            entry["category"] = error["category"]
            entry["code"] = error["code"]
        return self.out

    def json(self, args, schema, expected=0, **kwargs):
        return self.document(self.invoke(args, expected, **kwargs), schema)
