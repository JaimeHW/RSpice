#!/usr/bin/env python3
"""Keep extracted application crates below their declared owners."""

from __future__ import annotations

import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# Direct application-layer edges. Existing engine/trust crates are checked by
# their own boundaries; these rows forbid a new extracted crate reaching up.
ALLOWED: dict[str, set[str]] = {
    "rspice-units": set(),
    # The Touchstone reader every consumer shares: results import, the
    # netlist checks and the simulator. It names no other RSpice crate.
    "rspice-touchstone": set(),
    # The embedded faces and their fallback chains, below every crate that
    # letters text. Its optional egui feature builds the screen's families.
    "rspice-fonts": set(),
    "rspice-vocabulary": set(),
    "rspice-results": {"rspice-vocabulary", "rspice-units"},
    "rspice-model-library": {"rspice-vocabulary", "rspice-touchstone"},
    "rspice-simulation-contract": {
        "rspice-vocabulary", "rspice-results", "rspice-model-library",
    },
    "rspice-hardcopy-contract": {"rspice-vocabulary"},
    "rspice-design": {"rspice-vocabulary", "rspice-model-library", "rspice-touchstone"},
    "rspice-project-contract": {"rspice-vocabulary", "rspice-design"},
    "rspice-project": {
        "rspice-project-contract",
        "rspice-vocabulary", "rspice-design", "rspice-model-library",
        "rspice-simulation-contract", "rspice-results", "rspice-hardcopy-contract",
        "rspice-formats", "rspice-publication",
    },
    "rspice-formats": {
        "rspice-vocabulary", "rspice-results", "rspice-model-library", "rspice-touchstone",
    },
    "rspice-simulation": {
        "rspice-project-contract",
        "rspice-vocabulary", "rspice-design", "rspice-model-library",
        "rspice-simulation-contract", "rspice-results",
    },
    "rspice-hardcopy": {
        "rspice-vocabulary", "rspice-hardcopy-contract", "rspice-design", "rspice-project-contract",
        "rspice-results", "rspice-formats", "rspice-fonts",
    },
    "rspice-ui-kit": {"rspice-vocabulary", "rspice-results", "rspice-fonts"},
    "rspice-schematic-editor": {"rspice-vocabulary", "rspice-design", "rspice-ui-kit"},
    "rspice-results-ui": {"rspice-vocabulary", "rspice-results", "rspice-ui-kit"},
    # The persisted model: every lower crate the application's state is made of,
    # and no host or window crate.
    "rspice-app-state": {
        "rspice-vocabulary", "rspice-ui-kit", "rspice-schematic-editor", "rspice-results-ui",
        "rspice-design", "rspice-project", "rspice-results", "rspice-hardcopy-contract",
        "rspice-model-library", "rspice-formats", "rspice-simulation-contract",
        "rspice-simulation", "rspice-touchstone",
    },
    # The platform services: the persisted model and the lower crates they read
    # and write it with, and no feature, window or shell crate.
    "rspice-app-services": {
        "rspice-app-state", "rspice-vocabulary", "rspice-ui-kit", "rspice-design",
        "rspice-project", "rspice-results", "rspice-formats", "rspice-simulation-contract",
    },
    # The run tier: the persisted model, the platform services, and the engine
    # and result crates a run is prepared, dispatched and published with; no
    # feature, window or shell crate.
    "rspice-app-runs": {
        "rspice-app-state", "rspice-app-services", "rspice-vocabulary", "rspice-design",
        "rspice-results", "rspice-results-ui", "rspice-model-library", "rspice-formats",
        "rspice-simulation-contract", "rspice-simulation",
    },
    # The workbench framework: the persisted model, the platform services, the
    # run tier's status, and the painting crates its chrome, docks and tools are
    # drawn with, with the run-set contract for the axis-values editor the
    # design and simulate features share; no feature, window or shell crate.
    "rspice-app-workbench": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-vocabulary",
        "rspice-ui-kit", "rspice-schematic-editor", "rspice-results-ui", "rspice-design",
        "rspice-results", "rspice-simulation-contract",
    },
    # The sheets feature: the persisted model, the platform services, the
    # workbench framework it registers with, and the painting crates the
    # inspector's Sheet section and the sheet dialogs are drawn with.
    "rspice-app-sheets": {
        "rspice-app-state", "rspice-app-services", "rspice-app-workbench", "rspice-ui-kit",
        "rspice-schematic-editor",
    },
    # The settings feature: the persisted model, the platform services, and the
    # workbench framework it registers with, whose context carries the
    # commands it labels and binds.
    "rspice-app-settings": {"rspice-app-state", "rspice-app-services", "rspice-app-workbench"},
    # The results feature: the persisted model, the platform services, the run
    # tier whose runs it shows, the workbench framework it registers with, and
    # the result, format and painting crates its viewers and exports are built on.
    "rspice-app-results": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-results", "rspice-results-ui", "rspice-formats", "rspice-ui-kit",
        "rspice-vocabulary", "rspice-design", "rspice-schematic-editor",
        "rspice-simulation-contract",
    },
    # The hardcopy feature: the persisted model, the platform services, the run
    # tier, the workbench framework it registers with, the hardcopy pipeline and
    # its contracts, the design, results and schematic crates whose documents
    # it resolves and draws, and the simulation crate, which says the memory of
    # the machine a job is rendered on.
    "rspice-app-hardcopy": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-vocabulary", "rspice-schematic-editor", "rspice-results-ui", "rspice-design",
        "rspice-results", "rspice-hardcopy-contract", "rspice-hardcopy",
        "rspice-simulation",
    },
    # The publishing tier: the persisted model, the platform services, the run
    # tier, the workbench framework whose results port gives it the views a
    # reader has, the design, results and hardcopy crates it draws with, and
    # the format of a published page. The windows that publish are a feature's.
    "rspice-app-publish": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-vocabulary", "rspice-project", "rspice-design-model", "rspice-design",
        "rspice-simulation", "rspice-simulation-contract", "rspice-model-library", "rspice-formats",
        "rspice-results", "rspice-results-ui", "rspice-ui-kit",
        "rspice-schematic-editor", "rspice-hardcopy-contract", "rspice-hardcopy",
        "rspice-publication",
    },
    # The cloud feature: the persisted model, the platform services, the run
    # tier whose runs a live session reports, the workbench framework it
    # registers with, the publishing tier that makes a page, the page's
    # format, the design, project and format crates that a live session's
    # documents are made with, and the run-set contract, which says how large
    # a result is.
    "rspice-app-cloud": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-app-publish", "rspice-publication", "rspice-design", "rspice-project",
        "rspice-formats", "rspice-simulation-contract",
    },
    # The models feature: the persisted model, the platform services, the run
    # tier whose controller prepares the netlists it inspects, the workbench
    # framework it registers with, and the model library, simulation, format,
    # schematic and painting crates its workspace, editor and curves are
    # built on, Results' among them, whose legend row names its curves.
    "rspice-app-models": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-model-library", "rspice-simulation", "rspice-simulation-contract",
        "rspice-formats", "rspice-schematic-editor", "rspice-results-ui", "rspice-ui-kit",
        "rspice-vocabulary",
    },
    # The simulate feature: the persisted model, the platform services, the run
    # tier it plans, queues and watches runs through, the workbench framework it
    # registers with, and the design, project, simulation, format, result and
    # painting crates its studios, plan manager and jobs manager are built on.
    "rspice-app-simulate": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-design", "rspice-project", "rspice-simulation", "rspice-simulation-contract",
        "rspice-formats", "rspice-results", "rspice-results-ui", "rspice-schematic-editor",
        "rspice-ui-kit", "rspice-vocabulary",
    },
    # The source feature: the persisted model, the platform services, the run
    # tier whose controller generates the netlists it shows, the workbench
    # framework it registers with, and the design, project, model library,
    # simulation, format, result and painting crates its source editors and
    # netlist documents are built on.
    "rspice-app-code": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-design", "rspice-project", "rspice-model-library", "rspice-simulation",
        "rspice-formats", "rspice-results", "rspice-ui-kit", "rspice-vocabulary",
    },
    # The project feature: the persisted model, the platform services, the run
    # tier whose run sets its configuration pages read, the workbench framework
    # it registers with, and the design, design-management, project, model
    # library, simulation and painting crates its pages, Library browser and
    # dialogs are built on.
    "rspice-app-project": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-design", "rspice-design-model", "rspice-model-library", "rspice-project",
        "rspice-simulation", "rspice-simulation-contract", "rspice-ui-kit",
    },
    # The design feature: the persisted model, the platform services, the run
    # tier whose preflight and runs a probe reads, the workbench framework it
    # registers with, and the design, design-model, schematic-editor, result,
    # model-library, simulation and painting crates its canvas, symbol editor,
    # navigator, inspector, stimulus editor and dialogs are built on. Its
    # test-support seams file masters with the project crate's library
    # fixtures.
    "rspice-app-design": {
        "rspice-app-state", "rspice-app-services", "rspice-app-runs", "rspice-app-workbench",
        "rspice-vocabulary", "rspice-ui-kit", "rspice-schematic-editor", "rspice-results-ui",
        "rspice-design", "rspice-design-model", "rspice-results", "rspice-model-library",
        "rspice-project", "rspice-simulation", "rspice-simulation-contract",
    },
    # The browser worker hosts the engine and the results stores; the worker
    # transport it answers on is the simulation contract's.
    "rspice-worker": {
        "rspice-vocabulary", "rspice-design", "rspice-simulation", "rspice-hardcopy",
        "rspice-simulation-contract",
        # It reads kept runs and compares them with the results reader and engine.
        "rspice-results",
        # Its import worker reads picked result files.
        "rspice-formats",
    },
}
HEADLESS = set(ALLOWED) - {
    "rspice-fonts", "rspice-ui-kit", "rspice-schematic-editor", "rspice-results-ui", "rspice-app-state",
    "rspice-app-services", "rspice-app-runs", "rspice-app-workbench", "rspice-app-publish", "rspice-app-sheets",
    "rspice-app-settings", "rspice-app-results", "rspice-app-hardcopy", "rspice-app-cloud",
    "rspice-app-models", "rspice-app-simulate", "rspice-app-code", "rspice-app-project",
    "rspice-app-design",
}
# The application's feature crates. A feature reaches no other feature, and
# nothing above the workbench framework.
FEATURES = {
    "rspice-app-simulate", "rspice-app-results", "rspice-app-models", "rspice-app-sheets",
    "rspice-app-hardcopy", "rspice-app-settings", "rspice-app-cloud", "rspice-app-code",
    "rspice-app-project", "rspice-app-design",
}
GUI_PACKAGES = {"eframe", "winit", "rfd", "wgpu"}
ENGINE_PACKAGES = {
    "rspice-core", "rspice-core-base", "rspice-core-netlist", "rspice-core-devices",
    "rspice-matrix", "rspice-veriloga",
    "rspice-veriloga-runtime", "rspice-veriloga-models",
}
INCLUDE_DEV = {"rspice-worker", "rspice-ui-kit", "rspice-schematic-editor", "rspice-results-ui"}
# The network stack: the HTTP and WebSocket clients, the typed RSpice Cloud
# client and the stream adapters its pumps drive. Of the application's crates,
# only the cloud feature names it; the rest reach the network through it.
NETWORK_PACKAGES = {"reqwest", "tokio-tungstenite", "rspice-cloud-client", "rspice-cloud-live", "futures-util"}
NETWORK_OWNER = "rspice-app-cloud"
PACKAGE_LINE = re.compile(r"^([A-Za-z0-9_-]+) v\d")


