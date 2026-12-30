#!/usr/bin/env python3
"""Create a deterministic, self-describing native RSpice product archive."""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import json
import os
import plistlib
import re
import stat
import struct
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile
from dataclasses import dataclass
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
REPOSITORY = "https://github.com/JaimeHW/RSpice"
SEMVER = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
TARGETS = {
    "x86_64-unknown-linux-gnu": "ubuntu-24.04",
    "aarch64-unknown-linux-gnu": "ubuntu-24.04-arm",
    "x86_64-apple-darwin": "macos-15-intel",
    "aarch64-apple-darwin": "macos-15",
    "x86_64-pc-windows-msvc": "windows-2025",
    "aarch64-pc-windows-msvc": "windows-11-arm",
}
COMMIT = re.compile(r"^[0-9a-f]{40}$")
CLOUD_ADDRESSES = Path(__file__).with_name("cloud-addresses.env")
ZIP_EPOCH_FLOOR = 315_532_800  # 1980-01-01, the earliest ZIP timestamp.
# macOS gives notifications, the Dock and Finder to an application bundle, not to a
# bare executable, so the macOS archives carry the UI binary inside RSpice.app.
APPLE_BUNDLE = "RSpice.app"
APPLICATION_ID = "app.rspice.RSpice"
APPLE_ICON = "RSpice.icns"
# What the hardened runtime must allow for compiled Verilog-A to run.
APPLE_ENTITLEMENTS = ROOT / "crates" / "rspice-app" / "macos" / "RSpice.entitlements"
BRAND_ICON = Path("assets") / "brand" / "rspice.ico"
# "Open in RSpice" on a published page opens a link of this kind.
LINK_SCHEME = "rspice"
LINUX_ICON = Path("assets") / "brand" / "icon-256.png"
LINUX_DESKTOP_ENTRY = f"""\
[Desktop Entry]
Type=Application
Name=RSpice
Comment=Circuit simulator
Exec=rspice-app %u
Icon={APPLICATION_ID}
Terminal=false
Categories=Science;Engineering;Electronics;
MimeType=x-scheme-handler/{LINK_SCHEME};
"""
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
# The icns slots that take a PNG of each edge length the brand icon carries:
# icp4, icp5, icp6 (48 px), ic07 and ic08 at 1x; ic11, ic12 and ic13 at 2x.
ICNS_SLOTS = {
    16: (b"icp4",),
    32: (b"icp5", b"ic11"),
    48: (b"icp6",),
    64: (b"ic12",),
    128: (b"ic07",),
    256: (b"ic08", b"ic13"),
}


class PackageError(ValueError):
    """Release inputs violate the immutable packaging contract."""


@dataclass(frozen=True)
class Payload:
    path: str
    content: bytes
    mode: int

    def manifest_entry(self) -> dict[str, object]:
        return {
            "path": self.path,
            "sha256": hashlib.sha256(self.content).hexdigest(),
            "size": len(self.content),
        }


def workspace_version() -> str:
    with (ROOT / "Cargo.toml").open("rb") as handle:
        return tomllib.load(handle)["workspace"]["package"]["version"]


def rust_toolchain() -> str:
    with (ROOT / "rust-toolchain.toml").open("rb") as handle:
        return tomllib.load(handle)["toolchain"]["channel"]


def server_addresses() -> dict[str, str]:
    """The addresses that every program must carry, whatever its platform."""
    lines = CLOUD_ADDRESSES.read_text(encoding="utf-8").splitlines()
    settings = dict(line.split("=", 1) for line in lines if line.startswith("RSPICE_"))
    names = ("API_ORIGIN", "OBJECT_STORAGE_ORIGIN", "OIDC_ISSUER")
    return {f"RSPICE_CLOUD_{name}": settings[f"RSPICE_CLOUD_{name}"] for name in names}


