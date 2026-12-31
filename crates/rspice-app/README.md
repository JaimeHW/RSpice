# rspice-app

The desktop and browser application host for RSpice, built on egui/eframe with
a wgpu renderer. It binds the domain crates (design, project, simulation,
results, model library, hardcopy) to host services, document lifecycles,
commands and the workbench shell, and owns no circuit, dataset or engine
semantics of its own. One state tree and one command registry serve desktop,
browser and tablet, and the same crate builds both the native binary and the
wasm32 application image. Internal layering and the application crates'
conventions are checked by `tests/app_conventions.rs`, package dependency
boundaries by `tools/ci/check_app_crate_dependencies.py`.

## What's in here

| Module | Contents |
| :--- | :--- |
| `workbench/` | The sole owner of application chrome (menu bar, contextual toolbar, activity rail, document strip, responsive docks and drawers, console, status bar, phone navigation and the central engineering surface), plus the commands, routing, documents, workflows and host lifecycle behind them |
| `state/` | The application-held domain owners and editor sessions: project workspace, library browser, model library, schematic and stimulus sessions |
| `simulation/` | Analysis setup, source preparation and dispatch coordination |
| `schematic/` | The application binding for the schematic and symbol editors |
| `analysis/` | Calculator adaptation over retained application results |
| `results/` | Result-document exports and application integration fixtures |
| `properties/` | Project-bound property editing workflows |
| `product/` | `CommandId`, plus the product identities `rspice-vocabulary` defines |
| `quantity/` | Platform number-locale discovery, plus the quantity presentation and input policy `rspice-vocabulary` defines; values crossing this boundary are always in documented SI base units |
| `diagnostics/` | What the application reports about itself: the console message model and the structured, filterable application log |
| `services/` | Service and platform adapters: cloud account, live-session protocol |
| `io/` | File workflows and platform I/O adapters: project load/save, file exchange, netlist and waveform export, project execution |
| `ui/` | The `rspice-ui-kit` exports application presentation uses |
| `time_compat/` | `Instant` and `SystemTime` shims, because `std::time` traps at runtime on `wasm32-unknown-unknown` |

Desktop, browser and tablet share the workbench state and command registry.
Layout composition adapts to available width and pointer capability; a document
engine never creates a second application shell. The canonical workspaces,
pinned by `Workspace::ALL` in `workbench/state.rs`, are **Project** (identity,
documents, run history, configuration, storage state), **Design** (the
schematic editor: palette placement, orthogonal routing with grid and magnetic
snap, net labels, junctions, net highlighting), **Simulate** (analysis setup
forms), **Stimulus Library** (the stimulus definitions a project owns),
**Results** (immutable run and dataset selection with precision viewers),
**Verify** (checks, specifications, measurements, yield and safe-operating-area
evidence), **Models** (the project's model files and the RSpice library: their parts,
found, placed and edited) and **Netlist** (a syntax-highlighted SPICE source
editor with completion and a parameter tuner).

## Boundaries

- Result viewers and their display sessions live in `rspice-results-ui`, exact
  datasets, calculations and result documents in `rspice-results`;
  `workbench/documents/result_document/` only binds those viewers to project
  selection, simulation, export and navigation.
- Design documents, connectivity, edit transactions and the embedded
  component-symbol SVGs belong to `rspice-design`.
- Source preparation, engine adapters, scheduling and result conversion belong
  to `rspice-simulation`; controllers dispatch sealed requests into it and
  share its identity-bound cancellation on both targets.
- Browser execution runs in the independent `rspice-worker` package, which owns
  the module worker and the Verilog-A secondary-module emitter; the application
  image deliberately does not link them.
- Design tokens, shared egui controls and the plot engine belong to
  `rspice-ui-kit`; schematic and symbol painting, editor interaction and SVG
  export belong to `rspice-schematic-editor`.
- Portable value types (product identities, the instance-path grammar,
  diagnostics records, property values and quantity policy) belong to
  `rspice-vocabulary`; this crate re-exports the ones its callers use.
- Qualified desktop architectures take `rspice-core` with its default parallel
  solver paths plus the native Verilog-A JIT; every other target takes the
  portable Verilog-A, and `wasm32` drops rayon as well.

## Entry points

- `RSpiceApp`: the application root, constructed by both the desktop and the
  browser entry point. `main.rs` attaches the browser build to a
  `#rspice_canvas` element and requires a WebGPU-capable browser.

## Feature flags

