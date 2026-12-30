import hashlib
import json
import os
import plistlib
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock
import zipfile
from pathlib import Path


sys.path.insert(0, str(Path(__file__).resolve().parent))
from package_native import (  # noqa: E402
    APPLE_BUNDLE,
    PackageError,
    Payload,
    TARGETS,
    package_release,
    server_addresses,
    workspace_version,
)

import verify_native  # noqa: E402
import check_native  # noqa: E402
import check_cli_evidence as evidence  # noqa: E402

COMMIT = "0123456789abcdef" * 2 + "01234567"
EPOCH = 1_700_000_000


def sign_without_a_mac(payloads: list[Payload]) -> list[Payload]:
    seal = Payload(f"{APPLE_BUNDLE}/Contents/_CodeSignature/CodeResources", b"seal", 0o644)
    return [*payloads, seal]


class NativeReleasePackageTests(unittest.TestCase):
    def fixtures(self, root: Path, target: str) -> tuple[Path, Path]:
        suffix = ".exe" if "windows" in target else ""
        binary = root / f"rspice{suffix}"
        ui_binary = root / f"rspice-app{suffix}"
        binary.write_bytes(b"deterministic-rspice-binary\x00fixture")
        addresses = "\x00".join(server_addresses().values()).encode()
        ui_binary.write_bytes(b"deterministic-rspice-app-binary\x00fixture\x00" + addresses)
        return binary, ui_binary

    def package(self, root: Path, target: str) -> tuple[Path, Path]:
        binary, ui_binary = self.fixtures(root, target)
        with mock.patch("package_native.sign_apple_bundle", side_effect=sign_without_a_mac):
            return package_release(
                binary=binary,
                ui_binary=ui_binary,
                target=target,
                version=workspace_version(),
                commit=COMMIT,
                source_date_epoch=EPOCH,
                output_directory=root / "dist",
            )

    def assert_checksum(self, archive: Path, checksum: Path) -> None:
        expected, name = checksum.read_text(encoding="ascii").strip().split("  ")
        self.assertEqual(name, archive.name)
        self.assertEqual(expected, hashlib.sha256(archive.read_bytes()).hexdigest())

    def test_tar_package_is_deterministic_manifested_and_checksumbound(self) -> None:
        with tempfile.TemporaryDirectory() as first, tempfile.TemporaryDirectory() as second:
            archive, checksum = self.package(Path(first), "x86_64-unknown-linux-gnu")
            repeated, _ = self.package(Path(second), "x86_64-unknown-linux-gnu")
            self.assertEqual(archive.read_bytes(), repeated.read_bytes())
            self.assert_checksum(archive, checksum)

            with tarfile.open(archive, "r:gz") as package:
                names = package.getnames()
                prefix = f"rspice-{workspace_version()}-x86_64-unknown-linux-gnu"
                self.assertIn(f"{prefix}/rspice", names)
                self.assertIn(f"{prefix}/rspice-app", names)
                manifest = json.load(package.extractfile(f"{prefix}/RELEASE-MANIFEST.json"))
                executable = package.getmember(f"{prefix}/rspice")
                ui_executable = package.getmember(f"{prefix}/rspice-app")
                self.assertEqual(executable.mode, 0o755)
                self.assertEqual(ui_executable.mode, 0o755)
                entry = f"{prefix}/share/applications/app.rspice.RSpice.desktop"
                entry = package.extractfile(entry).read().decode("ascii")
                self.assertIn("\nExec=rspice-app %u\n", entry)
                self.assertIn("\nMimeType=x-scheme-handler/rspice;\n", entry)

            self.assertEqual(manifest["schema_version"], 1)
            self.assertEqual(manifest["source"]["commit"], COMMIT)
            self.assertTrue(manifest["build"]["locked_dependencies"])
            payload_paths = [entry["path"] for entry in manifest["files"]]
            for required in [
                "CLI-README.md",
                "Cargo.lock",
                "LICENSE",
                "NOTICE",
                "README.md",
                "rspice-app",
            ]:
                self.assertIn(required, payload_paths)
            self.assertFalse(any(path.startswith("models/") for path in payload_paths))

    def test_macos_tar_carries_the_application_bundle_and_its_launcher(self) -> None:
        target = "aarch64-apple-darwin"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archive, checksum = self.package(root, target)
            self.assert_checksum(archive, checksum)
            prefix = f"rspice-{workspace_version()}-{target}"
            contents = f"{prefix}/RSpice.app/Contents"
            with tarfile.open(archive, "r:gz") as package:
                ui_executable = package.getmember(f"{contents}/MacOS/rspice-app")
                launcher = package.getmember(f"{prefix}/rspice-app")
                info = plistlib.load(package.extractfile(f"{contents}/Info.plist"))
                icon = package.extractfile(f"{contents}/Resources/RSpice.icns").read()
                manifest = json.load(package.extractfile(f"{prefix}/RELEASE-MANIFEST.json"))
                package.extractall(root / "installed", filter="data")
            self.assertEqual(ui_executable.mode, 0o755)
            self.assertEqual(launcher.mode, 0o755)
            self.assertEqual(info["CFBundleIdentifier"], "app.rspice.RSpice")
            self.assertEqual(info["CFBundleExecutable"], "rspice-app")
            self.assertEqual(info["CFBundlePackageType"], "APPL")
            self.assertEqual(info["CFBundleShortVersionString"], workspace_version())
            self.assertEqual(info["CFBundleVersion"], workspace_version())
            self.assertEqual(info["CFBundleIconFile"], "RSpice.icns")
            [link] = info["CFBundleURLTypes"]
            self.assertEqual(link["CFBundleURLSchemes"], ["rspice"])
            self.assertTrue(info["NSHighResolutionCapable"])

            self.assertEqual(icon[:4], b"icns")
            self.assertEqual(int.from_bytes(icon[4:8], "big"), len(icon))
            slots, offset = [], 8
            while offset < len(icon):
                slot = icon[offset : offset + 4]
                length = int.from_bytes(icon[offset + 4 : offset + 8], "big")
                self.assertTrue(icon[offset + 8 :].startswith(b"\x89PNG\r\n\x1a\n"))
                slots.append(slot)
                offset += length
            self.assertEqual(offset, len(icon))
            self.assertEqual(
                slots,
                [b"icp4", b"icp5", b"ic11", b"icp6", b"ic12", b"ic07", b"ic08", b"ic13"],
            )

            payload_paths = [entry["path"] for entry in manifest["files"]]
            for required in [
                "RSpice.app/Contents/Info.plist",
                "RSpice.app/Contents/MacOS/rspice-app",
                "RSpice.app/Contents/Resources/RSpice.icns",
                "RSpice.app/Contents/_CodeSignature/CodeResources",
                "rspice-app",
            ]:
                self.assertIn(required, payload_paths)

            if os.name != "nt":
                installed = root / "installed" / prefix
                bundled = installed / "RSpice.app" / "Contents" / "MacOS" / "rspice-app"
                bundled.write_text('#!/bin/sh\nprintf "%s|" "$@"\n', encoding="ascii")
                bundled.chmod(0o755)
                opened = subprocess.run(
                    [str(installed / "rspice-app"), "a", "b c"],
                    cwd=root,
                    capture_output=True,
                    check=True,
                    text=True,
                )
                self.assertEqual(opened.stdout, "a|b c|")

    def test_macos_package_without_a_signature_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as directory, mock.patch(
            "package_native.subprocess.run", side_effect=FileNotFoundError("codesign")
        ):
            root = Path(directory)
            binary, ui_binary = self.fixtures(root, "aarch64-apple-darwin")
            with self.assertRaisesRegex(PackageError, "could not sign RSpice.app"):
                package_release(
                    binary=binary,
                    ui_binary=ui_binary,
                    target="aarch64-apple-darwin",
                    version=workspace_version(),
                    commit=COMMIT,
                    source_date_epoch=EPOCH,
                    output_directory=root / "dist",
                )
            self.assertFalse((root / "dist").exists())

    def test_windows_zip_contains_canonical_executable_and_metadata(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            archive, checksum = self.package(Path(directory), "x86_64-pc-windows-msvc")
            self.assert_checksum(archive, checksum)
            prefix = f"rspice-{workspace_version()}-x86_64-pc-windows-msvc"
            with zipfile.ZipFile(archive) as package:
                self.assertIn(f"{prefix}/rspice.exe", package.namelist())
                self.assertIn(f"{prefix}/rspice-app.exe", package.namelist())
                manifest = json.loads(
                    package.read(f"{prefix}/RELEASE-MANIFEST.json").decode("utf-8")
                )
            self.assertEqual(manifest["target"], "x86_64-pc-windows-msvc")

    def test_workspace_version_mismatch_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary, ui_binary = self.fixtures(root, "x86_64-unknown-linux-gnu")
            with self.assertRaisesRegex(PackageError, "does not match workspace"):
                package_release(
                    binary=binary,
                    ui_binary=ui_binary,
                    target="x86_64-unknown-linux-gnu",
                    version="99.0.0",
                    commit=COMMIT,
                    source_date_epoch=EPOCH,
                    output_directory=root / "dist",
                )

    def test_a_program_without_the_servers_addresses_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary, ui_binary = self.fixtures(root, "x86_64-unknown-linux-gnu")
            complete = ui_binary.read_bytes()
            for name, address in server_addresses().items():
                ui_binary.write_bytes(complete.replace(address.encode(), b""))
                with self.assertRaisesRegex(PackageError, "RSpice was built without RSPICE_CLOUD_"):
                    package_release(
                        binary=binary,
                        ui_binary=ui_binary,
                        target="x86_64-unknown-linux-gnu",
                        version=workspace_version(),
                        commit=COMMIT,
                        source_date_epoch=EPOCH,
                        output_directory=root / name,
                    )

    def test_missing_ui_binary_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary, ui_binary = self.fixtures(root, "x86_64-unknown-linux-gnu")
            ui_binary.unlink()
            with self.assertRaisesRegex(PackageError, "UI binary must be a regular file"):
                package_release(
                    binary=binary,
                    ui_binary=ui_binary,
                    target="x86_64-unknown-linux-gnu",
                    version=workspace_version(),
                    commit=COMMIT,
                    source_date_epoch=EPOCH,
                    output_directory=root / "dist",
                )


class ProgramRequirementTests(unittest.TestCase):
    """What the packaged programs ask of the computer they are started on."""

    @staticmethod
    def windows(started: list[str], delayed: list[str], subsystem: int = 3) -> bytes:
        """The headers and the one section of a program that loads these libraries."""
        base, position = 0x1000, 0x200
        names = b"".join(name.encode() + b"\0" for name in started + delayed)
        tables, at = [], base + 20 * (len(started) + 1) + 32 * (len(delayed) + 1)
        for libraries, size, field in ((started, 20, 12), (delayed, 32, 4)):
            table = b""
            for name in libraries:
                table += struct.pack("<I", at).rjust(field + 4, b"\0").ljust(size, b"\0")
                at += len(name) + 1
            tables.append(table + bytes(size))
        section = b"".join(tables) + names
        optional = bytearray(b"\x0b\x02".ljust(240, b"\0"))
        struct.pack_into("<H", optional, 68, subsystem)
        struct.pack_into("<I", optional, 112 + 8, base)
        struct.pack_into("<I", optional, 112 + 8 * 13, base + len(tables[0]))
        header = b"MZ".ljust(0x3C, b"\0") + struct.pack("<I", 0x40) + b"PE\0\0"
        header += struct.pack("<HH12xHH", 0x8664, 1, len(optional), 0) + optional
        header += struct.pack("<8s4I16x", b".rdata", len(section), base, len(section), position)
        return header.ljust(position, b"\0") + section

    @staticmethod
    def linux(*libraries: list[str]) -> bytes:
        """The version table of a program that asks each library for these symbol versions."""
        names, table = b"\0", b""
        for place, versions in enumerate(libraries, 1):
            entries = b""
            for index, version in enumerate(versions, 1):
                entries += struct.pack("<IHHII", 0, 0, 2, len(names), 16 * (index < len(versions)))
                names += version.encode() + b"\0"
            following = (16 + len(entries)) * (place < len(libraries))
            table += struct.pack("<HHIII", 1, len(versions), 0, 16, following) + entries
        sections = struct.pack("<IIQQQQIIQQ", 0, 3, 0, 0, 64, len(names), 0, 0, 1, 0)
        sections += struct.pack("<IIQQQQIIQQ", 0, 0x6FFFFFFE, 0, 0, 64 + len(names), len(table),
                                0, len(libraries), 4, 0)
        header = b"\x7fELF\x02\x01\x01".ljust(40, b"\0")
        header += struct.pack("<Q10xHH2x", 64 + len(names) + len(table), 64, 2)
        return header + names + table + sections

    def check(self, name: str, program: bytes) -> None:
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / name).write_bytes(program)
            (Path(directory) / "README.md").write_text("no program", encoding="ascii")
            check_native.check_programs(Path(directory))

    def test_a_windows_program_that_needs_the_visual_cpp_runtime_is_refused(self) -> None:
        self.check("rspice.exe", self.windows(["KERNEL32.dll", "ntdll.dll"], ["SHELL32.dll"]))
        for started, delayed, missing in (
            (["KERNEL32.dll", "VCRUNTIME140.dll"], [], "vcruntime140.dll"),
            (["MSVCP140.dll"], ["SHELL32.dll"], "msvcp140.dll"),
            (["KERNEL32.dll"], ["SHELL32.dll", "VCRUNTIME140_1.dll"], "vcruntime140_1.dll"),
        ):
            with self.subTest(missing=missing), self.assertRaisesRegex(PackageError, missing):
                self.check("rspice.exe", self.windows(started, delayed))

    def test_a_linux_program_that_needs_a_glibc_after_2_28_is_refused(self) -> None:
        old = ["GLIBC_2.2.5", "GLIBC_2.28", "GLIBC_2.9"]
        self.check("rspice", self.linux(old, ["GCC_4.2.0"]))
        for version in ("GLIBC_2.29", "GLIBC_2.38", "GLIBC_3.0", "GLIBC_ABI_DT_RELR"):
            with self.subTest(version=version), self.assertRaisesRegex(PackageError, version):
                self.check("rspice-app", self.linux(["GCC_3.0"], [*old, version]))
        with self.assertRaisesRegex(PackageError, "no version"):
            self.check("rspice", self.linux(["GCC_3.0"]))

    def test_only_the_windows_command_line_is_a_console_program(self) -> None:
        for name, subsystem, other in (("rspice-app.exe", 2, 3), ("rspice.exe", 3, 2)):
            with self.subTest(name=name):
                self.check(name, self.windows(["KERNEL32.dll"], [], subsystem))
                with self.assertRaisesRegex(PackageError, "subsystem"):
                    self.check(name, self.windows(["KERNEL32.dll"], [], other))


