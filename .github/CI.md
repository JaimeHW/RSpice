# CI coverage and qualification

## Per change

Pull requests and pushes to main run CI and Security. The final **RSpice CI
result** and **RSpice Security result** check every direct job and the labels
returned by every matrix row. Only pull requests run dependency review.
A new revision cancels a superseded PR run. A running main build finishes and
the latest pending push replaces intermediate revisions. Tags and explicit
dispatches have independent groups. The path classifier reports the proposed
scope in the job summary. All changes still get the full test matrix, including
edits to packaged Markdown. Release rehearsals have separate input filters.

CODEOWNERS requests reviews. The repository allows direct pushes by the
maintainer and their tools. Checks report failures after a direct push.
No required status checks or mandatory review counts are configured on main.
Before changing this policy, save the current rules, prove both aggregate
results on test PRs and check that owner access is preserved. If a required
check breaks, restore the saved settings and repair the check before enabling
the rule again.

The Rust setup reads `rust-toolchain.toml` and the wasm-bindgen version from
`Cargo.lock`. Only trusted main jobs populate dependency caches. Workflow
syntax runs independently for workflow and local action changes. Run the
same linter from the checkout root with ShellCheck on PATH.

```sh
go run github.com/rhysd/actionlint/cmd/actionlint@v1.7.12
python3 tools/ci/test_ci_configuration.py  # requires PyYAML
```

| Lane | Responsibility |
| --- | --- |
| Quality | Formatting, independent workspace Clippy and format-feature tests, tooling, browser worker and packaging tests, model provenance and licensing |
| Core, Linux | Explicit library and integration tests for the four engine crates, routine digital and mixed-signal conformance and execution corpora |
| Verilog-A & mixed signal, Linux | Every `veriloga`-gated core integration suite through the bytecode interpreter, the desktop lane runs the same suites through the x64 JIT, and a sibling lane runs the behavioural suites through compiled expression kernels |
| UI, Linux | Default UI library and integration tests, generated-catalog UI contracts |
| Remaining workspace, Linux | Every other member's default tests, including output, design, cloud, engine adapter, publishers and viewers, new members are selected automatically |
| Generated models | Portable feature shards, full catalog validation, XSPICE registry, resource and numerical checks, representative performance qualification |
| Desktop | Windows/macOS UI and CLI tests, OS-specific output tests, native JIT execution on six OS/architecture combinations, macOS hardened-runtime checks |
| Browser | wasm32 compilation, production UI/worker size reports, Firefox Rust binding/cloud/clock tests, Chromium solver/JIT execution and workbench review/recovery |
| Mobile | ARM64 Android and iOS portable solver/catalog compilation |
| Feature shards | Clippy and host tests for configurations hidden by workspace feature unification, including emitted WebAssembly execution in wasmi |
| Security | Committed dependency graph, advisory/license/source policies, PR dependency review and SBOMs |

The remaining-workspace selector excludes crates with dedicated lanes. Generated
model packages and catalog utilities are qualified through the simulator and
catalog gates instead of empty generated-crate test binaries. The WASM surface
has its own host tests and lint lane.
Generated bundle freshness runs through `generated_output_audit` in the
workspace tests, a second generator build solely to repeat that audit is omitted.
Broad test commands finish the remaining test binaries after a failure so one
broken suite does not hide independent findings.
Conformance's default features already include the Verilog-A oracle and admitted
generated models, its library tests run once, without a duplicate base-feature pass.
Run `cargo core-lib-test --locked` for engine library units. The core
manifest disables automatic library tests. The default and no-default core
rows explicitly request `--lib --tests`. Disabled doctests count as no
coverage. The Verilog-A targets include the optional BSIM4 comparisons.
Set `RSPICE_BSIM4_VA` to a separately supplied model to exercise them.
An absent model leaves those comparisons unverified.

Each production browser image (UI, simulation worker and import worker) must
fit **25 MiB** as `tools/ci/pack_wasm.py` compresses it.
`tools/ci/share_wasm_functions.py` first takes the repeated functions out of
the UI and simulation worker images. Chromium checks the
staged production build, worker readiness and immutable paths before the
instrumented workbench exercises drawing-sheet edits, accessibility,
cancellation and recovery.
Firefox runs Rust browser bindings and worker suites, including parser and
solver smoke cases. Node covers structured-clone transport.

The project infrastructure budget is **$0**. Use standard GitHub-hosted runners
while the repository is public. Do not introduce paid runners, paid storage, or
usage-based services with billable overages as CI or deployment dependencies.
A service's free allowance alone does not guarantee a zero bill.

