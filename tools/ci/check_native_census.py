#!/usr/bin/env python3
"""Stream the complete libtest log and reject missing or partial release censuses."""

import json
import os
import platform
import sys
from pathlib import Path


def check(records, devices, *, test, arch, host):
    expected = {(d["package_name"], d["module_name"], d["folder_name"]) for d in devices}
    count = len(devices)
    if not count or len(expected) != count or len(records) != 2 * count + 2:
        raise ValueError(
            f"expected inventory, {count} model pairs and summary, got {len(records)} records"
        )

    inventory, *pairs, summary = records
    names = inventory["declared"]
    if (
        inventory["event"] != "inventory"
        or inventory["schema"] != "rspice-native-shipped-census"
        or inventory["schema_version"] != 1
        or inventory["architecture"] != arch
        or inventory["os"] != host
        or inventory["test"] != test
        or inventory["required_feature"] != "native"
        or inventory["debug_assertions"] is not False
        or inventory["selected"] != names
        or len(names) != count
        or len(set(names)) != count
    ):
        raise ValueError("expected one unfiltered release inventory")

    for name, start, finish in zip(names, pairs[::2], pairs[1::2]):
        if (
            start["event"] != "started"
            or finish["event"] != "finished"
            or start["model"] != name
            or finish["model"] != name
            or finish["status"] != "passed"
        ):
            raise ValueError(f"missing or failed qualification for {name}")
        identity = (start["package"], start["module"], start["variant"])
        if identity not in expected:
            raise ValueError(f"duplicate or unknown shipped device {identity}")
        expected.remove(identity)

    if (
        summary["event"] != "summary"
        or summary["test"] != inventory["test"]
        or summary["complete"] is not True
        or summary["declared_count"] != count
        or summary["attempted"] != count
        or summary["passed"] != count
        or summary["failed"] != 0
        or summary["failed_models"] != []
    ):
        raise ValueError(f"incomplete native census: {summary}")


if __name__ == "__main__":
    # libtest may prefix the first JSON record with "test <name> ... ".
    # Read the entire stream before checking so a red row never cuts the log short.
    payloads = []
    for line in sys.stdin.buffer:
        sys.stdout.buffer.write(line)
        _, marker, data = line.partition(b"NATIVE_SHIPPED_CENSUS=")
        if marker:
            payloads.append(data)
    manifest = Path(__file__).resolve().parents[2] / "crates/rspice-veriloga-models/manifest.txt"
    with manifest.open(encoding="utf-8") as source:
        next(source)  # generated-file banner
        devices = json.load(source)["devices"]
    machine = (os.environ.get("RUNNER_ARCH") or platform.machine()).lower()
    arch = {"amd64": "x86_64", "x64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    host = {"win32": "windows", "darwin": "macos"}.get(sys.platform, sys.platform)
    test = (sys.argv[1] if len(sys.argv) > 1
            else "shipped_models_compile_and_execute_through_the_public_native_jit")
    check([json.loads(data) for data in payloads], devices, test=test, arch=arch, host=host)
