# rspice-engine-adapter

The RSpice Cloud worker launches this executable once per simulation.
It reads a JSON request from stdin, runs [rspice-core](../rspice-core)
in process and writes one JSON response to stdout. Diagnostics go to stderr.

To inspect the build, protocol and schemas without submitting a request,
run this from the workspace root.

```bash
cargo run -p rspice-engine-adapter -- component-info
```

## Wire contract

| Element | Value |
| --- | --- |
| Protocol version | `4` (`RSPICE_ENGINE_PROTOCOL_VERSION=4`) |
| Request document schema | `rspice-circuit-v1` |
| Request digest version | `1` |
| Revision content digest version | `2` |
| Result manifest format | `rspice-result-v3` |
| Typed result document | `rspice-analysis-result` v29 (`rspice-core`) |
| Run-axis orchestration record | `rspice-axis-execution` v1 |

The adapter's [`wire` module](src/wire.rs) implements the worker's
`rspice-cloud-engine-contract` independently. Use it to build and validate requests.
`revision_content_digest` and `simulation_request_digest` compute the two
digests. `parse_engine_request` checks the envelope before circuit parsing.
The request limit is 2 MiB. The response limit is 256 KiB, including a
manifest of up to 128 KiB.

## Launch contract

Launch the executable without arguments in the job directory. Prepare
`results/`, materialize the declared input artifacts and start with a
cleared environment.

| Environment variable | Value |
| --- | --- |
| `RSPICE_ENGINE_PROTOCOL_VERSION` | `4` |
| `RSPICE_ENGINE_INPUT` | `stdin-json` |
| `RSPICE_ENGINE_OUTPUT` | `stdout-json` |
| `RSPICE_ENGINE_SOLVER_PATH` | Leave unset. The adapter runs its own solver. |
| `RSPICE_ENGINE_MODEL_LIBRARY_PATH` | Optional file available to the deck as `.include "rspice-model-library"` |
| `RSPICE_ENGINE_SOLVE_BUDGET_SECONDS` | Optional positive number of seconds, default 240 |

Close stdin after writing the request. **Exit 0 means the response was
written.** Check its `status` for the simulation outcome. Circuit rejection,
cooperative cancellation (`engine.cancelled`) and an exhausted solve budget
(`engine.time_limit`) all produce a `failed` response.

| Exit | What to check |
| --- | --- |
| `10` | Launch arguments, environment or executor initialization |
| `11` | Reading the request from stdin |
| `12` | Request envelope, protocol version or digests |
| `13` | Input artifact verification, model bundle or result publication |
| `14` | Serializing or writing the response |

## Analysis kinds

Supply the SPICE text in `revision.document.netlist_utf8`. Nonempty
`components` arrays and empty netlist strings are rejected. Omitting
`netlist_utf8` selects the empty circuit, which supports only an operating
point. Includes resolve by exact artifact name or through the configured
model bundle. The whole deck uses the ngspice input profile. A conflicting
`RSPICE_DIALECT` in any source produces `netlist.unsupported_dialect`.

Set `analysis.kind` to a [supported wire name](src/family.rs). The adapter
runs matching cards at each `.STEP` or `.TEMP` coordinate. For example,
select `transient` for mixed-signal simulation, `.FOUR` or `.FFT`, and
`s_parameters` for `.SP DONOISE`. Quasi-periodic analyses, swept `.TF`
and small-signal analyses at transient states (`ACTIMES=` or `CHECKPOINT=`)
cause the adapter to reject the deck before solving.

## Result files

Use the response manifest to locate each result in `results/`.

| Result | Example filename |
| --- | --- |
| Transient | `tran-001.result.json` |
| Fourier spectrum | `tran-001.four-001.result.json` |
| FFT | `tran-001.fft-001.result.json` |
| Port noise | `sp-001.port-noise.result.json` |

Sweeps prefix filenames with `<coordinate>__`. The manifest's
`rspice-axis-execution` record maps coordinates to axis values and files.
The adapter stages up to 100 result files with a combined in-memory limit
of 512 MiB and commits them together before writing the response.
A failed solve publishes no result files.

## Testing

```bash
cargo test -p rspice-engine-adapter
```

[Integration tests](tests/adapter.rs) show how to assemble a job.
[Contract tests](tests/readme_contract.rs) compare the wire table with the
implementation.

[RSpice License](../../LICENSE)