def validate_inputs(
    binary: Path,
    ui_binary: Path,
    target: str,
    version: str,
    commit: str,
    source_date_epoch: int,
) -> None:
    if not binary.is_file() or binary.is_symlink():
        raise PackageError(f"binary must be a regular file: {binary}")
    if not ui_binary.is_file() or ui_binary.is_symlink():
        raise PackageError(f"UI binary must be a regular file: {ui_binary}")
    program = ui_binary.read_bytes()
    for name, address in server_addresses().items():
        if address.encode() not in program:
            raise PackageError(
                f"RSpice was built without {name}={address}; load {CLOUD_ADDRESSES.name} first"
            )
    if target not in TARGETS:
        raise PackageError(f"invalid Rust target triple: {target!r}")
    if not SEMVER.fullmatch(version):
        raise PackageError(f"release version must be stable SemVer: {version!r}")
    expected_version = workspace_version()
    if version != expected_version:
        raise PackageError(
            f"release version {version!r} does not match workspace {expected_version!r}"
        )
    if not COMMIT.fullmatch(commit):
        raise PackageError("release commit must be 40 lowercase hexadecimal characters")
    if source_date_epoch < ZIP_EPOCH_FLOOR:
        raise PackageError("source-date epoch must be on or after 1980-01-01")


def is_link_like(path: Path) -> bool:
    """Reject symlinks and Windows junctions from immutable release inputs."""
    return path.is_symlink() or (
        hasattr(path, "is_junction") and path.is_junction()
    )


def file_payload(path: str, source: Path, mode: int) -> Payload:
    if not source.is_file() or is_link_like(source):
        raise PackageError(f"release payload source must be a regular file: {source}")
    return Payload(path, source.read_bytes(), mode)


def brand_icon_frames(ico: bytes) -> dict[int, bytes]:
    """The square PNG frames of a Windows icon, by edge length."""
    if len(ico) < 6 or struct.unpack_from("<HH", ico) != (0, 1):
        raise PackageError(f"{BRAND_ICON.as_posix()} is not an icon file")
    (count,) = struct.unpack_from("<H", ico, 4)
    frames = {}
    for index in range(count):
        entry = 6 + 16 * index
        if entry + 16 > len(ico):
            raise PackageError(f"{BRAND_ICON.as_posix()} lists more frames than it holds")
        size, offset = struct.unpack_from("<II", ico, entry + 8)
        frame = ico[offset : offset + size]
        if len(frame) != size or len(frame) < 24 or not frame.startswith(PNG_SIGNATURE):
            raise PackageError(f"{BRAND_ICON.as_posix()} frame {index} is not a PNG")
        width, height = struct.unpack_from(">II", frame, 16)
        if width != height:
            raise PackageError(
                f"{BRAND_ICON.as_posix()} frame {index} is {width}x{height}, not square"
            )
        frames[width] = frame
    return frames


def apple_icon(ico: bytes) -> bytes:
    """An icns file carrying the brand icon's PNG frames in Apple's slots."""
    frames = brand_icon_frames(ico)
    missing = sorted(set(ICNS_SLOTS) - set(frames))
    if missing:
        raise PackageError(
            f"{BRAND_ICON.as_posix()} has no {', '.join(map(str, missing))} px frame"
        )
    elements = b"".join(
        slot + struct.pack(">I", 8 + len(frames[edge])) + frames[edge]
        for edge, slots in sorted(ICNS_SLOTS.items())
        for slot in slots
    )
    return b"icns" + struct.pack(">I", 8 + len(elements)) + elements


def apple_info_plist(version: str) -> bytes:
    return plistlib.dumps(
        {
            "CFBundleDevelopmentRegion": "en",
            "CFBundleDisplayName": "RSpice",
            "CFBundleExecutable": "rspice-app",
            "CFBundleIconFile": APPLE_ICON,
            "CFBundleIdentifier": APPLICATION_ID,
            "CFBundleInfoDictionaryVersion": "6.0",
            "CFBundleName": "RSpice",
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": version,
            "CFBundleURLTypes": [
                {
                    "CFBundleURLName": APPLICATION_ID,
                    "CFBundleURLSchemes": [LINK_SCHEME],
                }
            ],
            "CFBundleVersion": version,
            "NSHighResolutionCapable": True,
        },
        fmt=plistlib.FMT_XML,
        sort_keys=True,
    )


