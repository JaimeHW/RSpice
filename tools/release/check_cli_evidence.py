#!/usr/bin/env python3
"""Verify CLI package observations, then assemble a nonpublishing rehearsal record."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import zipfile

from cli_release import ARCHIVE_IDS, IDS
from cli_release.runner import ROOT, catalog_names, decode, digest, number, require, validate_inventory
from package_native import TARGETS, archive_name, workspace_version
from verify_native import verify


# Independent of the command drivers and their self-reported expectations.
# Every entry is an ordered sequence of command exits. Only CLI015 permits
# alternatives, depending on whether missing report parents are created.
EXITS = {
    "CLI" + code: exits
    for cases, exits in (
        ("001 003 008", (0, 0)),
        ("045 046", (2, 0)),
        ("002 004 005 007 009 016 017 018 019 020 029 038 040 044 048 076 077 078 081 "
         "082 083 084 089 090 091 092 112", (0,)),
        ("006", (0, 2)),
        ("010", (124,)),
        ("011 012 013 014 021 037 063", (2,)),
        ("015", ((0, 73, 74),)),
        ("022 023 024 028 030 031 032 033 034 035 036 041 042 043 049 050 051 052 053 054 "
         "055 056 057 062 064 065 066 067 068 069 070 071 072 073 074 075 079 080 088", (3,)),
        ("025 026 027", (69,)),
        ("039", (66,)),
        ("047 058 059 060 061", (65,)),
        ("085 086 087", (75,)),
        ("093 122", (0,) * 6),
        ("106", (0, 3, 3, 3, 3, 0, 3, 3)),
        ("107", (0, 0)),
        ("108", (3,)),
        ("111", (3, 3)),
        ("113", (124, 130, 3)),
        ("114", (0, 73, 73, 73, 73)),
        ("115", (0, 3, 3, 2, 3, 2, 1)),
        ("116", (0, 0, 3, 3, 3, 3, 3, 3, 0, 3, 3)),
        ("117", (0, 2, 0, 2)),
        ("118", (0,) * 27 + (2, 3)),
        ("119", (0, 0, 0, 75, 75, 75) * 2),
        ("120", (0,) * 10),
        ("121", (0, 0, 2, 2, 2, 3)),
        ("123 125", (0,) * 4),
        ("124", (0,) * 5),
        ("126", (0, 0, 0, 3, 3, 3, 65, 124, 0, 0, 0, 0, 0)),
        ("127", (0, 0, 3, 3, 3, 3, 3, 2, 78, 78, 78)),
        ("128", (0, 3, 3, 0, 0)),
        ("137", (0, 0, 2, 65, 65, 65)),
        ("138", (0, 0, 0, 0, 3, 3, 3)),
        ("139", (3, 0, 0, 65)),
        ("140", (0, 0, 0, 0, 0, 65, 65, 65)),
        ("141", (0, 0, 0, 1, 1, 1, 2)),
        ("142", (0, 0, 0, 0, 0, 0, 75, 0, 0, 2, 65, 3, 0, 0)),
    )
    for code in cases.split()
}
SCHEMAS = {
    "rspice.capabilities": 1, "rspice.check": 1, "rspice.comparison": 1,
    "rspice.diagnostic": 1, "rspice.hdl.summary": 1, "rspice.run.plan": 1,
    "rspice.run.summary": 7, "rspice.study.plan": 1, "rspice.study.results": 1,
    "rspice.study.run": 1, "rspice.timings": 1,
}


def expected_exits(code, build):
    exits = (80,) if code == "CLI044" and build == "lean" else EXITS[code]
    return [list(exit_) if isinstance(exit_, tuple) else [exit_] for exit_ in exits]


def check_commands(report):
    seen = set()
    for case in report["cases"]:
        code = case["id"]
        commands = case["commands"]
        require([cmd["expected"] for cmd in commands] == expected_exits(code, report["build"]),
                f"{code} changed its expected exits or command count")
        for cmd in commands:
            argv = cmd["args"]
            require(isinstance(argv, list) and argv and all(isinstance(a, str) and a for a in argv),
                    f"{code} missing command")
            if "--json" in argv or "run_id" in cmd:
                identity = cmd.get("run_id")
                require(isinstance(identity, str) and identity.strip() and identity not in seen,
                        f"{code} missing or reused invocation identity")
                seen.add(identity)
    require(seen, "no CLI invocation identities")


def validate_report(report, commit, run, target, build, *, archived):
    profile, scope = ("release", "archive") if archived else ("debug", "source")
    identity = dict(name="rspice", version=workspace_version(), profile=profile,
                    commit=commit, target=target)
    require(report["schema"] == "rspice.cli.release" and type(report["schema_version"]) is int
            and report["schema_version"] == 1 and report["workflow_run"] == run
            and report["tool"] == identity and report["passed"] is True
            and report["scope"] == scope and report["build"] == build,
            f"{target} stale, failed or mismatched {scope} report")
    validate_inventory(report, packaged=archived)
    check_commands(report)
    require(report["features"] == (["generated-veriloga-catalog"] if build == "catalog" else [])
            and report["models"] == (catalog_names() if build == "catalog" else []),
            f"{target} wrong feature set or model inventory")
    schemas = report["schemas"]
    require(SCHEMAS.items() <= schemas.items() and all(type(v) is int and v > 0 for v in schemas.values()),
            f"{target} missing or invalid schema versions")
    caps = next(case for case in report["cases"] if case["id"] == "CLI003")
    require(caps["scope"].strip() and caps["workflows"]["study_files"] == "partial",
            f"{target} missing supported scope")
    require(re.fullmatch("[0-9a-f]{64}", report["binary_sha256"]), f"{target} invalid executable hash")
    if archived:
        smoke = report["smoke"]
        require(smoke["ready"] is True and math.isclose(number(smoke["divider_volts"]), 1.5, rel_tol=1e-9)
                and math.isfinite(number(smoke["mextram505_volts"])), f"{target} invalid smoke evidence")


def executable_hash(archive, target):
    member = f"rspice-{workspace_version()}-{target}/rspice"
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as payload, payload.open(member + ".exe") as binary:
            return hashlib.file_digest(binary, "sha256").hexdigest()
    with tarfile.open(archive, "r:gz") as payload, payload.extractfile(member) as binary:
        return hashlib.file_digest(binary, "sha256").hexdigest()


def read_report(path):
    require(path.is_file() and not path.is_symlink() and 0 < path.stat().st_size < 16 << 20,
            f"missing or invalid CLI report {path}")
    return decode(path.read_text(encoding="utf8"))


def archive_index(evidence, assets, commit, run):
    # Reuse the native package verifier for exact filenames, checksums and
    # identities, then independently hash the CLI member inside each archive.
    verify(assets, commit)
    packages = {}
    for target in TARGETS:
        archive = assets / f"release-native-{target}" / archive_name(workspace_version(), target)
        path = evidence / f"native-evidence-{target}" / "cli.json"
        report = read_report(path)
        checksum = digest(path)
        require(path.with_suffix(".json.sha256").read_bytes() == f"{checksum}  cli.json\n".encode(),
                f"corrupted CLI report for {target}")
        validate_report(report, commit, run, target, "catalog", archived=True)
        require(report["archive_sha256"] == digest(archive)
                and report["binary_sha256"] == executable_hash(archive, target),
                f"CLI report does not match shipped bytes for {target}")
        packages[target] = dict(report_sha256=checksum, binary_sha256=report["binary_sha256"],
                                archive_sha256=report["archive_sha256"])
    return dict(schema="rspice.cli.archives", schema_version=1, commit=commit, workflow_run=run,
                required_cases=list(ARCHIVE_IDS), packages=packages, passed=True)


def rehearsal(directory, commit, run, needs):
    required = {"native", "engine", "renderer", "correctness", "conformance"}
    statuses = {key: job["result"] for key, job in needs.items()}
    require(statuses.keys() == required and set(statuses.values()) == {"success"},
            f"missing or unsuccessful rehearsal jobs: {statuses}")
    index = read_report(directory / "cli-archive-index/index.json")
    require(index["schema"] == "rspice.cli.archives" and type(index["schema_version"]) is int
            and index["schema_version"] == 1
            and index["passed"] is True and index["commit"] == commit and index["workflow_run"] == run
            and index["required_cases"] == list(ARCHIVE_IDS) and set(index["packages"]) == set(TARGETS),
            "incomplete or stale archive verification")
    for target, checked in index["packages"].items():
        path = directory / f"native-evidence-{target}" / "cli.json"
        report = read_report(path)
        validate_report(report, commit, run, target, "catalog", archived=True)
        require(digest(path) == checked["report_sha256"]
                and report["binary_sha256"] == checked["binary_sha256"]
                and report["archive_sha256"] == checked["archive_sha256"],
                f"rehearsal report differs from native verification for {target}")
    sources = {}
    for build in ("lean", "catalog"):
        path = directory / f"cli-source-{build}" / "cli-source.json"
        report = read_report(path)
        validate_report(report, commit, run, "x86_64-unknown-linux-gnu", build, archived=False)
        sources[build] = dict(binary_sha256=report["binary_sha256"], report_sha256=digest(path))
    manual = ROOT / "crates/rspice-cli/README.md"
    require("## Migrating automation to 0.1" in manual.read_text(encoding="utf8"),
            "missing CLI migration notes")
    shutil.copyfile(manual, directory / "CLI-manual.md")
    return dict(schema="rspice.cli.rehearsal", schema_version=1, commit=commit, workflow_run=run,
                jobs=statuses, source_cases=sorted(IDS.values()), sources=sources,
                archives=index, notes="CLI-manual.md#migrating-automation-to-01", passed=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--assets", type=Path, help="Verify the native matrix before rehearsal")
    parser.add_argument("--commit", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    require(head == args.commit, "qualification checkout differs from the candidate")
    run = os.environ["GITHUB_RUN_ID"]
    require(run.isdigit(), "missing workflow identity")
    if args.assets:
        result = archive_index(args.evidence, args.assets, head, run)
    else:
        result = rehearsal(args.evidence, head, run, decode(os.environ["NEEDS"]))
    args.output.write_text(json.dumps(result, indent=2, allow_nan=False) + "\n", encoding="utf8")
    print(f"{result['schema']}: verified {len(TARGETS)} archived CLIs at {head}")


if __name__ == "__main__":
    main()
