"""Reconcile selected native libtest results with the executables from one Cargo build."""

import argparse
import collections
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess


def stream(command, artifacts):
    print("+", *command, flush=True)
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, encoding="utf-8", errors="replace") as process:
        for line in process.stdout:
            if line.startswith('{"reason":'):
                item = json.loads(line)
                if (item["reason"] == "compiler-artifact" and item["profile"]["test"]
                        and item.get("executable")):
                    artifacts[Path(item["executable"]).resolve()] = item["target"]["name"]
                continue
            print(line, end="", flush=True)
            yield line.rstrip("\r\n")
        if process.wait():
            raise subprocess.CalledProcessError(process.returncode, command)


def discover(exe, filters):
    command = [exe, *filters, "--list", "--format", "terse"]
    output = subprocess.check_output(command, encoding="utf-8")
    return collections.Counter(line[:-6] for line in output.splitlines() if line.endswith(": test"))


def verify(lines, artifacts, required, filters):
    """Check every named executable separately, including its ignored-count accounting."""
    errors = []
    remaining = set(required)
    current = None
    for line in lines:
        start = re.fullmatch(r"\s*Running .+ \((.+)\)", line)
        if start:
            if current:
                errors.append(f"truncated results for {current}")
                current = None
            exe = Path(start[1]).resolve()
            name = artifacts.get(exe)
            if name in required:
                if name not in remaining:
                    errors.append(f"duplicate target {name}")
                    continue
                remaining.remove(name)
                current = name
                passed, ignored, pending = [], [], None
            continue
        if not current:
            continue
        result = re.fullmatch(r"test (.+?) \.\.\. (ok|ignored)(?:, .*)?", line)
        if result:
            (passed if result[2] == "ok" else ignored).append(result[1].removesuffix(" - should panic"))
        elif "--nocapture" in filters:
            # Serial --nocapture splits the test name from its final status.
            if pending and line == "ok":
                passed.append(pending)
                pending = None
            elif line.startswith("test ") and " ... " in line:
                pending = line[5:].split(" ... ", 1)[0].removesuffix(" - should panic")
        summary = re.match(r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored;", line)
        if not summary:
            continue
        # Keep reading Cargo's stream even when this executable failed validation.
        # --no-fail-fast still has other packages to run and a final exit status.
        try:
            check_result(current, exe, filters, required[current], passed, ignored, summary)
        except (ValueError, OSError, subprocess.CalledProcessError) as error:
            errors.append(str(error))
        current = None
    if current:
        errors.append(f"truncated results for {current}")
    if remaining:
        errors.append(f"missing results: {sorted(remaining)}")
    if errors:
        raise ValueError("\n".join(errors))


def check_result(current, exe, filters, patterns, passed, ignored, summary):
    if not passed or (len(passed), len(ignored)) != tuple(map(int, summary.groups())):
        raise ValueError(f"empty or partial result for {current}")
    selected = discover(exe, filters)
    if collections.Counter(passed + ignored) != selected:
        raise ValueError(f"{current}: completed tests differ from discovery")
    for pattern in patterns:
        if pattern.isdigit():
            if len(passed) != int(pattern):
                raise ValueError(f"{current}: expected {pattern} passes, got {len(passed)}")
        elif not any(pattern in test for test in passed):
            raise ValueError(f"{current}: no passing test matching {pattern!r}")
    print(f"Verified {current}: {len(passed)} passed, {len(ignored)} ignored")


def hardened(exe, case):
    signed = Path(os.environ["RUNNER_TEMP"]) / "rspice-veriloga-hardened-jit"
    shutil.copy2(exe, signed)
    entitlements = Path("crates/rspice-app/macos/RSpice.entitlements")
    subprocess.run(["codesign", "--force", "--sign", "-", "--options", "runtime",
                    "--entitlements", entitlements, signed], check=True)
    subprocess.run(["codesign", "--verify", "--strict", "--verbose=2", signed], check=True)
    actual = subprocess.check_output(["codesign", "--display", "--entitlements", ":-", signed])
    if plistlib.loads(actual) != plistlib.loads(entitlements.read_bytes()):
        raise ValueError("signed JIT entitlements changed")
    output = subprocess.check_output([signed, case, "--exact", "--test-threads=1"], text=True)
    print(output)
    if (f"test {case} ... ok" not in output.splitlines()
            or "test result: ok. 1 passed; 0 failed; 0 ignored;" not in output):
        raise ValueError(f"hardened runtime did not execute {case}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--require", action="append", required=True, metavar="TARGET[=NAME_OR_COUNT]")
    parser.add_argument("--hardened", metavar="EXACT_TEST")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    cargo = args.command[1:]
    if cargo[:2] != ["cargo", "test"]:
        parser.error("expected -- cargo test ...")
    required = collections.defaultdict(list)
    for spec in args.require:
        target, _, pattern = spec.partition("=")
        required[target].append(pattern)
    args_at = cargo.index("--") if "--" in cargo else len(cargo)
    filters = cargo[args_at + 1:]
    cmd = [*cargo[:args_at], "--color", "never", "--message-format=json-render-diagnostics"]
    artifacts = {}
    if args.hardened:
        list(stream([*cmd, "--no-run"], artifacts))
        [exe] = [path for path, name in artifacts.items() if name in required]
        hardened(exe, args.hardened)
    else:
        verify(stream([*cmd, "--", "--color", "never", *filters], artifacts),
               artifacts, required, filters)


if __name__ == "__main__":
    main()