def apple_bundle_payloads(ui_binary: Path, version: str) -> list[Payload]:
    """RSpice.app around the UI binary, and the top-level `rspice-app` that opens it.

    The bundle sits beside the command-line binary, so the installation stays
    one folder.
    """
    contents = f"{APPLE_BUNDLE}/Contents"
    launcher = (
        "#!/bin/sh\n"
        f'exec "$(dirname "$0")/{contents}/MacOS/rspice-app" "$@"\n'
    )
    icon = file_payload(f"{contents}/Resources/{APPLE_ICON}", ROOT / BRAND_ICON, 0o644)
    bundle = [
        file_payload(f"{contents}/MacOS/rspice-app", ui_binary, 0o755),
        Payload(f"{contents}/Info.plist", apple_info_plist(version), 0o644),
        Payload(icon.path, apple_icon(icon.content), icon.mode),
    ]
    return [
        *sign_apple_bundle(bundle),
        Payload("rspice-app", launcher.encode("ascii"), 0o755),
    ]


def sign_apple_bundle(payloads: list[Payload]) -> list[Payload]:
    """The files of RSpice.app under a free signature that covers the whole bundle.

    The linker signs the program alone. Inside a bundle that signature does not
    match what surrounds it, and macOS calls the application damaged.
    """
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        for payload in payloads:
            path = root / payload.path
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(payload.content)
            path.chmod(payload.mode)
        try:
            subprocess.run(
                ["codesign", "--force", "--sign", "-", "--options", "runtime",
                 "--entitlements", APPLE_ENTITLEMENTS, root / APPLE_BUNDLE],
                check=True,
            )
        except (OSError, subprocess.CalledProcessError) as error:
            raise PackageError(f"could not sign {APPLE_BUNDLE}: {error}") from error
        modes = {payload.path: payload.mode for payload in payloads}
        files = (path for path in (root / APPLE_BUNDLE).rglob("*") if path.is_file())
        names = {path.relative_to(root).as_posix(): path for path in files}
        return [file_payload(name, path, modes.get(name, 0o644)) for name, path in names.items()]


def release_payloads(
    binary: Path, ui_binary: Path, target: str, version: str
) -> list[Payload]:
    executable = "rspice.exe" if "windows" in target else "rspice"
    sources = [
        (executable, binary, 0o755),
        ("LICENSE", ROOT / "LICENSE", 0o644),
        ("NOTICE", ROOT / "NOTICE", 0o644),
        ("README.md", ROOT / "README.md", 0o644),
        ("CLI-README.md", ROOT / "crates" / "rspice-cli" / "README.md", 0o644),
        ("Cargo.lock", ROOT / "Cargo.lock", 0o644),
    ]
    payloads = [file_payload(name, source, mode) for name, source, mode in sources]
    if "apple-darwin" in target:
        payloads.extend(apple_bundle_payloads(ui_binary, version))
    else:
        ui_executable = "rspice-app.exe" if "windows" in target else "rspice-app"
        payloads.append(file_payload(ui_executable, ui_binary, 0o755))
    if "linux" in target:
        entry = f"share/applications/{APPLICATION_ID}.desktop"
        icon = f"share/icons/hicolor/256x256/apps/{APPLICATION_ID}.png"
        payloads.append(Payload(entry, LINUX_DESKTOP_ENTRY.encode("ascii"), 0o644))
        payloads.append(file_payload(icon, ROOT / LINUX_ICON, 0o644))
    payloads.sort(key=lambda payload: payload.path)
    paths = [payload.path for payload in payloads]
    if len(paths) != len(set(paths)):
        raise PackageError("release payload contains duplicate archive paths")
    return payloads


