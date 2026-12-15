# RSpice desktop guide · 0.1.0 development

These checks cover the local Windows x64 workbench. The tables describe specific tested workflows. Availability varies with the installed model catalog, solver and retained data. The browser IDE is experimental. Browser file selection, native file watching, platform accessibility and packaging need separate qualification.

## Start with a working circuit

Open **Help → Examples**, choose a circuit, then press **Run**. Each opens as a new project. Save it to keep a working copy. Use the small arrows on the existing Sheet, Title block, Document and Schematic headings to fold individual groups in the inspector. All start expanded.

| Example | What to check | Regression |
| --- | --- | --- |
| RC Lowpass Filter | Run the 1 kΩ / 159 nF filter. In Netlist the generated text describes the circuit. The retained solver input includes the transient plan with a 2 µs step and 3 ms stop. | [Run flow and executed input](crates/rspice-app/src/workbench/app/run_flow_tests.rs) |

The [separate reference deck](tests/gui-reference/divider-rc.cir) has a 10 µs delayed step and two equal divider resistors. At 110 µs the divider must read 0.5 within 1e−7. The RC voltage must be within 2 µV of 0.632118721155 V. The latter value is from LTspice with waveform compression off. QSPICE reported 0.632119 V. Both reported 0.5 for the divider. These two measurements alone do not establish general simulator accuracy.

## Files and models

| Workflow | Supported behavior and limits | Reproduction |
| --- | --- | --- |
| External SPICE decks | **Check** reads open edits, including nested includes, without saving. **Run** saves changed external input files used by the deck. The netlist log lists the destinations. Resolve disk conflicts before retrying. | [Disk changes, cancellation and include graph](crates/rspice-app/src/feature_tests/code/deck_integrity.rs) |
| Save As | For an external deck with includes, enter a folder or use **Browse**. Type a new name to keep the selected file’s extension. **Copy included files** copies your edits. In the same folder, copies go under `<new name>_files`. Clear the checkbox to keep links to the originals, which **Run** may update. Review existing destinations before replacing them. Simple decks use the system file picker. | [Destination, replacement and rollback](crates/rspice-app/src/feature_tests/code/deck_integrity.rs) |
| Save All and exit | Save All includes edited external tabs. If a write fails, review the reported paths. Multi-file writes cannot guarantee recovery across a power loss. | [Unsaved files and recovery](crates/rspice-app/src/feature_tests/code/deck_integrity.rs) |
| HDL import | The importer recognizes `.va`, `.vams`, `.v` and `.sv`. Choose All Files in the native picker for SystemVerilog. Bring referenced headers such as `.svh` with the root. The import stores the resolved source files in the project. A missing include needs to be supplied. | [Import, symbols and reopen](crates/rspice-app/src/feature_tests/code/veriloga_import.rs) |
| SystemVerilog | Import [doubler.sv](tests/gui-reference/doubler.sv) with [types.svh](tests/gui-reference/types.svh). Place the compiled cell, drive `x` with 0.25 V and connect a 1 kΩ load from `y` to ground. A transient run should give 0.5 V at `y`. This checks a real-number modeling subset using `nettype real`. Check compile diagnostics before placement. | [Import and placement](crates/rspice-app/src/feature_tests/code/veriloga_import.rs) and [HDL equivalent](crates/rspice-app-runs/src/simulation/veriloga_tests/hdl_view_tests.rs) |
| Model libraries | Select the library section used by the test. Editing a linked card changes that file. A project copy stays in the project. Ambiguous or changed definitions require review. Validate each PDK and corner separately. | [Same-name tt and ff cards](crates/rspice-app/src/feature_tests/models/studio/saving_in_place.rs) and [GF180 fixture](crates/rspice-app/src/feature_tests/models/gf180_kit.rs) |

## Runs and results

| Workflow | How to interpret it | Regression |
| --- | --- | --- |
| Analyses | Use **Simulate → Add analysis** for the available kinds and dependencies. Operating point, transient, AC, sweeps and Monte Carlo have separate setup and output requirements. Kinds marked **Preview** have not been validated for sign-off. Resolve the reported setup or backend issue before running. | [Analysis picker](crates/rspice-app-simulate/src/workbench/surfaces/simulate/catalog.rs) and [dependency tests](crates/rspice-app-simulate/src/workbench/surfaces/simulate/tests.rs) |
| Monte Carlo | [Set part tolerances](#monte-carlo) and evaluate specifications. | [Retained draws](crates/rspice-app/src/feature_tests/simulate/engine_saves.rs) and [yield checks](crates/rspice-app/src/feature_tests/simulate/verify_yield.rs) |
| Measurements | A voltage ratio is dimensionless. A voltage difference is in volts. Keep a compatible unit on limits. Signed digital words use their declared signedness and retain event times in analog conversion. Floating point precision still limits wide integer values. | [Calculation tests](crates/rspice-results/src/calculator/functions/conversion/tests.rs) and [projection and reload](crates/rspice-app/src/feature_tests/simulate/engine_saves.rs) |
| Export | The registry includes result and dataset bundles, CSV, TSV, Touchstone v2, HDF5, NPY, NPZ, MATLAB v5, VCD, binary and ASCII SPICE RAW, and SPICE PWL. The encoder must support the selected data. Check the output type, units and retained precision before interchange. | [Encoder registry and data checks](crates/rspice-app-results/src/workbench/menu_bar/waveform_export/tests.rs) |

The digital-to-analog calculator reads digital events from the active run. Referencing a digital bus from another run in that calculation is unsupported.

## Monte Carlo

1. Open **Simulate → Setup → Monte Carlo**. Expand **Part tolerances**. The dropdown on the right searches by path or value. Choose **All parts** to see unassigned resistors, capacitors and inductors.
2. Click a tolerance to edit the percentage and select a Gaussian or uniform distribution. For a 1 kΩ resistor at ±5%, a uniform draw spans 950–1050 Ω. With Gaussian selected, 50 Ω represents three standard deviations. Zero clears the assignment.
3. Ctrl-click or Shift-click the instance names to select multiple rows. Press Enter to edit the selected rows. A schematic change applies to all placements of the edited component definition. The dialog shows the scope. Undo reverses the whole edit. Large designs show up to 1,000 placements per page. Search covers the design. Sorting and Select All apply to the current page.
4. Choose **Mismatch** or **Both** for independent component draws at each placement. **Process** holds part tolerances nominal. The optional nominal run has no random draws.
5. For a run with evaluated specifications, open **Verify → Monte Carlo**. **Yield** summarizes pass rates. **Trials** lists individual measurements and verdicts. **Contributors** estimates the effect of recorded parameter variations on a specification.

## Repeat the checks

Run from the repository root. The first command uses the generated model catalog, which takes longer to build. The last command runs the optional large-data timings on one test thread. Their frame times exclude the GPU and the display.

```sh
cargo test --locked --release -p rspice-app --lib --features generated-veriloga-catalog -- --test-threads=8
cargo test --locked -p rspice-app-runs --lib a_systemverilog_real_nettype_doubler
cargo test --locked -p rspice-results --lib signed_bus_steps
cargo test --locked --release -p rspice-app --lib --features generated-veriloga-catalog large_data:: -- --ignored --test-threads=1 --nocapture
```
