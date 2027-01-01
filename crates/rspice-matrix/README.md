# rspice-matrix

This crate supplies the sparse matrices and solvers shared by `rspice-core`
and generated Verilog-A models. It stores entries in compressed sparse
column (CSC) order. Build the sparsity pattern once, then update the values
at each Newton iteration or frequency point.

## Matrices and solvers

- `StaticMatrix` and `ComplexMatrix` store real and complex systems with a
  fixed sparsity pattern. `TripletMatrix` accumulates entries before assembly.
- `KluSolver` implements circuit LU in Rust. It uses structural matching,
  block-triangular decomposition and approximate minimum degree ordering
  within blocks. Numeric refactorization can reuse the pivot sequence.
  The crate has no dependency on the SuiteSparse KLU C library.
- `qualified_dense_eigenspectrum` checks residuals for each eigenpair in a
  dense eigensolve. `HouseholderQr` retains reflectors for rational fitting
  in blocks of columns.

## Boundaries

`rspice-core` controls the Newton loop, damping and convergence tests.
`rspice-veriloga-runtime` exposes stampers for generated models. Both
use the same matrix types.

## Entry points

Use `StaticMatrix::from_triplets_with_options` for explicit solver settings.
`StaticMatrix::from_triplets` reads `RSPICE_SOLVER`, `RSPICE_PIVREL` and
`RSPICE_PIVTOL` through `SolverOptions::from_env()`. `SolverOptions::default()`
is independent of the environment.

Use `get_index` for positions that receive repeated contributions.
`stamp_direct` adds a value to that position in constant time. An index
belongs to its matrix pattern. A stamp outside the pattern or with a
foreign index causes an error at the solve boundary.

```rust
use rspice_matrix::{RealSolverBackend, SolverOptions, StaticMatrix};

let triplets = [
    (0, 0, 4.0),
    (1, 0, -1.0),
    (0, 1, -1.0),
    (1, 1, 3.0),
];
let mut matrix = StaticMatrix::from_triplets_with_options(
    2,
    2,
    &triplets,
    SolverOptions {
        real_backend: RealSolverBackend::Klu,
        ..SolverOptions::default()
    },
)?;

let diagonal = matrix.get_index(0, 0).expect("topology contains diagonal");
matrix.clear_values();
matrix.stamp_direct(diagonal, 4.0);
matrix.add(1, 0, -1.0);
matrix.add(0, 1, -1.0);
matrix.add(1, 1, 3.0);

let mut solution = Vec::new();
matrix.solve_into(&[1.0, 2.0], &mut solution)?;
assert!((solution[0] - 5.0 / 11.0).abs() < 1e-12);
assert!((solution[1] - 9.0 / 11.0).abs() < 1e-12);
# Ok::<(), rspice_matrix::SolverError>(())
```

### Solver selection and reuse

`RealSolverBackend::Auto` and `Klu` start with circuit LU.
`ComplexMatrix::from_real_structure` inherits the real matrix's options
and pattern, with values initially zero. By default, complex solves use
circuit LU on an equivalent real system. Select `RealSolverBackend::Faer`
to use faer's real or complex sparse LU directly. Consecutive complex
solves with unchanged values reuse the numeric factors.

With the default robustness policy, `StaticMatrix::solve_into` checks
componentwise backward error and can refine a candidate or fall back to
equilibrated faer LU. `CircuitLuRobustness::BackendFaithful` disables
that refinement and fallback. `FactorizationRequest::ReuseExisting`
assumes the existing factors still represent the intended matrix.

`solve_newton_into` can return a finite candidate that still misses the
backward-error bound after refinement and any necessary pivot retry.
The Newton loop then checks convergence and residuals.
`newton_certificate_misses()` tracks those cases. Call
`close_newton_solve()` before capturing a `StaticMatrixSolverCheckpoint`
so temporary pivot choices do not affect restart behavior.

## Feature flags

`faer-parallel` enables faer's Rayon support. It is off by default in
this crate. Leave it off for baseline `wasm32-unknown-unknown` builds.

## Testing

```sh
cargo test --locked -p rspice-matrix --all-features
cargo doc --locked -p rspice-matrix --no-deps
cargo run --locked --release -p rspice-bench -- klu
```

Rustdoc includes this README, so `cargo test` runs the example as a
doctest. The `klu` benchmark times analysis, factorization, refactorization
and solves, and checks backward error outside the timed region. CI also
limits fill and the cost of refactorization and solves relative to a full
factorization.

Licensed under the [RSpice License](../../LICENSE).