def violations(
    direct: dict[str, set[str]], closures: dict[str, set[str]],
    portable_formats: set[str] | None = None,
    native_bundle_formats: set[str] | None = None,
    normal_direct: dict[str, set[str]] | None = None,
    named: dict[str, set[str]] | None = None,
) -> list[str]:
    """Validate the package graph."""
    issues = []
    # The viewers name the engine's result types through rspice-results; only
    # their tests check what they build against the engine itself.
    for dep in sorted((normal_direct or {}).get("rspice-results-ui", set()) & ENGINE_PACKAGES):
        issues.append(f"rspice-results-ui names engine package {dep} as a normal dependency")
    application_names = set(ALLOWED) | {"rspice-app"}
    for name, deps in sorted(direct.items()):
        unexpected = (deps & application_names) - ALLOWED[name]
        for dep in sorted(unexpected):
            issues.append(f"{name} has forbidden application dependency {dep}")
    for name, closure in sorted(closures.items()):
        if name == "rspice-worker":
            for dep in sorted(closure & ({
                "rspice-app", "rspice-app-state", "rspice-app-services", "rspice-app-runs",
                "rspice-app-workbench",
            } | FEATURES)):
                issues.append(f"rspice-worker reaches application package {dep}")
        if name == "rspice-app-state":
            for dep in sorted(closure & ({"rspice-app", "rspice-worker"} | GUI_PACKAGES)):
                issues.append(f"rspice-app-state reaches application or host package {dep}")
        if name == "rspice-app-services":
            # The native file pickers are a platform service; the window is not.
            for dep in sorted(closure & ({"rspice-app", "rspice-worker"} | (GUI_PACKAGES - {"rfd"}))):
                issues.append(f"rspice-app-services reaches application or host package {dep}")
        if name == "rspice-app-runs":
            # The services' file pickers come with them; the window does not.
            for dep in sorted(closure & ({"rspice-app", "rspice-worker"} | (GUI_PACKAGES - {"rfd"}))):
                issues.append(f"rspice-app-runs reaches application or host package {dep}")
        if name == "rspice-app-workbench":
            # egui paints the chrome; the window it runs in is the shell's.
            for dep in sorted(closure & ({"rspice-app", "rspice-worker"} | (GUI_PACKAGES - {"rfd"}))):
                issues.append(f"rspice-app-workbench reaches application or host package {dep}")
        if name in FEATURES:
            # A feature paints with egui inside the shell's window.
            forbidden = (FEATURES - {name}) | {"rspice-app", "rspice-worker"} | (GUI_PACKAGES - {"rfd"})
            for dep in sorted(closure & forbidden):
                issues.append(f"{name} reaches feature, application or host package {dep}")
        if name in HEADLESS:
            for dep in sorted(dep for dep in closure if dep.startswith("egui") or dep in GUI_PACKAGES):
                issues.append(f"{name} reaches GUI package {dep}")
        if name in {"rspice-simulation", "rspice-project-contract", "rspice-worker"} and "rspice-project" in closure:
            issues.append(f"{name} reaches project aggregate rspice-project")
        if name in {"rspice-vocabulary", "rspice-units"}:
            for dep in sorted(
                dep for dep in closure
                if dep in ENGINE_PACKAGES or dep.startswith("rspice-veriloga-model-")
            ):
                issues.append(f"{name} reaches simulator package {dep}")
        if name in {"rspice-schematic-editor", "rspice-results-ui"}:
            forbidden = {
                "rspice-app", "rspice-app-state", "rspice-app-services", "rspice-app-runs",
                "rspice-app-workbench", "rspice-project", "rspice-project-contract", "rspice-worker",
                "rspice-simulation",
            } | FEATURES | GUI_PACKAGES
            for dep in sorted(closure & forbidden):
                issues.append(f"{name} reaches application service or host package {dep}")
        if name == "rspice-ui-kit":
            forbidden = (
                application_names - {name, "rspice-units"} - ALLOWED[name]
            ) | ENGINE_PACKAGES | GUI_PACKAGES
            for dep in sorted(
                dep for dep in closure
                if dep in forbidden or dep.startswith("rspice-veriloga-model-")
            ):
                issues.append(f"rspice-ui-kit reaches non-presentation package {dep}")
    for label, dependencies in (
        ("without optional features", portable_formats),
        ("with only native-bundle", native_bundle_formats),
    ):
        for dep in sorted(dependencies or set()):
            if dep in ENGINE_PACKAGES or dep.startswith("rspice-veriloga-model-"):
                issues.append(f"rspice-formats {label} reaches simulator package {dep}")
    for name, deps in sorted((named or {}).items()):
        if name == NETWORK_OWNER:
            continue
        for dep in sorted(deps & NETWORK_PACKAGES):
            issues.append(f"{name} names network package {dep}; only {NETWORK_OWNER} may")
    return issues


