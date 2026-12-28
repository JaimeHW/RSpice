#!/usr/bin/env python3
"""Check the shipping feature graphs, SBOM coverage and extracted native products."""

import argparse
import csv
import hashlib
import json
import math
import os
import plistlib
import re
import struct
import subprocess
import tarfile
import zipfile
from pathlib import Path

from check_cli import qualify
from cli_release import ARCHIVE_IDS
from cli_release.runner import archive_environment, digest
from package_native import (
    APPLE_BUNDLE, APPLE_ENTITLEMENTS, ROOT, TARGETS, PackageError, archive_name, workspace_version,
)
from verify_native import verify_identity


PRODUCTS = {"rspice-cli": "cli", "rspice-app": "ui"}
# The glibc of RHEL, Rocky and Alma 8, which the README states.
NEWEST_GLIBC = (2, 28)
# A fresh Windows has none of the libraries that Visual C++ redistributes.
VISUAL_CPP = ("vcruntime", "msvcp", "msvcr", "concrt", "vcomp")
# Windows opens a console beside a program of subsystem 3 that has none, and not beside one of 2.
SUBSYSTEMS = {"rspice-app.exe": 2, "rspice.exe": 3}


def catalog() -> set[str]:
    path = ROOT / "crates/rspice-veriloga-models/manifest.txt"
    inventory = json.loads(path.read_text(encoding="utf-8").split("\n", 1)[1])
    packages = {device["package_name"] for device in inventory["devices"]}
    if not packages or len(packages) != inventory["device_count"]:
        raise PackageError("incomplete or duplicate generated model inventory")
    return packages


def graph(package: str, target: str) -> set[tuple[str, str]]:
    tree = subprocess.check_output([
        "cargo", "tree", "--locked", "--target", target, "-p", package,
        "--features", "generated-veriloga-catalog", "--edges", "normal,build",
        "--color", "never", "--prefix", "none", "--format", "{p}|{f}",
    ], encoding="utf-8")
    packages = set()
    features = {}
    for line in tree.splitlines():
        identity, enabled = line.removesuffix(" (*)").split("|", 1)
        name, version, *_ = identity.split()
        packages.add((name, version.removeprefix("v")))
        features.setdefault(name, set()).update(enabled.split(","))
    if "generated-veriloga-catalog" not in features[package]:
        raise PackageError(f"catalog missing in {package}")
    if not {"veriloga-native", "veriloga-builtins"} <= features["rspice-core"]:
        raise PackageError(f"native backend or model catalog missing in {package}")
    required = catalog()
    models = {name for name in features if name.startswith("rspice-veriloga-model-")}
    if models != required:
        raise PackageError(f"unexpected model dependency set: {sorted(models ^ required)}")
    for name, enabled in features.items():
        if name == "rspice-conformance" or (
            name.startswith("rspice-") and enabled & {"test-support", "browser-qualification"}
        ):
            raise PackageError(f"test instrumentation in {package}: {name}")
    print(f"{package} on {target}: {len(packages)} packages, native JIT and {len(models)} models")
    return packages


def check_sbom(document: dict, package: str, required: set[tuple[str, str]]) -> None:
    root = document["metadata"]["component"]
    if (document["bomFormat"], root["name"], root["version"]) != (
        "CycloneDX", package, workspace_version()
    ):
        raise PackageError(f"wrong SBOM identity for {package}")
    components = {(item["name"], item["version"]) for item in [root, *document["components"]]}
    missing = required - components
    if missing:
        raise PackageError(f"{package} SBOM missing target dependencies: {sorted(missing)}")
    # --target all includes conditional dependencies beyond the six desktop hosts.
    print(f"{package} SBOM covers {len(required)} required packages, "
          f"{len(components - required)} additional all-target packages")


