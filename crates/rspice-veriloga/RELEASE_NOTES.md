# Verilog-A and Verilog-AMS in RSpice 0.1

## Checking a model

The [capability matrix](README.md#capability-matrix) lists supported
subsets of Verilog-AMS 2.4, IEEE 1364-2005 digital Verilog and IEEE
1800-2017 SystemVerilog. Both `.va` and `.vams` select Verilog-AMS.
Use `.sv` for digital SystemVerilog. Standalone [digital testbenches](README.md#digital-declarations-and-timing)
can select 1364 keywords and opt into Icarus extensions separately.

With the shipped CLI on PATH, run these commands from the repository root.

```sh
rspice compile-va tests/verilog/ams/examples/task_probe.va --show-usage
rspice compile-va tests/verilog/ams/examples/task_probe.va --backend native
rspice run tests/verilog/ams/examples/console.cir --no-store
rspice run -I tests/verilog/ams/examples/include tests/verilog/ams/examples/rotate.cir --no-store -f csv -o rotate.csv
```

The first command checks the interface and prints a netlist example. The
second requires native JIT construction with parameter defaults. Desktop
CLI builds target x86-64 and ARM64 on Linux, macOS and Windows. The first
deck [prints](README.md#analog-output-and-control) `param=actual-text`
once. The second drives a [three-bit bus](../../tests/verilog/ams/examples/rotate.cir) that
rotates `100` to `001` in a 1.8 V domain. Check `D(Q_2)`, `D(Q_1)` and
`D(Q_0)` in `rotate.csv`. Run a deck with your own parameters, connections
and analysis before relying on a model.

## Changes that can affect existing models

* Restart simulations with runtime Verilog-A devices from time zero before
  saving a new checkpoint. State version 20 rejects older histories because
  a mixed event could have captured the wrong digital inputs even when the
  device layout is unchanged. Recompile saved models from source. The model
  cache, canonical IR, native image and Wasm emitter identifiers have changed.
* An explicit analog event in a mixed model returns to its digital subscribers
  in the Active region. A second event after a nonblocking assignment sees
  the updated inputs. Independent timers and crossings see settled inputs.
  See the [feedback and restart cases](../rspice-core/tests/veriloga/analog_event_subscriptions.rs).
* A constant conditional retains the common type of both arms. For example,
  `(1 ? 3 : 3.0) / 2` now gives 1.5. Analog `repeat` evaluates its argument
  once and converts real counts to the nearest integer with half ties away
  from zero. Guarded arithmetic skips inactive operands during parameter
  setup. Stateful analog operators still need guards that stay fixed across
  a step for every legal parameter override.
* `V(gnd,q)` with a declared ground means `0.0 - V(q)`. For positive zero at
  `q`, this gives positive zero, while `-V(q)` gives negative zero. This
  distinction can change which side of the `atan2` branch cut the model uses.
  The [electrical examples](tests/analog_equivalence.rs) check both zero signs.
* [Derivative tests](tests/scaled_derivatives.rs) cover tiny positive bases,
  saturated hyperbolic functions, uneven input scales and cancellation.
  A failed generated Newton stamp keeps previous limiter anchors available
  for the retry. Noise operands resolve derivatives at the contribution that
  reads them.

* Scheduled checkpoints taken while the solver is landing a device event
  now preserve the interrupted timestep. These images use checkpoint
  format 68 and require an updated reader. Recreate older checkpoints
  taken at an event to reproduce the uninterrupted time grid.
* For `absdelay` models, rerun from time zero before saving a new checkpoint.
  Runtime state version 16 could miss input events. Version 17 rejects those
  delay histories and upgrades version 16 instances without delay buffers.
* Analog loop control, short-circuit evaluation and guarded derivatives
  preserve the selected execution path. Check [control-flow examples](tests/analog_control_flow.rs)
  before relying on side effects in a condition.
* Sized integral subexpressions can wrap before conversion to real.
  [Continuous reads](README.md#packed-values-at-real-conversions) sample
  live bit groups of up to 31 bits as zero-extended integers. Wider live
  reads are a binary64 extension.
* [Computed digital events](README.md#mixed-event-controls) observe reads
  inside pure functions. A dependency on process state or the host clock
  needs an explicit signal or a timer.
* [Strict limiting](README.md#language-support) may require further Newton
  iterations. Use `.options limexp=legacy` only when a model needs the earlier
  exponential continuation. Rebuild saved compiler artifacts from source
  when the numeric or execution contract changes.

## Choose an execution path

| Workload | Evidence and limit |
| --- | --- |
| Runtime analog or mixed deck | The interpreter and native JIT share the compiler. The mixed host also runs digital processes and resolves real nets. Check the [reported backend](../rspice-core/tests/veriloga/execution_backends.rs) for each run. |
| Browser | The [worker test](../../tools/ci/check_wasm_jit_browser.py) runs packaged WebAssembly in a browser. Native qualification covers a separate executable. |
| Offline analog model | [Rust generation](README.md#generating-the-built-in-device-models) requires backend qualification. Use static Laplace coefficients and a finite local DC equilibrium, or a supported solver-coupled realization at the origin. Supply a maximum delay for a live `absdelay`. The host must honor sample and transition breakpoints. Use runtime execution for mixed scheduling. |

[Transient noise](../rspice-core/tests/transient_noise_veriloga.rs) carries
accepted delay and sample histories. Wrapped noise integration requires a
stationary deterministic phase. [Pole-zero studies](README.md#pole-zero-studies)
separate continuous roots, sampled roots and bounded delay approximations.
Use [mixed shooting](README.md#mixed-periodic-solves) for repeatable digital
state or harmonic balance for independent periodic forcing. Live scheduling
and event history remain outside [envelope and quasi-periodic solves](README.md#runtime-harmonics-and-envelopes).

## Release checks

The [nightly release job](../../.github/workflows/nightly-qualification.yml) runs the
principal CLI examples and [full SAR deck](../../tests/mixed-corpus/c04-sar8/deck/full.tran.cir)
on Linux, macOS and Windows. The [SAR check](../../tools/ci/veriloga_audit.py)
compares all 32 conversions, individual bits, end-of-conversion ticks and
the final time. A separate [catalog check](../../tools/ci/veriloga_capture.py)
compares the SHA-256 digest of all 60 raw model captures, in filename order.
The reviewed Windows debug capture at `da6dc69feb` covers 811,615 bytes.
The [workflow](../../.github/workflows/nightly-qualification.yml) pins its digest.
Release comparisons on all three platforms remain pending until the
corresponding jobs pass. The capture covers the sampled model outputs and derivatives.
It gives no guarantee of bitwise equality for arbitrary circuit waveforms.
The [Icarus review](../../tests/verilog/ivtest-review.md) records digital
language coverage separately from circuit and waveform checks.
