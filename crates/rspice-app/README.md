# rspice-app

The desktop and browser versions of RSpice share the same egui workbench.
To try a circuit in either version, choose **Help → Examples…**, select
**Voltage Divider**, then choose **Open** and **Run**. The two 10 kΩ
resistors give 2.5 V at `out` when the supply reaches 5 V.

## Building and testing

From the repository root, [rustup](https://rustup.rs/) selects the
[pinned Rust toolchain](../../rust-toolchain.toml).

```bash
cargo run --locked --release -p rspice-app
cargo test --locked -p rspice-app
```

On Linux, if the desktop app reports a missing `libxkbcommon-x11` library,
install `libxkbcommon-x11-0` on Debian or Ubuntu, or `libxkbcommon-x11`
on RHEL, Rocky Linux or AlmaLinux.

### Browser build

The [browser IDE](https://rspice.app/ide/) requires WebGPU. To run your own
build, install `wasm-bindgen-cli` at the version of `wasm-bindgen` in
[Cargo.lock](../../Cargo.lock). Build the UI and the two
[workers](../rspice-worker/README.md) separately so Cargo keeps the worker
features out of the UI. The import worker loads on demand.

```bash
cargo build --locked --profile web-release --target wasm32-unknown-unknown \
  -p rspice-app --bin rspice-app --features generated-veriloga-catalog
cargo build --locked --profile web-release --target wasm32-unknown-unknown \
  -p rspice-worker --bin rspice-worker --features generated-veriloga-catalog
cargo build --locked --profile web-release --target wasm32-unknown-unknown \
  -p rspice-worker --bin rspice-import-worker

wasm=target/wasm32-unknown-unknown/web-release
pkg=crates/rspice-app/web/pkg
wasm-bindgen --target web --out-dir "$pkg" --out-name rspice-ui "$wasm/rspice-app.wasm"
wasm-bindgen --target web --out-dir "$pkg" --out-name rspice-ui-worker "$wasm/rspice-worker.wasm"
wasm-bindgen --target web --out-dir "$pkg" --out-name rspice-ui-import-worker "$wasm/rspice-import-worker.wasm"
python3 -m http.server 8000 --bind 127.0.0.1 --directory crates/rspice-app/web
```

Open `http://127.0.0.1:8000/`. Serve the `web` directory at
the server root because the page loads scripts relative to the origin.

### Browser tests

Use the same shell variables as above after stopping the local server.
To reproduce the production optimizations, put Binaryen 130's `wasm-opt`
on `PATH`. Only the simulation worker uses `--similar`. The JIT test
launches Chrome or Chromium.

```bash
python3 tools/ci/share_wasm_functions.py "$pkg/rspice-ui_bg.wasm"
python3 tools/ci/share_wasm_functions.py --similar "$pkg/rspice-ui-worker_bg.wasm"
python3 tools/ci/check_wasm_jit_browser.py
```

For the workbench tests, replace the UI bindings with an instrumented build.
Use Chrome with WebGPU and a matching ChromeDriver. Point `--browser` and
`--driver` at them if needed. Each test needs a fresh
output directory. Rebuild the normal UI before packaging.

```bash
cargo build --locked --profile web-release --target wasm32-unknown-unknown \
  -p rspice-app --bin rspice-app --features browser-qualification,generated-veriloga-catalog
wasm-bindgen --target web --out-dir "$pkg" --out-name rspice-ui "$wasm/rspice-app.wasm"
python3 tools/ci/check_browser_workbench.py --output target/workbench-qualification
python3 tools/ci/check_browser_accessibility.py --output target/accessibility-qualification
python3 tools/ci/check_browser_engine_recovery.py --web-root crates/rspice-app/web --output target/engine-recovery-qualification
```

[CI](../../.github/workflows/ci.yml) uses `--software-webgpu` for these tests
and covers compressed size checks and release staging.

## Feature flags

Both flags are off by default. Add `--features generated-veriloga-catalog`
to include the generated Verilog-A devices. `browser-qualification` exposes
rendered controls to the browser test harness.

Cloud saves, publishing and live sessions require an account and a build
configured with the [service addresses](../../tools/release/cloud-addresses.env).
Local simulation works without an account.

## Accessibility

Desktop builds use AccessKit. The browser [mirrors](../rspice-app-workbench/src/workbench/browser/accessible_mirror.rs)
the focused control, editor line, dialog fields and announcements into the
page for screen readers. **Speak control changes (browser)** enables
additional spoken feedback. Use **F6** and **Shift+F6** to move between panes.

## Entry points

[src/main.rs](src/main.rs) starts `RSpiceApp` in a native window or on
the `rspice_canvas` element in [web/index.html](web/index.html).

The [application shell](src/workbench.rs) registers features, dispatches
commands and runs the frame loop. [Workspace](../rspice-app-state/src/workbench/workspace.rs)
defines the workspace order and labels.

## Boundaries

Shared menus, docks and routing live in [rspice-app-workbench](../rspice-app-workbench).
Individual features own their controls, including [Design](../rspice-app-design)
and [Results](../rspice-app-results). [Application tests](tests/app_conventions.rs)
check module structure. The [dependency check](../../tools/ci/check_app_crate_dependencies.py)
enforces crate boundaries.

Licensed under the [RSpice License](../../LICENSE).