def verify_host_graphs(evidence: Path, dist: Path, commit: str) -> None:
    # Cross-target Cargo resolution on one machine would miss differences
    # between the build dependencies of the Linux, Windows and macOS hosts.
    required = {package: set() for package in PRODUCTS}
    for target in TARGETS:
        path = evidence / f"native-evidence-{target}" / "packages.json"
        report = json.loads(path.read_bytes())
        if (report["commit"], report["target"]) != (commit, target):
            raise PackageError(f"mismatched build graph in {path}")
        for package in PRODUCTS:
            dependencies = {tuple(pair) for pair in report["packages"][package]}
            names = {name for name, _ in dependencies}
            if package not in names or not catalog() <= names:
                raise PackageError(f"incomplete build graph for {package} in {path}")
            required[package].update(dependencies)
    for package, label in PRODUCTS.items():
        path = dist / f"rspice-{workspace_version()}-{label}.cdx.json"
        check_sbom(json.loads(path.read_bytes()), package, required[package])


def extract(directory: Path, destination: Path, target: str, commit: str) -> Path:
    version = workspace_version()
    path = directory / archive_name(version, target)
    with path.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    if path.with_name(path.name + ".sha256").read_bytes() != f"{digest}  {path.name}\n".encode():
        raise PackageError("archive checksum mismatch")
    verify_identity(path, version, target, commit)
    destination.mkdir()
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            archive.extractall(destination)
    else:
        with tarfile.open(path, "r:gz") as archive:
            archive.extractall(destination, filter="data")
    root = destination / f"rspice-{version}-{target}"
    manifest = json.loads((root / "RELEASE-MANIFEST.json").read_bytes())
    for entry in manifest["files"]:
        with (root / entry["path"]).open("rb") as source:
            if hashlib.file_digest(source, "sha256").hexdigest() != entry["sha256"]:
                raise PackageError(f"packaged payload digest mismatch: {entry['path']}")
    return root


def windows_program(data: bytes) -> tuple[int, set[str]]:
    """The subsystem of a 64-bit Windows program and the libraries it loads, at its start or later."""
    (header,) = struct.unpack_from("<I", data, 0x3C)
    optional = header + 24
    if data[header:header + 4] != b"PE\0\0" or data[optional:optional + 2] != b"\x0b\x02":
        raise PackageError("not a 64-bit Windows program")
    count, optional_size = struct.unpack_from("<H12xH", data, header + 6)
    sections = [struct.unpack_from("<8x4I", data, optional + optional_size + 40 * index)
                for index in range(count)]

    def offset(address: int) -> int:
        for _, start, size, position in sections:
            if start <= address < start + size:
                return position + address - start
        raise PackageError(f"address {address:#x} is outside the program's sections")

    libraries = set()
    # The import table, then the table of libraries loaded at their first call.
    for directory, stride, field in ((1, 20, 12), (13, 32, 4)):
        (table,) = struct.unpack_from("<I", data, optional + 112 + 8 * directory)
        entry = offset(table) if table else None
        while entry and (address := struct.unpack_from("<I", data, entry + field)[0]):
            name = offset(address)
            libraries.add(data[name:data.index(b"\0", name)].decode("ascii").lower())
            entry += stride
    return struct.unpack_from("<H", data, optional + 68)[0], libraries


def glibc_versions(data: bytes) -> set[str]:
    """The glibc symbol versions a 64-bit Linux program or library asks for."""
    if data[4:6] != b"\x02\x01":
        raise PackageError("not a 64-bit little-endian Linux program")
    (table,) = struct.unpack_from("<Q", data, 0x28)
    stride, count = struct.unpack_from("<HH", data, 0x3A)
    sections = [struct.unpack_from("<4xI16xQ8xII", data, table + stride * index)
                for index in range(count)]
    versions = set()
    for kind, offset, link, libraries in sections:
        if kind != 0x6FFFFFFE:  # SHT_GNU_verneed, the versions needed of each library
            continue
        names = sections[link][1]
        for _ in range(libraries):
            needed, first, following = struct.unpack_from("<2xH4xII", data, offset)
            entry = offset + first
            for _ in range(needed):
                name, step = struct.unpack_from("<8xII", data, entry)
                start = names + name
                versions.add(data[start:data.index(b"\0", start)].decode("ascii"))
                entry += step
            offset += following
    return {version for version in versions if version.startswith("GLIBC_")}


