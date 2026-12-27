"""Constrain the temporary RUSTSEC-2026-0724 exception in deny.toml."""

import json
import sys
from datetime import date, datetime, timezone
from pathlib import Path


def check(metadata, today):
    if today > date(2027, 1, 26):
        raise SystemExit("RUSTSEC-2026-0724 exception expired. Remove it from deny.toml.")

    crates_io = "registry+https://github.com/rust-lang/crates.io-index"
    packages = {p["id"]: p for p in metadata["packages"]}
    affected = []
    for package in packages.values():
        if package["name"] == "zbus":
            version = package["version"].split("+")[0]
            if "-" in version or tuple(map(int, version.split("."))) < (6, 9, 0):
                affected.append(package)
    if not affected:
        raise SystemExit("Remove the unused RUSTSEC-2026-0724 exception from deny.toml.")
    if len(affected) != 1 or (affected[0]["version"], affected[0]["source"]) != ("5.19.0", crates_io):
        raise SystemExit("Only the crates.io release of zbus 5.19.0 has an exception.")

    # Walk every target and feature from every workspace member. Cutting just
    # this edge must make the affected package unreachable, even via AT-SPI.
    edges = {n["id"]: n["dependencies"] for n in metadata["resolve"]["nodes"]}
    pending = list(metadata["workspace_members"])
    seen = set()
    while pending:
        parent = pending.pop()
        if parent in seen:
            continue
        seen.add(parent)
        for child in edges[parent]:
            if (
                packages[parent]["name"] == "accesskit_winit"
                and packages[child]["name"] == "accesskit_unix"
                and packages[parent]["source"] == packages[child]["source"] == crates_io
            ):
                continue
            if child == affected[0]["id"]:
                raise SystemExit(f"{parent} reaches zbus 5 outside Unix AccessKit.")
            pending.append(child)


if __name__ == "__main__":
    check(json.loads(Path(sys.argv[1]).read_bytes()), datetime.now(timezone.utc).date())
