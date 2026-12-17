#!/usr/bin/env python3
"""Verify a complete candidate before creating a release or repairing missing assets."""

import argparse
import hashlib
import json
import os
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path

from package_native import (
    TARGETS, PackageError, archive_name, is_link_like, workspace_version,
)


def verify_identity(path: Path, version: str, target: str, commit: str) -> None:
    member = f"rspice-{version}-{target}/RELEASE-MANIFEST.json"
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            manifest = json.loads(archive.read(member))
    else:
        with tarfile.open(path, "r:gz") as archive:
            manifest = json.load(archive.extractfile(member))
    if (manifest["product"], manifest["version"], manifest["target"],
            manifest["source"]["commit"]) != ("rspice", version, target, commit):
        raise PackageError(f"wrong release identity in {path}")


def exact_directory(directory: Path, expected: set[str]) -> None:
    actual = {path.name for path in directory.iterdir()}
    if actual != expected:
        raise PackageError(
            f"{directory}: missing {sorted(expected - actual)}, extra {sorted(actual - expected)}"
        )


def verify(root: Path, commit: str) -> list[Path]:
    version = workspace_version()
    groups = {
        f"release-native-{target}": {archive_name(version, target): target}
        for target in TARGETS
    }
    groups["release-sbom"] = {
        f"rspice-{version}-{kind}.cdx.json": None for kind in ("cli", "ui")
    }
    exact_directory(root, set(groups))
    assets = {}
    for group, entries in groups.items():
        directory = root / group
        if is_link_like(directory) or not directory.is_dir():
            raise PackageError(f"invalid artifact directory: {directory}")
        names = set(entries) | {f"{name}.sha256" for name in entries}
        exact_directory(directory, names)
        for name in sorted(names):
            path = directory / name
            if name in assets or is_link_like(path) or not path.is_file():
                raise PackageError(f"duplicate or invalid release asset: {path}")
            assets[name] = path
        for name, target in entries.items():
            with assets[name].open("rb") as source:
                digest = hashlib.file_digest(source, "sha256").hexdigest()
            if assets[f"{name}.sha256"].read_bytes() != f"{digest}  {name}\n".encode():
                raise PackageError(f"incorrect checksum or filename: {name}")
            if target:
                verify_identity(assets[name], version, target, commit)
            elif json.loads(assets[name].read_bytes())["bomFormat"] != "CycloneDX":
                raise PackageError(f"invalid SBOM: {name}")
    return list(assets.values())


def gh(*args: str) -> str:
    return subprocess.check_output(
        ["gh", *args, "--repo", os.environ["GITHUB_REPOSITORY"]], text=True
    )


def publish(root: Path, commit: str) -> None:
    assets = verify(root, commit)
    version = workspace_version()
    tag = f"v{version}"
    if os.environ["GITHUB_REF"] != f"refs/tags/{tag}":
        raise PackageError("refusing publication outside the validated tag")
    # A failed lookup must not be mistaken for an absent release. The validated
    # tag may predate the most recent releases, so paginate through all pages.
    releases = subprocess.check_output([
        "gh", "api", "--paginate", "repos/{owner}/{repo}/releases?per_page=100",
        "--jq", ".[].tag_name",
    ], text=True).splitlines()
    if tag not in releases:
        gh("release", "create", tag, *map(str, assets),
           "--verify-tag", "--title", f"RSpice {version}", "--generate-notes")
        return

    existing = json.loads(gh("release", "view", tag, "--json", "assets"))["assets"]
    names = {item["name"] for item in existing}
    if len(names) != len(existing) or names - {asset.name for asset in assets}:
        raise PackageError("unexpected assets on existing release")
    if names:
        with tempfile.TemporaryDirectory() as directory:
            gh("release", "download", tag, "--dir", directory)
            exact_directory(Path(directory), names)
            for asset in assets:
                if asset.name not in names:
                    continue
                with asset.open("rb") as new, (Path(directory) / asset.name).open("rb") as old:
                    if hashlib.file_digest(new, "sha256").digest() != hashlib.file_digest(old, "sha256").digest():
                        raise PackageError(f"refusing to replace immutable asset: {asset.name}")
    missing = [str(asset) for asset in assets if asset.name not in names]
    if missing:
        gh("release", "upload", tag, *missing)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("commit")
    parser.add_argument("--publish", action="store_true")
    args = parser.parse_args()
    if args.publish:
        publish(args.root, args.commit)
    else:
        for asset in verify(args.root, args.commit):
            print(asset)
