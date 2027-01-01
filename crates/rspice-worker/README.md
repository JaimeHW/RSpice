# rspice-worker

The browser runs simulations and reads result files off the UI thread.
This package builds two WebAssembly binaries. Run the
[full browser build](../rspice-app/README.md#browser-build) to generate
the JavaScript bindings for both.

## Worker binaries

| Binary | Work | Loaded by |
| --- | --- | --- |
| [`rspice-worker`](src/main.rs) | Simulation, Verilog-A compilation and checks, model import, curves and fitting, hardcopy and results storage | [simulation-worker.js](../rspice-app/web/simulation-worker.js) |
| [`rspice-import-worker`](src/import_main.rs) | Reads a selected result file on demand | [import-worker.js](../rspice-app/web/import-worker.js) |

## Entry points

`runRspiceUiWorkerRequest` runs a simulation. For Verilog-A JIT runs,
the script prepares the request, installs the compiled modules, then runs
or cancels the request using its dispatch token. Keep the raw
`rspice_ui_wasm_jit_*_v1` exports in sync with the script. Generated modules
call them directly from WebAssembly to avoid a JavaScript call per operation.

`importRspiceResultFile` [streams supported binary SPICE rawfiles](src/import.rs)
to the results store through the page. If the reader requests a whole-file
import instead, the caller handles that path.

## Boundaries

The [app](../rspice-app) starts the workers. The worker [library](src/lib.rs)
converts browser requests into calls to [rspice-simulation](../rspice-simulation),
[rspice-hardcopy](../rspice-hardcopy) and the [results store](../rspice-results-store).

## Feature flags

`generated-veriloga-catalog` includes generated device models in the
simulation worker. The browser build leaves it off for the import worker.

## Building and testing

Use the `wasm32-unknown-unknown` target. Both native binaries have empty
entry points. From the repository root, check both binaries, then run the
structured-clone transport and JIT tests with Node and `wasm-bindgen-test-runner`.

```bash
cargo check --locked -p rspice-worker --bins --target wasm32-unknown-unknown
python3 tools/ci/wasm_tests.py browser_worker_transport
WASM_BINDGEN_TEST_TIMEOUT=3000 python3 tools/ci/wasm_tests.py shipped_source_jit
```

The [storage test](tests/browser_results_store.rs) needs a dedicated browser
worker with access to origin-private storage. CI uses Firefox and geckodriver.

```bash
GECKODRIVER=geckodriver WASM_BINDGEN_USE_DEDICATED_WORKER=1 python3 tools/ci/wasm_tests.py browser_results_store
```

After the [browser optimization steps](../rspice-app/README.md#browser-tests),
check the hosting limit of 25 MiB compressed per worker. The optimized
simulation worker needs WebAssembly typed function references and tail calls.

```bash
for name in rspice-ui-worker rspice-ui-import-worker
do
  python3 tools/ci/check_wasm_artifact_size.py "crates/rspice-app/web/pkg/${name}_bg.wasm" --label "$name" --max-gzip 26214400
done
```

Licensed under the [RSpice License](../../LICENSE).