def check_glibc(name: str, versions: set[str]) -> None:
    # A name without a number, like GLIBC_ABI_DT_RELR, stands for a newer glibc still.
    numbers = {version: tuple(map(int, version[6:].split("."))) for version in versions
               if re.fullmatch(r"GLIBC_\d+(\.\d+)+", version)}
    newer = sorted(version for version in versions if numbers.get(version, (99,)) > NEWEST_GLIBC)
    if newer or not versions:
        raise PackageError(f"{name} does not start on glibc {'.'.join(map(str, NEWEST_GLIBC))}: "
                           f"it asks for {', '.join(newer) or 'no version'}")
    print(f"{name}: needs {max(numbers, key=numbers.get)}")


def check_programs(root: Path) -> None:
    """Refuse a program that a computer it is offered for could not start."""
    for path in sorted(path for path in root.rglob("*") if path.is_file()):
        data = path.read_bytes()
        if data.startswith(b"MZ"):
            subsystem, libraries = windows_program(data)
            missing = sorted(name for name in libraries if name.startswith(VISUAL_CPP))
            if missing:
                raise PackageError(f"{path.name} needs the Visual C++ runtime: {', '.join(missing)}")
            if subsystem != SUBSYSTEMS.get(path.name, subsystem):
                raise PackageError(f"{path.name} has the wrong Windows subsystem: {subsystem}")
            print(f"{path.name}: subsystem {subsystem}, loads {', '.join(sorted(libraries))}")
        elif data.startswith(b"\x7fELF"):
            check_glibc(path.name, glibc_versions(data))


def check_apple_bundle(bundle: Path) -> None:
    """Refuse an application macOS would call damaged, or one that could not run compiled Verilog-A."""
    if subprocess.run(["codesign", "--verify", "--strict", "--deep", "--verbose=2", bundle]).returncode:
        raise PackageError(f"the signature of {bundle.name} does not match its content")
    shown = subprocess.run(["codesign", "--display", "--verbose=2", "--entitlements", ":-", bundle],
                           check=True, capture_output=True)
    print(shown.stderr.decode())
    if b"(adhoc,runtime)" not in shown.stderr:
        raise PackageError(f"{bundle.name} is not signed for the hardened runtime")
    if plistlib.loads(shown.stdout) != plistlib.loads(APPLE_ENTITLEMENTS.read_bytes()):
        raise PackageError(f"{bundle.name} does not carry its entitlements")


def smoke(root: Path, target: str, commit: str) -> dict:
    cli = root / ("rspice.exe" if "windows" in target else "rspice")
    host = subprocess.check_output(["rustc", "-vV"], text=True).split("host: ")[1].splitlines()[0]
    version = workspace_version()
    env = archive_environment(root)
    identity = subprocess.check_output([cli, "--version"], text=True, timeout=30,
                                       cwd=root, env=env).strip()
    if host != target or identity != f"rspice {version} ({target}, release build, commit {commit})":
        raise PackageError(f"{identity} does not match {target}, {commit} on {host}")
    print(identity)
    health = json.loads(subprocess.check_output([cli, "health", "--json"], timeout=60,
                                                cwd=root, env=env))
    expected = dict(name="rspice", version=version, profile="release", commit=commit, target=target)
    if health["ready"] is not True or not expected.items() <= health["tool"].items():
        raise PackageError(f"unexpected CLI health: {health}")
    # The MEXTRAM505 card requires the generated catalog. A separate divider
    # gives an analytical 3 V * 1 kOhm / (1 kOhm + 1 kOhm) reference.
    deck = root / "smoke.cir"
    deck.write_text(
        "* packaged generated model and reference divider\n"
        "VCC c 0 DC 1\nVB b 0 DC 0\nRB b bx 10k\nRC c cx 1k\n"
        "Q1 cx bx 0 0 qmod\n.model qmod MEXTRAM505 ()\n"
        "Vin in 0 DC 3\nR1 in out 1k\nR2 out 0 1k\n.op\n.end\n",
        encoding="ascii",
    )
    subprocess.run([cli, "run", deck.name, "--no-store", "-f", "csv", "-o", "smoke.csv"],
                   check=True, cwd=root, env=env, timeout=60)
    with (root / "smoke.csv").open(encoding="utf-8-sig", newline="") as source:
        voltages = {row["signal"].upper(): float(row["value"]) for row in csv.DictReader(source)}
    if not math.isclose(voltages["V(OUT)"], 1.5, rel_tol=1e-9) or not math.isfinite(voltages["V(CX)"]):
        raise PackageError(f"wrong packaged operating point: {voltages}")
    print(f"MEXTRAM505 and divider: {voltages}")
    return {"ready": True, "divider_volts": voltages["V(OUT)"], "mextram505_volts": voltages["V(CX)"]}


