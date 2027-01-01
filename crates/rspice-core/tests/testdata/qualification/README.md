# Core qualification data

Run these commands from the workspace root.

## Structural baseline

[`qualification_baseline.rs`](../../contracts/qualification_baseline.rs)
compares [the baseline](rspice-qualification-v1.json) with a fresh run.
It matches toolchain requirements, capabilities, reference evidence and
result-document structure exactly. Required features are a minimum.
Operation and storage counts each have a tolerance. See the
[benchmark tool](../../../../../tools/rspice-bench/README.md) for timing.

```sh
cargo test --locked -p rspice-core --test contracts qualification_baseline::
```

To regenerate the baseline after an intentional change, run the same test
with `RSPICE_UPDATE_QUALIFICATION_BASELINE=1`. Setting the variable to
**any** value writes the file. Review the diff, then unset the variable
and rerun the test to compare against the new baseline.

## Independent coupled-line reference

[`cpl_telegrapher.rs`](../../devices/cpl_telegrapher.rs) compares four port
voltages at three times against [the reference](cpl_ibm2_telegrapher.tsv).
Its header records the circuit and convergence evidence. With NumPy installed,
this command prints the telegrapher-equation solution and refinement errors
without modifying the fixture.

```sh
python tools/qualification/cpl_ibm2_telegrapher.py --refine
```

## FFT window derivatives

[`fft_current_derivatives.rs`](../../analyses/fft_current_derivatives.rs)
reads [reference spectra](fft-window-derivative-oracle.json). To regenerate
the JSON, run [the generator](generate_fft_window_derivative_oracle.py) with
Python and `mpmath==1.3.0`. It differentiates window functions at 100-digit
precision. The Rust tests need only the JSON.