## Scheduled and manual work

Nightly and engine qualification each build the release corpus executables once.
Engine jobs build and run in the same pinned Rust container. ISCAS85, paranoia, the panic
sweep, ngspice replay and external process kits have independent timeouts and
logs. Live ngspice verification uses a pinned source and executable. The
vendored GF180 kit also runs in routine CI. Four host builds cover interpreter
and JIT on x64 and ARM64. The x64 interpreter also drives both worker shards.
The browser worker is built separately. Firefox adds the full netlist,
analyses, XSPICE, transient, engine, periodic and devices suites. Firefox and
WebKit also exercise keyboard controls and worker startup. Where WebGPU is
unavailable, the report identifies the rendering gap.

Nightly adds release-mode tests, ngspice/Xyce/GF180 corpora, full execution depth,
panic checks, generated-model freshness, golden fingerprints, complex-step
Jacobians, native device qualification, performance and shipping desktop builds.
It installs Icarus Verilog and Verilator and requires both for independent
digital conformance, a missing reference simulator fails the qualification.
A failed test process fails the job even if it printed a successful subtotal.
Generated-model timings, source/file counts and per-instance state sizes are
reported without universal caps. Comparing different compact-model equations to
one hand-written BSIM4 model is useful context, but does not define a common
performance requirement. The benchmark still rejects failed initialization,
non-finite stamps and models that produce no contribution. Zero pooled scratch
workspace remains an architectural check against restoring persistent per-thread
work buffers. Manifest authentication and the complete model census also remain
mandatory.
Native JIT speedup checks compare the same model and operation against bytecode
on the same runner, with output agreement checked before timing. These relative
checks remain, absolute setup/latency, sample dispersion and code-image sizes
are reported without host-independent caps. Explicit budget options are available
for controlled-hardware qualification. The published viewer runtime likewise
reports its compressed size without an arbitrary download cap.
KLU's hosted-runner gate compares refactor and solve medians with full
factorization on the same runner (at most 50% and 25%, respectively), while
retaining zero-fallback, backward-error and fill checks. The benchmark's absolute
nanosecond options remain available for qualification on controlled hardware.
Absolute latency is still reported in the CI artifact.
Numerical tolerances, complete-corpus counts, platform upload limits and bounded
job/deck timeouts have correctness, coverage or resource-safety purposes and are
not removed by the reporting policy.

Coverage runs weekly and on request. Each core, UI and remaining-library
artifact must contain LCOV records for its source group. Test or report
failures retain available logs and mark the artifact incomplete. The
conformance harness and generated model packages have separate qualification.

The manual drawing-sheet workflow collects checksummed evidence across seven
targets. Its WASM row compiles for the browser and runs host checks. The
Chromium drawing test in CI is the browser interaction evidence.

## Delivery

Use **Release rehearsal** for a read-only qualification. A manual dispatch
runs correctness, Nightly and package checks together. Use `only_packages`
when CI and Nightly already cover the candidate SHA. Affected pull requests
exercise the corresponding packages. Production builds enable the generated
catalog on the CLI and application independently. Each archive is extracted
on its host for the MEXTRAM505 and 1.5 V divider checks, the same
[85 CLI cases](../tools/release/cli_release/__init__.py) and application
launch. Linux x64 also checks the optimized CLI against the follow-up
inventory. Nightly runs the locked CLI package tests and full source
runner separately for lean and generated-catalog debug builds.

For the final read-only rehearsal leave `only_packages` unchecked.
The `cli-rehearsal-<SHA>` artifact includes both source reports, the six
archive reports, the CLI manual with migration notes and `rehearsal.json`.
The [verifier](../tools/release/check_cli_evidence.py) checks the workflow
and commit identities, command exit sequences, linked catalog, report
schemas and hashes of each executable read directly from the candidate
archive. When changing a case, update its independent expected exits and
review any change to the frozen archive list. Package-only runs retain
the per-host reports and `cli-archive-index` separately.

The native release workflow requires the same candidate to pass CI, Nightly,
package qualification and provenance checks. Its verified manifest contains
six archives, two SBOMs and a SHA-256 sidecar per asset. Repairs compare all
existing assets first. Signing, registry login and publication remain in the
dedicated delivery workflows. Do not dispatch publishers to test CI.

Safari, assistive technology, physical tablets, installer signing and
notarization, and sustained performance on controlled hardware still need
separate qualification.