def qualify_archive(root: Path, target: str, commit: str, directory: Path, evidence: Path) -> None:
    """Bind the report to the extracted payload and the archive that contained it."""
    binary = root / ("rspice.exe" if "windows" in target else "rspice")
    if not binary.is_file() or binary.is_symlink() or binary.resolve().parent != root.resolve():
        raise PackageError(f"missing native package executable: {binary}")
    before = digest(binary)
    observation = smoke(root, target, commit)
    version = workspace_version()
    expected = dict(name="rspice", version=version, profile="release", commit=commit, target=target)
    report = qualify(binary, "catalog", expected, packaged=True)
    if tuple(item["id"] for item in report["cases"]) != ARCHIVE_IDS:
        raise PackageError(f"incomplete CLI qualification report for {target}")
    if before != report["binary_sha256"]:
        raise PackageError(f"extracted executable changed during qualification: {binary}")
    report["smoke"] = observation
    report["archive_sha256"] = digest(directory / archive_name(version, target))
    evidence.mkdir(exist_ok=True, parents=True)
    path = evidence / "cli.json"
    path.write_bytes((json.dumps(report, indent=2, allow_nan=False) + "\n").encode())
    path.with_suffix(".json.sha256").write_bytes(f"{digest(path)}  cli.json\n".encode())
    failed = [(item["id"], item["failure"]) for item in report["cases"] if not item["passed"]]
    if failed or report["passed"] is not True:
        raise PackageError(f"archive CLI qualification failed for {target}: {failed}")
    print(f"{target}: passed {len(report['cases'])} archive checks, executable SHA-256 {before}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("matrix", "features", "sboms", "smoke"))
    parser.add_argument("--target", choices=TARGETS)
    parser.add_argument("--dist", type=Path)
    parser.add_argument("--evidence", type=Path)
    args = parser.parse_args()
    if args.operation == "matrix":
        print(json.dumps({"include": [{"target": t, "os": runner} for t, runner in TARGETS.items()]}))
        return
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if args.operation == "smoke":
        root = extract(args.dist, Path(os.environ["RUNNER_TEMP"]) / "installed RSpice", args.target, commit)
        check_programs(root)
        if "apple" in args.target:
            check_apple_bundle(root / APPLE_BUNDLE)
        qualify_archive(root, args.target, commit, args.dist,
                        args.evidence or Path(os.environ["RUNNER_TEMP"]) / "cli-evidence")
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print(f"root={root}", file=output)
    elif args.operation == "features":
        packages = {name: sorted(graph(name, args.target)) for name in PRODUCTS}
        args.evidence.mkdir(parents=True, exist_ok=True)
        (args.evidence / "packages.json").write_text(json.dumps({
            "commit": commit, "target": args.target, "packages": packages,
        }, indent=2), encoding="utf-8")
    else:
        verify_host_graphs(args.evidence, args.dist, commit)


if __name__ == "__main__":
    main()