class NativePublisherTests(unittest.TestCase):
    @staticmethod
    def cli_report(target, *, build="catalog", archived=True):
        tool = dict(name="rspice", version=workspace_version(), target=target, commit=COMMIT,
                    profile="release" if archived else "debug")
        cases = []
        for name, code in sorted(evidence.IDS.items(), key=lambda item: item[1]):
            if archived and code not in evidence.ARCHIVE_IDS:
                continue
            commands = [dict(args=[name, "--json"], expected=exits, exit=exits[0],
                             run_id=f"{code}-{index}")
                        for index, exits in enumerate(evidence.expected_exits(code, build))]
            item = dict(id=code, name=name, commands=commands, passed=True)
            if code == "CLI003":
                item.update(scope="CLI tests", workflows={"study_files": "partial"})
            cases.append(item)
        return dict(schema="rspice.cli.release", schema_version=1, workflow_run="123",
                    scope="archive" if archived else "source", tool=tool, build=build,
                    models=evidence.catalog_names() if build == "catalog" else [],
                    features=["generated-veriloga-catalog"] if build == "catalog" else [],
                    cases=cases, schemas=evidence.SCHEMAS.copy(), passed=True,
                    smoke=dict(ready=True, divider_volts=1.5, mextram505_volts=1.0),
                    binary_sha256=hashlib.sha256(b"deterministic-rspice-binary\x00fixture").hexdigest())

    @staticmethod
    def checksum(asset):
        digest = hashlib.sha256(asset.read_bytes()).hexdigest()
        return f"{digest}  {asset.name}\n".encode()

    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.assets = Path(root.name) / "assets"
        self.archives = []
        version = workspace_version()
        for target in TARGETS:
            archive, checksum = NativeReleasePackageTests().package(Path(root.name), target)
            output = self.assets / f"release-native-{target}"
            output.mkdir(parents=True)
            self.archives.append(archive.rename(output / archive.name))
            checksum.rename(output / checksum.name)
        sbom = self.assets / "release-sbom"
        sbom.mkdir()
        for kind in ("cli", "ui"):
            asset = sbom / f"rspice-{version}-{kind}.cdx.json"
            asset.write_bytes(b'{"bomFormat":"CycloneDX"}')
            asset.with_suffix(".json.sha256").write_bytes(self.checksum(asset))

        env = mock.patch.dict(os.environ, GITHUB_REF=f"refs/tags/v{version}")
        env.start()
        self.addCleanup(env.stop)

    def test_complete_candidate_can_be_created_and_repaired(self):
        expected = {
            f"{architecture}-{suffix}"
            for architecture in ("x86_64", "aarch64")
            for suffix in ("pc-windows-msvc", "apple-darwin", "unknown-linux-gnu")
        }
        self.assertEqual(set(TARGETS), expected)
        candidate = Path(os.environ.get("RSPICE_REHEARSAL_ASSETS", self.assets))
        commit = os.environ.get("RSPICE_REHEARSAL_COMMIT", COMMIT)
        assets = verify_native.verify(candidate, commit)
        self.assertEqual(len(assets), 16)
        tag = f"v{workspace_version()}"
        with mock.patch("verify_native.gh") as gh, mock.patch(
            "verify_native.subprocess.check_output", return_value=""
        ):
            verify_native.publish(candidate, commit)
            gh.assert_called_once_with("release", "create", tag, *map(str, assets),
                                       "--verify-tag", "--title", f"RSpice {workspace_version()}",
                                       "--generate-notes")

        last = assets[-1]
        def release(*args):
            if args[1] == "view":
                return json.dumps({"assets": [{"name": last.name}]})
            if args[1] == "download":
                (Path(args[-1]) / last.name).write_bytes(contents)
        with mock.patch("verify_native.gh", side_effect=release) as gh, mock.patch(
            "verify_native.subprocess.check_output", return_value=tag
        ):
            contents = b"wrong existing immutable asset"
            with self.assertRaisesRegex(PackageError, "immutable"):
                verify_native.publish(candidate, commit)
            self.assertEqual([call.args[1] for call in gh.call_args_list], ["view", "download"])
            contents = last.read_bytes()
            verify_native.publish(candidate, commit)
            gh.assert_called_with("release", "upload", tag, *map(str, assets[:-1]))

    def test_packaged_cli_and_manifest_are_extracted_on_every_host(self):
        for target in TARGETS:
            with self.subTest(target=target):
                root = check_native.extract(
                    self.assets / f"release-native-{target}",
                    self.assets.parent / target, target, COMMIT,
                )
                exe = root / ("rspice.exe" if "windows" in target else "rspice")
                self.assertEqual(exe.read_bytes(), b"deterministic-rspice-binary\x00fixture")

    def test_archive_smoke_requires_matching_identity_and_numerical_output(self):
        target = next(iter(TARGETS))
        root = self.assets.parent
        version = workspace_version()
        health = {"ready": True, "tool": {"name": "rspice", "version": version,
                  "profile": "release", "commit": COMMIT, "target": target}}
        expected = f"rspice {version} ({target}, release build, commit {COMMIT})"
        with mock.patch("check_native.subprocess.check_output") as output, mock.patch(
            "check_native.subprocess.run"
        ) as run:
            def cli_result(number, identity=expected):
                output.side_effect = [f"host: {target}", identity, json.dumps(health)]
                (root / "smoke.csv").write_text(
                    f"signal,value\nV(OUT),{number}\nV(CX),1.0\n", encoding="ascii"
                )
                check_native.smoke(root, target, COMMIT)

            with self.assertRaisesRegex(PackageError, "does not match"):
                cli_result("1.5", expected.replace(COMMIT, "old"))
            run.assert_not_called()
            for number in ("NaN", "0.0", "1.5001"):
                with self.assertRaisesRegex(PackageError, "operating point"):
                    cli_result(number)
            cli_result("1.5")
            self.assertIn("MEXTRAM505", (root / "smoke.cir").read_text())
            self.assertEqual(run.call_args.args[0][0], root / "rspice")
            self.assertEqual(run.call_args.kwargs["cwd"], root)
            self.assertNotIn("LD_LIBRARY_PATH", run.call_args.kwargs["env"])

    def test_archive_runner_only_receives_the_extracted_cli(self):
        target = next(iter(TARGETS))
        directory = self.assets / f"release-native-{target}"
        root = check_native.extract(directory, self.assets.parent / "installed CLI", target, COMMIT)
        cli = root / "rspice"
        evidence = self.assets.parent / "evidence"
        report = dict(passed=True, cases=[dict(id=code, passed=True) for code in check_native.ARCHIVE_IDS],
                      binary_sha256=check_native.digest(cli))
        with mock.patch("check_native.smoke", return_value={}), mock.patch(
            "check_native.qualify", return_value=report
        ) as invoke:
            check_native.qualify_archive(root, target, COMMIT, directory, evidence)
            invoke.assert_called_once_with(cli, "catalog", dict(
                name="rspice", version=workspace_version(), target=target, profile="release",
                commit=COMMIT
            ), packaged=True)
            self.assertEqual((evidence / "cli.json.sha256").read_bytes(),
                             self.checksum(evidence / "cli.json"))
            report["binary_sha256"] = "f" * 64
            with self.assertRaisesRegex(PackageError, "executable changed"):
                check_native.qualify_archive(root, target, COMMIT, directory, evidence)
            cli.unlink()
            with self.assertRaisesRegex(PackageError, "missing native package executable"):
                check_native.qualify_archive(root, target, COMMIT, directory, evidence)

    def test_cli_probe_inventory_and_exit_expectations_cannot_be_rewritten(self):
        target = next(iter(TARGETS))

        def validate(report):
            evidence.validate_report(report, COMMIT, "123", target, "catalog", archived=True)

        report = self.cli_report(target)
        validate(report)
        cases = report["cases"]
        for change in [
            dict(cases=[]), dict(cases=cases[1:]), dict(cases=cases + cases[:1]),
            dict(cases=[cases[0] | {"name": "different"}, *cases[1:]]),
            dict(cases=[cases[0] | {"commands": []}, *cases[1:]]),
            dict(tool=report["tool"] | {"target": "different"}),
            dict(tool=report["tool"] | {"profile": "debug"}),
            dict(tool=report["tool"] | {"commit": "0" * 40}),
            dict(workflow_run="old"), dict(features=[]), dict(models=[]), dict(schemas={}),
            dict(smoke=report["smoke"] | {"divider_volts": 2}),
        ]:
            with self.assertRaises(ValueError):
                validate(report | change)
        command = next(case for case in cases if case["id"] == "CLI022")["commands"][0]
        self.assertEqual(command["exit"], 3)
        for code in (0, 70):
            command.update(exit=code, expected=[code])
            with self.assertRaisesRegex(ValueError, "changed its expected exits"):
                validate(report)

    def test_all_six_archive_reports_bind_to_their_payload_and_the_full_rehearsal(self):
        folder = self.assets.parent / "qualification"
        for target, archive in zip(TARGETS, self.archives, strict=True):
            report = self.cli_report(target)
            report["archive_sha256"] = evidence.digest(archive)
            path = folder / f"native-evidence-{target}" / "cli.json"
            path.parent.mkdir(parents=True)
            path.write_text(json.dumps(report), encoding="utf8")
            path.with_suffix(".json.sha256").write_bytes(self.checksum(path))
        index = evidence.archive_index(folder, self.assets, COMMIT, "123")
        self.assertEqual(len(index["packages"]), 6)
        index_path = folder / "cli-archive-index/index.json"
        index_path.parent.mkdir()
        index_path.write_text(json.dumps(index), encoding="utf8")
        for build in ("lean", "catalog"):
            source = self.cli_report("x86_64-unknown-linux-gnu", build=build, archived=False)
            destination = folder / f"cli-source-{build}" / "cli-source.json"
            destination.parent.mkdir()
            destination.write_text(json.dumps(source), encoding="utf8")
        jobs = {name: {"result": "success"} for name in
                ("native", "engine", "correctness", "conformance")}
        self.assertTrue(evidence.rehearsal(folder, COMMIT, "123", jobs)["passed"])
        with self.assertRaisesRegex(ValueError, "unsuccessful rehearsal"):
            evidence.rehearsal(folder, COMMIT, "123", jobs | {"correctness": {"result": "skipped"}})
        # A valid-looking rewrite, followed by an updated detached checksum,
        # must fail both the record integrity and executable identity checks.
        report["binary_sha256"] = "0" * 64
        path.write_text(json.dumps(report), encoding="utf8")
        with self.assertRaisesRegex(ValueError, "corrupted CLI report"):
            evidence.archive_index(folder, self.assets, COMMIT, "123")
        path.with_suffix(".json.sha256").write_bytes(self.checksum(path))
        with self.assertRaisesRegex(ValueError, "shipped bytes"):
            evidence.archive_index(folder, self.assets, COMMIT, "123")
        with self.assertRaisesRegex(ValueError, "differs from native"):
            evidence.rehearsal(folder, COMMIT, "123", jobs)
        path.write_bytes(b"")
        with self.assertRaisesRegex(ValueError, "missing or invalid"):
            evidence.archive_index(folder, self.assets, COMMIT, "123")

    def test_target_graph_requires_models_and_rejects_test_only_features(self):
        tree = (
            "rspice-cli v0.1.0|default,generated-veriloga-catalog\n"
            "rspice-core v0.1.0|veriloga-builtins,veriloga-native\n"
        ) + "".join(f"{name} v0.1.0|default\n" for name in check_native.catalog())
        with mock.patch("check_native.subprocess.check_output") as cargo:
            target = next(iter(TARGETS))
            cargo.return_value = tree
            check_native.graph("rspice-cli", target)
            cargo.return_value = tree.rsplit("\n", 2)[0]
            with self.assertRaisesRegex(PackageError, "model dependency set"):
                check_native.graph("rspice-cli", target)
            cargo.return_value = tree.replace("veriloga-native", "veriloga-native,test-support")
            with self.assertRaisesRegex(PackageError, "test instrumentation"):
                check_native.graph("rspice-cli", target)

    def test_sboms_include_dependencies_of_the_actual_build_hosts(self):
        root = self.assets.parent
        version = workspace_version()
        models = [dict(name=name, version=version) for name in check_native.catalog()]
        hosts = [dict(name=target, version="1.0.0") for target in TARGETS]
        for target, dependency in zip(TARGETS, hosts):
            output = root / f"native-evidence-{target}"
            output.mkdir()
            packages = {
                package: [[package, version], *[
                    [item["name"], item["version"]] for item in [*models, dependency]
                ]]
                for package in check_native.PRODUCTS
            }
            (output / "packages.json").write_text(json.dumps({
                "target": target, "commit": COMMIT, "packages": packages,
            }), encoding="utf-8")
        for package, label in check_native.PRODUCTS.items():
            document = {
                "bomFormat": "CycloneDX",
                "metadata": {"component": {"name": package, "version": version}},
                "components": models + hosts,
            }
            path = root / f"rspice-{version}-{label}.cdx.json"
            path.write_text(json.dumps(document), encoding="utf-8")
        check_native.verify_host_graphs(root, root, COMMIT)
        with self.assertRaisesRegex(PackageError, "mismatched build graph"):
            check_native.verify_host_graphs(root, root, "0" * 40)
        document["components"].pop()
        path.write_text(json.dumps(document), encoding="utf-8")
        with self.assertRaisesRegex(PackageError, "missing target dependencies"):
            check_native.verify_host_graphs(root, root, COMMIT)

    def test_sbom_must_cover_each_shipped_model_at_its_locked_version(self):
        model = {"name": "rspice-veriloga-model-angelov", "version": workspace_version()}
        package = "rspice-app"
        root = {"name": package, "version": workspace_version()}
        required = {(item["name"], item["version"]) for item in (root, model)}
        document = {
            "bomFormat": "CycloneDX",
            "metadata": {"component": root},
            "components": [model],
        }
        check_native.check_sbom(document, package, required)
        for components in ([], [dict(model, version="99.0.0")]):
            with self.assertRaisesRegex(PackageError, "missing target dependencies"):
                check_native.check_sbom(dict(document, components=components), package, required)

    def test_incomplete_or_wrong_candidate_never_contacts_destination(self):
        archive, other = self.archives[:2]
        sidecar = archive.with_name(archive.name + ".sha256")
        cases = [
            (archive, None),
            (sidecar, None),
            (self.assets / "release-sbom" / "rspice", b"raw executable"),
            (other.parent / archive.name, archive.read_bytes()),
            (sidecar, self.checksum(other)),
            (sidecar, self.checksum(archive).replace(archive.name.encode(), other.name.encode())),
            (archive, b"corrupt"),
        ]
        with mock.patch("verify_native.subprocess.check_output") as command:
            for path, content in cases:
                with self.subTest(path=path):
                    previous = path.read_bytes() if path.exists() else None
                    if content is None:
                        path.unlink()
                    else:
                        path.write_bytes(content)
                    with self.assertRaises(PackageError):
                        verify_native.publish(self.assets, COMMIT)
                    if previous is None:
                        path.unlink()
                    else:
                        path.write_bytes(previous)
            with self.assertRaisesRegex(PackageError, "identity"):
                verify_native.publish(self.assets, "0" * 40)
            command.assert_not_called()


if __name__ == "__main__":
    unittest.main()