| Flag | Effect |
| :--- | :--- |
| `generated-veriloga-catalog` | Forwards to `rspice-design` and `rspice-simulation` so the build ships the generated Verilog-A device catalog. Every release image sets it |
| `browser-qualification` | Exposes the running browser UI's rendered control tree to the functional WebDriver harness. Application and release builds leave it off |

`default = []`, and the crate declares no other flags. Nothing platform-
specific is feature-selected: target behaviour is chosen by target-specific
dependencies and `cfg(not(target_arch = "wasm32"))` code paths.

## Accessibility

Painter-backed controls publish egui widget metadata and visible keyboard focus
indicators. Native builds enable eframe's AccessKit bridge, so the semantic
tree reaches supported platform assistive-technology APIs. The eframe 0.36
browser backend does not expose that AccessKit tree through the DOM; browser
builds therefore offer an opt-in **Speak control changes** preference backed by
eframe's Web Speech event feedback. That spoken-event fallback is not a
substitute for a browser accessibility tree, so real screen-reader and device
qualification remains a release gate.

## Building and testing

```bash
# Desktop application (binary name: rspice-app)
cargo run -p rspice-app --release --features generated-veriloga-catalog

# Inline #[cfg(test)] modules plus tests/: app_conventions, hierarchy_guards,
# simulation_configuration_contract. Self-contained.
cargo test -p rspice-app
```

If the desktop app reports a missing `libxkbcommon-x11` library on Linux,
install `libxkbcommon-x11-0` on Debian or Ubuntu, or `libxkbcommon-x11`
on RHEL, Rocky Linux or AlmaLinux.

The browser images are built separately so Cargo feature unification cannot
pull worker execution paths into the application image:

```bash
cargo build --locked --profile web-release -p rspice-app --bin rspice-app --features generated-veriloga-catalog --target wasm32-unknown-unknown
cargo build --locked --profile web-release -p rspice-worker --bin rspice-worker --features generated-veriloga-catalog --target wasm32-unknown-unknown
wasm-bindgen --target web --out-name rspice-ui --out-dir crates/rspice-app/web/pkg target/wasm32-unknown-unknown/web-release/rspice-app.wasm
wasm-bindgen --target web --out-name rspice-ui-worker --out-dir crates/rspice-app/web/pkg target/wasm32-unknown-unknown/web-release/rspice-worker.wasm
python3 tools/ci/check_wasm_jit_browser.py
```

For production delivery, take the repeated functions out of both images before
running the JIT check. This needs Binaryen 130's `wasm-opt` on `PATH`. The page
shares equal functions and places functions with similar instruction sequences
together so gzip can reuse their bytes. Only
[the worker](../rspice-worker/README.md#building-and-testing) merges similar
functions, since the extra indirect calls would slow down drawing.

```bash
python3 tools/ci/share_wasm_functions.py crates/rspice-app/web/pkg/rspice-ui_bg.wasm
python3 tools/ci/share_wasm_functions.py --similar crates/rspice-app/web/pkg/rspice-ui-worker_bg.wasm
```

Functional browser qualification swaps the application bindings for an image
built with `browser-qualification` and drives it through WebDriver. It needs a
WebGPU-capable Chrome and a matching ChromeDriver (`--browser`, `--driver` and
`--software-webgpu` select them) and an empty output directory, where it leaves
screenshots, rendered control trees, browser errors and asset hashes.

```bash
cargo build --locked --profile web-release -p rspice-app --bin rspice-app --features browser-qualification,generated-veriloga-catalog --target wasm32-unknown-unknown
wasm-bindgen --target web --out-name rspice-ui --out-dir crates/rspice-app/web/pkg target/wasm32-unknown-unknown/web-release/rspice-app.wasm
python3 tools/ci/check_browser_workbench.py --output target/workbench-qualification
python3 tools/ci/check_browser_engine_recovery.py --web-root crates/rspice-app/web --output target/engine-recovery-qualification
```

There are no runtime asset files to install: fonts and the window icon are
compiled in, configuration is persisted under the platform config directory,
and `build.rs` exports the 9-character git hash the About dialog shows
(`"unknown"` outside a checkout) and embeds the Windows executable icon.

The `/ide/` route is an experimental browser IDE requiring a WebGPU-capable
browser, which runs simulations through the module worker guarded by
`tools/ci/test_ide_worker.py`. It is assembled and published by the separate
RSpice-Site repository, whose packaged tree
`tools/ci/check_browser_release.py` qualifies.

Licensed under the [RSpice License](../../LICENSE).
