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

from cli_release import artifacts, decks, extensions, verification
from cli_release.runner import Suite


def qualify(binary, build, expected, *, packaged=False):
    groups = (decks.interface, artifacts.quickstart, decks.protection, decks.validation,
              verification.reports, decks.studies, verification.inputs, verification.hdl,
              artifacts.digital, artifacts.sections, artifacts.stores, decks.streams)
    if not packaged:
        from cli_release import campaign, mc_continue
        groups += (artifacts.sweep, verification.waivers, verification.contracts, decks.publication,
                   decks.native_netlist)
        groups += (extensions.remeasure, extensions.spectrum_subset)
        groups += (campaign.cases, mc_continue.cases, decks.study_scope)
    with tempfile.TemporaryDirectory(prefix="rspice release ") as folder:
        suite = Suite(binary, Path(folder), build, expected, packaged=packaged)
        for group in groups:
            group(suite)
        suite.results.sort(key=lambda r: r["id"])
        return suite.report()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--build", choices=("lean", "catalog"), required=True)
    parser.add_argument("--commit", help="Expected full Git commit")
    parser.add_argument("--target", help="Expected target triple")
    parser.add_argument("--profile", help="Expected build profile")
    args = parser.parse_args()
    expected = {k: v for k, v in vars(args).items() if k in ("commit", "target", "profile") and v}
    report = qualify(args.binary, args.build, expected)
    print(json.dumps(report, indent=2, allow_nan=False))
    return int(not report["passed"])


if __name__ == "__main__":
    raise SystemExit(main())