def release_manifest(
    payloads: list[Payload],
    target: str,
    version: str,
    commit: str,
    source_date_epoch: int,
) -> bytes:
    document = {
        "schema_version": 1,
        "product": "rspice",
        "version": version,
        "target": target,
        "source": {
            "repository": REPOSITORY,
            "commit": commit,
            "source_date_epoch": source_date_epoch,
        },
        "build": {
            "profile": "release",
            "rust_toolchain": rust_toolchain(),
            "locked_dependencies": True,
        },
        "files": [payload.manifest_entry() for payload in payloads],
    }
    return (json.dumps(document, indent=2, sort_keys=True) + "\n").encode("utf-8")


def zip_timestamp(source_date_epoch: int) -> tuple[int, int, int, int, int, int]:
    import datetime

    moment = datetime.datetime.fromtimestamp(source_date_epoch, datetime.UTC)
    # ZIP stores seconds at two-second precision.
    return (moment.year, moment.month, moment.day, moment.hour, moment.minute, moment.second // 2 * 2)


def zip_archive(prefix: str, payloads: list[Payload], source_date_epoch: int) -> bytes:
    output = io.BytesIO()
    timestamp = zip_timestamp(source_date_epoch)
    with zipfile.ZipFile(
        output, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9
    ) as archive:
        for payload in payloads:
            info = zipfile.ZipInfo(f"{prefix}/{payload.path}", timestamp)
            info.create_system = 3
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = (stat.S_IFREG | payload.mode) << 16
            archive.writestr(info, payload.content, compresslevel=9)
    return output.getvalue()


def tar_gzip_archive(prefix: str, payloads: list[Payload], source_date_epoch: int) -> bytes:
    tar_bytes = io.BytesIO()
    with tarfile.open(fileobj=tar_bytes, mode="w", format=tarfile.PAX_FORMAT) as archive:
        for payload in payloads:
            info = tarfile.TarInfo(f"{prefix}/{payload.path}")
            info.size = len(payload.content)
            info.mode = payload.mode
            info.mtime = source_date_epoch
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            archive.addfile(info, io.BytesIO(payload.content))

    output = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=source_date_epoch) as stream:
        stream.write(tar_bytes.getvalue())
    return output.getvalue()


def atomic_write(path: Path, content: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=path.parent
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "wb") as handle:
            handle.write(content)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def archive_name(version: str, target: str) -> str:
    extension = "zip" if "windows" in target else "tar.gz"
    return f"rspice-{version}-{target}.{extension}"


def package_release(
    *,
    binary: Path,
    ui_binary: Path,
    target: str,
    version: str,
    commit: str,
    source_date_epoch: int,
    output_directory: Path,
) -> tuple[Path, Path]:
    validate_inputs(
        binary,
        ui_binary,
        target,
        version,
        commit,
        source_date_epoch,
    )
    prefix = f"rspice-{version}-{target}"
    payloads = release_payloads(binary, ui_binary, target, version)
    payloads.append(
        Payload(
            "RELEASE-MANIFEST.json",
            release_manifest(payloads, target, version, commit, source_date_epoch),
            0o644,
        )
    )
    payloads.sort(key=lambda payload: payload.path)

    if "windows" in target:
        archive_bytes = zip_archive(prefix, payloads, source_date_epoch)
    else:
        archive_bytes = tar_gzip_archive(prefix, payloads, source_date_epoch)

    name = archive_name(version, target)
    archive_path = output_directory / name
    checksum_path = output_directory / f"{name}.sha256"
    digest = hashlib.sha256(archive_bytes).hexdigest()
    atomic_write(archive_path, archive_bytes)
    atomic_write(checksum_path, f"{digest}  {name}\n".encode("ascii"))
    return archive_path, checksum_path


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--ui-binary", type=Path, required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--source-date-epoch", type=int, required=True)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def main() -> int:
    arguments = parse_args()
    try:
        archive, checksum = package_release(
            binary=arguments.binary.absolute(),
            ui_binary=arguments.ui_binary.absolute(),
            target=arguments.target,
            version=arguments.version,
            commit=arguments.commit,
            source_date_epoch=arguments.source_date_epoch,
            output_directory=arguments.out.resolve(),
        )
    except (OSError, PackageError) as error:
        raise SystemExit(f"release packaging failed: {error}") from error
    print(archive)
    print(checksum)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