def run(*args: str) -> str:
    return subprocess.check_output(args, cwd=ROOT, text=True)


def main() -> int:
    metadata = json.loads(run("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"))
    direct = {}
    normal_direct = {}
    closures = {}
    # What every application crate names, of any kind, for the network rule.
    application = set(ALLOWED) | {"rspice-app"}
    named = {
        package["name"]: {dep["name"] for dep in package["dependencies"]}
        for package in metadata["packages"] if package["name"] in application
    }
    for package in metadata["packages"]:
        name = package["name"]
        if name not in ALLOWED:
            continue
        direct[name] = {
            dep["name"] for dep in package["dependencies"]
            if dep["kind"] != "dev" or name in INCLUDE_DEV
        }
        normal_direct[name] = {
            dep["name"] for dep in package["dependencies"] if dep["kind"] is None
        }
        tree = run(
            "cargo", "tree", "--locked", "-p", name, "--all-features",
            "--target", "all", "--edges",
            "normal,build,dev" if name in INCLUDE_DEV else "normal,build",
            "--prefix", "none",
            "--format", "{p}",
        )
        closures[name] = {
            match.group(1)
            for line in tree.splitlines()
            if (match := PACKAGE_LINE.match(line))
        }
    portable_formats = {}
    if "rspice-formats" in direct:
        for feature in ("", "native-bundle"):
            selection = ("--features", feature) if feature else ()
            tree = run(
                "cargo", "tree", "--locked", "-p", "rspice-formats", "--no-default-features",
                "--target", "all", "--edges", "normal,build", "--prefix", "none",
                "--format", "{p}", *selection,
            )
            portable_formats[feature] = {
                match.group(1) for line in tree.splitlines()
                if (match := PACKAGE_LINE.match(line))
            }
    issues = violations(
        direct, closures, portable_formats.get(""), portable_formats.get("native-bundle"),
        normal_direct, named,
    )
    if issues:
        print("\n".join(issues))
        return 1
    print(f"Application crate dependency policy: {len(direct)} extracted crate(s) checked")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
