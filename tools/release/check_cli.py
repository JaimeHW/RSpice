#!/usr/bin/env python3
"""Qualify an explicit rspice binary. Python >=3.10, standard library only.

    python tools/release/check_cli.py path/to/rspice --build lean --commit <40-hex SHA>

All test work, including golden promotion, happens in a fresh scratch directory.
Stdout is one JSON report. Any missing, malformed or unexpected result fails the gate.
"""

import argparse
import json
from pathlib import Path
import tempfile

from cli_release import artifacts, decks, verification
from cli_release.runner import Suite


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--build", choices=("lean", "catalog"), required=True)
    parser.add_argument("--commit", help="Expected full Git commit")
    parser.add_argument("--target", help="Expected target triple")
    parser.add_argument("--profile", help="Expected build profile")
    args = parser.parse_args()
    expected = {k: v for k, v in vars(args).items() if k in ("commit", "target", "profile") and v}
    with tempfile.TemporaryDirectory(prefix="rspice release ") as folder:
        suite = Suite(args.binary, Path(folder), args.build, expected)
        for group in (decks.interface, artifacts.quickstart, decks.protection, decks.validation,
                      verification.reports, decks.studies, verification.inputs, verification.hdl,
                      artifacts.digital, artifacts.sections, artifacts.stores, artifacts.sweep,
                      verification.waivers, verification.contracts, decks.publication, decks.streams):
            group(suite)
        suite.results.sort(key=lambda r: r["id"])
        report = suite.report()
    print(json.dumps(report, indent=2, allow_nan=False))
    return int(not report["passed"])


if __name__ == "__main__":
    raise SystemExit(main())
