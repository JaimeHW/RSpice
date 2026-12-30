//! High-performance sparse matrix solver using faer
//!
//! Uses faer's sparse LU decomposition for circuit simulation.
//! Provides O(n) scaling for typical circuit matrices.
//!
//! Key optimization: Static structure matrix that caches topology
//! and allows updates to values only, avoiding O(N log N) rebuild.

use crate::extended::{ExtendedLu, LongSum, Side};
use crate::{
    CircuitLuOrientation, CircuitLuRobustness, CircuitLuRowScaling, DivisionPolicy,
    FactorizationRequest, NumericFactorizationPolicy, PivotRepairs, RealSolverBackend, SolverError,
    SolverOptions, Value, partial_pivot::PartialPivotLu,
};
use faer::dyn_stack::{MemBuffer, MemStack};
use faer::sparse::linalg::LuError;
use faer::sparse::linalg::lu as sparse_lu;
use faer::sparse::{FaerError, SparseColMat, SparseColMatRef, SymbolicSparseColMat};
use faer::{Conj, Mat, get_global_parallelism};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[inline]
fn map_faer_error(error: FaerError) -> SolverError {
    match error {
        FaerError::OutOfMemory => SolverError::OutOfMemory,
        FaerError::IndexOverflow => SolverError::InvalidCircuit(
            "sparse matrix indices exceed the numeric backend's supported range".to_string(),
        ),
        _ => SolverError::InvalidCircuit("unsupported sparse factorization failure".to_string()),
    }
}

#[inline]
fn map_faer_lu_error(error: LuError) -> SolverError {
    match error {
        LuError::SymbolicSingular { .. } => SolverError::SingularMatrix,
        LuError::Generic(error) => map_faer_error(error),
    }
}

/// Reusable sparse-LU workspace for the Newton hot path.
///
/// The symbolic analysis is computed once for the frozen sparsity pattern;
/// the numeric factorization, scratch arena, and RHS buffer are reused so
/// repeated solves perform no per-iteration allocations. The symbolic part is
/// `Arc`-shared because LU symbolic analysis depends only on the pattern, not
/// the scalar type — AC's complex matrices reuse it as-is.
struct LuWorkspace {
    symbolic: Arc<sparse_lu::SymbolicLu<usize>>,
    numeric: sparse_lu::NumericLu<usize, Value>,
    factor_mem: MemBuffer,
    solve_mem: MemBuffer,
    transpose_solve_mem: MemBuffer,
    solve_rhs_capacity: usize,
    transpose_rhs_capacity: usize,
    rhs: Mat<Value>,
    /// Numerically equilibrated CSC values for faer's factorization. Circuit
    /// matrices routinely mix conductances, ideal-source rows, and high-gain
    /// controlled sources across many orders of magnitude; factoring the raw
    /// values can lose the pivot quality required by Newton iteration.
    scaled_values: Vec<Value>,
    scaled_rhs: Vec<Value>,
    scaled_denominator_floor: Vec<Value>,
    row_scale: Vec<Value>,
    col_scale: Vec<Value>,
    /// Exact matrix values represented by `numeric`. Repeated RHS solves and
    /// constant-coefficient transient steps reuse the numeric factors when the
    /// freshly stamped CSC values are unchanged.
    factored_values: Vec<Value>,
}

/// Row-major traversal of the immutable CSC pattern used by normal residual
/// checks. Each row retains ascending-column order, exactly matching the
/// arithmetic order of the former column-major scatter walk.
#[derive(Debug)]
pub(crate) struct ResidualLayout {
    ncols: usize,
    row_ptr: Vec<usize>,
    col_idx: Vec<usize>,
    csc_idx: Vec<usize>,
    /// Bounds of the rows a thread takes at a time: about
    /// [`ENTRIES_PER_BATCH`] entries.
    batches: Vec<usize>,
}

/// Entries that keep a thread busy for as long as handing them out pays.
const ENTRIES_PER_BATCH: usize = 2048;

impl ResidualLayout {
    fn from_csc(csc: &SymbolicSparseColMat<usize>) -> Self {
        Self::of_entries(csc, |_| true)
    }

    /// The layout of the entries `held` accepts by their CSC index. The
    /// others must be zero in every system it is used on.
    pub(crate) fn of_entries(
        csc: &SymbolicSparseColMat<usize>,
        held: impl Fn(usize) -> bool,
    ) -> Self {
        let nrows = csc.nrows();
        let mut row_ptr = vec![0usize; nrows + 1];
        for (index, &row) in csc.row_idx().iter().enumerate() {
            row_ptr[row + 1] += usize::from(held(index));
        }
        for row in 1..=nrows {
            row_ptr[row] += row_ptr[row - 1];
        }

        let mut next = row_ptr[..nrows].to_vec();
        let mut col_idx = vec![0usize; row_ptr[nrows]];
        let mut csc_idx = vec![0usize; row_ptr[nrows]];
        for col in 0..csc.ncols() {
            for index in csc.col_ptr()[col]..csc.col_ptr()[col + 1] {
                if !held(index) {
                    continue;
                }
                let row = csc.row_idx()[index];
                let position = next[row];
                next[row] += 1;
                col_idx[position] = col;
                csc_idx[position] = index;
            }
        }
        let mut batches = vec![0];
        let mut first = 0;
        for row in 1..nrows {
            if row_ptr[row] - row_ptr[first] >= ENTRIES_PER_BATCH {
                batches.push(row);
                first = row;
            }
        }
        batches.push(nrows);
        Self {
            ncols: csc.ncols(),
            row_ptr,
            col_idx,
            csc_idx,
            batches,
        }
    }

    /// The rows of each batch with their part of `values`.
    fn split<'a>(
        &'a self,
        mut values: &'a mut [Value],
    ) -> impl Iterator<Item = (std::ops::Range<usize>, &'a mut [Value])> {
        self.batches.windows(2).map(move |bounds| {
            let (own, rest) = std::mem::take(&mut values).split_at_mut(bounds[1] - bounds[0]);
            values = rest;
            (bounds[0]..bounds[1], own)
        })
    }
}

/// Run `work` where a fused multiply-add is one instruction instead of a call
/// that computes the same bits. No other operation is fused.
#[inline(always)]
fn with_fused_multiply_add<R>(work: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2,fma")]
        fn fused<R>(work: impl FnOnce() -> R) -> R {
            work()
        }
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: the processor has both features the call requires.
            return unsafe { fused(work) };
        }
    }
    work()
}

//=============================================================================
// Static Structure Matrix - The Key Optimization
//=============================================================================

/// Pre-computed stamp location that maps directly to CSC values array
#[derive(Debug, Clone, Copy)]
pub struct CscIndex(
    /// Numeric offset, public for compatibility with existing stamp code.
    pub usize,
    u64,
);

/// Opaque identity for one frozen CSC sparsity pattern.
///
/// Matrices created by [`StaticMatrix::clone_structure`] intentionally share
/// this token. Unrelated matrices never do, even when their dimensions and
/// numeric offsets happen to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CscPatternToken(u64);

impl CscPatternToken {
    /// Bind a numeric offset to this frozen-pattern identity.
    ///
    /// Compact batched stamp plans retain one pattern token and many offsets
    /// instead of duplicating the token in every [`CscIndex`]. The resulting
    /// index remains fully checked by [`StaticMatrix::stamp_direct`], including
    /// both pattern identity and bounds.
    #[inline]
    pub const fn bind_offset(self, offset: usize) -> CscIndex {
        CscIndex(offset, self.0)
    }
}

impl CscIndex {
    /// Numeric offset in the CSC value array.
    ///
    /// Exposed for read-only diagnostics. Stamping should pass the complete
    /// token back to [`StaticMatrix::stamp_direct`] or the corresponding
    /// complex method so the originating pattern can be validated.
    #[inline]
    pub const fn offset(self) -> usize {
        self.0
    }
}

static NEXT_PATTERN_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_pattern_id() -> Result<u64, SolverError> {
    NEXT_PATTERN_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .map_err(|_| {
            SolverError::InvalidCircuit("matrix pattern identifier space exhausted".to_string())
        })
}

#[cfg(test)]
thread_local! {
    /// Column searches [`find_csc_offset`] has made on this thread, so a test
    /// can show an operation reaches its positions without searching for them.
    static COLUMN_SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn find_csc_offset(csc: &SymbolicSparseColMat<usize>, row: usize, col: usize) -> Option<usize> {
    #[cfg(test)]
    COLUMN_SEARCHES.with(|searches| searches.set(searches.get() + 1));
    if row >= csc.nrows() || col >= csc.ncols() {
        return None;
    }
    let begin = csc.col_ptr()[col];
    let end = csc.col_ptr()[col + 1];
    csc.row_idx()[begin..end]
        .binary_search(&row)
        .ok()
        .map(|offset| begin + offset)
}

#[derive(Debug, Clone, Copy)]
struct MissingMatrixPosition {
    method: &'static str,
    row: usize,
    col: usize,
}

#[derive(Debug, Clone, Copy)]
enum MatrixStampError {
    MissingPosition(MissingMatrixPosition),
    InvalidIndex {
        method: &'static str,
        offset: usize,
        index_pattern: u64,
        matrix_pattern: u64,
    },
}

impl MissingMatrixPosition {
    fn into_solver_error(self) -> SolverError {
        SolverError::InvalidCircuit(format!(
            "{} missing matrix position ({}, {})",
            self.method, self.row, self.col
        ))
    }
}

impl MatrixStampError {
    fn into_solver_error(self) -> SolverError {
        match self {
            Self::MissingPosition(missing) => missing.into_solver_error(),
            Self::InvalidIndex {
                method,
                offset,
                index_pattern,
                matrix_pattern,
            } => SolverError::InvalidCircuit(format!(
                "{method} received CSC offset {offset} for pattern {index_pattern}, but the matrix uses pattern {matrix_pattern}"
            )),
        }
    }
}

/// Where a matrix's solver stands between two solves: which pivots it has and
/// whether its factors replay them. Two equal marks around a series of solves
/// say that the next solve is what it would have been without them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SolverMark {
    pivot_searches: u64,
    replays_pivots: bool,
    repairs: PivotRepairs,
    remainders: RemainderTracking,
    found_singular_system: bool,
}

impl SolverMark {
    /// Whether the solver had the same pivots at both marks.
    pub fn same_pivots(self, other: Self) -> bool {
        self.pivot_searches == other.pivot_searches
    }
}

/// Portable state of a real sparse solver between accepted solves.
///
/// The exact CSC pattern and resolved options identify the target. KLU's
/// retained elimination state is stored directly; faer's deterministic numeric
/// factorization is reconstructed from its last factored input. Scratch space
/// and the matrix's current stamp values are not part of this image.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticMatrixSolverCheckpoint {
    /// Numeric and symbolic reconstruction contract version: 3 since the image
    /// carries the pivots' repairs.
    pub version: u32,
    /// Whether the matrix kept its stamps' rounding remainders. A Newton
    /// correction's residual reads them while it does, so a matrix restored
    /// without this would read them where the captured one had stopped.
    pub remainders: RemainderTracking,
    /// Square system dimension.
    pub dimension: usize,
    /// Native CSC column boundaries, including the terminal nonzero count.
    pub col_ptr: Vec<usize>,
    /// Native CSC row indices in strict ascending order within each column.
    pub row_idx: Vec<usize>,
    /// Fully resolved factorization and backend policies.
    pub options: SolverOptions,
    /// Current KLU factors, including their retained row scales.
    pub klu: Option<crate::KluNumericCheckpoint>,
    /// Native matrix values represented by `klu`; empty when KLU is unfactored.
    pub klu_factored_values: Vec<Value>,
    /// Last native input factored by faer, if its numeric cache is populated.
    pub faer_factored_values: Option<Vec<Value>>,
}

impl StaticMatrixSolverCheckpoint {
    /// Scalar storage charged to the checkpoint budget.
    pub fn retained_value_count(&self) -> usize {
        let mut count = 12usize
            .saturating_add(self.col_ptr.len())
            .saturating_add(self.row_idx.len())
            .saturating_add(self.klu_factored_values.len())
            .saturating_add(self.faer_factored_values.as_ref().map_or(0, Vec::len));
        if let Some(klu) = &self.klu {
            for len in [
                4,
                klu.row_perm.len(),
                klu.l_col_ptr.len(),
                klu.l_rows.len(),
                klu.l_values.len(),
                klu.u_col_ptr.len(),
                klu.u_rows.len(),
                klu.u_values.len(),
                klu.row_scale.len(),
            ] {
                count = count.saturating_add(len);
            }
        }
        count
    }

    /// Validate shapes, indices and numeric values before accepting a wire image.
    pub fn validate(&self) -> Result<(), SolverError> {
        let invalid = |detail: &str| {
            SolverError::InvalidCircuit(format!("invalid sparse-solver checkpoint: {detail}"))
        };
        let n = self.dimension;
        if self.version != 3
            || n == 0
            || n > u32::MAX as usize
            || n.checked_add(1) != Some(self.col_ptr.len())
            || self.col_ptr[0] != 0
            || self.col_ptr[n] != self.row_idx.len()
            || self.col_ptr.windows(2).any(|pair| pair[0] > pair[1])
        {
            return Err(invalid("version or CSC shape"));
        }
        for column in self.col_ptr.windows(2) {
            let rows = &self.row_idx[column[0]..column[1]];
            if rows.iter().any(|&row| row >= n) || rows.windows(2).any(|pair| pair[0] >= pair[1]) {
                return Err(invalid("CSC rows are not canonical"));
            }
        }
        let options = self.options;
        if !options.pivot_tolerance.is_finite()
            || options.pivot_tolerance <= 0.0
            || options.pivot_tolerance > 1.0
            || !options.absolute_pivot_tolerance.is_finite()
            || options.absolute_pivot_tolerance < 0.0
        {
            return Err(invalid("solver policy"));
        }
        match &self.klu {
            Some(klu) => {
                klu.validate(n)?;
                if self.klu_factored_values.len() != self.row_idx.len() {
                    return Err(invalid("KLU value-cache shape"));
                }
            }
            None if !self.klu_factored_values.is_empty() => {
                return Err(invalid("orphan KLU value cache"));
            }
            None => {}
        }
        if self
            .klu_factored_values
            .iter()
            .any(|value| !value.is_finite())
            || self.faer_factored_values.as_ref().is_some_and(|values| {
                values.len() != self.row_idx.len() || values.iter().any(|value| !value.is_finite())
            })
        {
            return Err(invalid("factor input values"));
        }
        Ok(())
    }
}

/// Pre-built matrix structure with static topology
///
/// This is the critical optimization: we build the structure once during
/// circuit setup, then only update the values during Newton-Raphson iterations.
/// This avoids the O(N log N) sort and memory allocation on every solve.
pub struct StaticMatrix {
    /// Matrix row count.
    pub nrows: usize,
    /// Matrix column count.
    pub ncols: usize,
    /// Frozen CSC sparsity pattern, validated once at construction.
    /// Solves borrow it as a view — no per-iteration structure copies.
    csc: Arc<SymbolicSparseColMat<usize>>,
    /// Pre-transposed pattern traversal for cache-local normal residuals.
    residual_layout: Arc<ResidualLayout>,
    /// CSC values (mutable - updated each iteration)
    values: Vec<Value>,
    /// Rounding remainder of each stamped sum: `values[i] + values_lo[i]` is
    /// the exact sum of the values stamped there through [`Self::add`],
    /// [`Self::try_add`] and [`Self::stamp_direct`]. A milliohm link's 1000 S
    /// diagonal rounds away the picosiemens beside it; refinement reads them
    /// back from here. Raw value access zeroes it. Even when refinement
    /// is off, overlapping stamps can expose a hidden term before LU.
    values_lo: Vec<Value>,
    /// Whether the solver uses `values_lo`.
    remainders: RemainderTracking,
    /// Identity shared by matrices cloned from this exact sparsity pattern.
    /// Precomputed stamp tokens carry the same identity, preventing a valid
    /// offset from one topology from silently corrupting another topology.
    pattern_id: u64,
    /// Reusable LU workspace (lazily initialized on first solve)
    lu: Option<LuWorkspace>,
    /// Default KLU-class real backend: refactors the frozen pattern with a
    /// stored pivot sequence instead of fully re-pivoting every Newton
    /// iteration. Lazily initialized; any failure falls back to the faer path.
    klu: Option<crate::KluSolver>,
    /// Threads the Circuit LU may share a large refactorization with.
    team: crate::SharedTeam,
    /// The factors of the Newton iterations whose Jacobian the pivots of
    /// `klu` do not suit; none until a first such iteration.
    partial_pivots: Option<Box<PartialPivotLu>>,
    /// The factors of the solves in extended precision; none until a first.
    extended: Option<Box<ExtendedLu>>,
    /// Exact matrix values represented by the current Circuit-LU factors.
    /// Comparing one compact CSC value array is far cheaper than replaying a
    /// numeric factorization for constant-coefficient timesteps.
    klu_factored_values: Vec<Value>,
    /// Rows which can contain a branch voltage drop at the current factors.
    klu_voltage_drops: Vec<usize>,
    /// Numeric values in CSC(A^T) order for the Amesos row-CRS compatibility
    /// path. The immutable structure and source-value map live in
    /// `residual_layout`; this vector is reused without per-solve allocation.
    klu_oriented_values: Vec<Value>,
    /// Explicit per-matrix backend policy. This avoids process-global solver
    /// state while preserving an environment-aware compatibility constructor.
    solver_options: SolverOptions,
    /// Whether those options are the ones [`Self::solve_in_steps`] is for.
    steps_allowed: bool,
    /// Scratch values + RHS retained between residual probes (see
    /// [`StaticMatrix::with_probe_values`]).
    probe_values: Option<Vec<Value>>,
    probe_values_lo: Option<Vec<Value>>,
    probe_rhs: Option<Vec<Value>>,
    /// Scratch for the A*x product inside residual norms.
    residual_scratch: Vec<Value>,
    residual_gross_scratch: Vec<Value>,
    residual_compensation_scratch: Vec<Value>,
    residual_row_nnz_scratch: Vec<usize>,
    /// Each right-hand side's first-pass acceptance ratio in a batched solve,
    /// measured in one pass over the matrix.
    block_acceptance_scratch: Vec<Value>,
    /// Retained KLU iterative-refinement correction. This path is uncommon,
    /// but keeping its buffer makes even ill-scaled repeated solves allocation
    /// free after the first accepted system.
    klu_correction_scratch: Vec<Value>,
    /// See [`Self::unsettled_correction`]; empty when the last solve settled.
    unsettled_correction: Vec<Value>,
    /// See [`Self::refined_from_rounded_sums`].
    refined_from_rounded_sums: bool,
    /// Whether a real solve has failed on a singular system.
    found_singular_system: bool,
    /// Whether `values` and `values_lo` together are the exact sums of every
    /// stamp since the values were last cleared: false where part of the
    /// assembly was not tracked, or its remainders were dropped.
    holds_exact_sums: bool,
    /// The positions [`Self::add`] found in the last assembly of the live
    /// values and of a probe's, in call order.
    add_sequences: [AddSequence; 2],
    /// Which of `add_sequences` the assembly in progress follows.
    add_sequence: usize,
    /// See [`Self::assembly`].
    assembly: u64,
    /// First attempted stamp outside the frozen sparsity pattern.
    stamping_error: Option<MatrixStampError>,
    /// How often a numeric factorization has left other pivots than the ones
    /// before it.
    pivot_searches: u64,
    /// Newton candidates returned without the backward-error certificate.
    newton_certificate_misses: NewtonCertificateMisses,
    /// Per-phase solve times, kept only after [`Self::enable_phase_timing`].
    phase_times: Option<LinearSolvePhaseTimes>,
}

/// Wall-clock time the real solves of one matrix spent in each phase, kept
/// only while timing is enabled. Diagnostics: no solve reads them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LinearSolvePhaseTimes {
    /// Circuit LU symbolic analysis, numeric factorization and
    /// refactorization, and a re-pivot after damaging growth.
    pub factor: std::time::Duration,
    /// Forward and back substitution of each solve's first answer.
    pub solve: std::time::Duration,
    /// The backward-error certificate with its refinement solves, and the
    /// equilibrated fallback a refused Circuit LU answer takes.
    pub certificate: std::time::Duration,
    /// Numeric factorizations that searched for pivots.
    pub factorizations: u64,
    /// Values-only refactorizations that replayed earlier pivots.
    pub refactorizations: u64,
}

/// A phase-timing clock reading: absent while timing is off, and always on
/// bare wasm, whose `Instant::now` aborts.
#[inline]
fn phase_clock(enabled: bool) -> Option<std::time::Instant> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = enabled;
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        enabled.then(std::time::Instant::now)
    }
}

#[inline]
fn phase_elapsed(start: Option<std::time::Instant>) -> std::time::Duration {
    start.map(|start| start.elapsed()).unwrap_or_default()
}

/// Newton linear solves whose finite candidate missed the componentwise
/// backward-error certificate and went back to the Newton iteration, whose
/// own convergence and residual tests judge it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NewtonCertificateMisses {
    /// Candidates returned uncertified.
    pub count: u64,
    /// Largest componentwise backward error among them.
    pub worst_componentwise: Value,
}

impl NewtonCertificateMisses {
    fn record(&mut self, backward_error: BackwardError, n: usize) {
        self.count += 1;
        self.worst_componentwise = self.worst_componentwise.max(backward_error.componentwise);
        log::debug!(
            "Newton linear solve of {n} unknowns returned uncertified: componentwise backward error {:.3e}",
            backward_error.componentwise
        );
    }
}

/// What a real solve does with a finite candidate that misses the
/// componentwise backward-error certificate after refinement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CertificateMiss {
    /// Fall back to faer, then refuse with `InaccurateSolution`.
    Refuse,
    /// Return the candidate to the Newton iteration that asked for it.
    ReturnToNewton,
}

/// When a [`StaticMatrix`] uses its stamps' rounding remainders in a
/// solve. Stamping itself can need them when two terms cancel, before
/// the solver sees the matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemainderTracking {
    /// Until the first solve, so a system solved once, a linear operating
    /// point among them, is refined from its stamps' exact sums.
    FirstAssembly,
    /// No solve has needed them since the first assembly. Enhanced
    /// stamping still recovers terms exposed by cancellation in one entry.
    Off,
    /// A solve found pivots that lost digits to cancellation, or missed its
    /// backward-error certificate: kept from then on, so the next assembly
    /// is refined from its stamps' exact sums.
    Latched,
    /// Kept as while latched, and read by the solves in extended precision
    /// that [`StaticMatrix::extend_unsettled_solves`] asked for.
    Extended,
    /// Kept only to measure the answers of an elimination that does not
    /// refine them. Every other reader takes the rounded sums, as while off.
    Measured,
}

impl RemainderTracking {
    /// Whether an assembly keeps them for the solves that refine its answer.
    fn serves_refinement(self) -> bool {
        !matches!(self, Self::Off | Self::Measured)
    }

    fn keep_for_measurement(&mut self) {
        if *self == Self::Off {
            *self = Self::Measured;
        }
    }
}

/// A small stamp hidden by a much larger one may become the leading term
/// when a later stamp cancels the large one. Recover it before factorization:
/// the resulting pivots can be perfectly well conditioned. Keep tracking on
/// reassembly once this happens, but preserve the backend's plain sums when
/// its rounding is part of the requested policy.
#[inline(always)]
fn add_stamp(
    high: &mut Value,
    low: &mut Value,
    stamp: Value,
    tracking: &mut RemainderTracking,
    robustness: CircuitLuRobustness,
) {
    let previous = *high;
    let sum = previous + stamp;
    *high = sum;
    if recover_stamp(
        high,
        low,
        previous,
        stamp,
        robustness == CircuitLuRobustness::Enhanced,
    ) && matches!(
        *tracking,
        RemainderTracking::FirstAssembly | RemainderTracking::Off
    ) {
        *tracking = RemainderTracking::Latched;
    }
}

/// Error of an IEEE addition (Knuth's TwoSum).
#[inline(always)]
fn stamp_error(sum: Value, previous: Value, stamp: Value) -> Value {
    let virtual_stamp = sum - previous;
    (previous - (sum - virtual_stamp)) + (stamp - virtual_stamp)
}

/// Fold the rounding remainder back only when cancellation has made
/// it significant at the new magnitude.
#[inline(always)]
fn recover_stamp(
    high: &mut Value,
    low: &mut Value,
    previous: Value,
    stamp: Value,
    correct: bool,
) -> bool {
    let sum = *high;
    *low += stamp_error(sum, previous, stamp);
    if sum.abs() < previous.abs() && correct && low.abs() > Value::EPSILON * sum.abs() {
        expose_stamp(high, low);
        return true;
    }
    false
}

#[cold]
fn expose_stamp(high: &mut Value, low: &mut Value) {
    let sum = *high;
    let corrected = sum + *low;
    let virtual_low = corrected - sum;
    *low = (sum - (corrected - virtual_low)) + (*low - virtual_low);
    *high = corrected;
}

/// A solve can be followed by incremental stamps. Keep the low parts
/// until the entries are cleared even when the solver no longer uses them.
fn end_first_assembly_remainders(remainders: &mut RemainderTracking) {
    if *remainders == RemainderTracking::FirstAssembly {
        *remainders = RemainderTracking::Off;
    }
}

/// Keep the stamps' remainders for a solve that needs them and for those after
/// it. Where they were kept only to measure answers, this first one goes by the
/// rounded sums, as it does where none were kept.
fn latch_remainders(
    remainders: &mut RemainderTracking,
    values_lo: &mut [Value],
    holds_exact_sums: &mut bool,
) {
    match *remainders {
        RemainderTracking::Extended => {}
        RemainderTracking::Off | RemainderTracking::Measured => {
            values_lo.fill(0.0);
            *holds_exact_sums = false;
            *remainders = RemainderTracking::Latched;
        }
        _ => *remainders = RemainderTracking::Latched,
    }
}

/// The `add_sequences` slot of an assembly of the live values.
const LIVE_ADD_SEQUENCE: usize = 0;
/// The `add_sequences` slot of an assembly inside [`StaticMatrix::with_probe_values`].
const PROBE_ADD_SEQUENCE: usize = 1;

/// The `(row, column, offset)` each [`StaticMatrix::add`] call of an
/// assembly found, in call order. Newton assembles the same devices in the
/// same order every iteration, so the next assembly's call usually names the
/// position its predecessor did and takes the offset without searching the
/// column; a call that names another position searches and takes the
/// predecessor's place.
#[derive(Debug, Default)]
struct AddSequence {
    positions: Vec<(u32, u32, u32)>,
    /// The next call's index.
    cursor: usize,
}

impl AddSequence {
    /// The offset the predecessor of the next call found, when it was of
    /// `(row, col)`.
    #[inline]
    fn next(&mut self, row: usize, col: usize) -> (usize, Option<usize>) {
        let call = self.cursor;
        self.cursor += 1;
        let kept = self
            .positions
            .get(call)
            .filter(|&&(kept_row, kept_col, _)| {
                kept_row as usize == row && kept_col as usize == col
            })
            .map(|&(_, _, offset)| offset as usize);
        (call, kept)
    }

    /// Keep call `call`'s position for the next assembly, while the sequence
    /// has fewer than `limit` calls. A position past `u32` is not kept.
    #[cold]
    fn keep(&mut self, call: usize, row: usize, col: usize, offset: usize, limit: usize) {
        let (Ok(row), Ok(col), Ok(offset)) = (
            u32::try_from(row),
            u32::try_from(col),
            u32::try_from(offset),
        ) else {
            return;
        };
        if let Some(position) = self.positions.get_mut(call) {
            *position = (row, col, offset);
        } else if call == self.positions.len() && call < limit {
            self.positions.push((row, col, offset));
        }
    }
}

struct ProbeValuesGuard<'a> {
    matrix: &'a mut StaticMatrix,
    saved_values: Option<Vec<Value>>,
    saved_values_lo: Option<Vec<Value>>,
    /// Whether the matrix kept remainders when the probe began.
    tracked_remainders: bool,
    /// [`StaticMatrix::holds_exact_sums`] of the values around the probe.
    outer_exact_sums: bool,
    rhs: Option<Vec<Value>>,
    /// The add sequence the assembly around the probe follows.
    outer_add_sequence: usize,
}

impl Drop for ProbeValuesGuard<'_> {
    fn drop(&mut self) {
        let Some(mut saved_values) = self.saved_values.take() else {
            return;
        };
        self.matrix.add_sequence = self.outer_add_sequence;
        std::mem::swap(&mut self.matrix.values, &mut saved_values);
        self.matrix.probe_values = Some(saved_values);
        if let Some(mut saved_values_lo) = self.saved_values_lo.take() {
            std::mem::swap(&mut self.matrix.values_lo, &mut saved_values_lo);
            self.matrix.probe_values_lo = Some(saved_values_lo);
            // A probe solve that ended the first assembly's tracking zeroed
            // only the probe's remainders.
            if self.tracked_remainders && !self.matrix.tracks_remainders() {
                self.matrix.values_lo.fill(0.0);
            }
        }
        self.matrix.holds_exact_sums = self.outer_exact_sums && self.matrix.tracks_remainders();
        self.matrix.probe_rhs = self.rhs.take();
    }
}

#[cold]
#[inline(never)]
fn missing_matrix_position(method: &'static str, row: usize, col: usize) -> MissingMatrixPosition {
    MissingMatrixPosition { method, row, col }
}

/// Whether the KLU-class backend handles real solves for this process.
///
/// Enabled by default; `RSPICE_SOLVER=faer` opts out. Conformance tests check
/// solver behavior, and `rspice-bench klu` qualifies numerical accuracy, fill,
/// and relative kernel cost on the current machine.
pub(crate) fn klu_backend_enabled() -> bool {
    SolverOptions::from_env().real_backend != RealSolverBackend::Faer
}

#[inline]
fn finite_solution_or_singular(solution: Vec<Value>) -> Result<Vec<Value>, SolverError> {
    if solution.iter().all(|value| value.is_finite()) {
        Ok(solution)
    } else {
        Err(SolverError::SingularMatrix)
    }
}

#[inline]
fn finite_reciprocal_scale(max_abs: Value) -> Value {
    debug_assert!(max_abs.is_finite() && max_abs >= 0.0);
    let small_number = Value::MIN_POSITIVE / Value::EPSILON;
    let large_number = 1.0 / small_number;
    (1.0 / max_abs).clamp(small_number, large_number)
}

/// Build `D_r * A * D_c` and the matching `D_r * b` transforms for faer.
///
/// Column max scaling followed by row max scaling mirrors the equilibration
/// used by production SPICE sparse solvers. The original matrix remains
/// untouched for stamping and residual evaluation; after solving for `y`, the
/// caller recovers the original-coordinate solution as `x = D_c * y`.
fn equilibrate_sparse_system(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Value],
    scaled_values: &mut Vec<Value>,
    row_scale: &mut Vec<Value>,
    col_scale: &mut Vec<Value>,
) -> Result<(), SolverError> {
    let nrows = csc.nrows();
    let ncols = csc.ncols();
    if values.len() != csc.row_idx().len() {
        return Err(SolverError::InvalidCircuit(
            "Sparse equilibration dimension mismatch".to_string(),
        ));
    }

    scaled_values.resize(values.len(), 0.0);
    row_scale.resize(nrows, 1.0);
    col_scale.resize(ncols, 1.0);

    let col_ptr = csc.col_ptr();
    let row_idx = csc.row_idx();
    for col in 0..ncols {
        let mut max_abs: Value = 0.0;
        let span = col_ptr[col]..col_ptr[col + 1];
        for &value in &values[span.clone()] {
            if !value.is_finite() {
                return Err(SolverError::Overflow);
            }
            max_abs = max_abs.max(value.abs());
        }
        if max_abs == 0.0 {
            return Err(SolverError::SingularMatrix);
        }
        let scale = finite_reciprocal_scale(max_abs);
        col_scale[col] = scale;
        for (scaled, &value) in scaled_values[span.clone()].iter_mut().zip(&values[span]) {
            *scaled = value * scale;
        }
    }

    row_scale.fill(0.0);
    for col in 0..ncols {
        let span = col_ptr[col]..col_ptr[col + 1];
        for (&row, &scaled) in row_idx[span.clone()].iter().zip(&scaled_values[span]) {
            row_scale[row] = row_scale[row].max(scaled.abs());
        }
    }
    for scale in row_scale.iter_mut().take(nrows) {
        if *scale == 0.0 {
            return Err(SolverError::SingularMatrix);
        }
        *scale = finite_reciprocal_scale(*scale);
    }
    for col in 0..ncols {
        for idx in col_ptr[col]..col_ptr[col + 1] {
            scaled_values[idx] *= row_scale[row_idx[idx]];
        }
    }
    if scaled_values.iter().any(|value| !value.is_finite()) {
        return Err(SolverError::Overflow);
    }

    Ok(())
}

fn scale_real_denominator_floor(
    floor: &[Value],
    row_scale: &[Value],
    scaled_floor: &mut Vec<Value>,
) -> Result<(), SolverError> {
    if floor.len() != row_scale.len() {
        return Err(SolverError::InvalidCircuit(
            "Real denominator-floor scaling dimension mismatch".to_string(),
        ));
    }
    scaled_floor.resize(floor.len(), 0.0);
    for ((scaled, &value), &scale) in scaled_floor.iter_mut().zip(floor).zip(row_scale) {
        if !value.is_finite() || value < 0.0 || !scale.is_finite() || scale <= 0.0 {
            return Err(SolverError::InvalidCircuit(
                "Real solve denominator floors must be finite and non-negative".to_string(),
            ));
        }
        *scaled = value * scale;
        if !scaled.is_finite() {
            return Err(SolverError::Overflow);
        }
    }
    Ok(())
}

#[inline]
fn backward_error_tolerance(row_nnz: usize) -> Value {
    64.0 * Value::EPSILON * (row_nnz.saturating_add(1) as Value)
}

/// What a certified solve of a system of `unknowns` can leave of an equation
/// at most, relative to the sum of its terms' magnitudes.
#[inline]
pub fn certified_backward_error(unknowns: usize) -> Value {
    backward_error_tolerance(unknowns)
}

#[derive(Debug, Clone, Copy)]
struct BackwardError {
    componentwise: Value,
    acceptance_ratio: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RealSolveOp {
    Normal,
    Transpose,
}

// A branch equation Vp - Vn + d I = b can meet its relative residual
// bound even when the entire drop is missing. In a mesh KCL alone then
// puts no constraint on the circulating current. Track these equations
// once per set of Circuit-LU factors, outside the repeated-solve path.
#[derive(Debug, Clone, Copy)]
struct VoltageDrop {
    row: usize,
    positive: usize,
    negative: usize,
    diagonal: Value,
}

impl VoltageDrop {
    fn normal(row: usize, layout: &ResidualLayout, values: &[Value]) -> Option<Self> {
        Self::read(row, &layout.row_ptr, &layout.col_idx, |i| {
            values[layout.csc_idx[i]]
        })
    }

    fn read(
        row: usize,
        offsets: &[usize],
        columns: &[usize],
        value: impl Fn(usize) -> Value,
    ) -> Option<Self> {
        let start = offsets[row];
        let entries = &columns[start..offsets[row + 1]];
        let (d, p, n) = match *entries {
            [a, b] if a != row && b != row => (None, 0, 1),
            [a, _, _] if a == row => (Some(0), 1, 2),
            [_, b, _] if b == row => (Some(1), 0, 2),
            [_, _, c] if c == row => (Some(2), 0, 1),
            _ => return None,
        };
        let (positive, negative) = match (value(start + p), value(start + n)) {
            (1., -1.) => (entries[p], entries[n]),
            (-1., 1.) => (entries[n], entries[p]),
            _ => return None,
        };
        Some(Self {
            row,
            positive,
            negative,
            diagonal: d.map_or(0., |d| value(start + d)),
        })
    }

    fn unresolved(self, solution: &[Value], rhs: &[Value]) -> bool {
        // The prescribed voltage of a floating source can disappear
        // in its common mode. A controlled source still needs the drop.
        if rhs[self.row] != 0. {
            let v = solution[self.positive]
                .abs()
                .min(solution[self.negative].abs());
            return rhs[self.row].abs() < 32. * Value::EPSILON.sqrt() * v;
        }
        if self.diagonal == 0. {
            return false;
        }
        let (p, n) = (solution[self.positive], solution[self.negative]);
        // An injected current can disappear almost entirely into the
        // branch. The remainder sets the common voltage across much
        // weaker shunts, even if the branch drop itself is accurate.
        let current = solution[self.row];
        if [rhs[self.positive], -rhs[self.negative]]
            .into_iter()
            .any(|drive| {
                drive != 0. && (drive - current).abs() < Value::EPSILON.sqrt().sqrt() * drive.abs()
            })
        {
            return true;
        }
        let drop = self.diagonal * current;
        // A balanced bridge can lose both the current and its voltage
        // drop. Only the compensated terminal equations reveal the load.
        drop.abs() < Value::EPSILON.sqrt() * p.abs().min(n.abs())
    }
}

#[derive(Clone, Copy)]
enum DropFactors<'a> {
    Klu,
    Faer,
    Dense(&'a DenseFactors),
}

impl RealSolveOp {
    #[inline]
    fn for_circuit_lu(self, orientation: CircuitLuOrientation) -> Self {
        match orientation {
            CircuitLuOrientation::Native => self,
            CircuitLuOrientation::AmesosRowCrs => match self {
                Self::Normal => Self::Transpose,
                Self::Transpose => Self::Normal,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KluNumericAction {
    Reuse,
    Refactor,
    Factor,
}

#[inline]
fn values_bitwise_equal(left: &[Value], right: &[Value]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(&left, &right)| left.to_bits() == right.to_bits())
}

fn klu_numeric_action(
    backend: &crate::KluSolver,
    values_current: bool,
    policy: NumericFactorizationPolicy,
    request: FactorizationRequest,
) -> Result<KluNumericAction, SolverError> {
    if request == FactorizationRequest::ReuseExisting {
        return if backend.is_factored() {
            Ok(KluNumericAction::Reuse)
        } else {
            Err(SolverError::InvalidCircuit(
                "circuit-LU factor reuse was requested before numeric factorization".to_string(),
            ))
        };
    }

    if request == FactorizationRequest::Automatic
        && policy == NumericFactorizationPolicy::ReusePivotSequence
        && values_current
        && backend.is_factored()
    {
        return Ok(KluNumericAction::Reuse);
    }

    Ok(match policy {
        NumericFactorizationPolicy::FreshPivotSelection => KluNumericAction::Factor,
        NumericFactorizationPolicy::ReusePivotSequence => KluNumericAction::Refactor,
    })
}

/// Copy `values` to `kept` and say whether it held the same bits already.
#[inline]
fn keep_values(
    kept: &mut Vec<Value>,
    values: &[Value],
    drops: &mut Vec<usize>,
    layout: &ResidualLayout,
) -> bool {
    let initial = kept.len() != values.len();
    if initial {
        kept.resize(values.len(), 0.);
    }
    let (mut changed, mut unit) = (0, 0);
    for (kept, &value) in kept.iter_mut().zip(values) {
        let diff = kept.to_bits() ^ value.to_bits();
        changed |= diff;
        if value.abs() == 1. {
            unit |= diff;
        }
        *kept = value;
    }
    // A new pair of opposite terminal coefficients can only appear if
    // one has just become +/-1. Re-read each candidate at use, including
    // its diagonal, which can change every Newton iteration.
    if initial || unit != 0 {
        drops.clear();
        drops.extend(
            (0..layout.row_ptr.len() - 1)
                .filter(|&row| VoltageDrop::normal(row, layout, values).is_some()),
        );
    }
    !initial && changed == 0
}

/// Whether [`StaticMatrix::solve_in_steps`] does what these options ask for.
fn options_allow_steps(options: &SolverOptions) -> bool {
    options.real_backend != RealSolverBackend::Faer
        && options.absolute_pivot_tolerance == 0.0
        && options.numeric_factorization == NumericFactorizationPolicy::ReusePivotSequence
        && options.factorization_division == DivisionPolicy::ReciprocalMultiplication
        && options.diagonal_solve == DivisionPolicy::ReciprocalMultiplication
        && options.circuit_lu_orientation == CircuitLuOrientation::Native
        && options.circuit_lu_robustness == CircuitLuRobustness::Enhanced
}

pub(crate) fn configure_klu_backend(
    backend: &mut crate::KluSolver,
    options: SolverOptions,
) -> Result<(), SolverError> {
    backend.set_direct_factorization_division(
        options.factorization_division == DivisionPolicy::DirectDivision,
    );
    backend.set_direct_diagonal_division(options.diagonal_solve == DivisionPolicy::DirectDivision);
    backend.set_row_scaling_enabled(
        options.circuit_lu_row_scaling == CircuitLuRowScaling::AdaptiveExtremeRows,
    );
    // Both profiles rebuild a fresh factor whose element growth passes
    // 1/sqrt(eps) with maximum partial pivots. KLU's threshold pivoting
    // never checks that growth, and a factor carrying it solves a
    // well-conditioned system wrongly.
    backend.set_growth_retry_enabled(true);
    backend.set_pivot_tolerance(options.pivot_tolerance)?;
    backend.set_absolute_pivot_tolerance(options.absolute_pivot_tolerance)
}

fn prepare_klu_input<'a>(
    orientation: CircuitLuOrientation,
    csc: &'a SymbolicSparseColMat<usize>,
    residual_layout: &'a ResidualLayout,
    values: &'a [Value],
    oriented_values: &'a mut Vec<Value>,
    refresh_values: bool,
) -> (&'a [usize], &'a [usize], &'a [Value]) {
    match orientation {
        CircuitLuOrientation::Native => (csc.col_ptr(), csc.row_idx(), values),
        CircuitLuOrientation::AmesosRowCrs => {
            if refresh_values || oriented_values.len() != values.len() {
                oriented_values.resize(values.len(), 0.0);
                for (target, &source) in oriented_values.iter_mut().zip(&residual_layout.csc_idx) {
                    *target = values[source];
                }
            }
            (
                &residual_layout.row_ptr,
                &residual_layout.col_idx,
                oriented_values,
            )
        }
    }
}

/// `keep_nonzero_pivots` replays every nonzero stored pivot (a Newton solve,
/// which measures the reused pivots' growth itself); otherwise a pivot small
/// beside its column re-pivots.
fn apply_klu_numeric_action(
    backend: &mut crate::KluSolver,
    values: &[Value],
    action: KluNumericAction,
    robustness: CircuitLuRobustness,
    keep_nonzero_pivots: bool,
) -> Result<(), SolverError> {
    let refactored = |backend: &mut crate::KluSolver| {
        if keep_nonzero_pivots {
            backend.refactor_keeping_nonzero_pivots(values)
        } else {
            backend.refactor(values)
        }
    };
    match action {
        KluNumericAction::Reuse => Ok(()),
        KluNumericAction::Factor => backend.factor(values),
        // A values-only factorization that fails re-pivots, as ngspice
        // reorders when its values-only factorization fails (niiter.c). The
        // stored pivots fail either on a zero or tiny pivot or by overflowing
        // the elimination with their growth; both are this Jacobian's, and a
        // fresh pivot search factors it.
        KluNumericAction::Refactor => match refactored(backend) {
            Ok(()) => Ok(()),
            Err(SolverError::PivotGrowth | SolverError::Overflow)
                if robustness == CircuitLuRobustness::Enhanced =>
            {
                backend.factor(values)
            }
            Err(error) => Err(error),
        },
    }
}

/// Factor a Newton iterate with the ordinary factors: replay the pivots they
/// hold, or choose fresh ones when a search is due or those meet a zero or
/// overflow. Pivots that would let the elements grow to the factors' damage
/// are refused with `PivotGrowth`.
fn factor_newton_iterate(
    backend: &mut crate::KluSolver,
    values: &[Value],
    search_due: bool,
) -> Result<(), SolverError> {
    if backend.is_factored() && !search_due {
        match backend.refactor_keeping_nonzero_pivots(values) {
            Err(SolverError::PivotGrowth | SolverError::Overflow) => {}
            refactored => return refactored,
        }
    }
    match backend.factor_refusing_growth(values) {
        // Growth past the floating-point range is growth all the same.
        Err(SolverError::Overflow) => Err(SolverError::PivotGrowth),
        factored => factored,
    }
}

/// Whether a numeric action has left the backend other pivots than it found:
/// a search's, or none after a failure.
fn pivots_replaced(backend: &crate::KluSolver, action: KluNumericAction) -> bool {
    action != KluNumericAction::Reuse && !backend.replays_pivots()
}

/// What the factors that keep their pivots near the diagonal made of a system.
#[derive(Debug, Clone, Copy)]
enum OrdinaryPivots {
    /// The solution is theirs.
    Answered,
    /// Circuit LU cannot answer this system.
    Refused,
    /// Their pivots do not suit this Newton iterate. The solution holds their
    /// best candidate if its backward error is given.
    Unsuited(Option<BackwardError>),
}

impl BackwardError {
    #[inline]
    fn accepted(self) -> bool {
        ratio_accepted(self.acceptance_ratio)
    }
}

#[inline]
fn ratio_accepted(acceptance_ratio: Value) -> bool {
    acceptance_ratio <= 1.0
}

/// Set unknowns to exact zero when homogeneous equations prove they are zero.
///
/// Sparse LU can leave a sub-ulp remnant in an MNA correction constrained by
/// `a*x = 0`. Its componentwise error is one, however tiny that remnant is.
/// Propagate the exact constraint through equations such as `b*x + c*y = 0`:
/// once x is proven zero, y must also be zero. This covers chains of ideal
/// voltage sources without inferring anything from a candidate's magnitude.
///
/// Only finite nonzero coefficients and exact-zero right-hand sides take part.
/// Unseeded cycles and nonhomogeneous equations cannot prove a zero; the LU
/// remnants of an unexcited cycle are left to [`zero_lu_remnants`]. Callers
/// must still certify the complete original system after this projection.
fn canonicalize_real_homogeneous_zero_constraints(
    csc: &SymbolicSparseColMat<usize>,
    layout: &ResidualLayout,
    values: &[Value],
    rhs: &[Value],
    solution: &mut [Value],
    operation: RealSolveOp,
) -> bool {
    canonicalize_homogeneous_zero_constraints(
        csc,
        layout,
        values,
        rhs,
        solution,
        operation == RealSolveOp::Transpose,
    )
}

/// [`canonicalize_real_homogeneous_zero_constraints`] for a complex solve.
fn canonicalize_complex_homogeneous_zero_constraints(
    csc: &SymbolicSparseColMat<usize>,
    layout: &ResidualLayout,
    values: &[Complex64],
    rhs: &[Complex64],
    solution: &mut [Complex64],
    operation: ComplexSolveOp,
) -> bool {
    canonicalize_homogeneous_zero_constraints(
        csc,
        layout,
        values,
        rhs,
        solution,
        operation != ComplexSolveOp::Normal,
    )
}

/// The equations of a homogeneous zero projection: the rows of `values`,
/// read through `layout`, or its columns when `transposed`.
struct HomogeneousEquations<'a, T> {
    csc: &'a SymbolicSparseColMat<usize>,
    layout: &'a ResidualLayout,
    values: &'a [T],
    rhs: &'a [T],
    transposed: bool,
}

impl<T: RemnantScalar> HomogeneousEquations<'_, T> {
    /// Visit each nonzero coefficient of each equation whose right-hand side
    /// is exactly zero, as `(equation, unknown)`.
    fn visit_terms(&self, mut visit: impl FnMut(usize, usize)) {
        let (col_ptr, row_idx) = (self.csc.col_ptr(), self.csc.row_idx());
        let layout = self.layout;
        for (equation, &rhs) in self.rhs.iter().enumerate() {
            if rhs != T::ZERO {
                continue;
            }
            if self.transposed {
                let span = col_ptr[equation]..col_ptr[equation + 1];
                for (&unknown, &value) in row_idx[span.clone()].iter().zip(&self.values[span]) {
                    if value != T::ZERO {
                        visit(equation, unknown);
                    }
                }
            } else {
                for position in layout.row_ptr[equation]..layout.row_ptr[equation + 1] {
                    if self.values[layout.csc_idx[position]] != T::ZERO {
                        visit(equation, layout.col_idx[position]);
                    }
                }
            }
        }
    }
}

/// The homogeneous zero projection shared by the real and complex solves.
fn canonicalize_homogeneous_zero_constraints<T: RemnantScalar>(
    csc: &SymbolicSparseColMat<usize>,
    layout: &ResidualLayout,
    values: &[T],
    rhs: &[T],
    solution: &mut [T],
    transposed: bool,
) -> bool {
    let nrows = csc.nrows();
    let ncols = csc.ncols();
    if nrows != ncols
        || values.len() != csc.row_idx().len()
        || rhs.len() != nrows
        || solution.len() != ncols
        || values.iter().any(|value| !value.is_finite())
    {
        return false;
    }

    // Only a homogeneous equation can prove an unknown zero, so only those
    // equations' coefficients are visited: once to count each one's unknowns,
    // once more to build the dependency graph, and once when an unknown is
    // proven zero. XOR retains the identity of the remaining unknown when an
    // equation becomes a singleton. Without a homogeneous equation of a single
    // unknown nothing can be proven zero, and every backend-faithful solve
    // asks, so the graph is built only when one exists. What is proven is the
    // closure of the singleton rule, whatever order the terms come in.
    let mut remaining = vec![0usize; nrows];
    let mut unknown_xor = vec![0usize; nrows];
    // Each unknown's equations are a span of `dependent_equations`;
    // `dependent_start[unknown + 1]` counts them first.
    let mut dependent_start = vec![0usize; ncols + 1];
    let equations = HomogeneousEquations {
        csc,
        layout,
        values,
        rhs,
        transposed,
    };
    equations.visit_terms(|equation, unknown| {
        remaining[equation] += 1;
        unknown_xor[equation] ^= unknown;
        dependent_start[unknown + 1] += 1;
    });
    if !remaining.contains(&1) {
        return false;
    }
    for unknown in 0..ncols {
        dependent_start[unknown + 1] += dependent_start[unknown];
    }
    let mut dependent_equations = vec![0usize; dependent_start[ncols]];
    let mut next_dependent = dependent_start[..ncols].to_vec();
    equations.visit_terms(|equation, unknown| {
        dependent_equations[next_dependent[unknown]] = equation;
        next_dependent[unknown] += 1;
    });

    let mut proven_zero = vec![false; ncols];
    let mut pending = Vec::new();
    for equation in 0..nrows {
        if remaining[equation] == 1 {
            let unknown = unknown_xor[equation];
            if !proven_zero[unknown] {
                proven_zero[unknown] = true;
                pending.push(unknown);
            }
        }
    }
    let mut changed = false;
    let mut cursor = 0;
    while cursor < pending.len() {
        let unknown = pending[cursor];
        cursor += 1;
        if !solution[unknown].is_positive_zero() {
            solution[unknown] = T::ZERO;
            changed = true;
        }
        let dependents = dependent_start[unknown]..dependent_start[unknown + 1];
        for &equation in &dependent_equations[dependents] {
            remaining[equation] -= 1;
            unknown_xor[equation] ^= unknown;
            if remaining[equation] == 1 {
                let next = unknown_xor[equation];
                if !proven_zero[next] {
                    proven_zero[next] = true;
                    pending.push(next);
                }
            }
        }
    }
    changed
}

/// A scalar of a certified sparse solve, as [`zero_lu_remnants`] weighs it
/// and [`canonicalize_homogeneous_zero_constraints`] zeroes it.
trait RemnantScalar: Copy + PartialEq {
    /// Positive zero in every component.
    const ZERO: Self;

    /// The magnitude the componentwise backward-error check uses: `|x|`
    /// for a real scalar and `|re| + |im|` for a complex one.
    fn magnitude(self) -> Value;

    fn is_finite(self) -> bool;

    /// Bitwise [`Self::ZERO`]: a negative zero is not canonical.
    fn is_positive_zero(self) -> bool;
}

impl RemnantScalar for Value {
    const ZERO: Self = 0.0;

    #[inline]
    fn magnitude(self) -> Value {
        self.abs()
    }

    #[inline]
    fn is_finite(self) -> bool {
        Value::is_finite(self)
    }

    #[inline]
    fn is_positive_zero(self) -> bool {
        self.to_bits() == Self::ZERO.to_bits()
    }
}

impl RemnantScalar for Complex64 {
    const ZERO: Self = Complex64 { re: 0.0, im: 0.0 };

    #[inline]
    fn magnitude(self) -> Value {
        complex_abs1(self)
    }

    #[inline]
    fn is_finite(self) -> bool {
        complex_is_finite(self)
    }

    #[inline]
    fn is_positive_zero(self) -> bool {
        self.re.is_positive_zero() && self.im.is_positive_zero()
    }
}

/// A copy of `solution` with its LU rounding remnants set to zero, or `None`
/// when it has none. The equations are the rows of `values`, or its columns
/// when `transposed`.
///
/// A block of the circuit that no excitation reaches solves to exactly zero,
/// and LU can leave rounding remnants there (1e-33 beside unit-scale
/// unknowns). Each equation of the block has a zero right-hand side and only
/// remnants in it, so its componentwise error is one however small they are;
/// refinement cannot remove them (the correction is a remnant too), and the
/// homogeneous projections reach only an equation with one unknown, or a
/// chain from one: the block is a cycle, such as `x - y = 0, x + y = 0`.
///
/// A remnant is a coordinate negligible beside the solution's scale
/// (`256·eps·max|x|`) that no equation needs. An equation needs a coordinate
/// when it is open — it has a right-hand side, or a coordinate that is not
/// negligible or is needed itself — and the coordinate's term in it is above
/// one rounding of the equation's own magnitude `|b| + |A||x|`. So a small
/// coordinate an equation is made of is kept however small it is, with every
/// small coordinate it is made of in turn, while the equations of an
/// unexcited block, whose every coordinate is a remnant, need none of them.
/// Zeroing the remnants makes those equations hold exactly, and the caller
/// certifies the whole system again, so a projection that removed anything an
/// equation needed still fails.
///
/// The rule is the same for real and complex solves; a solve reaches it only
/// after its certificate has failed, so a solve that certifies is untouched.
fn zero_lu_remnants<T: RemnantScalar>(
    csc: &SymbolicSparseColMat<usize>,
    values: &[T],
    rhs: &[T],
    solution: &[T],
    transposed: bool,
) -> Option<Vec<T>> {
    let n = rhs.len();
    if csc.nrows() != n
        || csc.ncols() != n
        || solution.len() != n
        || values.len() != csc.row_idx().len()
    {
        return None;
    }
    let bound = solution
        .iter()
        .fold(0.0_f64, |scale, &value| scale.max(value.magnitude()))
        * 256.0
        * Value::EPSILON;
    let mut candidate: Vec<bool> = solution
        .iter()
        .map(|&value| value != T::ZERO && value.magnitude() <= bound)
        .collect();
    if !candidate.contains(&true) {
        return None;
    }

    // Each equation's terms `(unknown, |a|·|x|)`, the equations each unknown
    // appears in, and each equation's magnitude.
    let mut terms: Vec<Vec<(usize, Value)>> = vec![Vec::new(); n];
    let mut appears_in: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut magnitude: Vec<Value> = rhs.iter().map(|&value| value.magnitude()).collect();
    for col in 0..n {
        let span = csc.col_ptr()[col]..csc.col_ptr()[col + 1];
        for (&row, &value) in csc.row_idx()[span.clone()].iter().zip(&values[span]) {
            if value == T::ZERO {
                continue;
            }
            let (equation, unknown) = if transposed { (col, row) } else { (row, col) };
            let term = value.magnitude() * solution[unknown].magnitude();
            terms[equation].push((unknown, term));
            appears_in[unknown].push(equation);
            magnitude[equation] += term;
        }
    }

    let mut open: Vec<bool> = (0..n)
        .map(|equation| {
            rhs[equation] != T::ZERO
                || terms[equation]
                    .iter()
                    .any(|&(unknown, _)| solution[unknown] != T::ZERO && !candidate[unknown])
        })
        .collect();
    let mut pending: Vec<usize> = (0..n).filter(|&equation| open[equation]).collect();
    while let Some(equation) = pending.pop() {
        for &(unknown, term) in &terms[equation] {
            if candidate[unknown] && term > Value::EPSILON * magnitude[equation] {
                candidate[unknown] = false;
                for &other in &appears_in[unknown] {
                    if !open[other] {
                        open[other] = true;
                        pending.push(other);
                    }
                }
            }
        }
    }

    let mut projected = solution.to_vec();
    let mut changed = false;
    for (value, &remnant) in projected.iter_mut().zip(&candidate) {
        if remnant {
            *value = T::ZERO;
            changed = true;
        }
    }
    changed.then_some(projected)
}

/// [`zero_lu_remnants`] for a real solve.
fn zero_real_lu_remnants(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Value],
    rhs: &[Value],
    solution: &[Value],
    operation: RealSolveOp,
) -> Option<Vec<Value>> {
    zero_lu_remnants(
        csc,
        values,
        rhs,
        solution,
        operation == RealSolveOp::Transpose,
    )
}

/// Compute componentwise backward error in the supplied coordinates.
///
/// The denominator `|b| + |A| |x|` makes the check unit- and scale-invariant.
/// Consequently, checking `D_r*A*D_c`, `y`, and `D_r*b` is mathematically
/// identical to checking the original system with `x = D_c*y`, while avoiding
/// overflow when valid original-coordinate terms approach `f64::MAX`.
/// Rows whose entire signal is near underflow use a safe denominator floor.
/// Unlike LAPACK's forward-error estimator, this solve-acceptance check does
/// not add the floor to the numerator: doing so turns an unavoidable single
/// subnormal rounding bit into an order-one error and rejects otherwise exact
/// sparse solves (notably the inactive tail of a large RC ladder).
/// `residual` is retained as `b - A*x` for iterative refinement.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn componentwise_backward_error(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    residual: &mut Vec<Value>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: RealSolveOp,
) -> Result<BackwardError, SolverError> {
    componentwise_backward_error_impl(
        None,
        csc,
        None,
        values,
        solution,
        rhs,
        None,
        residual,
        denominator,
        compensation,
        row_nnz,
        operation,
    )
}

#[allow(clippy::too_many_arguments)]
fn componentwise_backward_error_with_layout(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    residual: &mut Vec<Value>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: RealSolveOp,
) -> Result<BackwardError, SolverError> {
    componentwise_backward_error_with_layout_and_floors(
        csc,
        residual_layout,
        values,
        solution,
        rhs,
        None,
        residual,
        denominator,
        compensation,
        row_nnz,
        operation,
    )
}

#[allow(clippy::too_many_arguments)]
fn componentwise_backward_error_with_layout_and_floors(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Value>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: RealSolveOp,
) -> Result<BackwardError, SolverError> {
    componentwise_backward_error_impl(
        None,
        csc,
        Some(residual_layout),
        values,
        solution,
        rhs,
        denominator_floor,
        residual,
        denominator,
        compensation,
        row_nnz,
        operation,
    )
}

#[allow(clippy::too_many_arguments)]
fn componentwise_backward_error_impl(
    team: Option<&crate::SharedTeam>,
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: Option<&ResidualLayout>,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Value>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: RealSolveOp,
) -> Result<BackwardError, SolverError> {
    if let Some(floor) = denominator_floor
        && (operation != RealSolveOp::Normal
            || floor.len() != rhs.len()
            || floor.iter().any(|value| !value.is_finite() || *value < 0.0))
    {
        return Err(SolverError::InvalidCircuit(
            "Real backward-error denominator floors require a normal solve and must match the RHS with finite non-negative values"
                .to_string(),
        ));
    }
    let fast = fast_componentwise_backward_error(
        team,
        csc,
        residual_layout,
        values,
        solution,
        rhs,
        denominator_floor,
        residual,
        denominator,
        row_nnz,
        operation,
    )?;
    if fast.accepted() {
        return Ok(fast);
    }
    compensated_componentwise_backward_error(
        csc,
        residual_layout,
        values,
        solution,
        rhs,
        denominator_floor,
        residual,
        denominator,
        compensation,
        row_nnz,
        operation,
    )
}

/// `b - (A + A_lo)*x`, where `A_lo` holds the rounding remainders of the
/// stamped sums: the residual of the system as it was stamped, not as its
/// values were rounded. Each product is split exactly by a fused
/// multiply-add and the sums are compensated, as in Ogita, Rump and Oishi's
/// Dot2, so the residual is as accurate as if formed in twice the working
/// precision. Returns false when a residual is not finite.
#[allow(clippy::too_many_arguments)]
fn stamped_system_residual(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    values_lo: &[Value],
    solution: &[Value],
    rhs: &[Value],
    residual: &mut Vec<Value>,
    operation: RealSolveOp,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("fma") {
        // SAFETY: the processor has FMA, the one requirement of the call.
        return unsafe {
            stamped_system_residual_fma(
                csc,
                residual_layout,
                values,
                values_lo,
                solution,
                rhs,
                residual,
                operation,
            )
        };
    }
    stamped_system_residual_impl(
        csc,
        residual_layout,
        values,
        values_lo,
        solution,
        rhs,
        residual,
        operation,
    )
}

/// [`stamped_system_residual_impl`] compiled with fused multiply-add instructions. Without them
/// each `mul_add` calls the C library, which rounds the same.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
#[allow(clippy::too_many_arguments)]
fn stamped_system_residual_fma(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    values_lo: &[Value],
    solution: &[Value],
    rhs: &[Value],
    residual: &mut Vec<Value>,
    operation: RealSolveOp,
) -> bool {
    stamped_system_residual_impl(
        csc,
        residual_layout,
        values,
        values_lo,
        solution,
        rhs,
        residual,
        operation,
    )
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn stamped_system_residual_impl(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    values_lo: &[Value],
    solution: &[Value],
    rhs: &[Value],
    residual: &mut Vec<Value>,
    operation: RealSolveOp,
) -> bool {
    #[inline]
    fn subtract_term(sum: &mut Value, tail: &mut Value, value: Value, lo: Value, x: Value) {
        let product = -(value * x);
        let product_error = (-value).mul_add(x, -product) - lo * x;
        let total = *sum + product;
        let virtual_addend = total - *sum;
        *tail += (*sum - (total - virtual_addend)) + (product - virtual_addend) + product_error;
        *sum = total;
    }

    residual.clear();
    residual.extend_from_slice(rhs);
    match operation {
        RealSolveOp::Normal => {
            for (row, residual) in residual.iter_mut().enumerate() {
                let (mut sum, mut tail) = (*residual, 0.0);
                for position in residual_layout.row_ptr[row]..residual_layout.row_ptr[row + 1] {
                    let index = residual_layout.csc_idx[position];
                    let x = solution[residual_layout.col_idx[position]];
                    subtract_term(&mut sum, &mut tail, values[index], values_lo[index], x);
                }
                *residual = sum + tail;
            }
        }
        RealSolveOp::Transpose => {
            let (col_ptr, row_idx) = (csc.col_ptr(), csc.row_idx());
            for (col, residual) in residual.iter_mut().enumerate() {
                let (mut sum, mut tail) = (*residual, 0.0);
                for index in col_ptr[col]..col_ptr[col + 1] {
                    let x = solution[row_idx[index]];
                    subtract_term(&mut sum, &mut tail, values[index], values_lo[index], x);
                }
                *residual = sum + tail;
            }
        }
    }
    residual.iter().all(|value| value.is_finite())
}

/// `|A|*|x| + |b|`, equation by equation, for the system
/// [`stamped_system_residual`] measures: the magnitudes against which the
/// residual of each equation is judged.
fn stamped_system_scale(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    scale: &mut Vec<Value>,
    operation: RealSolveOp,
) {
    scale.clear();
    scale.extend(rhs.iter().map(|value| value.abs()));
    match operation {
        RealSolveOp::Normal => {
            for (row, scale) in scale.iter_mut().enumerate() {
                for position in residual_layout.row_ptr[row]..residual_layout.row_ptr[row + 1] {
                    let x = solution[residual_layout.col_idx[position]];
                    *scale += values[residual_layout.csc_idx[position]].abs() * x.abs();
                }
            }
        }
        RealSolveOp::Transpose => {
            let (col_ptr, row_idx) = (csc.col_ptr(), csc.row_idx());
            for (col, scale) in scale.iter_mut().enumerate() {
                for index in col_ptr[col]..col_ptr[col + 1] {
                    *scale += values[index].abs() * solution[row_idx[index]].abs();
                }
            }
        }
    }
}

/// The least correction that says anything of an answer.
///
/// A residual is formed in twice the working precision only while the low
/// halves of its products are normal numbers. Below this they are not, and
/// what is left of the residual is the fixed step between the smallest
/// numbers: an inductor's current that has died away for hundreds of time
/// constants is corrected by as much as it reads, over and over.
const LEAST_CORRECTION: Value = Value::MIN_POSITIVE / Value::EPSILON;
const MAX_CANCELLATION_STEPS: usize = 30;

/// The corrections successive refinements gave the unknowns of one answer.
///
/// They bound the error only where they shrink, as the terms of a geometric
/// series do. A pivot that came out too large by a factor of a million
/// answers a millionth of the voltage and corrects it by as little every
/// time, so an unknown whose correction never halved, the first one against
/// the answer itself, is infinitely far from settled. Comparing a later one
/// against the answer would not do: a few useless corrections add up to
/// several times the next. One below [`LEAST_CORRECTION`] counts as shrunk.
struct CorrectionTrail {
    /// The unrefined answer and every correction since, kept or undone.
    position: Vec<Value>,
    /// The magnitude of the last correction, at first of the answer itself.
    last: Vec<Value>,
    /// Whether a correction was at most half the one before it, or rounding.
    shrank: Vec<bool>,
}

impl CorrectionTrail {
    fn from_unrefined(solution: &[Value]) -> Self {
        Self {
            position: solution.to_vec(),
            last: solution.iter().map(|value| value.abs()).collect(),
            shrank: vec![false; solution.len()],
        }
    }

    /// Take the next correction, and say whether it was the first to shrink
    /// for some unknown.
    fn follow(&mut self, correction: &[Value]) -> bool {
        let mut another_shrank = false;
        for (((position, last), shrank), delta) in self
            .position
            .iter_mut()
            .zip(&mut self.last)
            .zip(&mut self.shrank)
            .zip(correction)
        {
            if !*shrank && delta.abs() <= (0.5 * *last).max(LEAST_CORRECTION) {
                *shrank = true;
                another_shrank = true;
            }
            *last = delta.abs();
            *position += delta;
        }
        another_shrank
    }

    /// Leave in `unsettled` how far each unknown of the returned `solution`
    /// lies from where the corrections take it: empty where that is rounding.
    /// `correct` solves for the correction of the answer it is given.
    ///
    /// A voltage that is zero but for rounding is corrected by as much as it
    /// reads and by far less the next time, so the corrections are followed
    /// for as long as each is the first to shrink for some unknown.
    fn measure(
        mut self,
        solution: &[Value],
        mut correct: impl FnMut(&[Value], &mut Vec<Value>) -> bool,
        unsettled: &mut Vec<Value>,
    ) {
        unsettled.clear();
        let mut correction = Vec::with_capacity(solution.len());
        while self.shrank.contains(&false) {
            if !correct(&self.position, &mut correction)
                || !correction.iter().all(|value| value.is_finite())
            {
                unsettled.resize(solution.len(), Value::INFINITY);
                return;
            }
            if !self.follow(&correction) {
                break;
            }
        }
        unsettled.extend(
            self.position
                .iter()
                .zip(&self.last)
                .zip(&self.shrank)
                .zip(solution)
                .map(|(((position, last), shrank), value)| {
                    if *shrank {
                        last.max((position - value).abs())
                    } else {
                        Value::INFINITY
                    }
                }),
        );
        if unsettled
            .iter()
            .zip(solution)
            .all(|(moving, value)| *moving <= (Value::EPSILON * value.abs()).max(LEAST_CORRECTION))
        {
            unsettled.clear();
        }
    }
}

/// Iteratively refine a Circuit-LU solution whose factors lost digits to
/// cancellation (see [`crate::KluSolver::pivots_lost_digits`]).
///
/// Each step solves the same factors against [`stamped_system_residual`].
/// Refinement stops once the largest componentwise correction reaches the
/// rounding unit or fails to halve; a step that makes it grow is undone.
///
/// A step is also undone when it raises the stamped residual beyond
/// rounding. A step maps the residual `r` to `(I - A*M^-1)*r`, where `M` is
/// the factored matrix, so the residual shrinks when the factors are fit to
/// refine the system. Factors that lost too many digits are not, and their
/// corrections can still pass the componentwise test: each correction
/// swamps the entry it is added to, so the ratio stays near one instead of
/// growing.
///
/// Each equation's residual is divided by its magnitudes `|A|*|x| + |b|` at
/// the unrefined solution, and a step may raise the largest of these ratios
/// by at most the rounding unit: rounding a solution to working precision
/// moves each ratio by up to half of it. The allowance keeps a step that
/// corrects a cancelled equation, whose residual can lie far below the
/// rounding of the others. The fixed magnitudes refuse a step that stays
/// backward stable only by inflating the solution. Returns the steps kept
/// and the last componentwise correction, and leaves in `unsettled` what
/// [`CorrectionTrail::measure`] finds of the answer it stopped at: empty once
/// the corrections reached the rounding unit.
#[allow(clippy::too_many_arguments)]
fn refine_cancelled_solution(
    backend: &mut crate::KluSolver,
    backend_operation: RealSolveOp,
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    values_lo: &[Value],
    rhs: &[Value],
    solution: &mut [Value],
    residual: &mut Vec<Value>,
    correction: &mut Vec<Value>,
    previous: &mut Vec<Value>,
    scale: &mut Vec<Value>,
    unsettled: &mut Vec<Value>,
    operation: RealSolveOp,
) -> (usize, Value) {
    const MIN_IMPROVEMENT_FACTOR: Value = 0.5;
    stamped_system_scale(
        csc,
        residual_layout,
        values,
        solution,
        rhs,
        scale,
        operation,
    );
    let scaled_residual = |solution: &[Value], residual: &mut Vec<Value>| {
        stamped_system_residual(
            csc,
            residual_layout,
            values,
            values_lo,
            solution,
            rhs,
            residual,
            operation,
        )
        .then(|| {
            residual
                .iter()
                .zip(scale.iter())
                .fold(0.0, |largest: Value, (value, scale)| {
                    largest.max(value.abs() / scale.max(Value::MIN_POSITIVE))
                })
        })
    };
    unsettled.clear();
    let Some(mut kept_residual) = scaled_residual(solution, residual) else {
        unsettled.resize(solution.len(), Value::INFINITY);
        return (0, Value::INFINITY);
    };
    let mut trail = CorrectionTrail::from_unrefined(solution);
    let mut last = Value::INFINITY;
    let mut steps = 0;
    while steps < MAX_CANCELLATION_STEPS {
        let solved = match backend_operation {
            RealSolveOp::Normal => backend.solve(residual, correction),
            RealSolveOp::Transpose => backend.solve_transpose(residual, correction),
        };
        if solved.is_err() || !correction.iter().all(|value| value.is_finite()) {
            unsettled.resize(solution.len(), Value::INFINITY);
            return (steps, last);
        }
        trail.follow(correction);
        previous.clear();
        previous.extend_from_slice(solution);
        let mut relative: Value = 0.0;
        for (value, &delta) in solution.iter_mut().zip(correction.iter()) {
            *value += delta;
            if delta.abs() > LEAST_CORRECTION && *value != 0.0 {
                relative = relative.max((delta / *value).abs());
            }
        }
        if !relative.is_finite() || relative >= last {
            solution.copy_from_slice(previous);
            break;
        }
        match scaled_residual(solution, residual) {
            Some(refined) if refined <= kept_residual + Value::EPSILON => kept_residual = refined,
            _ => {
                solution.copy_from_slice(previous);
                break;
            }
        }
        steps += 1;
        let improved = relative < MIN_IMPROVEMENT_FACTOR * last;
        last = relative;
        if relative <= Value::EPSILON {
            return (steps, last);
        }
        if !improved {
            break;
        }
    }
    trail.measure(
        solution,
        |answer, correction| {
            scaled_residual(answer, residual).is_some()
                && match backend_operation {
                    RealSolveOp::Normal => backend.solve(residual, correction),
                    RealSolveOp::Transpose => backend.solve_transpose(residual, correction),
                }
                .is_ok()
        },
        unsettled,
    );
    (steps, last)
}

/// Leave in `unsettled` how far `solution`, an answer returned as `backend`'s
/// factors gave it, lies from the stamps' exact sums. See
/// [`CorrectionTrail::measure`].
#[allow(clippy::too_many_arguments)]
fn measure_unrefined_solution(
    backend: &mut crate::KluSolver,
    backend_operation: RealSolveOp,
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    values_lo: &[Value],
    rhs: &[Value],
    solution: &[Value],
    residual: &mut Vec<Value>,
    unsettled: &mut Vec<Value>,
    operation: RealSolveOp,
) {
    CorrectionTrail::from_unrefined(solution).measure(
        solution,
        |answer, correction| {
            stamped_system_residual(
                csc,
                residual_layout,
                values,
                values_lo,
                answer,
                rhs,
                residual,
                operation,
            ) && match backend_operation {
                RealSolveOp::Normal => backend.solve(residual, correction),
                RealSolveOp::Transpose => backend.solve_transpose(residual, correction),
            }
            .is_ok()
        },
        unsettled,
    );
}

/// One real linear system, as the certificate and the refinement read it.
#[derive(Clone, Copy)]
struct RealSystem<'a> {
    csc: &'a SymbolicSparseColMat<usize>,
    /// Every entry of the matrix, for the certificate.
    residual_layout: &'a ResidualLayout,
    /// At least the entries that are not zero, for the refinement.
    nonzero_layout: &'a ResidualLayout,
    values: &'a [Value],
    values_lo: &'a [Value],
    rhs: &'a [Value],
    operation: RealSolveOp,
}

/// The retained buffers of a system's certificate and refinement. After
/// [`RealSystem::backward_error`], `residual` holds `b - A*x`.
struct RefinementScratch<'a> {
    residual: &'a mut Vec<Value>,
    gross: &'a mut Vec<Value>,
    compensation: &'a mut Vec<Value>,
    row_nnz: &'a mut Vec<usize>,
    correction: &'a mut Vec<Value>,
}

impl RealSystem<'_> {
    fn backward_error(
        &self,
        solution: &[Value],
        scratch: &mut RefinementScratch<'_>,
    ) -> Result<BackwardError, SolverError> {
        componentwise_backward_error_with_layout(
            self.csc,
            self.residual_layout,
            self.values,
            solution,
            self.rhs,
            scratch.residual,
            scratch.gross,
            scratch.compensation,
            scratch.row_nnz,
            self.operation,
        )
    }

    /// Solve the system with fresh factors of its values and refine the
    /// answer: `solution` is then the best candidate they give, and its
    /// backward error is returned. `None` when they give no finite candidate.
    /// `unsettled` says how far they left that candidate from settled, as it
    /// does in [`refine_cancelled_solution`].
    fn solve_with_fresh_factors(
        &self,
        backend: &mut crate::KluSolver,
        solution: &mut Vec<Value>,
        unsettled: &mut Vec<Value>,
        scratch: &mut RefinementScratch<'_>,
    ) -> Option<BackwardError> {
        unsettled.clear();
        backend.solve(self.rhs, solution).ok()?;
        if backend.fresh_pivots_lost_digits() {
            refine_cancelled_solution(
                backend,
                self.operation,
                self.csc,
                self.nonzero_layout,
                self.values,
                self.values_lo,
                self.rhs,
                solution,
                scratch.residual,
                scratch.correction,
                scratch.gross,
                scratch.compensation,
                unsettled,
                self.operation,
            );
        }
        let error = self.backward_error(solution, scratch).ok()?;
        if error.accepted() {
            return Some(error);
        }
        let error = self.refine_with_fresh_factors(backend, solution, error, scratch);
        if !error.accepted()
            && canonicalize_real_homogeneous_zero_constraints(
                self.csc,
                self.residual_layout,
                self.values,
                self.rhs,
                solution,
                self.operation,
            )
        {
            return self.backward_error(solution, scratch).ok();
        }
        Some(error)
    }

    /// Refine a candidate whose backward error is `error` and whose residual
    /// is in `scratch` with the factors that produced it, for as long as each
    /// step halves the certificate's ratio: a step costs a small part of the
    /// factorization. Leaves the best iterate and returns its backward error.
    fn refine_with_fresh_factors(
        &self,
        backend: &mut crate::KluSolver,
        solution: &mut [Value],
        mut error: BackwardError,
        scratch: &mut RefinementScratch<'_>,
    ) -> BackwardError {
        const MIN_IMPROVEMENT_FACTOR: Value = 0.5;
        loop {
            if backend.solve(scratch.residual, scratch.correction).is_err() {
                return error;
            }
            // `correction` turns into the refined iterate and `solution`
            // keeps the one before, which stands if the step is no better.
            for (refined, &value) in scratch.correction.iter_mut().zip(solution.iter()) {
                *refined += value;
            }
            let correction = std::mem::take(scratch.correction);
            let refined = self.backward_error(&correction, scratch);
            *scratch.correction = correction;
            let Ok(refined) = refined else {
                return error;
            };
            let improvement = refined.acceptance_ratio / error.acceptance_ratio;
            // Not-a-number improves nothing.
            if improvement.is_nan() || improvement >= 1.0 {
                return error;
            }
            solution.copy_from_slice(scratch.correction);
            error = refined;
            if error.accepted() || improvement > MIN_IMPROVEMENT_FACTOR {
                return error;
            }
        }
    }
}

/// Fast, rigorously bounded first-pass residual. The ordinary accumulation is
/// accepted only when its rounding-error upper bound still fits inside the
/// shared backward-error tolerance; borderline systems fall through to the
/// double-double implementation below.
/// The equations `values * solution = rhs`, row by row.
struct NormalRows<'a> {
    layout: &'a ResidualLayout,
    values: &'a [Value],
    solution: &'a [Value],
    rhs: &'a [Value],
    denominator_floor: Option<&'a [Value]>,
}

/// See [`NormalRows::plainly_accepted`].
const PLAINLY_WITHIN: Value = 59.0 * Value::EPSILON;

impl NormalRows<'_> {
    /// Whether [`Self::backward_error`] is sure to accept every row, by a
    /// bound that takes no division and no count of the nonzeros. It says
    /// nothing about rows it does not vouch for.
    ///
    /// A row of `n` nonzeros is accepted where its residual over its
    /// denominator, and `4*(n + 1)` rounding units for how both were formed,
    /// come to at most `64*(n + 1)` units. A residual within 59 units of its
    /// denominator leaves one to spare even at `n = 0`. A term that is not
    /// finite leaves a residual that is not, which is within nothing.
    fn plainly_accepted(&self) -> bool {
        let layout = self.layout;
        (layout.row_ptr.windows(2).zip(self.rhs)).all(|(row, &rhs)| {
            let own = row[0]..row[1];
            let (mut residual, mut denominator) = (rhs, rhs.abs());
            for (&index, &unknown) in (layout.csc_idx[own.clone()].iter()).zip(&layout.col_idx[own])
            {
                let term = self.values[index] * self.solution[unknown];
                residual -= term;
                denominator += term.abs();
            }
            denominator.is_finite() && residual.abs() <= PLAINLY_WITHIN * denominator
        })
    }

    /// The worst error of `rows`, whose residuals, denominators and counts of
    /// nonzeros the slices take.
    fn backward_error(
        &self,
        rows: std::ops::Range<usize>,
        residual: &mut [Value],
        denominator: &mut [Value],
        row_nnz: &mut [usize],
    ) -> Result<BackwardError, SolverError> {
        let layout = self.layout;
        let mut error: Value = 0.0;
        let mut acceptance_ratio: Value = 0.0;
        for (local, row) in rows.enumerate() {
            let rhs_value = self.rhs[row];
            if !rhs_value.is_finite() {
                return Err(SolverError::Overflow);
            }
            let mut row_residual = rhs_value;
            let mut row_denominator = rhs_value.abs();
            let mut nonzeros = 0usize;
            for position in layout.row_ptr[row]..layout.row_ptr[row + 1] {
                let value = self.values[layout.csc_idx[position]];
                let x = self.solution[layout.col_idx[position]];
                let term = value * x;
                let magnitude = value.abs() * x.abs();
                if !term.is_finite() || !magnitude.is_finite() {
                    return Err(SolverError::Overflow);
                }
                if value != 0.0 {
                    nonzeros = nonzeros.saturating_add(1);
                }
                row_residual -= term;
                row_denominator = (row_denominator + magnitude).min(Value::MAX);
            }
            residual[local] = row_residual;
            denominator[local] = row_denominator;
            row_nnz[local] = nonzeros;

            let safe1 = (nonzeros.saturating_add(1) as Value) * Value::MIN_POSITIVE;
            let residual_abs = row_residual.abs();
            if !residual_abs.is_finite() || !row_denominator.is_finite() {
                return Err(SolverError::Overflow);
            }
            let rounding_bound = 4.0 * (nonzeros.saturating_add(1) as Value) * Value::EPSILON;
            let scale = row_denominator.max(self.denominator_floor.map_or(0.0, |floor| floor[row]));
            let row_error = residual_abs / scale.max(safe1);
            let certified_error = row_error + rounding_bound;
            error = error.max(row_error);
            acceptance_ratio =
                acceptance_ratio.max(certified_error / backward_error_tolerance(nonzeros));
        }
        Ok(BackwardError {
            componentwise: error,
            acceptance_ratio,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn fast_componentwise_backward_error(
    team: Option<&crate::SharedTeam>,
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: Option<&ResidualLayout>,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Value>,
    denominator: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: RealSolveOp,
) -> Result<BackwardError, SolverError> {
    let nrows = csc.nrows();
    let ncols = csc.ncols();
    if values.len() != csc.row_idx().len() || solution.len() != ncols || rhs.len() != nrows {
        return Err(SolverError::InvalidCircuit(
            "Sparse backward-error dimension mismatch".to_string(),
        ));
    }

    if operation == RealSolveOp::Normal
        && let Some(layout) = residual_layout
    {
        if layout.row_ptr.len() != nrows + 1
            || layout.col_idx.len() != values.len()
            || layout.csc_idx.len() != values.len()
        {
            return Err(SolverError::InvalidCircuit(
                "Sparse residual layout dimension mismatch".to_string(),
            ));
        }
        residual.resize(nrows, 0.0);
        denominator.resize(nrows, 0.0);
        row_nnz.resize(nrows, 0);
        let rows = NormalRows {
            layout,
            values,
            solution,
            rhs,
            denominator_floor,
        };
        let Some(team) = team.filter(|_| layout.batches.len() > 2) else {
            return rows.backward_error(0..nrows, residual, denominator, row_nnz);
        };
        let mut nonzeros = row_nnz.as_mut_slice();
        let mut batches: Vec<_> = (layout.split(residual).zip(layout.split(denominator)))
            .map(|((rows, residual), (_, denominator))| {
                let (own, rest) = std::mem::take(&mut nonzeros).split_at_mut(rows.len());
                nonzeros = rest;
                let unknown = Err(SolverError::Overflow);
                (rows, residual, denominator, own, unknown)
            })
            .collect();
        team.lock().for_each_mut(
            &mut batches,
            |_, (range, residual, denominator, nonzeros, outcome)| {
                *outcome = rows.backward_error(range.clone(), residual, denominator, nonzeros);
            },
        );
        let mut worst = BackwardError {
            componentwise: 0.0,
            acceptance_ratio: 0.0,
        };
        for (.., outcome) in batches {
            let batch = outcome?;
            worst.componentwise = worst.componentwise.max(batch.componentwise);
            worst.acceptance_ratio = worst.acceptance_ratio.max(batch.acceptance_ratio);
        }
        return Ok(worst);
    }

    residual.resize(nrows, 0.0);
    denominator.resize(nrows, 0.0);
    row_nnz.resize(nrows, 0);
    row_nnz.fill(0);
    for row in 0..nrows {
        if !rhs[row].is_finite() {
            return Err(SolverError::Overflow);
        }
        residual[row] = rhs[row];
        denominator[row] = rhs[row].abs();
    }

    let col_ptr = csc.col_ptr();
    let row_idx = csc.row_idx();
    for col in 0..ncols {
        for idx in col_ptr[col]..col_ptr[col + 1] {
            let value = values[idx];
            let original_row = row_idx[idx];
            let (equation, x_index) = match operation {
                RealSolveOp::Normal => (original_row, col),
                RealSolveOp::Transpose => (col, original_row),
            };
            let x = solution[x_index];
            let term = value * x;
            let magnitude = value.abs() * x.abs();
            if !term.is_finite() || !magnitude.is_finite() {
                return Err(SolverError::Overflow);
            }
            if value != 0.0 {
                row_nnz[equation] = row_nnz[equation].saturating_add(1);
            }
            residual[equation] -= term;
            denominator[equation] = (denominator[equation] + magnitude).min(Value::MAX);
        }
    }

    let mut error: Value = 0.0;
    let mut acceptance_ratio: Value = 0.0;
    for row in 0..nrows {
        let safe1 = (row_nnz[row].saturating_add(1) as Value) * Value::MIN_POSITIVE;
        let residual_abs = residual[row].abs();
        let scale = denominator[row].max(denominator_floor.map_or(0.0, |floor| floor[row]));
        if !residual_abs.is_finite() || !scale.is_finite() {
            return Err(SolverError::Overflow);
        }
        let rounding_bound = 4.0 * (row_nnz[row].saturating_add(1) as Value) * Value::EPSILON;
        let row_error = residual_abs / scale.max(safe1);
        let certified_error = row_error + rounding_bound;
        error = error.max(row_error);
        acceptance_ratio =
            acceptance_ratio.max(certified_error / backward_error_tolerance(row_nnz[row]));
    }
    Ok(BackwardError {
        componentwise: error,
        acceptance_ratio,
    })
}

/// [`fast_componentwise_backward_error`]'s acceptance ratio for each of a
/// block of `rhs_count` solutions of one matrix, in one pass over the
/// matrix. `acceptance_ratio[k]` is, bit for bit, the ratio that function
/// returns for column `k` alone: each column's residual and denominator take
/// the same expressions over an equation's nonzeros, in the same order. A
/// column that function refuses with an overflow, and every column when the
/// dimensions disagree, holds infinity instead, so a column whose ratio is
/// accepted is one the single-column check accepts on its first pass.
///
/// The single-column check refuses an overflowing term at once; here only an
/// equation's finished residual is tested. A product's magnitude is the
/// product of the magnitudes, so a term that is not finite has a magnitude
/// that is not finite, and a residual that subtracts it, or that starts from
/// a right-hand side that is not finite, never becomes finite again.
#[allow(clippy::too_many_arguments)]
fn fast_componentwise_acceptance_block(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: &ResidualLayout,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    rhs_count: usize,
    interleaved: &mut Vec<Value>,
    sums: &mut Vec<Value>,
    acceptance_ratio: &mut Vec<Value>,
    operation: RealSolveOp,
) {
    let n = csc.nrows();
    acceptance_ratio.clear();
    acceptance_ratio.resize(rhs_count, Value::INFINITY);
    if csc.ncols() != n
        || n.checked_mul(rhs_count) != Some(rhs.len())
        || solution.len() != rhs.len()
        || values.len() != csc.row_idx().len()
        || residual_layout.row_ptr.len() != n + 1
        || residual_layout.col_idx.len() != values.len()
        || residual_layout.csc_idx.len() != values.len()
    {
        return;
    }
    acceptance_ratio.fill(0.0);
    if n == 0 {
        return;
    }
    // Each unknown's values across the block, side by side.
    interleaved.clear();
    interleaved.resize(rhs.len(), 0.0);
    for (column, x) in solution.chunks_exact(n).enumerate() {
        for (unknown, &value) in x.iter().enumerate() {
            interleaved[unknown * rhs_count + column] = value;
        }
    }
    sums.clear();
    sums.resize(2 * rhs_count, 0.0);
    let (residuals, denominators) = sums.split_at_mut(rhs_count);
    let (col_ptr, row_idx) = (csc.col_ptr(), csc.row_idx());
    for equation in 0..n {
        // The normal check walks a layout row in ascending column order, the
        // transposed one a CSC column, as the single-column check does.
        let span = match operation {
            RealSolveOp::Normal => {
                residual_layout.row_ptr[equation]..residual_layout.row_ptr[equation + 1]
            }
            RealSolveOp::Transpose => col_ptr[equation]..col_ptr[equation + 1],
        };
        for (column, (residual, denominator)) in residuals
            .iter_mut()
            .zip(denominators.iter_mut())
            .enumerate()
        {
            let rhs_value = rhs[column * n + equation];
            *residual = rhs_value;
            *denominator = rhs_value.abs();
        }
        let mut nonzeros = 0usize;
        for position in span {
            let (index, unknown) = match operation {
                RealSolveOp::Normal => (
                    residual_layout.csc_idx[position],
                    residual_layout.col_idx[position],
                ),
                RealSolveOp::Transpose => (position, row_idx[position]),
            };
            let value = values[index];
            if value != 0.0 {
                nonzeros = nonzeros.saturating_add(1);
            }
            let x = &interleaved[unknown * rhs_count..(unknown + 1) * rhs_count];
            for ((residual, denominator), &x) in
                residuals.iter_mut().zip(denominators.iter_mut()).zip(x)
            {
                let term = value * x;
                let magnitude = value.abs() * x.abs();
                *residual -= term;
                *denominator = (*denominator + magnitude).min(Value::MAX);
            }
        }
        let safe1 = (nonzeros.saturating_add(1) as Value) * Value::MIN_POSITIVE;
        let rounding_bound = 4.0 * (nonzeros.saturating_add(1) as Value) * Value::EPSILON;
        let tolerance = backward_error_tolerance(nonzeros);
        for ((ratio, &residual), &denominator) in acceptance_ratio
            .iter_mut()
            .zip(residuals.iter())
            .zip(denominators.iter())
        {
            let residual_abs = residual.abs();
            if !residual_abs.is_finite() || !denominator.is_finite() {
                *ratio = Value::INFINITY;
                continue;
            }
            let scale = denominator.max(0.0);
            let row_error = residual_abs / scale.max(safe1);
            let certified_error = row_error + rounding_bound;
            *ratio = ratio.max(certified_error / tolerance);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compensated_componentwise_backward_error(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: Option<&ResidualLayout>,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Value>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: RealSolveOp,
) -> Result<BackwardError, SolverError> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("fma") {
        // SAFETY: the processor has FMA, the one requirement of the call.
        return unsafe {
            compensated_componentwise_backward_error_fma(
                csc,
                residual_layout,
                values,
                solution,
                rhs,
                denominator_floor,
                residual,
                denominator,
                compensation,
                row_nnz,
                operation,
            )
        };
    }
    compensated_componentwise_backward_error_impl(
        csc,
        residual_layout,
        values,
        solution,
        rhs,
        denominator_floor,
        residual,
        denominator,
        compensation,
        row_nnz,
        operation,
    )
}

/// [`compensated_componentwise_backward_error_impl`] compiled with fused multiply-add instructions. Without them
/// each `mul_add` calls the C library, which rounds the same.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
#[allow(clippy::too_many_arguments)]
fn compensated_componentwise_backward_error_fma(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: Option<&ResidualLayout>,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Value>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: RealSolveOp,
) -> Result<BackwardError, SolverError> {
    compensated_componentwise_backward_error_impl(
        csc,
        residual_layout,
        values,
        solution,
        rhs,
        denominator_floor,
        residual,
        denominator,
        compensation,
        row_nnz,
        operation,
    )
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn compensated_componentwise_backward_error_impl(
    csc: &SymbolicSparseColMat<usize>,
    residual_layout: Option<&ResidualLayout>,
    values: &[Value],
    solution: &[Value],
    rhs: &[Value],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Value>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: RealSolveOp,
) -> Result<BackwardError, SolverError> {
    let nrows = csc.nrows();
    let ncols = csc.ncols();
    if operation == RealSolveOp::Normal
        && let Some(layout) = residual_layout
    {
        residual.resize(nrows, 0.0);
        denominator.resize(nrows, 0.0);
        compensation.resize(nrows, 0.0);
        row_nnz.resize(nrows, 0);
        let mut error: Value = 0.0;
        let mut acceptance_ratio: Value = 0.0;
        for row in 0..nrows {
            let mut row_residual = rhs[row];
            let mut row_denominator = rhs[row].abs();
            let mut row_compensation = 0.0;
            let mut nonzeros = 0usize;
            for position in layout.row_ptr[row]..layout.row_ptr[row + 1] {
                let value = values[layout.csc_idx[position]];
                let x = solution[layout.col_idx[position]];
                let term = value * x;
                let magnitude = value.abs() * x.abs();
                if !term.is_finite() || !magnitude.is_finite() {
                    return Err(SolverError::Overflow);
                }
                if value != 0.0 {
                    nonzeros = nonzeros.saturating_add(1);
                }
                let product_hi = -term;
                let product_lo = (-value).mul_add(x, -product_hi);
                let sum = row_residual + product_hi;
                let virtual_addend = sum - row_residual;
                let sum_error =
                    (row_residual - (sum - virtual_addend)) + (product_hi - virtual_addend);
                let tail = row_compensation + product_lo + sum_error;
                let refined = sum + tail;
                row_compensation = tail - (refined - sum);
                row_residual = refined;
                row_denominator = (row_denominator + magnitude).min(Value::MAX);
            }
            row_residual += row_compensation;
            residual[row] = row_residual;
            denominator[row] = row_denominator;
            compensation[row] = row_compensation;
            row_nnz[row] = nonzeros;

            let safe1 = (nonzeros.saturating_add(1) as Value) * Value::MIN_POSITIVE;
            let residual_abs = row_residual.abs();
            if !residual_abs.is_finite() || !row_denominator.is_finite() {
                return Err(SolverError::Overflow);
            }
            let scale = row_denominator.max(denominator_floor.map_or(0.0, |floor| floor[row]));
            let row_error = residual_abs / scale.max(safe1);
            error = error.max(row_error);
            acceptance_ratio = acceptance_ratio.max(row_error / backward_error_tolerance(nonzeros));
        }
        return Ok(BackwardError {
            componentwise: error,
            acceptance_ratio,
        });
    }

    residual.resize(nrows, 0.0);
    denominator.resize(nrows, 0.0);
    compensation.resize(nrows, 0.0);
    compensation.fill(0.0);
    row_nnz.resize(nrows, 0);
    row_nnz.fill(0);
    for row in 0..nrows {
        residual[row] = rhs[row];
        denominator[row] = rhs[row].abs();
    }
    let col_ptr = csc.col_ptr();
    let row_idx = csc.row_idx();
    for col in 0..ncols {
        for idx in col_ptr[col]..col_ptr[col + 1] {
            let value = values[idx];
            let original_row = row_idx[idx];
            let (equation, x_index) = match operation {
                RealSolveOp::Normal => (original_row, col),
                RealSolveOp::Transpose => (col, original_row),
            };
            let x = solution[x_index];
            let term = value * x;
            let magnitude = value.abs() * x.abs();
            if !term.is_finite() || !magnitude.is_finite() {
                return Err(SolverError::Overflow);
            }
            if value != 0.0 {
                row_nnz[equation] = row_nnz[equation].saturating_add(1);
            }
            let product_hi = -term;
            let product_lo = (-value).mul_add(x, -product_hi);
            let sum = residual[equation] + product_hi;
            let virtual_addend = sum - residual[equation];
            let sum_error =
                (residual[equation] - (sum - virtual_addend)) + (product_hi - virtual_addend);
            let tail = compensation[equation] + product_lo + sum_error;
            let refined = sum + tail;
            compensation[equation] = tail - (refined - sum);
            residual[equation] = refined;
            denominator[equation] = (denominator[equation] + magnitude).min(Value::MAX);
        }
    }
    let mut error: Value = 0.0;
    let mut acceptance_ratio: Value = 0.0;
    for row in 0..nrows {
        residual[row] += compensation[row];
        let safe1 = (row_nnz[row].saturating_add(1) as Value) * Value::MIN_POSITIVE;
        let residual_abs = residual[row].abs();
        let scale = denominator[row].max(denominator_floor.map_or(0.0, |floor| floor[row]));
        if !residual_abs.is_finite() || !scale.is_finite() {
            return Err(SolverError::Overflow);
        }
        let row_error = residual_abs / scale.max(safe1);
        error = error.max(row_error);
        acceptance_ratio = acceptance_ratio.max(row_error / backward_error_tolerance(row_nnz[row]));
    }
    Ok(BackwardError {
        componentwise: error,
        acceptance_ratio,
    })
}

/// `rhs - values * iterate`, every row accumulated as a double-double
/// expansion.
///
/// `values_lo` holds the stamps' rounding remainders while the matrix keeps
/// them: a residual of the rounded sums alone misses the conductance a large
/// diagonal rounded away, and Newton settles on that rounded circuit however
/// exactly it solves for each correction.
#[allow(clippy::too_many_arguments)]
fn fill_correction_rhs(
    team: &crate::SharedTeam,
    layout: &ResidualLayout,
    values: &[Value],
    values_lo: Option<&[Value]>,
    rhs: &[Value],
    iterate: &[Value],
    correction: &mut Vec<Value>,
) -> Result<(), SolverError> {
    let (nrows, ncols) = (layout.row_ptr.len() - 1, layout.ncols);
    if rhs.len() != nrows || iterate.len() != ncols {
        return Err(SolverError::InvalidCircuit(format!(
            "Correction system requires RHS/iterate dimensions {nrows} and {ncols}, got {} and {}",
            rhs.len(),
            iterate.len()
        )));
    }
    if rhs.iter().chain(iterate).any(|value| !value.is_finite()) {
        return Err(SolverError::Overflow);
    }

    let fill = |rows: std::ops::Range<usize>, correction: &mut [Value]| {
        let mut finite = true;
        for (row, correction) in rows.zip(correction) {
            let positions = layout.row_ptr[row]..layout.row_ptr[row + 1];
            let columns = &layout.col_idx[positions.clone()];
            let indices = &layout.csc_idx[positions];
            let (mut hi, mut lo) = (rhs[row], 0.0);
            for (&column, &index) in columns.iter().zip(indices) {
                let (value, x) = (values[index], iterate[column]);
                let product_hi = (-value) * x;
                let product_lo = (-value).mul_add(x, -product_hi);
                let sum = hi + product_hi;
                let virtual_addend = sum - hi;
                let sum_error = (hi - (sum - virtual_addend)) + (product_hi - virtual_addend);
                let tail = lo + product_lo + sum_error;
                hi = sum + tail;
                lo = tail - (hi - sum);
            }
            if let Some(values_lo) = values_lo {
                // Each remainder is below its sum's last bit, so its product
                // joins the low component directly.
                for (&column, &index) in columns.iter().zip(indices) {
                    let remainder = values_lo[index];
                    if remainder != 0.0 {
                        lo -= remainder * iterate[column];
                    }
                }
            }
            // A value that is not finite leaves a sum that is not.
            *correction = hi + lo;
            finite &= correction.is_finite();
        }
        finite
    };
    correction.resize(nrows, 0.0);
    let finite = if layout.batches.len() > 2 {
        let mut batches: Vec<_> = (layout.split(correction))
            .map(|(rows, correction)| (rows, correction, false))
            .collect();
        team.lock()
            .for_each_mut(&mut batches, |_, (rows, correction, finite)| {
                *finite = with_fused_multiply_add(|| fill(rows.clone(), correction));
            });
        batches.iter().all(|(.., finite)| *finite)
    } else {
        with_fused_multiply_add(|| fill(0..nrows, correction))
    };
    if finite {
        Ok(())
    } else {
        Err(SolverError::Overflow)
    }
}

impl StaticMatrix {
    /// Visit every row/column position in the frozen symbolic sparsity pattern.
    ///
    /// The traversal is deterministic CSC order and exposes no numeric matrix
    /// values. Circuit orchestration uses it to identify an elaborated solver
    /// topology without making a parameter-only change look structural.
    pub fn stored_positions(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        let column_offsets = self.csc.col_ptr();
        let row_indices = self.csc.row_idx();
        (0..self.ncols).flat_map(move |column| {
            row_indices[column_offsets[column]..column_offsets[column + 1]]
                .iter()
                .copied()
                .map(move |row| (row, column))
        })
    }

    /// Borrow each stored `(row, column, value)` in column order, including
    /// explicit zeros, without copying or equilibrating the coefficients.
    pub fn stored_entries(&self) -> impl Iterator<Item = (usize, usize, Value)> + '_ {
        self.stored_positions()
            .zip(&self.values)
            .map(|((row, column), &value)| (row, column, value))
    }

    /// Iterate a column's original coefficients in row order, including
    /// structural zeros. This borrows only the column's own CSC entries.
    pub fn column_entries(
        &self,
        column: usize,
    ) -> Result<impl ExactSizeIterator<Item = (usize, Value)> + Clone + '_, SolverError> {
        self.check_stamping_error()?;
        if column >= self.ncols {
            return Err(SolverError::InvalidCircuit(
                "Real column index is out of bounds".into(),
            ));
        }
        let span = self.csc.col_ptr()[column]..self.csc.col_ptr()[column + 1];
        Ok(self.csc.row_idx()[span.clone()]
            .iter()
            .copied()
            .zip(self.values[span].iter().copied()))
    }

    /// Iterate a row's original coefficients in column order, including
    /// structural zeros. Factorization does not replace these coefficients.
    pub fn row_entries(
        &self,
        row: usize,
    ) -> Result<impl ExactSizeIterator<Item = (usize, Value)> + Clone + '_, SolverError> {
        self.check_stamping_error()?;
        if row >= self.nrows {
            return Err(SolverError::InvalidCircuit(
                "Real row index is out of bounds".into(),
            ));
        }
        let layout = &self.residual_layout;
        Ok(
            (layout.row_ptr[row]..layout.row_ptr[row + 1]).map(|position| {
                (
                    layout.col_idx[position],
                    self.values[layout.csc_idx[position]],
                )
            }),
        )
    }

    /// Share large refactorizations of this matrix with `team`. Solutions do
    /// not depend on it.
    pub fn set_team(&mut self, team: crate::SharedTeam) {
        self.team = team;
    }

    /// The team this matrix shares its refactorizations with.
    pub fn team(&self) -> &crate::SharedTeam {
        &self.team
    }

    /// Create a zero-valued matrix with the same sparsity structure.
    ///
    /// This is used for residual probes that must stamp into an independent
    /// numeric workspace while preserving O(1) matrix-entry lookup.
    pub fn clone_structure(&self) -> Self {
        Self {
            nrows: self.nrows,
            ncols: self.ncols,
            csc: self.csc.clone(),
            residual_layout: self.residual_layout.clone(),
            values: vec![0.0; self.values.len()],
            values_lo: vec![0.0; self.values.len()],
            remainders: RemainderTracking::FirstAssembly,
            pattern_id: self.pattern_id,
            lu: None,
            klu: None,
            team: crate::SharedTeam::default(),
            partial_pivots: None,
            extended: None,
            klu_factored_values: Vec::new(),
            klu_voltage_drops: Vec::new(),
            klu_oriented_values: Vec::new(),
            solver_options: self.solver_options,
            steps_allowed: self.steps_allowed,
            probe_values: None,
            probe_values_lo: None,
            probe_rhs: None,
            residual_scratch: Vec::new(),
            residual_gross_scratch: Vec::new(),
            residual_compensation_scratch: Vec::new(),
            residual_row_nnz_scratch: Vec::new(),
            block_acceptance_scratch: Vec::new(),
            klu_correction_scratch: Vec::new(),
            unsettled_correction: Vec::new(),
            refined_from_rounded_sums: false,
            found_singular_system: false,
            holds_exact_sums: false,
            add_sequences: Default::default(),
            add_sequence: LIVE_ADD_SEQUENCE,
            assembly: 0,
            stamping_error: None,
            pivot_searches: 0,
            newton_certificate_misses: NewtonCertificateMisses::default(),
            phase_times: None,
        }
    }

    /// Run `f` against this matrix with zeroed scratch values and RHS swapped
    /// in, restoring the live values afterwards.
    ///
    /// Residual probes need to stamp a trial linearization without disturbing
    /// the in-flight Newton system. Since the structure, CSC lookup, and LU
    /// workspace are all valid for any values array, swapping the values
    /// buffer gives the probe a free matrix: no structure clones, no
    /// position-map rehash, and probe solves reuse the cached symbolic
    /// analysis and numeric workspace. (A subsequent live solve refactorizes
    /// from the restored values, so workspace sharing is safe.)
    pub fn with_probe_values<R>(&mut self, f: impl FnOnce(&mut Self, &mut [Value]) -> R) -> R {
        let mut scratch = self.probe_values.take().unwrap_or_default();
        scratch.resize(self.values.len(), 0.0);
        scratch.fill(0.0);
        let mut scratch_lo = self.probe_values_lo.take().unwrap_or_default();
        scratch_lo.resize(self.values.len(), 0.0);
        let tracked_remainders = self.tracks_remainders();
        scratch_lo.fill(0.0);
        let mut rhs = self.probe_rhs.take().unwrap_or_default();
        rhs.resize(self.nrows, 0.0);
        rhs.fill(0.0);

        std::mem::swap(&mut self.values, &mut scratch);
        std::mem::swap(&mut self.values_lo, &mut scratch_lo);
        // The probe assembles its zeroed values from the start.
        let outer_add_sequence = std::mem::replace(&mut self.add_sequence, PROBE_ADD_SEQUENCE);
        self.add_sequences[PROBE_ADD_SEQUENCE].cursor = 0;
        let outer_exact_sums = std::mem::replace(&mut self.holds_exact_sums, tracked_remainders);
        let mut guard = ProbeValuesGuard {
            matrix: self,
            saved_values: Some(scratch),
            saved_values_lo: Some(scratch_lo),
            tracked_remainders,
            outer_exact_sums,
            rhs: Some(rhs),
            outer_add_sequence,
        };
        let rhs = guard
            .rhs
            .as_mut()
            .expect("probe RHS is present for the guard lifetime");
        f(guard.matrix, rhs)
    }

    fn to_dense_real(&self) -> Vec<Vec<Value>> {
        let col_ptr = self.csc.col_ptr();
        let row_idx = self.csc.row_idx();
        let mut dense = vec![vec![0.0; self.ncols]; self.nrows];
        for col in 0..self.ncols {
            let span = col_ptr[col]..col_ptr[col + 1];
            for (&row, &value) in row_idx[span.clone()].iter().zip(&self.values[span]) {
                dense[row][col] = value;
            }
        }
        dense
    }

    /// Build static structure from triplets (called once during setup)
    pub fn from_triplets(
        nrows: usize,
        ncols: usize,
        triplets: &[(usize, usize, Value)],
    ) -> Result<Self, SolverError> {
        Self::from_triplets_with_options(nrows, ncols, triplets, SolverOptions::from_env())
    }

    /// Build a static matrix with an explicit backend policy.
    pub fn from_triplets_with_options(
        nrows: usize,
        ncols: usize,
        triplets: &[(usize, usize, Value)],
        solver_options: SolverOptions,
    ) -> Result<Self, SolverError> {
        if nrows == 0 || ncols == 0 {
            return Err(SolverError::InvalidCircuit("Empty matrix".to_string()));
        }
        if !solver_options.pivot_tolerance.is_finite()
            || solver_options.pivot_tolerance <= 0.0
            || solver_options.pivot_tolerance > 1.0
        {
            return Err(SolverError::InvalidCircuit(format!(
                "relative pivot tolerance must be finite and in (0, 1], got {}",
                solver_options.pivot_tolerance
            )));
        }
        if !solver_options.absolute_pivot_tolerance.is_finite()
            || solver_options.absolute_pivot_tolerance < 0.0
        {
            return Err(SolverError::InvalidCircuit(format!(
                "absolute pivot tolerance must be finite and non-negative, got {}",
                solver_options.absolute_pivot_tolerance
            )));
        }
        for (idx, &(row, col, value)) in triplets.iter().enumerate() {
            if row >= nrows || col >= ncols {
                return Err(SolverError::InvalidCircuit(format!(
                    "Triplet {} index out of bounds: ({}, {}) for matrix {}x{}",
                    idx, row, col, nrows, ncols
                )));
            }
            if !value.is_finite() {
                return Err(SolverError::Overflow);
            }
        }

        // Sort by (col, row) for CSC format
        let mut entries: Vec<(usize, usize, Value)> = triplets.to_vec();
        entries.sort_by_key(|&(r, c, _)| (c, r));

        // Coalesce directly into CSC, using the same sums as indexed stamps.
        let mut col_ptrs = vec![0usize; ncols + 1];
        let mut row_indices = Vec::with_capacity(entries.len());
        let mut values = Vec::with_capacity(entries.len());
        let mut values_lo = Vec::with_capacity(entries.len());
        let mut remainders = RemainderTracking::FirstAssembly;
        for group in entries.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            let (r, c, mut value) = group[0];
            let mut tail = 0.0;
            for &(_, _, stamp) in &group[1..] {
                add_stamp(
                    &mut value,
                    &mut tail,
                    stamp,
                    &mut remainders,
                    solver_options.circuit_lu_robustness,
                );
                if !value.is_finite() {
                    return Err(SolverError::Overflow);
                }
            }
            col_ptrs[c + 1] += 1;
            row_indices.push(r);
            values.push(value);
            values_lo.push(tail);
        }

        // Cumulative sum for col_ptrs
        for i in 1..=ncols {
            col_ptrs[i] += col_ptrs[i - 1];
        }

        // Validate the pattern once here; every solve afterwards borrows it
        // without re-checking.
        let csc = Arc::new(SymbolicSparseColMat::new_checked(
            nrows,
            ncols,
            col_ptrs,
            None,
            row_indices,
        ));
        let residual_layout = Arc::new(ResidualLayout::from_csc(&csc));

        Ok(Self {
            nrows,
            ncols,
            csc,
            residual_layout,
            values_lo,
            remainders,
            values,
            pattern_id: next_pattern_id()?,
            lu: None,
            klu: None,
            team: crate::SharedTeam::default(),
            partial_pivots: None,
            extended: None,
            klu_factored_values: Vec::new(),
            klu_voltage_drops: Vec::new(),
            klu_oriented_values: Vec::new(),
            solver_options,
            steps_allowed: options_allow_steps(&solver_options),
            probe_values: None,
            probe_values_lo: None,
            probe_rhs: None,
            residual_scratch: Vec::new(),
            residual_gross_scratch: Vec::new(),
            residual_compensation_scratch: Vec::new(),
            residual_row_nnz_scratch: Vec::new(),
            block_acceptance_scratch: Vec::new(),
            klu_correction_scratch: Vec::new(),
            unsettled_correction: Vec::new(),
            refined_from_rounded_sums: false,
            found_singular_system: false,
            holds_exact_sums: false,
            add_sequences: Default::default(),
            add_sequence: LIVE_ADD_SEQUENCE,
            assembly: 0,
            stamping_error: None,
            pivot_searches: 0,
            newton_certificate_misses: NewtonCertificateMisses::default(),
            phase_times: None,
        })
    }

    /// Current per-matrix solver policy.
    #[inline]
    pub const fn solver_options(&self) -> SolverOptions {
        self.solver_options
    }

    /// Capture the retained numerical state without changing any solve policy.
    pub fn capture_solver_checkpoint(&self) -> Result<StaticMatrixSolverCheckpoint, SolverError> {
        self.check_stamping_error()?;
        if self.nrows != self.ncols {
            return Err(SolverError::InvalidCircuit(
                "solver checkpoint requires a square matrix".into(),
            ));
        }
        let klu = self
            .klu
            .as_ref()
            .and_then(crate::KluSolver::capture_numeric_checkpoint);
        let checkpoint = StaticMatrixSolverCheckpoint {
            version: 3,
            remainders: self.remainders,
            dimension: self.nrows,
            col_ptr: self.csc.col_ptr().to_vec(),
            row_idx: self.csc.row_idx().to_vec(),
            options: self.solver_options,
            klu_factored_values: if klu.is_some() {
                self.klu_factored_values.clone()
            } else {
                Vec::new()
            },
            klu,
            faer_factored_values: self
                .lu
                .as_ref()
                .filter(|lu| !lu.factored_values.is_empty())
                .map(|lu| lu.factored_values.clone()),
        };
        checkpoint.validate()?;
        Ok(checkpoint)
    }

    /// Check the full target pattern and resolved policy without mutating it.
    pub fn validate_solver_checkpoint(
        &self,
        checkpoint: &StaticMatrixSolverCheckpoint,
    ) -> Result<(), SolverError> {
        checkpoint.validate()?;
        if self.nrows != checkpoint.dimension
            || self.ncols != checkpoint.dimension
            || self.csc.col_ptr() != checkpoint.col_ptr
            || self.csc.row_idx() != checkpoint.row_idx
            || self.solver_options != checkpoint.options
        {
            return Err(SolverError::InvalidCircuit(
                "sparse-solver checkpoint target pattern or policy mismatch".into(),
            ));
        }
        Ok(())
    }

    /// Restore solver caches and remainder tracking atomically, retaining the
    /// target's stamp values and tokens. The tracking replaces whatever a
    /// solve on the target set, so the next assembly keeps remainders exactly
    /// where the captured matrix's would have.
    pub fn restore_solver_checkpoint(
        &mut self,
        checkpoint: &StaticMatrixSolverCheckpoint,
    ) -> Result<(), SolverError> {
        self.validate_solver_checkpoint(checkpoint)?;
        // Build replacement workspaces separately: malformed factors, allocation
        // failures or failed reconstruction leave the live matrix unchanged.
        let triplets: Vec<_> = checkpoint
            .col_ptr
            .windows(2)
            .enumerate()
            .flat_map(|(col, range)| {
                checkpoint.row_idx[range[0]..range[1]]
                    .iter()
                    .map(move |&row| (row, col, 0.0))
            })
            .collect();
        let mut restored = Self::from_triplets_with_options(
            self.nrows,
            self.ncols,
            &triplets,
            self.solver_options,
        )?;
        if let Some(values) = &checkpoint.faer_factored_values {
            restored.values.copy_from_slice(values);
            restored.solve_faer_into(&vec![0.0; self.nrows], &mut Vec::new())?;
        }
        if let Some(numeric) = &checkpoint.klu {
            let mut backend = crate::KluSolver::new();
            configure_klu_backend(&mut backend, checkpoint.options)?;
            let (col_ptr, row_idx, _) = prepare_klu_input(
                checkpoint.options.circuit_lu_orientation,
                &restored.csc,
                &restored.residual_layout,
                &checkpoint.klu_factored_values,
                &mut restored.klu_oriented_values,
                true,
            );
            backend.analyze(self.nrows, col_ptr, row_idx)?;
            backend.restore_numeric_checkpoint(numeric)?;
            restored.klu = Some(backend);
            keep_values(
                &mut restored.klu_factored_values,
                &checkpoint.klu_factored_values,
                &mut restored.klu_voltage_drops,
                &restored.residual_layout,
            );
        }
        self.lu = restored.lu;
        self.klu = restored.klu;
        self.partial_pivots = None;
        self.klu_factored_values = restored.klu_factored_values;
        self.klu_voltage_drops = restored.klu_voltage_drops;
        self.klu_oriented_values = restored.klu_oriented_values;
        self.remainders = checkpoint.remainders;
        self.pivot_searches += 1;
        self.holds_exact_sums = false;
        self.unsettled_correction.clear();
        self.refined_from_rounded_sums = false;
        if !self.tracks_remainders() {
            self.values_lo.fill(0.0);
        }
        Ok(())
    }

    /// Where the solver stands.
    pub fn solver_mark(&self) -> SolverMark {
        SolverMark {
            pivot_searches: self.pivot_searches,
            replays_pivots: (self.klu.as_ref()).is_some_and(crate::KluSolver::replays_pivots),
            repairs: (self.klu.as_ref()).map_or_else(Default::default, crate::KluSolver::repairs),
            remainders: self.remainders,
            found_singular_system: self.found_singular_system,
        }
    }

    /// Take the solver back to where it stood at `mark`, with the pivots that
    /// `pivots` captured since they were searched for. Solves the caller gives
    /// up then leave no trace in the ones after them.
    pub fn return_solver_to(
        &mut self,
        mark: SolverMark,
        pivots: &StaticMatrixSolverCheckpoint,
    ) -> Result<(), SolverError> {
        let found = self.solver_mark();
        if let Some(backend) = &mut self.klu {
            backend.set_repairs(mark.repairs);
        }
        if (SolverMark {
            repairs: mark.repairs,
            ..found
        }) == mark
        {
            return Ok(());
        }
        self.restore_solver_checkpoint(pivots)?;
        if let Some(backend) = &mut self.klu {
            backend.set_repairs(mark.repairs);
        }
        if mark.replays_pivots {
            // The factors of the mark are gone, and the next solve replays its
            // pivots on its own values.
            self.klu_factored_values.clear();
        }
        self.remainders = mark.remainders;
        if !self.tracks_remainders() {
            self.values_lo.fill(0.0);
        }
        self.pivot_searches = mark.pivot_searches;
        self.found_singular_system = mark.found_singular_system;
        Ok(())
    }

    /// The number of the assembly the matrix holds: another one for every time
    /// its values were cleared or lent for writing.
    #[inline]
    pub fn assembly(&self) -> u64 {
        self.assembly
    }

    /// Zero all values (call before each Newton iteration)
    ///
    /// Slice fill lowers to an optimized bulk clear without coupling this
    /// dependency-neutral matrix crate to the simulator's optional SIMD layer.
    #[inline]
    pub fn clear_values(&mut self) {
        self.assembly += 1;
        self.add_sequences[self.add_sequence].cursor = 0;
        self.values.fill(0.0);
        self.holds_exact_sums = self.tracks_remainders();
        self.values_lo.fill(0.0);
    }

    /// Add a value at `(row, col)`: at the offset the same call of the last
    /// assembly found when it named the same position, else by a
    /// cache-local search of that column.
    #[inline]
    pub fn add(&mut self, row: usize, col: usize, value: Value) {
        let idx = match self.add_sequences[self.add_sequence].next(row, col) {
            (_, Some(idx)) => idx,
            (call, None) => match find_csc_offset(&self.csc, row, col) {
                Some(idx) => {
                    // A sequence that no assembly restarts stops growing.
                    let limit = 4 * self.values.len() + 1024;
                    self.add_sequences[self.add_sequence].keep(call, row, col, idx, limit);
                    idx
                }
                None => {
                    self.record_missing_position("StaticMatrix::add", row, col);
                    return;
                }
            },
        };
        self.accumulate(idx, value);
    }

    /// Checked add for callers that want an immediate structural error.
    #[inline]
    pub fn try_add(&mut self, row: usize, col: usize, value: Value) -> Result<(), SolverError> {
        let idx = match find_csc_offset(&self.csc, row, col) {
            Some(idx) => idx,
            None => {
                let missing = missing_matrix_position("StaticMatrix::try_add", row, col);
                self.stamping_error
                    .get_or_insert(MatrixStampError::MissingPosition(missing));
                return Err(missing.into_solver_error());
            }
        };
        let combined = self.values[idx] + value;
        if !value.is_finite() || !combined.is_finite() {
            return Err(SolverError::Overflow);
        }
        self.accumulate(idx, value);
        Ok(())
    }

    /// Whether an assembly provides remainders to its solver.
    #[inline]
    fn tracks_remainders(&self) -> bool {
        self.remainders != RemainderTracking::Off
    }

    /// Whether a Newton correction's residual reads the stamps' remainders:
    /// while the matrix keeps them for its solves, except under the
    /// backend-faithful profile, whose solves never read them either.
    #[inline]
    fn residual_reads_remainders(&self) -> bool {
        self.tracks_remainders()
            && self.remainders != RemainderTracking::Measured
            && self.solver_options.circuit_lu_robustness != CircuitLuRobustness::BackendFaithful
    }

    /// Zero entries have no rounding error. For an overlap, save what
    /// later cancellation might make the leading term of this entry.
    #[inline(always)]
    fn accumulate(&mut self, idx: usize, value: Value) {
        let previous = self.values[idx];
        if previous.to_bits() == 0 {
            self.values[idx] = previous + value;
        } else {
            add_stamp(
                &mut self.values[idx],
                &mut self.values_lo[idx],
                value,
                &mut self.remainders,
                self.solver_options.circuit_lu_robustness,
            );
        }
    }

    /// Drop the stamps' rounding remainders before raw value access.
    #[inline]
    fn drop_remainders(&mut self) {
        self.holds_exact_sums = false;
        self.values_lo.fill(0.0);
    }

    #[inline]
    fn record_missing_position(&mut self, method: &'static str, row: usize, col: usize) {
        self.stamping_error.get_or_insert_with(|| {
            MatrixStampError::MissingPosition(missing_matrix_position(method, row, col))
        });
    }

    #[inline]
    fn check_stamping_error(&self) -> Result<(), SolverError> {
        match self.stamping_error {
            Some(error) => Err(error.into_solver_error()),
            None => Ok(()),
        }
    }

    /// Rows whose entries are all exactly zero (or absent): the immediate
    /// structural suspects when factorization reports a singular system.
    pub fn deficient_rows(&self) -> Vec<usize> {
        let mut row_max = vec![0.0f64; self.nrows];
        for col in 0..self.ncols {
            for index in self.csc.col_ptr()[col]..self.csc.col_ptr()[col + 1] {
                let row = self.csc.row_idx()[index];
                let magnitude = self.values[index].abs();
                if magnitude > row_max[row] {
                    row_max[row] = magnitude;
                }
            }
        }
        row_max
            .iter()
            .enumerate()
            .filter(|entry| *entry.1 == 0.0)
            .map(|(row, _)| row)
            .collect()
    }

    /// Whether `row` is one [`Self::deficient_rows`] would list, read from
    /// that row's own entries rather than from a sweep of the whole matrix.
    ///
    /// The test is the same one: no entry has a magnitude above zero, so a
    /// NaN entry, like an absent or a signed-zero one, leaves the row empty.
    /// A row outside the matrix is not deficient.
    pub fn row_is_deficient(&self, row: usize) -> bool {
        let layout = &self.residual_layout;
        if row >= self.nrows || row + 1 >= layout.row_ptr.len() {
            return false;
        }
        !layout.csc_idx[layout.row_ptr[row]..layout.row_ptr[row + 1]]
            .iter()
            .any(|&index| self.values[index].abs() > 0.0)
    }

    /// The column twin of [`Self::row_is_deficient`]: no entry of `col` has
    /// a magnitude above zero. A column outside the matrix is not deficient.
    pub fn column_is_deficient(&self, col: usize) -> bool {
        if col >= self.ncols {
            return false;
        }
        let col_ptr = self.csc.col_ptr();
        !self.values[col_ptr[col]..col_ptr[col + 1]]
            .iter()
            .any(|value| value.abs() > 0.0)
    }

    /// Whether `row` holds nothing beyond `diagonal` on its diagonal: every
    /// other entry has no magnitude above zero, and the diagonal entry, where
    /// the pattern has one, is exactly `diagonal`. A row outside the matrix
    /// holds nothing beyond it.
    pub fn row_is_deficient_beyond_diagonal(&self, row: usize, diagonal: Value) -> bool {
        let layout = &self.residual_layout;
        if row >= self.nrows || row + 1 >= layout.row_ptr.len() {
            return true;
        }
        (layout.row_ptr[row]..layout.row_ptr[row + 1]).all(|position| {
            let value = self.values[layout.csc_idx[position]];
            if layout.col_idx[position] == row {
                value == diagonal
            } else {
                value.abs() == 0.0
            }
        })
    }

    /// The column twin of [`Self::row_is_deficient_beyond_diagonal`].
    pub fn column_is_deficient_beyond_diagonal(&self, col: usize, diagonal: Value) -> bool {
        if col >= self.ncols {
            return true;
        }
        let col_ptr = self.csc.col_ptr();
        let row_idx = self.csc.row_idx();
        (col_ptr[col]..col_ptr[col + 1]).all(|index| {
            let value = self.values[index];
            if row_idx[index] == col {
                value == diagonal
            } else {
                value.abs() == 0.0
            }
        })
    }

    /// Determine whether the principal submatrix selected by `indices` is
    /// singular under this matrix's solver policy.
    ///
    /// This is a diagnostic operation for tying a rank deficiency to one
    /// known MNA component. It deliberately copies only the selected block;
    /// hot-path solves should continue to operate on the original matrix.
    pub fn principal_submatrix_is_singular(&self, indices: &[usize]) -> Result<bool, SolverError> {
        let mut principal = self.principal_submatrix(indices)?;
        match principal.solve(&vec![0.0; indices.len()]) {
            Ok(_) => Ok(false),
            Err(SolverError::SingularMatrix) => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// Solve this matrix's present values, with `value` added on the diagonal
    /// of `rows`, against `rhs` in a copy. The matrix's own values and
    /// factorization stay as they are.
    ///
    /// Like [`Self::principal_submatrix_is_singular`], a diagnostic: it
    /// builds and factors a second matrix.
    pub fn solve_in_a_copy_with_diagonal(
        &self,
        rows: &[usize],
        value: Value,
        rhs: &[Value],
    ) -> Result<Vec<Value>, SolverError> {
        let every: Vec<usize> = (0..self.nrows.min(self.ncols)).collect();
        let mut copy = self.principal_submatrix(&every)?;
        for &row in rows {
            copy.add(row, row, value);
        }
        copy.solve(rhs)
    }

    /// A matrix of its own holding the rows and columns `indices` selects.
    fn principal_submatrix(&self, indices: &[usize]) -> Result<Self, SolverError> {
        self.check_stamping_error()?;
        if indices.is_empty() {
            return Err(SolverError::InvalidCircuit(
                "principal submatrix requires at least one index".to_string(),
            ));
        }

        let mut local_by_global = vec![None; self.nrows.max(self.ncols)];
        for (local, global) in indices.iter().copied().enumerate() {
            if global >= self.nrows || global >= self.ncols {
                return Err(SolverError::InvalidCircuit(format!(
                    "principal submatrix index {global} is outside {}x{} matrix",
                    self.nrows, self.ncols
                )));
            }
            if local_by_global[global].replace(local).is_some() {
                return Err(SolverError::InvalidCircuit(format!(
                    "principal submatrix index {global} is duplicated"
                )));
            }
        }

        let mut triplets = Vec::new();
        for (local, _) in indices.iter().enumerate() {
            triplets.push((local, local, 0.0));
        }
        for (local_col, global_col) in indices.iter().copied().enumerate() {
            for position in self.csc.col_ptr()[global_col]..self.csc.col_ptr()[global_col + 1] {
                let global_row = self.csc.row_idx()[position];
                if let Some(local_row) = local_by_global[global_row] {
                    triplets.push((local_row, local_col, self.values[position]));
                }
            }
        }

        Self::from_triplets_with_options(
            indices.len(),
            indices.len(),
            &triplets,
            self.solver_options,
        )
    }

    /// Get CSC index for (row, col) - for pre-indexed stamping
    #[inline]
    pub fn get_index(&self, row: usize, col: usize) -> Option<CscIndex> {
        find_csc_offset(&self.csc, row, col).map(|offset| CscIndex(offset, self.pattern_id))
    }

    /// Return the opaque identity of this matrix's frozen sparsity pattern.
    #[inline]
    pub const fn pattern_token(&self) -> CscPatternToken {
        CscPatternToken(self.pattern_id)
    }

    /// Borrow numeric storage after validating a prelinked pattern once.
    ///
    /// This supports deterministic batched stamping: callers that resolved all
    /// [`CscIndex`] values from `token` can avoid repeating the same pattern
    /// identity check for every scalar addition. A token from an unrelated
    /// matrix fails closed.
    #[inline]
    pub fn values_mut_for_pattern(&mut self, token: CscPatternToken) -> Option<&mut [Value]> {
        if token.0 != self.pattern_id {
            return None;
        }
        self.drop_remainders();
        self.assembly += 1;
        Some(self.values.as_mut_slice())
    }

    /// Direct write to values array using pre-computed index
    #[inline]
    pub fn stamp_direct(&mut self, idx: CscIndex, value: Value) {
        if idx.1 != self.pattern_id || idx.0 >= self.values.len() {
            self.stamping_error
                .get_or_insert(MatrixStampError::InvalidIndex {
                    method: "StaticMatrix::stamp_direct",
                    offset: idx.0,
                    index_pattern: idx.1,
                    matrix_pattern: self.pattern_id,
                });
            return;
        }
        self.accumulate(idx.0, value);
    }

    /// Whether `row` holds a stored position in any column at or after
    /// `first_column`.
    pub fn row_has_position_from(&self, row: usize, first_column: usize) -> bool {
        if row >= self.nrows {
            return false;
        }
        let layout = &self.residual_layout;
        layout.col_idx[layout.row_ptr[row]..layout.row_ptr[row + 1]]
            .iter()
            .any(|&col| col >= first_column)
    }

    /// Replace one existing row with a node-voltage clamp.
    ///
    /// Every voltage-variable coefficient in the row is cleared. Coefficients
    /// in branch-current columns — those at or after `first_current_column` —
    /// are kept, because the branch equations they belong to are the only
    /// place those currents are determined; erasing them strands the column
    /// and makes the system singular. A row that still carries a branch
    /// current therefore cannot become an exact identity, so the clamp is
    /// installed as `stiff_conductance` on the diagonal instead of `1`.
    ///
    /// Returns the diagonal coefficient that was installed; callers scale the
    /// target voltage by it when writing the right-hand side. The sparsity
    /// pattern remains frozen; callers use this for temporary
    /// operating-point constraints such as `.IC` and `.NODESET` startup
    /// solves.
    pub fn force_voltage_clamp_row(
        &mut self,
        row: usize,
        first_current_column: usize,
        stiff_conductance: Value,
    ) -> Result<Value, SolverError> {
        if row >= self.nrows || row >= self.ncols {
            return Err(SolverError::InvalidCircuit(format!(
                "clamped row {} outside {}x{} matrix",
                row, self.nrows, self.ncols
            )));
        }

        // The row-major view of the frozen pattern visits only the row's own
        // positions: a clamp per startup-constrained node then costs that
        // node's degree, not a search of every column.
        let mut diagonal_index = None;
        let mut carries_branch_current = false;
        for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1] {
            let col = self.residual_layout.col_idx[position];
            let index = self.residual_layout.csc_idx[position];
            if col >= first_current_column {
                carries_branch_current = true;
                continue;
            }
            if col == row {
                diagonal_index = Some(index);
            }
            self.values[index] = 0.0;
            self.values_lo[index] = 0.0;
        }

        let Some(diagonal_index) = diagonal_index else {
            self.record_missing_position("StaticMatrix::force_voltage_clamp_row", row, row);
            return Err(SolverError::InvalidCircuit(format!(
                "clamped row {} has no diagonal matrix position",
                row
            )));
        };

        let diagonal = if carries_branch_current {
            stiff_conductance
        } else {
            1.0
        };
        self.values[diagonal_index] = diagonal;
        Ok(diagonal)
    }

    /// Add every coefficient of row `source` into the same column of row
    /// `target`, with its rounding remainder while the matrix keeps them.
    /// `source` is left as it was.
    ///
    /// A temporary voltage constraint between two nodes keeps the sum of both
    /// nodes' current balances in one row before the other row becomes the
    /// constraint. The pattern stays frozen, so `target` must already hold
    /// every column `source` does.
    pub fn add_row_into(&mut self, source: usize, target: usize) -> Result<(), SolverError> {
        if source >= self.nrows || target >= self.nrows {
            return Err(SolverError::InvalidCircuit(format!(
                "row fold {source} -> {target} outside {}x{} matrix",
                self.nrows, self.ncols
            )));
        }
        let positions =
            self.residual_layout.row_ptr[source]..self.residual_layout.row_ptr[source + 1];
        for position in positions {
            let column = self.residual_layout.col_idx[position];
            let from = self.residual_layout.csc_idx[position];
            let Some(to) = find_csc_offset(&self.csc, target, column) else {
                let missing = missing_matrix_position("StaticMatrix::add_row_into", target, column);
                self.stamping_error
                    .get_or_insert(MatrixStampError::MissingPosition(missing));
                return Err(missing.into_solver_error());
            };
            let (value, remainder) = (self.values[from], self.values_lo[from]);
            // Add the source tail first: cancelling the high parts can
            // leave either row's remainder as the entire coefficient.
            self.values_lo[to] += remainder;
            self.accumulate(to, value);
        }
        Ok(())
    }

    /// Get mutable access to values slice (for advanced use)
    ///
    /// The caller may overwrite any value, so the stamps' rounding remainders
    /// are dropped.
    #[inline]
    pub fn values_mut(&mut self) -> &mut [Value] {
        self.drop_remainders();
        self.assembly += 1;
        &mut self.values
    }

    /// The values `stamp` gives cleared entries, with the rounding remainder
    /// of each sum whether or not the matrix keeps remainders now, for a
    /// caller that restores them in later assemblies.
    pub fn stamped_exactly(&mut self, stamp: impl FnOnce(&mut Self)) -> (Vec<Value>, Vec<Value>) {
        let kept = std::mem::replace(&mut self.remainders, RemainderTracking::Latched);
        self.clear_values();
        stamp(self);
        self.remainders = kept;
        let remainders = self.values_lo.clone();
        self.holds_exact_sums = false;
        self.values_lo.fill(0.0);
        (self.values.clone(), remainders)
    }

    /// The stamped values, with their rounding remainders while the matrix
    /// keeps them, for a caller that captures an assembly and restores it
    /// later. Unlike [`Self::values_mut`], reading through it keeps the
    /// remainders; a caller that writes values writes their remainders too,
    /// zero where it has none.
    ///
    /// What the caller writes is no longer known to be exact sums, until it
    /// says so through [`Self::vouch_for_exact_sums`].
    #[inline]
    pub fn values_and_remainders_mut(&mut self) -> (&mut [Value], Option<&mut [Value]>) {
        self.holds_exact_sums = false;
        self.assembly += 1;
        if !self.tracks_remainders() {
            self.values_lo.fill(0.0);
        }
        let remainders = self
            .tracks_remainders()
            .then_some(self.values_lo.as_mut_slice());
        (self.values.as_mut_slice(), remainders)
    }

    /// Dot one row with a vector, considering columns at or beyond `first`.
    /// Extended accumulation preserves small branch-current terms when the
    /// retained terms of a constrained MNA row nearly cancel.
    pub fn row_product_from_column(
        &self,
        row: usize,
        first: usize,
        vector: &[Value],
    ) -> Result<Value, SolverError> {
        self.check_stamping_error()?;
        if row >= self.nrows || first > self.ncols || vector.len() != self.ncols {
            return Err(SolverError::InvalidCircuit(
                "Partial row product dimensions do not match the matrix".into(),
            ));
        }
        let (mut hi, mut lo) = (0.0, 0.0);
        for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1] {
            let column = self.residual_layout.col_idx[position];
            if column >= first {
                let coefficient = self.values[self.residual_layout.csc_idx[position]];
                let product = coefficient * vector[column];
                dd_add(
                    &mut hi,
                    &mut lo,
                    product,
                    coefficient.mul_add(vector[column], -product),
                );
            }
        }
        Ok(hi + lo)
    }

    /// Compute infinity norm of the scaled residual `A*x-b` with row-specific
    /// absolute tolerances.
    ///
    /// Each row is normalized with a SPICE-like tolerance scale:
    /// `abstol + reltol * max(|A*x|, |b|)`.
    /// Returns `inf` when input vectors contain non-finite values.
    ///
    /// The immutable row layout keeps each equation local and allocation-free;
    /// this is evaluated once or twice per Newton iteration.
    pub fn scaled_residual_inf_norm_by_row<F>(
        &self,
        solution: &[Value],
        rhs: &[Value],
        reltol: Value,
        row_abstol: F,
    ) -> Result<Value, SolverError>
    where
        F: FnMut(usize) -> Value,
    {
        self.scaled_residual_inf_norm_by_row_prefix(solution, rhs, reltol, self.nrows, row_abstol)
    }

    /// Compute the infinity norm of the scaled residual over a leading row
    /// prefix. This is useful for MNA checks whose equation kind is defined by
    /// row position, such as evaluating electrical KCL rows without allowing
    /// auxiliary branch-constraint rows to control the result.
    pub fn scaled_residual_inf_norm_by_row_prefix<F>(
        &self,
        solution: &[Value],
        rhs: &[Value],
        reltol: Value,
        row_count: usize,
        row_abstol: F,
    ) -> Result<Value, SolverError>
    where
        F: FnMut(usize) -> Value,
    {
        let mut residual_inf: Value = 0.0;
        self.visit_scaled_residuals_by_row_prefix(
            solution,
            rhs,
            reltol,
            row_count,
            row_abstol,
            |_, normalized| residual_inf = residual_inf.max(normalized),
        )?;
        Ok(residual_inf)
    }

    /// Compute each scaled residual over a leading row prefix.
    ///
    /// Unlike the infinity-norm helpers, this allocates one value per selected
    /// row so callers can associate a failed equation with topology metadata.
    /// Newton iteration should continue to use the allocation-free norm API.
    pub fn scaled_residual_norms_by_row_prefix<F>(
        &self,
        solution: &[Value],
        rhs: &[Value],
        reltol: Value,
        row_count: usize,
        row_abstol: F,
    ) -> Result<Vec<Value>, SolverError>
    where
        F: FnMut(usize) -> Value,
    {
        let mut residuals = vec![Value::INFINITY; row_count];
        self.visit_scaled_residuals_by_row_prefix(
            solution,
            rhs,
            reltol,
            row_count,
            row_abstol,
            |row, normalized| residuals[row] = normalized,
        )?;
        Ok(residuals)
    }

    fn visit_scaled_residuals_by_row_prefix<F, V>(
        &self,
        solution: &[Value],
        rhs: &[Value],
        reltol: Value,
        row_count: usize,
        mut row_abstol: F,
        mut visit: V,
    ) -> Result<(), SolverError>
    where
        F: FnMut(usize) -> Value,
        V: FnMut(usize, Value),
    {
        self.check_stamping_error()?;
        if self.nrows != rhs.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Matrix rows {} don't match RHS size {}",
                self.nrows,
                rhs.len()
            )));
        }
        if self.ncols != solution.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Matrix cols {} don't match solution size {}",
                self.ncols,
                solution.len()
            )));
        }
        if row_count > self.nrows {
            return Err(SolverError::InvalidCircuit(format!(
                "Residual row prefix {row_count} exceeds matrix row count {}",
                self.nrows
            )));
        }

        let safe_reltol = if reltol.is_finite() && reltol > 0.0 {
            reltol
        } else {
            1e-3
        };

        if solution.iter().any(|value| !value.is_finite()) {
            for row in 0..row_count {
                visit(row, Value::INFINITY);
            }
            return Ok(());
        }

        for (row, &row_rhs) in rhs.iter().enumerate().take(row_count) {
            let mut row_ax = 0.0;
            let mut row_ax_gross = 0.0;
            for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1]
            {
                let term = self.values[self.residual_layout.csc_idx[position]]
                    * solution[self.residual_layout.col_idx[position]];
                row_ax += term;
                row_ax_gross += term.abs();
            }
            if !row_rhs.is_finite() || !row_ax.is_finite() {
                for remaining in row..row_count {
                    visit(remaining, Value::INFINITY);
                }
                return Ok(());
            }
            let residual = (row_ax - row_rhs).abs();
            let abstol = row_abstol(row);
            let safe_abstol = if abstol.is_finite() && abstol >= 0.0 {
                abstol
            } else {
                1e-12
            };
            // The row scale is the NET magnitude max(|Σa_ij·x_j|, |b_i|)
            // plus an explicit floating-point cancellation floor on the
            // GROSS term magnitude Σ|a_ij·x_j|. At a converged KCL row the
            // net cancels to ~0 and the residual that remains is the
            // summation noise of the row's own mA-scale currents — bounded
            // by O(n·ε)·gross — so the floor accepts it without bare-abstol
            // rejections (the 4096-MOSFET array artifact). Scaling by the
            // gross magnitude itself (full Oettli–Prager) is too loose as a
            // NONLINEAR acceptance criterion: on high-gain summing rows with
            // large balanced flows it hides genuine disequilibrium that is a
            // tiny fraction of the gross (a feedback amplifier accepts a
            // wrong-basin operating point), so the relative part stays on
            // the net.
            let noise_floor = self.residual_rounding_floor(row, solution, row_ax_gross);
            if !noise_floor.is_finite() {
                visit(row, Value::INFINITY);
                continue;
            }
            let scale = safe_abstol + noise_floor + safe_reltol * row_ax.abs().max(row_rhs.abs());
            let normalized = if residual == 0.0 {
                0.0
            } else {
                residual / scale.max(safe_abstol)
            };
            visit(row, normalized);
        }

        Ok(())
    }

    #[inline]
    fn residual_rounding_floor(&self, row: usize, point: &[Value], gross: Value) -> Value {
        const ROUNDING_FACTOR: Value = 256.0 * Value::EPSILON;
        if gross.is_finite() {
            return ROUNDING_FACTOR * gross;
        }
        // Finite opposing terms can overflow their gross sum while the net
        // and rounding floor remain representable. Scale before summing only
        // on this exceptional path; ordinary rows retain their exact arithmetic.
        let mut floor = 0.0;
        for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1] {
            let term = self.values[self.residual_layout.csc_idx[position]]
                * point[self.residual_layout.col_idx[position]];
            floor += ROUNDING_FACTOR * term.abs();
        }
        floor
    }

    /// Scale an explicitly evaluated residual without forming `A*x-b`.
    /// `rounding_point` supplies coordinates whose representational error can
    /// affect the residual; callers can set other coordinates to zero. As in
    /// the affine residual norm, the gross product contributes only an IEEE
    /// rounding floor, never the full nonlinear relative tolerance.
    pub fn scaled_explicit_residual_inf_norm_by_row<F>(
        &self,
        residual: &[Value],
        rounding_point: &[Value],
        reltol: Value,
        row_abstol: F,
    ) -> Result<Value, SolverError>
    where
        F: FnMut(usize) -> Value,
    {
        let mut norm: Value = 0.0;
        self.visit_scaled_explicit_residuals(
            residual,
            rounding_point,
            reltol,
            self.nrows,
            row_abstol,
            |_, value| norm = norm.max(value),
        )?;
        Ok(norm)
    }

    /// Return the individually scaled explicit residuals for a row prefix.
    /// This uses the same coordinate-rounding floor as the infinity norm.
    pub fn scaled_explicit_residual_norms_by_row_prefix<F>(
        &self,
        residual: &[Value],
        rounding_point: &[Value],
        reltol: Value,
        row_count: usize,
        row_abstol: F,
    ) -> Result<Vec<Value>, SolverError>
    where
        F: FnMut(usize) -> Value,
    {
        let mut norms = vec![0.0; row_count.min(self.nrows)];
        self.visit_scaled_explicit_residuals(
            residual,
            rounding_point,
            reltol,
            norms.len(),
            row_abstol,
            |row, value| norms[row] = value,
        )?;
        Ok(norms)
    }

    fn visit_scaled_explicit_residuals(
        &self,
        residual: &[Value],
        rounding_point: &[Value],
        reltol: Value,
        row_count: usize,
        mut row_abstol: impl FnMut(usize) -> Value,
        mut visit: impl FnMut(usize, Value),
    ) -> Result<(), SolverError> {
        self.check_stamping_error()?;
        if residual.len() != self.nrows || rounding_point.len() != self.ncols {
            return Err(SolverError::InvalidCircuit(
                "Explicit residual dimensions do not match the matrix".into(),
            ));
        }
        if residual
            .iter()
            .chain(rounding_point)
            .any(|value| !value.is_finite())
        {
            for row in 0..row_count {
                visit(row, Value::INFINITY);
            }
            return Ok(());
        }
        let reltol = if reltol.is_finite() && reltol > 0.0 {
            reltol
        } else {
            1e-3
        };
        for (row, value) in residual.iter().take(row_count).enumerate() {
            let mut gross = 0.0;
            for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1]
            {
                gross += (self.values[self.residual_layout.csc_idx[position]]
                    * rounding_point[self.residual_layout.col_idx[position]])
                    .abs();
            }
            let noise_floor = self.residual_rounding_floor(row, rounding_point, gross);
            if !noise_floor.is_finite() {
                visit(row, Value::INFINITY);
                continue;
            }
            let abstol = row_abstol(row);
            let abstol = if abstol.is_finite() && abstol >= 0.0 {
                abstol
            } else {
                1e-12
            };
            let scale = abstol + noise_floor + reltol * value.abs();
            visit(
                row,
                if *value == 0.0 {
                    0.0
                } else {
                    value.abs() / scale
                },
            );
        }
        Ok(())
    }

    /// Scale a directly assembled residual by the row scale of the affine
    /// system it was assembled with.
    ///
    /// `residual` is `b - A*x` for the stamped matrix `self` and right-hand
    /// side `rhs`, evaluated directly rather than by subtracting the affine
    /// products. Each row is normalized by
    /// `abstol + rounding floor + reltol * max(|A*x|, |b|)`, the row scale
    /// [`Self::scaled_residual_inf_norm_by_row`] applies to `A*x - b`, so
    /// only the numerator differs: a small residual the affine difference
    /// would round away is still measured, against the same tolerance. The
    /// rounding floor is taken at `rounding_point`, as in
    /// [`Self::scaled_explicit_residual_inf_norm_by_row`].
    pub fn scaled_direct_residual_inf_norm_by_row<F>(
        &self,
        residual: &[Value],
        solution: &[Value],
        rounding_point: &[Value],
        rhs: &[Value],
        reltol: Value,
        mut row_abstol: F,
    ) -> Result<Value, SolverError>
    where
        F: FnMut(usize) -> Value,
    {
        self.check_stamping_error()?;
        if residual.len() != self.nrows
            || rhs.len() != self.nrows
            || solution.len() != self.ncols
            || rounding_point.len() != self.ncols
        {
            return Err(SolverError::InvalidCircuit(
                "Direct residual dimensions do not match the matrix".into(),
            ));
        }
        if residual
            .iter()
            .chain(solution)
            .chain(rounding_point)
            .any(|value| !value.is_finite())
        {
            return Ok(Value::INFINITY);
        }
        let reltol = if reltol.is_finite() && reltol > 0.0 {
            reltol
        } else {
            1e-3
        };
        let mut norm: Value = 0.0;
        for (row, (&value, &row_rhs)) in residual.iter().zip(rhs).enumerate() {
            let mut row_ax = 0.0;
            let mut gross = 0.0;
            for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1]
            {
                let coefficient = self.values[self.residual_layout.csc_idx[position]];
                let column = self.residual_layout.col_idx[position];
                row_ax += coefficient * solution[column];
                gross += (coefficient * rounding_point[column]).abs();
            }
            if !row_ax.is_finite() || !row_rhs.is_finite() {
                return Ok(Value::INFINITY);
            }
            let noise_floor = self.residual_rounding_floor(row, rounding_point, gross);
            if !noise_floor.is_finite() {
                return Ok(Value::INFINITY);
            }
            let abstol = row_abstol(row);
            let abstol = if abstol.is_finite() && abstol >= 0.0 {
                abstol
            } else {
                1e-12
            };
            if value != 0.0 {
                let scale = abstol + noise_floor + reltol * row_ax.abs().max(row_rhs.abs());
                norm = norm.max(value.abs() / scale.max(abstol));
            }
        }
        Ok(norm)
    }

    /// Compute the unscaled infinity norm of `A*x-b` without allocating.
    ///
    /// See [`Self::scaled_explicit_residual_inf_norm_by_row`] when the physical
    /// residual is available without reconstructing an affine companion.
    pub fn raw_residual_inf_norm(
        &self,
        solution: &[Value],
        rhs: &[Value],
    ) -> Result<Value, SolverError> {
        self.raw_residual_norms(solution, rhs)
            .map(|(inf_norm, _)| inf_norm)
    }

    /// Compute the unscaled infinity and Euclidean norms of `A*x-b` in one
    /// matrix-vector product without allocating.
    ///
    /// The Euclidean norm uses the LAPACK scaled sum-of-squares recurrence so
    /// large and small residual components cannot overflow or underflow an
    /// otherwise finite norm. Xyce's transient NOX status tests use both norms
    /// at every nonlinear iterate.
    pub fn raw_residual_norms(
        &self,
        solution: &[Value],
        rhs: &[Value],
    ) -> Result<(Value, Value), SolverError> {
        self.check_stamping_error()?;
        if self.nrows != rhs.len() || self.ncols != solution.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Residual vector size mismatch: matrix is {}x{}, solution has {}, RHS has {}",
                self.nrows,
                self.ncols,
                solution.len(),
                rhs.len()
            )));
        }

        if solution.iter().any(|value| !value.is_finite()) {
            return Ok((Value::INFINITY, Value::INFINITY));
        }

        let mut inf_norm = 0.0_f64;
        let mut l2_scale = 0.0_f64;
        let mut l2_sum_squares = 1.0_f64;
        for (row, &row_rhs) in rhs.iter().enumerate() {
            let mut row_ax = 0.0;
            for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1]
            {
                let x = solution[self.residual_layout.col_idx[position]];
                if x != 0.0 {
                    row_ax += self.values[self.residual_layout.csc_idx[position]] * x;
                }
            }
            let residual = row_ax - row_rhs;
            if !residual.is_finite() {
                return Ok((Value::INFINITY, Value::INFINITY));
            }
            let magnitude = residual.abs();
            inf_norm = inf_norm.max(magnitude);
            if magnitude != 0.0 {
                if l2_scale < magnitude {
                    let ratio = l2_scale / magnitude;
                    l2_sum_squares = 1.0 + l2_sum_squares * ratio * ratio;
                    l2_scale = magnitude;
                } else {
                    let ratio = magnitude / l2_scale;
                    l2_sum_squares += ratio * ratio;
                }
            }
        }
        let l2_norm = if l2_scale == 0.0 {
            0.0
        } else {
            l2_scale * l2_sum_squares.sqrt()
        };
        Ok((inf_norm, l2_norm))
    }

    /// Compute the maximum componentwise backward-error ratio for selected
    /// rows of `A*x=b`.
    ///
    /// The ratio uses the same compensated residual and denominator as the
    /// solver's acceptance test: `|b_i-A_i x| / (|b_i|+|A_i||x|)` divided by
    /// the row-size-aware `64*EPSILON*(nnz_i+1)` bound. Returning the ratio
    /// rather than an absolute residual makes the check invariant under
    /// physical units and the extreme coefficient scales common in coupled
    /// magnetic DAEs. An empty row set returns zero.
    pub fn componentwise_backward_error_by_rows(
        &self,
        solution: &[Value],
        rhs: &[Value],
        rows: &[usize],
    ) -> Result<Value, SolverError> {
        self.check_stamping_error()?;
        if self.nrows != rhs.len() || self.ncols != solution.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Backward-error dimension mismatch: matrix is {}x{}, solution has {}, RHS has {}",
                self.nrows,
                self.ncols,
                solution.len(),
                rhs.len()
            )));
        }
        if solution.iter().any(|value| !value.is_finite()) {
            return Ok(Value::INFINITY);
        }

        let mut maximum_ratio: Value = 0.0;
        for &row in rows {
            if row >= self.nrows {
                return Err(SolverError::InvalidCircuit(format!(
                    "Backward-error row {} is outside matrix with {} rows",
                    row, self.nrows
                )));
            }
            let mut residual = rhs[row];
            if !residual.is_finite() {
                return Ok(Value::INFINITY);
            }
            let mut compensation = 0.0;
            let mut denominator = rhs[row].abs();
            let mut nonzeros = 0usize;
            for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1]
            {
                let value = self.values[self.residual_layout.csc_idx[position]];
                let x = solution[self.residual_layout.col_idx[position]];
                let term = value * x;
                let magnitude = value.abs() * x.abs();
                if !term.is_finite() || !magnitude.is_finite() {
                    return Ok(Value::INFINITY);
                }
                if value != 0.0 {
                    nonzeros = nonzeros.saturating_add(1);
                }
                let product_hi = -term;
                let product_lo = (-value).mul_add(x, -product_hi);
                let sum = residual + product_hi;
                let virtual_addend = sum - residual;
                let sum_error = (residual - (sum - virtual_addend)) + (product_hi - virtual_addend);
                let tail = compensation + product_lo + sum_error;
                let refined = sum + tail;
                compensation = tail - (refined - sum);
                residual = refined;
                denominator = (denominator + magnitude).min(Value::MAX);
            }
            residual += compensation;
            let safe_denominator = (nonzeros.saturating_add(1) as Value) * Value::MIN_POSITIVE;
            let row_error = residual.abs() / denominator.max(safe_denominator);
            let ratio = row_error / backward_error_tolerance(nonzeros);
            if !ratio.is_finite() {
                return Ok(Value::INFINITY);
            }
            maximum_ratio = maximum_ratio.max(ratio);
        }
        Ok(maximum_ratio)
    }

    /// Compute raw residual vector `A*x - b`.
    pub fn residual_vector(
        &self,
        solution: &[Value],
        rhs: &[Value],
    ) -> Result<Vec<Value>, SolverError> {
        self.check_stamping_error()?;
        if solution.len() != self.ncols || rhs.len() != self.nrows {
            return Err(SolverError::InvalidCircuit(
                "Residual vector size mismatch".to_string(),
            ));
        }

        let mut ax = vec![0.0; self.nrows];
        for (row, row_ax) in ax.iter_mut().enumerate() {
            for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1]
            {
                let x = solution[self.residual_layout.col_idx[position]];
                if x != 0.0 {
                    *row_ax += self.values[self.residual_layout.csc_idx[position]] * x;
                }
            }
            *row_ax -= rhs[row];
        }

        Ok(ax)
    }

    /// Compute `A*x` from a saved numeric snapshot into caller-owned storage.
    ///
    /// The sparsity layout remains owned by this matrix. Numeric caches use
    /// this to inspect an earlier values-only state without copying it into
    /// the active factorization buffer or allocating a result per probe.
    pub fn matrix_vector_product_with_values_into(
        &self,
        values: &[Value],
        solution: &[Value],
        product: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.check_stamping_error()?;
        if solution.len() != self.ncols || values.len() != self.values.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Matrix-vector size mismatch: matrix is {}x{} with {} values, solution has {}, snapshot has {}",
                self.nrows,
                self.ncols,
                self.values.len(),
                solution.len(),
                values.len(),
            )));
        }

        product.clear();
        product.resize(self.nrows, 0.0);
        for (row, row_ax) in product.iter_mut().enumerate() {
            for position in self.residual_layout.row_ptr[row]..self.residual_layout.row_ptr[row + 1]
            {
                let x = solution[self.residual_layout.col_idx[position]];
                if x != 0.0 {
                    *row_ax += values[self.residual_layout.csc_idx[position]] * x;
                }
            }
        }
        Ok(())
    }

    /// Convert to an owned faer SparseColMat; copies.
    ///
    /// Solving goes through the reusable LU workspace below, which borrows
    /// this matrix in place. Only the tests that hand `SparseLuSolver` a
    /// standalone faer matrix need an owned copy.
    #[cfg(test)]
    fn to_sparse_col_mat(&self) -> SparseColMat<usize, Value> {
        SparseColMat::new(self.csc.as_ref().clone(), self.values.clone())
    }

    /// Initialize the reusable LU workspace if it does not exist yet.
    fn ensure_lu_workspace(&mut self) -> Result<(), SolverError> {
        if self.lu.is_some() {
            return Ok(());
        }
        let par = get_global_parallelism();
        let symbolic =
            sparse_lu::factorize_symbolic_lu(self.csc.as_ref().as_ref(), Default::default())
                .map_err(map_faer_error)?;
        let factor_mem = MemBuffer::try_new(
            symbolic.factorize_numeric_lu_scratch::<Value>(par, Default::default()),
        )
        .map_err(|_| SolverError::OutOfMemory)?;
        let solve_mem = MemBuffer::try_new(symbolic.solve_in_place_scratch::<Value>(1, par))
            .map_err(|_| SolverError::OutOfMemory)?;
        let transpose_solve_mem =
            MemBuffer::try_new(symbolic.solve_transpose_in_place_scratch::<Value>(1, par))
                .map_err(|_| SolverError::OutOfMemory)?;
        self.lu = Some(LuWorkspace {
            symbolic: Arc::new(symbolic),
            numeric: sparse_lu::NumericLu::new(),
            factor_mem,
            solve_mem,
            transpose_solve_mem,
            solve_rhs_capacity: 1,
            transpose_rhs_capacity: 1,
            rhs: Mat::zeros(self.nrows, 1),
            scaled_values: Vec::new(),
            scaled_rhs: Vec::new(),
            scaled_denominator_floor: Vec::new(),
            row_scale: Vec::new(),
            col_scale: Vec::new(),
            factored_values: Vec::new(),
        });
        Ok(())
    }

    /// Solve Ax = b using cached structure.
    ///
    /// Convenience ownership API over [`Self::solve_into`]. Internal symbolic
    /// and numeric workspaces are reused; returning an owned vector requires
    /// one output allocation per call.
    pub fn solve(&mut self, rhs: &[Value]) -> Result<Vec<Value>, SolverError> {
        let mut solution = Vec::with_capacity(rhs.len());
        self.solve_into(rhs, &mut solution)?;
        Ok(solution)
    }

    /// Solve `A^T x = b` while reusing the matrix's symbolic and numeric
    /// workspaces.
    pub fn solve_transpose(&mut self, rhs: &[Value]) -> Result<Vec<Value>, SolverError> {
        let mut solution = Vec::with_capacity(rhs.len());
        self.solve_transpose_into(rhs, &mut solution)?;
        Ok(solution)
    }

    /// Solve `A^T x = b` into caller-owned storage.
    pub fn solve_transpose_into(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_transpose_into_with_factorization(rhs, solution, FactorizationRequest::Automatic)
    }

    /// Solve `A^T x = b` with an explicit numeric-factor lifecycle request.
    pub fn solve_transpose_into_with_factorization(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        factorization: FactorizationRequest,
    ) -> Result<(), SolverError> {
        let n = self.nrows;
        self.check_stamping_error()?;
        if n != rhs.len() || self.ncols != rhs.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Transpose solve requires a square matrix matching RHS size, got {}x{} with RHS {}",
                n,
                self.ncols,
                rhs.len()
            )));
        }
        let circuit_lu = if self.solver_options.real_backend == RealSolverBackend::Faer {
            Ok(false)
        } else {
            self.try_solve_klu_operation_into(
                rhs,
                solution,
                RealSolveOp::Transpose,
                factorization,
                CertificateMiss::Refuse,
            )
        };
        let solved = match circuit_lu {
            Ok(true) => Ok(()),
            Ok(false) => self.solve_faer_operation_into(rhs, solution, RealSolveOp::Transpose),
            Err(error) => Err(error),
        };
        self.holds_exact_sums &= self.tracks_remainders();
        if self.refine_weak_return(rhs, solution, RealSolveOp::Transpose, &solved)? {
            return Ok(());
        }
        self.extend_solve(rhs, solution, RealSolveOp::Transpose, true, solved)
    }

    /// Solve multiple real systems in one factorization/triangular pass.
    /// Inputs and outputs are dense column-major blocks with `n` values per
    /// right-hand side.
    pub fn solve_many_into(
        &mut self,
        rhs: &[Value],
        rhs_count: usize,
        solution: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_many_into_with_factorization(
            rhs,
            rhs_count,
            solution,
            FactorizationRequest::Automatic,
        )
    }

    /// Solve multiple real systems with an explicit numeric-factor lifecycle
    /// request shared by the entire right-hand-side block.
    pub fn solve_many_into_with_factorization(
        &mut self,
        rhs: &[Value],
        rhs_count: usize,
        solution: &mut Vec<Value>,
        factorization: FactorizationRequest,
    ) -> Result<(), SolverError> {
        self.solve_many_operation_into(rhs, rhs_count, solution, RealSolveOp::Normal, factorization)
    }

    /// Solve multiple `A^T X = B` systems in one factorization and batched
    /// triangular pass. Inputs and outputs are column-major dense blocks.
    pub fn solve_many_transpose_into(
        &mut self,
        rhs: &[Value],
        rhs_count: usize,
        solution: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_many_transpose_into_with_factorization(
            rhs,
            rhs_count,
            solution,
            FactorizationRequest::Automatic,
        )
    }

    /// Solve multiple transposed systems with an explicit numeric-factor
    /// lifecycle request shared by the entire right-hand-side block.
    pub fn solve_many_transpose_into_with_factorization(
        &mut self,
        rhs: &[Value],
        rhs_count: usize,
        solution: &mut Vec<Value>,
        factorization: FactorizationRequest,
    ) -> Result<(), SolverError> {
        self.solve_many_operation_into(
            rhs,
            rhs_count,
            solution,
            RealSolveOp::Transpose,
            factorization,
        )
    }

    fn solve_many_operation_into(
        &mut self,
        rhs: &[Value],
        rhs_count: usize,
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        factorization: FactorizationRequest,
    ) -> Result<(), SolverError> {
        self.check_stamping_error()?;
        let n = self.nrows;
        let required = n.checked_mul(rhs_count).ok_or_else(|| {
            SolverError::InvalidCircuit("Real batched RHS size overflow".to_string())
        })?;
        if self.ncols != n || rhs.len() != required {
            return Err(SolverError::InvalidCircuit(format!(
                "Real batched solve requires {}x{} values, got matrix {}x{} and RHS {}",
                n,
                rhs_count,
                self.nrows,
                self.ncols,
                rhs.len()
            )));
        }
        if rhs_count == 0 {
            solution.clear();
            return Ok(());
        }
        end_first_assembly_remainders(&mut self.remainders);
        self.holds_exact_sums &= self.tracks_remainders();
        let solved =
            self.solve_many_sparse_into(rhs, rhs_count, solution, operation, factorization);
        if self.refine_weak_return(rhs, solution, operation, &solved)? {
            return Ok(());
        }
        // Some factorizations fail before their columns can be
        // checked for small differential signals. Recover all columns
        // or propagate the original failure.
        if matches!(
            solved,
            Err(SolverError::InaccurateSolution(_)
                | SolverError::Overflow
                | SolverError::SingularMatrix)
        ) && n != 0
            && self.retry_differential_columns(rhs, operation, solution)
        {
            return Ok(());
        }
        if !self.extends_unsettled_solves() || !self.holds_exact_sums {
            return solved;
        }
        let kept_digits = values_bitwise_equal(&self.klu_factored_values, &self.values)
            && (self.klu.as_mut()).is_some_and(|klu| !klu.pivots_lost_digits(&self.values));
        match solved {
            Ok(()) if kept_digits => solved,
            Ok(()) | Err(SolverError::SingularMatrix | SolverError::InaccurateSolution(_)) => {
                solution.resize(required, 0.0);
                self.solve_extended_columns(rhs, solution, operation)
            }
            Err(_) => solved,
        }
    }

    fn solve_many_sparse_into(
        &mut self,
        rhs: &[Value],
        rhs_count: usize,
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        factorization: FactorizationRequest,
    ) -> Result<(), SolverError> {
        let n = self.nrows;
        if self.solver_options.real_backend != RealSolverBackend::Faer {
            match self.try_solve_many_klu_operation_into(
                rhs,
                rhs_count,
                solution,
                operation,
                factorization,
            ) {
                Ok(true) => {
                    if operation == RealSolveOp::Transpose || !self.klu_voltage_drops.is_empty() {
                        for (b, x) in rhs.chunks_exact(n).zip(solution.chunks_exact_mut(n)) {
                            self.refine_voltage_drop(b, x, operation, DropFactors::Klu);
                        }
                    }
                    return Ok(());
                }
                Ok(false) => {}
                Err(error) => return Err(error),
            }
        }
        self.solve_many_faer_operation_into(rhs, rhs_count, solution, operation)
    }

    fn try_solve_many_klu_operation_into(
        &mut self,
        rhs: &[Value],
        rhs_count: usize,
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        factorization: FactorizationRequest,
    ) -> Result<bool, SolverError> {
        let Self {
            nrows,
            csc,
            residual_layout,
            values,
            klu,
            team,
            klu_factored_values,
            klu_voltage_drops,
            klu_oriented_values,
            solver_options,
            residual_scratch,
            residual_gross_scratch,
            residual_compensation_scratch,
            residual_row_nnz_scratch,
            block_acceptance_scratch,
            pivot_searches,
            ..
        } = self;
        let n = *nrows;
        let faithful = solver_options.circuit_lu_robustness == CircuitLuRobustness::BackendFaithful;
        let backend = klu.get_or_insert_with(crate::KluSolver::new);
        backend.set_team(team);
        if let Err(error) = configure_klu_backend(backend, *solver_options) {
            return if faithful { Err(error) } else { Ok(false) };
        }
        let values_current = values_bitwise_equal(klu_factored_values, values);
        let action = klu_numeric_action(
            backend,
            values_current,
            solver_options.numeric_factorization,
            factorization,
        )?;
        let (col_ptr, row_idx, factor_values) = prepare_klu_input(
            solver_options.circuit_lu_orientation,
            csc,
            residual_layout,
            values,
            klu_oriented_values,
            action != KluNumericAction::Reuse,
        );
        if !backend.is_analyzed_for(n)
            && let Err(error) = backend.analyze(n, col_ptr, row_idx)
        {
            klu_factored_values.clear();
            return if faithful { Err(error) } else { Ok(false) };
        }
        let factored = apply_klu_numeric_action(
            backend,
            factor_values,
            action,
            solver_options.circuit_lu_robustness,
            false,
        );
        *pivot_searches += u64::from(pivots_replaced(backend, action));
        if let Err(error) = factored {
            klu_factored_values.clear();
            return if faithful { Err(error) } else { Ok(false) };
        }
        if action != KluNumericAction::Reuse && !values_current {
            keep_values(
                klu_factored_values,
                values,
                klu_voltage_drops,
                residual_layout,
            );
        }
        let backend_operation = operation.for_circuit_lu(solver_options.circuit_lu_orientation);
        let solve_result = match backend_operation {
            RealSolveOp::Normal => backend.solve_many(rhs, rhs_count, solution),
            RealSolveOp::Transpose => backend.solve_many_transpose(rhs, rhs_count, solution),
        };
        if let Err(error) = solve_result {
            return if faithful { Err(error) } else { Ok(false) };
        }
        if faithful {
            for rhs_index in 0..rhs_count {
                let block = rhs_index * n..(rhs_index + 1) * n;
                canonicalize_real_homogeneous_zero_constraints(
                    csc,
                    residual_layout,
                    values,
                    &rhs[block.clone()],
                    &mut solution[block],
                    operation,
                );
            }
            return Ok(true);
        }
        // One pass over the matrix gives every column's first-pass ratio. A
        // column it accepts is one the single-column check accepts on its
        // first pass; only the others take that check, in column order.
        let block_checked = rhs_count > 1;
        if block_checked {
            fast_componentwise_acceptance_block(
                csc,
                residual_layout,
                values,
                solution,
                rhs,
                rhs_count,
                residual_scratch,
                residual_gross_scratch,
                block_acceptance_scratch,
                operation,
            );
        }
        for rhs_index in 0..rhs_count {
            if block_checked
                && block_acceptance_scratch
                    .get(rhs_index)
                    .copied()
                    .is_some_and(ratio_accepted)
            {
                continue;
            }
            let begin = rhs_index * n;
            let end = begin + n;
            let error = componentwise_backward_error_with_layout(
                csc,
                residual_layout,
                values,
                &solution[begin..end],
                &rhs[begin..end],
                residual_scratch,
                residual_gross_scratch,
                residual_compensation_scratch,
                residual_row_nnz_scratch,
                operation,
            );
            if error.is_ok_and(BackwardError::accepted) {
                continue;
            }
            if canonicalize_real_homogeneous_zero_constraints(
                csc,
                residual_layout,
                values,
                &rhs[begin..end],
                &mut solution[begin..end],
                operation,
            ) {
                let canonical_error = componentwise_backward_error_with_layout(
                    csc,
                    residual_layout,
                    values,
                    &solution[begin..end],
                    &rhs[begin..end],
                    residual_scratch,
                    residual_gross_scratch,
                    residual_compensation_scratch,
                    residual_row_nnz_scratch,
                    operation,
                );
                if canonical_error.is_ok_and(BackwardError::accepted) {
                    continue;
                }
            }
            return Ok(false);
        }
        Ok(true)
    }

    fn solve_many_faer_operation_into(
        &mut self,
        rhs: &[Value],
        rhs_count: usize,
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
    ) -> Result<(), SolverError> {
        let n = self.nrows;
        let required = n * rhs_count;
        self.ensure_lu_workspace()?;
        let accepted = {
            let par = get_global_parallelism();
            let Self {
                csc,
                residual_layout,
                values,
                lu,
                residual_scratch,
                residual_gross_scratch,
                residual_compensation_scratch,
                residual_row_nnz_scratch,
                ..
            } = self;
            let Some(ws) = lu.as_mut() else {
                return Err(SolverError::SingularMatrix);
            };
            if ws.factored_values.is_empty() || ws.factored_values.as_slice() != values.as_slice() {
                // An empty cache also denotes a workspace that has never
                // factored, including a structurally empty matrix. Invalidate
                // before factorization can partially overwrite numeric LU.
                ws.factored_values.clear();
                equilibrate_sparse_system(
                    csc,
                    values,
                    &mut ws.scaled_values,
                    &mut ws.row_scale,
                    &mut ws.col_scale,
                )?;
                let mat = SparseColMatRef::new(csc.as_ref().as_ref(), ws.scaled_values.as_slice());
                ws.symbolic
                    .factorize_numeric_lu(
                        &mut ws.numeric,
                        mat,
                        par,
                        MemStack::new(&mut ws.factor_mem),
                        Default::default(),
                    )
                    .map_err(map_faer_lu_error)?;
                ws.factored_values.resize(values.len(), 0.0);
                ws.factored_values.copy_from_slice(values);
            }
            // INVARIANT: `numeric` was produced by this exact symbolic object.
            // The value cache is empty until the first successful numeric
            // factorization and changes only after another successful one.
            let lu_ref = sparse_lu::LuRef::new_unchecked(&ws.symbolic, &ws.numeric);
            match operation {
                RealSolveOp::Normal if rhs_count > ws.solve_rhs_capacity => {
                    ws.solve_mem = MemBuffer::try_new(
                        ws.symbolic.solve_in_place_scratch::<Value>(rhs_count, par),
                    )
                    .map_err(|_| SolverError::OutOfMemory)?;
                    ws.solve_rhs_capacity = rhs_count;
                }
                RealSolveOp::Transpose if rhs_count > ws.transpose_rhs_capacity => {
                    ws.transpose_solve_mem = MemBuffer::try_new(
                        ws.symbolic
                            .solve_transpose_in_place_scratch::<Value>(rhs_count, par),
                    )
                    .map_err(|_| SolverError::OutOfMemory)?;
                    ws.transpose_rhs_capacity = rhs_count;
                }
                _ => {}
            }
            ws.rhs.resize_with(n, rhs_count, |_, _| 0.0);
            ws.scaled_rhs.resize(required, 0.0);
            let rhs_scale = match operation {
                RealSolveOp::Normal => &ws.row_scale,
                RealSolveOp::Transpose => &ws.col_scale,
            };
            for rhs_index in 0..rhs_count {
                for row in 0..n {
                    let value = rhs[rhs_index * n + row] * rhs_scale[row];
                    if !value.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                    ws.scaled_rhs[rhs_index * n + row] = value;
                    ws.rhs[(row, rhs_index)] = value;
                }
            }
            match operation {
                RealSolveOp::Normal => lu_ref.solve_in_place_with_conj(
                    Conj::No,
                    ws.rhs.as_mut(),
                    par,
                    MemStack::new(&mut ws.solve_mem),
                ),
                RealSolveOp::Transpose => lu_ref.solve_transpose_in_place_with_conj(
                    Conj::No,
                    ws.rhs.as_mut(),
                    par,
                    MemStack::new(&mut ws.transpose_solve_mem),
                ),
            }
            solution.resize(required, 0.0);
            let mut all_accepted = true;
            for rhs_index in 0..rhs_count {
                for col in 0..n {
                    solution[rhs_index * n + col] = ws.rhs[(col, rhs_index)];
                }
                let error = componentwise_backward_error_with_layout(
                    csc,
                    residual_layout,
                    &ws.scaled_values,
                    &solution[rhs_index * n..(rhs_index + 1) * n],
                    &ws.scaled_rhs[rhs_index * n..(rhs_index + 1) * n],
                    residual_scratch,
                    residual_gross_scratch,
                    residual_compensation_scratch,
                    residual_row_nnz_scratch,
                    operation,
                )?;
                all_accepted &= error.accepted();
                let solution_scale = match operation {
                    RealSolveOp::Normal => &ws.col_scale,
                    RealSolveOp::Transpose => &ws.row_scale,
                };
                for (col, &scale) in solution_scale.iter().enumerate().take(n) {
                    let slot = rhs_index * n + col;
                    solution[slot] *= scale;
                    if !solution[slot].is_finite() {
                        return Err(SolverError::Overflow);
                    }
                }
            }
            all_accepted
        };
        if accepted {
            for (b, x) in rhs.chunks_exact(n).zip(solution.chunks_exact_mut(n)) {
                self.refine_voltage_drop(b, x, operation, DropFactors::Faer);
            }
            return Ok(());
        }
        let mut refined = Vec::with_capacity(required);
        let mut one = Vec::with_capacity(n);
        for rhs_index in 0..rhs_count {
            self.solve_faer_operation_into(
                &rhs[rhs_index * n..(rhs_index + 1) * n],
                &mut one,
                operation,
            )?;
            refined.extend_from_slice(&one);
        }
        *solution = refined;
        Ok(())
    }

    /// Solve `A*x=b` into a caller-owned buffer.
    ///
    /// Reusing `solution` across Newton iterations removes the final allocation
    /// that the convenience [`Self::solve`] API necessarily performs when it
    /// transfers ownership of a fresh vector to its caller.
    pub fn solve_into(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_into_with_factorization(rhs, solution, FactorizationRequest::Automatic)
    }

    /// Solve `A*x=b` while applying caller-supplied physical denominator
    /// floors to selected rows of the backward-error check.
    ///
    /// The floors affect only acceptance of the equilibrated faer solve; they
    /// do not alter the matrix, right-hand side, factorization, or returned
    /// solution. Callers remain responsible for a physical residual audit.
    pub fn solve_into_with_row_denominator_floors(
        &mut self,
        rhs: &[Value],
        denominator_floor: &[Value],
        solution: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        if denominator_floor.len() != rhs.len()
            || denominator_floor
                .iter()
                .any(|value| !value.is_finite() || *value < 0.0)
        {
            return Err(SolverError::InvalidCircuit(
                "Real solve denominator floors must match the RHS and be finite and non-negative"
                    .to_string(),
            ));
        }
        self.solve_faer_operation_into_with_floors(
            rhs,
            solution,
            RealSolveOp::Normal,
            Some(denominator_floor),
            CertificateMiss::Refuse,
        )
    }

    /// Solve `A*x=b` with an explicit numeric-factor lifecycle request.
    pub fn solve_into_with_factorization(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        factorization: FactorizationRequest,
    ) -> Result<(), SolverError> {
        self.solve_real_into(rhs, solution, factorization, CertificateMiss::Refuse)
    }

    /// Solve the linear system of one Newton iteration.
    ///
    /// The solve is [`Self::solve_into`]'s, except that Circuit LU keeps its
    /// reused pivots while none is exactly zero, as a SPICE Newton iteration
    /// keeps them, and except for a finite candidate that
    /// misses only the componentwise backward-error certificate after
    /// same-factor refinement: Circuit LU re-pivots once when the reused
    /// pivots show damaging growth, in a column order that suits any pivots
    /// if the ordinary order cannot hold them, and the better candidate then
    /// goes back to the Newton iteration, whose convergence and residual tests
    /// judge the iterate. Such a miss never falls back to faer; faer still answers when
    /// Circuit LU itself fails. [`Self::newton_certificate_misses`] counts the
    /// candidates returned this way.
    pub fn solve_newton_into(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_real_into(
            rhs,
            solution,
            FactorizationRequest::Automatic,
            CertificateMiss::ReturnToNewton,
        )
    }

    /// Solve `A*x=b` once over the factors the last solve ended on, without a
    /// certificate or a refinement: an answer to a few digits, for a caller
    /// that asks only how large it is, or measures what it leaves.
    ///
    /// False, with nothing said of `solution`, where the ordinary factors are
    /// not of the values now held or lost digits to cancellation. The answer
    /// is then [`Self::solve_newton_into`]'s to find.
    pub fn estimate_on_factors(&mut self, rhs: &[Value], solution: &mut Vec<Value>) -> bool {
        let native = self.solver_options.circuit_lu_orientation == CircuitLuOrientation::Native
            && self.solver_options.real_backend != RealSolverBackend::Faer;
        let ordinary = !(self.partial_pivots.as_ref()).is_some_and(|lu| lu.in_charge());
        native
            && ordinary
            && self.stamping_error.is_none()
            && values_bitwise_equal(&self.klu_factored_values, &self.values)
            && (self.klu.as_mut()).is_some_and(|factors| {
                !factors.pivots_lost_digits(&self.values)
                    && (factors.goes_by_steps() && factors.solve_in_steps(rhs, solution)
                        || factors.solve(rhs, solution).is_ok())
            })
    }

    /// Close a Newton solve: the next one starts from the ordinary factors,
    /// whichever factors this one ended on.
    ///
    /// The partial-pivot factors of [`Self::solve_newton_into`] depend on the
    /// iterates they followed, which a [`StaticMatrixSolverCheckpoint`] does
    /// not record. A caller that captures one closes the solve first, in every
    /// run, so that a restored run and an uninterrupted one solve alike. What
    /// the solve's last answer lacked is forgotten with them.
    pub fn close_newton_solve(&mut self) {
        self.partial_pivots = None;
        self.unsettled_correction.clear();
        self.refined_from_rounded_sums = false;
    }

    /// How far the last real solve's answer was still moving when its
    /// refinement stopped, unknown by unknown; `None` once it settled.
    ///
    /// Factors whose pivots lost their digits to cancellation refine the
    /// answer only while each correction is a fraction of the one before.
    /// Where a pivot is all rounding, they are not, and the answer they stop
    /// at can be wrong by its own size: two diodes of 1e13 S that tie a node
    /// to 1 mS of load. Its residual is the rounding of the 1e13 S terms, so
    /// neither the backward-error certificate nor a residual test sees it.
    /// Such an unknown reads infinity here, however little it moved last.
    /// A caller that needs the answer to a tolerance must hold this to it.
    pub fn unsettled_correction(&self) -> Option<&[Value]> {
        (!self.unsettled_correction.is_empty()).then_some(&self.unsettled_correction)
    }

    /// Whether the last real solve refined its answer against the rounded sums
    /// of the stamps. Its pivots lost their digits to cancellation in an
    /// assembly that kept no remainders, so the sums have lost as many, and the
    /// answer can be off by as much however well it settled. The remainders are
    /// kept from there on, and the next assembly's answer is refined from them.
    pub fn refined_from_rounded_sums(&self) -> bool {
        self.refined_from_rounded_sums
    }

    /// From now on, answer a real solve whose refinement does not settle,
    /// whose answer fails its certificate, or whose factorization finds the
    /// system singular, by elimination in extended precision on the stamps'
    /// exact sums. A solve of many right-hand sides that divides by a pivot
    /// all rounding is answered so too, as it reports no such pivot.
    ///
    /// Every stamp then keeps what its sum rounds away, so only a caller that
    /// found an answer short of its tolerance asks for it. A system that is
    /// singular in the exact sums stays so.
    pub fn extend_unsettled_solves(&mut self) {
        self.holds_exact_sums &= self.tracks_remainders();
        self.remainders = RemainderTracking::Extended;
    }

    /// Whether a real solve has failed on a singular system.
    pub fn found_singular_system(&self) -> bool {
        self.found_singular_system
    }

    /// Whether [`Self::extend_unsettled_solves`] is in force.
    pub fn extends_unsettled_solves(&self) -> bool {
        self.remainders == RemainderTracking::Extended
    }

    /// Say that the values and remainders written through
    /// [`Self::values_and_remainders_mut`] are together the exact sums of
    /// every stamp, which an extended solve needs.
    pub fn vouch_for_exact_sums(&mut self) {
        self.holds_exact_sums = self.tracks_remainders();
    }

    /// Newton linear solves that returned an uncertified candidate.
    pub fn newton_certificate_misses(&self) -> NewtonCertificateMisses {
        self.newton_certificate_misses
    }

    /// Keep per-phase times for the real solves from now on; see
    /// [`Self::take_phase_times`]. Off by default, when no clock is read.
    pub fn enable_phase_timing(&mut self) {
        self.phase_times
            .get_or_insert_with(LinearSolvePhaseTimes::default);
    }

    /// The phase times kept since timing was enabled or last taken, which
    /// this resets; `None` while timing is off.
    pub fn take_phase_times(&mut self) -> Option<LinearSolvePhaseTimes> {
        self.phase_times.as_mut().map(std::mem::take)
    }

    // Solve a correction with the large common voltage subtracted out.
    // An already certified sparse answer is replaced only by another
    // certified answer. A dense solve may need this to pass at all.
    fn refine_voltage_drop(
        &mut self,
        rhs: &[Value],
        solution: &mut [Value],
        operation: RealSolveOp,
        factors: DropFactors<'_>,
    ) -> bool {
        let klu = matches!(factors, DropFactors::Klu);
        if klu && self.solver_options.circuit_lu_robustness == CircuitLuRobustness::BackendFaithful
        {
            return false;
        }
        // Look for a differential current injection or a drive in a
        // branch equation while examining the cached voltage drops.
        let mut weak = false;
        let driven = |row| {
            let eq = match operation {
                RealSolveOp::Normal => {
                    VoltageDrop::normal(row, &self.residual_layout, &self.values)
                }
                RealSolveOp::Transpose => {
                    VoltageDrop::read(row, self.csc.col_ptr(), self.csc.row_idx(), |i| {
                        self.values[i]
                    })
                }
            };
            eq.is_some_and(|eq| {
                weak |= eq.unresolved(solution, rhs);
                // A voltage drive on a weakly returned branch supplies only
                // a small current. Exclude ordinary loads before visiting
                // all the nonzeros on their terminals.
                ((rhs[eq.positive] != 0. && rhs[eq.positive] == -rhs[eq.negative])
                    || (rhs[eq.row] != 0.
                        && solution[eq.row].abs()
                            <= 32. * Value::EPSILON.sqrt() * rhs[eq.row].abs()))
                    && weak_terminal_return(
                        (&self.csc, &self.residual_layout, &self.values),
                        operation.into(),
                        eq.positive,
                        eq.negative,
                    )
            })
        };
        let driven = if klu && operation == RealSolveOp::Normal {
            self.klu_voltage_drops.iter().copied().any(driven)
        } else {
            (0..rhs.len()).any(driven)
        };
        if driven && let Some(new) = self.solve_real_differences(rhs, operation) {
            solution.copy_from_slice(&new);
            self.keep_differential_remainders();
            return true;
        }
        if !weak {
            return false;
        }
        let mut residual = std::mem::take(&mut self.residual_scratch);
        let mut candidate = std::mem::take(&mut self.klu_correction_scratch);
        let mut intermediate = std::mem::take(&mut self.residual_gross_scratch);
        let mut accepted = false;
        let residual_of = |matrix: &Self, x: &[Value], r: &mut Vec<Value>| {
            stamped_system_residual(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &matrix.values_lo,
                x,
                rhs,
                r,
                operation,
            )
        };
        let mut last = Value::INFINITY;
        for step in 0..MAX_CANCELLATION_STEPS {
            let current = if step == 0 {
                &*solution
            } else {
                &intermediate[..]
            };
            if !residual_of(self, current, &mut residual)
                || (step == 0 && residual.iter().all(|&r| r == 0.))
                || !match factors {
                    DropFactors::Klu => self.klu.as_mut().is_some_and(|klu| {
                        match operation.for_circuit_lu(self.solver_options.circuit_lu_orientation) {
                            RealSolveOp::Normal => klu.solve(&residual, &mut candidate),
                            RealSolveOp::Transpose => {
                                klu.solve_transpose(&residual, &mut candidate)
                            }
                        }
                        .is_ok()
                    }),
                    DropFactors::Faer => self
                        .correct_on_faer_factors(&residual, &mut candidate, operation)
                        .is_ok(),
                    DropFactors::Dense(lu) => match lu.solve(residual.clone()) {
                        Ok(delta) => {
                            candidate = delta;
                            true
                        }
                        Err(_) => false,
                    },
                }
            {
                break;
            }
            let mut largest: Value = 0.;
            let mut changed = false;
            for (value, &x) in candidate.iter_mut().zip(current) {
                let delta = *value;
                *value += x;
                largest = largest.max(delta.abs());
                changed |= *value != x;
            }
            // Even a one-ulp correction of the common voltage can uncover
            // a smaller load. Follow changing answers while the corrections
            // at least halve, with the same cap as a cancelled pivot.
            if changed
                && largest > LEAST_CORRECTION
                && largest <= 0.5 * last
                && step + 1 < MAX_CANCELLATION_STEPS
            {
                last = largest;
                std::mem::swap(&mut intermediate, &mut candidate);
                continue;
            }
            let mut certified = |matrix: &mut Self, x: &[Value], r: &mut Vec<Value>| {
                componentwise_backward_error_with_layout(
                    &matrix.csc,
                    &matrix.residual_layout,
                    &matrix.values,
                    x,
                    rhs,
                    r,
                    &mut intermediate,
                    &mut matrix.residual_compensation_scratch,
                    &mut matrix.residual_row_nnz_scratch,
                    operation,
                )
                .is_ok_and(BackwardError::accepted)
            };
            if certified(self, &candidate, &mut residual) {
                solution.copy_from_slice(&candidate);
                accepted = true;
            } else if let Some(projected) =
                zero_real_lu_remnants(&self.csc, &self.values, rhs, &candidate, operation)
                // An unexcited loop can leave a trace however many times
                // we cancel it. Only project if every stamped residual
                // vanishes, so even a sub-ulp physical load is retained.
                && residual_of(self, &projected, &mut residual)
                && residual.iter().all(|&r| r == 0.)
                && certified(self, &projected, &mut residual)
            {
                solution.copy_from_slice(&projected);
                accepted = true;
            }
            break;
        }
        self.residual_scratch = residual;
        self.residual_gross_scratch = intermediate;
        self.klu_correction_scratch = candidate;
        accepted
    }

    fn solve_real_into(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        factorization: FactorizationRequest,
        miss: CertificateMiss,
    ) -> Result<(), SolverError> {
        if self.solve_in_steps(rhs, solution, factorization, miss) {
            if !self.klu_voltage_drops.is_empty() {
                self.refine_voltage_drop(rhs, solution, RealSolveOp::Normal, DropFactors::Klu);
            }
            // Newton owns the decision to extend its unsettled iterates.
            if miss == CertificateMiss::Refuse {
                self.refine_weak_return(rhs, solution, RealSolveOp::Normal, &Ok(()))?;
            }
            return Ok(());
        }
        let misses = self.newton_certificate_misses.count;
        let solved = self.solve_sparse_real_into(rhs, solution, factorization, miss);
        let certified = self.newton_certificate_misses.count == misses;
        // A solve that ended the first assembly's tracking zeroed what the
        // sums had rounded away.
        self.holds_exact_sums &= self.tracks_remainders();
        let singular = matches!(solved, Err(SolverError::SingularMatrix));
        self.found_singular_system |= singular;
        if miss == CertificateMiss::Refuse
            && self.refine_weak_return(rhs, solution, RealSolveOp::Normal, &solved)?
        {
            return Ok(());
        }
        self.extend_solve(rhs, solution, RealSolveOp::Normal, certified, solved)
    }

    /// Answer a solve that came to `solved` in extended precision, where
    /// [`Self::extend_unsettled_solves`] asks for that and it helps.
    fn extend_solve(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        certified: bool,
        solved: Result<(), SolverError>,
    ) -> Result<(), SolverError> {
        let settled = match solved {
            Ok(()) => certified && self.unsettled_correction.is_empty(),
            Err(
                SolverError::SingularMatrix
                | SolverError::InaccurateSolution(_)
                | SolverError::Overflow,
            ) => {
                if let Some(new) = self.solve_real_differences(rhs, operation) {
                    *solution = new;
                    self.keep_differential_remainders();
                    return Ok(());
                }
                if matches!(solved, Err(SolverError::Overflow)) {
                    return solved;
                }
                false
            }
            Err(_) => return solved,
        };
        if settled || !self.extends_unsettled_solves() || !self.holds_exact_sums {
            return solved;
        }
        solution.resize(self.nrows, 0.0);
        if self
            .solve_extended_columns(rhs, solution, operation)
            .is_err()
        {
            return solved;
        }
        self.unsettled_correction.clear();
        Ok(())
    }

    fn keep_differential_remainders(&mut self) {
        // An incremental stamp or a transpose solve can follow a batch.
        // A later pivot retry must not clear the return we just used.
        self.unsettled_correction.clear();
        if matches!(
            self.remainders,
            RemainderTracking::Off | RemainderTracking::Measured
        ) {
            self.remainders = RemainderTracking::Latched;
        }
    }

    // A small pivot can lose a whole network's common voltage while
    // its nodal residuals remain at rounding level. A trailing -R
    // meter can hide that loss even from the pivot ratio.
    #[inline]
    fn refine_weak_return(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        solved: &Result<(), SolverError>,
    ) -> Result<bool, SolverError> {
        if solved.is_ok()
            && !self.klu_factored_values.is_empty()
            && self.values.last().is_none_or(|&r| r >= 0.)
            && self
                .klu
                .as_ref()
                .is_some_and(|klu| klu.diagnostics().diagonal_rcond >= 32. * Value::EPSILON.sqrt())
        {
            return Ok(false);
        }
        self.recover_weak_return(rhs, solution, operation, solved)
    }

    #[cold]
    fn recover_weak_return(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        solved: &Result<(), SolverError>,
    ) -> Result<bool, SolverError> {
        if self.solver_options.circuit_lu_robustness != CircuitLuRobustness::Enhanced
            || self.solver_options.absolute_pivot_tolerance != 0.
            || !matches!(
                solved,
                Ok(())
                    | Err(SolverError::SingularMatrix
                        | SolverError::InaccurateSolution(_)
                        | SolverError::Overflow)
            )
            || self.ncols != self.nrows
            || self.nrows < 2
            || self.check_stamping_error().is_err()
        {
            return Ok(false);
        }
        let reference = match grounded_rc_reference(
            &self.csc,
            &self.residual_layout,
            &self.values,
            Some((&self.values_lo, &[])),
        ) {
            Err(error) => {
                self.found_singular_system = true;
                return Err(error);
            }
            Ok(None) => return Ok(false),
            Ok(r) => r,
        };
        // Reuse the extended factors across drives. If their pivots
        // still lose the shunt, solve for the common voltage explicitly.
        // Every replacement must certify in the original equations.
        let mut candidate = vec![0.; rhs.len()];
        for (b, x) in rhs
            .chunks_exact(self.nrows)
            .zip(candidate.chunks_exact_mut(self.nrows))
        {
            if self.solve_extended_column(b, x, operation, true).is_err()
                || !componentwise_backward_error_with_layout(
                    &self.csc,
                    &self.residual_layout,
                    &self.values,
                    x,
                    b,
                    &mut self.residual_scratch,
                    &mut self.residual_gross_scratch,
                    &mut self.residual_compensation_scratch,
                    &mut self.residual_row_nnz_scratch,
                    operation,
                )
                .is_ok_and(BackwardError::accepted)
            {
                let Some(folded) = self.solve_real_referenced(b, operation, reference) else {
                    return Ok(false);
                };
                x.copy_from_slice(&folded);
            }
        }
        *solution = candidate;
        self.keep_differential_remainders();
        Ok(true)
    }

    #[cold]
    fn retry_differential_columns(
        &mut self,
        rhs: &[Value],
        operation: RealSolveOp,
        solution: &mut Vec<Value>,
    ) -> bool {
        let mut recovered = Vec::with_capacity(rhs.len());
        for drive in rhs.chunks_exact(self.nrows) {
            let Some(column) = self.solve_real_differences(drive, operation) else {
                return false;
            };
            recovered.extend(column);
        }
        *solution = recovered;
        self.keep_differential_remainders();
        true
    }

    #[cold]
    fn solve_real_differences(&self, rhs: &[Value], operation: RealSolveOp) -> Option<Vec<Value>> {
        self.solve_real_referenced(rhs, operation, None)
    }

    #[cold]
    fn solve_real_referenced(
        &self,
        rhs: &[Value],
        operation: RealSolveOp,
        reference: Option<CommonVoltage>,
    ) -> Option<Vec<Value>> {
        if self.solver_options.circuit_lu_robustness != CircuitLuRobustness::Enhanced
            || rhs.len() != self.nrows
            || self.nrows != self.ncols
        {
            return None;
        }
        self.check_stamping_error().ok()?;
        // Even when the ordinary factors only measured stamp errors,
        // a local return path can be entirely in those low parts.
        let low = self.values_lo.as_slice();
        let solution = solve_folded(
            (&self.csc, &self.residual_layout, &self.values),
            rhs,
            operation.into(),
            (low, &[]),
            reference,
            &[],
        )?;
        let candidate = solution.into_iter().map(|x| x.re).collect::<Vec<_>>();
        let error = componentwise_backward_error_with_layout(
            &self.csc,
            &self.residual_layout,
            &self.values,
            &candidate,
            rhs,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            operation,
        )
        .ok()?;
        error.accepted().then_some(candidate)
    }

    /// Solve for each column of `rhs` in extended precision, on the stamps'
    /// exact sums where the matrix holds them. A column that fails leaves its
    /// part of `solution` and what follows it as they were.
    fn solve_extended_columns(
        &mut self,
        rhs: &[Value],
        solution: &mut [Value],
        operation: RealSolveOp,
    ) -> Result<(), SolverError> {
        let n = self.nrows;
        for (rhs, solution) in rhs.chunks_exact(n).zip(solution.chunks_exact_mut(n)) {
            if self.holds_exact_sums
                && let Some(x) = self.solve_real_differences(rhs, operation)
            {
                solution.copy_from_slice(&x);
                continue;
            }
            self.solve_extended_column(rhs, solution, operation, self.holds_exact_sums)?;
        }
        log::debug!(
            "Solved a system of {n} unknowns in extended precision after its pivots lost their digits to cancellation"
        );
        Ok(())
    }

    fn solve_extended_column(
        &mut self,
        rhs: &[Value],
        solution: &mut [Value],
        operation: RealSolveOp,
        with_remainders: bool,
    ) -> Result<(), SolverError> {
        let sums = (
            self.values.as_slice(),
            if with_remainders {
                self.values_lo.as_slice()
            } else {
                &[]
            },
        );
        let side = match operation {
            RealSolveOp::Normal => Side::Normal,
            RealSolveOp::Transpose => Side::Transpose,
        };
        let factors = match &mut self.extended {
            Some(factors) => factors,
            none => none.insert(Box::new(ExtendedLu::new(
                self.nrows,
                self.csc.col_ptr(),
                self.csc.row_idx(),
            )?)),
        };
        factors.solve(sums, rhs, side, solution)
    }

    /// Solve `A x = b` in extended precision, each unknown to its last digit:
    /// on the stamps' exact sums where the matrix holds them, on their rounded
    /// values where it does not. For a caller whose ordinary solve reported an
    /// inaccurate answer. A system that is singular to the precision its sums
    /// are known in is refused.
    pub fn solve_extended(&mut self, rhs: &[Value]) -> Result<Vec<Value>, SolverError> {
        self.check_stamping_error()?;
        if self.nrows != rhs.len() || self.ncols != rhs.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Extended solve requires a square matrix matching RHS size, got {}x{} with RHS {}",
                self.nrows,
                self.ncols,
                rhs.len()
            )));
        }
        let mut solution = vec![0.0; rhs.len()];
        self.solve_extended_columns(rhs, &mut solution, RealSolveOp::Normal)?;
        if self.holds_exact_sums {
            self.unsettled_correction.clear();
        }
        Ok(solution)
    }

    /// Solve as [`Self::solve_sparse_real_into`] does where nothing is out of
    /// the ordinary, which is nearly every solve of a small circuit: the
    /// pivots at hand still suit the values, and the answer passes its
    /// certificate by a wide margin.
    ///
    /// False says that something is, and leaves the solve to that function.
    /// It then finds the factors of these very values, or none it takes for
    /// them, and comes to the result it would have come to alone.
    fn solve_in_steps(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        factorization: FactorizationRequest,
        miss: CertificateMiss,
    ) -> bool {
        let Some(backend) = self.klu.as_mut().filter(|klu| klu.goes_by_steps()) else {
            return false;
        };
        if !self.steps_allowed
            || factorization != FactorizationRequest::Automatic
            || self.stamping_error.is_some()
            || self.partial_pivots.is_some()
            || backend.search_is_due()
            || rhs.len() != self.nrows
            || self.klu_factored_values.len() != self.values.len()
        {
            return false;
        }
        let timing = self.phase_times.is_some();
        let started = phase_clock(timing);
        if !keep_values(
            &mut self.klu_factored_values,
            &self.values,
            &mut self.klu_voltage_drops,
            &self.residual_layout,
        ) {
            if !backend.replay_in_steps(&self.values, miss == CertificateMiss::ReturnToNewton) {
                self.klu_factored_values.clear();
                return false;
            }
            if let Some(times) = self.phase_times.as_mut() {
                times.factor += phase_elapsed(started);
                times.refactorizations += 1;
            }
        }
        let started = phase_clock(timing);
        if !backend.solve_in_steps(rhs, solution) {
            return false;
        }
        if let Some(times) = self.phase_times.as_mut() {
            times.solve += phase_elapsed(started);
        }
        let started = phase_clock(timing);
        if !backend.steps_leave_within(&self.values, rhs, PLAINLY_WITHIN)
            && !componentwise_backward_error_with_layout(
                &self.csc,
                &self.residual_layout,
                &self.values,
                solution,
                rhs,
                &mut self.residual_scratch,
                &mut self.residual_gross_scratch,
                &mut self.residual_compensation_scratch,
                &mut self.residual_row_nnz_scratch,
                RealSolveOp::Normal,
            )
            .is_ok_and(BackwardError::accepted)
        {
            return false;
        }
        if let Some(times) = self.phase_times.as_mut() {
            times.certificate += phase_elapsed(started);
        }
        self.unsettled_correction.clear();
        self.refined_from_rounded_sums = false;
        end_first_assembly_remainders(&mut self.remainders);
        self.holds_exact_sums &= self.tracks_remainders();
        true
    }

    fn solve_sparse_real_into(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        factorization: FactorizationRequest,
        miss: CertificateMiss,
    ) -> Result<(), SolverError> {
        let n = self.nrows;
        self.unsettled_correction.clear();
        self.refined_from_rounded_sums = false;
        self.check_stamping_error()?;

        if n != rhs.len() || self.ncols != rhs.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Matrix size {}x{} doesn't match RHS size {}",
                n,
                self.ncols,
                rhs.len()
            )));
        }

        let circuit_lu = self.solver_options.real_backend != RealSolverBackend::Faer;
        if circuit_lu {
            let started = phase_clock(self.phase_times.is_some());
            let timed_before = self.phase_times.map(|times| times.factor + times.solve);
            let attempt = self.try_solve_klu_operation_into(
                rhs,
                solution,
                RealSolveOp::Normal,
                factorization,
                miss,
            );
            if let (Some(times), Some(timed_before)) = (self.phase_times.as_mut(), timed_before) {
                // What the factor and first solve did not take is the
                // certificate's: the backward error and its refinement.
                let timed = (times.factor + times.solve).saturating_sub(timed_before);
                times.certificate += phase_elapsed(started).saturating_sub(timed);
            }
            match attempt {
                Ok(true) => {
                    if let Some(backend) = self.klu.as_mut().filter(|_| self.steps_allowed) {
                        backend.list_steps_in_time();
                    }
                    return if solution.iter().all(|value| value.is_finite()) {
                        Ok(())
                    } else {
                        Err(SolverError::SingularMatrix)
                    };
                }
                Ok(false) => {}
                Err(error) => return Err(error),
            }
        }

        // The answer is measured against the stamps' exact sums, so they are
        // kept for it from then on. A system without an answer, as one
        // singular without the nodal floor is, leaves the tracking alone.
        let tracking = self.remainders;
        if tracking == RemainderTracking::FirstAssembly {
            self.remainders = RemainderTracking::Measured;
        }
        self.remainders.keep_for_measurement();
        let started = phase_clock(self.phase_times.is_some());
        let solved = self.solve_faer_operation_into_with_floors(
            rhs,
            solution,
            RealSolveOp::Normal,
            None,
            miss,
        );
        if solved.is_ok() {
            self.measure_correction(rhs, solution, |matrix, residual, correction| {
                matrix.correct_on_faer_factors(residual, correction, RealSolveOp::Normal)
            });
        } else {
            self.remainders = tracking;
            end_first_assembly_remainders(&mut self.remainders);
        }
        if let Some(times) = self.phase_times.as_mut() {
            // A fallback after Circuit LU refused is part of certifying the
            // answer; the configured faer backend's solve is its factor.
            let elapsed = phase_elapsed(started);
            if circuit_lu {
                times.certificate += elapsed;
            } else {
                times.factor += elapsed;
            }
        }
        solved
    }

    /// Solve for the correction of the answer the faer factors at hand gave.
    /// The caller judges it, so it carries no certificate of its own.
    fn correct_on_faer_factors(
        &mut self,
        residual: &[Value],
        correction: &mut Vec<Value>,
        operation: RealSolveOp,
    ) -> Result<(), SolverError> {
        let Some(ws) = self.lu.as_mut().filter(|ws| !ws.factored_values.is_empty()) else {
            return Err(SolverError::SingularMatrix);
        };
        let (input_scale, output_scale) = match operation {
            RealSolveOp::Normal => (&ws.row_scale, &ws.col_scale),
            RealSolveOp::Transpose => (&ws.col_scale, &ws.row_scale),
        };
        ws.rhs.resize_with(residual.len(), 1, |_, _| 0.);
        let scaled = ws.rhs.col_as_slice_mut(0);
        for ((scaled, value), scale) in scaled.iter_mut().zip(residual).zip(input_scale) {
            *scaled = value * scale;
        }
        // INVARIANT: see `solve_faer_operation_into_with_floors`. A non-empty
        // value cache proves this workspace contains a successful
        // factorization.
        let factors = sparse_lu::LuRef::new_unchecked(&ws.symbolic, &ws.numeric);
        match operation {
            RealSolveOp::Normal => factors.solve_in_place_with_conj(
                Conj::No,
                ws.rhs.as_mut(),
                get_global_parallelism(),
                MemStack::new(&mut ws.solve_mem),
            ),
            RealSolveOp::Transpose => factors.solve_transpose_in_place_with_conj(
                Conj::No,
                ws.rhs.as_mut(),
                get_global_parallelism(),
                MemStack::new(&mut ws.transpose_solve_mem),
            ),
        }
        correction.clear();
        correction.extend(
            ws.rhs
                .col_as_slice(0)
                .iter()
                .zip(output_scale)
                .map(|(value, scale)| value * scale),
        );
        Ok(())
    }

    /// Leave in [`Self::unsettled_correction`] how far `solution`, an answer
    /// returned as its elimination gave it, lies from the stamps' exact sums.
    /// `solve` answers the same system by the same elimination.
    ///
    /// Circuit LU refuses a pivot that is all rounding. Faer and the dense
    /// elimination divide by it, and the backward error they certify does not
    /// see the answer that makes. The corrections do: a pivot off by a factor
    /// leaves the residual of the stamps' sums off by as much. Faer does not
    /// show its pivots, so each of its answers is measured.
    fn measure_correction(
        &mut self,
        rhs: &[Value],
        solution: &[Value],
        mut solve: impl FnMut(&mut Self, &[Value], &mut Vec<Value>) -> Result<(), SolverError>,
    ) {
        let mut residual = Vec::with_capacity(self.nrows);
        let mut unsettled = std::mem::take(&mut self.unsettled_correction);
        CorrectionTrail::from_unrefined(solution).measure(
            solution,
            |answer, correction| {
                stamped_system_residual(
                    &self.csc,
                    &self.residual_layout,
                    &self.values,
                    &self.values_lo,
                    answer,
                    rhs,
                    &mut residual,
                    RealSolveOp::Normal,
                ) && solve(self, &residual, correction).is_ok()
            },
            &mut unsettled,
        );
        self.unsettled_correction = unsettled;
    }

    /// Form the Newton correction right-hand side `b - A*x` without changing
    /// the stamped absolute system.
    ///
    /// Solving for a correction around the current iterate is algebraically
    /// equivalent to solving `A*x=b` directly, but it preserves substantially
    /// more forward accuracy when the iterate is already close to the answer.
    /// Dynamic-device callers may subsequently replace their own rows with a
    /// constitutive residual evaluated from state differences, avoiding loss
    /// that already occurred while forming a large absolute history source.
    /// While the matrix keeps the stamps' rounding remainders, `A` is their
    /// exact sums, except under the backend-faithful profile.
    pub fn correction_rhs(
        &self,
        rhs: &[Value],
        iterate: &[Value],
    ) -> Result<Vec<Value>, SolverError> {
        self.check_stamping_error()?;
        let mut correction = Vec::with_capacity(self.nrows);
        fill_correction_rhs(
            &self.team,
            &self.residual_layout,
            &self.values,
            self.residual_reads_remainders()
                .then_some(self.values_lo.as_slice()),
            rhs,
            iterate,
            &mut correction,
        )?;
        Ok(correction)
    }

    /// Allocation-free form of [`Self::correction_rhs`].
    ///
    /// `correction` retains its capacity across Newton iterations.
    pub fn correction_rhs_into(
        &mut self,
        rhs: &[Value],
        iterate: &[Value],
        correction: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.check_stamping_error()?;
        // Accumulate every row as a double-double expansion. Newton
        // corrections are most valuable precisely when large KCL terms nearly
        // cancel; ordinary f64 accumulation would round that small residual to
        // the same scale as the forward error we are trying to remove.
        let values_lo = self
            .residual_reads_remainders()
            .then_some(self.values_lo.as_slice());
        fill_correction_rhs(
            &self.team,
            &self.residual_layout,
            &self.values,
            values_lo,
            rhs,
            iterate,
            correction,
        )
    }

    /// Solve through faer's sparse LU in equilibrated coordinates.
    ///
    /// Kept separate from backend selection so solver tests can exercise this
    /// path without mutating the process-wide `RSPICE_SOLVER` policy.
    #[cfg(test)]
    fn solve_faer(&mut self, rhs: &[Value]) -> Result<Vec<Value>, SolverError> {
        let mut solution = Vec::with_capacity(rhs.len());
        self.solve_faer_into(rhs, &mut solution)?;
        Ok(solution)
    }

    fn solve_faer_into(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_faer_operation_into(rhs, solution, RealSolveOp::Normal)
    }

    fn solve_faer_operation_into(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
    ) -> Result<(), SolverError> {
        self.solve_faer_operation_into_with_floors(
            rhs,
            solution,
            operation,
            None,
            CertificateMiss::Refuse,
        )
    }

    fn solve_faer_operation_into_with_floors(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        denominator_floor: Option<&[Value]>,
        miss: CertificateMiss,
    ) -> Result<(), SolverError> {
        let answer =
            self.solve_faer_equilibrated(rhs, solution, operation, denominator_floor, miss);
        if matches!(answer, Ok(()) | Err(SolverError::InaccurateSolution(_)))
            && self.refine_voltage_drop(rhs, solution, operation, DropFactors::Faer)
        {
            return Ok(());
        }
        answer
    }

    fn solve_faer_equilibrated(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        denominator_floor: Option<&[Value]>,
        miss: CertificateMiss,
    ) -> Result<(), SolverError> {
        if denominator_floor.is_some() && operation != RealSolveOp::Normal {
            return Err(SolverError::InvalidCircuit(
                "Real row denominator floors are supported only for A*x=b solves".to_string(),
            ));
        }
        end_first_assembly_remainders(&mut self.remainders);
        self.ensure_lu_workspace()?;

        let par = get_global_parallelism();
        let Self {
            csc,
            residual_layout,
            values,
            lu,
            residual_scratch,
            residual_gross_scratch,
            residual_compensation_scratch,
            residual_row_nnz_scratch,
            newton_certificate_misses,
            ..
        } = self;
        let Some(ws) = lu.as_mut() else {
            return Err(SolverError::SingularMatrix);
        };

        if ws.factored_values.is_empty() || ws.factored_values.as_slice() != values.as_slice() {
            ws.factored_values.clear();
            equilibrate_sparse_system(
                csc,
                values,
                &mut ws.scaled_values,
                &mut ws.row_scale,
                &mut ws.col_scale,
            )?;

            let mat = SparseColMatRef::new(csc.as_ref().as_ref(), ws.scaled_values.as_slice());
            ws.symbolic
                .factorize_numeric_lu(
                    &mut ws.numeric,
                    mat,
                    par,
                    MemStack::new(&mut ws.factor_mem),
                    Default::default(),
                )
                .map_err(map_faer_lu_error)?;
            ws.factored_values.resize(values.len(), 0.0);
            ws.factored_values.copy_from_slice(values);
        }

        // INVARIANT: see the batched path above. A non-empty value cache proves
        // this workspace contains a successful factorization for these values.
        let lu_ref = sparse_lu::LuRef::new_unchecked(&ws.symbolic, &ws.numeric);

        ws.scaled_rhs.resize(rhs.len(), 0.0);
        let rhs_scale = match operation {
            RealSolveOp::Normal => &ws.row_scale,
            RealSolveOp::Transpose => &ws.col_scale,
        };
        for ((scaled_rhs, &rhs_value), &scale) in ws.scaled_rhs.iter_mut().zip(rhs).zip(rhs_scale) {
            *scaled_rhs = rhs_value * scale;
            if !scaled_rhs.is_finite() {
                return Err(SolverError::Overflow);
            }
        }
        if let Some(floor) = denominator_floor {
            scale_real_denominator_floor(floor, &ws.row_scale, &mut ws.scaled_denominator_floor)?;
        }
        let scaled_denominator_floor =
            denominator_floor.map(|_| ws.scaled_denominator_floor.as_slice());
        // A preceding block solve may have left extra columns in either
        // orientation. The scalar solve has scratch for one column only.
        ws.rhs.resize_with(rhs.len(), 1, |_, _| 0.0);
        ws.rhs.col_as_slice_mut(0).copy_from_slice(&ws.scaled_rhs);
        match operation {
            RealSolveOp::Normal => lu_ref.solve_in_place_with_conj(
                Conj::No,
                ws.rhs.as_mut(),
                par,
                MemStack::new(&mut ws.solve_mem),
            ),
            RealSolveOp::Transpose => lu_ref.solve_transpose_in_place_with_conj(
                Conj::No,
                ws.rhs.as_mut(),
                par,
                MemStack::new(&mut ws.transpose_solve_mem),
            ),
        }

        solution.clear();
        solution.extend_from_slice(ws.rhs.col_as_slice(0));
        if solution.iter().any(|value| !value.is_finite()) {
            // Factors that answer nothing are no state for a checkpoint to
            // rebuild.
            ws.factored_values.clear();
            return Err(SolverError::SingularMatrix);
        }

        let mut backward_error = componentwise_backward_error_with_layout_and_floors(
            csc,
            residual_layout,
            &ws.scaled_values,
            solution,
            &ws.scaled_rhs,
            scaled_denominator_floor,
            residual_scratch,
            residual_gross_scratch,
            residual_compensation_scratch,
            residual_row_nnz_scratch,
            operation,
        )?;
        if backward_error.accepted() {
            let solution_scale = match operation {
                RealSolveOp::Normal => &ws.col_scale,
                RealSolveOp::Transpose => &ws.row_scale,
            };
            for (value, &scale) in solution.iter_mut().zip(solution_scale) {
                *value *= scale;
                if !value.is_finite() {
                    return Err(SolverError::Overflow);
                }
            }
            return Ok(());
        }

        const MAX_REFINEMENTS: usize = 5;
        const MIN_IMPROVEMENT_FACTOR: Value = 0.5;
        let mut tried_selective_correction = false;
        for _ in 0..MAX_REFINEMENTS {
            for (scaled_residual, &residual) in ws
                .rhs
                .col_as_slice_mut(0)
                .iter_mut()
                .zip(residual_scratch.iter())
            {
                *scaled_residual = residual;
            }
            match operation {
                RealSolveOp::Normal => lu_ref.solve_in_place_with_conj(
                    Conj::No,
                    ws.rhs.as_mut(),
                    par,
                    MemStack::new(&mut ws.solve_mem),
                ),
                RealSolveOp::Transpose => lu_ref.solve_transpose_in_place_with_conj(
                    Conj::No,
                    ws.rhs.as_mut(),
                    par,
                    MemStack::new(&mut ws.transpose_solve_mem),
                ),
            }

            for (value, &scaled_correction) in solution.iter_mut().zip(ws.rhs.col_as_slice(0)) {
                let refined = *value + scaled_correction;
                if !scaled_correction.is_finite() || !refined.is_finite() {
                    return Err(SolverError::Overflow);
                }
                *value = refined;
            }

            let refined_error = componentwise_backward_error_with_layout_and_floors(
                csc,
                residual_layout,
                &ws.scaled_values,
                solution,
                &ws.scaled_rhs,
                scaled_denominator_floor,
                residual_scratch,
                residual_gross_scratch,
                residual_compensation_scratch,
                residual_row_nnz_scratch,
                operation,
            )?;
            if refined_error.accepted() {
                let solution_scale = match operation {
                    RealSolveOp::Normal => &ws.col_scale,
                    RealSolveOp::Transpose => &ws.row_scale,
                };
                for (value, &scale) in solution.iter_mut().zip(solution_scale) {
                    *value *= scale;
                    if !value.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                }
                return Ok(());
            }
            if refined_error.acceptance_ratio
                >= backward_error.acceptance_ratio * MIN_IMPROVEMENT_FACTOR
            {
                if tried_selective_correction || miss != CertificateMiss::Refuse {
                    backward_error = refined_error;
                    break;
                }
                // Roundoff in a large, already accurate equation can swamp
                // the correction for a weakly coupled homogeneous row. Once
                // on a stall, omit those terms from the correction RHS only.
                // The next certificate still checks every original equation.
                tried_selective_correction = true;
                for ((r, &scale), &nnz) in residual_scratch
                    .iter_mut()
                    .zip(residual_gross_scratch.iter())
                    .zip(residual_row_nnz_scratch.iter())
                {
                    if r.abs() <= backward_error_tolerance(nnz) * scale {
                        *r = 0.0;
                    }
                }
            }
            backward_error = refined_error;
        }

        // Exact zero is invariant under diagonal equilibration. Determine
        // eligibility from the physical operator, then certify the complete
        // diagonally equivalent scaled system before unscaling. This preserves
        // the overflow protection that equilibration provides.
        if canonicalize_real_homogeneous_zero_constraints(
            csc,
            residual_layout,
            values,
            rhs,
            solution,
            operation,
        ) {
            let canonical_error = componentwise_backward_error_with_layout_and_floors(
                csc,
                residual_layout,
                &ws.scaled_values,
                solution,
                &ws.scaled_rhs,
                scaled_denominator_floor,
                residual_scratch,
                residual_gross_scratch,
                residual_compensation_scratch,
                residual_row_nnz_scratch,
                operation,
            )?;
            if canonical_error.accepted() {
                let solution_scale = match operation {
                    RealSolveOp::Normal => &ws.col_scale,
                    RealSolveOp::Transpose => &ws.row_scale,
                };
                for (value, &scale) in solution.iter_mut().zip(solution_scale) {
                    *value *= scale;
                    if !value.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                }
                return Ok(());
            }
            backward_error = canonical_error;
        }

        // An unexcited cycle has no singleton to seed the projection above.
        // Weigh its remnants in the scaled coordinates the certificate uses.
        if let Some(projected) =
            zero_real_lu_remnants(csc, &ws.scaled_values, &ws.scaled_rhs, solution, operation)
        {
            let projected_error = componentwise_backward_error_with_layout_and_floors(
                csc,
                residual_layout,
                &ws.scaled_values,
                &projected,
                &ws.scaled_rhs,
                scaled_denominator_floor,
                residual_scratch,
                residual_gross_scratch,
                residual_compensation_scratch,
                residual_row_nnz_scratch,
                operation,
            )?;
            if projected_error.accepted() {
                let solution_scale = match operation {
                    RealSolveOp::Normal => &ws.col_scale,
                    RealSolveOp::Transpose => &ws.row_scale,
                };
                solution.clear();
                for (&value, &scale) in projected.iter().zip(solution_scale) {
                    let value = value * scale;
                    if !value.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                    solution.push(value);
                }
                return Ok(());
            }
        }

        let solution_scale = match operation {
            RealSolveOp::Normal => &ws.col_scale,
            RealSolveOp::Transpose => &ws.row_scale,
        };
        for (value, &scale) in solution.iter_mut().zip(solution_scale) {
            *value *= scale;
            if !value.is_finite() {
                return Err(SolverError::Overflow);
            }
        }
        if miss == CertificateMiss::ReturnToNewton && operation == RealSolveOp::Normal {
            newton_certificate_misses.record(backward_error, csc.nrows());
            return Ok(());
        }
        Err(SolverError::InaccurateSolution(
            backward_error.componentwise,
        ))
    }

    /// Default KLU-class real solve used by focused backend tests.
    #[cfg(test)]
    fn try_solve_klu_into(&mut self, rhs: &[Value], solution: &mut Vec<Value>) -> bool {
        self.try_solve_klu_operation_into(
            rhs,
            solution,
            RealSolveOp::Normal,
            FactorizationRequest::Automatic,
            CertificateMiss::Refuse,
        )
        .is_ok_and(|accepted| accepted)
    }

    /// Above this order a Newton iteration does not hand a system Circuit LU
    /// found numerically singular to faer. ngspice and Spectre fail such an
    /// iterate, and the step is cut or the next continuation aid takes over.
    /// faer's general sparse LU costs a hundred times Circuit LU's on a large
    /// circuit, 35 s a solve at 47 000 unknowns, for an iterate whose
    /// Jacobian is singular to working precision. Below the order it costs
    /// tens of milliseconds and stays as a safety net.
    const NEWTON_GENERAL_LU_FALLBACK_MAX_ORDER: usize = 1000;

    /// Solve through Circuit LU. `Ok(false)` leaves the system to faer.
    ///
    /// The ordinary factors hold their pivots near the diagonal, where the
    /// column order keeps the fill low. A Newton iterate whose Jacobian needs
    /// other pivots goes to [`PartialPivotLu`], and so do the iterations after
    /// it until their pivots settle. The profiles that reproduce another
    /// solver keep to that solver's algorithm.
    fn try_solve_klu_operation_into(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        factorization: FactorizationRequest,
        miss: CertificateMiss,
    ) -> Result<bool, SolverError> {
        let options = &self.solver_options;
        let any_pivots = miss == CertificateMiss::ReturnToNewton
            && operation == RealSolveOp::Normal
            && factorization == FactorizationRequest::Automatic
            && options.circuit_lu_robustness == CircuitLuRobustness::Enhanced
            && options.numeric_factorization == NumericFactorizationPolicy::ReusePivotSequence
            && options.circuit_lu_orientation == CircuitLuOrientation::Native;
        if any_pivots
            && self
                .partial_pivots
                .as_ref()
                .is_some_and(|lu| lu.in_charge())
            && let Some(error) = self.solve_with_partial_pivots(rhs, solution)
        {
            self.record_newton_candidate(error);
            return Ok(true);
        }
        // Where those pivots are in charge and cannot factor this Jacobian,
        // the ordinary factors decide whether anything can.
        let candidate = match self.solve_with_ordinary_pivots(
            rhs,
            solution,
            operation,
            factorization,
            miss,
            any_pivots,
        )? {
            OrdinaryPivots::Answered => {
                if operation == RealSolveOp::Transpose || !self.klu_voltage_drops.is_empty() {
                    self.refine_voltage_drop(rhs, solution, operation, DropFactors::Klu);
                }
                if let Some(partial) = self.partial_pivots.as_mut() {
                    partial.ordinary_factors_answered();
                }
                return Ok(true);
            }
            OrdinaryPivots::Refused => return Ok(false),
            OrdinaryPivots::Unsuited(candidate) => candidate,
        };
        self.partial_pivots
            .get_or_insert_with(Default::default)
            .take_charge();
        // No later request may take factors of an earlier Jacobian, or of
        // pivots given up here, for this system's.
        if let Some(ordinary) = self.klu.as_mut() {
            ordinary.discard_factors();
        }
        self.klu_factored_values.clear();
        // Each solve below reports how far its own answer is from settled; a
        // candidate that stands takes its report back.
        let kept_unsettled = std::mem::take(&mut self.unsettled_correction);
        let mut fresh = Vec::new();
        if let Some(error) = self.solve_with_partial_pivots(rhs, &mut fresh) {
            let error = match candidate {
                Some(kept) if kept.acceptance_ratio <= error.acceptance_ratio => {
                    self.unsettled_correction = kept_unsettled;
                    kept
                }
                _ => {
                    *solution = fresh;
                    error
                }
            };
            self.record_newton_candidate(error);
            return Ok(true);
        }
        // Neither can: rebuild the ordinary factors with maximum partial
        // pivots, whatever they fill.
        let rebuilt =
            self.solve_with_ordinary_pivots(rhs, &mut fresh, operation, factorization, miss, false);
        let Some(kept) = candidate else {
            let answered = matches!(rebuilt?, OrdinaryPivots::Answered);
            if answered {
                *solution = fresh;
            }
            return Ok(answered);
        };
        // A finite candidate stands when the rebuilt factors do no better.
        if !matches!(rebuilt, Ok(OrdinaryPivots::Answered)) {
            self.unsettled_correction = kept_unsettled;
            self.record_newton_candidate(kept);
        } else if componentwise_backward_error_with_layout(
            &self.csc,
            &self.residual_layout,
            &self.values,
            &fresh,
            rhs,
            &mut self.residual_scratch,
            &mut self.residual_gross_scratch,
            &mut self.residual_compensation_scratch,
            &mut self.residual_row_nnz_scratch,
            operation,
        )
        .is_ok_and(|error| error.acceptance_ratio < kept.acceptance_ratio)
        {
            *solution = fresh;
        } else {
            self.unsettled_correction = kept_unsettled;
        }
        Ok(true)
    }

    fn latch_remainders(&mut self) {
        latch_remainders(
            &mut self.remainders,
            &mut self.values_lo,
            &mut self.holds_exact_sums,
        );
    }

    /// Note what a Newton iteration was handed: a miss of the certificate is
    /// counted, and keeps the stamps' remainders for the next assembly.
    fn record_newton_candidate(&mut self, error: BackwardError) {
        self.latch_remainders();
        if !error.accepted() {
            self.newton_certificate_misses.record(error, self.nrows);
        }
    }

    /// Solve a Newton iteration's system with [`PartialPivotLu`] and return
    /// the candidate's backward error. `None`, with those factors out of
    /// charge, when they cannot factor it or give no finite candidate. Leaves
    /// [`Self::unsettled_correction`] of that candidate.
    fn solve_with_partial_pivots(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
    ) -> Option<BackwardError> {
        self.unsettled_correction.clear();
        let remainders_kept = self.remainders.serves_refinement();
        if !remainders_kept {
            self.latch_remainders();
        }
        let partial = self.partial_pivots.as_mut()?;
        let timing = self.phase_times.is_some();
        let started = phase_clock(timing);
        let factored = partial.factor(
            &self.csc,
            &self.values,
            &self.values_lo,
            self.solver_options,
        );
        if let Some(times) = self.phase_times.as_mut() {
            times.factor += phase_elapsed(started);
            times.factorizations += u64::from(matches!(factored, Ok(true)));
        }
        let (factors, layout) = partial.factors();
        let system = RealSystem {
            csc: &self.csc,
            residual_layout: &self.residual_layout,
            nonzero_layout: layout.unwrap_or(&self.residual_layout),
            values: &self.values,
            values_lo: &self.values_lo,
            rhs,
            operation: RealSolveOp::Normal,
        };
        let error = factored.ok().and_then(|_| {
            system.solve_with_fresh_factors(
                factors,
                solution,
                &mut self.unsettled_correction,
                &mut RefinementScratch {
                    residual: &mut self.residual_scratch,
                    gross: &mut self.residual_gross_scratch,
                    compensation: &mut self.residual_compensation_scratch,
                    row_nnz: &mut self.residual_row_nnz_scratch,
                    correction: &mut self.klu_correction_scratch,
                },
            )
        });
        self.refined_from_rounded_sums |= !remainders_kept && factors.fresh_pivots_lost_digits();
        if error.is_none() {
            partial.release();
        }
        error
    }

    /// Solve with the factors that keep their pivots near the diagonal.
    ///
    /// `any_pivots` says that the caller has other factors for a Newton
    /// iterate these do not suit: they then give the iterate up where they
    /// would otherwise rebuild with maximum partial pivots, whose fill in
    /// this column order has no useful bound. Leaves
    /// [`Self::unsettled_correction`] of the solution.
    fn solve_with_ordinary_pivots(
        &mut self,
        rhs: &[Value],
        solution: &mut Vec<Value>,
        operation: RealSolveOp,
        factorization: FactorizationRequest,
        miss: CertificateMiss,
        any_pivots: bool,
    ) -> Result<OrdinaryPivots, SolverError> {
        self.unsettled_correction.clear();
        let Self {
            nrows,
            csc,
            residual_layout,
            values,
            values_lo,
            remainders,
            holds_exact_sums,
            klu,
            team,
            klu_factored_values,
            klu_voltage_drops,
            klu_oriented_values,
            solver_options,
            residual_scratch,
            residual_gross_scratch,
            residual_compensation_scratch,
            residual_row_nnz_scratch,
            klu_correction_scratch,
            unsettled_correction,
            refined_from_rounded_sums,
            pivot_searches,
            newton_certificate_misses,
            phase_times,
            ..
        } = self;
        let n = *nrows;
        let faithful = solver_options.circuit_lu_robustness == CircuitLuRobustness::BackendFaithful;
        let timing = phase_times.is_some();
        let factor_started = phase_clock(timing);
        // A large Newton iterate whose system Circuit LU finds numerically
        // singular fails rather than falling back to faer. A non-finite factor
        // or solve and a failed growth retry are that same singularity at
        // working precision, so all three fail it as a singular matrix.
        let newton_fails_closed = miss == CertificateMiss::ReturnToNewton
            && n > Self::NEWTON_GENERAL_LU_FALLBACK_MAX_ORDER;
        let singular_newton_iterate = |error: &SolverError| {
            newton_fails_closed
                && matches!(
                    error,
                    SolverError::SingularMatrix | SolverError::Overflow | SolverError::PivotGrowth
                )
        };

        let backend = klu.get_or_insert_with(crate::KluSolver::new);
        backend.set_team(team);
        if let Err(error) = configure_klu_backend(backend, *solver_options) {
            return if faithful {
                Err(error)
            } else {
                Ok(OrdinaryPivots::Refused)
            };
        }
        let values_current = values_bitwise_equal(klu_factored_values, values);
        let action = klu_numeric_action(
            backend,
            values_current,
            solver_options.numeric_factorization,
            factorization,
        )?;
        let search_due = factorization == FactorizationRequest::Automatic
            && !faithful
            && backend.search_is_due();
        let action = if search_due {
            KluNumericAction::Factor
        } else {
            action
        };
        let (col_ptr, row_idx, factor_values) = prepare_klu_input(
            solver_options.circuit_lu_orientation,
            csc,
            residual_layout,
            values,
            klu_oriented_values,
            action != KluNumericAction::Reuse,
        );
        if !backend.is_analyzed_for(n)
            && let Err(error) = backend.analyze(n, col_ptr, row_idx)
        {
            klu_factored_values.clear();
            return if faithful {
                Err(error)
            } else {
                Ok(OrdinaryPivots::Refused)
            };
        }
        let newton = any_pivots && action != KluNumericAction::Reuse;
        let factored = if newton {
            factor_newton_iterate(backend, factor_values, search_due)
        } else {
            apply_klu_numeric_action(
                backend,
                factor_values,
                action,
                solver_options.circuit_lu_robustness,
                miss == CertificateMiss::ReturnToNewton,
            )
        };
        if search_due {
            backend.settle_repairs();
        }
        *pivot_searches += u64::from(pivots_replaced(backend, action));
        if newton && matches!(factored, Err(SolverError::PivotGrowth)) {
            return Ok(OrdinaryPivots::Unsuited(None));
        }
        if let Some(times) = phase_times.as_mut() {
            times.factor += phase_elapsed(factor_started);
            if factored.is_ok() {
                match action {
                    KluNumericAction::Reuse => {}
                    KluNumericAction::Refactor if backend.replays_pivots() => {
                        times.refactorizations += 1;
                    }
                    KluNumericAction::Refactor | KluNumericAction::Factor => {
                        times.factorizations += 1;
                    }
                }
            }
        }
        if let Err(error) = factored {
            // A numeric failure belongs to this changing Jacobian, not to the
            // frozen sparsity pattern: the next solve retries Circuit LU after
            // faer's per-solve fallback.
            klu_factored_values.clear();
            if faithful {
                return Err(error);
            }
            if singular_newton_iterate(&error) {
                return Err(SolverError::SingularMatrix);
            }
            static FALLBACK_LOGGED: std::sync::Once = std::sync::Once::new();
            FALLBACK_LOGGED.call_once(|| {
                log::warn!("klu backend could not factor this system; using faer fallback");
            });
            return Ok(OrdinaryPivots::Refused);
        }
        if action != KluNumericAction::Reuse && !values_current {
            keep_values(
                klu_factored_values,
                values,
                klu_voltage_drops,
                residual_layout,
            );
        }
        let backend_operation = operation.for_circuit_lu(solver_options.circuit_lu_orientation);
        let solve_started = phase_clock(timing);
        let solve_result = match backend_operation {
            RealSolveOp::Normal => backend.solve(rhs, solution),
            RealSolveOp::Transpose => backend.solve_transpose(rhs, solution),
        };
        if let Some(times) = phase_times.as_mut() {
            times.solve += phase_elapsed(solve_started);
        }
        if let Err(error) = solve_result {
            return if faithful {
                Err(error)
            } else if singular_newton_iterate(&error) {
                Err(SolverError::SingularMatrix)
            } else {
                Ok(OrdinaryPivots::Refused)
            };
        }
        // A pivot that lost its digits leaves an error no residual test sees,
        // and Newton cycles on it or settles on an operating point the stamps
        // do not describe. The backend-faithful profile returns the backend's
        // own answer, as Xyce does, and Newton follows Xyce's path with it: it
        // is measured, for the test that accepts an iterate, and not refined.
        let lost_digits = backend.pivots_lost_digits(factor_values);
        let remainders_kept = remainders.serves_refinement();
        if lost_digits {
            // A certified solve may have to recover a whole passive
            // return from the low parts of the current assembly.
            if !remainders_kept
                && !faithful
                && miss == CertificateMiss::Refuse
                && solver_options.absolute_pivot_tolerance == 0.
                && weak_resistive_network(csc, residual_layout, values).is_some()
            {
                *remainders = RemainderTracking::Latched;
            }
            latch_remainders(remainders, values_lo, holds_exact_sums);
        }
        if faithful && lost_digits {
            measure_unrefined_solution(
                backend,
                backend_operation,
                csc,
                residual_layout,
                values,
                values_lo,
                rhs,
                solution,
                residual_scratch,
                unsettled_correction,
                operation,
            );
        } else if lost_digits {
            let (steps, correction) = refine_cancelled_solution(
                backend,
                backend_operation,
                csc,
                residual_layout,
                values,
                values_lo,
                rhs,
                solution,
                residual_scratch,
                klu_correction_scratch,
                residual_gross_scratch,
                residual_compensation_scratch,
                unsettled_correction,
                operation,
            );
            *refined_from_rounded_sums = !remainders_kept;
            log::debug!(
                "Circuit LU refined a solve of {n} unknowns whose pivots lost digits to cancellation: {steps} steps, last componentwise correction {correction:.3e}"
            );
        } else {
            end_first_assembly_remainders(remainders);
        }
        if faithful {
            // The backend's own answer, except that an unknown the system's
            // homogeneous equations prove zero is returned as exact zero, as
            // the certified path returns it. The pivots can leave a rounding
            // unit there, and a large conductance on that unknown's row turns
            // it into a residual no Newton test passes.
            canonicalize_real_homogeneous_zero_constraints(
                csc,
                residual_layout,
                values,
                rhs,
                solution,
                operation,
            );
            return Ok(OrdinaryPivots::Answered);
        }
        // Most solves of a small system pass by a wide margin.
        let rows = NormalRows {
            layout: residual_layout,
            values,
            solution,
            rhs,
            denominator_floor: None,
        };
        if operation == RealSolveOp::Normal
            && residual_layout.batches.len() <= 2
            && rows.plainly_accepted()
        {
            return Ok(OrdinaryPivots::Answered);
        }
        let mut backward_error = match componentwise_backward_error_impl(
            Some(team),
            csc,
            Some(residual_layout),
            values,
            solution,
            rhs,
            None,
            residual_scratch,
            residual_gross_scratch,
            residual_compensation_scratch,
            residual_row_nnz_scratch,
            operation,
        ) {
            Ok(error) => error,
            Err(_) => return Ok(OrdinaryPivots::Refused),
        };
        if backward_error.accepted() {
            return Ok(OrdinaryPivots::Answered);
        }
        latch_remainders(remainders, values_lo, holds_exact_sums);
        let mut candidate_error = backward_error;

        // KLU's unscaled factors are substantially faster on the ordinary
        // Newton hot path, but ill-scaled MNA rows (for example a 1e12-ohm
        // bias path beside ideal source constraints) can require refinement.
        // Reuse the same factors to solve A*delta = b-A*x, and accept only a
        // componentwise backward error comparable to the equilibrated faer
        // backend. Failure falls through to faer instead of exposing a
        // finite-but-inaccurate circuit state.
        const MAX_KLU_REFINEMENTS: u32 = 5;
        const MIN_IMPROVEMENT_FACTOR: Value = 0.5;
        for step in 1..=MAX_KLU_REFINEMENTS {
            let correction_result = match backend_operation {
                RealSolveOp::Normal => backend.solve(residual_scratch, klu_correction_scratch),
                RealSolveOp::Transpose => {
                    backend.solve_transpose(residual_scratch, klu_correction_scratch)
                }
            };
            if let Err(error) = correction_result {
                return if singular_newton_iterate(&error) {
                    Err(SolverError::SingularMatrix)
                } else {
                    Ok(OrdinaryPivots::Refused)
                };
            }
            for (value, &delta) in solution.iter_mut().zip(klu_correction_scratch.iter()) {
                let refined = *value + delta;
                if !delta.is_finite() || !refined.is_finite() {
                    return if newton_fails_closed {
                        Err(SolverError::SingularMatrix)
                    } else {
                        Ok(OrdinaryPivots::Refused)
                    };
                }
                *value = refined;
            }
            let refined_error = match componentwise_backward_error_with_layout(
                csc,
                residual_layout,
                values,
                solution,
                rhs,
                residual_scratch,
                residual_gross_scratch,
                residual_compensation_scratch,
                residual_row_nnz_scratch,
                operation,
            ) {
                Ok(error) => error,
                Err(_) => return Ok(OrdinaryPivots::Refused),
            };
            if refined_error.accepted() {
                backend.note_repair(step);
                return Ok(OrdinaryPivots::Answered);
            }
            candidate_error = refined_error;
            if refined_error.acceptance_ratio
                >= backward_error.acceptance_ratio * MIN_IMPROVEMENT_FACTOR
            {
                break;
            }
            backward_error = refined_error;
        }
        if canonicalize_real_homogeneous_zero_constraints(
            csc,
            residual_layout,
            values,
            rhs,
            solution,
            operation,
        ) {
            let canonical_error = match componentwise_backward_error_with_layout(
                csc,
                residual_layout,
                values,
                solution,
                rhs,
                residual_scratch,
                residual_gross_scratch,
                residual_compensation_scratch,
                residual_row_nnz_scratch,
                operation,
            ) {
                Ok(error) => error,
                Err(_) => return Ok(OrdinaryPivots::Refused),
            };
            if canonical_error.accepted() {
                return Ok(OrdinaryPivots::Answered);
            }
            candidate_error = canonical_error;
        }
        if miss == CertificateMiss::Refuse {
            // An unexcited cycle's LU remnants are left to the faer fallback,
            // which projects them only once its own certificate has failed.
            // Projecting them here would replace a solve that faer certifies.
            return Ok(OrdinaryPivots::Refused);
        }

        // Pivots reused from an earlier Jacobian may no longer suit this one.
        // Re-pivot once when they show damaging growth, as a SPICE sparse
        // solver reorders when a reused pivot fails; keep whichever candidate
        // has the smaller backward error.
        if backend.reused_pivots_show_damaging_growth(factor_values) {
            let repivot_started = phase_clock(timing);
            *pivot_searches += 1;
            if any_pivots {
                let repivoted = backend.factor_refusing_growth(factor_values);
                if let Some(times) = phase_times.as_mut() {
                    times.factor += phase_elapsed(repivot_started);
                    times.factorizations += u64::from(repivoted.is_ok());
                }
                let system = RealSystem {
                    csc,
                    residual_layout,
                    nonzero_layout: residual_layout,
                    values,
                    values_lo,
                    rhs,
                    operation,
                };
                let (mut fresh, mut unsettled) = (Vec::new(), Vec::new());
                if repivoted.is_ok()
                    && let Some(error) = system.solve_with_fresh_factors(
                        backend,
                        &mut fresh,
                        &mut unsettled,
                        &mut RefinementScratch {
                            residual: residual_scratch,
                            gross: residual_gross_scratch,
                            compensation: residual_compensation_scratch,
                            row_nnz: residual_row_nnz_scratch,
                            correction: klu_correction_scratch,
                        },
                    )
                    && error.acceptance_ratio < candidate_error.acceptance_ratio
                {
                    *solution = fresh;
                    *unsettled_correction = unsettled;
                    *refined_from_rounded_sums |=
                        !remainders_kept && backend.fresh_pivots_lost_digits();
                    candidate_error = error;
                }
                return Ok(if candidate_error.accepted() {
                    OrdinaryPivots::Answered
                } else {
                    OrdinaryPivots::Unsuited(Some(candidate_error))
                });
            }
            let repivoted = backend
                .factor(factor_values)
                .and_then(|()| match backend_operation {
                    RealSolveOp::Normal => backend.solve(rhs, klu_correction_scratch),
                    RealSolveOp::Transpose => backend.solve_transpose(rhs, klu_correction_scratch),
                });
            if let Some(times) = phase_times.as_mut() {
                times.factor += phase_elapsed(repivot_started);
                times.factorizations += u64::from(repivoted.is_ok());
            }
            if repivoted.is_err() {
                klu_factored_values.clear();
            } else if klu_correction_scratch.iter().all(|value| value.is_finite())
                && let Ok(repivoted_error) = componentwise_backward_error_with_layout(
                    csc,
                    residual_layout,
                    values,
                    klu_correction_scratch,
                    rhs,
                    residual_scratch,
                    residual_gross_scratch,
                    residual_compensation_scratch,
                    residual_row_nnz_scratch,
                    operation,
                )
                && repivoted_error.acceptance_ratio < candidate_error.acceptance_ratio
            {
                solution.copy_from_slice(klu_correction_scratch);
                unsettled_correction.clear();
                if backend.fresh_pivots_lost_digits() {
                    *refined_from_rounded_sums |= !remainders_kept;
                    measure_unrefined_solution(
                        backend,
                        backend_operation,
                        csc,
                        residual_layout,
                        values,
                        values_lo,
                        rhs,
                        solution,
                        residual_scratch,
                        unsettled_correction,
                        operation,
                    );
                }
                if repivoted_error.accepted() {
                    return Ok(OrdinaryPivots::Answered);
                }
                candidate_error = repivoted_error;
            }
        }
        newton_certificate_misses.record(candidate_error, n);
        Ok(OrdinaryPivots::Answered)
    }

    /// Solve Ax = b via dense Gaussian elimination.
    ///
    /// This is used as a high-stability fallback for small linear systems with
    /// strong transformer/coupling fill-in where sparse LU can become noisy.
    /// Like the sparse solves it leaves [`Self::unsettled_correction`].
    pub fn solve_dense(&mut self, rhs: &[Value]) -> Result<Vec<Value>, SolverError> {
        self.check_stamping_error()?;
        if self.nrows != rhs.len() || self.ncols != rhs.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Dense solve requires a square matrix matching RHS size, got {}x{} with RHS {}",
                self.nrows,
                self.ncols,
                rhs.len()
            )));
        }

        self.unsettled_correction.clear();
        self.refined_from_rounded_sums = false;
        let mut eliminated = rhs.to_vec();
        let factors = DenseFactors::eliminate(self.to_dense_real(), &mut eliminated)?;
        let mut solution = factors.back_substitute(&eliminated)?;
        self.refine_voltage_drop(
            rhs,
            &mut solution,
            RealSolveOp::Normal,
            DropFactors::Dense(&factors),
        );
        let solution = self.certify_dense_solution(rhs, solution)?;
        if factors.lost_digits(&self.csc, &self.values) {
            self.remainders.keep_for_measurement();
            self.measure_correction(rhs, &solution, |_, residual, correction| {
                *correction = factors.solve(residual.to_vec())?;
                Ok(())
            });
        }
        Ok(solution)
    }

    /// Certify a dense solution of `A*x = b` against the original sparse
    /// system. Only after that certificate fails are the zeros an equation
    /// proves (a homogeneous chain, then an unexcited block's LU remnants)
    /// projected, each followed by a certificate of the whole system.
    fn certify_dense_solution(
        &self,
        rhs: &[Value],
        mut solution: Vec<Value>,
    ) -> Result<Vec<Value>, SolverError> {
        let mut residual = Vec::new();
        let mut denominator = Vec::new();
        let mut compensation = Vec::new();
        let mut row_nnz = Vec::new();
        let mut backward_error = componentwise_backward_error_with_layout(
            &self.csc,
            &self.residual_layout,
            &self.values,
            &solution,
            rhs,
            &mut residual,
            &mut denominator,
            &mut compensation,
            &mut row_nnz,
            RealSolveOp::Normal,
        )?;
        if backward_error.accepted() {
            return Ok(solution);
        }
        if canonicalize_real_homogeneous_zero_constraints(
            &self.csc,
            &self.residual_layout,
            &self.values,
            rhs,
            &mut solution,
            RealSolveOp::Normal,
        ) {
            let canonical_error = componentwise_backward_error_with_layout(
                &self.csc,
                &self.residual_layout,
                &self.values,
                &solution,
                rhs,
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
                RealSolveOp::Normal,
            )?;
            if canonical_error.accepted() {
                return Ok(solution);
            }
            backward_error = canonical_error;
        }
        if let Some(projected) =
            zero_real_lu_remnants(&self.csc, &self.values, rhs, &solution, RealSolveOp::Normal)
            && componentwise_backward_error_with_layout(
                &self.csc,
                &self.residual_layout,
                &self.values,
                &projected,
                rhs,
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
                RealSolveOp::Normal,
            )?
            .accepted()
        {
            return Ok(projected);
        }
        Err(SolverError::InaccurateSolution(
            backward_error.componentwise,
        ))
    }
}

//=============================================================================
// Complex Matrix for AC Analysis
//=============================================================================

use num_complex::Complex64;

/// Faer's complex LU with the scratch its factor and solves need.
struct FaerComplexFactors {
    symbolic: Arc<sparse_lu::SymbolicLu<usize>>,
    numeric: sparse_lu::NumericLu<usize, Complex64>,
    factor_mem: MemBuffer,
    solve_mem: MemBuffer,
    transpose_solve_mem: MemBuffer,
    solve_rhs_capacity: usize,
    transpose_rhs_capacity: usize,
}

impl FaerComplexFactors {
    fn new(symbolic: Arc<sparse_lu::SymbolicLu<usize>>) -> Result<Self, SolverError> {
        let par = get_global_parallelism();
        let factor_mem = MemBuffer::try_new(
            symbolic.factorize_numeric_lu_scratch::<Complex64>(par, Default::default()),
        )
        .map_err(|_| SolverError::OutOfMemory)?;
        let solve_mem = MemBuffer::try_new(symbolic.solve_in_place_scratch::<Complex64>(1, par))
            .map_err(|_| SolverError::OutOfMemory)?;
        let transpose_solve_mem =
            MemBuffer::try_new(symbolic.solve_transpose_in_place_scratch::<Complex64>(1, par))
                .map_err(|_| SolverError::OutOfMemory)?;
        Ok(Self {
            symbolic,
            numeric: sparse_lu::NumericLu::new(),
            factor_mem,
            solve_mem,
            transpose_solve_mem,
            solve_rhs_capacity: 1,
            transpose_rhs_capacity: 1,
        })
    }

    fn factor(
        &mut self,
        csc: &SymbolicSparseColMat<usize>,
        scaled_values: &[Complex64],
    ) -> Result<(), SolverError> {
        let matrix = SparseColMatRef::new(csc.as_ref(), scaled_values);
        self.symbolic
            .factorize_numeric_lu(
                &mut self.numeric,
                matrix,
                get_global_parallelism(),
                MemStack::new(&mut self.factor_mem),
                Default::default(),
            )
            .map_err(map_faer_lu_error)?;
        Ok(())
    }

    fn solve_in_place(
        &mut self,
        rhs: &mut Mat<Complex64>,
        operation: ComplexSolveOp,
    ) -> Result<(), SolverError> {
        let par = get_global_parallelism();
        let rhs_count = rhs.ncols();
        match operation {
            ComplexSolveOp::Normal if rhs_count > self.solve_rhs_capacity => {
                self.solve_mem = MemBuffer::try_new(
                    self.symbolic
                        .solve_in_place_scratch::<Complex64>(rhs_count, par),
                )
                .map_err(|_| SolverError::OutOfMemory)?;
                self.solve_rhs_capacity = rhs_count;
            }
            ComplexSolveOp::Transpose if rhs_count > self.transpose_rhs_capacity => {
                self.transpose_solve_mem = MemBuffer::try_new(
                    self.symbolic
                        .solve_transpose_in_place_scratch::<Complex64>(rhs_count, par),
                )
                .map_err(|_| SolverError::OutOfMemory)?;
                self.transpose_rhs_capacity = rhs_count;
            }
            _ => {}
        }
        // INVARIANT: `numeric` came from `symbolic.factorize_numeric_lu` on
        // this pattern; the caller solves only while `factorization_valid`.
        let lu = sparse_lu::LuRef::new_unchecked(&self.symbolic, &self.numeric);
        match operation {
            ComplexSolveOp::Normal => lu.solve_in_place_with_conj(
                Conj::No,
                rhs.as_mut(),
                par,
                MemStack::new(&mut self.solve_mem),
            ),
            ComplexSolveOp::Transpose => lu.solve_transpose_in_place_with_conj(
                Conj::No,
                rhs.as_mut(),
                par,
                MemStack::new(&mut self.transpose_solve_mem),
            ),
        }
        Ok(())
    }
}

/// Circuit LU on the real equivalent of a complex system,
/// `[A_r -A_i; A_i A_r] [x_r; x_i] = [b_r; b_i]`.
struct RealEquivalentFactors {
    klu: crate::KluSolver,
    values: Vec<Value>,
    rhs: Vec<Value>,
    solution: Vec<Value>,
    /// Whether the current factors replay pivots chosen at an earlier point.
    pivots_reused: bool,
}

/// The CSC pattern of the real equivalent. Both of its halves carry a complex
/// column's rows twice, once on the real equations and once on the imaginary
/// ones.
fn real_equivalent_pattern(
    csc: &SymbolicSparseColMat<usize>,
) -> Result<(Vec<usize>, Vec<usize>), SolverError> {
    let n = csc.nrows();
    let nnz = csc.row_idx().len();
    let order = n.checked_mul(2).ok_or(SolverError::OutOfMemory)?;
    let entries = nnz.checked_mul(4).ok_or(SolverError::OutOfMemory)?;
    let mut col_ptr = Vec::new();
    col_ptr
        .try_reserve_exact(order + 1)
        .map_err(|_| SolverError::OutOfMemory)?;
    let mut row_idx = Vec::new();
    row_idx
        .try_reserve_exact(entries)
        .map_err(|_| SolverError::OutOfMemory)?;
    col_ptr.push(0);
    for _ in 0..2 {
        for col in 0..n {
            let rows = &csc.row_idx()[csc.col_ptr()[col]..csc.col_ptr()[col + 1]];
            row_idx.extend_from_slice(rows);
            row_idx.extend(rows.iter().map(|&row| row + n));
            col_ptr.push(row_idx.len());
        }
    }
    Ok((col_ptr, row_idx))
}

/// Lay complex values out on the pattern of [`real_equivalent_pattern`].
fn fill_real_equivalent(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Complex64],
    equivalent: &mut [Value],
) {
    let col_ptr = csc.col_ptr();
    let (left, right) = equivalent.split_at_mut(2 * values.len());
    let mut at = 0;
    for col in 0..csc.ncols() {
        let column = &values[col_ptr[col]..col_ptr[col + 1]];
        let next = at + 2 * column.len();
        let (left_re, left_im) = left[at..next].split_at_mut(column.len());
        let (right_im, right_re) = right[at..next].split_at_mut(column.len());
        for (entry, value) in column.iter().enumerate() {
            left_re[entry] = value.re;
            left_im[entry] = value.im;
            right_im[entry] = -value.im;
            right_re[entry] = value.re;
        }
        at = next;
    }
}

/// The sign of the imaginary halves of an equivalent solve. `A^T x = b` is the
/// transpose of the equivalent acting on `[x_r; -x_i]` with the right-hand side
/// `[b_r; -b_i]`.
fn imaginary_sign(operation: ComplexSolveOp) -> Value {
    match operation {
        ComplexSolveOp::Normal => 1.0,
        ComplexSolveOp::Transpose => -1.0,
    }
}

impl RealEquivalentFactors {
    fn new(csc: &SymbolicSparseColMat<usize>, options: SolverOptions) -> Result<Self, SolverError> {
        let (col_ptr, row_idx) = real_equivalent_pattern(csc)?;
        let mut klu = crate::KluSolver::new();
        klu.set_pivot_tolerance(options.pivot_tolerance)?;
        klu.analyze(col_ptr.len() - 1, &col_ptr, &row_idx)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(row_idx.len())
            .map_err(|_| SolverError::OutOfMemory)?;
        values.resize(row_idx.len(), 0.0);
        Ok(Self {
            klu,
            values,
            rhs: Vec::new(),
            solution: Vec::new(),
            pivots_reused: false,
        })
    }

    fn factor(
        &mut self,
        csc: &SymbolicSparseColMat<usize>,
        scaled_values: &[Complex64],
    ) -> Result<(), SolverError> {
        fill_real_equivalent(csc, scaled_values, &mut self.values);
        // A frequency point differs from the last by its reactive terms, so
        // the pivots usually carry over. Values they do not suit re-pivot.
        let replays_pivots = self.klu.is_factored();
        match self.klu.refactor(&self.values) {
            Ok(()) if !self.klu.reused_pivots_show_damaging_growth(&self.values) => {
                self.pivots_reused = replays_pivots;
                Ok(())
            }
            Ok(()) | Err(SolverError::PivotGrowth) => self.repivot(),
            Err(error) => Err(error),
        }
    }

    /// Factor the current values with a fresh pivot search.
    fn repivot(&mut self) -> Result<(), SolverError> {
        self.pivots_reused = false;
        self.klu.factor(&self.values)
    }

    fn solve_in_place(
        &mut self,
        rhs: &mut Mat<Complex64>,
        operation: ComplexSolveOp,
    ) -> Result<(), SolverError> {
        let n = rhs.nrows();
        let rhs_count = rhs.ncols();
        let block = n.checked_mul(2).ok_or(SolverError::OutOfMemory)?;
        let required = block
            .checked_mul(rhs_count)
            .ok_or(SolverError::OutOfMemory)?;
        if self.rhs.len() != required {
            self.rhs
                .try_reserve_exact(required.saturating_sub(self.rhs.len()))
                .map_err(|_| SolverError::OutOfMemory)?;
            self.rhs.resize(required, 0.0);
        }
        let imag_sign = imaginary_sign(operation);
        for (index, block_rhs) in self.rhs.chunks_exact_mut(block).enumerate() {
            let (re, im) = block_rhs.split_at_mut(n);
            for ((re, im), value) in re.iter_mut().zip(im).zip(rhs.col_as_slice(index)) {
                *re = value.re;
                *im = imag_sign * value.im;
            }
        }
        match operation {
            ComplexSolveOp::Normal => {
                self.klu
                    .solve_many(&self.rhs, rhs_count, &mut self.solution)?;
            }
            ComplexSolveOp::Transpose => {
                self.klu
                    .solve_many_transpose(&self.rhs, rhs_count, &mut self.solution)?;
            }
        }
        for (index, block_solution) in self.solution.chunks_exact(block).enumerate() {
            let (re, im) = block_solution.split_at(n);
            for ((value, &re), &im) in rhs.col_as_slice_mut(index).iter_mut().zip(re).zip(im) {
                *value = Complex64::new(re, imag_sign * im);
            }
        }
        Ok(())
    }
}

impl From<RealSolveOp> for ComplexSolveOp {
    fn from(operation: RealSolveOp) -> Self {
        match operation {
            RealSolveOp::Normal => Self::Normal,
            RealSolveOp::Transpose => Self::Transpose,
        }
    }
}

fn system_column<'a>(
    csc: &'a SymbolicSparseColMat<usize>,
    layout: &'a ResidualLayout,
    operation: ComplexSolveOp,
    j: usize,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    let offsets = match operation {
        ComplexSolveOp::Normal => csc.col_ptr(),
        ComplexSolveOp::Transpose => &layout.row_ptr,
    };
    (offsets[j]..offsets[j + 1]).map(move |k| match operation {
        ComplexSolveOp::Normal => (csc.row_idx()[k], k),
        ComplexSolveOp::Transpose => (layout.col_idx[k], layout.csc_idx[k]),
    })
}

fn weak_terminal_return<T: Copy + Into<Complex64>>(
    (csc, layout, values): (&SymbolicSparseColMat<usize>, &ResidualLayout, &[T]),
    operation: ComplexSolveOp,
    a: usize,
    b: usize,
) -> bool {
    let n = csc.ncols();
    let entries = |j| system_column(csc, layout, operation, j);
    // Test the response to moving both terminals together. A large
    // impedance on a branch diagonal makes its incidence weak too.
    let mut left = entries(a).peekable();
    let mut right = entries(b).peekable();
    while left.peek().is_some() || right.peek().is_some() {
        let row = left
            .peek()
            .map_or(n, |x| x.0)
            .min(right.peek().map_or(n, |x| x.0));
        let at_row = |entry: &(usize, usize)| entry.0 == row;
        let stamp = |(_, k): (usize, usize)| -> Complex64 { values[k].into() };
        let x = left.next_if(at_row).map_or_else(Complex64::default, stamp);
        let y = right.next_if(at_row).map_or_else(Complex64::default, stamp);
        let sum = complex_abs1(x + y);
        let threshold = 32. * Value::EPSILON.sqrt();
        if sum > threshold * 1_f64.max(complex_abs1(x)).max(complex_abs1(y))
            && !find_csc_offset(csc, row, row)
                .is_some_and(|k| sum < threshold * complex_abs1(values[k].into()))
        {
            return false;
        }
    }
    true
}

// A small real return can be present on either side of a series lead.
// Apply the same margin here and when testing the complete pair of columns.
fn weak_lead_return(diagonal: Value, conductance: Value) -> bool {
    (diagonal - conductance).abs() < 32.0 * Value::EPSILON.sqrt() * conductance
}

// A differential drive can divide across several metered paths. Its
// net current is zero, but the rounding of each path can exceed the
// return current. Group the connected, weakly loaded voltage nodes only.
fn driven_branch_component(
    (csc, layout, values): (&SymbolicSparseColMat<usize>, &ResidualLayout, &[Complex64]),
    rhs: &[Complex64],
    operation: ComplexSolveOp,
    solution: &[Complex64],
) -> Option<(CommonVoltage, Vec<bool>)> {
    let mut drives = rhs
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, x)| *x != Complex64::default());
    let rows = match operation {
        ComplexSolveOp::Normal => ComplexSolveOp::Transpose,
        ComplexSolveOp::Transpose => ComplexSolveOp::Normal,
    };
    let entries = |op, j| {
        system_column(csc, layout, op, j)
            .map(|(i, k)| (i, values[k]))
            .filter(|(_, x)| *x != Complex64::default())
    };
    let diagonal = |i| {
        find_csc_offset(csc, i, i)
            .map(|k| values[k])
            .unwrap_or_default()
    };
    let adjoint = matches!(operation, ComplexSolveOp::Transpose);
    let (source, mate) = match (drives.next(), drives.next(), drives.next()) {
        (Some((start, p)), Some((end, q)), None) if p == -q => (start, Some(end)),
        (Some((source, _)), None, None) if adjoint => (source, None),
        _ => return None,
    };
    let metered = |node, shunt| {
        entries(rows, node).any(|(j, x)| {
            if j == node || x.re.abs() != 1. || x.im != 0. {
                return false;
            }
            let z = diagonal(j);
            z.re < 0. && z.im == 0. && shunt * -z.re < 32. * Value::EPSILON.sqrt()
        })
    };
    let direct = mate.and_then(|other| {
        if !adjoint {
            return Some((source, other, None));
        }
        let (seed, observer) = match (metered(source, 0.), metered(other, 0.)) {
            (true, true) => return Some((source, other, None)),
            (false, false) => return None,
            (true, false) => (source, other),
            (false, true) => (other, source),
        };
        // One output terminal can also be the sensed reference. Only
        // fold its network when the opposite terminal has a unique
        // controlled drive or an ideal branch across the pair.
        let mut extra = entries(operation, observer).filter(|&(i, _)| i != seed && i != observer);
        if let (Some((j, x)), None) = (extra.next(), extra.next())
            && (find_csc_offset(csc, j, observer).is_none_or(|k| values[k] != x)
                || (diagonal(j) == Complex64::ZERO
                    && find_csc_offset(csc, seed, j).is_some_and(|k| values[k] == -x)))
        {
            return Some((seed, seed, Some(observer)));
        }
        Some((source, other, None))
    });
    let (start, end, observer) = if let Some(pair) = direct {
        pair
    } else {
        // Follow the output, its source branch and at most one current
        // sensor. A load between the selector terminals does not alter
        // the differential pair driven through the controller.
        let mut node = source;
        let mut prior = None;
        let mut pair = None;
        for _ in 0..3 {
            let mut neighbors = entries(operation, node)
                .filter(|&(i, _)| i != node && Some(i) != prior && Some(i) != mate);
            let (a, x) = neighbors.next()?;
            if let Some((b, y)) = neighbors.next() {
                if x != -y || neighbors.next().is_some() {
                    return None;
                }
                pair = Some((a, b));
                break;
            }
            prior = Some(node);
            node = a;
        }
        let (start, end) = pair?;
        // A shunt at either end can hide a weak return at the other.
        if !metered(start, complex_abs1(diagonal(start)))
            && !metered(end, complex_abs1(diagonal(end)))
        {
            return None;
        }
        (start, end, Some(source))
    };
    let mut linked = start == end;
    let mut root = None;
    let mut largest = 0.;
    // Internal branch currents cancel in the sum of the component's
    // KCL equations. A well-balanced external current needs no retry.
    let mut sum = Complex64::default();
    let mut scale = 0.;
    let mut count_load = |j: usize, x: Complex64| {
        let term = solution[j] * x;
        sum += term;
        scale += complex_abs1(term);
    };
    let mut used = vec![false; rhs.len()];
    let mut pending = vec![start];
    let mut controls = Vec::new();
    let mut merged_control: Option<(usize, bool, Complex64, Value)> = None;
    let mut shunted_control = None;
    let mut weak_return = false;
    used[start] = true;
    while let Some(node) = pending.pop() {
        if observer == Some(node) {
            return None;
        }
        let mut load = 0.;
        let mut net = Complex64::ZERO;
        let mut terms = 0;
        let mut cross = None;
        let mut strong: Value = 0.;
        for (j, x) in entries(rows, node) {
            if node == j && complex_abs1(x) > largest {
                root = Some(node);
                largest = complex_abs1(x);
            }
            // An ideal controlled output can share a sensed terminal.
            // Its two KCL incidences no longer describe an isolated meter
            // when the voltage equation also includes a control.
            if adjoint && j != node && diagonal(j) == Complex64::ZERO {
                let mut kcl = entries(rows, j);
                if let (Some(a), Some(b), None) = (kcl.next(), kcl.next(), kcl.next())
                    && a.1 == -b.1
                    && a.1.im == 0.
                    && a.1.re.abs() == 1.
                    && !entries(operation, j).eq([a, b])
                {
                    linked = true;
                    continue;
                }
            }
            let unit = j != node && x.re.abs() == 1. && x.im == 0.;
            if unit {
                // Exactly two opposite incidences in this operator's
                // column cancel in the summed KCL. The current can still
                // control other devices in the transposed equations.
                let z = diagonal(j);
                let mut pins = entries(operation, j).filter(|&(i, _)| i != j && i != node);
                if z.re <= 0.
                    && z.im == 0.
                    && let Some((next, y)) = pins.next()
                    && y == -x
                    && pins.next().is_none()
                {
                    if z.re < 0. {
                        strong = strong.max(-z.re.recip());
                    }
                    if !used[next] {
                        used[next] = true;
                        pending.push(next);
                    }
                    continue;
                }
            }
            // A voltage control can also contribute opposite terms at
            // the two terminals. All entries remain in the folded system.
            if (node == start || node == end) && j != start && j != end {
                let partner = if node == start { end } else { start };
                let partner_entry = match operation {
                    ComplexSolveOp::Normal => find_csc_offset(csc, partner, j),
                    ComplexSolveOp::Transpose => find_csc_offset(csc, j, partner),
                };
                if partner_entry.is_some_and(|k| values[k] == -x) {
                    continue;
                }
            }
            // A branch selector drives only one leg. A voltage control
            // may span the whole network instead. For a sparse device
            // column, verify its pair after discovering both endpoints.
            if j != node {
                let mut opposite = false;
                let mut count = 0;
                for (_, y) in entries(operation, j)
                    .filter(|&(i, _)| i != j && i != node)
                    .take(4)
                {
                    count += 1;
                    opposite |= y == -x;
                }
                if opposite && count < 4 {
                    controls.push(j);
                    continue;
                }
            }
            if unit && diagonal(j) == Complex64::default() {
                return None;
            }
            load += complex_abs1(x);
            net += x;
            terms += 1;
            if j != node {
                cross = Some((j, x));
            }
            count_load(j, x);
        }
        let margin = 32. * Value::EPSILON.sqrt() * strong;
        // A weak return can share a terminal with a floating load.
        // Count its net shunt only after verifying the reciprocal pair.
        if !weak_return
            && adjoint
            && net.re >= 0.
            && net != Complex64::ZERO
            && complex_abs1(net) < margin
        {
            weak_return = match (terms, cross) {
                (1, None) => true,
                (2, Some((j, x))) => {
                    diagonal(j) == -x
                        && find_csc_offset(csc, node, j).is_some_and(|k| values[k] == x)
                }
                _ => false,
            }
        }
        // A shunt on the other sense terminal is independent of the
        // control. Separate it only for a unilateral coefficient that
        // cancels against its own diagonal, leaving a weak return.
        if adjoint
            && terms == 2
            && let Some((j, x)) = cross
            && diagonal(node) != Complex64::ZERO
            && find_csc_offset(csc, node, j).is_none_or(|k| values[k] == Complex64::ZERO)
        {
            let other = diagonal(j);
            let remote = complex_abs1(other + x);
            if remote < margin.min(complex_abs1(x)).min(complex_abs1(other)) {
                let reference = if complex_abs1(diagonal(node)) > remote {
                    node
                } else {
                    j
                };
                if shunted_control.replace((j, reference)).is_some() {
                    return None;
                }
                terms = 1;
                load = complex_abs1(x);
                net = x;
            }
        }
        if load >= margin {
            if adjoint && terms == 1 && strong > 0. {
                // A voltage-controlled current returning to one sensed
                // terminal can split one row across two folded columns.
                // The physical shunt is in the diagonal of that row.
                let row = cross.map_or(node, |(i, _)| i);
                if let Some((other, on_diagonal, x, strength)) = merged_control.take() {
                    if other != row
                        || on_diagonal == cross.is_none()
                        || complex_abs1(net + x)
                            >= 32. * Value::EPSILON.sqrt() * strong.min(strength)
                    {
                        return None;
                    }
                    linked = true;
                } else {
                    merged_control = Some((row, cross.is_none(), net, strong));
                }
                continue;
            }
            // A control or a floating output load on the shared reference
            // contributes opposing terms. Verify a reciprocal load on
            // the far diagonal, or on this one if the metered branch
            // has already put both terminals in the component.
            let (j, x) = cross?;
            if !adjoint
                || terms != 2
                || complex_abs1(net) >= margin
                || (find_csc_offset(csc, node, j).is_some_and(|k| values[k] == x)
                    && diagonal(j) != -x
                    && (!used[j] || diagonal(node) != -x))
            {
                return None;
            }
            linked = true;
        }
    }
    if let Some((other, reference)) = shunted_control {
        if !used[other] {
            return None;
        }
        // Use the stronger physical shunt as the reference. Restoring
        // that smaller voltage by subtraction can lose it entirely.
        linked = true;
        root = Some(reference);
    }
    // A single stronger shunt can nearly extinguish the signal at a
    // weakly grounded terminal. Keep that strong shunt as the reference.
    if let Some((row, on_diagonal, x, _)) = merged_control {
        if !weak_return {
            return None;
        }
        if on_diagonal {
            if x.re < 0. {
                return None;
            }
            root = Some(row);
        } else {
            // A grounded resistor may itself have a meter. Its current
            // must occur only at its one terminal, in both operators.
            let z = diagonal(row);
            if z.re >= 0. || z.im != 0. || x.re.abs() != 1. || x.im != 0. {
                return None;
            }
            let mut pins = entries(operation, row).filter(|&(i, _)| i != row);
            let (terminal, y) = pins.next()?;
            if pins.next().is_some()
                || y != x
                || !used[terminal]
                || !entries(rows, row)
                    .filter(|&(i, _)| i != row)
                    .eq([(terminal, x)])
            {
                return None;
            }
            root = Some(terminal);
        }
    }
    if !linked && scale > 0. && complex_abs1(sum) <= 128. * Value::EPSILON * scale {
        return None;
    }
    for j in controls {
        let mut pins = entries(operation, j).filter(|&(i, _)| used[i]);
        // A metered load can bring its controlled output into the
        // component. Both control pins must still be distinct from it.
        if (used[j] && (!adjoint || diagonal(j) != Complex64::ZERO))
            || pins.next()?.1 != -pins.next()?.1
            || pins.next().is_some()
        {
            return None;
        }
    }
    used[end].then_some((
        CommonVoltage {
            root: root?,
            nodes: rhs.len(),
        },
        used,
    ))
}

/// Recover a differential signal on a pair of nearly floating terminals.
/// A parallel admittance can dwarf both returns. Even a certified solve
/// then leaves the common voltage, and hence the return current, arbitrary.
/// Change coordinates only where the two voltage columns nearly cancel,
/// and check the result in the original equations before using it.
#[cold]
fn solve_folded<T: Copy + Into<Complex64>>(
    (csc, layout, values): (&SymbolicSparseColMat<usize>, &ResidualLayout, &[T]),
    rhs: &[T],
    operation: ComplexSolveOp,
    (real_lo, imag_lo): (&[Value], &[Value]),
    weak_reference: Option<CommonVoltage>,
    subset: &[bool],
) -> Option<Vec<Complex64>> {
    let n = rhs.len();
    let entries = |j| system_column(csc, layout, operation, j);
    // A lead can terminate in a small admittance, or connect a
    // capacitor to a winding. Near resonance even an observation on
    // the winding side needs the change of coordinates.
    let weak_lead = |j: usize, a: usize, conductance: Value| {
        let diagonal = |i| find_csc_offset(csc, i, i).map(|k| values[k].into());
        let (Some(lead), Some(load)) = (diagonal(j), diagonal(a)) else {
            return false;
        };
        let tolerance = Value::EPSILON.sqrt() * conductance;
        if lead.im == 0.0 {
            return (rhs[j].into() != Complex64::default()
                || rhs[a].into() != Complex64::default())
                && weak_lead_return(lead.re, conductance)
                && weak_lead_return(load.re, conductance)
                && load.im != 0.0
                && load.im.abs() < 32.0 * tolerance
                && weak_terminal_return((csc, layout, values), operation, j, a);
        }
        if lead.re != conductance || load.re != conductance {
            return false;
        }
        // Near parallel resonance the two terminal currents also
        // cancel. Reserve two guard bits for the resulting loss.
        let tolerance = 4.0 * tolerance;
        if lead.im.abs() >= tolerance || load.im != 0.0 {
            return false;
        }
        let mut incident = entries(a)
            .filter(|&(i, k)| i != j && i != a && values[k].into() != Complex64::default());
        let (Some((branch, k)), None) = (incident.next(), incident.next()) else {
            return false;
        };
        let incidence = values[k].into();
        incidence.re.abs() == 1.0
            && incidence.im == 0.0
            && diagonal(branch).is_some_and(|z| z.re == 0.0 && z.im.abs().recip() < tolerance)
    };
    // Each terminal participates at most once, even at a high fan-out
    // node. Branch currents have two opposite off-diagonal incidences.
    let mut pairs = Vec::new();
    // A selected component supplies one common reference. Pairwise
    // changes elsewhere must not replace or overlap that transform.
    let candidates = if subset.is_empty() { n } else { 0 };
    let mut used = vec![false; candidates];
    for j in 0..candidates {
        let mut off_diagonal =
            entries(j).filter(|&(i, k)| i != j && values[k].into() != Complex64::default());
        let terms = (
            off_diagonal.next(),
            off_diagonal.next(),
            off_diagonal.next(),
        );
        if let (Some((a, p)), Some((b, q)), None) = terms
            && values[p].into().im == 0.
            && values[p].into() == -values[q].into()
            && !used[a]
            && !used[b]
            && weak_terminal_return((csc, layout, values), operation, a, b)
        {
            used[a] = true;
            used[b] = true;
            pairs.push(if values[p].into().re > 0. {
                (a, b)
            } else {
                (b, a)
            });
        } else if let (Some((a, p)), None, None) = terms
            // A two-node common reference also combines both KCL rows,
            // preserving a sub-ulp shunt on the driven terminal.
            && (n != 2 || weak_reference.is_none())
            && !used[j]
            && !used[a]
            && values[p].into().re < 0.0
            && values[p].into().im == 0.0
            && weak_lead(j, a, -values[p].into().re)
        {
            // Solve directly for the drop and the load voltage when
            // the two voltages agree too closely for residual solves.
            used[j] = true;
            used[a] = true;
            pairs.push((j, a));
        }
    }
    // A resistive network with only weak grounded loads can lose its
    // common voltage across every lead at once. Use a single reference
    // column for the whole network, retaining each shunt remainder.
    let common = if pairs.is_empty() {
        Some(weak_reference?)
    } else {
        None
    };
    // Solve for (Va - Vb, Vb). If the source delivers a differential
    // current, sum its two KCL rows to cancel the drive exactly as well.
    let mut drive: Vec<Complex64> = rhs.iter().copied().map(Into::into).collect();
    let mut add_row = vec![None; n];
    let mut add_column = vec![None; n];
    if let Some(CommonVoltage { root, nodes }) = common {
        let mut re = LongSum::default();
        let mut im = LongSum::default();
        for (i, x) in drive[..nodes].iter().enumerate() {
            if !subset.is_empty() && !subset[i] {
                continue;
            }
            re.add(x.re);
            im.add(x.im);
            if i != root {
                add_row[i] = Some(root);
            }
        }
        drive[root] = Complex64::new(
            re.combined(LongSum::default()),
            im.combined(LongSum::default()),
        );
    }
    for &(a, b) in &pairs {
        add_column[b] = Some(a);
        if drive[a] != Complex64::default() && drive[a] == -drive[b] {
            drive[b] = Complex64::default();
            add_row[a] = Some(b);
        }
    }
    let mut col_ptr = Vec::with_capacity(n + 1);
    let mut rows = Vec::with_capacity(values.len());
    let mut folded = Vec::with_capacity(values.len());
    let mut terms = Vec::new();
    col_ptr.push(0);
    for (j, &extra) in add_column.iter().enumerate() {
        terms.clear();
        let cols = if let Some(r) = common.filter(|r| r.root == j) {
            0..r.nodes
        } else {
            j..j + 1
        };
        for (i, k) in cols
            .filter(|&i| i == j || subset.is_empty() || subset[i])
            .chain(extra)
            .flat_map(entries)
        {
            terms.push((i, k));
            if let Some(b) = add_row[i] {
                terms.push((b, k));
            }
        }
        terms.sort_unstable_by_key(|&(i, _)| i);
        for group in terms.chunk_by(|a, b| a.0 == b.0) {
            // The return can live entirely in the stamp remainders.
            let mut re = LongSum::default();
            let mut im = LongSum::default();
            for &(_, k) in group {
                let value = values[k].into();
                re.add(value.re);
                im.add(value.im);
                if let Some(&term) = real_lo.get(k) {
                    re.add(term);
                }
                if let Some(&term) = imag_lo.get(k) {
                    im.add(term);
                }
            }
            let z = Complex64::new(
                re.combined(LongSum::default()),
                im.combined(LongSum::default()),
            );
            if !complex_is_finite(z) {
                return None;
            }
            if z != Complex64::default() {
                rows.push(group[0].0);
                folded.push(z);
            }
        }
        col_ptr.push(rows.len());
    }
    let pattern = SymbolicSparseColMat::new_checked(n, n, col_ptr, None, rows);
    let mut candidate = vec![Complex64::default(); n];
    // Real systems need only the original order, even when reached
    // through the complex AC interface.
    if folded.iter().all(|v| v.im == 0.) && drive.iter().all(|v| v.im == 0.) {
        let mut solver = ExtendedLu::new(n, pattern.col_ptr(), pattern.row_idx()).ok()?;
        solver.resolve_small_currents = true;
        let mut out = vec![0.; n];
        let real_rhs = drive.iter().map(|x| x.re).collect::<Vec<_>>();
        let system = folded.iter().map(|x| x.re).collect::<Vec<_>>();
        solver
            .solve((&system, &[]), &real_rhs, Side::Normal, &mut out)
            .ok()?;
        if solver.is_open_to_rounding(Side::Normal) {
            return None;
        }
        for (x, value) in candidate.iter_mut().zip(out) {
            x.re = value;
        }
    } else {
        let mut solver = ExtendedEquivalent::new(&pattern).ok()?;
        solver.factors.resolve_small_currents = true;
        solver
            .solve(
                &pattern,
                &folded,
                &drive,
                &mut candidate,
                ComplexSolveOp::Normal,
            )
            .ok()?;
    }
    for (a, b) in pairs {
        let common = candidate[b];
        candidate[a] += common;
    }
    if let Some(CommonVoltage { root, nodes }) = common {
        let base = candidate[root];
        for (j, x) in candidate[..nodes].iter_mut().enumerate() {
            if j != root && (subset.is_empty() || subset[j]) {
                *x += base;
            }
        }
    }
    Some(candidate)
}

#[derive(Clone, Copy)]
struct CommonVoltage {
    root: usize,
    nodes: usize,
}

// Identify weakly grounded resistors with at most one reactive load.
// A metered resistor has a trailing -R diagonal and two opposite unit
// incidences. Its unknown is a current, outside the common voltage shift.
fn weak_resistive_network<T: Copy + Into<Complex64>>(
    csc: &SymbolicSparseColMat<usize>,
    layout: &ResidualLayout,
    values: &[T],
) -> Option<(Option<usize>, usize)> {
    let n = csc.ncols();
    if n < 2 {
        return None;
    }
    // Either a metered resistor or a conductive node must end the
    // pattern. In particular, skip the usual ideal source row directly.
    let last = csc.col_ptr()[n].checked_sub(1)?;
    if last < csc.col_ptr()[n - 1] || csc.row_idx()[last] != n - 1 || values[last].into().re == 0.0
    {
        return None;
    }
    let diagonal = |i| {
        find_csc_offset(csc, i, i)
            .map(|k| values[k].into())
            .unwrap_or_default()
    };
    let nodes = if values[last].into().re > 0.0 {
        n
    } else {
        (0..n - 1).rev().find(|&i| diagonal(i).re >= 0.0)? + 1
    };
    let mut root = None;
    for j in 0..n {
        let entries = |op| {
            system_column(csc, layout, op, j)
                .map(|(i, k)| (i, values[k].into()))
                .filter(|&(_, x)| x != Complex64::default())
        };
        let mut mirror = entries(ComplexSolveOp::Transpose);
        let mut diag = Complex64::default();
        let mut sum = 0.0;
        let mut series: Value = 0.0;
        let mut incidences = 0;
        for (i, x) in entries(ComplexSolveOp::Normal) {
            if mirror.next() != Some((i, x)) {
                return None;
            }
            if i == j {
                diag = x;
                continue;
            }
            if x.im != 0.0 {
                return None;
            }
            if i >= nodes {
                if j >= nodes {
                    return None;
                }
                series = series.max(-diagonal(i).re.recip());
                continue;
            }
            if j >= nodes {
                if x.re.abs() != 1.0 {
                    return None;
                }
                incidences += 1;
            } else if x.re > 0.0 {
                return None;
            }
            sum += x.re;
        }
        if mirror.next().is_some() {
            return None;
        }
        if j >= nodes {
            if incidences != 2 || sum != 0.0 || diag.im != 0.0 {
                return None;
            }
            continue;
        }
        let guard = 32.0 * Value::EPSILON.sqrt() * diag.re.max(series);
        if (sum + diag.re).abs().max(diag.im.abs()) >= guard {
            return None;
        }
        if diag.im != 0.0 && root.replace(j).is_some() {
            return None;
        }
    }
    Some((root, nodes))
}

// A floating network's node equations sum to zero in every column.
// Keep a second exact sum for rounding errors. Refuse the proof if
// even that part loses a bit, or any reactive term survives.
fn zero_return<T: Copy + Into<Complex64>>(
    terms: impl Iterator<Item = usize>,
    values: &[T],
    (re, im): (&[Value], &[Value]),
) -> bool {
    let mut sum = 0.0;
    let mut tail = 0.0;
    for k in terms {
        let value = values[k].into();
        if value.im != 0.0 || im.get(k).is_some_and(|&x| x != 0.0) {
            return false;
        }
        for x in [value.re, re.get(k).copied().unwrap_or_default()] {
            let next = sum + x;
            let error = stamp_error(next, sum, x);
            let rest = tail + error;
            if stamp_error(rest, tail, error) != 0.0 {
                return false;
            }
            sum = next;
            tail = rest;
        }
    }
    sum == -tail
}

fn grounded_rc_reference<T: Copy + Into<Complex64>>(
    csc: &SymbolicSparseColMat<usize>,
    layout: &ResidualLayout,
    values: &[T],
    real_tails: Option<(&[Value], &[Value])>,
) -> Result<Option<CommonVoltage>, SolverError> {
    if csc.ncols() == 2 {
        // The two-node case requires a full two-by-two lead stamp.
        // Reject ordinary loads before walking the pattern.
        let &[a, g, _, b] = values else {
            return Ok(None);
        };
        let conductance = -g.into().re;
        if real_tails.is_none()
            || !weak_lead_return(b.into().re, conductance)
            || !weak_lead_return(a.into().re, conductance)
        {
            return Ok(None);
        }
    }
    let Some((reactive, nodes)) = weak_resistive_network(csc, layout, values) else {
        return Ok(None);
    };
    if let Some(root) = reactive {
        return Ok(Some(CommonVoltage { root, nodes }));
    }
    let Some(tails) = real_tails else {
        return Ok(None);
    };
    for j in 0..csc.ncols() {
        let terms = (csc.col_ptr()[j]..csc.col_ptr()[j + 1]).filter(|&k| csc.row_idx()[k] < nodes);
        if !zero_return(terms, values, tails) {
            return Ok((j < nodes).then_some(CommonVoltage { root: j, nodes }));
        }
    }
    Err(SolverError::SingularMatrix)
}

fn solve_in_differences(
    (csc, layout, values): (&SymbolicSparseColMat<usize>, &ResidualLayout, &[Complex64]),
    rhs: &[Complex64],
    operation: ComplexSolveOp,
    (real_lo, imag_lo): (&[Value], &[Value]),
    weak_reference: Option<CommonVoltage>,
    subset: &[bool],
) -> Option<Vec<Complex64>> {
    let candidate = solve_folded(
        (csc, layout, values),
        rhs,
        operation,
        (real_lo, imag_lo),
        weak_reference,
        subset,
    )?;
    let error = complex_componentwise_backward_error(
        csc,
        values,
        &candidate,
        rhs,
        None,
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        operation,
    )
    .ok()?;
    error.accepted().then_some(candidate)
}

/// Extended-precision LU on the real equivalent of a complex system.
struct ExtendedEquivalent {
    factors: ExtendedLu,
    values: Vec<Value>,
    rhs: Vec<Value>,
    solution: Vec<Value>,
}

impl ExtendedEquivalent {
    fn new(csc: &SymbolicSparseColMat<usize>) -> Result<Self, SolverError> {
        let (col_ptr, row_idx) = real_equivalent_pattern(csc)?;
        let order = col_ptr.len() - 1;
        Ok(Self {
            factors: ExtendedLu::new(order, &col_ptr, &row_idx)?,
            values: vec![0.0; row_idx.len()],
            rhs: vec![0.0; order],
            solution: vec![0.0; order],
        })
    }

    fn solve(
        &mut self,
        csc: &SymbolicSparseColMat<usize>,
        values: &[Complex64],
        rhs: &[Complex64],
        solution: &mut [Complex64],
        operation: ComplexSolveOp,
    ) -> Result<(), SolverError> {
        fill_real_equivalent(csc, values, &mut self.values);
        let sign = imaginary_sign(operation);
        let (re, im) = self.rhs.split_at_mut(rhs.len());
        for ((re, im), value) in re.iter_mut().zip(im).zip(rhs) {
            (*re, *im) = (value.re, sign * value.im);
        }
        let side = match operation {
            ComplexSolveOp::Normal => Side::Normal,
            ComplexSolveOp::Transpose => Side::Transpose,
        };
        self.factors
            .solve((&self.values, &[]), &self.rhs, side, &mut self.solution)?;
        if self.factors.is_open_to_rounding(side) {
            return Err(SolverError::SingularMatrix);
        }
        let (re, im) = self.solution.split_at(rhs.len());
        for ((value, &re), &im) in solution.iter_mut().zip(re).zip(im) {
            *value = Complex64::new(re, sign * im);
        }
        Ok(())
    }
}

/// The LU a complex solve runs through.
enum ComplexFactors {
    Faer(Box<FaerComplexFactors>),
    RealEquivalent(Box<RealEquivalentFactors>),
}

impl ComplexFactors {
    fn factor(
        &mut self,
        csc: &SymbolicSparseColMat<usize>,
        scaled_values: &[Complex64],
    ) -> Result<(), SolverError> {
        match self {
            Self::Faer(factors) => factors.factor(csc, scaled_values),
            Self::RealEquivalent(factors) => factors.factor(csc, scaled_values),
        }
    }

    fn solve_in_place(
        &mut self,
        rhs: &mut Mat<Complex64>,
        operation: ComplexSolveOp,
    ) -> Result<(), SolverError> {
        match self {
            Self::Faer(factors) => factors.solve_in_place(rhs, operation),
            Self::RealEquivalent(factors) => factors.solve_in_place(rhs, operation),
        }
    }

    /// Re-pivot factors that replay pivots from an earlier point. Returns
    /// whether a solve against the new factors can differ from the last.
    fn repivot_reused(&mut self) -> Result<bool, SolverError> {
        match self {
            Self::Faer(_) => Ok(false),
            Self::RealEquivalent(factors) if factors.pivots_reused => {
                factors.repivot()?;
                Ok(true)
            }
            Self::RealEquivalent(_) => Ok(false),
        }
    }
}

/// Reusable complex sparse-LU workspace (see [`LuWorkspace`]).
struct ComplexLuWorkspace {
    factors: ComplexFactors,
    has_metered_paths: bool,
    /// Columns at risk of losing a small in-phase or quadrature term.
    reactive_columns: Vec<usize>,
    weak_reference: Option<CommonVoltage>,
    rhs: Mat<Complex64>,
    branch_correction: Mat<Complex64>,
    scaled_values: Vec<Complex64>,
    scaled_rhs: Vec<Complex64>,
    scaled_denominator_floor: Vec<Value>,
    row_scale: Vec<Value>,
    col_scale: Vec<Value>,
    residual: Vec<Complex64>,
    denominator: Vec<Value>,
    compensation: Vec<Complex64>,
    row_nnz: Vec<usize>,
}

impl ComplexLuWorkspace {
    /// The backward error of `solution`, in the scaled coordinates of the
    /// system last set up. Leaves the residual for a correction to solve for.
    fn backward_error(
        &mut self,
        csc: &SymbolicSparseColMat<usize>,
        solution: &[Complex64],
        floored: bool,
        operation: ComplexSolveOp,
    ) -> Result<BackwardError, SolverError> {
        complex_componentwise_backward_error(
            csc,
            &self.scaled_values,
            solution,
            &self.scaled_rhs,
            floored.then_some(self.scaled_denominator_floor.as_slice()),
            &mut self.residual,
            &mut self.denominator,
            &mut self.compensation,
            &mut self.row_nnz,
            operation,
        )
    }

    /// Take a certified solution from the scaled coordinates to the caller's.
    fn unscale(
        &self,
        solution: &mut [Complex64],
        operation: ComplexSolveOp,
    ) -> Result<(), SolverError> {
        let scales = match operation {
            ComplexSolveOp::Normal => &self.col_scale,
            ComplexSolveOp::Transpose => &self.row_scale,
        };
        for (value, &scale) in solution.iter_mut().zip(scales) {
            *value *= scale;
            if !complex_is_finite(*value) {
                return Err(SolverError::Overflow);
            }
        }
        Ok(())
    }

    /// Solve for the correction that the residual at hand asks for, into the
    /// first column of `rhs`.
    fn solve_for_residual(&mut self, operation: ComplexSolveOp) -> Result<(), SolverError> {
        self.rhs.col_as_slice_mut(0).copy_from_slice(&self.residual);
        self.factors.solve_in_place(&mut self.rhs, operation)
    }

    /// The KCL certificate is relative to all terms in a row. Across a
    /// low series resistance the two voltage terms can be many orders
    /// larger than an ammeter reading. A certified row can then still
    /// report the wrong sign of the real current into a reactive load.
    /// Use the original, unscaled stamps for a compensated correction.
    fn refine_weak_current(
        &mut self,
        system: (&SymbolicSparseColMat<usize>, &ResidualLayout, &[Complex64]),
        rhs: &[Complex64],
        solution: &mut [Complex64],
        operation: ComplexSolveOp,
        scaled_weights: bool,
        low: (&[Value], &[Value]),
    ) {
        let (csc, layout, values) = system;
        let (row, col) = match operation {
            ComplexSolveOp::Normal => (&self.row_scale, &self.col_scale),
            ComplexSolveOp::Transpose => (&self.col_scale, &self.row_scale),
        };
        // A branch column has one or two signed incidences and can
        // have a series impedance on the diagonal. Compare both the
        // branch current in KCL and its voltage drop in KVL.
        let weak = solution.iter().enumerate().any(|(j, &x)| {
            let offsets = match operation {
                ComplexSolveOp::Normal => csc.col_ptr(),
                ComplexSolveOp::Transpose => &layout.row_ptr,
            };
            let span = offsets[j]..offsets[j + 1];
            if span.len() > 3 {
                return false;
            }
            let mut weak = false;
            let mut driven = None;
            let mut impedance = 0.0;
            for index in span {
                let (i, value) = match operation {
                    ComplexSolveOp::Normal => (csc.row_idx()[index], values[index]),
                    ComplexSolveOp::Transpose => {
                        (layout.col_idx[index], values[layout.csc_idx[index]])
                    }
                };
                if value == Complex64::default() {
                    continue;
                }
                if i == j {
                    impedance = complex_abs1(value);
                    continue;
                }
                if value.re.abs() != 1.0 || value.im != 0.0 {
                    return false;
                }
                let scale = if scaled_weights { row[i] } else { 1.0 };
                // Include the drive itself in the cancellation check.
                // Two KCL entries suffice when one balances the RHS
                // and the other is a much weaker return path.
                if self.row_nnz[i] >= 2 && rhs[i] != Complex64::default() {
                    // A parallel shunt can take most of a floating
                    // differential drive, hiding both weak returns.
                    let excitation = rhs[i] * value.re;
                    weak |= driven.replace(excitation) == Some(excitation);
                    weak |= complex_abs1(rhs[i] - x * value.re)
                        < 32.0 * Value::EPSILON.sqrt() * complex_abs1(rhs[i]);
                }
                weak |= self.row_nnz[i] >= 3
                    && complex_abs1(x) * scale < Value::EPSILON.sqrt() * self.denominator[i];
            }
            // Two nearly equal terminal voltages can lose a small
            // drop even when the branch currents sum accurately.
            // Leave five guard bits for pivot and scaling error.
            let scale = if scaled_weights { row[j] } else { 1.0 };
            weak || (impedance > 0.0
                && self.row_nnz[j] >= 3
                && complex_abs1(x) * impedance * scale
                    < 32.0 * Value::EPSILON.sqrt() * self.denominator[j])
        });
        // Only a demonstrably unbalanced return needs stronger refinement.
        // A failed certificate falls through to the ordinary residual solve.
        let unresolved_split = |solution: &mut [Complex64]| {
            let Some((reference, subset)) =
                driven_branch_component(system, rhs, operation, solution)
            else {
                return false;
            };
            let Some(candidate) =
                solve_in_differences(system, rhs, operation, low, Some(reference), &subset)
            else {
                return true;
            };
            solution.copy_from_slice(&candidate);
            false
        };
        // A winding current can also enter other windings' flux
        // equations or control another source. Those extra terms
        // leave its unit incidence in KCL intact. Its small in-phase
        // voltage can lose precision twice, first in KCL and then in
        // multiplying the resulting current by the reactance. Guard
        // the squared ratio to the usual sqrt(epsilon) threshold.
        if !weak
            && self.weak_reference.is_none()
            && !self.reactive_columns.iter().any(|&j| {
                let guard = Value::EPSILON.sqrt().sqrt();
                let drive = complex_abs1(solution[j]);
                system_column(csc, layout, operation, j).any(|(i, k)| {
                    let value = values[k];
                    let scale = if scaled_weights { row[i] } else { 1.0 };
                    let winding = value.re.abs() == 1.0
                        && value.im == 0.0
                        && self.row_nnz[i] >= 3
                        && drive * scale < guard * self.denominator[i];
                    // A series RC link suffers the same double loss when
                    // the dominant pair of voltage terms nearly cancels.
                    // A differential drive can lose the common voltage
                    // even if the lead drop is accurate. For a lead into
                    // a junction, its share of that junction's current
                    // can also be small regardless of cancellation.
                    let lead = i != j && value.im == 0.0 && value.re < 0.0;
                    winding
                        || (lead && rhs[j] != Complex64::default() && rhs[i] == -rhs[j])
                        || (i != j
                            && complex_abs1(solution[i] - solution[j]) < guard * drive
                            && ((lead && self.row_nnz[j] == 2)
                                || complex_abs1(value) * scale * drive
                                    > 0.25 * self.denominator[i]))
                })
            })
            && (!self.has_metered_paths || !unresolved_split(solution))
        {
            return;
        }

        // The certified solve in voltage differences depends only on the
        // stamped system and drive. Skip same-factor corrections when it succeeds.
        if let Some(candidate) = solve_in_differences(
            (csc, layout, values),
            rhs,
            operation,
            low,
            self.weak_reference,
            &[],
        ) {
            solution.copy_from_slice(&candidate);
            return;
        }

        // Other columns in a batched solve still hold unread solutions.
        let correction = if self.rhs.ncols() == 1 {
            &mut self.rhs
        } else {
            self.branch_correction
                .resize_with(rhs.len(), 1, |_, _| Complex64::default());
            &mut self.branch_correction
        };
        // Even a one-ulp shift in terminal voltage can expose a load
        // obscured by cancellation on the first pass. After that only
        // continue while a leading digit moves or a tiny-current row
        // still misses its certificate. Bound the extra solves even
        // when an ill-conditioned system makes no progress.
        let mut retry_candidate = false;
        for pass in 0..8 {
            let input = if retry_candidate {
                correction.col_as_slice(0)
            } else {
                &*solution
            };
            // Opposite shunt currents can cancel at both terminals
            // while each product has roundoff larger than the load.
            // Accumulate the conductance and susceptance terms separately
            // so opposite products meet before the components are mixed.
            for (eq, out) in self.residual.iter_mut().enumerate() {
                let mut g_re = LongSum::default();
                let mut g_im = LongSum::default();
                let mut b_re = LongSum::default();
                let mut b_im = LongSum::default();
                g_re.add(rhs[eq].re);
                g_im.add(rhs[eq].im);
                let mut subtract = |k: usize, j: usize| {
                    let x = input[j];
                    let mut stamp = |y: Complex64| {
                        g_re.add_product(-y.re, x.re);
                        g_im.add_product(-y.re, x.im);
                        b_re.add_product(y.im, x.im);
                        b_im.add_product(-y.im, x.re);
                    };
                    stamp(values[k]);
                    let tail = Complex64::new(
                        low.0.get(k).copied().unwrap_or_default(),
                        low.1.get(k).copied().unwrap_or_default(),
                    );
                    if tail != Complex64::default() {
                        stamp(tail);
                    }
                };
                match operation {
                    ComplexSolveOp::Normal => {
                        for p in layout.row_ptr[eq]..layout.row_ptr[eq + 1] {
                            subtract(layout.csc_idx[p], layout.col_idx[p]);
                        }
                    }
                    ComplexSolveOp::Transpose => {
                        for p in csc.col_ptr()[eq]..csc.col_ptr()[eq + 1] {
                            subtract(p, csc.row_idx()[p]);
                        }
                    }
                }
                *out = Complex64::new(g_re.combined(b_re), g_im.combined(b_im));
                if !complex_is_finite(*out) {
                    return;
                }
            }
            // On a retry the compensation buffer is free after the
            // residual. Save the trial here before overwriting its column.
            if retry_candidate {
                self.compensation.copy_from_slice(input);
            }
            for ((out, &r), &scale) in correction
                .col_as_slice_mut(0)
                .iter_mut()
                .zip(&self.residual)
                .zip(row)
            {
                *out = r * scale;
            }
            if self.factors.solve_in_place(correction, operation).is_err() {
                return;
            }
            let candidate = correction.col_as_slice_mut(0);
            let mut changed = false;
            let base = if retry_candidate {
                self.compensation.as_slice()
            } else {
                &*solution
            };
            for ((v, &x), &scale) in candidate.iter_mut().zip(base).zip(col) {
                let delta = *v * scale;
                *v = x + delta;
                // A large quadrature term can hide a material change
                // in the real part, and vice versa. Ignore corrections
                // below roundoff at the scale of the whole phasor.
                let significant = |update: Value, y: Value| {
                    update.abs() > Value::EPSILON.sqrt() * y.abs()
                        && update.abs() > Value::EPSILON * complex_abs1(*v)
                };
                changed |= (pass == 0 && *v != x)
                    || significant(delta.re, v.re)
                    || significant(delta.im, v.im);
            }
            if complex_componentwise_backward_error(
                csc,
                values,
                candidate,
                rhs,
                None,
                &mut self.residual,
                &mut self.denominator,
                &mut self.compensation,
                &mut self.row_nnz,
                operation,
            )
            .is_ok_and(|error| error.accepted())
            {
                solution.copy_from_slice(candidate);
                if !changed {
                    break;
                }
            } else {
                retry_candidate = true;
            }
        }
        if self.has_metered_paths {
            unresolved_split(solution);
        }
    }

    /// Whether the system is singular to working precision: the rounding of
    /// its own coefficients could move `solution`, the last one measured, by
    /// more than its size. A net that nothing holds gives such a system, and
    /// the certificate alone would accept a voltage of 1e15 V for it.
    fn is_singular_to_rounding(
        &mut self,
        solution: &[Complex64],
        operation: ComplexSolveOp,
    ) -> Result<bool, SolverError> {
        for ((rounding, &weight), &row_nnz) in self
            .rhs
            .col_as_slice_mut(0)
            .iter_mut()
            .zip(&self.denominator)
            .zip(&self.row_nnz)
        {
            let terms = row_nnz.saturating_add(1) as Value;
            *rounding = Complex64::new(terms * Value::EPSILON * weight, 0.0);
        }
        self.factors.solve_in_place(&mut self.rhs, operation)?;
        let largest = |values: &[Complex64]| {
            values.iter().fold(0.0, |largest: Value, &value| {
                largest.max(complex_abs1(value))
            })
        };
        let shift = self.rhs.col_as_slice(0);
        Ok(!shift.iter().copied().all(complex_is_finite) || largest(shift) > largest(solution))
    }

    /// Set the residual to `b - A*(solution + rest)`, for a solution held in
    /// two doubles.
    fn residual_of_two_doubles(
        &mut self,
        csc: &SymbolicSparseColMat<usize>,
        solution: &[Complex64],
        rest: &[Complex64],
        operation: ComplexSolveOp,
    ) {
        self.residual.clone_from(&self.scaled_rhs);
        self.compensation.clear();
        self.compensation
            .resize(csc.nrows(), Complex64::new(0.0, 0.0));
        for col in 0..csc.ncols() {
            for idx in csc.col_ptr()[col]..csc.col_ptr()[col + 1] {
                let row = csc.row_idx()[idx];
                let (equation, unknown) = match operation {
                    ComplexSolveOp::Normal => (row, col),
                    ComplexSolveOp::Transpose => (col, row),
                };
                for x in [solution[unknown], rest[unknown]] {
                    complex_dd_subtract(
                        &mut self.residual[equation],
                        &mut self.compensation[equation],
                        self.scaled_values[idx],
                        x,
                    );
                }
            }
        }
        for (residual, &compensation) in self.residual.iter_mut().zip(&self.compensation) {
            *residual += compensation;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComplexSolveOp {
    Normal,
    Transpose,
}

#[inline]
fn complex_is_finite(value: Complex64) -> bool {
    value.re.is_finite() && value.im.is_finite()
}

#[inline]
fn complex_abs1(value: Complex64) -> Value {
    (value.re.abs() + value.im.abs()).min(Value::MAX)
}

// A grounded capacitor can expose a weak return under a series
// conductance. If this end has no visible return, only a matching
// lead at the other end qualifies, avoiding ordinary RC ladders.
fn grounded_series_load(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Complex64],
    col: usize,
    diagonal: Complex64,
) -> bool {
    let guard = Value::EPSILON.sqrt().sqrt() * diagonal.re;
    if diagonal.im.abs() >= guard {
        return false;
    }
    (csc.col_ptr()[col]..csc.col_ptr()[col + 1]).any(|k| {
        let x = values[k];
        let shunt = diagonal.re + x.re;
        if x.im != 0.0 || shunt.abs() >= guard {
            return false;
        }
        let i = csc.row_idx()[k];
        find_csc_offset(csc, i, i).is_some_and(|p| {
            let lead = values[p];
            if lead.im != 0.0 {
                return false;
            }
            let isolated = csc.col_ptr()[i + 1] - csc.col_ptr()[i] == 2;
            if weak_lead_return(lead.re, -x.re) {
                // An additional branch can hold this voltage directly.
                isolated
            } else {
                // A resistive chain or junction needs a visible return.
                !isolated && shunt != 0.0
            }
        })
    })
}

/// Build `D_r * A * D_c` for a complex matrix. Positive real diagonal
/// scalings preserve phase while bringing both axes into a numerically safe
/// range for sparse pivoting.
fn equilibrate_complex_matrix(
    (csc, layout, values): (&SymbolicSparseColMat<usize>, &ResidualLayout, &[Complex64]),
    real_tails: Option<(&[Value], &[Value])>,
    scaled_values: &mut Vec<Complex64>,
    row_scale: &mut Vec<Value>,
    col_scale: &mut Vec<Value>,
    reactive_columns: &mut Vec<usize>,
    has_metered_paths: &mut bool,
) -> Result<Option<CommonVoltage>, SolverError> {
    let nrows = csc.nrows();
    let ncols = csc.ncols();
    if values.len() != csc.row_idx().len() {
        return Err(SolverError::InvalidCircuit(
            "Complex sparse equilibration dimension mismatch".to_string(),
        ));
    }

    scaled_values.resize(values.len(), Complex64::new(0.0, 0.0));
    reactive_columns.clear();
    let mut reactive_count = 0;
    let mut resistive_branches = 0;
    row_scale.resize(nrows, 1.0);
    col_scale.resize(ncols, 1.0);

    let col_ptr = csc.col_ptr();
    let row_idx = csc.row_idx();
    for col in 0..ncols {
        let mut max_abs: Value = 0.0;
        let span = col_ptr[col]..col_ptr[col + 1];
        for (&value, &row) in values[span.clone()].iter().zip(&row_idx[span.clone()]) {
            if row == col && value.im != 0.0 {
                // Besides winding impedances, keep highly unbalanced
                // mixed diagonals with both real and reactive links
                // to other nodes, or with a weak grounded load.
                let (g, b) = (value.re.abs(), value.im.abs());
                reactive_count += 1;
                let opposed =
                    |a: Value, z: Value| z != 0.0 && a.is_sign_negative() != z.is_sign_negative();
                let entries = &values[span.clone()];
                if g == 0.0
                    || (g.min(b) < 32.0 * Value::EPSILON.sqrt().sqrt() * g.max(b)
                        && ((entries.iter().any(|x| opposed(value.im, x.im))
                            && entries.iter().any(|x| opposed(value.re, x.re)))
                            || grounded_series_load(csc, values, col, value)))
                {
                    reactive_columns.push(col);
                }
            } else if row == col && value.re < 0. {
                resistive_branches += 1;
            }
            if !complex_is_finite(value) {
                return Err(SolverError::Overflow);
            }
            max_abs = max_abs.max(complex_abs1(value));
        }
        if max_abs == 0.0 {
            return Err(SolverError::SingularMatrix);
        }
        let scale = finite_reciprocal_scale(max_abs);
        col_scale[col] = scale;
        for (scaled, &value) in scaled_values[span.clone()].iter_mut().zip(&values[span]) {
            *scaled = value * scale;
        }
    }

    row_scale.fill(0.0);
    // Both row passes consume the same consecutive CSC entries.
    for (&row, &scaled) in row_idx.iter().zip(&*scaled_values) {
        row_scale[row] = row_scale[row].max(complex_abs1(scaled));
    }
    for scale in row_scale.iter_mut() {
        if *scale == 0.0 {
            return Err(SolverError::SingularMatrix);
        }
        *scale = finite_reciprocal_scale(*scale);
    }
    for (&row, scaled) in row_idx.iter().zip(scaled_values) {
        *scaled *= row_scale[row];
        if !complex_is_finite(*scaled) {
            return Err(SolverError::Overflow);
        }
    }
    *has_metered_paths = real_tails.is_some() && resistive_branches >= 2;
    if reactive_count == 1 || (reactive_count == 0 && real_tails.is_some()) {
        grounded_rc_reference(csc, layout, values, real_tails)
    } else {
        Ok(None)
    }
}

fn scale_complex_rhs(
    rhs: &[Complex64],
    row_scale: &[Value],
    scaled_rhs: &mut Vec<Complex64>,
) -> Result<(), SolverError> {
    if rhs.len() != row_scale.len() {
        return Err(SolverError::InvalidCircuit(
            "Complex RHS scaling dimension mismatch".to_string(),
        ));
    }
    scaled_rhs.resize(rhs.len(), Complex64::new(0.0, 0.0));
    for ((scaled, &value), &scale) in scaled_rhs.iter_mut().zip(rhs).zip(row_scale) {
        if !complex_is_finite(value) {
            return Err(SolverError::Overflow);
        }
        *scaled = value * scale;
        if !complex_is_finite(*scaled) {
            return Err(SolverError::Overflow);
        }
    }
    Ok(())
}

fn scale_complex_denominator_floor(
    floor: &[Value],
    row_scale: &[Value],
    scaled_floor: &mut Vec<Value>,
) -> Result<(), SolverError> {
    if floor.len() != row_scale.len() {
        return Err(SolverError::InvalidCircuit(
            "Complex denominator-floor scaling dimension mismatch".to_string(),
        ));
    }
    scaled_floor.resize(floor.len(), 0.0);
    for ((scaled, &value), &scale) in scaled_floor.iter_mut().zip(floor).zip(row_scale) {
        if !value.is_finite() || value < 0.0 || !scale.is_finite() || scale <= 0.0 {
            return Err(SolverError::InvalidCircuit(
                "Complex solve denominator floors must be finite and non-negative".to_string(),
            ));
        }
        *scaled = value * scale;
        if !scaled.is_finite() {
            return Err(SolverError::Overflow);
        }
    }
    Ok(())
}

#[inline]
fn dd_add(hi: &mut Value, lo: &mut Value, add_hi: Value, add_lo: Value) {
    let sum = *hi + add_hi;
    let virtual_addend = sum - *hi;
    let sum_error = (*hi - (sum - virtual_addend)) + (add_hi - virtual_addend);
    let tail = *lo + add_lo + sum_error;
    let refined = sum + tail;
    *lo = tail - (refined - sum);
    *hi = refined;
}

#[inline]
fn complex_dd_subtract(
    residual: &mut Complex64,
    compensation: &mut Complex64,
    value: Complex64,
    x: Complex64,
) {
    let product_re_1 = (-value.re) * x.re;
    let product_re_1_lo = (-value.re).mul_add(x.re, -product_re_1);
    let product_re_2 = value.im * x.im;
    let product_re_2_lo = value.im.mul_add(x.im, -product_re_2);
    let product_im_1 = (-value.re) * x.im;
    let product_im_1_lo = (-value.re).mul_add(x.im, -product_im_1);
    let product_im_2 = (-value.im) * x.re;
    let product_im_2_lo = (-value.im).mul_add(x.re, -product_im_2);
    dd_add(
        &mut residual.re,
        &mut compensation.re,
        product_re_1,
        product_re_1_lo,
    );
    dd_add(
        &mut residual.re,
        &mut compensation.re,
        product_re_2,
        product_re_2_lo,
    );
    dd_add(
        &mut residual.im,
        &mut compensation.im,
        product_im_1,
        product_im_1_lo,
    );
    dd_add(
        &mut residual.im,
        &mut compensation.im,
        product_im_2,
        product_im_2_lo,
    );
}

/// Whether a finite scalar product is safe to use in a componentwise
/// certificate at the IEEE-754 underflow boundary.
///
/// FMA-based error transforms are reliable for normal products because any
/// unrepresented tail is bounded by ordinary relative rounding error. A
/// subnormal product has no such relative bound: both the rounded product and
/// its FMA tail can lose an order-one fraction of the exact value. Decompose
/// the operands as dyadic integers so an exact subnormal product is accepted
/// only when it is itself representable as binary64.
#[inline]
fn scalar_product_is_certificate_safe(left: Value, right: Value) -> bool {
    const FRACTION_MASK: u64 = (1_u64 << 52) - 1;

    let decompose = |value: Value| -> Option<(u64, i32)> {
        let bits = value.to_bits() & 0x7fff_ffff_ffff_ffff;
        let fraction = bits & FRACTION_MASK;
        let biased_exponent = ((bits >> 52) & 0x7ff) as i32;
        if biased_exponent == 0 {
            (fraction != 0).then_some((fraction, -1074))
        } else {
            Some(((1_u64 << 52) | fraction, biased_exponent - 1023 - 52))
        }
    };

    let (left_significand, left_exponent) = match decompose(left) {
        Some(parts) => parts,
        None => return true,
    };
    let (right_significand, right_exponent) = match decompose(right) {
        Some(parts) => parts,
        None => return true,
    };
    let product = u128::from(left_significand) * u128::from(right_significand);
    let trailing_zeros = product.trailing_zeros();
    let odd_significand = product >> trailing_zeros;
    let significand_bits = (u128::BITS - odd_significand.leading_zeros()) as i32;
    let lowest_exponent = left_exponent + right_exponent + trailing_zeros as i32;
    let highest_exponent = lowest_exponent + significand_bits - 1;

    highest_exponent >= -1022 || (lowest_exponent >= -1074 && significand_bits <= 53)
}

fn try_filled_vec<T: Clone>(len: usize, value: T) -> Result<Vec<T>, SolverError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| SolverError::OutOfMemory)?;
    values.resize(len, value);
    Ok(values)
}

/// Componentwise backward-error evidence for a complex transposed solve.
///
/// This report is exposed for bounded matrix-free iterative refinement. A
/// caller must still reject the candidate unless [`Self::is_accepted`]
/// returns `true`.
#[doc(hidden)]
#[derive(Debug)]
#[must_use = "backward-error evidence must be checked before accepting a solution"]
pub struct ComplexTransposeBackwardErrorReport {
    residual: Vec<Complex64>,
    denominator: Vec<Value>,
    row_nnz: Vec<usize>,
    componentwise_error: Value,
    acceptance_ratio: Value,
    accepted: bool,
}

impl ComplexTransposeBackwardErrorReport {
    /// Compensated residual `b - A^T*x`, in equation order.
    pub fn residual(&self) -> &[Complex64] {
        &self.residual
    }

    /// Maximum componentwise backward error across all equations.
    pub fn componentwise_error(&self) -> Value {
        self.componentwise_error
    }

    /// Maximum ratio of componentwise error to the per-row acceptance limit.
    pub fn acceptance_ratio(&self) -> Value {
        self.acceptance_ratio
    }

    /// Whether every equation satisfies the shared backward-error policy.
    pub fn is_accepted(&self) -> bool {
        self.accepted
    }

    /// The largest residual `equation` is allowed.
    pub fn allowed_residual(&self, equation: usize) -> Value {
        self.denominator[equation] * backward_error_tolerance(self.row_nnz[equation])
    }

    /// Power-of-two row scale that makes one unit of scaled residual
    /// comparable to the row's componentwise acceptance threshold.
    ///
    /// The scale is clamped to the finite normal binary64 exponent range. A
    /// structurally zero row has no meaningful denominator and receives an
    /// identity scale; its nonzero residual will still fail certification.
    pub fn refinement_row_scale(&self, row: usize) -> Option<Value> {
        let denominator = *self.denominator.get(row)?;
        let row_nnz = *self.row_nnz.get(row)?;
        if denominator == 0.0 {
            return Some(1.0);
        }
        let target_log2 = denominator.log2() + backward_error_tolerance(row_nnz).log2();
        let exponent = (-target_log2.floor()).clamp(-1022.0, 1023.0) as i32;
        Some(2.0_f64.powi(exponent))
    }
}

/// Analyze a complex transpose solution from caller-owned matrix entries.
///
/// `equations` and `unknowns` describe the native shape of `A`, and every
/// entry is `(row, column, value)` in that native orientation. This function
/// certifies `A^T*x=b` without conjugating entries, so the candidate contains
/// `equations` values and the right-hand side contains `unknowns` values.
///
/// The analysis is the Oettli-Prager componentwise backward error, held to
/// the same per-equation tolerance as RSpice's sparse complex solves: each
/// equation's residual is measured against its weight `|b| + |A|*|x|`, and
/// that weight is floored at `n*eps*(sum|a| * max|x| + |b|)` over the
/// equation's own coefficients, its share of `n*eps*(‖A‖∞‖x‖∞ + ‖b‖∞)` for `n`
/// equations. An equation whose unknowns are rounding noise of exactly
/// cancelling ones, as at a node a balanced cell holds at zero, has a weight
/// at roundoff and could never pass a pure componentwise test; the floor
/// still asks its residual to sit far below roundoff of its own coefficients.
/// An equation with real weight is judged componentwise, and because the
/// floor is the equation's own, a badly scaled equation is not excused by
/// larger ones elsewhere. Entries with
/// duplicate coordinates deliberately remain separate physical
/// contributions: each nonzero contribution participates independently in
/// `|A|*|x|` and the per-equation rounding budget. Callers requiring the
/// backward error of a coalesced algebraic matrix must coalesce entries before
/// invoking this function. An inaccurate finite candidate is returned as a
/// report so a bounded refinement caller can use the compensated residual and
/// exact acceptance scaling.
///
/// # Errors
///
/// Returns [`SolverError::InvalidCircuit`] for dimension or entry-index
/// mismatches, [`SolverError::Overflow`] for any non-finite input or
/// intermediate accumulation, and [`SolverError::OutOfMemory`] if the linear
/// analysis workspace cannot be allocated.
#[doc(hidden)]
pub fn analyze_complex_transpose_solution_by_entry_visitor(
    equations: usize,
    unknowns: usize,
    solution: &[Complex64],
    rhs: &[Complex64],
    visit: impl FnOnce(&mut dyn FnMut(usize, usize, Complex64)),
) -> Result<ComplexTransposeBackwardErrorReport, SolverError> {
    if solution.len() != equations || rhs.len() != unknowns {
        return Err(SolverError::InvalidCircuit(format!(
            "Complex entry-stream certification dimension mismatch: native matrix is {equations}x{unknowns}, solution has {}, RHS has {}",
            solution.len(),
            rhs.len()
        )));
    }
    if solution
        .iter()
        .copied()
        .any(|value| !complex_is_finite(value))
        || rhs.iter().copied().any(|value| !complex_is_finite(value))
    {
        return Err(SolverError::Overflow);
    }

    let certificate_equations = rhs.len();
    let mut residual = try_filled_vec(certificate_equations, Complex64::new(0.0, 0.0))?;
    residual.copy_from_slice(rhs);
    let mut compensation = try_filled_vec(certificate_equations, Complex64::new(0.0, 0.0))?;
    let mut denominator = try_filled_vec(certificate_equations, 0.0)?;
    let mut row_nnz = try_filled_vec(certificate_equations, 0usize)?;
    let mut row_magnitude = try_filled_vec::<Value>(certificate_equations, 0.0)?;
    for (row, &value) in rhs.iter().enumerate() {
        denominator[row] = complex_abs1(value);
    }

    let mut entry_error = None;
    let mut certify_entry = |row: usize, column: usize, native_value: Complex64| {
        if entry_error.is_some() {
            return;
        }
        let result = (|| -> Result<(), SolverError> {
            if row >= equations || column >= unknowns {
                return Err(SolverError::InvalidCircuit(format!(
                    "Complex entry-stream certification index ({row}, {column}) is outside native {equations}x{unknowns} matrix"
                )));
            }
            if !complex_is_finite(native_value) {
                return Err(SolverError::Overflow);
            }
            let equation = column;
            let x_index = row;
            let value = native_value;
            let x = solution[x_index];
            if [
                (value.re, x.re),
                (value.im, x.im),
                (value.re, x.im),
                (value.im, x.re),
            ]
            .into_iter()
            .any(|(left, right)| !scalar_product_is_certificate_safe(left, right))
            {
                return Err(SolverError::InaccurateSolution(Value::MAX));
            }
            let magnitude = complex_abs1(value) * complex_abs1(x);
            if !magnitude.is_finite() {
                return Err(SolverError::Overflow);
            }
            denominator[equation] = (denominator[equation] + magnitude).min(Value::MAX);
            row_magnitude[equation] =
                (row_magnitude[equation] + complex_abs1(value)).min(Value::MAX);
            if value != Complex64::new(0.0, 0.0) {
                row_nnz[equation] = row_nnz[equation].saturating_add(1);
            }
            complex_dd_subtract(
                &mut residual[equation],
                &mut compensation[equation],
                value,
                x,
            );
            if !complex_is_finite(residual[equation]) || !complex_is_finite(compensation[equation])
            {
                return Err(SolverError::Overflow);
            }
            Ok(())
        })();
        if let Err(error) = result {
            entry_error = Some(error);
        }
    };
    visit(&mut certify_entry);
    if let Some(error) = entry_error {
        return Err(error);
    }

    let largest_unknown = solution.iter().fold(0.0, |largest: Value, &value| {
        largest.max(complex_abs1(value))
    });
    let roundoff = certificate_equations as Value * Value::EPSILON;
    let mut componentwise_error: Value = 0.0;
    let mut acceptance_ratio: Value = 0.0;
    let mut accepted = true;
    for equation in 0..certificate_equations {
        residual[equation] += compensation[equation];
        let residual_abs = complex_abs1(residual[equation]);
        let weight = denominator[equation];
        let row_scale = (row_magnitude[equation] * largest_unknown).min(Value::MAX);
        let floor = (row_scale + complex_abs1(rhs[equation])).min(Value::MAX) * roundoff;
        let scale = weight.max(floor);
        denominator[equation] = scale;
        if !complex_is_finite(residual[equation])
            || !residual_abs.is_finite()
            || !scale.is_finite()
            || scale < 0.0
        {
            return Err(SolverError::Overflow);
        }
        let row_error = if residual_abs == 0.0 {
            0.0
        } else if scale == 0.0 {
            Value::MAX
        } else {
            (residual_abs / scale).min(Value::MAX)
        };
        componentwise_error = componentwise_error.max(row_error);
        accepted &= row_error <= backward_error_tolerance(row_nnz[equation]);
        acceptance_ratio = acceptance_ratio
            .max((row_error / backward_error_tolerance(row_nnz[equation])).min(Value::MAX));
    }
    Ok(ComplexTransposeBackwardErrorReport {
        residual,
        denominator,
        row_nnz,
        componentwise_error,
        acceptance_ratio,
        accepted,
    })
}

/// Certify a complex transpose solution from caller-owned matrix entries.
///
/// This is the strict acceptance wrapper around
/// [`analyze_complex_transpose_solution_by_entry_visitor`].
///
/// # Errors
///
/// In addition to the analysis errors, returns
/// [`SolverError::InaccurateSolution`] when the finite candidate fails the
/// shared componentwise backward-error criterion.
#[doc(hidden)]
pub fn certify_complex_transpose_solution_by_entry_visitor(
    equations: usize,
    unknowns: usize,
    solution: &[Complex64],
    rhs: &[Complex64],
    visit: impl FnOnce(&mut dyn FnMut(usize, usize, Complex64)),
) -> Result<(), SolverError> {
    let report = analyze_complex_transpose_solution_by_entry_visitor(
        equations, unknowns, solution, rhs, visit,
    )?;
    if report.is_accepted() {
        Ok(())
    } else {
        Err(SolverError::InaccurateSolution(
            report.componentwise_error(),
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn complex_componentwise_backward_error(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Complex64],
    solution: &[Complex64],
    rhs: &[Complex64],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Complex64>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Complex64>,
    row_nnz: &mut Vec<usize>,
    operation: ComplexSolveOp,
) -> Result<BackwardError, SolverError> {
    if let Some(floor) = denominator_floor
        && (floor.len() != rhs.len()
            || floor.iter().any(|value| !value.is_finite() || *value < 0.0))
    {
        return Err(SolverError::InvalidCircuit(
            "Complex backward-error denominator floors must match the RHS and be finite and non-negative"
                .to_string(),
        ));
    }
    let fast = fast_complex_componentwise_backward_error(
        csc,
        values,
        solution,
        rhs,
        denominator_floor,
        residual,
        denominator,
        row_nnz,
        operation,
    )?;
    if fast.accepted() {
        return Ok(fast);
    }
    compensated_complex_componentwise_backward_error(
        csc,
        values,
        solution,
        rhs,
        denominator_floor,
        residual,
        denominator,
        compensation,
        row_nnz,
        operation,
    )
}

/// Certify the refused, scaled `solution` with the unknowns that homogeneous
/// equations prove zero set to exact zero, and then with its LU remnants zeroed
/// too. `system` is the pattern, its row traversal and the unscaled values.
///
/// Returns the backward error of the solution it certified, which it leaves in
/// `solution`, or of the last one refused; a refused remnant projection is
/// dropped.
fn certify_with_exact_zeros(
    ws: &mut ComplexLuWorkspace,
    system: (&SymbolicSparseColMat<usize>, &ResidualLayout, &[Complex64]),
    rhs: &[Complex64],
    solution: &mut Vec<Complex64>,
    refused: BackwardError,
    floored: bool,
    operation: ComplexSolveOp,
) -> Result<BackwardError, SolverError> {
    let (csc, layout, values) = system;
    let mut error = refused;
    if canonicalize_complex_homogeneous_zero_constraints(
        csc, layout, values, rhs, solution, operation,
    ) {
        error = ws.backward_error(csc, solution, floored, operation)?;
        if error.accepted() {
            return Ok(error);
        }
    }
    if let Some(projected) =
        zero_complex_lu_remnants(csc, &ws.scaled_values, &ws.scaled_rhs, solution, operation)
    {
        let projected_error = ws.backward_error(csc, &projected, floored, operation)?;
        if projected_error.accepted() {
            *solution = projected;
            return Ok(projected_error);
        }
    }
    Ok(error)
}

/// [`zero_lu_remnants`] for a complex solve.
fn zero_complex_lu_remnants(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Complex64],
    rhs: &[Complex64],
    solution: &[Complex64],
    operation: ComplexSolveOp,
) -> Option<Vec<Complex64>> {
    zero_lu_remnants(
        csc,
        values,
        rhs,
        solution,
        operation != ComplexSolveOp::Normal,
    )
}

#[allow(clippy::too_many_arguments)]
fn fast_complex_componentwise_backward_error(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Complex64],
    solution: &[Complex64],
    rhs: &[Complex64],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Complex64>,
    denominator: &mut Vec<Value>,
    row_nnz: &mut Vec<usize>,
    operation: ComplexSolveOp,
) -> Result<BackwardError, SolverError> {
    let nrows = csc.nrows();
    let ncols = csc.ncols();
    if values.len() != csc.row_idx().len() || solution.len() != ncols || rhs.len() != nrows {
        return Err(SolverError::InvalidCircuit(
            "Complex sparse backward-error dimension mismatch".to_string(),
        ));
    }
    residual.resize(nrows, Complex64::new(0.0, 0.0));
    denominator.resize(nrows, 0.0);
    row_nnz.resize(nrows, 0);
    row_nnz.fill(0);
    for row in 0..nrows {
        if !complex_is_finite(rhs[row]) {
            return Err(SolverError::Overflow);
        }
        residual[row] = rhs[row];
        denominator[row] = complex_abs1(rhs[row]);
    }
    for col in 0..ncols {
        let span = csc.col_ptr()[col]..csc.col_ptr()[col + 1];
        for (&original_row, &entry) in csc.row_idx()[span.clone()].iter().zip(&values[span]) {
            let (equation, x_index, value) = match operation {
                ComplexSolveOp::Normal => (original_row, col, entry),
                ComplexSolveOp::Transpose => (col, original_row, entry),
            };
            let x = solution[x_index];
            let product = value * x;
            let magnitude = complex_abs1(value) * complex_abs1(x);
            if !complex_is_finite(value)
                || !complex_is_finite(x)
                || !complex_is_finite(product)
                || !magnitude.is_finite()
            {
                return Err(SolverError::Overflow);
            }
            residual[equation] -= product;
            if value != Complex64::new(0.0, 0.0) {
                row_nnz[equation] = row_nnz[equation].saturating_add(1);
            }
            denominator[equation] = (denominator[equation] + magnitude).min(Value::MAX);
        }
    }
    let mut error: Value = 0.0;
    let mut acceptance_ratio: Value = 0.0;
    for row in 0..nrows {
        let safe1 = (row_nnz[row].saturating_add(1) as Value) * Value::MIN_POSITIVE;
        let residual_abs = complex_abs1(residual[row]);
        let scale = denominator[row].max(denominator_floor.map_or(0.0, |floor| floor[row]));
        if !residual_abs.is_finite() || !scale.is_finite() {
            return Err(SolverError::Overflow);
        }
        let row_error = residual_abs / scale.max(safe1);
        // One complex multiply/subtract is bounded by several scalar
        // roundings; sixteen epsilons per active term is conservative.
        let certified_error =
            row_error + 16.0 * (row_nnz[row].saturating_add(1) as Value) * Value::EPSILON;
        error = error.max(row_error);
        acceptance_ratio =
            acceptance_ratio.max(certified_error / backward_error_tolerance(row_nnz[row]));
    }
    Ok(BackwardError {
        componentwise: error,
        acceptance_ratio,
    })
}

#[allow(clippy::too_many_arguments)]
fn compensated_complex_componentwise_backward_error(
    csc: &SymbolicSparseColMat<usize>,
    values: &[Complex64],
    solution: &[Complex64],
    rhs: &[Complex64],
    denominator_floor: Option<&[Value]>,
    residual: &mut Vec<Complex64>,
    denominator: &mut Vec<Value>,
    compensation: &mut Vec<Complex64>,
    row_nnz: &mut Vec<usize>,
    operation: ComplexSolveOp,
) -> Result<BackwardError, SolverError> {
    let nrows = csc.nrows();
    let ncols = csc.ncols();
    if values.len() != csc.row_idx().len() || solution.len() != ncols || rhs.len() != nrows {
        return Err(SolverError::InvalidCircuit(
            "Complex sparse backward-error dimension mismatch".to_string(),
        ));
    }

    residual.resize(nrows, Complex64::new(0.0, 0.0));
    denominator.resize(nrows, 0.0);
    compensation.resize(nrows, Complex64::new(0.0, 0.0));
    compensation.fill(Complex64::new(0.0, 0.0));
    row_nnz.resize(nrows, 0);
    row_nnz.fill(0);
    for row in 0..nrows {
        if !complex_is_finite(rhs[row]) {
            return Err(SolverError::Overflow);
        }
        residual[row] = rhs[row];
        denominator[row] = complex_abs1(rhs[row]);
    }

    let col_ptr = csc.col_ptr();
    let row_idx = csc.row_idx();
    for col in 0..ncols {
        for idx in col_ptr[col]..col_ptr[col + 1] {
            let original_row = row_idx[idx];
            let (equation, x_index, value) = match operation {
                ComplexSolveOp::Normal => (original_row, col, values[idx]),
                ComplexSolveOp::Transpose => (col, original_row, values[idx]),
            };
            let x = solution[x_index];
            let magnitude = complex_abs1(value) * complex_abs1(x);
            if !complex_is_finite(value) || !complex_is_finite(x) || !magnitude.is_finite() {
                return Err(SolverError::Overflow);
            }
            if value != Complex64::new(0.0, 0.0) {
                row_nnz[equation] = row_nnz[equation].saturating_add(1);
            }
            complex_dd_subtract(
                &mut residual[equation],
                &mut compensation[equation],
                value,
                x,
            );
            denominator[equation] = (denominator[equation] + magnitude).min(Value::MAX);
        }
    }

    let mut error: Value = 0.0;
    let mut acceptance_ratio: Value = 0.0;
    for row in 0..nrows {
        residual[row] += compensation[row];
        let safe1 = (row_nnz[row].saturating_add(1) as Value) * Value::MIN_POSITIVE;
        let residual_abs = complex_abs1(residual[row]);
        let scale = denominator[row].max(denominator_floor.map_or(0.0, |floor| floor[row]));
        if !residual_abs.is_finite() || !scale.is_finite() {
            return Err(SolverError::Overflow);
        }
        let row_error = residual_abs / scale.max(safe1);
        error = error.max(row_error);
        acceptance_ratio = acceptance_ratio.max(row_error / backward_error_tolerance(row_nnz[row]));
    }
    Ok(BackwardError {
        componentwise: error,
        acceptance_ratio,
    })
}

/// ComplexMatrix for AC small-signal analysis
///
/// Shares the same sparsity structure as a StaticMatrix but uses Complex64 values.
/// This enables AC analysis at different frequencies without rebuilding topology.
pub struct ComplexMatrix {
    /// Matrix row count.
    pub nrows: usize,
    /// Matrix column count.
    pub ncols: usize,
    /// Frozen CSC sparsity pattern (cloned from the real matrix once)
    csc: Arc<SymbolicSparseColMat<usize>>,
    /// Shared row traversal of the same immutable pattern.
    residual_layout: Arc<ResidualLayout>,
    /// Complex values (updated for each frequency)
    values: Vec<Complex64>,
    /// Allocated per component only on its first inexact addition.
    real_lo: Vec<Value>,
    imag_lo: Vec<Value>,
    /// Identity of the real sparsity pattern from which this matrix was made.
    pattern_id: u64,
    /// Reusable LU workspace.
    lu: Option<ComplexLuWorkspace>,
    /// The factors of the solves in extended precision; none until a first.
    extended: Option<Box<ExtendedEquivalent>>,
    /// Faer symbolic analysis already paid for by the real matrix, when its
    /// solves went through faer; a faer complex solve reuses it.
    real_symbolic: Option<Arc<sparse_lu::SymbolicLu<usize>>>,
    /// Backend and pivot policy inherited from the real matrix.
    solver_options: SolverOptions,
    /// True while `lu.numeric` holds the factorization of the current
    /// `values`. Consecutive solves against unchanged values (noise analysis
    /// solves one matrix against many excitation vectors) skip refactorizing.
    factorization_valid: bool,
    /// First attempted stamp outside the frozen sparsity pattern.
    stamping_error: Option<MatrixStampError>,
}

impl ComplexMatrix {
    /// Create a ComplexMatrix with the same structure as a StaticMatrix
    pub fn from_real_structure(real_matrix: &StaticMatrix) -> Self {
        let nnz = real_matrix.values.len();
        Self {
            nrows: real_matrix.nrows,
            ncols: real_matrix.ncols,
            csc: real_matrix.csc.clone(),
            residual_layout: real_matrix.residual_layout.clone(),
            values: vec![Complex64::new(0.0, 0.0); nnz],
            real_lo: Vec::new(),
            imag_lo: Vec::new(),
            pattern_id: real_matrix.pattern_id,
            lu: None,
            extended: None,
            // A successful default KLU-only DC solve deliberately does not
            // pay for an independent faer symbolic analysis.
            real_symbolic: real_matrix.lu.as_ref().map(|ws| ws.symbolic.clone()),
            solver_options: real_matrix.solver_options,
            factorization_valid: false,
            stamping_error: None,
        }
    }

    /// Whether this matrix solves through faer's complex LU rather than
    /// Circuit LU on the real equivalent.
    ///
    /// Circuit LU is the default: over the AC, noise and pole-zero corpora it
    /// matched faer to round-off at no greater cost, and on arrays of stages
    /// sharing a few global nets faer's workspace ran away (3.1 GB against
    /// 0.2 GB for 200 OTA stages; 5000 stages could not allocate it at all).
    /// Faer remains the explicit opt-out.
    fn uses_faer_factors(&self) -> bool {
        self.solver_options.real_backend == RealSolverBackend::Faer
    }

    fn create_workspace(&mut self) -> Result<(), SolverError> {
        let factors = if self.uses_faer_factors() {
            let symbolic = match self.real_symbolic.take() {
                Some(symbolic) => symbolic,
                None => Arc::new(
                    sparse_lu::factorize_symbolic_lu(
                        self.csc.as_ref().as_ref(),
                        Default::default(),
                    )
                    .map_err(map_faer_error)?,
                ),
            };
            ComplexFactors::Faer(Box::new(FaerComplexFactors::new(symbolic)?))
        } else {
            ComplexFactors::RealEquivalent(Box::new(RealEquivalentFactors::new(
                &self.csc,
                self.solver_options,
            )?))
        };
        self.lu = Some(ComplexLuWorkspace {
            factors,
            has_metered_paths: false,
            reactive_columns: Vec::new(),
            weak_reference: None,
            rhs: Mat::zeros(self.nrows, 1),
            branch_correction: Mat::zeros(0, 1),
            scaled_values: Vec::new(),
            scaled_rhs: Vec::new(),
            scaled_denominator_floor: Vec::new(),
            row_scale: Vec::new(),
            col_scale: Vec::new(),
            residual: Vec::new(),
            denominator: Vec::new(),
            compensation: Vec::new(),
            row_nnz: Vec::new(),
        });
        self.factorization_valid = false;
        Ok(())
    }

    /// Start an independent stretch of a sweep on this same frozen pattern.
    /// The real-equivalent solver would otherwise reuse the previous row
    /// scaling and pivots. Faer already factors each new matrix independently.
    pub fn reset_numeric_history(&mut self) {
        self.factorization_valid = false;
        if let Some(workspace) = &mut self.lu
            && let ComplexFactors::RealEquivalent(factors) = &mut workspace.factors
        {
            factors.klu.reset_numeric_history();
        }
    }

    /// Stored entries of the real-equivalent factors, once a solve built them.
    #[cfg(test)]
    fn real_equivalent_factor_nnz(&self) -> Option<usize> {
        match &self.lu.as_ref()?.factors {
            ComplexFactors::RealEquivalent(factors) => {
                let (lower, upper) = factors.klu.factor_nnz();
                Some(lower + upper)
            }
            ComplexFactors::Faer(_) => None,
        }
    }

    #[inline(always)]
    fn add_component<const IMAG: bool>(&mut self, index: usize, stamp: Value) {
        let len = self.values.len();
        let (sum, tails) = if IMAG {
            (&mut self.values[index].im, &mut self.imag_lo)
        } else {
            (&mut self.values[index].re, &mut self.real_lo)
        };
        let previous = *sum;
        *sum += stamp;
        if previous.to_bits() != 0
            && self.solver_options.circuit_lu_robustness == CircuitLuRobustness::Enhanced
        {
            if let Some(low) = tails.get_mut(index) {
                recover_stamp(sum, low, previous, stamp, true);
            } else {
                let low = stamp_error(*sum, previous, stamp);
                if low != 0.0 {
                    Self::allocate_tail(tails, index, len, low);
                }
            }
        }
        self.factorization_valid = false;
    }

    #[cold]
    fn allocate_tail(tails: &mut Vec<Value>, index: usize, len: usize, low: Value) {
        tails.resize(len, 0.0);
        tails[index] = low;
    }

    /// Zero all values
    #[inline]
    pub fn clear_values(&mut self) {
        self.values.fill(Complex64::new(0.0, 0.0));
        self.real_lo.fill(0.0);
        self.imag_lo.fill(0.0);
        self.factorization_valid = false;
    }

    /// Add real value at (row, col)
    #[inline]
    pub fn add_real(&mut self, row: usize, col: usize, value: Value) {
        let idx = match find_csc_offset(&self.csc, row, col) {
            Some(idx) => idx,
            None => {
                self.record_missing_position("ComplexMatrix::add_real", row, col);
                return;
            }
        };
        self.add_component::<false>(idx, value);
    }

    /// Add complex value at (row, col)
    #[inline]
    pub fn add(&mut self, row: usize, col: usize, value: Complex64) {
        let idx = match find_csc_offset(&self.csc, row, col) {
            Some(idx) => idx,
            None => {
                self.record_missing_position("ComplexMatrix::add", row, col);
                return;
            }
        };
        self.add_component::<false>(idx, value.re);
        self.add_component::<true>(idx, value.im);
    }

    /// Add imaginary value (for frequency-dependent terms like jwC)
    #[inline]
    pub fn add_imag(&mut self, row: usize, col: usize, value: Value) {
        let idx = match find_csc_offset(&self.csc, row, col) {
            Some(idx) => idx,
            None => {
                self.record_missing_position("ComplexMatrix::add_imag", row, col);
                return;
            }
        };
        self.add_component::<true>(idx, value);
    }

    /// Direct real add using a precomputed CSC index.
    #[inline]
    pub fn stamp_direct_real(&mut self, idx: CscIndex, value: Value) {
        if !self.validate_direct_index("ComplexMatrix::stamp_direct_real", idx) {
            return;
        }
        self.add_component::<false>(idx.0, value);
    }

    /// Direct imaginary add using a precomputed CSC index.
    #[inline]
    pub fn stamp_direct_imag(&mut self, idx: CscIndex, value: Value) {
        if !self.validate_direct_index("ComplexMatrix::stamp_direct_imag", idx) {
            return;
        }
        self.add_component::<true>(idx.0, value);
    }

    /// Checked real add for callers that want an immediate structural error.
    #[inline]
    pub fn try_add_real(
        &mut self,
        row: usize,
        col: usize,
        value: Value,
    ) -> Result<(), SolverError> {
        let idx = match find_csc_offset(&self.csc, row, col) {
            Some(idx) => idx,
            None => {
                let missing = missing_matrix_position("ComplexMatrix::try_add_real", row, col);
                self.stamping_error
                    .get_or_insert(MatrixStampError::MissingPosition(missing));
                return Err(missing.into_solver_error());
            }
        };
        let combined = self.values[idx].re + value;
        if !value.is_finite() || !combined.is_finite() {
            return Err(SolverError::Overflow);
        }
        self.add_component::<false>(idx, value);
        Ok(())
    }

    /// Checked complex add for callers that want an immediate structural error.
    #[inline]
    pub fn try_add(&mut self, row: usize, col: usize, value: Complex64) -> Result<(), SolverError> {
        let idx = match find_csc_offset(&self.csc, row, col) {
            Some(idx) => idx,
            None => {
                let missing = missing_matrix_position("ComplexMatrix::try_add", row, col);
                self.stamping_error
                    .get_or_insert(MatrixStampError::MissingPosition(missing));
                return Err(missing.into_solver_error());
            }
        };
        let combined = self.values[idx] + value;
        if !complex_is_finite(value) || !complex_is_finite(combined) {
            return Err(SolverError::Overflow);
        }
        self.add_component::<false>(idx, value.re);
        self.add_component::<true>(idx, value.im);
        Ok(())
    }

    #[inline]
    fn record_missing_position(&mut self, method: &'static str, row: usize, col: usize) {
        self.stamping_error.get_or_insert_with(|| {
            MatrixStampError::MissingPosition(missing_matrix_position(method, row, col))
        });
    }

    #[inline]
    fn validate_direct_index(&mut self, method: &'static str, idx: CscIndex) -> bool {
        if idx.1 == self.pattern_id && idx.0 < self.values.len() {
            return true;
        }
        self.stamping_error
            .get_or_insert(MatrixStampError::InvalidIndex {
                method,
                offset: idx.0,
                index_pattern: idx.1,
                matrix_pattern: self.pattern_id,
            });
        false
    }

    #[inline]
    fn check_stamping_error(&self) -> Result<(), SolverError> {
        match self.stamping_error {
            Some(error) => Err(error.into_solver_error()),
            None => Ok(()),
        }
    }

    /// Materialize the real part of the sparse matrix as a dense matrix.
    pub fn to_dense_real(&self) -> Vec<Vec<Value>> {
        let col_ptr = self.csc.col_ptr();
        let row_idx = self.csc.row_idx();
        let mut dense = vec![vec![0.0; self.ncols]; self.nrows];
        for col in 0..self.ncols {
            let span = col_ptr[col]..col_ptr[col + 1];
            for (&row, value) in row_idx[span.clone()].iter().zip(&self.values[span]) {
                dense[row][col] = value.re;
            }
        }
        dense
    }

    /// Materialize the imaginary part of the sparse matrix as a dense matrix.
    pub fn to_dense_imag(&self) -> Vec<Vec<Value>> {
        let col_ptr = self.csc.col_ptr();
        let row_idx = self.csc.row_idx();
        let mut dense = vec![vec![0.0; self.ncols]; self.nrows];
        for col in 0..self.ncols {
            let span = col_ptr[col]..col_ptr[col + 1];
            for (&row, value) in row_idx[span.clone()].iter().zip(&self.values[span]) {
                dense[row][col] = value.im;
            }
        }
        dense
    }

    /// Visit the frozen CSC entries without materializing a dense matrix.
    /// Entries are yielded in deterministic column-major order, including
    /// structural zeros. Descriptor and diagnostic algorithms can filter the
    /// numeric values they need while preserving the production matrix's
    /// sparse memory footprint.
    pub fn for_each_stored(&self, mut visitor: impl FnMut(usize, usize, Complex64)) {
        let col_ptr = self.csc.col_ptr();
        let row_idx = self.csc.row_idx();
        for col in 0..self.ncols {
            let span = col_ptr[col]..col_ptr[col + 1];
            for (&row, &value) in row_idx[span.clone()].iter().zip(&self.values[span]) {
                visitor(row, col, value);
            }
        }
    }

    /// Whether a complex coefficient has a retained rounding remainder
    /// beyond the values exposed by row and column iteration.
    pub fn has_stamp_remainder(&self, row: usize, column: usize) -> bool {
        self.stamp_remainder(row, column) != Complex64::ZERO
    }

    /// Retained low part of this coefficient, or zero for an absent entry.
    /// Add it after subtracting known stamps from the row or column value.
    pub fn stamp_remainder(&self, row: usize, column: usize) -> Complex64 {
        if self.real_lo.is_empty() && self.imag_lo.is_empty() {
            return Complex64::ZERO;
        }
        find_csc_offset(&self.csc, row, column).map_or(Complex64::ZERO, |k| {
            Complex64::new(
                self.real_lo.get(k).copied().unwrap_or_default(),
                self.imag_lo.get(k).copied().unwrap_or_default(),
            )
        })
    }

    /// Iterate a column's original coefficients in row order, including
    /// structural zeros. This borrows only the column's own CSC entries.
    pub fn column_entries(
        &self,
        column: usize,
    ) -> Result<impl ExactSizeIterator<Item = (usize, Complex64)> + Clone + '_, SolverError> {
        self.check_stamping_error()?;
        if column >= self.ncols {
            return Err(SolverError::InvalidCircuit(
                "Complex column index is out of bounds".into(),
            ));
        }
        let span = self.csc.col_ptr()[column]..self.csc.col_ptr()[column + 1];
        Ok(self.csc.row_idx()[span.clone()]
            .iter()
            .copied()
            .zip(self.values[span].iter().copied()))
    }

    /// Iterate a row's original coefficients in column order, including
    /// structural zeros. Factorization does not replace these coefficients.
    /// The shared row layout makes traversal proportional to the row's stored
    /// entries, without allocating or scanning unrelated matrix columns.
    pub fn row_entries(
        &self,
        row: usize,
    ) -> Result<impl ExactSizeIterator<Item = (usize, Complex64)> + Clone + '_, SolverError> {
        self.check_stamping_error()?;
        if row >= self.nrows {
            return Err(SolverError::InvalidCircuit(
                "Complex row index is out of bounds".into(),
            ));
        }
        let layout = &self.residual_layout;
        Ok(
            (layout.row_ptr[row]..layout.row_ptr[row + 1]).map(|position| {
                (
                    layout.col_idx[position],
                    self.values[layout.csc_idx[position]],
                )
            }),
        )
    }

    /// Rows whose entries are all exactly zero (or absent), the complex twin
    /// of [`StaticMatrix::deficient_rows`]: the immediate structural suspects
    /// when a small-signal factorization reports a singular system. A row
    /// counts as constrained as soon as either component of any stored entry
    /// is nonzero, so a purely reactive row is never reported.
    pub fn deficient_rows(&self) -> Vec<usize> {
        let mut constrained = vec![false; self.nrows];
        let col_ptr = self.csc.col_ptr();
        let row_idx = self.csc.row_idx();
        for col in 0..self.ncols {
            let span = col_ptr[col]..col_ptr[col + 1];
            for (&row, value) in row_idx[span.clone()].iter().zip(&self.values[span]) {
                if value.re != 0.0 || value.im != 0.0 {
                    constrained[row] = true;
                }
            }
        }
        constrained
            .iter()
            .enumerate()
            .filter(|entry| !*entry.1)
            .map(|(row, _)| row)
            .collect()
    }

    /// Multiply the current sparse matrix by a complex vector without
    /// factorizing it.
    ///
    /// Distortion and sensitivity analyses use this to contract directional
    /// derivatives of the small-signal MNA operator while retaining the
    /// circuit's sparse structure.
    pub fn multiply_vector(&self, vector: &[Complex64]) -> Result<Vec<Complex64>, SolverError> {
        self.check_stamping_error()?;
        if self.ncols != vector.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Matrix column count {} doesn't match vector length {}",
                self.ncols,
                vector.len()
            )));
        }

        let col_ptr = self.csc.col_ptr();
        let row_idx = self.csc.row_idx();
        let mut product = vec![Complex64::new(0.0, 0.0); self.nrows];
        for col in 0..self.ncols {
            let input = vector[col];
            if !complex_is_finite(input) {
                return Err(SolverError::Overflow);
            }
            if input == Complex64::new(0.0, 0.0) {
                continue;
            }
            for idx in col_ptr[col]..col_ptr[col + 1] {
                let term = self.values[idx] * input;
                if !complex_is_finite(self.values[idx]) || !complex_is_finite(term) {
                    return Err(SolverError::Overflow);
                }
                product[row_idx[idx]] += term;
                if !complex_is_finite(product[row_idx[idx]]) {
                    return Err(SolverError::Overflow);
                }
            }
        }
        Ok(product)
    }

    /// Certify a caller-adjusted complex solution against this matrix and RHS.
    ///
    /// This uses the same compensated, componentwise backward-error criterion
    /// as the production solve. It is intended for exact-constraint
    /// canonicalization performed after factorization (for example, restoring
    /// an ideal voltage-source equation after equilibration/unscaling) and
    /// reuses the existing LU residual workspace without steady-state
    /// allocation.
    pub fn certify_solution(
        &mut self,
        solution: &[Complex64],
        rhs: &[Complex64],
    ) -> Result<(), SolverError> {
        self.check_stamping_error()?;
        if self.nrows != rhs.len() || self.ncols != solution.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Complex certification dimension mismatch: matrix is {}x{}, solution has {}, RHS has {}",
                self.nrows,
                self.ncols,
                solution.len(),
                rhs.len()
            )));
        }

        if !self.factorization_valid {
            return Err(SolverError::InvalidCircuit(
                "Complex solution certification requires a successful solve of the current matrix"
                    .to_string(),
            ));
        }
        let workspace = self.lu.as_mut().ok_or_else(|| {
            SolverError::InvalidCircuit(
                "Complex solution certification is missing its solve workspace".to_string(),
            )
        })?;
        let ComplexLuWorkspace {
            rhs: candidate_workspace,
            scaled_values,
            scaled_rhs,
            row_scale,
            col_scale,
            residual,
            denominator,
            compensation,
            row_nnz,
            ..
        } = workspace;
        if col_scale.len() != solution.len() || candidate_workspace.nrows() != solution.len() {
            return Err(SolverError::InvalidCircuit(
                "Complex solution certification scale dimension mismatch".to_string(),
            ));
        }
        scale_complex_rhs(rhs, row_scale, scaled_rhs)?;
        let scaled_candidate = candidate_workspace.col_as_slice_mut(0);
        for ((scaled, &value), &scale) in scaled_candidate
            .iter_mut()
            .zip(solution)
            .zip(col_scale.iter())
        {
            if !complex_is_finite(value) || !scale.is_finite() || scale <= 0.0 {
                return Err(SolverError::Overflow);
            }
            *scaled = value / scale;
            if !complex_is_finite(*scaled) {
                return Err(SolverError::Overflow);
            }
        }
        let error = complex_componentwise_backward_error(
            &self.csc,
            scaled_values,
            scaled_candidate,
            scaled_rhs,
            None,
            residual,
            denominator,
            compensation,
            row_nnz,
            ComplexSolveOp::Normal,
        )?;
        if error.accepted() {
            Ok(())
        } else {
            Err(SolverError::InaccurateSolution(error.componentwise))
        }
    }

    /// Set to exact zero every unknown of `A*x = b` that its homogeneous
    /// equations prove is zero: the one unknown of `a*x = 0`, then the last
    /// unknown of any `a*x + c*y = 0` whose others are proven, and so on along
    /// the chain. Returns whether any coordinate changed.
    ///
    /// The same projection a solve applies before failing its certificate, for
    /// a caller that adjusts a certified solution (as an exact-constraint
    /// canonicalization does) and must not leave a rounding remnant where the
    /// equations demand zero. It reads only which coefficients and right-hand
    /// sides are exactly zero; callers certify the complete system again.
    pub fn canonicalize_homogeneous_zeros(
        &self,
        rhs: &[Complex64],
        solution: &mut [Complex64],
    ) -> Result<bool, SolverError> {
        self.check_stamping_error()?;
        if self.nrows != rhs.len() || self.ncols != solution.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Complex canonicalization dimension mismatch: matrix is {}x{}, solution has {}, RHS has {}",
                self.nrows,
                self.ncols,
                solution.len(),
                rhs.len()
            )));
        }
        Ok(canonicalize_complex_homogeneous_zero_constraints(
            &self.csc,
            &self.residual_layout,
            &self.values,
            rhs,
            solution,
            ComplexSolveOp::Normal,
        ))
    }

    /// Solve Ax = b for complex values.
    ///
    /// The symbolic analysis is computed once per structure (or inherited
    /// from the real matrix) and the numeric factorization is reused across
    /// consecutive solves with unchanged values.
    pub fn solve(&mut self, rhs: &[Complex64]) -> Result<Vec<Complex64>, SolverError> {
        let mut solution = Vec::with_capacity(rhs.len());
        self.solve_into(rhs, &mut solution)?;
        Ok(solution)
    }

    /// Solve into a caller-owned complex output buffer, reusing its allocation
    /// across frequency points or multiple noise excitations.
    pub fn solve_into(
        &mut self,
        rhs: &[Complex64],
        solution: &mut Vec<Complex64>,
    ) -> Result<(), SolverError> {
        self.solve_operation_into(rhs, solution, ComplexSolveOp::Normal, None)
    }

    /// Solve `A*x=b` while applying caller-supplied physical denominator
    /// floors to selected rows of the backward-error check.
    ///
    /// A nonzero floor is appropriate only when the caller knows the physical
    /// coordinate scale of a homogeneous equation. The floor is transformed
    /// by the matrix row equilibration and affects solve acceptance only; it
    /// does not modify the matrix, RHS, factorization, or returned solution.
    /// [`Self::certify_solution`] intentionally remains strict and floor-free.
    pub fn solve_with_row_denominator_floors(
        &mut self,
        rhs: &[Complex64],
        denominator_floor: &[Value],
    ) -> Result<Vec<Complex64>, SolverError> {
        let mut solution = Vec::with_capacity(rhs.len());
        self.solve_operation_into(
            rhs,
            &mut solution,
            ComplexSolveOp::Normal,
            Some(denominator_floor),
        )?;
        Ok(solution)
    }

    /// Solve multiple complex systems with one cached factorization and one
    /// batched triangular solve. Inputs and outputs are column-major with `n`
    /// consecutive values per right-hand side.
    pub fn solve_many_into(
        &mut self,
        rhs: &[Complex64],
        rhs_count: usize,
        solution: &mut Vec<Complex64>,
    ) -> Result<(), SolverError> {
        self.solve_many_operation_into(rhs, rhs_count, solution, ComplexSolveOp::Normal)
    }

    /// Solve multiple `A^T X = B` systems in one batched triangular pass.
    pub fn solve_many_transpose_into(
        &mut self,
        rhs: &[Complex64],
        rhs_count: usize,
        solution: &mut Vec<Complex64>,
    ) -> Result<(), SolverError> {
        self.solve_many_operation_into(rhs, rhs_count, solution, ComplexSolveOp::Transpose)
    }

    fn solve_many_operation_into(
        &mut self,
        rhs: &[Complex64],
        rhs_count: usize,
        solution: &mut Vec<Complex64>,
        operation: ComplexSolveOp,
    ) -> Result<(), SolverError> {
        self.check_stamping_error()?;
        let n = self.nrows;
        let required = n.checked_mul(rhs_count).ok_or_else(|| {
            SolverError::InvalidCircuit("Complex batched RHS size overflow".to_string())
        })?;
        if self.ncols != n || rhs.len() != required {
            return Err(SolverError::InvalidCircuit(format!(
                "Complex batched solve requires {}x{} values, got matrix {}x{} and RHS {}",
                n,
                rhs_count,
                self.nrows,
                self.ncols,
                rhs.len()
            )));
        }
        if rhs_count == 0 {
            solution.clear();
            return Ok(());
        }
        if self.lu.is_none() {
            self.create_workspace()?;
        }

        let accepted = 'batch: {
            let Self {
                csc,
                values,
                lu,
                factorization_valid,
                ..
            } = self;
            let Some(ws) = lu.as_mut() else {
                return Err(SolverError::SingularMatrix);
            };
            if !*factorization_valid {
                ws.weak_reference = equilibrate_complex_matrix(
                    (csc, &self.residual_layout, values),
                    (self.solver_options.circuit_lu_robustness == CircuitLuRobustness::Enhanced)
                        .then_some((&self.real_lo, &self.imag_lo)),
                    &mut ws.scaled_values,
                    &mut ws.row_scale,
                    &mut ws.col_scale,
                    &mut ws.reactive_columns,
                    &mut ws.has_metered_paths,
                )?;
                ws.has_metered_paths &= self.solver_options.absolute_pivot_tolerance == 0.;
                if let Err(error) = ws.factors.factor(csc, &ws.scaled_values) {
                    // Scalar retries can recover a weak pivot lost before the batch solve.
                    if matches!(error, SolverError::SingularMatrix)
                        && ws.weak_reference.is_some()
                        && self.solver_options.circuit_lu_robustness
                            == CircuitLuRobustness::Enhanced
                    {
                        break 'batch false;
                    }
                    return Err(error);
                }
                *factorization_valid = true;
            }
            let rhs_scale = match operation {
                ComplexSolveOp::Normal => &ws.row_scale,
                ComplexSolveOp::Transpose => &ws.col_scale,
            };
            ws.rhs
                .resize_with(n, rhs_count, |_, _| Complex64::new(0.0, 0.0));
            for rhs_index in 0..rhs_count {
                for row in 0..n {
                    let value = rhs[rhs_index * n + row] * rhs_scale[row];
                    if !complex_is_finite(value) {
                        return Err(SolverError::Overflow);
                    }
                    ws.rhs[(row, rhs_index)] = value;
                }
            }
            ws.factors.solve_in_place(&mut ws.rhs, operation)?;

            solution.resize(required, Complex64::new(0.0, 0.0));
            let mut all_accepted = true;
            for rhs_index in 0..rhs_count {
                let solution_scale = match operation {
                    ComplexSolveOp::Normal => &ws.col_scale,
                    ComplexSolveOp::Transpose => &ws.row_scale,
                };
                for col in 0..n {
                    let value = ws.rhs[(col, rhs_index)] * solution_scale[col];
                    if !complex_is_finite(value) {
                        return Err(SolverError::SingularMatrix);
                    }
                    solution[rhs_index * n + col] = value;
                }
                let error = complex_componentwise_backward_error(
                    csc,
                    values,
                    &solution[rhs_index * n..(rhs_index + 1) * n],
                    &rhs[rhs_index * n..(rhs_index + 1) * n],
                    None,
                    &mut ws.residual,
                    &mut ws.denominator,
                    &mut ws.compensation,
                    &mut ws.row_nnz,
                    operation,
                )?;
                if error.accepted() {
                    let range = rhs_index * n..(rhs_index + 1) * n;
                    ws.refine_weak_current(
                        (csc, &self.residual_layout, values),
                        &rhs[range.clone()],
                        &mut solution[range],
                        operation,
                        false,
                        (&self.real_lo, &self.imag_lo),
                    );
                } else {
                    all_accepted = false;
                }
            }
            all_accepted
        };
        if accepted {
            return Ok(());
        }

        // Rare ill-conditioned RHS: preserve the batched fast path for the
        // common case, then use the fully refined scalar path only where the
        // shared factor needs correction.
        let mut refined = Vec::with_capacity(required);
        let mut one = Vec::with_capacity(n);
        for rhs_index in 0..rhs_count {
            self.solve_operation_into(
                &rhs[rhs_index * n..(rhs_index + 1) * n],
                &mut one,
                operation,
                None,
            )?;
            refined.extend_from_slice(&one);
        }
        *solution = refined;
        Ok(())
    }

    /// Solve `A^T x = b` without rebuilding or refactorizing the matrix.
    pub fn solve_transpose_into(
        &mut self,
        rhs: &[Complex64],
        solution: &mut Vec<Complex64>,
    ) -> Result<(), SolverError> {
        self.solve_operation_into(rhs, solution, ComplexSolveOp::Transpose, None)
    }

    fn solve_operation_into(
        &mut self,
        rhs: &[Complex64],
        solution: &mut Vec<Complex64>,
        operation: ComplexSolveOp,
        denominator_floor: Option<&[Value]>,
    ) -> Result<(), SolverError> {
        let first = self.solve_certified_into(rhs, solution, operation, denominator_floor);
        // When the original pivots lose the small return altogether, the
        // first solve can fail before weak-current refinement runs.
        if matches!(
            first,
            Err(SolverError::InaccurateSolution(_)
                | SolverError::Overflow
                | SolverError::SingularMatrix)
        ) && rhs.len() == self.nrows
            && self.ncols == self.nrows
            && denominator_floor.is_none()
            && self.check_stamping_error().is_ok()
            && let Some(candidate) = solve_in_differences(
                (&self.csc, &self.residual_layout, &self.values),
                rhs,
                operation,
                (&self.real_lo, &self.imag_lo),
                grounded_rc_reference(
                    &self.csc,
                    &self.residual_layout,
                    &self.values,
                    (self.solver_options.circuit_lu_robustness == CircuitLuRobustness::Enhanced)
                        .then_some((&self.real_lo, &self.imag_lo)),
                )?,
                &[],
            )
        {
            *solution = candidate;
            return Ok(());
        }
        if !matches!(first, Err(SolverError::InaccurateSolution(_))) {
            return first;
        }
        // Pivots replayed from another frequency may not suit this one; only
        // a search for this matrix's own pivots can tell.
        let repivoted = match self.lu.as_mut() {
            Some(workspace) => workspace.factors.repivot_reused()?,
            None => false,
        };
        let circuit_lu = if repivoted {
            self.solve_certified_into(rhs, solution, operation, denominator_floor)
        } else {
            first
        };
        if !matches!(circuit_lu, Err(SolverError::InaccurateSolution(_))) {
            return circuit_lu;
        }
        // Only an answer that certifies replaces the candidate a caller may
        // still refine.
        let candidate = solution.clone();
        // The real equivalent picks a pivot from one real number where the
        // complex factors weigh both parts, so a badly scaled system can
        // certify on one and not the other.
        if !self.uses_faer_factors()
            && self
                .solve_once_through_faer(rhs, solution, operation, denominator_floor)
                .is_ok()
        {
            return Ok(());
        }
        solution.clone_from(&candidate);
        if self
            .refine_in_two_doubles(rhs, solution, operation, denominator_floor.is_some())
            .is_ok_and(|certified| certified)
        {
            return Ok(());
        }
        *solution = candidate;
        // No factors in working precision solve this system. A solve that
        // twice that precision refuses too leaves the candidate.
        let extended = match &mut self.extended {
            Some(extended) => extended,
            none => none.insert(Box::new(ExtendedEquivalent::new(&self.csc)?)),
        };
        let solved = extended.solve(&self.csc, &self.values, rhs, solution, operation);
        log::debug!(
            "Solving a complex system of {} unknowns in extended precision {}",
            self.nrows,
            if solved.is_ok() { "helped" } else { "failed" }
        );
        solved.or(circuit_lu)
    }

    /// Refine the refused candidate `solution` with every unknown held in two
    /// doubles, on the factors at hand. Returns whether its rounding to one
    /// double certifies.
    ///
    /// A row can lie far below the roundings of the equations beside it: the
    /// current of a switch that is off, 4e-28 A, beside a node whose currents
    /// add up from 5e-18 A. With one double per unknown those equations keep
    /// a residual of their own rounding, however good the solution is, and
    /// every correction carries a trace of it into the small row, which stalls
    /// short of its certificate with the answer right to the last bit. The
    /// second double lets every residual keep falling, and the corrections'
    /// errors fall with them.
    ///
    /// The rounded solution is held to the certificate every other solve
    /// meets, so factors that do not converge on this matrix are refused, and
    /// so is a system that is singular to working precision.
    fn refine_in_two_doubles(
        &mut self,
        rhs: &[Complex64],
        solution: &mut Vec<Complex64>,
        operation: ComplexSolveOp,
        floored: bool,
    ) -> Result<bool, SolverError> {
        let Self {
            csc,
            residual_layout,
            values,
            lu,
            ..
        } = self;
        let Some(ws) = lu.as_mut() else {
            return Err(SolverError::SingularMatrix);
        };
        let mut refined = solution.clone();
        let mut rest = vec![Complex64::new(0.0, 0.0); refined.len()];
        let mut previous = Value::INFINITY;
        loop {
            ws.residual_of_two_doubles(csc, &refined, &rest, operation);
            ws.solve_for_residual(operation)?;
            let mut largest: Value = 0.0;
            for ((value, rest), &correction) in refined
                .iter_mut()
                .zip(&mut rest)
                .zip(ws.rhs.col_as_slice(0))
            {
                dd_add(&mut value.re, &mut rest.re, correction.re, 0.0);
                dd_add(&mut value.im, &mut rest.im, correction.im, 0.0);
                if !complex_is_finite(*value) || !complex_is_finite(*rest) {
                    return Err(SolverError::Overflow);
                }
                largest = largest.max(complex_abs1(correction));
            }
            solution.clone_from(&refined);
            let error = ws.backward_error(csc, solution, floored, operation)?;
            if error.accepted()
                || certify_with_exact_zeros(
                    ws,
                    (csc, residual_layout, values),
                    rhs,
                    solution,
                    error,
                    floored,
                    operation,
                )?
                .accepted()
            {
                if ws.is_singular_to_rounding(solution, operation)? {
                    return Ok(false);
                }
                ws.unscale(solution, operation)?;
                return Ok(true);
            }
            if largest == 0.0 || largest > 0.5 * previous {
                return Ok(false);
            }
            previous = largest;
        }
    }

    /// One certified solve on faer's complex factors.
    ///
    /// The Circuit LU factors stay for the next point: one hard frequency
    /// must not leave the rest of a sweep on faer's larger workspace, nor make
    /// a later point's digits depend on which worker met the hard one.
    fn solve_once_through_faer(
        &mut self,
        rhs: &[Complex64],
        solution: &mut Vec<Complex64>,
        operation: ComplexSolveOp,
        denominator_floor: Option<&[Value]>,
    ) -> Result<(), SolverError> {
        let symbolic = match &self.real_symbolic {
            Some(symbolic) => Arc::clone(symbolic),
            None => Arc::new(
                sparse_lu::factorize_symbolic_lu(self.csc.as_ref().as_ref(), Default::default())
                    .map_err(map_faer_error)?,
            ),
        };
        self.real_symbolic = Some(Arc::clone(&symbolic));
        let faer = ComplexFactors::Faer(Box::new(FaerComplexFactors::new(symbolic)?));
        let Some(workspace) = self.lu.as_mut() else {
            return Err(SolverError::SingularMatrix);
        };
        let circuit_lu = std::mem::replace(&mut workspace.factors, faer);
        self.factorization_valid = false;
        let result = self.solve_certified_into(rhs, solution, operation, denominator_floor);
        if let Some(workspace) = self.lu.as_mut() {
            workspace.factors = circuit_lu;
        }
        // The restored factors are still those of this matrix.
        self.factorization_valid = true;
        result
    }

    fn solve_certified_into(
        &mut self,
        rhs: &[Complex64],
        solution: &mut Vec<Complex64>,
        operation: ComplexSolveOp,
        denominator_floor: Option<&[Value]>,
    ) -> Result<(), SolverError> {
        let n = self.nrows;
        self.check_stamping_error()?;

        if n != rhs.len() || self.ncols != rhs.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Complex solve requires a square matrix matching RHS size, got {}x{} with RHS {}",
                n,
                self.ncols,
                rhs.len()
            )));
        }
        if denominator_floor.is_some() && operation != ComplexSolveOp::Normal {
            return Err(SolverError::InvalidCircuit(
                "Complex row denominator floors are supported only for A*x=b solves".to_string(),
            ));
        }

        if self.lu.is_none() {
            self.create_workspace()?;
        }

        let Self {
            csc,
            residual_layout,
            values,
            lu,
            factorization_valid,
            ..
        } = self;
        let Some(ws) = lu.as_mut() else {
            return Err(SolverError::SingularMatrix);
        };

        if !*factorization_valid {
            ws.weak_reference = equilibrate_complex_matrix(
                (csc, residual_layout, values),
                (self.solver_options.circuit_lu_robustness == CircuitLuRobustness::Enhanced)
                    .then_some((&self.real_lo, &self.imag_lo)),
                &mut ws.scaled_values,
                &mut ws.row_scale,
                &mut ws.col_scale,
                &mut ws.reactive_columns,
                &mut ws.has_metered_paths,
            )?;
            ws.has_metered_paths &= self.solver_options.absolute_pivot_tolerance == 0.;
            ws.factors.factor(csc, &ws.scaled_values)?;
            *factorization_valid = true;
        }

        let rhs_scale = match operation {
            ComplexSolveOp::Normal => &ws.row_scale,
            ComplexSolveOp::Transpose => &ws.col_scale,
        };
        scale_complex_rhs(rhs, rhs_scale, &mut ws.scaled_rhs)?;
        if let Some(floor) = denominator_floor {
            scale_complex_denominator_floor(
                floor,
                &ws.row_scale,
                &mut ws.scaled_denominator_floor,
            )?;
        }
        let floored = denominator_floor.is_some();

        ws.rhs.resize_with(n, 1, |_, _| Complex64::new(0.0, 0.0));
        ws.rhs.col_as_slice_mut(0).copy_from_slice(&ws.scaled_rhs);
        ws.factors.solve_in_place(&mut ws.rhs, operation)?;

        solution.clear();
        solution.extend_from_slice(ws.rhs.col_as_slice(0));
        if solution
            .iter()
            .copied()
            .any(|value| !complex_is_finite(value))
        {
            return Err(SolverError::SingularMatrix);
        }

        let finish = |ws: &mut ComplexLuWorkspace, solution: &mut [Complex64]| {
            ws.unscale(solution, operation)?;
            ws.refine_weak_current(
                (csc, residual_layout, values),
                rhs,
                solution,
                operation,
                true,
                (&self.real_lo, &self.imag_lo),
            );
            Ok(())
        };
        let mut backward_error = ws.backward_error(csc, solution, floored, operation)?;

        const MAX_COMPLEX_REFINEMENTS: usize = 5;
        const MIN_IMPROVEMENT_FACTOR: Value = 0.5;
        for _ in 0..MAX_COMPLEX_REFINEMENTS {
            if backward_error.accepted() {
                return finish(ws, solution);
            }

            ws.solve_for_residual(operation)?;
            for (value, &correction) in solution.iter_mut().zip(ws.rhs.col_as_slice(0)) {
                let refined = *value + correction;
                if !complex_is_finite(correction) || !complex_is_finite(refined) {
                    return Err(SolverError::Overflow);
                }
                *value = refined;
            }
            let refined_error = ws.backward_error(csc, solution, floored, operation)?;
            if refined_error.accepted() {
                return finish(ws, solution);
            }
            if refined_error.acceptance_ratio
                >= backward_error.acceptance_ratio * MIN_IMPROVEMENT_FACTOR
            {
                backward_error = refined_error;
                break;
            }
            backward_error = refined_error;
        }

        let backward_error = certify_with_exact_zeros(
            ws,
            (csc, residual_layout, values),
            rhs,
            solution,
            backward_error,
            floored,
            operation,
        )?;
        if backward_error.accepted() {
            return finish(ws, solution);
        }

        Err(SolverError::InaccurateSolution(
            backward_error.componentwise,
        ))
    }
}

//=============================================================================
// Legacy TripletMatrix (for initial structure building)
//=============================================================================

/// Sparse matrix in triplet (COO) format for accumulating stamps
#[derive(Debug, Clone)]
pub struct TripletMatrix {
    nrows: usize,
    ncols: usize,
    row_indices: Vec<usize>,
    col_indices: Vec<usize>,
    values: Vec<Value>,
}

impl TripletMatrix {
    /// Create a new triplet matrix
    pub fn new(size: usize) -> Self {
        Self {
            nrows: size,
            ncols: size,
            row_indices: Vec::with_capacity(size * 6),
            col_indices: Vec::with_capacity(size * 6),
            values: Vec::with_capacity(size * 6),
        }
    }

    /// Add a triplet (row, col, value)
    #[inline]
    pub fn push(&mut self, row: usize, col: usize, value: Value) {
        self.row_indices.push(row);
        self.col_indices.push(col);
        self.values.push(value);
    }

    /// Add a checked triplet, returning immediately when its coordinates are
    /// outside the matrix. [`Self::push`] retains deferred validation for the
    /// simulator's topology-building hot path.
    #[inline]
    pub fn try_push(&mut self, row: usize, col: usize, value: Value) -> Result<(), SolverError> {
        if row >= self.nrows || col >= self.ncols {
            return Err(SolverError::InvalidCircuit(format!(
                "Triplet index ({row}, {col}) is outside {}x{} matrix",
                self.nrows, self.ncols
            )));
        }
        if !value.is_finite() {
            return Err(SolverError::Overflow);
        }
        self.push(row, col, value);
        Ok(())
    }

    /// Matrix dimensions.
    #[inline]
    pub const fn shape(&self) -> (usize, usize) {
        (self.nrows, self.ncols)
    }

    /// Matrix row count.
    #[inline]
    pub const fn nrows(&self) -> usize {
        self.nrows
    }

    /// Matrix column count.
    #[inline]
    pub const fn ncols(&self) -> usize {
        self.ncols
    }

    /// Iterate over stored coordinates and values in insertion order.
    pub fn entries(&self) -> impl ExactSizeIterator<Item = (usize, usize, Value)> + '_ {
        debug_assert_eq!(self.row_indices.len(), self.col_indices.len());
        debug_assert_eq!(self.row_indices.len(), self.values.len());
        self.row_indices
            .iter()
            .copied()
            .zip(self.col_indices.iter().copied())
            .zip(self.values.iter().copied())
            .map(|((row, col), value)| (row, col, value))
    }

    /// Clear all entries for reuse
    pub fn clear(&mut self) {
        self.row_indices.clear();
        self.col_indices.clear();
        self.values.clear();
    }

    /// Number of entries
    pub fn nnz(&self) -> usize {
        self.values.len()
    }
}

//=============================================================================
// Sparse LU Solver (high-level API)
//=============================================================================

/// High-performance sparse LU solver using faer.
///
/// The frozen pattern, symbolic analysis, numeric storage, scaling vectors,
/// and solve scratch are retained across calls. A different input pattern is
/// detected by exact CSC comparison and replaces the cache; stale symbolic
/// data can therefore never be applied to a same-sized but different matrix.
pub struct SparseLuSolver {
    cached_matrix: Option<StaticMatrix>,
}

impl SparseLuSolver {
    /// Create a sparse LU facade with no cached symbolic pattern.
    pub fn new() -> Self {
        Self {
            cached_matrix: None,
        }
    }

    /// Solve Ax = b using sparse LU decomposition
    pub fn solve(
        &mut self,
        matrix: &SparseColMat<usize, Value>,
        rhs: &[Value],
    ) -> Result<Vec<Value>, SolverError> {
        let n = matrix.nrows();
        let ncols = matrix.ncols();

        if n == 0 {
            return if ncols == 0 && rhs.is_empty() {
                Ok(Vec::new())
            } else {
                Err(SolverError::InvalidCircuit(format!(
                    "Sparse LU requires a square matrix, got {n}x{ncols}"
                )))
            };
        }

        if n != ncols || n != rhs.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "Sparse LU requires a square matrix matching RHS size, got {}x{} with RHS {}",
                n,
                ncols,
                rhs.len()
            )));
        }
        if rhs
            .iter()
            .chain(matrix.val())
            .any(|value| !value.is_finite())
        {
            return Err(SolverError::Overflow);
        }

        let symbolic = matrix.symbolic();
        let pattern_matches = self.cached_matrix.as_ref().is_some_and(|cached| {
            cached.nrows == n
                && cached.ncols == ncols
                && cached.csc.col_ptr() == symbolic.col_ptr()
                && cached.csc.row_idx() == symbolic.row_idx()
        });
        if !pattern_matches {
            let mut triplets = Vec::new();
            triplets
                .try_reserve_exact(matrix.compute_nnz())
                .map_err(|_| SolverError::OutOfMemory)?;
            for col in 0..ncols {
                for index in symbolic.col_ptr()[col]..symbolic.col_ptr()[col + 1] {
                    triplets.push((symbolic.row_idx()[index], col, matrix.val()[index]));
                }
            }
            self.cached_matrix = Some(StaticMatrix::from_triplets_with_options(
                n,
                ncols,
                &triplets,
                SolverOptions {
                    real_backend: RealSolverBackend::Faer,
                    ..SolverOptions::default()
                },
            )?);
        } else if let Some(cached) = self.cached_matrix.as_mut() {
            cached.values.copy_from_slice(matrix.val());
        }

        self.cached_matrix
            .as_mut()
            .ok_or_else(|| {
                SolverError::InvalidCircuit("sparse LU cache was not built".to_string())
            })?
            .solve(rhs)
    }
}

impl Default for SparseLuSolver {
    fn default() -> Self {
        Self::new()
    }
}

/// The factors of a dense elimination with partial pivoting.
struct DenseFactors {
    /// U on and above the diagonal, the row multipliers below it.
    rows: Vec<Vec<Value>>,
    /// The row each step exchanged with its own.
    exchanges: Vec<usize>,
}

impl DenseFactors {
    /// Eliminate below the diagonal of `rows`, and in `b` with them.
    fn eliminate(mut rows: Vec<Vec<Value>>, b: &mut [Value]) -> Result<Self, SolverError> {
        let n = b.len();
        if rows.len() != n || rows.iter().any(|row| row.len() != n) {
            return Err(SolverError::InvalidCircuit(format!(
                "Dense solve requires an {n}x{n} coefficient matrix"
            )));
        }
        if b.iter().any(|value| !value.is_finite())
            || rows.iter().flatten().any(|value| !value.is_finite())
        {
            return Err(SolverError::Overflow);
        }

        let mut exchanges = Vec::with_capacity(n);
        for k in 0..n {
            let mut max_row = k;
            let mut max_val = rows[k][k].abs();
            for (i, row) in rows.iter().enumerate().take(n).skip(k + 1) {
                if row[k].abs() > max_val {
                    max_val = row[k].abs();
                    max_row = i;
                }
            }
            if max_val == 0.0 || !max_val.is_finite() {
                return Err(SolverError::SingularMatrix);
            }
            if max_row != k {
                rows.swap(k, max_row);
                b.swap(k, max_row);
            }
            exchanges.push(max_row);

            for i in (k + 1)..n {
                // `i > k`, so the split leaves the pivot row in `above` and
                // the row being eliminated at the head of `below`.
                let (above, below) = rows.split_at_mut(i);
                let pivot_row = &above[k];
                let target_row = &mut below[0];
                let factor = target_row[k] / pivot_row[k];
                if !factor.is_finite() {
                    return Err(SolverError::Overflow);
                }
                for (target, &pivot) in target_row[k..n].iter_mut().zip(&pivot_row[k..n]) {
                    *target -= factor * pivot;
                    if !target.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                }
                target_row[k] = factor;
                b[i] -= factor * b[k];
                if !b[i].is_finite() {
                    return Err(SolverError::Overflow);
                }
            }
        }
        Ok(Self { rows, exchanges })
    }

    /// Solve for the right-hand side `b` that went through the elimination.
    fn back_substitute(&self, b: &[Value]) -> Result<Vec<Value>, SolverError> {
        let n = self.rows.len();
        let mut x = vec![0.0; n];
        for i in (0..n).rev() {
            let row = &self.rows[i];
            let mut sum = b[i];
            for (coefficient, solved) in row[i + 1..].iter().zip(&x[i + 1..]) {
                sum -= coefficient * solved;
            }
            x[i] = sum / row[i];
        }
        finite_solution_or_singular(x)
    }

    /// Solve for another right-hand side.
    fn solve(&self, mut b: Vec<Value>) -> Result<Vec<Value>, SolverError> {
        for (k, &exchange) in self.exchanges.iter().enumerate() {
            b.swap(k, exchange);
        }
        for i in 1..b.len() {
            let (solved, rest) = b.split_at_mut(i);
            for (factor, value) in self.rows[i].iter().zip(solved.iter()) {
                rest[0] -= factor * value;
            }
        }
        self.back_substitute(&b)
    }

    /// Whether a pivot of the elimination of `values` on the pattern `csc`
    /// lost its digits to cancellation, by the measure of
    /// [`crate::KluSolver::pivots_lost_digits`].
    fn lost_digits(&self, csc: &SymbolicSparseColMat<usize>, values: &[Value]) -> bool {
        csc.col_ptr().windows(2).enumerate().any(|(column, span)| {
            let largest = values[span[0]..span[1]]
                .iter()
                .fold(0.0, |largest: Value, value| largest.max(value.abs()));
            self.rows[column][column].abs() < crate::klu::CANCELLED_PIVOT_RATIO * largest
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A converter of a switch, a diode's conductance, an inductor and a
    /// capacitor, whose first pivots are those of its operating point, where
    /// the inductor is a short.
    fn converter() -> StaticMatrix {
        let mut entries = Vec::new();
        for (row, col) in [
            (0, 0),
            (0, 1),
            (1, 0),
            (1, 1),
            (0, 3),
            (3, 0),
            (1, 4),
            (4, 1),
        ] {
            entries.push((row, col, 0.0));
        }
        for (row, col) in [(2, 2), (2, 4), (4, 2), (4, 4)] {
            entries.push((row, col, 0.0));
        }
        StaticMatrix::from_triplets(5, 5, &entries).unwrap()
    }

    /// Solve [`converter`] with a time step's companion conductance `rate` and
    /// the switch on or off.
    fn solve_converter(matrix: &mut StaticMatrix, rate: Value, on: bool, drive: Value) -> Vec<u64> {
        let (switch, diode) = if on { (20.0, 1e-9) } else { (1e-6, 35.0) };
        matrix.clear_values();
        for (row, col, value) in [
            (0, 0, switch),
            (0, 1, -switch),
            (1, 0, -switch),
            (1, 1, switch + diode),
            (0, 3, 1.0),
            (3, 0, 1.0),
            (1, 4, 1.0),
            (4, 1, 1.0),
            (2, 2, 0.1 + 47e-6 * rate),
            (2, 4, -1.0),
            (4, 2, -1.0),
            (4, 4, -22e-6 * rate),
        ] {
            matrix.add(row, col, value);
        }
        let rhs = [
            0.0,
            0.7 * diode,
            47e-6 * rate * drive,
            12.0,
            -22e-6 * rate * 0.3 * drive,
        ];
        let solution = matrix.solve(&rhs).unwrap();
        solution.iter().map(|value| value.to_bits()).collect()
    }

    /// Pivots that keep needing repair are searched for again, after which
    /// the solves need none, and a run resumed on the way goes the same way.
    #[test]
    fn pivots_that_keep_needing_repair_are_searched_for_again() {
        let mut matrix = converter();
        solve_converter(&mut matrix, 0.0, false, 5.0);
        let searches = matrix.pivot_searches;
        let mut resumed = None;
        let mut steps = 0;
        for step in 0..2000 {
            let solve = |matrix: &mut StaticMatrix| {
                let drive = 5.0 + (step as Value * 0.37).sin();
                solve_converter(matrix, 4e7 * (1.0 + 0.1 * drive), step % 20 < 8, drive)
            };
            let bits = solve(&mut matrix);
            if let Some(resumed) = &mut resumed {
                assert_eq!(solve(resumed), bits, "{step}");
            }
            let repairs = matrix.solver_mark().repairs;
            if repairs.steps == 2 && resumed.is_none() {
                let mut copy = converter();
                copy.restore_solver_checkpoint(&matrix.capture_solver_checkpoint().unwrap())
                    .unwrap();
                resumed = Some(copy);
            }
            steps = repairs.steps;
        }
        assert!(resumed.is_some());
        assert_eq!(matrix.pivot_searches, searches + 1);
        assert_eq!(steps, 0);
    }

    /// A ring of four nodes, whose factors fill in, and a node that a source
    /// holds and whose current is the sixth unknown.
    const RING: [(usize, usize, Value); 16] = [
        (1, 1, 6.0),
        (2, 2, 7.0),
        (3, 3, 5.0),
        (5, 5, 6.0),
        (1, 2, -1.5),
        (2, 1, -1.0),
        (2, 3, -2.0),
        (3, 2, -1.0),
        (3, 5, -1.0),
        (5, 3, -0.5),
        (5, 1, -1.0),
        (1, 5, -2.0),
        (0, 0, 5.0),
        (1, 0, -2.0),
        (0, 4, 1.0),
        (4, 0, 1.0),
    ];

    /// A system that goes by steps finds the answers, factors and verdicts it
    /// would find by columns, also where the steps have to give up.
    #[test]
    fn steps_and_columns_find_the_same_bits() {
        let ring = |own: Value, right: Value, left: Value| -> Vec<(usize, usize, Value)> {
            let nodes = [1, 2, 3, 5];
            let next = |at: usize| nodes[(at + 1) % 4];
            (0..4)
                .flat_map(|at| {
                    let (node, next) = (nodes[at], next(at));
                    [(node, node, own), (node, next, right), (next, node, left)]
                })
                .collect()
        };
        // Factors that overflow, a pivot that is zero, one that is too small
        // and one that has lost its digits, and a value that is no number.
        let upsets = [
            ring(1.7e308, 1.7e308, -1.7e308),
            vec![(4, 0, 0.0)],
            vec![(4, 0, 1e-10)],
            ring(2.0 + 1e-14, -1.0, -1.0),
            vec![(3, 3, Value::NAN)],
        ];
        // The rows of a matrix this small are scaled, and go by columns.
        for (scale, goes_by_steps) in [(1.0, true), (1e-310, false)] {
            for (upset, miss) in upsets.iter().flat_map(|upset| {
                [CertificateMiss::Refuse, CertificateMiss::ReturnToNewton].map(|miss| (upset, miss))
            }) {
                let entries = RING.map(|(row, col, value)| (row, col, value * scale));
                let mut steps = StaticMatrix::from_triplets(6, 6, &entries).unwrap();
                let mut columns = StaticMatrix::from_triplets(6, 6, &entries).unwrap();
                columns.steps_allowed = false;
                let (mut found, mut expected) = (Vec::new(), Vec::new());
                for step in 0..32 {
                    let changes = if step == 15 { upset.as_slice() } else { &[] };
                    steps.clear_values();
                    columns.clear_values();
                    for (index, &(row, col, value)) in RING.iter().enumerate() {
                        let change = changes.iter().find(|&&(r, c, _)| (r, c) == (row, col));
                        let drift = 1.0 + 0.2 * (0.7 * step as Value + index as Value).sin();
                        let value = change.map_or(value * drift, |change| change.2) * scale;
                        steps.add(row, col, value);
                        columns.add(row, col, value);
                    }
                    for drive in [1.0, -0.3] {
                        let rhs = [0.0, -0.0, drive, 0.2, 5.0, -drive].map(|value| value * scale);
                        let request = FactorizationRequest::Automatic;
                        let taken = steps.solve_in_steps(&rhs, &mut found, request, miss);
                        let by_steps = if taken {
                            Ok(())
                        } else {
                            steps.solve_real_into(&rhs, &mut found, request, miss)
                        };
                        let by_columns =
                            columns.solve_real_into(&rhs, &mut expected, request, miss);
                        let state = |matrix: &StaticMatrix, outcome, solution: &[Value]| {
                            let bits: Vec<_> =
                                solution.iter().map(|value| value.to_bits()).collect();
                            let (mark, factors) =
                                (matrix.solver_mark(), matrix.capture_solver_checkpoint());
                            format!("{outcome:?} {bits:?} {mark:?} {factors:?}")
                        };
                        match step {
                            5..15 => assert_eq!(taken, goes_by_steps, "{step}"),
                            15 if drive == 1.0 && miss == CertificateMiss::Refuse => {
                                assert!(!taken, "{upset:?}");
                            }
                            _ => {}
                        }
                        assert_eq!(
                            state(&steps, by_steps, &found),
                            state(&columns, by_columns, &expected),
                            "{upset:?} {miss:?} at {step}"
                        );
                    }
                }
            }
        }
    }

    /// Solves that are given up leave no trace, whether the factors they found
    /// were a pivot search's own or replayed its pivots.
    #[test]
    fn a_solver_returned_to_its_mark_goes_on_as_without_the_detour() {
        let entries = [(0, 0, 4.0), (1, 0, 1.0), (0, 1, 1.0), (1, 1, 3.0)];
        let rhs = [0.7, -0.3];
        for replayed in [false, true] {
            for next in [4.0, 3.7, 0.9] {
                let run = |detour: bool| {
                    let mut matrix = StaticMatrix::from_triplets(2, 2, &entries).unwrap();
                    matrix.solve(&rhs).unwrap();
                    let pivots = matrix.capture_solver_checkpoint().unwrap();
                    if replayed {
                        for first in [2.9, 4.0] {
                            matrix.values_mut()[0] = first;
                            matrix.solve(&rhs).unwrap();
                        }
                    }
                    let mark = matrix.solver_mark();
                    if detour {
                        // The stored pivot vanishes, and others are searched for.
                        matrix.values_mut()[0] = 0.0;
                        matrix.solve(&rhs).unwrap();
                        assert!(!matrix.solver_mark().same_pivots(mark));
                        matrix.return_solver_to(mark, &pivots).unwrap();
                    }
                    matrix.values_mut()[0] = next;
                    let solution = matrix.solve(&rhs).unwrap();
                    let bits: Vec<u64> = solution.iter().map(|value| value.to_bits()).collect();
                    (bits, matrix.capture_solver_checkpoint().unwrap())
                };
                assert_eq!(run(true), run(false), "{replayed} {next}");
            }
        }
    }

    /// What given-up solves found about the system is given up with them: that
    /// one was singular, that an answer had not settled, and that solves are
    /// extended from then on.
    #[test]
    fn a_solver_returned_to_its_mark_forgets_what_the_detour_found() {
        let entries = [(0, 0, 4.0), (1, 0, 1.0), (0, 1, 1.0), (1, 1, 3.0)];
        let mut matrix = StaticMatrix::from_triplets(2, 2, &entries).unwrap();
        let mut solution = Vec::new();
        matrix
            .solve_newton_into(&[0.7, -0.3], &mut solution)
            .unwrap();
        let pivots = matrix.capture_solver_checkpoint().unwrap();
        let mark = matrix.solver_mark();
        // The first link hides its loads. The last digit of the second takes
        // a third of them, and the first of its two solves has the remainders
        // kept that show it.
        let link = 2.0_f64.powi(43);
        let digit = link * Value::EPSILON;
        for (link, load) in [(1e17, 0.1), (link, 0.4 * digit), (link, 0.4 * digit)] {
            matrix.clear_values();
            for node in 0..2 {
                matrix.add(node, node, link);
                matrix.add(node, 1 - node, -link);
            }
            for _ in 0..6 {
                matrix.add(0, 0, load);
            }
            matrix.add(1, 1, 1.5 * load);
            let _ = matrix.solve_newton_into(&[1.0, 0.0], &mut solution);
        }
        assert!(matrix.found_singular_system());
        assert!(matrix.unsettled_correction().is_some());
        matrix.extend_unsettled_solves();
        assert_ne!(matrix.solver_mark(), mark);
        matrix.close_newton_solve();
        matrix.return_solver_to(mark, &pivots).unwrap();
        assert_eq!(matrix.solver_mark(), mark);
        assert!(!matrix.found_singular_system());
        assert!(!matrix.extends_unsettled_solves());
        assert!(matrix.unsettled_correction().is_none());
    }

    /// Circuit LU leaves a system it cannot factor to faer, whose factors of a
    /// singular one answer nothing. They are no part of the solver's state: to
    /// restore them is to solve that system again.
    #[test]
    fn a_solver_that_met_a_singular_system_restores() {
        let entries = [(0, 0, 4.0), (1, 0, 1.0), (0, 1, 1.0), (1, 1, 3.0)];
        let mut matrix = StaticMatrix::from_triplets(2, 2, &entries).unwrap();
        let mut solution = Vec::new();
        let regular = matrix.values_mut().to_vec();
        matrix.values_mut().fill(1.0);
        assert!(matches!(
            matrix.solve_newton_into(&[1.0, 0.0], &mut solution),
            Err(SolverError::SingularMatrix)
        ));
        let singular = matrix.capture_solver_checkpoint().unwrap();
        matrix.restore_solver_checkpoint(&singular).unwrap();
        matrix.values_mut().copy_from_slice(&regular);
        matrix
            .solve_newton_into(&[5.0, 4.0], &mut solution)
            .unwrap();
        let regular = matrix.capture_solver_checkpoint().unwrap();
        matrix.restore_solver_checkpoint(&regular).unwrap();
    }

    #[test]
    fn solver_checkpoint_preserves_reuse_refactor_and_transpose_results() {
        let native = SolverOptions::default();
        for options in [
            native,
            SolverOptions {
                real_backend: RealSolverBackend::Klu,
                ..native
            },
            SolverOptions {
                real_backend: RealSolverBackend::Faer,
                ..native
            },
            amesos_klu_options(),
        ] {
            for row_scale in [1.0, 1e-250] {
                let entries = [
                    (0, 0, 3.0 * row_scale),
                    (1, 0, 5.0),
                    (0, 1, row_scale),
                    (1, 1, 2.0),
                    (1, 2, 7.0),
                    (2, 2, 11.0),
                ];
                let rhs = [13.0 * row_scale, 17.0, 19.0];
                let mut source =
                    StaticMatrix::from_triplets_with_options(3, 3, &entries, options).unwrap();
                source.solve(&rhs).unwrap();
                // Capture after values-only refactor, when reconstructing a fresh
                // numeric pivot sequence can give a different continuation.
                source.values_mut()[0] *= 0.91;
                source.solve(&rhs).unwrap();
                let checkpoint = source.capture_solver_checkpoint().unwrap();
                let mut restored =
                    StaticMatrix::from_triplets_with_options(3, 3, &entries, options).unwrap();
                let target_values = restored.values.clone();
                let token = restored.pattern_id;
                restored.restore_solver_checkpoint(&checkpoint).unwrap();
                assert_eq!(restored.values, target_values);
                assert_eq!(restored.pattern_id, token);
                assert_eq!(restored.capture_solver_checkpoint().unwrap(), checkpoint);
                restored.values.copy_from_slice(&source.values);
                for scale in [1.0, 1.01, 0.99] {
                    source.values[0] *= scale;
                    restored.values.copy_from_slice(&source.values);
                    for transpose in [false, true] {
                        let expected = if transpose {
                            source.solve_transpose(&rhs)
                        } else {
                            source.solve(&rhs)
                        }
                        .unwrap();
                        let actual = if transpose {
                            restored.solve_transpose(&rhs)
                        } else {
                            restored.solve(&rhs)
                        }
                        .unwrap();
                        assert_eq!(
                            actual
                                .iter()
                                .map(|value| value.to_bits())
                                .collect::<Vec<_>>(),
                            expected
                                .iter()
                                .map(|value| value.to_bits())
                                .collect::<Vec<_>>(),
                            "{options:?}, row scale {row_scale}, change {scale}, transpose {transpose}"
                        );
                    }
                    assert_eq!(
                        restored.capture_solver_checkpoint().unwrap(),
                        source.capture_solver_checkpoint().unwrap()
                    );
                }
            }
        }
    }

    #[test]
    fn solver_checkpoint_rejects_malformed_state_without_changing_live_factors() {
        let mut matrix = StaticMatrix::from_triplets_with_options(
            2,
            2,
            &[(0, 0, 3.0), (1, 0, 1.0), (0, 1, 2.0), (1, 1, 4.0)],
            SolverOptions::default(),
        )
        .unwrap();
        let expected = matrix.solve(&[5.0, 6.0]).unwrap();
        let checkpoint = matrix.capture_solver_checkpoint().unwrap();
        for fault in 0..8 {
            let mut invalid = checkpoint.clone();
            match fault {
                0 => invalid.version += 1,
                1 => invalid.col_ptr[1] = usize::MAX,
                2 => invalid.row_idx[0] = invalid.dimension,
                3 => invalid.options.real_backend = RealSolverBackend::Faer,
                4 => {
                    invalid.klu.as_mut().unwrap().row_perm[0] =
                        invalid.klu.as_ref().unwrap().row_perm[1]
                }
                5 => *invalid.klu.as_mut().unwrap().u_values.last_mut().unwrap() = 0.0,
                6 => invalid.klu.as_mut().unwrap().row_scale[0] = Value::NAN,
                _ => invalid.klu_factored_values.pop().map(|_| ()).unwrap(),
            }
            assert!(
                matrix.restore_solver_checkpoint(&invalid).is_err(),
                "fault {fault}"
            );
            assert_eq!(matrix.capture_solver_checkpoint().unwrap(), checkpoint);
            assert_eq!(matrix.solve(&[5.0, 6.0]).unwrap(), expected);
        }
    }
    use num_complex::Complex64;

    /// The triplet entries, the right-hand side, and the expected solution.
    type ScaledTridiagonalSystem = (Vec<(usize, usize, Value)>, Vec<Value>, Vec<Value>);

    fn scaled_tridiagonal_system(
        row_factors: [Value; 5],
        col_factors: [Value; 5],
    ) -> ScaledTridiagonalSystem {
        let normalized = [
            [4.0, -1.0, 0.0, 0.0, 0.0],
            [-1.0, 4.0, -1.0, 0.0, 0.0],
            [0.0, -1.0, 4.0, -1.0, 0.0],
            [0.0, 0.0, -1.0, 4.0, -1.0],
            [0.0, 0.0, 0.0, -1.0, 4.0],
        ];
        let solution = col_factors.map(|factor| 1.0 / factor);
        let mut triplets = Vec::new();
        let mut rhs = vec![0.0; 5];
        for row in 0..5 {
            for col in 0..5 {
                if normalized[row][col] == 0.0 {
                    continue;
                }
                let value = row_factors[row] * normalized[row][col] * col_factors[col];
                triplets.push((row, col, value));
                rhs[row] += value * solution[col];
            }
        }
        (triplets, rhs, solution.to_vec())
    }

    fn assert_relative_solution(actual: &[Value], expected: &[Value]) {
        assert_eq!(actual.len(), expected.len());
        for (index, (&actual, &expected)) in actual.iter().zip(expected).enumerate() {
            let relative_error =
                (actual - expected).abs() / expected.abs().max(Value::MIN_POSITIVE);
            assert!(
                relative_error <= 1.0e-10,
                "solution[{index}] expected {expected:.17e}, got {actual:.17e} (relative error {relative_error:.3e})"
            );
        }
    }

    #[test]
    fn faer_equilibration_scales_both_axes_and_round_trips() {
        let (triplets, rhs, _) = scaled_tridiagonal_system(
            [1.0e-20, 1.0e-10, 1.0, 1.0e10, 1.0e20],
            [1.0e20, 1.0e10, 1.0, 1.0e-10, 1.0e-20],
        );
        let matrix = StaticMatrix::from_triplets(5, 5, &triplets).unwrap();
        let mut scaled_values = Vec::new();
        let mut row_scale = Vec::new();
        let mut col_scale = Vec::new();

        equilibrate_sparse_system(
            &matrix.csc,
            &matrix.values,
            &mut scaled_values,
            &mut row_scale,
            &mut col_scale,
        )
        .unwrap();

        let col_ptr = matrix.csc.col_ptr();
        let row_idx = matrix.csc.row_idx();
        for col in 0..matrix.ncols {
            for idx in col_ptr[col]..col_ptr[col + 1] {
                let expected = matrix.values[idx] * row_scale[row_idx[idx]] * col_scale[col];
                assert_eq!(scaled_values[idx].to_bits(), expected.to_bits());
            }
        }
        assert!(
            scaled_values
                .iter()
                .all(|value| value.is_finite() && value.abs() <= 1.0)
        );
        assert!(
            rhs.iter()
                .zip(&row_scale)
                .all(|(&value, &scale)| (value * scale).is_finite())
        );
    }

    #[test]
    fn a_startup_voltage_clamp_walks_its_own_row_without_column_searches() {
        // A 400-node resistive ladder whose last node also carries the branch
        // current of a voltage source, in the final column.
        let nodes = 400;
        let last = nodes - 1;
        let stiff = 1.0e9;
        let mut triplets = Vec::new();
        for node in 0..nodes {
            triplets.push((node, node, 2.0));
            if node < last {
                triplets.push((node, node + 1, -1.0));
                triplets.push((node + 1, node, -1.0));
            }
        }
        triplets.push((last, nodes, 1.0));
        triplets.push((nodes, last, 1.0));
        let mut matrix = StaticMatrix::from_triplets(nodes + 1, nodes + 1, &triplets).unwrap();

        let searches = || COLUMN_SEARCHES.with(std::cell::Cell::get);
        let before = searches();
        assert!(!matrix.row_has_position_from(200, nodes));
        assert!(matrix.row_has_position_from(last, nodes));
        let middle_diagonal = matrix.force_voltage_clamp_row(200, nodes, stiff);
        let last_diagonal = matrix.force_voltage_clamp_row(last, nodes, stiff);
        // Searching every column for a row's positions costs each clamp the
        // matrix order; a startup card that clamps most nodes then costs the
        // node count squared at every Newton iterate.
        assert_eq!(searches() - before, 0, "the clamps searched columns");
        assert_eq!(middle_diagonal.unwrap(), 1.0);
        assert_eq!(last_diagonal.unwrap(), stiff);

        let dense = matrix.to_dense_real();
        for (col, &value) in dense[200].iter().enumerate() {
            let expected = if col == 200 { 1.0 } else { 0.0 };
            assert_eq!(value, expected, "row 200, column {col}");
        }
        for (col, &value) in dense[last].iter().enumerate() {
            let expected = match col {
                col if col == last => stiff,
                col if col == nodes => 1.0,
                _ => 0.0,
            };
            assert_eq!(value, expected, "row {last}, column {col}");
        }
        assert_eq!(dense[199][200], -1.0, "the clamp leaves other rows alone");
    }

    #[test]
    fn componentwise_backward_error_detects_perturbed_original_solution() {
        let matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 4.0), (0, 1, 1.0), (1, 0, 2.0), (1, 1, 3.0)],
        )
        .unwrap();
        let rhs = [6.0, 8.0];
        let mut residual = Vec::new();
        let mut denominator = Vec::new();
        let mut compensation = Vec::new();
        let mut row_nnz = Vec::new();

        let exact_error = componentwise_backward_error(
            &matrix.csc,
            &matrix.values,
            &[1.0, 2.0],
            &rhs,
            &mut residual,
            &mut denominator,
            &mut compensation,
            &mut row_nnz,
            RealSolveOp::Normal,
        )
        .unwrap();
        assert_eq!(exact_error.componentwise.to_bits(), 0.0_f64.to_bits());
        assert_eq!(residual, vec![0.0, 0.0]);

        let perturbed_error = componentwise_backward_error(
            &matrix.csc,
            &matrix.values,
            &[1.0 + 1.0e-6, 2.0],
            &rhs,
            &mut residual,
            &mut denominator,
            &mut compensation,
            &mut row_nnz,
            RealSolveOp::Normal,
        )
        .unwrap();
        assert!(!perturbed_error.accepted());
        let expected_residual = residual.clone();
        let expected_denominator = denominator.clone();
        let expected_compensation = compensation.clone();
        let expected_row_nnz = row_nnz.clone();
        let mut row_residual = Vec::new();
        let mut row_denominator = Vec::new();
        let mut row_compensation = Vec::new();
        let mut row_nnz_layout = Vec::new();
        let row_error = componentwise_backward_error_with_layout(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &[1.0 + 1.0e-6, 2.0],
            &rhs,
            &mut row_residual,
            &mut row_denominator,
            &mut row_compensation,
            &mut row_nnz_layout,
            RealSolveOp::Normal,
        )
        .unwrap();
        assert_eq!(
            row_error.componentwise.to_bits(),
            perturbed_error.componentwise.to_bits()
        );
        assert_eq!(
            row_error.acceptance_ratio.to_bits(),
            perturbed_error.acceptance_ratio.to_bits()
        );
        assert_eq!(row_residual, expected_residual);
        assert_eq!(row_denominator, expected_denominator);
        assert_eq!(row_compensation, expected_compensation);
        assert_eq!(row_nnz_layout, expected_row_nnz);

        // A one-ulp subnormal tail is below the arithmetic noise floor. It
        // must not turn into an order-one backward error merely because both
        // the exact row signal and its residual are below MIN_POSITIVE.
        let subnormal_error = componentwise_backward_error(
            &StaticMatrix::from_triplets(1, 1, &[(0, 0, 1.0)])
                .unwrap()
                .csc,
            &[1.0],
            &[Value::from_bits(1)],
            &[0.0],
            &mut residual,
            &mut denominator,
            &mut compensation,
            &mut row_nnz,
            RealSolveOp::Normal,
        )
        .unwrap();
        assert!(subnormal_error.accepted());

        let zero_row = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).unwrap();
        let zero_error = componentwise_backward_error(
            &zero_row.csc,
            &zero_row.values,
            &[0.0],
            &[0.0],
            &mut residual,
            &mut denominator,
            &mut compensation,
            &mut row_nnz,
            RealSolveOp::Normal,
        )
        .unwrap();
        assert_eq!(zero_error.componentwise.to_bits(), 0.0_f64.to_bits());
    }

    #[test]
    fn real_singleton_canonicalization_is_exact_and_fail_closed() {
        let matrix =
            StaticMatrix::from_triplets(2, 2, &[(0, 0, 2.0), (1, 0, 3.0), (1, 1, 4.0)]).unwrap();
        let tiny = 2.0_f64.powi(-90);
        let mut residual = Vec::new();
        let mut denominator = Vec::new();
        let mut compensation = Vec::new();
        let mut row_nnz = Vec::new();

        let normal_rhs = [0.0, 4.0];
        let mut normal = [tiny, 1.0];
        assert!(canonicalize_real_homogeneous_zero_constraints(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &normal_rhs,
            &mut normal,
            RealSolveOp::Normal,
        ));
        assert_eq!(normal[0].to_bits(), 0.0_f64.to_bits());
        assert_eq!(normal[1], 1.0);
        assert!(
            componentwise_backward_error_with_layout(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &normal,
                &normal_rhs,
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
                RealSolveOp::Normal,
            )
            .unwrap()
            .accepted()
        );

        let transpose_rhs = [2.0, 0.0];
        let mut transposed = [1.0, tiny];
        assert!(canonicalize_real_homogeneous_zero_constraints(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &transpose_rhs,
            &mut transposed,
            RealSolveOp::Transpose,
        ));
        assert_eq!(transposed, [1.0, 0.0]);
        assert!(
            componentwise_backward_error_with_layout(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &transposed,
                &transpose_rhs,
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
                RealSolveOp::Transpose,
            )
            .unwrap()
            .accepted()
        );

        let mut nonhomogeneous_singleton = [tiny, 1.0];
        assert!(!canonicalize_real_homogeneous_zero_constraints(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &[Value::from_bits(1), 4.0],
            &mut nonhomogeneous_singleton,
            RealSolveOp::Normal,
        ));
        assert_eq!(nonhomogeneous_singleton, [tiny, 1.0]);

        let zero_coefficient = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).unwrap();
        let mut unconstrained = [tiny];
        assert!(!canonicalize_real_homogeneous_zero_constraints(
            &zero_coefficient.csc,
            &zero_coefficient.residual_layout,
            &zero_coefficient.values,
            &[0.0],
            &mut unconstrained,
            RealSolveOp::Normal,
        ));
        assert_eq!(unconstrained, [tiny]);

        let multi_entry = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 1.0), (0, 1, Value::from_bits(1)), (1, 1, 1.0)],
        )
        .unwrap();
        let mut coupled = [tiny, 1.0];
        assert!(!canonicalize_real_homogeneous_zero_constraints(
            &multi_entry.csc,
            &multi_entry.residual_layout,
            &multi_entry.values,
            &[0.0, 1.0],
            &mut coupled,
            RealSolveOp::Normal,
        ));
        assert_eq!(coupled, [tiny, 1.0]);

        let mut incomplete = [tiny, 2.0];
        assert!(canonicalize_real_homogeneous_zero_constraints(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &normal_rhs,
            &mut incomplete,
            RealSolveOp::Normal,
        ));
        assert_eq!(incomplete[0].to_bits(), 0.0_f64.to_bits());
        assert!(
            !componentwise_backward_error_with_layout(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &incomplete,
                &normal_rhs,
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
                RealSolveOp::Normal,
            )
            .unwrap()
            .accepted(),
            "projection must not substitute for recertifying every original equation"
        );
    }

    #[test]
    fn real_zero_constraint_canonicalization_propagates_only_proven_zeros() {
        // Reverse row order, a branching dependency, and an unseeded cycle.
        // A numerically zero coordinate in the cycle must not seed it.
        let entries = [
            (0, 1, 3.0),
            (0, 2, -2.0),
            (1, 0, 1.0),
            (1, 1, -1.0),
            (2, 0, 7.0),
            (3, 1, 2.0),
            (3, 3, 4.0),
            (4, 4, 1.0),
            (4, 5, -1.0),
            (5, 4, -1.0),
            (5, 5, 1.0),
            (6, 2, 1.0),
            (6, 6, 1.0),
        ];
        let tiny = 2.0_f64.powi(-150);
        let rhs = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, Value::from_bits(1)];
        for operation in [RealSolveOp::Normal, RealSolveOp::Transpose] {
            let triplets = entries
                .iter()
                .map(|&(row, col, value)| match operation {
                    RealSolveOp::Normal => (row, col, value),
                    RealSolveOp::Transpose => (col, row, value),
                })
                .collect::<Vec<_>>();
            let matrix = StaticMatrix::from_triplets(7, 7, &triplets).unwrap();
            let mut candidate = [tiny, -tiny, tiny, -0.0, 0.0, tiny, tiny];
            assert!(canonicalize_real_homogeneous_zero_constraints(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &rhs,
                &mut candidate,
                operation,
            ));
            for value in &candidate[..4] {
                assert_eq!(value.to_bits(), 0.0_f64.to_bits());
            }
            assert_eq!(&candidate[4..], &[0.0, tiny, tiny]);
            assert!(!canonicalize_real_homogeneous_zero_constraints(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &rhs,
                &mut candidate,
                operation,
            ));
        }
    }

    /// `equations`, given as `(equation, unknown, coefficient)`, as the
    /// matrix whose `operation` solve has them: a transpose solve's equations
    /// are the stored matrix's columns.
    fn real_matrix_with_equations(
        n: usize,
        equations: &[(usize, usize, Value)],
        operation: RealSolveOp,
        backend: RealSolverBackend,
    ) -> StaticMatrix {
        let triplets: Vec<_> = equations
            .iter()
            .map(|&(equation, unknown, value)| match operation {
                RealSolveOp::Normal => (equation, unknown, value),
                RealSolveOp::Transpose => (unknown, equation, value),
            })
            .collect();
        StaticMatrix::from_triplets_with_options(
            n,
            n,
            &triplets,
            SolverOptions {
                real_backend: backend,
                ..SolverOptions::default()
            },
        )
        .unwrap()
    }

    /// Certify a hand-made real solution of the `operation` system.
    fn real_certificate_accepts(
        matrix: &StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        operation: RealSolveOp,
    ) -> bool {
        componentwise_backward_error_with_layout(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            solution,
            rhs,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            operation,
        )
        .unwrap()
        .accepted()
    }

    /// Project `solution` of the `operation` system.
    fn real_remnant_projection(
        matrix: &StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        operation: RealSolveOp,
    ) -> Option<Vec<Value>> {
        zero_real_lu_remnants(&matrix.csc, &matrix.values, rhs, solution, operation)
    }

    /// LU rounding remnants in an unexcited real cycle fail the certificate
    /// however small they are, and the homogeneous zero-constraint
    /// projection cannot reach them: no equation of `x2 + x3 = 0`,
    /// `x2 - x3 = 0` has one unknown. Beside the cycle, `x0 = 1`,
    /// `x1 - x0/2 = 0` and `x4 - x1/2 = 0` give the exact solution
    /// `[1, 1/2, 0, 0, 1/4]`. Zeroing the remnants makes the cycle hold
    /// exactly, and the whole system then certifies.
    #[test]
    fn real_remnant_two_cycle_is_projected_to_zero_and_then_certified() {
        let equations = [
            (0, 0, 1.0),
            (1, 0, -0.5),
            (1, 1, 1.0),
            (2, 1, -0.5),
            (2, 4, 1.0),
            (3, 2, 1.0),
            (3, 3, 1.0),
            (4, 2, 1.0),
            (4, 3, -1.0),
        ];
        let rhs = [1.0, 0.0, 0.0, 0.0, 0.0];
        let exact = [1.0, 0.5, 0.0, 0.0, 0.25];
        let remnants = [1.0, 0.5, 1.0e-33, -2.0e-33, 0.25];
        for operation in [RealSolveOp::Normal, RealSolveOp::Transpose] {
            let matrix =
                real_matrix_with_equations(5, &equations, operation, RealSolverBackend::Auto);
            let mut chained = remnants;
            assert!(
                !canonicalize_real_homogeneous_zero_constraints(
                    &matrix.csc,
                    &matrix.residual_layout,
                    &matrix.values,
                    &rhs,
                    &mut chained,
                    operation,
                ),
                "no equation seeds a chain into the cycle"
            );
            assert_eq!(chained, remnants);
            assert!(
                !real_certificate_accepts(&matrix, &remnants, &rhs, operation),
                "the remnants fail the certificate before the projection"
            );

            let projected = real_remnant_projection(&matrix, &remnants, &rhs, operation)
                .expect("the cycle's coordinates are remnants");
            assert_eq!(projected, exact);
            assert!(
                real_certificate_accepts(&matrix, &projected, &rhs, operation),
                "the projected solution is exact and certifies"
            );
            assert_eq!(
                real_remnant_projection(&matrix, &projected, &rhs, operation),
                None,
                "an exact solution has nothing to project"
            );

            // The projection repairs rounding remnants only: a solution that
            // is wrong in a coordinate that matters still fails after it.
            let mut inaccurate = remnants;
            inaccurate[0] = 1.0 + 1.0e-9;
            let projected = real_remnant_projection(&matrix, &inaccurate, &rhs, operation)
                .expect("the cycle's coordinates are remnants");
            assert_eq!(&projected[2..4], [0.0, 0.0]);
            assert!(
                !real_certificate_accepts(&matrix, &projected, &rhs, operation),
                "x0 is wrong by 1e-9 and stays wrong"
            );
        }
    }

    /// A longer unexcited cycle that live equations read is zeroed whole.
    /// The four-cycle `x2 + x3 = 0`, `x3 + 2*x4 = 0`, `x4 - x5 = 0`,
    /// `x5 + 3*x2 = 0` forces `7*x2 = 0`; its remnants are negligible in the
    /// live equations `x0 + x3 = 1` and `x1 - x0 + 4*x5 = 0` too.
    #[test]
    fn real_remnants_of_a_longer_cycle_the_live_equations_read_are_zeroed() {
        let equations = [
            (0, 0, 1.0),
            (0, 3, 1.0),
            (1, 1, 1.0),
            (1, 0, -1.0),
            (1, 5, 4.0),
            (2, 2, 1.0),
            (2, 3, 1.0),
            (3, 3, 1.0),
            (3, 4, 2.0),
            (4, 4, 1.0),
            (4, 5, -1.0),
            (5, 5, 1.0),
            (5, 2, 3.0),
        ];
        let rhs = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let exact = [1.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        let remnants = [1.0, 1.0, 3.0e-33, -1.0e-33, 5.0e-34, 5.0e-34];
        for operation in [RealSolveOp::Normal, RealSolveOp::Transpose] {
            let matrix =
                real_matrix_with_equations(6, &equations, operation, RealSolverBackend::Auto);
            let mut chained = remnants;
            assert!(!canonicalize_real_homogeneous_zero_constraints(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &rhs,
                &mut chained,
                operation,
            ));
            assert!(!real_certificate_accepts(
                &matrix, &remnants, &rhs, operation
            ));
            let projected = real_remnant_projection(&matrix, &remnants, &rhs, operation)
                .expect("the cycle's coordinates are remnants");
            assert_eq!(projected, exact);
            assert!(real_certificate_accepts(
                &matrix, &projected, &rhs, operation
            ));
        }
    }

    /// A cycle the live block drives through a tiny coefficient is not a
    /// remnant, however far below `256·eps·max|x|` it lies: `x1 + x2 =
    /// 1e-20*x0` and `x1 - x2 = 0` give `x1 = x2 = 5e-21` beside `x0 = 1`.
    /// Both are kept, while the unexcited cycle `x3 + x4 = 0`, `x3 - x4 = 0`
    /// beside them is zeroed, and every backend returns the driven cycle.
    #[test]
    fn real_projection_keeps_a_cycle_a_tiny_coefficient_drives() {
        let tiny = 1.0e-20;
        let equations = [
            (0, 0, 1.0),
            (1, 1, 1.0),
            (1, 2, 1.0),
            (1, 0, -tiny),
            (2, 1, 1.0),
            (2, 2, -1.0),
            (3, 3, 1.0),
            (3, 4, 1.0),
            (4, 3, 1.0),
            (4, 4, -1.0),
        ];
        let rhs = [1.0, 0.0, 0.0, 0.0, 0.0];
        let half = 0.5 * tiny;
        let exact = [1.0, half, half, 0.0, 0.0];
        for operation in [RealSolveOp::Normal, RealSolveOp::Transpose] {
            let matrix =
                real_matrix_with_equations(5, &equations, operation, RealSolverBackend::Auto);
            assert!(real_certificate_accepts(&matrix, &exact, &rhs, operation));
            assert_eq!(
                real_remnant_projection(&matrix, &exact, &rhs, operation),
                None,
                "every small coordinate of the exact solution is needed"
            );

            let mut with_remnants = exact;
            with_remnants[3] = 1.0e-33;
            with_remnants[4] = -2.0e-33;
            assert!(!real_certificate_accepts(
                &matrix,
                &with_remnants,
                &rhs,
                operation
            ));
            let projected = real_remnant_projection(&matrix, &with_remnants, &rhs, operation)
                .expect("the unexcited cycle's coordinates are remnants");
            assert_eq!(projected, exact, "only the unexcited cycle is zeroed");
            assert!(real_certificate_accepts(
                &matrix, &projected, &rhs, operation
            ));

            // Zeroing the driven cycle as well would not have certified: the
            // whole-system certificate is what refuses a wrong projection.
            let mut overzeroed = exact;
            overzeroed[1] = 0.0;
            overzeroed[2] = 0.0;
            assert!(!real_certificate_accepts(
                &matrix,
                &overzeroed,
                &rhs,
                operation
            ));
        }

        for backend in [
            RealSolverBackend::Auto,
            RealSolverBackend::Klu,
            RealSolverBackend::Faer,
        ] {
            let mut matrix =
                real_matrix_with_equations(5, &equations, RealSolveOp::Normal, backend);
            assert_relative_solution(&matrix.solve(&rhs).expect("well posed"), &exact);
            assert_relative_solution(&matrix.solve_dense(&rhs).expect("well posed"), &exact);
        }
    }

    /// Real solves that leave LU remnants in an unexcited cycle now return
    /// it as exactly zero; each of these failed its backward-error check
    /// with an error near one. The live unknown is `x = 1/10`.
    ///
    /// - faer, `A*x = b`: the three-cycle `-0.01*x1 + 2.2*x0 = 0`,
    ///   `47*x0 + 1000*x3 = 0`, `-2.2*x3 - 10*x1 = 0`, which the live
    ///   equation `10*x2 + 1000*x1 - x3 = 1` reads;
    /// - faer, `A^T*x = b`: the two-cycle `-1000*x1 - 2.2*x2 = 0`,
    ///   `0.5*x1 - 3*x2 = 0`, read by `10*x0 - 1000*x1 - 1000*x2 = 1`;
    /// - dense elimination: the two-cycle `10*x2 + 0.01*x0 = 0`,
    ///   `x0 + 2.2*x2 = 0`, read by `10*x1 - 2.2*x0 = 1`;
    /// - extended dense elimination: the three-cycle `0.001*x0 - x3 = 0`,
    ///   `1000*x3 + 0.33*x1 = 0`, `-0.001*x1 - 47*x0 = 0`, read by
    ///   `10*x2 - 47*x0 - x3 - 10*x1 = 1`.
    #[test]
    fn real_solves_zero_the_lu_remnants_of_an_unexcited_cycle() {
        let faer_normal = [
            (2, 2, 10.0),
            (2, 1, 1000.0),
            (2, 3, -1.0),
            (1, 1, -0.01),
            (1, 0, 2.2),
            (0, 0, 47.0),
            (0, 3, 1000.0),
            (3, 3, -2.2),
            (3, 1, -10.0),
        ];
        let mut matrix = real_matrix_with_equations(
            4,
            &faer_normal,
            RealSolveOp::Normal,
            RealSolverBackend::Faer,
        );
        assert_relative_solution(
            &matrix.solve(&[0.0, 0.0, 1.0, 0.0]).expect("faer solve"),
            &[0.0, 0.0, 0.1, 0.0],
        );

        let faer_transpose = [
            (0, 0, 10.0),
            (0, 1, -1000.0),
            (0, 2, -1000.0),
            (1, 1, -1000.0),
            (1, 2, -2.2),
            (2, 1, 0.5),
            (2, 2, -3.0),
        ];
        let mut matrix = real_matrix_with_equations(
            3,
            &faer_transpose,
            RealSolveOp::Transpose,
            RealSolverBackend::Faer,
        );
        assert_relative_solution(
            &matrix
                .solve_transpose(&[1.0, 0.0, 0.0])
                .expect("faer transpose solve"),
            &[0.1, 0.0, 0.0],
        );

        let dense = [
            (1, 1, 10.0),
            (1, 0, -2.2),
            (2, 2, 10.0),
            (2, 0, 0.01),
            (0, 0, 1.0),
            (0, 2, 2.2),
        ];
        let mut matrix =
            real_matrix_with_equations(3, &dense, RealSolveOp::Normal, RealSolverBackend::Auto);
        assert_relative_solution(
            &matrix.solve_dense(&[0.0, 1.0, 0.0]).expect("dense solve"),
            &[0.0, 0.1, 0.0],
        );

        let extended = [
            (2, 2, 10.0),
            (2, 0, -47.0),
            (2, 3, -1.0),
            (2, 1, -10.0),
            (0, 0, 0.001),
            (0, 3, -1.0),
            (3, 3, 1000.0),
            (3, 1, 0.33),
            (1, 1, -0.001),
            (1, 0, -47.0),
        ];
        let mut matrix =
            real_matrix_with_equations(4, &extended, RealSolveOp::Normal, RealSolverBackend::Auto);
        assert_relative_solution(
            &matrix
                .solve_extended(&[0.0, 0.0, 1.0, 0.0])
                .expect("extended solve"),
            &[0.0, 0.0, 0.1, 0.0],
        );
    }

    #[test]
    fn extended_solve_answers_an_ill_conditioned_cancellation_system() {
        let delta = 2.0_f64.powi(-40);
        let mut matrix = StaticMatrix::from_triplets(
            3,
            3,
            &[
                (0, 0, 1.0),
                (0, 1, -1.0),
                (0, 2, 1.0e-6),
                (1, 0, 1.0),
                (1, 1, -1.0 + delta),
                (2, 1, 1.0),
                (2, 2, 1.0),
            ],
        )
        .unwrap();
        let expected = [1.000_001, 1.0, 2.0];
        let rhs = [
            expected[0] - expected[1] + 1.0e-6 * expected[2],
            expected[0] + (-1.0 + delta) * expected[1],
            expected[1] + expected[2],
        ];

        let actual = matrix.solve_extended(&rhs).unwrap();
        assert_relative_solution(&actual, &expected);
    }

    #[test]
    fn real_row_floors_rescue_only_physically_negligible_homogeneous_leakage() {
        let matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 1.0)])
            .expect("identity matrix builds");
        let rhs = [1.0, 0.0];
        let mut residual = Vec::new();
        let mut denominator = Vec::new();
        let mut compensation = Vec::new();
        let mut row_nnz = Vec::new();
        let mut evaluate = |solution: &[Value], floor: Option<&[Value]>| {
            componentwise_backward_error_with_layout_and_floors(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                solution,
                &rhs,
                floor,
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
                RealSolveOp::Normal,
            )
            .expect("backward error forms")
        };

        let negligible = [1.0, 1.0e-17];
        let strict = evaluate(&negligible, None);
        assert_eq!(strict.componentwise, 1.0);
        assert!(!strict.accepted());

        let homogeneous_row_floor = [0.0, 1.0];
        assert!(evaluate(&negligible, Some(&homogeneous_row_floor)).accepted());
        assert!(!evaluate(&[1.0, 1.0e-8], Some(&homogeneous_row_floor)).accepted());
        assert!(!evaluate(&[1.0 + 1.0e-8, 1.0e-17], Some(&homogeneous_row_floor)).accepted());
    }

    #[test]
    fn real_row_floors_follow_equilibration_and_public_solve_validation() {
        let mut scaled = Vec::new();
        scale_real_denominator_floor(&[0.0, 1.0, 4.0], &[2.0, 0.25, 8.0], &mut scaled)
            .expect("floors scale");
        assert_eq!(scaled, [0.0, 0.25, 32.0]);
        assert!(matches!(
            scale_real_denominator_floor(&[1.0], &[1.0, 1.0], &mut scaled),
            Err(SolverError::InvalidCircuit(_))
        ));

        let mut matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, 2.0), (1, 1, 3.0)])
            .expect("diagonal matrix builds");
        let mut solution = Vec::new();
        matrix
            .solve_into_with_row_denominator_floors(&[4.0, 9.0], &[1.0, 1.0], &mut solution)
            .expect("floored solve succeeds");
        assert_eq!(solution, [2.0, 3.0]);
        assert!(matches!(
            matrix.solve_into_with_row_denominator_floors(&[4.0, 9.0], &[1.0], &mut solution),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    #[test]
    fn residual_scaling_preserves_zero_absolute_tolerance() {
        let matrix = StaticMatrix::from_triplets(1, 1, &[(0, 0, 1.0)]).unwrap();
        for residual in [0.0, 1e-20] {
            let affine = matrix
                .scaled_residual_inf_norm_by_row(&[0.0], &[residual], 1e-3, |_| 0.0)
                .unwrap();
            let explicit = matrix
                .scaled_explicit_residual_inf_norm_by_row(&[residual], &[0.0], 1e-3, |_| 0.0)
                .unwrap();
            if residual == 0.0 {
                assert_eq!(affine, 0.0);
                assert_eq!(explicit, 0.0);
            } else {
                assert!(
                    affine > 1.0,
                    "a zero tolerance must not become a 1e-12 default"
                );
                assert!(
                    explicit > 1.0,
                    "a zero tolerance must not become a 1e-12 default"
                );
            }
        }
    }

    #[test]
    fn residual_scaling_handles_overflowing_gross_cancellation() {
        let matrix = StaticMatrix::from_triplets(1, 2, &[(0, 0, 1e308), (0, 1, -1e308)]).unwrap();
        let point = [1.0, 1.0];
        let residual = 1e300;
        let expected = residual / (2.0 * (256.0 * Value::EPSILON * 1e308) + 1e-3 * residual);
        let affine = matrix
            .scaled_residual_inf_norm_by_row(&point, &[residual], 1e-3, |_| 0.0)
            .unwrap();
        let explicit = matrix
            .scaled_explicit_residual_inf_norm_by_row(&[residual], &point, 1e-3, |_| 0.0)
            .unwrap();
        for norm in [affine, explicit] {
            assert!(
                (norm - expected).abs() < 1e-10,
                "finite cancellation must retain a rejected residual: {norm}, expected {expected}"
            );
        }
        assert_eq!(
            matrix
                .scaled_residual_inf_norm_by_row(&point, &[0.0], 1e-3, |_| 0.0)
                .unwrap(),
            0.0
        );
        assert_eq!(
            matrix
                .scaled_explicit_residual_inf_norm_by_row(&[0.0], &point, 1e-3, |_| 0.0)
                .unwrap(),
            0.0
        );
    }

    #[test]
    fn direct_residual_scaling_uses_the_affine_row_scale() {
        // One KCL row whose net linearized current and Norton source are both
        // about 1 mA, carrying a 0.4 nA physical residual.
        let matrix = StaticMatrix::from_triplets(1, 1, &[(0, 0, 1e-3)]).unwrap();
        let solution = [1.0];
        let residual = -4e-10;
        let rhs = [1e-3 + residual];
        let affine = matrix
            .scaled_residual_inf_norm_by_row(&solution, &rhs, 1e-3, |_| 1e-12)
            .unwrap();
        let direct = matrix
            .scaled_direct_residual_inf_norm_by_row(
                &[residual],
                &solution,
                &solution,
                &rhs,
                1e-3,
                |_| 1e-12,
            )
            .unwrap();
        assert!(
            (direct - affine).abs() <= 1e-9 * affine,
            "only the numerator may differ: direct {direct}, affine {affine}"
        );
        assert!(direct < 1.0, "reltol * 1 mA tolerates 0.4 nA: {direct}");
        let absolute = matrix
            .scaled_explicit_residual_inf_norm_by_row(&[residual], &solution, 1e-3, |_| 1e-12)
            .unwrap();
        assert!(
            absolute > 1.0,
            "the absolute explicit scale rejects it: {absolute}"
        );

        // A residual the affine difference rounds away is still measured.
        let large = StaticMatrix::from_triplets(1, 1, &[(0, 0, 1e3)]).unwrap();
        let rhs = [1e3];
        assert_eq!(
            large
                .scaled_residual_inf_norm_by_row(&solution, &rhs, 1e-3, |_| 1e-12)
                .unwrap(),
            0.0
        );
        let lost = large
            .scaled_direct_residual_inf_norm_by_row(
                &[1e-9],
                &solution,
                &solution,
                &rhs,
                1e-3,
                |_| 1e-12,
            )
            .unwrap();
        assert!(lost > 0.0 && lost < 1.0, "{lost}");

        assert!(matches!(
            matrix.scaled_direct_residual_inf_norm_by_row(
                &[0.0, 0.0],
                &solution,
                &solution,
                &[0.0],
                1e-3,
                |_| 1e-12
            ),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    #[test]
    fn a_nearly_balanced_drive_preserves_the_common_voltage_and_return_current() {
        // A 1 A drive across a 1 ohm link returns through two 1 PΩ
        // shunts in series. A grounded ammeter measures the second.
        let g = 1e-15;
        let mut entries = vec![(0, 0, g), (1, 1, g), (2, 2, g), (4, 4, -1.)];
        for (i, j, value) in [(0, 4, 1.), (1, 4, -1.), (1, 2, -g), (2, 3, 1.)] {
            entries.extend([(i, j, value), (j, i, value)]);
        }
        let drive = [-1., 1., 0., 0., 0.];
        let phase = Complex64::new(0.6, -0.8);
        let excitation = drive.map(|x| phase * x);
        let check = |a: Value, b: Value, i: Value| {
            assert!(
                (a + 0.5).abs() < 1e-12 && (b - 0.5).abs() < 1e-12,
                "{a} {b}"
            );
            assert!((i / g - 0.5).abs() < 1e-12, "{i}");
        };
        for backend in [RealSolverBackend::Klu, RealSolverBackend::Faer] {
            let mut real = real_matrix_with_equations(5, &entries, RealSolveOp::Normal, backend);
            let mut ac = ComplexMatrix::from_real_structure(&real);
            for &(i, j, x) in &entries {
                ac.add(i, j, x.into());
            }
            for x in [
                real.solve(&drive).unwrap(),
                real.solve_transpose(&drive).unwrap(),
            ] {
                check(x[0], x[1], x[3]);
            }
            let mut transpose = Vec::new();
            ac.solve_transpose_into(&excitation, &mut transpose)
                .unwrap();
            for x in [ac.solve(&excitation).unwrap(), transpose] {
                check(x[0].re / phase.re, x[1].re / phase.re, x[3].re / phase.re);
                check(x[0].im / phase.im, x[1].im / phase.im, x[3].im / phase.im);
            }
        }
    }

    #[test]
    fn dependent_sources_see_the_bias_below_their_control_nodes_resolution() {
        // V1 c d 1a, V2 d 0 1, Eout o 0 c d 2 or Gout 0 o c d 2 with Ro=1.
        let [c, d, out, v1, v2, e] = [0, 1, 2, 3, 4, 5];
        for current in [false, true] {
            for explicit_diagonal in [false, true] {
                let n = if current { 5 } else { 6 };
                let mut entries = vec![
                    (c, v1, 1.),
                    (v1, c, 1.),
                    (d, v1, -1.),
                    (v1, d, -1.),
                    (d, v2, 1.),
                    (v2, d, 1.),
                ];
                if current {
                    entries.extend([(out, c, -2.), (out, d, 2.), (out, out, 1.)]);
                } else {
                    entries.extend([(out, e, 1.), (e, out, 1.), (e, c, -2.), (e, d, 2.)]);
                }
                if explicit_diagonal {
                    entries.push((v1, v1, 0.));
                }
                let mut matrix = StaticMatrix::from_triplets(n, n, &entries).unwrap();
                let mut rhs = vec![0.; n];
                rhs[v2] = 1.;
                for drive in [1e-18, -1e-18] {
                    rhs[v1] = drive;
                    let x = matrix.solve(&rhs).unwrap();
                    assert_eq!(x[c], x[d]);
                    assert!((x[out] / drive - 2.).abs() < 1e-12, "{x:?}");
                }
            }
        }
    }

    #[test]
    fn weak_voltage_drops_still_divide_the_current_around_a_mesh() {
        // Two series 1 ohm links in parallel with a 2 ohm link. All
        // three node voltages round to the drive voltage. Either path
        // can appear to take the whole 1 nA while KCL still passes.
        let [a, b, c, v, r, s, t] = [0, 4, 6, 2, 1, 5, 3];
        let mut entries = (0..7).map(|j| (j, j, 0.)).collect::<Vec<_>>();
        entries.extend([(a, v, 1.), (v, a, 1.)]);
        for (p, n, j, ohms) in [(a, b, r, 1.), (b, c, s, 1.), (a, c, t, 2.)] {
            entries.extend([
                (p, j, 1.),
                (j, p, 1.),
                (n, j, -1.),
                (j, n, -1.),
                (j, j, -ohms),
            ]);
        }
        let mut rhs = [0.; 7];
        rhs[v] = 1e8;
        rhs[c] = -1e-9;
        let check = |x: &[Value], sign: Value| {
            for j in [r, s, t] {
                assert!((x[j] - sign * 5e-10).abs() < 1e-20, "branch {j} {x:?}");
            }
        };
        for backend in [RealSolverBackend::Klu, RealSolverBackend::Faer] {
            let mut matrix = real_matrix_with_equations(7, &entries, RealSolveOp::Normal, backend);
            check(&matrix.solve(&rhs).unwrap(), 1.);
            check(&matrix.solve_dense(&rhs).unwrap(), 1.);
            let checkpoint = matrix.capture_solver_checkpoint().unwrap();
            matrix.restore_solver_checkpoint(&checkpoint).unwrap();
            check(&matrix.solve(&rhs).unwrap(), 1.);
            check(&matrix.solve_transpose(&rhs).unwrap(), 1.);
            let both = [rhs, rhs.map(|v| -v)].concat();
            let mut block = Vec::new();
            matrix.solve_many_into(&both, 2, &mut block).unwrap();
            check(&block[..7], 1.);
            check(&block[7..], -1.);
            matrix
                .solve_many_transpose_into(&both, 2, &mut block)
                .unwrap();
            check(&block[..7], 1.);
            check(&block[7..], -1.);
            // Distinguish a real load, however small, from an unexcited
            // loop at the same common voltage.
            for load in [0., 1e-90] {
                let mut small = rhs;
                small[v] = 1e20;
                small[c] = -load;
                let x = matrix.solve(&small).unwrap();
                for j in [r, s, t] {
                    assert!(
                        (x[j] - 0.5 * load).abs() <= load * 1e-11,
                        "branch {j} {x:?}"
                    );
                }
            }
            // A fresh stamp changes the path ratio and must invalidate
            // the old differential equation beside the reused factors.
            matrix.add(t, t, -4.);
            let next = matrix.solve(&rhs).unwrap();
            assert!((next[r] - 7.5e-10).abs() < 1e-20 && (next[t] - 2.5e-10).abs() < 1e-20);
        }
    }

    #[test]
    fn a_balanced_bridge_can_carry_current_between_equal_rounded_voltages() {
        // Two identical 1 ohm dividers and a 1 ohm cross-link. Half
        // the injected current flows through that link, even though the
        // two midpoints both round to 50 MV.
        let entries = [
            (0, 0, 2.),
            (0, 1, -1.),
            (0, 2, -1.),
            (0, 3, 1.),
            (3, 0, 1.),
            (1, 0, -1.),
            (1, 1, 2.),
            (1, 4, 1.),
            (2, 0, -1.),
            (2, 2, 2.),
            (2, 4, -1.),
            (4, 1, 1.),
            (4, 2, -1.),
            (4, 4, -1.),
        ];
        let mut matrix =
            real_matrix_with_equations(5, &entries, RealSolveOp::Normal, RealSolverBackend::Klu);
        for load in [0., 1e-9, -1e-9, 0.] {
            let x = matrix.solve(&[0., load, -load, 1e8, 0.]).unwrap();
            assert!((x[4] - 0.5 * load).abs() < 1e-20, "{x:?}");
        }
    }

    #[test]
    fn correction_rhs_solves_for_an_update_around_the_iterate() {
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 4.0), (0, 1, 1.0), (1, 0, 2.0), (1, 1, 3.0)],
        )
        .unwrap();
        let rhs = [6.0, 8.0];
        let iterate = [0.75, 2.25];

        let correction_rhs = matrix.correction_rhs(&rhs, &iterate).unwrap();
        assert_eq!(correction_rhs, vec![0.75, -0.25]);
        let delta = matrix.solve(&correction_rhs).unwrap();
        let corrected = iterate
            .iter()
            .zip(delta)
            .map(|(value, update)| value + update)
            .collect::<Vec<_>>();

        assert!((corrected[0] - 1.0).abs() <= 8.0 * Value::EPSILON);
        assert!((corrected[1] - 2.0).abs() <= 8.0 * Value::EPSILON);
    }

    #[test]
    fn correction_rhs_retains_a_small_kcl_residual_between_large_terms() {
        let matrix =
            StaticMatrix::from_triplets(1, 3, &[(0, 0, -1.0e16), (0, 1, 1.0), (0, 2, 1.0e16)])
                .unwrap();

        let correction = matrix.correction_rhs(&[0.0], &[1.0, 1.0, 1.0]).unwrap();

        assert_eq!(correction, vec![-1.0]);
    }

    #[test]
    fn explicit_residual_keeps_only_the_selected_coordinate_rounding_floor() {
        let matrix =
            StaticMatrix::from_triplets(1, 3, &[(0, 0, 1e6), (0, 1, -1e6), (0, 2, 1e12)]).unwrap();
        let norm = |residual: Value| {
            matrix
                .scaled_explicit_residual_inf_norm_by_row(
                    &[residual],
                    &[0.7, 0.7, 0.0],
                    1e-3,
                    |_| 1e-12,
                )
                .unwrap()
        };
        assert!(
            norm(5e-11) < 1.0,
            "allow voltage-rounding noise in a stiff resistor"
        );
        assert!(
            norm(1e-4) > 1.0,
            "a large omitted companion must not hide physical disequilibrium"
        );
        assert!(norm(Value::NAN).is_infinite());
        assert_eq!(
            matrix
                .scaled_explicit_residual_norms_by_row_prefix(
                    &[1e-4],
                    &[0.7, 0.7, 0.0],
                    1e-3,
                    1,
                    |_| 1e-12
                )
                .unwrap(),
            vec![norm(1e-4)],
        );
        assert!(
            matrix
                .scaled_explicit_residual_inf_norm_by_row(&[], &[0.0; 3], 1e-3, |_| 1e-12)
                .is_err()
        );
    }

    #[test]
    fn partial_row_product_preserves_retained_branch_current_cancellation() {
        let matrix = StaticMatrix::from_triplets(
            1,
            4,
            &[(0, 0, 1e20), (0, 1, -1e16), (0, 2, 1.0), (0, 3, 1e16)],
        )
        .unwrap();
        let solution = [2.0, 1.0, 1.0, 1.0];
        assert_eq!(
            matrix.row_product_from_column(0, 1, &solution).unwrap(),
            1.0
        );
        assert_eq!(
            matrix.row_product_from_column(0, 4, &solution).unwrap(),
            0.0
        );
        assert!(matrix.row_product_from_column(1, 1, &solution).is_err());
        assert!(matrix.row_product_from_column(0, 5, &solution).is_err());
        assert!(
            matrix
                .row_product_from_column(0, 1, &solution[..3])
                .is_err()
        );
    }

    #[test]
    fn repeated_assemblies_land_every_add_where_a_search_does() {
        let triplets = [
            (0, 0, 0.0),
            (0, 2, 0.0),
            (1, 1, 0.0),
            (1, 2, 0.0),
            (2, 0, 0.0),
            (2, 1, 0.0),
            (2, 2, 0.0),
        ];
        let mut matrix = StaticMatrix::from_triplets(3, 3, &triplets).unwrap();
        // The second sequence drops a call and the third adds one, so their
        // calls name other positions than their predecessors' did.
        let sequences: [&[(usize, usize, Value)]; 4] = [
            &[(0, 0, 1.0), (2, 1, 2.0), (1, 2, 3.0), (2, 2, 4.0)],
            &[(0, 0, 5.0), (1, 2, 6.0), (2, 2, 7.0)],
            &[
                (2, 0, 8.0),
                (0, 0, 9.0),
                (1, 2, 10.0),
                (2, 2, 11.0),
                (1, 1, 12.0),
            ],
            &[
                (2, 0, 13.0),
                (0, 0, 14.0),
                (1, 2, 15.0),
                (2, 2, 16.0),
                (1, 1, 17.0),
            ],
        ];
        for sequence in sequences {
            matrix.clear_values();
            let mut expected = vec![0.0; triplets.len()];
            for &(row, col, value) in sequence {
                matrix.add(row, col, value);
                expected[find_csc_offset(&matrix.csc, row, col).unwrap()] += value;
            }
            assert_eq!(matrix.values, expected);
            // A probe follows its own sequence and leaves the live one's.
            let probe = matrix.with_probe_values(|probe, _| {
                probe.add(2, 1, 1.0);
                probe.values.clone()
            });
            assert_eq!(probe[find_csc_offset(&matrix.csc, 2, 1).unwrap()], 1.0);
            assert_eq!(matrix.values, expected);
        }
        matrix.add(0, 1, 1.0);
        assert!(matrix.check_stamping_error().is_err());
    }

    #[test]
    fn correction_rhs_into_reuses_its_buffer() {
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 4.0), (0, 1, 1.0), (1, 0, 2.0), (1, 1, 3.0)],
        )
        .unwrap();
        let mut correction = Vec::new();

        matrix
            .correction_rhs_into(&[6.0, 8.0], &[0.75, 2.25], &mut correction)
            .unwrap();
        assert_eq!(correction, vec![0.75, -0.25]);
        let output_capacity = correction.capacity();

        matrix
            .correction_rhs_into(&[12.0, 16.0], &[1.5, 4.5], &mut correction)
            .unwrap();
        assert_eq!(correction, vec![1.5, -0.5]);
        assert_eq!(correction.capacity(), output_capacity);
    }

    /// The certificate and the correction right-hand side are the same bits
    /// for every size of team, and a row that overflows refuses both.
    #[test]
    fn passes_over_the_rows_do_not_depend_on_the_team() {
        let n = 3000;
        let mut triplets = Vec::new();
        for row in 0..n {
            for step in [0, 1, 7, 40] {
                let column = (row * 3 + step * step) % n;
                let value = 1.0 / (1 + (row * 31 + step * 17) % 97) as Value - 0.3;
                triplets.push((row, column, value));
            }
        }
        let mut matrix = StaticMatrix::from_triplets(n, n, &triplets).unwrap();
        assert!(matrix.residual_layout.batches.len() > 4);
        let iterate: Vec<Value> = (0..n).map(|row| (row % 13) as Value / 7.0 - 0.9).collect();
        let rhs: Vec<Value> = (0..n).map(|row| (row % 29) as Value / 11.0).collect();

        let check = |matrix: &mut StaticMatrix, workers: usize| {
            let team = crate::SharedTeam::new(workers);
            matrix.set_team(team.clone());
            let (mut correction, mut residual, mut denominator) = (vec![], vec![], vec![]);
            let mut nonzeros = Vec::new();
            let corrected = matrix.correction_rhs_into(&rhs, &iterate, &mut correction);
            let error = fast_componentwise_backward_error(
                (workers > 1).then_some(&team),
                &matrix.csc,
                Some(&matrix.residual_layout),
                &matrix.values,
                &iterate,
                &rhs,
                None,
                &mut residual,
                &mut denominator,
                &mut nonzeros,
                RealSolveOp::Normal,
            );
            let bits = |values: Vec<Value>| -> Vec<u64> {
                values.into_iter().map(Value::to_bits).collect()
            };
            let error = error.map(|error| {
                (
                    error.componentwise.to_bits(),
                    error.acceptance_ratio.to_bits(),
                )
            });
            let vectors = (bits(correction), bits(residual), bits(denominator));
            (corrected.is_ok(), error.ok(), vectors, nonzeros)
        };
        let expected = check(&mut matrix, 1);
        assert!(expected.0 && expected.1.is_some());
        for workers in [2, 5] {
            assert!(check(&mut matrix, workers) == expected);
        }
        let last = matrix.values.len() - 1;
        matrix.values[last] = Value::MAX;
        matrix.values[0] = Value::INFINITY;
        for workers in [1, 3] {
            let refused = check(&mut matrix, workers);
            assert!(!refused.0 && refused.1.is_none());
        }
    }

    #[test]
    fn raw_residual_norms_are_exact_and_allocation_free() {
        let matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 2.0), (0, 1, -1.0), (1, 0, 1.0), (1, 1, 3.0)],
        )
        .unwrap();

        assert_eq!(
            matrix
                .raw_residual_inf_norm(&[2.0, 1.0], &[3.0, 5.0])
                .unwrap(),
            0.0
        );
        assert_eq!(
            matrix
                .raw_residual_inf_norm(&[2.0, 1.0], &[2.75, 5.5])
                .unwrap(),
            0.5
        );
        let (inf_norm, l2_norm) = matrix
            .raw_residual_norms(&[2.0, 1.0], &[2.75, 5.5])
            .unwrap();
        assert_eq!(inf_norm.to_bits(), 0.5_f64.to_bits());
        assert_eq!(l2_norm.to_bits(), 0.3125_f64.sqrt().to_bits());
        assert!(
            matrix
                .raw_residual_inf_norm(&[Value::NAN, 1.0], &[3.0, 5.0])
                .unwrap()
                .is_infinite()
        );
    }

    #[test]
    fn row_layout_scaled_residual_matches_csc_scatter_bit_exactly() {
        let matrix = StaticMatrix::from_triplets(
            3,
            3,
            &[
                (0, 0, 1.0e8),
                (0, 1, -1.0e8),
                (0, 2, 3.0),
                (1, 0, -2.0),
                (1, 1, 5.0),
                (2, 1, -7.0),
                (2, 2, 11.0),
            ],
        )
        .unwrap();
        let solution = [1.0 + Value::EPSILON, 1.0, 2.0];
        let rhs = [6.0, 3.0, 15.0];
        let abstols = [1.0e-12, 1.0e-9, 1.0e-15];
        let reltol = 1.0e-6;

        let mut ax = vec![0.0; matrix.nrows];
        let mut gross = vec![0.0; matrix.nrows];
        for (col, &x) in solution.iter().enumerate().take(matrix.ncols) {
            let span = matrix.csc.col_ptr()[col]..matrix.csc.col_ptr()[col + 1];
            for (&row, &value) in matrix.csc.row_idx()[span.clone()]
                .iter()
                .zip(&matrix.values[span])
            {
                let term = value * x;
                ax[row] += term;
                gross[row] += term.abs();
            }
        }
        let mut expected = 0.0_f64;
        for row in 0..matrix.nrows {
            let residual = (ax[row] - rhs[row]).abs();
            let noise_floor = 256.0 * Value::EPSILON * gross[row];
            let scale = abstols[row] + noise_floor + reltol * ax[row].abs().max(rhs[row].abs());
            expected = expected.max(residual / scale.max(abstols[row]));
        }

        let actual = matrix
            .scaled_residual_inf_norm_by_row(&solution, &rhs, reltol, |row| abstols[row])
            .unwrap();
        assert_eq!(actual.to_bits(), expected.to_bits());
    }

    #[test]
    fn scaled_residual_row_prefix_excludes_later_equation_kinds() {
        let matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 1.0)]).unwrap();
        let solution = [1.0, 100.0];
        let rhs = [1.0, 0.0];

        let all_rows = matrix
            .scaled_residual_inf_norm_by_row(&solution, &rhs, 1.0e-3, |_| 1.0e-12)
            .unwrap();
        let first_row = matrix
            .scaled_residual_inf_norm_by_row_prefix(&solution, &rhs, 1.0e-3, 1, |_| 1.0e-12)
            .unwrap();
        let per_row = matrix
            .scaled_residual_norms_by_row_prefix(&solution, &rhs, 1.0e-3, 2, |_| 1.0e-12)
            .unwrap();

        assert!(all_rows > 1.0);
        assert_eq!(first_row, 0.0);
        assert_eq!(per_row[0], first_row);
        assert_eq!(per_row[1], all_rows);
        assert!(matches!(
            matrix.scaled_residual_inf_norm_by_row_prefix(&solution, &rhs, 1.0e-3, 3, |_| 1.0e-12,),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    #[test]
    fn deficient_rows_identify_unconstrained_equations() {
        let matrix = StaticMatrix::from_triplets(2, 2, &[(0, 1, 2.0)]).unwrap();

        assert_eq!(matrix.deficient_rows(), [1]);
        assert!(matrix.column_is_deficient(0));
        assert!(!matrix.column_is_deficient(1));
        assert!(!matrix.column_is_deficient(2));
    }

    #[test]
    fn row_deficiency_reads_each_row_as_the_whole_matrix_sweep_does() {
        // Rows 0..4 hold a live entry, a stored zero, a signed zero, a NaN and
        // nothing at all; only the first is constrained.
        let mut matrix = StaticMatrix::from_triplets(
            5,
            5,
            &[
                (0, 3, 2.0),
                (1, 1, 1.0),
                (2, 0, 1.0),
                (3, 4, 1.0),
                (0, 0, 1.0),
            ],
        )
        .unwrap();
        let positions: Vec<(usize, usize)> = [(1, 1), (2, 0), (3, 4)]
            .into_iter()
            .map(|(row, col)| (row, matrix.get_index(row, col).unwrap().offset()))
            .collect();
        for (row, index) in positions {
            matrix.values_mut()[index] = match row {
                1 => 0.0,
                2 => -0.0,
                _ => Value::NAN,
            };
        }
        let swept = matrix.deficient_rows();
        assert_eq!(swept, [1, 2, 3, 4]);
        for row in 0..7 {
            assert_eq!(
                matrix.row_is_deficient(row),
                swept.contains(&row),
                "row {row}"
            );
        }
    }

    #[test]
    fn principal_submatrix_singularity_is_component_local() {
        let matrix = StaticMatrix::from_triplets(
            3,
            3,
            &[
                (0, 0, 1.0),
                (0, 1, -1.0),
                (1, 0, -1.0),
                (1, 1, 1.0),
                (2, 2, 2.0),
            ],
        )
        .unwrap();

        assert!(matrix.principal_submatrix_is_singular(&[0, 1]).unwrap());
        assert!(!matrix.principal_submatrix_is_singular(&[2]).unwrap());
        assert!(matches!(
            matrix.principal_submatrix_is_singular(&[0, 0]),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    #[test]
    fn matrix_vector_product_uses_external_values_without_mutating_matrix() {
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 2.0), (0, 1, -1.0), (1, 0, 4.0), (1, 1, 5.0)],
        )
        .unwrap();
        let snapshot = matrix.values_mut().to_vec();
        matrix.clear_values();

        let mut product = Vec::with_capacity(2);
        matrix
            .matrix_vector_product_with_values_into(&snapshot, &[2.0, 3.0], &mut product)
            .unwrap();
        assert_eq!(product, vec![1.0, 23.0]);
        assert!(matrix.values_mut().iter().all(|value| *value == 0.0));

        let capacity = product.capacity();
        matrix
            .matrix_vector_product_with_values_into(&snapshot, &[1.0, -1.0], &mut product)
            .unwrap();
        assert_eq!(product, vec![3.0, -1.0]);
        assert_eq!(product.capacity(), capacity);
        assert!(matches!(
            matrix.matrix_vector_product_with_values_into(
                &snapshot[..3],
                &[1.0, 1.0],
                &mut product
            ),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    #[test]
    fn raw_residual_l2_norm_is_stable_across_extreme_magnitudes() {
        let matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 1.0)]).unwrap();

        let (inf_norm, l2_norm) = matrix
            .raw_residual_norms(&[1.0e300, 1.0e-300], &[0.0, 0.0])
            .unwrap();

        assert_eq!(inf_norm.to_bits(), 1.0e300_f64.to_bits());
        assert!(l2_norm.is_finite());
        assert_eq!(l2_norm.to_bits(), 1.0e300_f64.to_bits());
    }

    #[test]
    fn faer_refines_a_tiny_coupled_row_after_the_large_row_converges() {
        let gain = 1.3e-23;
        let entries = [
            (0, 2, 1.0),
            (0, 1, -3.1),
            (1, 0, 1.0),
            (1, 2, -gain),
            (2, 0, -2e4),
            (2, 2, 4.0),
            (2, 1, 1.37e8),
        ];
        let mut matrix = StaticMatrix::from_triplets_with_options(
            3,
            3,
            &entries,
            SolverOptions {
                real_backend: RealSolverBackend::Faer,
                ..Default::default()
            },
        )
        .unwrap();
        let rhs = [0.0, 0.0, 2.1e7];
        let x = matrix.solve(&rhs).unwrap();
        let mut batch = Vec::new();
        matrix
            .solve_many_into(&[rhs, rhs].concat(), 2, &mut batch)
            .unwrap();
        assert_eq!(batch.len(), 6);
        for v in std::iter::once(x.as_slice()).chain(batch.chunks_exact(3)) {
            assert!((v[0] / (gain * v[2]) - 1.0).abs() < 1e-13);
            assert!((v[2] / (3.1 * v[1]) - 1.0).abs() < 1e-13);
            assert!((1.37e8 * v[1] + 4.0 * v[2] - 2.1e7).abs() < 1e-6);
        }
    }

    #[test]
    fn faer_equilibration_solves_ill_scaled_system_and_recomputes_scales() {
        let row_factors = [1.0e-20, 1.0e-10, 1.0, 1.0e10, 1.0e20];
        let col_factors = [1.0e20, 1.0e10, 1.0, 1.0e-10, 1.0e-20];
        let (triplets, rhs, expected) = scaled_tridiagonal_system(row_factors, col_factors);
        let mut matrix = StaticMatrix::from_triplets(5, 5, &triplets).unwrap();

        let first = matrix.solve_faer(&rhs).unwrap();
        let repeated = matrix.solve_faer(&rhs).unwrap();
        assert_relative_solution(&first, &expected);
        let mut residual = Vec::new();
        let mut denominator = Vec::new();
        let mut compensation = Vec::new();
        let mut row_nnz = Vec::new();
        let backward_error = componentwise_backward_error(
            &matrix.csc,
            &matrix.values,
            &first,
            &rhs,
            &mut residual,
            &mut denominator,
            &mut compensation,
            &mut row_nnz,
            RealSolveOp::Normal,
        )
        .unwrap();
        assert!(backward_error.accepted());
        assert_eq!(
            first
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>(),
            repeated
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        );

        let (changed_triplets, changed_rhs, changed_expected) =
            scaled_tridiagonal_system(col_factors, row_factors);
        matrix.clear_values();
        for (row, col, value) in changed_triplets {
            matrix.add(row, col, value);
        }
        let changed = matrix.solve_faer(&changed_rhs).unwrap();
        assert_relative_solution(&changed, &changed_expected);
    }

    #[test]
    fn klu_accepts_only_backward_stable_ill_scaled_solutions() {
        let (triplets, rhs, expected) = scaled_tridiagonal_system(
            [1.0e-20, 1.0e-10, 1.0, 1.0e10, 1.0e20],
            [1.0e20, 1.0e10, 1.0, 1.0e-10, 1.0e-20],
        );
        let mut matrix = StaticMatrix::from_triplets(5, 5, &triplets).unwrap();
        let mut solution = Vec::new();
        assert!(
            matrix.try_solve_klu_into(&rhs, &mut solution),
            "KLU refinement must recover this finite ill-scaled system"
        );
        assert_relative_solution(&solution, &expected);

        let backward_error = componentwise_backward_error(
            &matrix.csc,
            &matrix.values,
            &solution,
            &rhs,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            RealSolveOp::Normal,
        )
        .unwrap();
        assert!(backward_error.accepted());
    }

    /// A system whose Circuit LU factors belong to other values, so neither
    /// the candidate they give nor its refinement certifies: the factors of
    /// `[[1, 0.1], [0.1, 1]]` stand in for factors that cannot certify
    /// `[[1, 3], [3, 1]]`. Refinement with them diverges, since
    /// `I - F^-1 A` has a spectral radius near 3.
    fn matrix_with_uncertifiable_circuit_lu_factors() -> (StaticMatrix, [Value; 2]) {
        let triplets = [(0, 0, 1.0), (1, 0, 0.1), (0, 1, 0.1), (1, 1, 1.0)];
        let mut matrix =
            StaticMatrix::from_triplets_with_options(2, 2, &triplets, SolverOptions::default())
                .unwrap();
        let rhs = [1.0, 2.0];
        let mut solution = Vec::new();
        matrix.solve_into(&rhs, &mut solution).unwrap();
        assert!(matrix.lu.is_none(), "Circuit LU certifies the first system");
        matrix.clear_values();
        for (row, col, value) in [(0, 0, 1.0), (1, 0, 3.0), (0, 1, 3.0), (1, 1, 1.0)] {
            matrix.add(row, col, value);
        }
        matrix.klu_factored_values.clone_from(&matrix.values);
        (matrix, rhs)
    }

    fn real_backward_error(
        matrix: &StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
    ) -> BackwardError {
        componentwise_backward_error(
            &matrix.csc,
            &matrix.values,
            solution,
            rhs,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            RealSolveOp::Normal,
        )
        .unwrap()
    }

    #[test]
    fn newton_solve_returns_a_certificate_only_miss_without_faer() {
        let (mut matrix, rhs) = matrix_with_uncertifiable_circuit_lu_factors();
        let mut solution = Vec::new();
        matrix
            .solve_newton_into(&rhs, &mut solution)
            .expect("a finite Newton candidate");

        assert!(solution.iter().all(|value| value.is_finite()));
        assert!(
            matrix.lu.is_none(),
            "a certificate-only miss never reaches faer"
        );
        assert!(!real_backward_error(&matrix, &solution, &rhs).accepted());
        let misses = matrix.newton_certificate_misses();
        assert_eq!(misses.count, 1);
        assert!(misses.worst_componentwise > 0.0);
    }

    /// A pivot a values-only refactor replays can become small beside an
    /// earlier row's entry in its column while still being the one a fresh
    /// factorization would choose. A Newton solve keeps it, as SPICE's
    /// `spFactor` does; a linear solve still re-pivots.
    #[test]
    fn newton_solve_keeps_a_small_nonzero_reused_pivot() {
        for newton in [true, false] {
            let mut matrix = StaticMatrix::from_triplets_with_options(
                2,
                2,
                &[(0, 0, 1.0), (1, 0, 1.0), (0, 1, 1.0), (1, 1, 2.0)],
                SolverOptions {
                    real_backend: RealSolverBackend::Klu,
                    ..SolverOptions::default()
                },
            )
            .unwrap();
            let mut solution = Vec::new();
            matrix.solve_into(&[2.0, 3.0], &mut solution).unwrap();
            assert_eq!(matrix.klu.as_ref().unwrap().full_factorization_count(), 1);

            // The second column's pivot is 0.9 beside its U entry 1e9.
            matrix.clear_values();
            for (row, col, value) in [(0, 0, 1.0), (1, 0, 1.0e-10), (0, 1, 1.0e9), (1, 1, 1.0)] {
                matrix.add(row, col, value);
            }
            let rhs = [1.0 + 1.0e9, 1.0 + 1.0e-10];
            if newton {
                matrix.solve_newton_into(&rhs, &mut solution).unwrap();
            } else {
                matrix.solve_into(&rhs, &mut solution).unwrap();
            }
            assert_eq!(
                matrix.klu.as_ref().unwrap().full_factorization_count(),
                if newton { 1 } else { 2 },
                "newton = {newton}"
            );
            assert!(real_backward_error(&matrix, &solution, &rhs).accepted());
            assert_relative_solution(&solution, &[1.0, 1.0]);
        }
    }

    #[test]
    fn linear_solve_refuses_the_candidate_a_newton_solve_returns() {
        let (mut matrix, rhs) = matrix_with_uncertifiable_circuit_lu_factors();
        let mut solution = Vec::new();
        matrix
            .solve_into(&rhs, &mut solution)
            .expect("faer certifies the system");

        assert!(
            matrix.lu.is_some(),
            "the uncertified candidate goes to faer"
        );
        assert!(real_backward_error(&matrix, &solution, &rhs).accepted());
        assert_relative_solution(&solution, &[5.0 / 8.0, 1.0 / 8.0]);
        assert_eq!(matrix.newton_certificate_misses().count, 0);
    }

    /// Ten chains of twenty amplifiers on a resistive supply grid, each
    /// driving the next through a three-segment wire: the Jacobian of logic
    /// in transition, whose stable pivots lie well off the diagonal once the
    /// stages have gain. `coupling` is the conductance between an amplifier's
    /// input and output, a capacitor's position: exactly zero at DC.
    fn amplifier_chains(gain: Value, coupling: Value) -> (Vec<(usize, usize, Value)>, Vec<Value>) {
        const CHAINS: usize = 10;
        const STAGES: usize = 20;
        const WIRE: usize = 3;
        const OUTPUT_CONDUCTANCE: Value = 1e-6;
        fn conductance(
            triplets: &mut Vec<(usize, usize, Value)>,
            (a, b): (usize, usize),
            value: Value,
        ) {
            triplets.extend([(a, a, value), (b, b, value), (a, b, -value), (b, a, -value)]);
        }
        let rail = |chain: usize, stage: usize| (chain * STAGES + stage) * (1 + WIRE);
        let mut triplets = Vec::new();
        let mut rhs = vec![0.0; rail(CHAINS, 0)];
        for chain in 0..CHAINS {
            for stage in 0..STAGES {
                let supply = rail(chain, stage);
                if stage + 1 < STAGES {
                    conductance(&mut triplets, (supply, rail(chain, stage + 1)), 3.0);
                }
                if chain + 1 < CHAINS {
                    conductance(&mut triplets, (supply, rail(chain + 1, stage)), 5.0);
                }
                if stage == 0 {
                    triplets.push((supply, supply, 10.0));
                    rhs[supply] = 10.0;
                }
                let output = supply + 1;
                for segment in output..supply + WIRE {
                    conductance(&mut triplets, (segment, segment + 1), 0.2);
                }
                conductance(&mut triplets, (output, supply), OUTPUT_CONDUCTANCE);
                triplets.push((output, output, OUTPUT_CONDUCTANCE));
                rhs[output] = 0.3 * OUTPUT_CONDUCTANCE;
                if stage > 0 {
                    let input = rail(chain, stage - 1) + WIRE;
                    let transconductance = gain * OUTPUT_CONDUCTANCE;
                    triplets.extend([
                        (output, input, transconductance),
                        (output, supply, -0.5 * transconductance),
                        (supply, input, -0.5 * transconductance),
                        (supply, supply, 0.5 * transconductance),
                    ]);
                    conductance(&mut triplets, (input, output), coupling);
                    conductance(&mut triplets, (input, supply), coupling);
                }
            }
        }
        (triplets, rhs)
    }

    /// [`amplifier_chains`] after a Newton iteration on stages without gain,
    /// whose pivots all lie on the diagonal.
    fn settled_amplifier_chains() -> StaticMatrix {
        let (triplets, rhs) = amplifier_chains(1e-3, 0.0);
        let mut matrix = StaticMatrix::from_triplets_with_options(
            rhs.len(),
            rhs.len(),
            &triplets,
            SolverOptions::default(),
        )
        .unwrap();
        solve_amplifier_chains(&mut matrix, 1e-3, 0.0);
        assert!(matrix.partial_pivots.is_none());
        matrix
    }

    /// One Newton iteration on the chains: the solution and its backward
    /// error.
    fn solve_amplifier_chains(
        matrix: &mut StaticMatrix,
        gain: Value,
        coupling: Value,
    ) -> (Vec<Value>, BackwardError) {
        let (triplets, rhs) = amplifier_chains(gain, coupling);
        matrix.clear_values();
        for (row, col, value) in triplets {
            matrix.add(row, col, value);
        }
        let mut solution = Vec::new();
        matrix.solve_newton_into(&rhs, &mut solution).unwrap();
        let error = real_backward_error(matrix, &solution, &rhs);
        (solution, error)
    }

    fn factor_entries(factors: &crate::KluSolver) -> usize {
        let (lower, upper) = factors.factor_nnz();
        lower + upper
    }

    /// Maximum partial pivots chosen in an order made for the diagonal fill
    /// the factors, so an iterate that needs other pivots is factored in an
    /// order that bounds the fill for any of them.
    #[test]
    fn a_newton_iterate_that_needs_other_pivots_is_certified_without_extra_fill() {
        let mut matrix = settled_amplifier_chains();
        let ordered = factor_entries(matrix.klu.as_ref().unwrap());

        let (_, error) = solve_amplifier_chains(&mut matrix, 300.0, 0.0);
        assert!(error.accepted(), "{error:?}");
        assert_eq!(matrix.newton_certificate_misses().count, 0);
        let (free, _) = matrix.partial_pivots.as_mut().unwrap().factors();
        let free = factor_entries(free);
        assert!(free <= ordered, "{free} entries against {ordered}");

        let mut repivoted = crate::KluSolver::new();
        repivoted
            .analyze(matrix.nrows, matrix.csc.col_ptr(), matrix.csc.row_idx())
            .unwrap();
        repivoted.factor(&matrix.values).unwrap();
        let repivoted = factor_entries(&repivoted);
        assert!(
            4 * repivoted > 5 * ordered,
            "{repivoted} entries: the ordinary order does not fill on this matrix"
        );
    }

    #[test]
    fn an_estimate_on_the_factors_answers_only_for_the_values_they_are_of() {
        let mut matrix = converter();
        let (rhs, mut estimate) = ([0.0, 1.0, -2.0, 0.5, 3.0], Vec::new());
        assert!(!matrix.estimate_on_factors(&rhs, &mut estimate));

        solve_converter(&mut matrix, 1e-3, true, 1.0);
        assert!(matrix.estimate_on_factors(&rhs, &mut estimate));
        let mut solution = Vec::new();
        matrix.solve_newton_into(&rhs, &mut solution).unwrap();
        for (estimate, solution) in estimate.iter().zip(&solution) {
            assert!((estimate - solution).abs() <= 1e-9 * solution.abs());
        }

        matrix.values[0] *= 2.0;
        assert!(!matrix.estimate_on_factors(&rhs, &mut estimate));
    }

    /// The partial-pivot factors leave out the positions that hold zeros, and
    /// must take one in as soon as it holds a value.
    #[test]
    fn a_position_that_becomes_nonzero_joins_the_partial_pivot_factors() {
        let mut matrix = settled_amplifier_chains();
        solve_amplifier_chains(&mut matrix, 300.0, 0.0);
        let partial = matrix.partial_pivots.as_mut().unwrap();
        partial.take_charge();
        let without = factor_entries(partial.factors().0);

        let (_, error) = solve_amplifier_chains(&mut matrix, 300.0, 1e-9);
        assert!(error.accepted(), "{error:?}");
        let with = factor_entries(matrix.partial_pivots.as_mut().unwrap().factors().0);
        assert!(with > without, "{with} entries against {without}");
    }

    /// 1 V feeds two links of quadrillions of siemens through 3.3 ohm, and
    /// 7.1 ohm loads them. No choice of pivots brings back what the links'
    /// rounding took from their sums, so the partial-pivot factors too divide
    /// by a remnant, and must own up to the answers that makes.
    #[test]
    fn partial_pivot_factors_report_their_wrong_answers_unsettled() {
        let answer = 7.1 / (3.3 + 7.1);
        let system = |gain: Value, link: Value, other: Value| {
            let (mut triplets, mut rhs) = amplifier_chains(gain, 0.0);
            let source = rhs.len();
            let mut conductance = |a: usize, b: usize, value: Value| {
                let (a, b) = (source + a, source + b);
                triplets.extend([(a, a, value), (b, b, value), (a, b, -value), (b, a, -value)]);
            };
            conductance(0, 1, 1.0 / 3.3);
            conductance(1, 2, other);
            conductance(2, 3, 1.0 / 432.9e3);
            conductance(3, 1, link);
            triplets.extend([
                (source + 2, source + 2, 1.0 / 7.1),
                (source, source + 4, 1.0),
                (source + 4, source, 1.0),
                // Every node's own position, for the pivots.
                (source + 4, source + 4, 0.0),
            ]);
            rhs.extend([0.0, 0.0, 0.0, 0.0, 1.0]);
            (triplets, rhs)
        };
        let (triplets, rhs) = system(1e-3, 1.0, 1.0);
        let mut matrix = StaticMatrix::from_triplets_with_options(
            rhs.len(),
            rhs.len(),
            &triplets,
            SolverOptions::default(),
        )
        .unwrap();
        let mut solution = Vec::new();
        matrix.solve_newton_into(&rhs, &mut solution).unwrap();
        let mut wrong = 0;
        for step in 0..40 {
            let link = 1e15 * 1.2_f64.powi(step);
            let other = link * (1.0 + Value::from(step) * Value::EPSILON);
            let (triplets, rhs) = system(300.0, link, other);
            matrix.clear_values();
            for (row, col, value) in triplets {
                matrix.add(row, col, value);
            }
            if let Some(partial) = matrix.partial_pivots.as_mut() {
                partial.take_charge();
            }
            let solved = matrix.solve_newton_into(&rhs, &mut solution);
            assert!(matrix.partial_pivots.is_some());
            // The first solve that loses digits has the remainders kept.
            assert_eq!(matrix.refined_from_rounded_sums(), step == 0);
            let first = rhs.len() - 4;
            let misses = |voltage: &Value| (voltage - answer).abs() > 1e-3 * answer + 1e-6;
            if step == 0 || solved.is_err() || !solution[first..first + 3].iter().any(misses) {
                continue;
            }
            wrong += 1;
            let unsettled = matrix.unsettled_correction().unwrap_or_else(|| {
                panic!("{link:e} S: {:?} passes for settled", &solution[first..])
            });
            assert!(
                (unsettled[first..first + 3].iter())
                    .zip(&solution[first..])
                    .any(|(moving, voltage)| *moving > 1e-3 * voltage.abs() + 1e-6),
                "{link:e} S: {:?} moves by {:?} only",
                &solution[first..],
                &unsettled[first..]
            );
        }
        assert!(wrong > 0, "no link left the solve wrong");
    }

    #[test]
    fn complex_stamps_keep_small_components_through_cancellation() {
        let real = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).unwrap();
        let index = real.get_index(0, 0).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        let weak = Complex64::new(0.001, -0.02);
        let large = Complex64::new(1e15, -1e12);
        for mode in 0..3 {
            matrix.clear_values();
            assert!(!matrix.has_stamp_remainder(0, 0));
            match mode {
                0 => {
                    matrix.add(0, 0, large);
                    matrix.add_real(0, 0, weak.re);
                    assert!(matrix.has_stamp_remainder(0, 0));
                    assert_eq!(matrix.stamp_remainder(0, 0), Complex64::new(weak.re, 0.));
                    assert_eq!(matrix.stamp_remainder(0, 1), Complex64::ZERO);
                    matrix.add_imag(0, 0, weak.im);
                    matrix.try_add(0, 0, -large).unwrap();
                }
                1 => {
                    matrix.try_add(0, 0, weak).unwrap();
                    matrix.stamp_direct_real(index, large.re);
                    matrix.stamp_direct_imag(index, large.im);
                    matrix.try_add_real(0, 0, -large.re).unwrap();
                    matrix.add_imag(0, 0, -large.im);
                }
                _ => {
                    matrix.add(0, 0, -large);
                    matrix.add(0, 0, weak);
                    matrix.stamp_direct_imag(index, large.im);
                    matrix.stamp_direct_real(index, large.re);
                }
            }
            assert_eq!(matrix.values[0], weak);
            let answer = matrix.solve(&[weak]).unwrap();
            assert!((answer[0] - 1.).norm() < 1e-13, "{answer:?}");
            matrix.add(0, 0, large);
        }
    }

    #[test]
    fn incremental_stamps_can_expose_a_term_hidden_before_the_first_solve() {
        let mut matrix = StaticMatrix::from_triplets(1, 1, &[(0, 0, 1e15), (0, 0, 0.001)]).unwrap();
        matrix.solve(&[1.]).unwrap();
        matrix.add(0, 0, -1e15);
        assert_eq!(matrix.solve(&[0.001]).unwrap()[0], 1.);
    }

    #[test]
    fn a_row_fold_can_expose_the_rounding_remainder_from_either_row() {
        for first in [0, 1] {
            let mut m =
                StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.), (1, 0, 0.), (1, 1, 1.)]).unwrap();
            for _ in 0..2 {
                m.clear_values();
                m.add(0, 0, 1.);
                m.add(1, 1, 1.);
                m.solve(&[1., 1.]).unwrap();
                m.clear_values();
                m.add(0, 0, 1e15);
                m.add(1, 0, -1e15);
                m.add(first, 0, 0.001);
                m.add_row_into(0, 1).unwrap();
                assert_eq!(m.values[m.get_index(1, 0).unwrap().0], 0.001);
            }
        }
    }

    #[test]
    fn cancellation_can_first_appear_after_a_well_conditioned_solve() {
        for backend in [RealSolverBackend::Klu, RealSolverBackend::Faer] {
            let mut matrix = StaticMatrix::from_triplets_with_options(
                1,
                1,
                &[(0, 0, 1.)],
                SolverOptions {
                    real_backend: backend,
                    ..SolverOptions::default()
                },
            )
            .unwrap();
            let index = matrix.get_index(0, 0).unwrap();
            assert_eq!(matrix.solve(&[1.]).unwrap()[0], 1.);
            // The second stamp is too small even to change the first,
            // but it is all that survives the third.
            for g in [1e15, -1e15, 1e12] {
                matrix.clear_values();
                matrix.add(0, 0, g);
                matrix.try_add(0, 0, 0.001).unwrap();
                matrix.stamp_direct(index, -g);
                let solution = matrix.solve(&[0.001]).unwrap();
                assert!(
                    (solution[0] - 1.).abs() < 1e-13,
                    "{backend:?} {g} {solution:?}"
                );
            }
        }
    }

    #[test]
    fn cancelling_stamps_retain_the_load_before_ordinary_pivots() {
        for gain in [1e12, 1e15] {
            for stamps in [
                [gain, 0.001, -gain],
                [-gain, 0.001, gain],
                [0.001, gain, -gain],
            ] {
                let mut entries = vec![(0, 2, 1.), (2, 0, 1.), (1, 1, 0.001)];
                entries.extend(stamps.map(|g| (1, 0, -g)));
                let mut m = StaticMatrix::from_triplets_with_options(
                    3,
                    3,
                    &entries,
                    SolverOptions::default(),
                )
                .unwrap();
                for pass in 0..3 {
                    if pass != 0 {
                        m.clear_values();
                        for &(row, col, stamp) in &entries {
                            m.add(row, col, stamp);
                        }
                    }
                    let x = m.solve(&[0., 0., 1.]).unwrap();
                    assert!((x[1] - 1.).abs() < 1e-13, "{stamps:?}, pass {pass}: {x:?}");
                }
            }
        }
    }

    // A unit meter supplies the pivot where the large link has swallowed
    // the weak load. Depending on the order, the small remainder is in
    // an original entry below this pivot or in a fill entry.
    #[test]
    fn metered_link_keeps_its_load_below_the_pivot() {
        for (order, link, load) in [
            ([0, 1, 2, 3, 4, 5, 6, 7], 1e11, 1e-5),
            ([4, 3, 2, 1, 0, 5, 7, 6], 1e7, 1e-11),
        ] {
            let [source, a, b, c, d, drive, left, right] = order;
            let mut entries = vec![(d, d, 0.0)];
            for (x, y, g) in [(source, a, load), (b, c, link)] {
                entries.extend([(x, x, g), (x, y, -g), (y, x, -g), (y, y, g)]);
            }
            for (branch, node) in [(drive, source), (left, a), (right, c)] {
                entries.extend([
                    (branch, branch, 0.0),
                    (branch, node, 1.0),
                    (node, branch, 1.0),
                ]);
            }
            for (branch, node) in [(left, b), (right, d)] {
                entries.extend([(branch, node, -1.0), (node, branch, -1.0)]);
            }
            let mut m = StaticMatrix::from_triplets(8, 8, &entries).unwrap();
            m.extend_unsettled_solves();
            let mut rhs = [0.0; 8];
            rhs[drive] = 1.0;
            for (step, scale) in [2.0, 3.0, 3.0].into_iter().enumerate() {
                m.clear_values();
                for &(row, col, value) in &entries {
                    m.add(row, col, value);
                }
                m.add(d, d, scale * load);
                let mut x = Vec::new();
                m.solve_newton_into(&rhs, &mut x).unwrap();
                let expected = 1.0 / (1.0 + scale * (1.0 + load / link));
                assert!((x[d] - expected).abs() < 1e-10, "{order:?}: {x:?}");
                for current in [-x[drive], x[left], x[right]] {
                    assert!((current / load - (1.0 - expected)).abs() < 1e-10, "{x:?}");
                }
                if step == 1 {
                    let checkpoint = m.capture_solver_checkpoint().unwrap();
                    m.restore_solver_checkpoint(&checkpoint).unwrap();
                }
            }
        }
    }

    /// The smallest numbers lie a fixed step apart, so the corrections of an
    /// answer among them do not shrink. It has settled all the same, and it
    /// must not end the refinement of an answer beside it that needs one.
    #[test]
    fn an_answer_among_the_smallest_numbers_settles() {
        // Two milliohm links whose loads cancellation hides from the pivots.
        let (link, load) = (1e3, 1e-10);
        let mut entries = Vec::new();
        for first in [0, 2] {
            for node in 0..2 {
                entries.push((first + node, first + node, link));
                entries.push((first + node, first + 1 - node, -link));
                entries.push((first + node, first + node, load));
            }
        }
        for step in 1..200 {
            let current = 1e-3 * load;
            let rhs = [0.0, Value::from(step) * 5e-324, 0.0, current];
            let mut matrix = StaticMatrix::from_triplets(4, 4, &entries).unwrap();
            let mut solution = Vec::new();
            // The first solve that loses digits has the remainders kept.
            for _ in 0..2 {
                matrix.clear_values();
                for &(row, col, value) in &entries {
                    matrix.add(row, col, value);
                }
                matrix.solve_newton_into(&rhs, &mut solution).unwrap();
            }
            assert_eq!(matrix.unsettled_correction(), None, "{rhs:?}: {solution:?}");
            let expected = current / (2.0 * load);
            assert!(
                (solution[2] - expected).abs() <= 1e-9 * expected,
                "{rhs:?}: {solution:?} beside {expected}"
            );
        }
    }

    /// A checkpoint does not record the partial-pivot factors, so closing the
    /// Newton solve must leave nothing of them behind.
    #[test]
    fn a_restored_matrix_solves_like_the_one_that_closed_its_newton_solve() {
        let mut matrix = settled_amplifier_chains();
        solve_amplifier_chains(&mut matrix, 300.0, 0.0);
        assert!(matrix.partial_pivots.is_some());
        matrix.close_newton_solve();
        let mut restored = matrix.clone_structure();
        restored
            .restore_solver_checkpoint(&matrix.capture_solver_checkpoint().unwrap())
            .unwrap();

        for gain in [303.0, 270.0, 1e-3] {
            let (continued, _) = solve_amplifier_chains(&mut matrix, gain, 0.0);
            let (resumed, _) = solve_amplifier_chains(&mut restored, gain, 0.0);
            let bits = |solution: &[Value]| -> Vec<u64> {
                solution.iter().map(|value| value.to_bits()).collect()
            };
            assert_eq!(bits(&continued), bits(&resumed), "gain {gain}");
        }
    }

    /// Identity rows and a trailing block `[[1, 1], [1, 1]]`, whose second
    /// Circuit LU pivot is exactly zero.
    fn numerically_singular_matrix(order: usize) -> StaticMatrix {
        let mut triplets: Vec<(usize, usize, Value)> =
            (0..order - 2).map(|i| (i, i, 1.0)).collect();
        let (a, b) = (order - 2, order - 1);
        triplets.extend([(a, a, 1.0), (b, a, 1.0), (a, b, 1.0), (b, b, 1.0)]);
        StaticMatrix::from_triplets_with_options(order, order, &triplets, SolverOptions::default())
            .unwrap()
    }

    /// A large Newton iterate that Circuit LU finds numerically singular
    /// fails, as ngspice's and Spectre's do, and the next continuation aid
    /// takes over; it is not factored again by faer. A linear solve, and a
    /// Newton solve of a smaller system, still consult faer.
    #[test]
    fn a_large_newton_solve_fails_a_numerically_singular_iterate_without_faer() {
        let limit = StaticMatrix::NEWTON_GENERAL_LU_FALLBACK_MAX_ORDER;
        for (order, newton, faer_consulted) in [
            (limit + 1, true, false),
            (limit + 1, false, true),
            (limit, true, true),
        ] {
            let mut matrix = numerically_singular_matrix(order);
            let mut rhs = vec![1.0; order];
            rhs[order - 1] = 2.0;
            let mut solution = Vec::new();
            let result = if newton {
                matrix.solve_newton_into(&rhs, &mut solution)
            } else {
                matrix.solve_into(&rhs, &mut solution)
            };
            assert!(
                matches!(result, Err(SolverError::SingularMatrix)),
                "order {order}, newton {newton}: {result:?}"
            );
            assert_eq!(
                matrix.lu.is_some(),
                faer_consulted,
                "order {order}, newton {newton}"
            );
        }
    }

    fn amesos_klu_options() -> SolverOptions {
        SolverOptions {
            real_backend: RealSolverBackend::Klu,
            numeric_factorization: NumericFactorizationPolicy::FreshPivotSelection,
            factorization_division: DivisionPolicy::DirectDivision,
            diagonal_solve: DivisionPolicy::DirectDivision,
            circuit_lu_orientation: CircuitLuOrientation::AmesosRowCrs,
            circuit_lu_row_scaling: CircuitLuRowScaling::Disabled,
            circuit_lu_robustness: CircuitLuRobustness::BackendFaithful,
            ..SolverOptions::default()
        }
    }

    #[test]
    fn amesos_row_crs_orientation_matches_transposed_factor_and_inverted_solves() {
        // Nonsymmetric in both structure and values. Amesos_Klu presents
        // Epetra's row CRS arrays to KLU as CSC, so the numeric object is for
        // A^T and an ordinary A solve uses KLU's transpose solve.
        let triplets = [
            (0, 0, 3.0),
            (1, 0, 5.0),
            (0, 1, 1.0),
            (1, 1, 2.0),
            (1, 2, 7.0),
            (2, 2, 11.0),
        ];
        let rhs = [13.0, 17.0, 19.0];
        let mut matrix =
            StaticMatrix::from_triplets_with_options(3, 3, &triplets, amesos_klu_options())
                .expect("build Amesos-orientation probe");

        let transpose_col_ptr = matrix.residual_layout.row_ptr.clone();
        let transpose_row_idx = matrix.residual_layout.col_idx.clone();
        let transpose_values = matrix
            .residual_layout
            .csc_idx
            .iter()
            .map(|&source| matrix.values[source])
            .collect::<Vec<_>>();
        let mut reference = crate::KluSolver::new();
        reference.set_direct_factorization_division(true);
        reference.set_direct_diagonal_division(true);
        reference.set_row_scaling_enabled(false);
        reference.set_growth_retry_enabled(false);
        reference
            .analyze(3, &transpose_col_ptr, &transpose_row_idx)
            .expect("analyze explicit A^T reference");
        reference
            .factor(&transpose_values)
            .expect("factor explicit A^T reference");

        let mut expected_normal = Vec::new();
        reference
            .solve_transpose(&rhs, &mut expected_normal)
            .expect("reference A solve through factors of A^T");
        let mut actual_normal = Vec::new();
        matrix
            .solve_into(&rhs, &mut actual_normal)
            .expect("Amesos-oriented normal solve");
        assert_eq!(
            actual_normal
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>(),
            expected_normal
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>()
        );

        let mut expected_transpose = Vec::new();
        reference
            .solve(&rhs, &mut expected_transpose)
            .expect("reference transpose solve through factors of A^T");
        let mut actual_transpose = Vec::new();
        matrix
            .solve_transpose_into_with_factorization(
                &rhs,
                &mut actual_transpose,
                FactorizationRequest::ReuseExisting,
            )
            .expect("Amesos-oriented transpose solve");
        assert_eq!(
            actual_transpose
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>(),
            expected_transpose
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>()
        );

        let batch_rhs = [13.0, 17.0, 19.0, 5.0, 23.0, 29.0];
        let mut expected_batch = Vec::new();
        reference
            .solve_many_transpose(&batch_rhs, 2, &mut expected_batch)
            .expect("reference batched A solve through factors of A^T");
        let mut actual_batch = Vec::new();
        matrix
            .solve_many_into_with_factorization(
                &batch_rhs,
                2,
                &mut actual_batch,
                FactorizationRequest::ReuseExisting,
            )
            .expect("Amesos-oriented batched normal solve");
        assert_eq!(
            actual_batch.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            expected_batch
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>()
        );

        let mut native_options = amesos_klu_options();
        native_options.circuit_lu_orientation = CircuitLuOrientation::Native;
        let mut native =
            StaticMatrix::from_triplets_with_options(3, 3, &triplets, native_options).unwrap();
        let mut native_solution = Vec::new();
        native.solve_into(&rhs, &mut native_solution).unwrap();
        assert!(
            native_solution
                .iter()
                .zip(&actual_normal)
                .any(|(native, amesos)| native.to_bits() != amesos.to_bits()),
            "the nonsymmetric probe must distinguish factor(A) from the Amesos factor(A^T) path"
        );
    }

    /// SuiteSparse KLU, which Xyce runs through Amesos, keeps a diagonal
    /// pivot that is at least 1e-3 of its column and never checks the element
    /// growth that choice causes. This matrix is well conditioned (2-norm
    /// condition 9.3): 2e-3 on the diagonal, -1 below it and a last column of
    /// ones. Each kept 2e-3 pivot multiplies the last column by about 500, so
    /// the threshold factor carries a growth of 1.6e16, and the faithful solve
    /// of `W x = W * ones` came back 3.6 away from all ones. A ring of
    /// BSIM-CMG inverters (cmg_ring31) gave its Xyce-dialect Newton systems
    /// the same growth along the ring. A faithful factor whose growth passes
    /// 1/sqrt(eps) refactors once with maximum partial pivots.
    #[test]
    fn a_backend_faithful_factor_with_damaging_growth_refactors_with_partial_pivots() {
        const N: usize = 7;
        let mut col_ptr = vec![0];
        let mut row_idx = Vec::new();
        let mut values = Vec::new();
        for col in 0..N {
            let last = col + 1 == N;
            for row in if last { 0..N } else { col..N } {
                row_idx.push(row);
                values.push(if last {
                    1.0
                } else if row == col {
                    2.0e-3
                } else {
                    -1.0
                });
            }
            col_ptr.push(row_idx.len());
        }

        let mut threshold = crate::KluSolver::new();
        threshold.set_growth_retry_enabled(false);
        threshold.set_row_scaling_enabled(false);
        threshold.analyze(N, &col_ptr, &row_idx).unwrap();
        threshold.factor(&values).unwrap();
        let growth = threshold.diagnostics().reciprocal_pivot_growth;
        assert!(
            growth < f64::EPSILON.sqrt(),
            "threshold pivots alone must show damaging growth, reciprocal {growth:e}"
        );

        // Amesos factors the transpose of the matrix it is handed, so the
        // transpose of W puts W itself in the factor.
        let mut transposed = Vec::new();
        let mut rhs = [0.0; N];
        for col in 0..N {
            for entry in col_ptr[col]..col_ptr[col + 1] {
                transposed.push((col, row_idx[entry], values[entry]));
                rhs[col] += values[entry];
            }
        }
        let mut matrix =
            StaticMatrix::from_triplets_with_options(N, N, &transposed, amesos_klu_options())
                .unwrap();
        let mut solution = Vec::new();
        matrix.solve_newton_into(&rhs, &mut solution).unwrap();

        let error = solution
            .iter()
            .map(|value| (value - 1.0).abs())
            .fold(0.0, f64::max);
        assert!(error <= 1.0e-12, "{solution:?}");
        assert_eq!(matrix.klu.as_ref().unwrap().full_factorization_count(), 2);
    }

    #[test]
    fn fresh_policy_factors_each_ordinary_call_and_explicit_reuse_does_not() {
        let options = SolverOptions {
            real_backend: RealSolverBackend::Klu,
            numeric_factorization: NumericFactorizationPolicy::FreshPivotSelection,
            circuit_lu_row_scaling: CircuitLuRowScaling::Disabled,
            circuit_lu_robustness: CircuitLuRobustness::BackendFaithful,
            ..SolverOptions::default()
        };
        let mut matrix = StaticMatrix::from_triplets_with_options(
            2,
            2,
            &[(0, 0, 3.0), (1, 0, 5.0), (0, 1, 1.0), (1, 1, 2.0)],
            options,
        )
        .unwrap();
        let rhs = [7.0, 11.0];
        let mut first = Vec::new();
        matrix.solve_into(&rhs, &mut first).unwrap();
        assert_eq!(matrix.klu.as_ref().unwrap().full_factorization_count(), 1);

        let mut second = Vec::new();
        matrix.solve_into(&rhs, &mut second).unwrap();
        assert_eq!(
            matrix.klu.as_ref().unwrap().full_factorization_count(),
            2,
            "FreshPivotSelection must honor an ordinary numeric-solve request even for identical values"
        );
        assert_eq!(
            first.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            second.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );

        let mut reused = Vec::new();
        matrix
            .solve_into_with_factorization(&rhs, &mut reused, FactorizationRequest::ReuseExisting)
            .unwrap();
        assert_eq!(matrix.klu.as_ref().unwrap().full_factorization_count(), 2);
        assert_eq!(
            second.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            reused.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
    }

    /// The Newton system of a PSP102 transistor biased at Vg = -1 V, as the
    /// Xyce dialect assembles it. Row 5 is the noise node NOI2 (`V = 0`) and
    /// row 4 the noise node NOI, whose `V(NOI)/mig` conductance is 1.4e16 S
    /// beside a 1.1e24 coupling to NOI2. Both right-hand sides are zero, so
    /// both unknowns are exactly zero. Circuit LU's pivots left one rounding
    /// unit in V(NOI), 2^-53, which the 1.4e16 S conductance turned into a
    /// 1.55 A residual the Xyce-dialect test never passes. The pattern is
    /// the one the circuit stores, zeros included, because Circuit LU orders
    /// by it: the device stamps every pair of its 16 nodes, and each grounded
    /// source adds its branch column, row and diagonal.
    #[test]
    fn a_backend_faithful_solve_zeroes_the_unknowns_homogeneous_rows_prove_zero() {
        let values = [
            (0, 0, 0.0036079408617953287),
            (2, 0, -1.0000029514121554e-15),
            (10, 0, -0.0036079408617933286),
            (16, 0, 1.0),
            (1, 1, 1.0e-15),
            (15, 1, 1.0),
            (17, 1, 1.0),
            (0, 2, -1.0000135379975993e-15),
            (2, 2, 0.003554343019984023),
            (9, 2, -0.0035543430199820227),
            (18, 2, 1.0),
            (3, 3, 1.0e-15),
            (11, 3, 1.0),
            (19, 3, 1.0),
            (4, 4, 1.396423761350985e+16),
            (0, 5, 334085.1885375169),
            (2, 5, -334085.1885375169),
            (4, 5, -1.148642452266762e+24),
            (5, 5, 1.0),
            (0, 6, 8.791906057398293e-21),
            (2, 6, -8.791906057398293e-21),
            (15, 6, -1.0),
            (0, 7, 1.7946793864159547e-21),
            (2, 7, -1.7946793864159547e-21),
            (13, 7, -1.0),
            (11, 8, -1.0),
            (12, 8, -1.0),
            (13, 8, 1.0),
            (14, 8, 1.0),
            (2, 9, -0.0035543430199820227),
            (9, 9, 0.0035543430199820227),
            (14, 9, -1.0),
            (0, 10, -0.0036079408617933286),
            (10, 10, 0.0036079408617933286),
            (12, 10, 1.0),
            (3, 11, 1.0),
            (8, 11, -1.0),
            (8, 12, -1.0),
            (10, 12, 1.0),
            (7, 13, -1.0),
            (8, 13, 1.0),
            (8, 14, 1.0),
            (9, 14, -1.0),
            (1, 15, 1.0),
            (6, 15, -1.0),
            (0, 16, 1.0),
            (1, 17, 1.0),
            (2, 18, 1.0),
            (3, 19, 1.0),
        ];
        let mut triplets: Vec<(usize, usize, Value)> = (0..16)
            .flat_map(|row| (0..16).map(move |col| (row, col, 0.0)))
            .collect();
        for terminal in 0..4 {
            let branch = 16 + terminal;
            triplets.extend([
                (terminal, branch, 0.0),
                (branch, terminal, 0.0),
                (branch, branch, 0.0),
            ]);
        }
        triplets.extend(values);
        let rhs = [
            0.00039369669209258487,
            0.0,
            0.00033875547482116377,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            -0.00033875547482116377,
            -0.00039369669209258487,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            0.05,
            -1.0,
            0.0,
            -1.0,
        ];
        let mut matrix =
            StaticMatrix::from_triplets_with_options(20, 20, &triplets, amesos_klu_options())
                .expect("build the PSP102 Newton system");
        let mut solution = Vec::new();
        matrix
            .solve_into(&rhs, &mut solution)
            .expect("backend-faithful solve");
        let mut block = Vec::new();
        matrix
            .solve_many_into(&[rhs, rhs].concat(), 2, &mut block)
            .expect("backend-faithful two-column solve");
        let solves = [
            ("one column", &solution[..]),
            ("first of two", &block[..20]),
            ("second of two", &block[20..]),
        ];
        let remnants: Vec<String> = solves
            .iter()
            .filter(|(_, x)| x[4].to_bits() != 0 || x[5].to_bits() != 0)
            .map(|(label, x)| format!("{label}: V(NOI) = {:e}, V(NOI2) = {:e}", x[4], x[5]))
            .collect();
        assert!(remnants.is_empty(), "{remnants:?}");
        for (label, x) in solves {
            assert!((x[0] - 0.05).abs() <= 1e-15, "{label}: V(D) = {}", x[0]);
        }
    }

    #[test]
    fn backend_faithful_refactor_does_not_escalate_pivot_growth() {
        let mut backend = crate::KluSolver::new();
        backend.set_growth_retry_enabled(false);
        backend.analyze(2, &[0, 2, 4], &[0, 1, 0, 1]).unwrap();
        backend.factor(&[1.0, 1.0, 1.0, 2.0]).unwrap();
        assert_eq!(backend.full_factorization_count(), 1);

        let changed = [1.0e-20, 1.0, 1.0, 1.0e-20];
        assert!(matches!(
            apply_klu_numeric_action(
                &mut backend,
                &changed,
                KluNumericAction::Refactor,
                CircuitLuRobustness::BackendFaithful,
                false,
            ),
            Err(SolverError::PivotGrowth)
        ));
        assert_eq!(
            backend.full_factorization_count(),
            1,
            "BackendFaithful must return the refactor failure without a hidden full factor"
        );

        apply_klu_numeric_action(
            &mut backend,
            &changed,
            KluNumericAction::Refactor,
            CircuitLuRobustness::Enhanced,
            false,
        )
        .unwrap();
        assert_eq!(backend.full_factorization_count(), 2);
    }

    #[test]
    fn a_refactor_that_overflows_under_its_reused_pivots_re_pivots() {
        let mut backend = crate::KluSolver::new();
        backend.analyze(2, &[0, 2, 4], &[0, 1, 0, 1]).unwrap();
        backend.factor(&[1.0, 1.0, 1.0, 2.0]).unwrap();
        assert_eq!(backend.full_factorization_count(), 1);

        // The diagonal pivot of the first column is still nonzero, so a
        // Newton solve keeps it, but its multiplier 1e200 / 1e-200 overflows
        // the second column's elimination.
        let changed = [1.0e-200, 1.0e200, 1.0e200, 1.0];
        assert!(matches!(
            apply_klu_numeric_action(
                &mut backend,
                &changed,
                KluNumericAction::Refactor,
                CircuitLuRobustness::BackendFaithful,
                true,
            ),
            Err(SolverError::Overflow)
        ));
        assert_eq!(backend.full_factorization_count(), 1);

        backend.factor(&[1.0, 1.0, 1.0, 2.0]).unwrap();
        apply_klu_numeric_action(
            &mut backend,
            &changed,
            KluNumericAction::Refactor,
            CircuitLuRobustness::Enhanced,
            true,
        )
        .expect("an overflowing refactor re-pivots instead of handing the solve to faer");
        assert_eq!(backend.full_factorization_count(), 3);
        // A x = b for x = (1, 1): a fresh pivot search factors it accurately.
        let mut solution = Vec::new();
        backend.solve(&[1.0e200, 1.0e200], &mut solution).unwrap();
        assert!(
            solution.iter().all(|x| (x - 1.0).abs() <= 1.0e-12),
            "{solution:?}"
        );
    }

    /// Refines the solve of `I*x = (1, 0)` with factors of `diag(pivot, 1)`;
    /// returns the steps kept, the last correction, the solution before and
    /// after, and how far each unknown was still moving.
    fn refine_identity_solve_with_factors_of(
        pivot: Value,
    ) -> (usize, Value, Vec<Value>, Vec<Value>, Vec<Value>) {
        let csc = SymbolicSparseColMat::new_checked(2, 2, vec![0, 1, 2], None, vec![0, 1]);
        let layout = ResidualLayout::from_csc(&csc);
        let mut backend = crate::KluSolver::new();
        backend.analyze(2, &[0, 1, 2], &[0, 1]).unwrap();
        backend.factor(&[pivot, 1.0]).unwrap();
        let rhs = [1.0, 0.0];
        let mut solution = Vec::new();
        backend.solve(&rhs, &mut solution).unwrap();
        let unrefined = solution.clone();
        let (mut residual, mut correction) = (Vec::new(), Vec::new());
        let (mut previous, mut scale) = (Vec::new(), Vec::new());
        let mut unsettled = Vec::new();
        let (steps, last) = refine_cancelled_solution(
            &mut backend,
            RealSolveOp::Normal,
            &csc,
            &layout,
            &[1.0, 1.0],
            &[0.0, 0.0],
            &rhs,
            &mut solution,
            &mut residual,
            &mut correction,
            &mut previous,
            &mut scale,
            &mut unsettled,
            RealSolveOp::Normal,
        );
        (steps, last, unrefined, solution, unsettled)
    }

    #[test]
    fn refinement_converges_with_factors_fit_for_the_system() {
        let (steps, last, _, solution, unsettled) = refine_identity_solve_with_factors_of(0.99);
        assert!(steps >= 2, "{steps} steps");
        assert!(last <= 1.0e-12, "last correction {last:e}");
        assert!((solution[0] - 1.0).abs() <= Value::EPSILON, "{solution:?}");
        assert_eq!(solution[1], 0.0);
        assert!(
            unsettled.iter().all(|moving| *moving <= 1.0e-12),
            "{unsettled:?}"
        );
    }

    /// Factors of `diag(0.3, 1)` triple the error of `I*x = (1, 0)` at every
    /// step. Each correction swamps the entry it lands on, so the ratio test
    /// alone kept two steps: x = 13.7 with residual 12.7, where the unrefined
    /// x = 3.33 leaves 2.33. The first step raises the residual to 5.44. The
    /// answer left standing is 233% off, and the undone step says so.
    #[test]
    fn refinement_keeps_no_step_that_raises_the_stamped_residual() {
        let (steps, last, unrefined, solution, unsettled) =
            refine_identity_solve_with_factors_of(0.3);
        assert_eq!((steps, last), (0, Value::INFINITY));
        assert_eq!(solution, unrefined);
        assert!((unrefined[0] - 1.0 / 0.3).abs() <= 1.0e-15, "{unrefined:?}");
        assert!(unsettled[0] >= (solution[0] - 1.0).abs(), "{unsettled:?}");
    }

    #[test]
    fn faer_equilibration_rejects_zero_and_nonfinite_numeric_systems() {
        let mut zero_column =
            StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 0.0)]).unwrap();
        assert!(matches!(
            zero_column.solve_faer(&[1.0, 0.0]),
            Err(SolverError::SingularMatrix)
        ));
        let mut zero_row = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 0.0), (0, 1, 0.0), (1, 0, 1.0), (1, 1, 1.0)],
        )
        .unwrap();
        assert!(matches!(
            zero_row.solve_faer(&[0.0, 2.0]),
            Err(SolverError::SingularMatrix)
        ));

        let mut nonfinite = StaticMatrix::from_triplets(2, 2, &[(0, 0, 0.0), (1, 1, 1.0)]).unwrap();
        nonfinite.add(0, 0, Value::NAN);
        assert!(matches!(
            nonfinite.solve_faer(&[0.0, 1.0]),
            Err(SolverError::Overflow)
        ));
        let mut finite = StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 1.0)]).unwrap();
        assert!(matches!(
            finite.solve_faer(&[Value::INFINITY, 1.0]),
            Err(SolverError::Overflow)
        ));
    }

    #[test]
    fn faer_equilibration_keeps_extreme_finite_scales_finite() {
        let mut matrix =
            StaticMatrix::from_triplets(2, 2, &[(0, 0, Value::MIN_POSITIVE), (1, 1, Value::MAX)])
                .unwrap();

        let solution = matrix
            .solve_faer(&[Value::MIN_POSITIVE, Value::MAX])
            .unwrap();

        assert_relative_solution(&solution, &[1.0, 1.0]);
    }

    #[test]
    fn static_matrix_missing_stamp_returns_solver_error() {
        let mut matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 1.0)]).unwrap();

        matrix.add(0, 1, 2.0);
        let message = matrix.solve(&[1.0, 1.0]).unwrap_err().to_string();

        assert!(
            message.contains("missing matrix position")
                && message.contains("StaticMatrix::add")
                && message.contains("(0, 1)"),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn static_matrix_singular_solve_rejects_non_finite_solution() {
        let mut matrix = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 0.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)],
        )
        .unwrap();

        matrix.add(0, 0, 1.0);
        matrix.add(0, 1, 1.0);
        matrix.add(1, 0, 2.0);
        matrix.add(1, 1, 2.0);

        let err = matrix.solve(&[1.0, 2.0]).unwrap_err();

        assert!(matches!(err, SolverError::SingularMatrix));
    }

    #[test]
    fn complex_matrix_missing_stamp_returns_solver_error() {
        let real = StaticMatrix::from_triplets(2, 2, &[(0, 0, 1.0), (1, 1, 1.0)]).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);

        matrix.add_real(0, 1, 2.0);
        let message = matrix
            .solve(&[Complex64::new(1.0, 0.0), Complex64::new(1.0, 0.0)])
            .unwrap_err()
            .to_string();

        assert!(
            message.contains("missing matrix position")
                && message.contains("ComplexMatrix::add_real")
                && message.contains("(0, 1)"),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn explicit_real_backend_policy_produces_accepted_solutions() {
        let triplets = [(0, 0, 4.0), (0, 1, 1.0), (1, 0, 2.0), (1, 1, 3.0)];
        let rhs = [6.0, 8.0];
        for real_backend in [
            RealSolverBackend::Auto,
            RealSolverBackend::Klu,
            RealSolverBackend::Faer,
        ] {
            let mut matrix = StaticMatrix::from_triplets_with_options(
                2,
                2,
                &triplets,
                SolverOptions {
                    real_backend,
                    ..SolverOptions::default()
                },
            )
            .unwrap();
            assert_eq!(matrix.solver_options().real_backend, real_backend);
            assert_relative_solution(&matrix.solve(&rhs).unwrap(), &[1.0, 2.0]);
        }
    }

    #[test]
    fn real_transpose_solve_is_accepted_by_both_backends() {
        let triplets = [
            (0, 0, 4.0),
            (0, 1, -1.0),
            (1, 0, 2.0),
            (1, 1, 5.0),
            (1, 2, 0.75),
            (2, 1, -0.5),
            (2, 2, 3.0),
        ];
        let expected = [0.25, -1.0, 2.0];
        let rhs = [
            4.0 * expected[0] + 2.0 * expected[1],
            -expected[0] + 5.0 * expected[1] - 0.5 * expected[2],
            0.75 * expected[1] + 3.0 * expected[2],
        ];
        for real_backend in [
            RealSolverBackend::Auto,
            RealSolverBackend::Klu,
            RealSolverBackend::Faer,
        ] {
            let mut matrix = StaticMatrix::from_triplets_with_options(
                3,
                3,
                &triplets,
                SolverOptions {
                    real_backend,
                    ..SolverOptions::default()
                },
            )
            .unwrap();
            let actual = matrix.solve_transpose(&rhs).unwrap();
            assert_relative_solution(&actual, &expected);
        }
    }

    #[test]
    fn block_backward_error_check_matches_each_column_on_its_own() {
        let matrix = StaticMatrix::from_triplets(
            3,
            3,
            &[
                (0, 0, 4.0),
                (0, 1, 1.0),
                (1, 0, 2.0),
                (1, 1, 3.0),
                (1, 2, 1.0),
                (2, 1, 1.0),
                (2, 2, 5.0),
            ],
        )
        .unwrap();
        // Accepted, rejected, an overflowing term, an overflowing sum of
        // finite terms, and a right-hand side that is not finite.
        let solution = [
            1.0,
            2.0,
            3.0,
            1.0 + 1.0e-6,
            2.0,
            3.0,
            1.0e308,
            2.0,
            3.0,
            4.0e307,
            1.7e308,
            3.0,
            1.0,
            2.0,
            3.0,
        ];
        for (operation, exact) in [
            (RealSolveOp::Normal, [6.0, 11.0, 17.0]),
            (RealSolveOp::Transpose, [8.0, 10.0, 17.0]),
        ] {
            let mut rhs = exact.repeat(5);
            rhs[12] = Value::NAN;
            let (mut interleaved, mut sums, mut ratios) = (Vec::new(), Vec::new(), Vec::new());
            fast_componentwise_acceptance_block(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &solution,
                &rhs,
                5,
                &mut interleaved,
                &mut sums,
                &mut ratios,
                operation,
            );
            let (mut residual, mut denominator, mut row_nnz) = (Vec::new(), Vec::new(), Vec::new());
            let mut accepted = Vec::new();
            for (column, &ratio) in ratios.iter().enumerate() {
                let span = column * 3..column * 3 + 3;
                match fast_componentwise_backward_error(
                    None,
                    &matrix.csc,
                    Some(&matrix.residual_layout),
                    &matrix.values,
                    &solution[span.clone()],
                    &rhs[span],
                    None,
                    &mut residual,
                    &mut denominator,
                    &mut row_nnz,
                    operation,
                ) {
                    Ok(error) => assert_eq!(
                        ratio.to_bits(),
                        error.acceptance_ratio.to_bits(),
                        "{operation:?} column {column}"
                    ),
                    Err(SolverError::Overflow) => {
                        assert_eq!(ratio, Value::INFINITY, "{operation:?} column {column}")
                    }
                    Err(error) => panic!("{operation:?} column {column}: {error:?}"),
                }
                accepted.push(ratio_accepted(ratio));
            }
            assert_eq!(
                accepted,
                [true, false, false, false, false],
                "{operation:?}"
            );
        }
    }

    /// The bound that spares a small system its certificate vouches only for
    /// what the certificate accepts, near the edge and at either end of the
    /// range too, and vouches for every solve that is good to a few units.
    #[test]
    fn a_plainly_accepted_system_is_one_the_certificate_accepts() {
        // Rows of no, one, two and three nonzeros; the first is a stored zero.
        let pattern = [
            (0, 0, 0.0),
            (1, 1, 1.0),
            (2, 1, 1.0),
            (2, 2, -1.0),
            (3, 0, 1.0),
            (3, 2, 1.0),
            (3, 3, 1.0),
        ];
        let matrix = StaticMatrix::from_triplets(4, 4, &pattern).unwrap();
        let judge = |solution: &[Value], rhs: &[Value]| {
            let plainly = NormalRows {
                layout: &matrix.residual_layout,
                values: &matrix.values,
                solution,
                rhs,
                denominator_floor: None,
            }
            .plainly_accepted();
            let certified = fast_componentwise_backward_error(
                None,
                &matrix.csc,
                Some(&matrix.residual_layout),
                &matrix.values,
                solution,
                rhs,
                None,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new(),
                RealSolveOp::Normal,
            )
            .is_ok_and(BackwardError::accepted);
            assert!(certified || !plainly, "{solution:?} {rhs:?}");
            (plainly, certified)
        };
        let mut left_open = 0;
        for scale in [5e-324, 3e-310, 2.3e-308, 1e-290, 1.0, 1e300, 5e307] {
            let solution = [0.25, 3.0, 0.5, 2.0].map(|x: Value| x * scale);
            let rhs = [0.0, 3.0, 2.5, 2.75].map(|b: Value| b * scale);
            assert!(judge(&solution, &rhs).1);
            for row in 0..4 {
                for units in -600_i32..=600 {
                    let mut rhs = rhs;
                    rhs[row] += rhs[row] * Value::from(units) * Value::EPSILON;
                    let (plainly, certified) = judge(&solution, &rhs);
                    left_open += u32::from(certified && !plainly);
                    if scale == 1.0 && units.abs() <= 50 {
                        assert!(plainly, "row {row}, {units} units");
                    }
                }
            }
        }
        assert!(left_open > 0, "the sweep never reached the bound's edge");
        for odd in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY, 1.7e308] {
            assert!(!judge(&[0.25, odd, 0.5, 2.0], &[0.0, 3.0, 2.5, 2.75]).0);
            assert!(!judge(&[0.25, 3.0, 0.5, 2.0], &[0.0, odd, 2.5, 2.75]).0);
            assert!(!judge(&[0.25, 3.0, 0.5, 2.0], &[odd, 3.0, 2.5, 2.75]).0);
        }
    }

    #[test]
    fn scalar_solve_after_a_block_in_the_other_orientation() {
        let a = [(0, 0, 4.0), (0, 1, 1.0), (1, 0, 2.0), (1, 1, 3.0)];
        let options = SolverOptions {
            real_backend: RealSolverBackend::Faer,
            ..SolverOptions::default()
        };
        let mut block = Vec::new();
        for transpose in [false, true] {
            let mut matrix = StaticMatrix::from_triplets_with_options(2, 2, &a, options).unwrap();
            let scalar = if transpose {
                matrix
                    .solve_many_transpose_into(&[8.0, 7.0, 1.0, 1.0], 2, &mut block)
                    .unwrap();
                matrix.solve(&[6.0, 8.0]).unwrap()
            } else {
                matrix
                    .solve_many_into(&[6.0, 8.0, 1.0, 1.0], 2, &mut block)
                    .unwrap();
                matrix.solve_transpose(&[8.0, 7.0]).unwrap()
            };
            assert_relative_solution(&scalar, &[1.0, 2.0]);
        }
    }

    #[test]
    fn real_batched_solve_matches_scalar_solves_for_every_policy() {
        let triplets = [(0, 0, 4.0), (0, 1, 1.0), (1, 0, 2.0), (1, 1, 3.0)];
        let rhs = [6.0, 8.0, 12.0, 16.0, -2.0, 1.0];
        for real_backend in [
            RealSolverBackend::Auto,
            RealSolverBackend::Klu,
            RealSolverBackend::Faer,
        ] {
            let mut matrix = StaticMatrix::from_triplets_with_options(
                2,
                2,
                &triplets,
                SolverOptions {
                    real_backend,
                    ..SolverOptions::default()
                },
            )
            .unwrap();
            let mut actual = Vec::new();
            matrix.solve_many_into(&rhs, 3, &mut actual).unwrap();
            for rhs_index in 0..3 {
                let expected = matrix
                    .solve(&rhs[rhs_index * 2..rhs_index * 2 + 2])
                    .unwrap();
                assert_relative_solution(&actual[rhs_index * 2..rhs_index * 2 + 2], &expected);
            }

            matrix
                .solve_many_transpose_into(&rhs, 3, &mut actual)
                .unwrap();
            for rhs_index in 0..3 {
                let expected = matrix
                    .solve_transpose(&rhs[rhs_index * 2..rhs_index * 2 + 2])
                    .unwrap();
                assert_relative_solution(&actual[rhs_index * 2..rhs_index * 2 + 2], &expected);
            }
        }
    }

    #[test]
    fn sparse_lu_cache_is_replaced_for_a_same_size_different_pattern() {
        let first = StaticMatrix::from_triplets(2, 2, &[(0, 0, 2.0), (0, 1, 1.0), (1, 1, 3.0)])
            .unwrap()
            .to_sparse_col_mat();
        let second = StaticMatrix::from_triplets(2, 2, &[(0, 0, 4.0), (1, 0, -1.0), (1, 1, 2.0)])
            .unwrap()
            .to_sparse_col_mat();
        let mut solver = SparseLuSolver::new();
        assert_relative_solution(&solver.solve(&first, &[4.0, 6.0]).unwrap(), &[1.0, 2.0]);
        assert_relative_solution(&solver.solve(&second, &[4.0, 3.0]).unwrap(), &[1.0, 2.0]);

        let rectangular =
            StaticMatrix::from_triplets(2, 3, &[(0, 0, 1.0), (1, 1, 1.0), (0, 2, 1.0)])
                .unwrap()
                .to_sparse_col_mat();
        assert!(matches!(
            solver.solve(&rectangular, &[1.0, 1.0]),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    #[test]
    fn probe_values_restore_the_live_matrix_during_unwinding() {
        let mut matrix = StaticMatrix::from_triplets(2, 2, &[(0, 0, 2.0), (1, 1, 4.0)]).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            matrix.with_probe_values(|probe, rhs| {
                probe.add(0, 0, 99.0);
                rhs[0] = 42.0;
                panic!("intentional probe unwind");
            });
        }));
        assert!(result.is_err());
        assert_relative_solution(&matrix.solve(&[2.0, 8.0]).unwrap(), &[1.0, 2.0]);
    }

    #[test]
    fn solve_into_reuses_the_callers_output_allocation() {
        let triplets = [(0, 0, 4.0), (0, 1, 1.0), (1, 0, 2.0), (1, 1, 3.0)];
        for real_backend in [
            RealSolverBackend::Auto,
            RealSolverBackend::Klu,
            RealSolverBackend::Faer,
        ] {
            let mut matrix = StaticMatrix::from_triplets_with_options(
                2,
                2,
                &triplets,
                SolverOptions {
                    real_backend,
                    ..SolverOptions::default()
                },
            )
            .unwrap();
            let mut solution = Vec::new();
            matrix.solve_into(&[6.0, 8.0], &mut solution).unwrap();
            let allocation = solution.as_ptr();
            let capacity = solution.capacity();
            matrix.solve_into(&[12.0, 16.0], &mut solution).unwrap();
            assert_eq!(solution.as_ptr(), allocation);
            assert_eq!(solution.capacity(), capacity);
            assert_relative_solution(&solution, &[2.0, 4.0]);
        }
    }

    #[test]
    fn unchanged_real_matrix_reuses_numeric_factorization_cache() {
        let triplets = [(0, 0, 4.0), (0, 1, 1.0), (1, 0, 2.0), (1, 1, 3.0)];
        for real_backend in [RealSolverBackend::Klu, RealSolverBackend::Faer] {
            let mut matrix = StaticMatrix::from_triplets_with_options(
                2,
                2,
                &triplets,
                SolverOptions {
                    real_backend,
                    ..SolverOptions::default()
                },
            )
            .unwrap();
            let mut solution = Vec::new();
            matrix.solve_into(&[6.0, 8.0], &mut solution).unwrap();

            let (cache_ptr, cache_capacity) = match real_backend {
                RealSolverBackend::Klu => (
                    matrix.klu_factored_values.as_ptr(),
                    matrix.klu_factored_values.capacity(),
                ),
                RealSolverBackend::Faer => {
                    let cached = &matrix.lu.as_ref().unwrap().factored_values;
                    (cached.as_ptr(), cached.capacity())
                }
                RealSolverBackend::Auto => unreachable!(),
            };

            // Transient stamping clears and reconstructs the numeric values at
            // every Newton pass. Reconstruct the identical system here and
            // verify that only the RHS changes while cache storage is reused.
            matrix.clear_values();
            for &(row, col, value) in &triplets {
                matrix.add(row, col, value);
            }
            matrix.solve_into(&[12.0, 16.0], &mut solution).unwrap();
            assert_relative_solution(&solution, &[2.0, 4.0]);

            let (reused_ptr, reused_capacity) = match real_backend {
                RealSolverBackend::Klu => (
                    matrix.klu_factored_values.as_ptr(),
                    matrix.klu_factored_values.capacity(),
                ),
                RealSolverBackend::Faer => {
                    let cached = &matrix.lu.as_ref().unwrap().factored_values;
                    (cached.as_ptr(), cached.capacity())
                }
                RealSolverBackend::Auto => unreachable!(),
            };
            assert_eq!(reused_ptr, cache_ptr);
            assert_eq!(reused_capacity, cache_capacity);
        }
    }

    #[test]
    fn direct_stamp_tokens_are_bound_to_their_originating_pattern() {
        let first = StaticMatrix::from_triplets(2, 2, &[(0, 0, 0.0), (1, 1, 0.0)]).unwrap();
        let pattern = first.pattern_token();
        let index = first.get_index(0, 0).unwrap();
        let second_index = first.get_index(1, 1).unwrap();

        let mut unrelated = StaticMatrix::from_triplets(2, 2, &[(0, 0, 0.0), (1, 1, 0.0)]).unwrap();
        assert!(unrelated.values_mut_for_pattern(pattern).is_none());
        unrelated.stamp_direct(pattern.bind_offset(index.offset()), 1.0);
        let message = unrelated.solve(&[1.0, 1.0]).unwrap_err().to_string();
        assert!(message.contains("StaticMatrix::stamp_direct"));
        assert!(message.contains("pattern"));

        let mut clone = first.clone_structure();
        assert!(clone.values_mut_for_pattern(pattern).is_some());
        clone.stamp_direct(pattern.bind_offset(index.offset()), 2.0);
        clone.stamp_direct(clone.get_index(1, 1).unwrap(), 4.0);
        assert_relative_solution(&clone.solve(&[2.0, 4.0]).unwrap(), &[1.0, 1.0]);

        let mut complex = ComplexMatrix::from_real_structure(&first);
        complex.stamp_direct_real(index, 2.0);
        complex.stamp_direct_real(second_index, 4.0);
        let solution = complex
            .solve(&[Complex64::new(2.0, 0.0), Complex64::new(4.0, 0.0)])
            .unwrap();
        assert!((solution[0] - Complex64::new(1.0, 0.0)).norm() <= 8.0 * Value::EPSILON);
        assert!((solution[1] - Complex64::new(1.0, 0.0)).norm() <= 8.0 * Value::EPSILON);
    }

    #[test]
    fn complex_solve_equilibrates_refines_and_reuses_factorization() {
        let real = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 0.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)],
        )
        .unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        let a = [
            [Complex64::new(4.0, 1.0), Complex64::new(-1.0e-40, 0.5e-40)],
            [Complex64::new(-1.0e40, -0.25e40), Complex64::new(3.0, -0.5)],
        ];
        for (row, row_values) in a.iter().enumerate() {
            for (col, &value) in row_values.iter().enumerate() {
                matrix.add(row, col, value);
            }
        }

        let mut actual = Vec::new();
        let mut allocation = None;
        for expected in [
            [
                Complex64::new(1.0e-20, 0.5e-20),
                Complex64::new(2.0e20, -1.0e20),
            ],
            [
                Complex64::new(-2.0e-20, 1.0e-20),
                Complex64::new(0.5e20, 0.75e20),
            ],
        ] {
            let rhs = [
                a[0][0] * expected[0] + a[0][1] * expected[1],
                a[1][0] * expected[0] + a[1][1] * expected[1],
            ];
            matrix.solve_into(&rhs, &mut actual).unwrap();
            matrix
                .certify_solution(&actual, &rhs)
                .expect("the solved complex system remains certified");
            let mut perturbed = actual.clone();
            perturbed[0] += Complex64::new(1.0e-6, 0.0);
            assert!(matches!(
                matrix.certify_solution(&perturbed, &rhs),
                Err(SolverError::InaccurateSolution(_))
            ));
            if let Some(previous) = allocation {
                assert_eq!(actual.as_ptr(), previous);
            } else {
                allocation = Some(actual.as_ptr());
            }
            for (index, (&actual, &expected)) in actual.iter().zip(&expected).enumerate() {
                let relative_error = (actual - expected).norm() / expected.norm();
                assert!(
                    relative_error <= 1.0e-10,
                    "complex solution[{index}] relative error {relative_error:.3e}"
                );
            }
        }
    }

    #[test]
    fn floating_pair_currents_survive_a_parallel_shunt_in_both_solve_directions() {
        for (h, r, shunt, z, branch_return) in [
            (1e18, 1e-3, 1e-9, Complex64::new(1., 0.), false),
            (1e20, 1., 1e-3, Complex64::new(1., 0.), false),
            (1e150, 1e3, 1e-3, Complex64::new(1., 0.), false),
            (1e200, 1., 1e-9, Complex64::new(0.25, -4.), false),
            (1e150, 1e3, 1e-3, Complex64::new(1., 0.), true),
        ] {
            // A high-impedance return branch numbered before either
            // port must not reserve their terminals for its own pair.
            let [a, b, c, d] = [3, 2, 0, 1];
            let size = if branch_return { 7 } else { 6 };
            let (input, output) = (size - 2, size - 1);
            let mut stamps = Vec::new();
            let mut branches = vec![(a, b, input, r.into()), (c, d, output, z)];
            let mut shunts = vec![(a, c, 1. / h), (a, b, shunt)];
            if branch_return {
                branches.push((b, d, 4, h.into()));
            } else {
                shunts.push((b, d, 1. / h));
            }
            for (p, n, branch, impedance) in branches {
                stamps.extend([
                    (p, branch, 1.0.into()),
                    (n, branch, (-1.).into()),
                    (branch, p, 1.0.into()),
                    (branch, n, (-1.).into()),
                    (branch, branch, -impedance),
                ]);
            }
            for (p, n, g) in shunts {
                stamps.extend([
                    (p, p, g.into()),
                    (n, n, g.into()),
                    (p, n, (-g).into()),
                    (n, p, (-g).into()),
                ]);
            }
            stamps.extend([(a, a, (1. / h).into()), (c, c, (1. / h).into())]);
            let entries = stamps
                .iter()
                .map(|&(i, j, _)| (i, j, 0.))
                .collect::<Vec<_>>();
            let mut pattern = StaticMatrix::from_triplets(size, size, &entries).unwrap();
            let mut matrix = ComplexMatrix::from_real_structure(&pattern);
            pattern.clear_values();
            for &(i, j, x) in &stamps {
                pattern.add(i, j, x.re);
                matrix.add(i, j, x);
            }

            // The four weak resistors present 5H/3 in series between
            // the input parallel pair and the output impedance.
            let parallel = r / (1. + r * shunt);
            let transfer = parallel / (5. / 3. + (z + parallel) / h) / h;
            let mut rhs = vec![Complex64::default(); 2 * size];
            let mut x = Vec::new();
            for (column, sign) in rhs.chunks_exact_mut(size).zip([1., -1.]) {
                column[a].re = sign;
                column[b].re = -sign;
            }
            if z.im == 0. {
                let excitation = rhs.iter().map(|x| x.re).collect::<Vec<_>>();
                let mut adjoint = vec![0.; 2 * size];
                adjoint[output] = 1.;
                adjoint[size + output] = -1.;
                let mut batch = Vec::new();
                for extend in [false, true] {
                    if extend {
                        pattern.extend_unsettled_solves();
                        pattern.clear_values();
                        for &(i, j, x) in &stamps {
                            pattern.add(i, j, x.re);
                        }
                    }
                    pattern.solve_many_into(&excitation, 2, &mut batch).unwrap();
                    let single = pattern.solve(&excitation[..size]).unwrap();
                    assert!((single[output] / transfer.re - 1.).abs() < 1e-10);
                    for (col, sign) in batch.chunks_exact(size).zip([1., -1.]) {
                        assert!((col[output] / transfer.re - sign).abs() < 1e-10);
                    }
                    pattern
                        .solve_many_transpose_into(&adjoint, 2, &mut batch)
                        .unwrap();
                    for (col, sign) in batch.chunks_exact(size).zip([1., -1.]) {
                        assert!((col[input] * r / transfer.re - sign).abs() < 1e-10);
                    }
                }
            }
            matrix.solve_many_into(&rhs, 2, &mut x).unwrap();
            for (column, sign) in x.chunks_exact(size).zip([1., -1.]) {
                assert!(
                    ((column[output] * h) / (transfer * h) - sign).norm() < 1e-10,
                    "H={h:e}: {column:?}"
                );
            }
            rhs.fill(Complex64::default());
            rhs[output] = z;
            rhs[size + output] = -z;
            matrix.solve_many_transpose_into(&rhs, 2, &mut x).unwrap();
            for (column, sign) in x.chunks_exact(size).zip([1., -1.]) {
                assert!(
                    ((column[input] * h * r) / (transfer * h * z) - sign).norm() < 1e-10,
                    "H={h:e}: {column:?}"
                );
            }
        }
    }

    #[test]
    fn a_floating_branch_without_a_return_stays_singular() {
        let entries = [
            (0, 2, 1.),
            (2, 0, 1.),
            (1, 2, -1.),
            (2, 1, -1.),
            (2, 2, -1.),
            (0, 0, 1e-3),
            (0, 1, -1e-3),
            (1, 0, -1e-3),
            (1, 1, 1e-3),
        ];
        let mut matrix = StaticMatrix::from_triplets(3, 3, &entries).unwrap();
        let mut ac = ComplexMatrix::from_real_structure(&matrix);
        matrix.extend_unsettled_solves();
        matrix.clear_values();
        for (i, j, x) in entries {
            matrix.add(i, j, x);
            ac.add(i, j, x.into());
        }
        let rhs = [1., -1., 0.];
        let batch = [rhs, rhs].concat();
        let mut x = Vec::new();
        assert!(matrix.solve(&rhs).is_err());
        assert!(matrix.solve_many_transpose_into(&batch, 2, &mut x).is_err());
        assert!(ac.solve(&rhs.map(Complex64::from)).is_err());
    }

    #[test]
    fn weak_reactive_branch_current_survives_cancellation_of_series_voltage_terms() {
        let z = Complex64::default();
        let unit = Complex64::new(1., 0.);
        let g = Complex64::new(100., 0.);
        let y = Complex64::new(0., 3.3470528131345654e-12);
        let entries = [
            (0, 0, g),
            (0, 1, -g),
            (1, 0, -g),
            (1, 1, g + y),
            (0, 2, unit),
            (2, 0, unit),
            (2, 2, z),
        ];
        let pattern = entries.map(|(i, j, _)| (i, j, 0.));
        let real = StaticMatrix::from_triplets(3, 3, &pattern).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for (i, j, v) in entries {
            matrix.add(i, j, v);
        }
        let rhs = [z, z, unit];
        let pair = [rhs, [z, z, unit * -2.]].concat();
        let mut many = Vec::new();
        let expected = -y / (unit + y / g);
        for transpose in [false, true] {
            let mut one = Vec::new();
            if transpose {
                matrix.solve_transpose_into(&rhs, &mut one).unwrap();
                matrix
                    .solve_many_transpose_into(&pair, 2, &mut many)
                    .unwrap();
            } else {
                matrix.solve_into(&rhs, &mut one).unwrap();
                matrix.solve_many_into(&pair, 2, &mut many).unwrap();
            }
            for actual in [one[2], many[2], many[5] / -2.] {
                assert!(
                    (actual - expected).norm() <= 1e-12 * expected.norm(),
                    "{actual} vs {expected}"
                );
            }
        }
    }

    #[test]
    fn coupling_preserves_the_reflected_loss_beside_a_large_reactance() {
        // A unit current drives two coupled windings with milliohm
        // series resistances. The secondary has a 50 milliohm load.
        let unit = Complex64::ONE;
        let g = 1000.0;
        let entries = [
            (0, 0, g),
            (0, 1, -g),
            (1, 0, -g),
            (1, 1, g),
            (2, 2, g + 20.0),
            (2, 3, -g),
            (3, 2, -g),
            (3, 3, g),
            (1, 4, 1.0),
            (4, 1, 1.0),
            (3, 5, 1.0),
            (5, 3, 1.0),
            (4, 4, 0.0),
            (5, 5, 0.0),
            (4, 5, 0.0),
            (5, 4, 0.0),
        ];
        let real = StaticMatrix::from_triplets(6, 6, &entries).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        let mut rhs = [Complex64::ZERO; 6];
        rhs[0] = unit;
        let mut batch = Vec::new();
        let drives = [rhs, rhs.map(|x| -x)].concat();
        for frequency in [1e6, 1e9] {
            matrix.clear_values();
            for (i, j, v) in entries {
                matrix.add(i, j, v.into());
            }
            let x = std::f64::consts::TAU * frequency * 1e-3;
            let xm = 0.5 * (x * (2.0 * x)).sqrt();
            matrix.add(4, 4, -Complex64::I * x);
            matrix.add(5, 5, -Complex64::I * (2.0 * x));
            matrix.add(4, 5, -Complex64::I * xm);
            matrix.add(5, 4, -Complex64::I * xm);
            let expected = Complex64::new(0.001, x) + xm * xm / Complex64::new(0.051, 2.0 * x);
            for transpose in [false, true] {
                let mut one = Vec::new();
                if transpose {
                    matrix.solve_transpose_into(&rhs, &mut one).unwrap();
                    matrix
                        .solve_many_transpose_into(&drives, 2, &mut batch)
                        .unwrap();
                } else {
                    matrix.solve_into(&rhs, &mut one).unwrap();
                    matrix.solve_many_into(&drives, 2, &mut batch).unwrap();
                }
                for z in [one[0], batch[0], -batch[6]] {
                    assert!(
                        (z.re / expected.re - 1.0).abs() < 1e-12,
                        "{z:?} vs {expected:?}"
                    );
                    assert!(
                        (z.im / expected.im - 1.0).abs() < 1e-12,
                        "{z:?} vs {expected:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_current_control_preserves_the_loss_of_the_winding_it_senses() {
        // Node 2 is an open lead. A CCCS reads the winding current
        // without changing the real input impedance of one milliohm.
        let g = 1e3;
        let h = 5e5;
        let entries = [
            (0, 0, g),
            (0, 1, -g),
            (1, 0, -g),
            (1, 1, g + h),
            (1, 2, -h),
            (2, 1, -h),
            (2, 2, h),
            (3, 3, 1.0),
            (3, 4, -2.0),
            (1, 4, 1.0),
            (4, 1, 1.0),
            (4, 4, 0.0),
        ];
        let real = StaticMatrix::from_triplets(5, 5, &entries).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for (i, j, value) in entries {
            matrix.add(i, j, value.into());
        }
        matrix.add(4, 4, -Complex64::I * (std::f64::consts::TAU * 1e6));
        let mut rhs = [Complex64::ZERO; 5];
        rhs[0] = Complex64::ONE;
        let answer = matrix.solve(&rhs).unwrap();
        assert!((answer[0].re - 1e-3).abs() < 1e-10, "{answer:?}");
        assert!((answer[3] - 2.0).norm() < 1e-12, "{answer:?}");
    }

    #[test]
    fn differential_drive_preserves_the_return_of_a_metered_branch_network() {
        // Three two-section paths connect nodes 1 and 2. Only node 2
        // returns to ground. A separate controlled source probes the
        // common voltage error without loading these paths.
        let mut entries = vec![(0, 6, 1.), (6, 0, 1.), (2, 2, 1e-6), (1, 0, -1e-6)];
        for k in 0..3 {
            for (p, n, j) in [(1, 3 + k, 7 + 2 * k), (3 + k, 2, 8 + 2 * k)] {
                entries.extend([
                    (p, j, 1.),
                    (n, j, -1.),
                    (j, p, 1.),
                    (j, n, -1.),
                    (j, j, -1e-9),
                ]);
            }
        }
        for transpose in [true, false] {
            let real = StaticMatrix::from_triplets(13, 13, &entries).unwrap();
            let mut matrix = ComplexMatrix::from_real_structure(&real);
            for &(i, j, x) in &entries {
                matrix.add_real(i, j, x);
            }
            let mut rhs = [Complex64::ZERO; 26];
            let mut out = Vec::new();
            rhs[1] = Complex64::ONE;
            rhs[2] = -rhs[1];
            rhs[14] = Complex64::new(-0.37, 0.61);
            rhs[15] = -rhs[14];
            if transpose {
                matrix.solve_many_transpose_into(&rhs, 2, &mut out)
            } else {
                matrix.solve_many_into(&rhs, 2, &mut out)
            }
            .unwrap();
            for j in [0, 13] {
                let v = rhs[j + 1] * (2e-9 / 3.);
                assert!((out[j + 1] / v - 1.).norm() < 1e-11);
                assert!(out[j + 2].norm() < 1e-11 * v.norm());
                assert!((out[j + 6] / (1e-6 * v) - 1.).norm() < 1e-11);
            }
            for (i, j, _) in &mut entries {
                std::mem::swap(i, j);
            }
        }
    }

    #[test]
    fn a_certified_real_solve_keeps_the_return_when_the_load_changes() {
        let links = [
            (0, 0, 2.),
            (1, 1, 2.),
            (2, 2, 4.),
            (0, 2, -2.),
            (2, 0, -2.),
            (2, 1, -2.),
            (1, 2, -2.),
        ];
        let rhs = [1., 0., 0., 1., -1., 0.];
        for transpose in [false, true] {
            let mut matrix = StaticMatrix::from_triplets(3, 3, &links).unwrap();
            let mut out = Vec::new();
            for g in [1., 1e-12, 1e-15, 0., 1e-9] {
                matrix.clear_values();
                for (i, j, x) in links {
                    matrix.add(i, j, x);
                }
                matrix.add(1, 1, g);
                let answer = if transpose {
                    matrix.solve_transpose(&rhs[..3])
                } else {
                    matrix.solve(&rhs[..3])
                };
                if g == 0. {
                    assert!(matches!(answer, Err(SolverError::SingularMatrix)));
                    continue;
                }
                assert!((answer.unwrap()[0] / (g.recip() + 1.) - 1.).abs() < 1e-12);
                if transpose {
                    matrix.solve_many_transpose_into(&rhs, 2, &mut out)
                } else {
                    matrix.solve_many_into(&rhs, 2, &mut out)
                }
                .unwrap();
                assert!((out[0] / (g.recip() + 1.) - 1.).abs() < 1e-12);
                assert!((out[3] - 1.).abs() < 1e-12 && out[4].abs() < 1e-12);
            }
        }
    }

    #[test]
    fn parallel_leads_distinguish_no_return_from_a_sub_ulp_real_return() {
        for legs in [2, 4] {
            let n = 2 + legs;
            let g = 2e3 / legs as Value;
            let mut entries = Vec::new();
            for k in 2..n {
                for i in [0, 1] {
                    entries.extend([(i, i, g), (i, k, -g), (k, i, -g), (k, k, g)]);
                }
            }
            let pattern = StaticMatrix::from_triplets(n, n, &entries).unwrap();
            let mut ac = ComplexMatrix::from_real_structure(&pattern);
            for (i, j, value) in entries {
                ac.add_real(i, j, value);
            }
            let mut drive = vec![Complex64::ZERO; 2 * n];
            drive[0] = Complex64::ONE;
            drive[n] = Complex64::ONE;
            drive[n + 1] = -Complex64::ONE;
            let mut out = Vec::new();
            for transpose in [false, true] {
                let solve = |ac: &mut ComplexMatrix, out: &mut Vec<Complex64>| {
                    if transpose {
                        ac.solve_many_transpose_into(&drive, 2, out)
                    } else {
                        ac.solve_many_into(&drive, 2, out)
                    }
                };
                assert!(matches!(
                    solve(&mut ac, &mut out),
                    Err(SolverError::SingularMatrix)
                ));
                ac.add_real(1, 1, 1e-15);
                solve(&mut ac, &mut out).unwrap();
                assert!((out[0].re / 1e15 - 1.).abs() < 1e-12);
                assert!((out[n] - 1e-3).norm() < 1e-15);
                ac.add_real(1, 1, -1e-15);
            }
        }
    }

    #[test]
    fn a_grounded_rc_reference_rejects_controlled_or_reactive_links() {
        let entries = [
            (0, 2, 1.),
            (1, 2, -1.),
            (2, 0, 1.),
            (2, 1, -1.),
            (2, 2, -1e-3),
            (1, 1, 1e-15),
            (0, 1, 0.),
        ];
        let pattern = StaticMatrix::from_triplets(3, 3, &entries).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&pattern);
        for (i, j, g) in entries {
            matrix.add_real(i, j, g);
        }
        let selected = |m: &ComplexMatrix| {
            grounded_rc_reference(&m.csc, &m.residual_layout, &m.values, None)
                .unwrap()
                .map(|v| (v.root, v.nodes))
        };
        assert_eq!(selected(&matrix), None);
        matrix.add_imag(1, 1, 1e-14);
        assert_eq!(selected(&matrix), Some((1, 2)));
        for (i, j, x) in [
            (0, 1, Complex64::from(-1e-9)),
            (0, 2, Complex64::from(0.5)),
            (2, 2, Complex64::I * 1e-12),
        ] {
            matrix.add(i, j, x);
            assert_eq!(selected(&matrix), None);
            matrix.add(i, j, -x);
        }
    }

    #[test]
    fn a_weak_rc_shunt_on_the_driven_terminal_sets_both_voltages() {
        let entries = [(0, 0, 0.1), (1, 1, 0.1), (0, 1, -0.1), (1, 0, -0.1)];
        let real = StaticMatrix::from_triplets(2, 2, &entries).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for (i, j, g) in entries {
            matrix.add_real(i, j, g);
        }
        let shunt = Complex64::new(1.1, 0.01) * 1e-18;
        matrix.add(0, 0, shunt);
        let rhs = [Complex64::ONE, Complex64::ZERO];
        let mut x = matrix.solve(&rhs).unwrap();
        assert!(x.iter().all(|&v| (v * shunt - 1.).norm() < 1e-12));
        matrix.solve_transpose_into(&rhs, &mut x).unwrap();
        assert!(x.iter().all(|&v| (v * shunt - 1.).norm() < 1e-12));
    }

    #[test]
    fn a_differential_drive_keeps_the_grounded_rc_return() {
        let entries = [(0, 0, 1e3), (1, 1, 1e3), (0, 1, -1e3), (1, 0, -1e3)];
        let real = StaticMatrix::from_triplets(2, 2, &entries).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for (i, j, g) in entries {
            matrix.add_real(i, j, g);
        }
        // The shunt is entirely in the rounding remainder of the lead.
        let g = 1e-15;
        let b = Complex64::I * 1e-14;
        matrix.add_real(0, 0, g);
        matrix.add(1, 1, b);
        let drive = Complex64::new(0.25, -0.75);
        let scale = drive * 1e-3 / (g + b + 1e-3 * g * b);
        let mut x = Vec::new();
        for transpose in [false, true] {
            if transpose {
                matrix
                    .solve_transpose_into(&[drive, -drive], &mut x)
                    .unwrap();
            } else {
                matrix.solve_into(&[drive, -drive], &mut x).unwrap();
            }
            assert!((x[0] - scale * b).norm() < 1e-15, "{x:?}");
            assert!((x[1] + scale * g).norm() < 1e-15, "{x:?}");
        }
    }

    #[test]
    fn a_parallel_resonance_retains_the_winding_loss_from_both_terminals() {
        // Unit inductive reactance with leads near and at resonance.
        check_parallel_resonance(1e-9, 1.0 - 1e-10);
        check_parallel_resonance(1.0 / 6e7, 1.0);
    }

    fn check_parallel_resonance(r: Value, b: Value) {
        let unit = Complex64::ONE;
        let g = unit * (1.0 / r);
        let entries = [
            (0, 0, g + Complex64::I * b),
            (0, 1, -g),
            (1, 0, -g),
            (1, 1, g),
            (1, 2, unit),
            (2, 1, unit),
            (2, 2, -Complex64::I),
        ];
        let pattern = entries.map(|(i, j, _)| (i, j, 0.0));
        let real = StaticMatrix::from_triplets(3, 3, &pattern).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for (i, j, value) in entries {
            matrix.add(i, j, value);
        }
        let denominator = Complex64::new(1.0 - b, r * b);
        let mut x = Vec::new();
        for (drive, numerator) in [Complex64::new(r, 1.0), Complex64::I, unit]
            .into_iter()
            .enumerate()
        {
            let mut rhs = [Complex64::ZERO; 3];
            rhs[drive] = unit;
            let expected = numerator / denominator;
            for transpose in [false, true] {
                if transpose {
                    matrix.solve_transpose_into(&rhs, &mut x).unwrap();
                } else {
                    matrix.solve_into(&rhs, &mut x).unwrap();
                }
                assert!(
                    (x[0] - expected).norm() < 1e-10 * expected.norm(),
                    "{x:?} vs {expected:?}"
                );
            }
        }
    }

    #[test]
    fn series_rc_preserves_both_components_of_the_driving_point_impedance() {
        // A capacitor lies between 1 and 50 equal units of resistance.
        // At one extreme it hides the real loss, at the other the sign
        // of the quadrature term. The shunts provide a DC return.
        for (r, b, shunt) in [
            (1.0, std::f64::consts::TAU * 1e-12, 0.0),
            (1e-3, std::f64::consts::TAU * 1e-12, 0.0),
            (1.0, std::f64::consts::TAU * 1e-18, 0.0),
            (1e3, std::f64::consts::TAU * 1e3, 1e-7),
            (1e3, std::f64::consts::TAU * 1e6, 1e-7),
        ] {
            let g = 1.0 / r;
            let entries = [
                (0, 0, g),
                (0, 1, -g),
                (1, 0, -g),
                (1, 1, g),
                (1, 2, 0.0),
                (2, 1, 0.0),
                (2, 2, g / 50.0),
            ];
            let real = StaticMatrix::from_triplets(3, 3, &entries).unwrap();
            let mut matrix = ComplexMatrix::from_real_structure(&real);
            for (i, j, value) in entries {
                matrix.add(i, j, value.into());
            }
            matrix.add(0, 0, shunt.into());
            let y = Complex64::I * b;
            for (i, j, v) in [(1, 1, y), (2, 2, y), (1, 2, -y), (2, 1, -y)] {
                matrix.add(i, j, v);
            }
            let expected =
                Complex64::ONE / (shunt + Complex64::ONE / (51.0 * r + Complex64::ONE / y));
            let rhs = [Complex64::ONE, Complex64::ZERO, Complex64::ZERO];
            let mut x = Vec::new();
            for transpose in [false, true] {
                if transpose {
                    matrix.solve_transpose_into(&rhs, &mut x).unwrap();
                } else {
                    matrix.solve_into(&rhs, &mut x).unwrap();
                }
                let z = x[0];
                assert!(
                    (z.re / expected.re - 1.0).abs() < 1e-8,
                    "{z:?} vs {expected:?}"
                );
                assert!(
                    (z.im / expected.im - 1.0).abs() < 1e-8,
                    "{z:?} vs {expected:?}"
                );
            }
        }
    }

    #[test]
    fn parallel_admittances_preserve_the_load_and_the_resistive_current_split() {
        // One volt through a series resistor and two parallel paths. The
        // terminal voltages round equal. In the nodal form the load can
        // disappear from the rounded shunt admittance as well.
        let (a, b, c, drive, series, link, other) = (0, 1, 2, 3, 4, 5, 6);
        let r = 1. / 6000.;
        let one = Complex64::new(1., 0.);
        for backend in [RealSolverBackend::Klu, RealSolverBackend::Faer] {
            for nodal in [false, true] {
                let n = if nodal { 6 } else { 7 };
                let mut entries = vec![
                    (a, drive, 1.),
                    (drive, a, 1.),
                    (b, b, 0.),
                    (c, c, 0.),
                    (b, c, 0.),
                    (c, b, 0.),
                ];
                for (p, q, j, ohms) in [(a, b, series, r / 2.), (b, c, link, r), (b, c, other, r)] {
                    if j < n {
                        entries.extend([
                            (p, j, 1.),
                            (j, p, 1.),
                            (q, j, -1.),
                            (j, q, -1.),
                            (j, j, -ohms),
                        ]);
                    }
                }
                let real = real_matrix_with_equations(n, &entries, RealSolveOp::Normal, backend);
                let mut matrix = ComplexMatrix::from_real_structure(&real);
                let mut rhs = vec![Complex64::default(); n];
                let phased = Complex64::from_polar(1., (-47_f64).to_radians());
                for (load, susceptance, source) in [
                    (1e-12, 1., one),
                    (1e-18, 99., one),
                    (1e-12, 0., one),
                    (1e-22, 4.5, phased),
                    (1e-36, 99.1, phased),
                ] {
                    rhs[drive] = source;
                    let block = [rhs.clone(), rhs.iter().map(|v| -v).collect()].concat();
                    matrix.clear_values();
                    for &(i, j, v) in &entries {
                        matrix.add_real(i, j, v);
                    }
                    let split = Complex64::new(2., susceptance);
                    let y = Complex64::new(if nodal { 1. } else { 0. }, susceptance) / r;
                    for (i, j, sign) in [(b, b, 1.), (c, c, 1.), (b, c, -1.), (c, b, -1.)] {
                        matrix.add(i, j, y * sign);
                    }
                    matrix.add_real(c, c, load);
                    let expected = source * load / (one + load * (r / 2. + r / split));
                    for transpose in [false, true] {
                        let mut x = Vec::new();
                        let mut both = Vec::new();
                        if transpose {
                            matrix.solve_transpose_into(&rhs, &mut x).unwrap();
                            matrix
                                .solve_many_transpose_into(&block, 2, &mut both)
                                .unwrap();
                        } else {
                            matrix.solve_into(&rhs, &mut x).unwrap();
                            matrix.solve_many_into(&block, 2, &mut both).unwrap();
                        }
                        for (v, i) in [
                            (&x[..], expected),
                            (&both[..n], expected),
                            (&both[n..], -expected),
                        ] {
                            for (actual, want) in
                                [(-v[drive], i), (v[series], i), (v[link], i / split)]
                            {
                                assert!(
                                    (actual - want).norm() <= 1e-10 * want.norm(),
                                    "{backend:?} {nodal} {transpose} {actual} != {want}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_complex_unknown_far_below_its_neighbours_is_refined_to_its_certificate() {
        // x0 = 2e-12*x2 and x1 = 2e-8*x0, so the first equation balances
        // terms near 1e-24 in a system driven by 1. With one double per
        // unknown its residual stalls at 7e-11 of them.
        let entries = [
            (0, 0, Complex64::new(2e-11, 0.0)),
            (0, 1, Complex64::new(-1e-3, 0.0)),
            (1, 1, Complex64::new(1e-2, 0.0)),
            (1, 2, Complex64::new(-10.0, -4.0)),
            (2, 0, Complex64::new(-1.0, 0.0)),
            (2, 2, Complex64::new(2e-12, 0.0)),
        ];
        let rhs = [0.0, 1.0, 0.0].map(|value| Complex64::new(value, 0.0));
        let last = Complex64::new(-10.0, -4.0).inv();
        let expected = [last * 2e-12, last * 4e-20, last];
        for transposed in [false, true] {
            let stored = |row, col| if transposed { (col, row) } else { (row, col) };
            let pattern = entries.map(|(row, col, _)| {
                let (row, col) = stored(row, col);
                (row, col, 0.0)
            });
            let real = StaticMatrix::from_triplets(3, 3, &pattern).unwrap();
            let mut matrix = ComplexMatrix::from_real_structure(&real);
            for (row, col, value) in entries {
                let (row, col) = stored(row, col);
                matrix.add(row, col, value);
            }
            let mut one = Vec::new();
            let mut many = Vec::new();
            let pair = [rhs, rhs].concat();
            if transposed {
                matrix.solve_transpose_into(&rhs, &mut one).unwrap();
                matrix
                    .solve_many_transpose_into(&pair, 2, &mut many)
                    .unwrap();
            } else {
                matrix.solve_into(&rhs, &mut one).unwrap();
                matrix.certify_solution(&one, &rhs).unwrap();
                matrix.solve_many_into(&pair, 2, &mut many).unwrap();
            }
            for (solved, expected) in one.iter().chain(&many).zip(expected.iter().cycle()) {
                assert!(
                    (solved - expected).norm() <= 1e-15 * expected.norm(),
                    "{solved} is not {expected}"
                );
            }
        }
    }

    #[test]
    fn two_double_refinement_refuses_what_its_factors_do_not_solve() {
        let pattern = [(0, 0, 0.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)];
        let real = StaticMatrix::from_triplets(2, 2, &pattern).unwrap();
        let rhs = [Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];

        // Two equal equations with different right-hand sides.
        let mut singular = ComplexMatrix::from_real_structure(&real);
        for (row, col, _) in pattern {
            singular.add(row, col, Complex64::new(1.0, 1.0));
        }
        assert!(matches!(
            singular.solve(&rhs),
            Err(SolverError::SingularMatrix)
        ));

        // Beside a small unknown that needs the second double, three nets tied
        // to each other and to nothing else. Their equations add up to zero
        // but for rounding, which leaves the certificate a voltage of 1e16 for
        // the current into one of them.
        let mut entries = vec![
            (0, 0, Complex64::new(2e-11, 0.0)),
            (0, 1, Complex64::new(-1e-3, 0.0)),
            (1, 1, Complex64::new(1e-2, 0.0)),
            (1, 2, Complex64::new(-10.0, -4.0)),
            (2, 0, Complex64::new(-1.0, 0.0)),
            (2, 2, Complex64::new(2e-12, 0.0)),
        ];
        for (a, b, conductance) in [(3, 4, 0.1), (4, 5, 0.7), (5, 3, 0.3)] {
            let conductance = Complex64::new(conductance, 0.0);
            entries.extend([
                (a, a, conductance),
                (b, b, conductance),
                (a, b, -conductance),
                (b, a, -conductance),
            ]);
        }
        let pattern: Vec<_> = entries
            .iter()
            .map(|&(row, col, _)| (row, col, 0.0))
            .collect();
        let nets = StaticMatrix::from_triplets(6, 6, &pattern).unwrap();
        let mut floating = ComplexMatrix::from_real_structure(&nets);
        for (row, col, value) in entries {
            floating.add(row, col, value);
        }
        let currents = [0.0, 1.0, 0.0, 1.0, 0.0, 0.0].map(|value| Complex64::new(value, 0.0));
        assert!(matches!(
            floating.solve(&currents),
            Err(SolverError::InaccurateSolution(_))
        ));

        // The factors of A cannot correct a solution of -A*x = b: every
        // correction is larger than the one before.
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for (row, col, value) in [(0, 0, 2.0), (0, 1, 1.0), (1, 0, -1.0), (1, 1, 3.0)] {
            matrix.add(row, col, Complex64::new(value, 0.5));
        }
        let mut solution = matrix.solve(&rhs).unwrap();
        for value in &mut matrix.lu.as_mut().unwrap().scaled_values {
            *value = -*value;
        }
        assert!(
            !matrix
                .refine_in_two_doubles(&rhs, &mut solution, ComplexSolveOp::Normal, false)
                .unwrap()
        );
    }

    #[test]
    fn extended_complex_solve_answers_through_the_equivalent_real_system() {
        let real = StaticMatrix::from_triplets(
            3,
            3,
            &[
                (0, 0, 0.0),
                (0, 1, 0.0),
                (0, 2, 0.0),
                (1, 0, 0.0),
                (1, 1, 0.0),
                (1, 2, 0.0),
                (2, 0, 0.0),
                (2, 1, 0.0),
                (2, 2, 0.0),
            ],
        )
        .unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        let delta = 2.0_f64.powi(-40);
        let coefficients = [
            [
                Complex64::new(1.0, 0.5),
                Complex64::new(-1.0, -0.5),
                Complex64::new(1.0e-6, -2.0e-6),
            ],
            [
                Complex64::new(1.0, -0.25),
                Complex64::new(-1.0 + delta, 0.25 + delta),
                Complex64::new(0.0, 1.0e-6),
            ],
            [
                Complex64::new(0.5, 0.0),
                Complex64::new(1.0, 0.25),
                Complex64::new(1.0, -0.5),
            ],
        ];
        for (row, row_values) in coefficients.iter().enumerate() {
            for (col, &value) in row_values.iter().enumerate() {
                matrix.add(row, col, value);
            }
        }
        let expected = [
            Complex64::new(1.000_001, -0.25),
            Complex64::new(1.0, -0.25),
            Complex64::new(2.0, 0.75),
        ];
        let mut rhs = [Complex64::new(0.0, 0.0); 3];
        for row in 0..3 {
            for col in 0..3 {
                rhs[row] += coefficients[row][col] * expected[col];
            }
        }

        let mut extended = ExtendedEquivalent::new(&matrix.csc).unwrap();
        let mut actual = [Complex64::ZERO; 3];
        extended
            .solve(
                &matrix.csc,
                &matrix.values,
                &rhs,
                &mut actual,
                ComplexSolveOp::Normal,
            )
            .unwrap();
        for (index, (&actual, &expected)) in actual.iter().zip(&expected).enumerate() {
            let relative_error = (actual - expected).norm() / expected.norm();
            assert!(
                relative_error <= 1.0e-10,
                "complex solution[{index}] relative error {relative_error:.3e}"
            );
        }

        let transpose_expected = [
            Complex64::new(0.75, -0.125),
            Complex64::new(-0.5, 0.375),
            Complex64::new(1.25, -0.625),
        ];
        let mut transpose_rhs = [Complex64::new(0.0, 0.0); 3];
        for equation in 0..3 {
            for unknown in 0..3 {
                transpose_rhs[equation] +=
                    coefficients[unknown][equation] * transpose_expected[unknown];
            }
        }
        let mut transpose_actual = [Complex64::ZERO; 3];
        extended
            .solve(
                &matrix.csc,
                &matrix.values,
                &transpose_rhs,
                &mut transpose_actual,
                ComplexSolveOp::Transpose,
            )
            .unwrap();
        for (index, (&actual, &expected)) in
            transpose_actual.iter().zip(&transpose_expected).enumerate()
        {
            let relative_error = (actual - expected).norm() / expected.norm();
            assert!(
                relative_error <= 1.0e-10,
                "complex transpose solution[{index}] relative error {relative_error:.3e}"
            );
        }
    }

    #[test]
    fn complex_singleton_canonicalization_is_exact_and_fail_closed() {
        let real = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 0.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)],
        )
        .unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        matrix.add_real(0, 0, 2.0);
        matrix.add_real(1, 0, 3.0);
        matrix.add_real(1, 1, 4.0);

        let tiny = Complex64::new(2.0_f64.powi(-90), -2.0_f64.powi(-92));
        let zero = Complex64::new(0.0, 0.0);
        let one = Complex64::new(1.0, 0.0);
        let mut residual = Vec::new();
        let mut denominator = Vec::new();
        let mut compensation = Vec::new();
        let mut row_nnz = Vec::new();

        let mut normal = [tiny, one];
        let normal_rhs = [zero, Complex64::new(4.0, 0.0)];
        assert!(canonicalize_complex_homogeneous_zero_constraints(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &normal_rhs,
            &mut normal,
            ComplexSolveOp::Normal,
        ));
        assert_eq!(normal, [zero, one]);
        assert!(
            complex_componentwise_backward_error(
                &matrix.csc,
                &matrix.values,
                &normal,
                &normal_rhs,
                None,
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
                ComplexSolveOp::Normal,
            )
            .unwrap()
            .accepted()
        );

        let mut transposed = [one, tiny];
        let transposed_rhs = [Complex64::new(2.0, 0.0), zero];
        assert!(canonicalize_complex_homogeneous_zero_constraints(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &transposed_rhs,
            &mut transposed,
            ComplexSolveOp::Transpose,
        ));
        assert_eq!(transposed, [one, zero]);
        assert!(
            complex_componentwise_backward_error(
                &matrix.csc,
                &matrix.values,
                &transposed,
                &transposed_rhs,
                None,
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
                ComplexSolveOp::Transpose,
            )
            .unwrap()
            .accepted()
        );

        let mut two_term_homogeneous = [one, tiny];
        assert!(!canonicalize_complex_homogeneous_zero_constraints(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &[Complex64::new(2.0, 0.0), zero],
            &mut two_term_homogeneous,
            ComplexSolveOp::Normal,
        ));
        assert_eq!(two_term_homogeneous, [one, tiny]);

        let mut nonhomogeneous_singleton = [tiny, one];
        assert!(!canonicalize_complex_homogeneous_zero_constraints(
            &matrix.csc,
            &matrix.residual_layout,
            &matrix.values,
            &[Complex64::new(1.0, 0.0), Complex64::new(4.0, 0.0)],
            &mut nonhomogeneous_singleton,
            ComplexSolveOp::Normal,
        ));
        assert_eq!(nonhomogeneous_singleton, [tiny, one]);

        let singular_real = StaticMatrix::from_triplets(2, 2, &[(0, 0, 0.0), (1, 1, 0.0)]).unwrap();
        let mut singular = ComplexMatrix::from_real_structure(&singular_real);
        singular.add_real(1, 1, 1.0);
        let mut singular_candidate = [tiny, zero];
        assert!(!canonicalize_complex_homogeneous_zero_constraints(
            &singular.csc,
            &singular.residual_layout,
            &singular.values,
            &[zero, zero],
            &mut singular_candidate,
            ComplexSolveOp::Normal,
        ));
        assert_eq!(singular_candidate, [tiny, zero]);
        assert!(matches!(
            singular.solve(&[zero, zero]),
            Err(SolverError::SingularMatrix)
        ));

        let underflow_real =
            StaticMatrix::from_triplets(2, 2, &[(0, 0, 0.0), (0, 1, 0.0)]).unwrap();
        let mut underflow_matrix = ComplexMatrix::from_real_structure(&underflow_real);
        underflow_matrix.add_real(0, 0, 1.0);
        underflow_matrix.add_real(0, 1, f64::from_bits(1));
        let mut physical_coefficient_candidate = [tiny, one];
        assert!(!canonicalize_complex_homogeneous_zero_constraints(
            &underflow_matrix.csc,
            &underflow_matrix.residual_layout,
            &underflow_matrix.values,
            &[zero, zero],
            &mut physical_coefficient_candidate,
            ComplexSolveOp::Normal,
        ));
        assert_eq!(physical_coefficient_candidate, [tiny, one]);

        let mut underflowed_values = underflow_matrix.values.clone();
        let secondary_index = (underflow_matrix.csc.col_ptr()[1]
            ..underflow_matrix.csc.col_ptr()[2])
            .find(|&index| underflow_matrix.csc.row_idx()[index] == 0)
            .unwrap();
        assert_ne!(underflowed_values[secondary_index], zero);
        underflowed_values[secondary_index] = zero;
        let mut erased_coefficient_candidate = [tiny, one];
        assert!(canonicalize_complex_homogeneous_zero_constraints(
            &underflow_matrix.csc,
            &underflow_matrix.residual_layout,
            &underflowed_values,
            &[zero, zero],
            &mut erased_coefficient_candidate,
            ComplexSolveOp::Normal,
        ));
        assert_eq!(erased_coefficient_candidate, [zero, one]);

        let rhs_real = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).unwrap();
        let mut rhs_matrix = ComplexMatrix::from_real_structure(&rhs_real);
        rhs_matrix.add_real(0, 0, 1.0);
        let physical_rhs = [Complex64::new(f64::from_bits(1), 0.0)];
        let mut physical_rhs_candidate = [tiny];
        assert!(!canonicalize_complex_homogeneous_zero_constraints(
            &rhs_matrix.csc,
            &rhs_matrix.residual_layout,
            &rhs_matrix.values,
            &physical_rhs,
            &mut physical_rhs_candidate,
            ComplexSolveOp::Normal,
        ));
        assert_eq!(physical_rhs_candidate, [tiny]);

        let mut erased_rhs_candidate = [tiny];
        assert!(canonicalize_complex_homogeneous_zero_constraints(
            &rhs_matrix.csc,
            &rhs_matrix.residual_layout,
            &rhs_matrix.values,
            &[zero],
            &mut erased_rhs_candidate,
            ComplexSolveOp::Normal,
        ));
        assert_eq!(erased_rhs_candidate, [zero]);
    }

    /// A homogeneous chain from a singleton seed: `x0 = 0` (a grounded source
    /// row with no AC drive), `x1 - 2*x0 = 0` (a controlled source buffering
    /// it) and `x2 - x1 = 1` (a source stacked on the buffer). A leak in `x0`
    /// reaches `x1` through the buffer, and both are proven zero; `x2` is not.
    #[test]
    fn complex_homogeneous_zeros_follow_a_chain_from_its_seed() {
        let structure: [(usize, usize); 5] = [(0, 0), (1, 0), (1, 1), (2, 1), (2, 2)];
        let real = StaticMatrix::from_triplets(3, 3, &structure.map(|(row, col)| (row, col, 0.0)))
            .unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for (row, col, value) in [
            (0, 0, 1.0),
            (1, 0, -2.0),
            (1, 1, 1.0),
            (2, 1, -1.0),
            (2, 2, 1.0),
        ] {
            matrix.add_real(row, col, value);
        }
        let zero = Complex64::new(0.0, 0.0);
        let one = Complex64::new(1.0, 0.0);
        let rhs = [zero, zero, one];
        let leak = Complex64::new(2.0_f64.powi(-60), 0.0);
        let mut solution = [leak, leak * 2.0, one];
        assert!(!complex_certificate_accepts(&matrix, &solution, &rhs));

        assert!(
            matrix
                .canonicalize_homogeneous_zeros(&rhs, &mut solution)
                .unwrap()
        );
        assert_eq!(solution, [zero, zero, one]);
        assert!(complex_certificate_accepts(&matrix, &solution, &rhs));
        assert!(
            !matrix
                .canonicalize_homogeneous_zeros(&rhs, &mut solution)
                .unwrap(),
            "an exact solution has nothing to zero"
        );
        assert!(matches!(
            matrix.canonicalize_homogeneous_zeros(&rhs[..2], &mut solution),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    /// Certify a hand-made complex solution of `matrix x = rhs`.
    fn complex_certificate_accepts(
        matrix: &ComplexMatrix,
        solution: &[Complex64],
        rhs: &[Complex64],
    ) -> bool {
        complex_componentwise_backward_error(
            &matrix.csc,
            &matrix.values,
            solution,
            rhs,
            None,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            ComplexSolveOp::Normal,
        )
        .unwrap()
        .accepted()
    }

    /// The complex system `x0 = 1`, `x1 - k*x0 = 0`, `x4 - k*x1 = 0` and the
    /// unexcited block `x2 + x3 = 0`, `x2 - x3 = 0`, whose exact solution is
    /// `[1, k, 0, 0, k²]`.
    ///
    /// The block is a cycle: neither of its equations has one unknown, so the
    /// singleton projection cannot reach it.
    /// The small-signal matrix of `blocks` identical stages on four global
    /// nets whose rows and columns reach every stage, the shape of an OTA
    /// array: transconductance feeds each global column into the stage rows,
    /// and gate capacitance feeds the stage columns back into the global rows.
    fn bordered_stage_entries(
        blocks: usize,
        omega: Value,
    ) -> (usize, Vec<(usize, usize, Complex64)>) {
        let n = blocks * 3 + 4;
        let global = |index: usize| blocks * 3 + index;
        let admittance = |g: Value, c: Value| Complex64::new(g, omega * c);
        let mut entries = Vec::new();
        for block in 0..blocks {
            let [a, b, c] = [block * 3, block * 3 + 1, block * 3 + 2];
            let spread = 1.0 + block as Value / blocks as Value;
            for (row, col, g, cap) in [
                (a, a, 3.0e-3, 2.0e-13),
                (a, b, -1.0e-3, -5.0e-14),
                (b, a, -1.0e-3, -5.0e-14),
                (b, b, 4.0e-3, 3.0e-13),
                (b, c, -2.0e-3, -1.0e-13),
                (c, b, -2.0e-3, -1.0e-13),
                (c, c, 5.0e-3, 4.0e-13),
            ] {
                entries.push((row, col, admittance(g * spread, cap)));
            }
            for index in 0..4 {
                let g_net = global(index);
                let (gm, cgs) = (2.0e-4 * (1.0 + index as Value), 1.0e-14 * spread);
                entries.push((a, g_net, admittance(gm, cgs)));
                entries.push((c, g_net, admittance(-gm, 0.0)));
                entries.push((g_net, b, admittance(0.0, cgs)));
                entries.push((g_net, c, admittance(0.0, cgs)));
            }
        }
        for index in 0..4 {
            let g_net = global(index);
            entries.push((g_net, g_net, admittance(1.0e-3, 1.0e-12)));
        }
        (n, entries)
    }

    fn bordered_stage_matrix(
        blocks: usize,
        omega: Value,
        options: SolverOptions,
    ) -> (ComplexMatrix, Vec<(usize, usize, Complex64)>) {
        let (n, entries) = bordered_stage_entries(blocks, omega);
        let triplets: Vec<_> = entries.iter().map(|&(r, c, _)| (r, c, 0.0)).collect();
        let real = StaticMatrix::from_triplets_with_options(n, n, &triplets, options).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for &(row, col, value) in &entries {
            matrix.add(row, col, value);
        }
        (matrix, entries)
    }

    fn assert_residual_small(
        entries: &[(usize, usize, Complex64)],
        solution: &[Complex64],
        rhs: &[Complex64],
        transpose: bool,
    ) {
        let mut product = vec![Complex64::new(0.0, 0.0); rhs.len()];
        for &(row, col, value) in entries {
            let (row, col) = if transpose { (col, row) } else { (row, col) };
            product[row] += value * solution[col];
        }
        let scale = rhs
            .iter()
            .fold(1.0e-30, |max: Value, value| max.max(value.norm()));
        for (row, (&lhs, &right)) in product.iter().zip(rhs).enumerate() {
            assert!(
                (lhs - right).norm() <= 1.0e-10 * scale,
                "row {row} residual {:.3e}",
                (lhs - right).norm()
            );
        }
    }

    #[test]
    fn a_bordered_complex_system_solves_within_its_block_fill() {
        let blocks = 800;
        let omega = 2.0 * std::f64::consts::PI * 1.0e6;
        let (mut matrix, entries) = bordered_stage_matrix(blocks, omega, SolverOptions::default());
        let n = matrix.nrows;
        let mut rhs = vec![Complex64::new(0.0, 0.0); n];
        rhs[n - 3] = Complex64::new(1.0, 0.0);
        let solution = matrix.solve(&rhs).unwrap();
        assert_residual_small(&entries, &solution, &rhs, false);

        let factor_nnz = matrix
            .real_equivalent_factor_nnz()
            .expect("the bordered system solves through Circuit LU");
        let input_nnz = 4 * entries.len();
        assert!(
            factor_nnz <= 3 * input_nnz,
            "factor fill {factor_nnz} against {input_nnz} input entries"
        );
    }

    #[test]
    fn a_real_equivalent_solve_matches_faer_across_operations_and_frequencies() {
        let faer_options = SolverOptions {
            real_backend: RealSolverBackend::Faer,
            ..SolverOptions::default()
        };
        let mut rhs = vec![Complex64::new(0.0, 0.0); 3 * 40 + 4];
        rhs[1] = Complex64::new(0.25, -0.5);
        rhs[3 * 40 + 1] = Complex64::new(1.0, 0.0);
        let mut second = vec![Complex64::new(0.0, 0.0); rhs.len()];
        second[7] = Complex64::new(0.0, 1.0);
        let batched_rhs: Vec<_> = rhs.iter().chain(&second).copied().collect();

        let close = |a: &[Complex64], b: &[Complex64]| {
            let scale = a
                .iter()
                .fold(1.0e-30, |max: Value, value| max.max(value.norm()));
            for (index, (x, y)) in a.iter().zip(b).enumerate() {
                assert!(
                    (x - y).norm() <= 1.0e-9 * scale,
                    "unknown {index}: {x} against {y}"
                );
            }
        };
        let (mut circuit, _) = bordered_stage_matrix(40, 1.0e6, SolverOptions::default());
        let (mut faer, _) = bordered_stage_matrix(40, 1.0e6, faer_options);
        for omega in [1.0e6, 1.0e7, 3.0e9, 2.0e3] {
            let (_, updated) = bordered_stage_entries(40, omega);
            circuit.clear_values();
            faer.clear_values();
            for &(row, col, value) in &updated {
                circuit.add(row, col, value);
                faer.add(row, col, value);
            }
            let solution = circuit.solve(&rhs).unwrap();
            assert_residual_small(&updated, &solution, &rhs, false);
            close(&solution, &faer.solve(&rhs).unwrap());

            let mut transposed = Vec::new();
            circuit.solve_transpose_into(&rhs, &mut transposed).unwrap();
            assert_residual_small(&updated, &transposed, &rhs, true);
            let mut faer_transposed = Vec::new();
            faer.solve_transpose_into(&rhs, &mut faer_transposed)
                .unwrap();
            close(&transposed, &faer_transposed);

            let mut batch = Vec::new();
            circuit
                .solve_many_into(&batched_rhs, 2, &mut batch)
                .unwrap();
            let (first_solution, second_solution) = batch.split_at(rhs.len());
            close(first_solution, &solution);
            close(second_solution, &faer.solve(&second).unwrap());
        }
    }

    #[test]
    fn a_reused_pivot_that_stops_suiting_a_frequency_searches_again() {
        // The first frequency makes the resistive (0, 0) entry the pivot of
        // its column; the second leaves it vanishing beside the reactive one.
        let triplets = [(0, 0, 0.0), (1, 0, 0.0), (0, 1, 0.0), (1, 1, 0.0)];
        let real = StaticMatrix::from_triplets(2, 2, &triplets).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        let stamp = |matrix: &mut ComplexMatrix, g: Value, b: Value| {
            matrix.clear_values();
            matrix.add(0, 0, Complex64::new(g, 0.0));
            matrix.add(1, 0, Complex64::new(0.0, b));
            matrix.add(0, 1, Complex64::new(0.0, b));
            matrix.add(1, 1, Complex64::new(1.0, 0.0));
        };
        let rhs = [Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        stamp(&mut matrix, 1.0, 1.0e-12);
        matrix.solve(&rhs).unwrap();
        stamp(&mut matrix, 1.0e-13, 1.0);
        let solution = matrix.solve(&rhs).unwrap();
        // Eliminating x1 = -j b x0 leaves (g + b^2) x0 = rhs0.
        let denominator = 1.0e-13 + 1.0;
        assert!((solution[0] - Complex64::new(1.0 / denominator, 0.0)).norm() <= 1.0e-12);
        assert!((solution[1] - Complex64::new(0.0, -1.0 / denominator)).norm() <= 1.0e-12);
    }

    fn complex_matrix_with_unexcited_block(k: Value) -> ComplexMatrix {
        let structure: [(usize, usize); 9] = [
            (0, 0),
            (1, 0),
            (1, 1),
            (2, 1),
            (2, 4),
            (3, 2),
            (3, 3),
            (4, 2),
            (4, 3),
        ];
        let real = StaticMatrix::from_triplets(5, 5, &structure.map(|(row, col)| (row, col, 0.0)))
            .unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        for (row, col, value) in [
            (0, 0, 1.0),
            (1, 0, -k),
            (1, 1, 1.0),
            (2, 1, -k),
            (2, 4, 1.0),
            (3, 2, 1.0),
            (3, 3, 1.0),
            (4, 2, 1.0),
            (4, 3, -1.0),
        ] {
            matrix.add_real(row, col, value);
        }
        matrix
    }

    /// Project `solution` of `matrix x = rhs`.
    fn complex_remnant_projection(
        matrix: &ComplexMatrix,
        solution: &[Complex64],
        rhs: &[Complex64],
    ) -> Option<Vec<Complex64>> {
        zero_complex_lu_remnants(
            &matrix.csc,
            &matrix.values,
            rhs,
            solution,
            ComplexSolveOp::Normal,
        )
    }

    /// LU rounding remnants in a block no excitation reaches fail the
    /// componentwise certificate, however small they are: each equation of
    /// the block has a zero right-hand side and only remnants in it. Zeroing
    /// them makes the block hold exactly, and the whole system then certifies.
    #[test]
    fn complex_remnant_block_is_projected_to_zero_and_then_certified() {
        let matrix = complex_matrix_with_unexcited_block(0.5);
        let one = Complex64::new(1.0, 0.0);
        let zero = Complex64::new(0.0, 0.0);
        let rhs = [one, zero, zero, zero, zero];
        let half = Complex64::new(0.5, 0.0);
        let quarter = Complex64::new(0.25, 0.0);
        let remnants = [
            one,
            half,
            Complex64::new(1.0e-33, 2.0e-34),
            Complex64::new(-2.0e-33, 0.0),
            quarter,
        ];
        let mut singletons = remnants;
        assert!(
            !canonicalize_complex_homogeneous_zero_constraints(
                &matrix.csc,
                &matrix.residual_layout,
                &matrix.values,
                &rhs,
                &mut singletons,
                ComplexSolveOp::Normal,
            ),
            "the block has no singleton equation"
        );
        assert!(
            !complex_certificate_accepts(&matrix, &remnants, &rhs),
            "the remnants fail the certificate before the projection"
        );

        let projected = complex_remnant_projection(&matrix, &remnants, &rhs)
            .expect("the block's coordinates are remnants");
        assert_eq!(projected, [one, half, zero, zero, quarter]);
        assert!(
            complex_certificate_accepts(&matrix, &projected, &rhs),
            "the projected solution is exact and certifies"
        );
        assert_eq!(
            complex_remnant_projection(&matrix, &projected, &rhs),
            None,
            "an exact solution has nothing to project"
        );
    }

    /// A coordinate below the threshold that an equation is made of is not a
    /// remnant, however small: `x1 = 1e-20*x0` is kept, and so is
    /// `x4 = 1e-20*x1`, whose own equation has nothing but small coordinates
    /// in it, while the unexcited block beside them is zeroed.
    #[test]
    fn complex_projection_keeps_a_small_coordinate_an_equation_needs() {
        let one = Complex64::new(1.0, 0.0);
        let zero = Complex64::new(0.0, 0.0);
        let rhs = [one, zero, zero, zero, zero];
        let small = 1.0e-20;
        let matrix = complex_matrix_with_unexcited_block(small);
        let x1 = Complex64::new(small, 0.0);
        let x4 = Complex64::new(small * small, 0.0);

        let solved = complex_matrix_with_unexcited_block(small)
            .solve(&rhs)
            .expect("the system is well posed");
        assert!(
            (solved[1] - x1).norm() <= 1.0e-12 * small,
            "the solve returns the small coordinate: {:?}",
            solved[1]
        );
        assert!((solved[4] - x4).norm() <= 1.0e-12 * x4.norm(), "{solved:?}");

        let exact = [one, x1, zero, zero, x4];
        assert!(complex_certificate_accepts(&matrix, &exact, &rhs));
        assert_eq!(
            complex_remnant_projection(&matrix, &exact, &rhs),
            None,
            "every small coordinate of the exact solution is needed"
        );

        let mut with_remnants = exact;
        with_remnants[2] = Complex64::new(1.0e-33, 0.0);
        with_remnants[3] = Complex64::new(-2.0e-33, 0.0);
        assert!(!complex_certificate_accepts(&matrix, &with_remnants, &rhs));
        let projected = complex_remnant_projection(&matrix, &with_remnants, &rhs)
            .expect("the block's coordinates are remnants");
        assert_eq!(projected, exact, "only the block is zeroed");
        assert!(complex_certificate_accepts(&matrix, &projected, &rhs));

        // Zeroing the small coordinates as well would not have certified: the
        // whole-system certificate is what refuses a wrong projection.
        let mut overzeroed = exact;
        overzeroed[1] = zero;
        overzeroed[4] = zero;
        assert!(!complex_certificate_accepts(&matrix, &overzeroed, &rhs));
    }

    /// The projection repairs rounding remnants only: a solve that is wrong
    /// in a coordinate that matters still fails after it.
    #[test]
    fn complex_projection_does_not_rescue_an_inaccurate_solve() {
        let matrix = complex_matrix_with_unexcited_block(0.5);
        let one = Complex64::new(1.0, 0.0);
        let zero = Complex64::new(0.0, 0.0);
        let rhs = [one, zero, zero, zero, zero];
        let inaccurate = [
            Complex64::new(1.0 + 1.0e-9, 0.0),
            Complex64::new(0.5, 0.0),
            Complex64::new(1.0e-33, 0.0),
            Complex64::new(-2.0e-33, 0.0),
            Complex64::new(0.25, 0.0),
        ];
        assert!(!complex_certificate_accepts(&matrix, &inaccurate, &rhs));
        let projected = complex_remnant_projection(&matrix, &inaccurate, &rhs)
            .expect("the block's coordinates are remnants");
        assert_eq!(&projected[2..4], [zero, zero]);
        assert!(
            !complex_certificate_accepts(&matrix, &projected, &rhs),
            "x0 is wrong by 1e-9 and stays wrong"
        );
    }

    #[test]
    fn complex_row_floors_rescue_only_physically_negligible_homogeneous_leakage() {
        let real = StaticMatrix::from_triplets(2, 2, &[(0, 0, 0.0), (1, 1, 0.0)]).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        matrix.add_real(0, 0, 1.0);
        matrix.add_real(1, 1, 1.0);
        let rhs = [Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        let mut residual = Vec::new();
        let mut denominator = Vec::new();
        let mut compensation = Vec::new();
        let mut row_nnz = Vec::new();
        let evaluate = |solution: &[Complex64],
                        floor: Option<&[Value]>,
                        residual: &mut Vec<Complex64>,
                        denominator: &mut Vec<Value>,
                        compensation: &mut Vec<Complex64>,
                        row_nnz: &mut Vec<usize>| {
            complex_componentwise_backward_error(
                &matrix.csc,
                &matrix.values,
                solution,
                &rhs,
                floor,
                residual,
                denominator,
                compensation,
                row_nnz,
                ComplexSolveOp::Normal,
            )
            .unwrap()
        };

        let negligible = [Complex64::new(1.0, 0.0), Complex64::new(1.0e-51, 0.0)];
        let strict = evaluate(
            &negligible,
            None,
            &mut residual,
            &mut denominator,
            &mut compensation,
            &mut row_nnz,
        );
        assert_eq!(strict.componentwise, 1.0);
        assert!(!strict.accepted());
        let source_floor = [0.0, 1.0];
        assert!(
            evaluate(
                &negligible,
                Some(&source_floor),
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
            )
            .accepted()
        );

        let material_source_error = [Complex64::new(1.0, 0.0), Complex64::new(1.0e-8, 0.0)];
        assert!(
            !evaluate(
                &material_source_error,
                Some(&source_floor),
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
            )
            .accepted()
        );
        let material_non_source_error = [
            Complex64::new(1.0 + 1.0e-8, 0.0),
            Complex64::new(1.0e-51, 0.0),
        ];
        assert!(
            !evaluate(
                &material_non_source_error,
                Some(&source_floor),
                &mut residual,
                &mut denominator,
                &mut compensation,
                &mut row_nnz,
            )
            .accepted()
        );

        matrix.solve(&rhs).expect("identity system factors");
        assert!(matches!(
            matrix.certify_solution(&negligible, &rhs),
            Err(SolverError::InaccurateSolution(_))
        ));
    }

    #[test]
    fn complex_row_floors_follow_row_equilibration() {
        let mut scaled = Vec::new();
        scale_complex_denominator_floor(&[0.0, 1.0, 4.0], &[2.0, 0.25, 8.0], &mut scaled).unwrap();
        assert_eq!(scaled, [0.0, 0.25, 32.0]);
        assert!(matches!(
            scale_complex_denominator_floor(&[1.0], &[1.0, 1.0], &mut scaled),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    #[test]
    fn complex_transpose_solves_reuse_the_factorization() {
        let real = StaticMatrix::from_triplets(
            3,
            3,
            &[
                (0, 0, 0.0),
                (0, 1, 0.0),
                (1, 0, 0.0),
                (1, 1, 0.0),
                (1, 2, 0.0),
                (2, 1, 0.0),
                (2, 2, 0.0),
            ],
        )
        .unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        let a = [
            [
                Complex64::new(4.0, 1.0),
                Complex64::new(-1.0, 0.5),
                Complex64::new(0.0, 0.0),
            ],
            [
                Complex64::new(2.0, -0.25),
                Complex64::new(5.0, -2.0),
                Complex64::new(0.75, 1.0),
            ],
            [
                Complex64::new(0.0, 0.0),
                Complex64::new(-0.5, 0.2),
                Complex64::new(3.0, 0.5),
            ],
        ];
        for (row, entries) in a.iter().enumerate() {
            for (col, &value) in entries.iter().enumerate() {
                if value != Complex64::new(0.0, 0.0) {
                    matrix.add(row, col, value);
                }
            }
        }
        let expected = [
            Complex64::new(0.25, -0.5),
            Complex64::new(-1.0, 0.75),
            Complex64::new(2.0, 0.125),
        ];
        let mut transpose_rhs = [Complex64::new(0.0, 0.0); 3];
        for equation in 0..3 {
            for variable in 0..3 {
                transpose_rhs[equation] += a[variable][equation] * expected[variable];
            }
        }

        let mut actual = Vec::new();
        matrix
            .solve_transpose_into(&transpose_rhs, &mut actual)
            .unwrap();
        for (&x, &want) in actual.iter().zip(&expected) {
            assert!((x - want).norm() <= 1.0e-12);
        }
        let mut batch_rhs = Vec::new();
        batch_rhs.extend_from_slice(&transpose_rhs);
        batch_rhs.extend(transpose_rhs.iter().map(|value| *value * 2.0));
        matrix
            .solve_many_transpose_into(&batch_rhs, 2, &mut actual)
            .unwrap();
        for (&x, &want) in actual[..3].iter().zip(&expected) {
            assert!((x - want).norm() <= 1.0e-12);
        }
        for (&x, &want) in actual[3..].iter().zip(&expected) {
            assert!((x - want * 2.0).norm() <= 2.0e-12);
        }
        assert!(matrix.factorization_valid);
    }

    #[test]
    fn complex_batched_solve_matches_reused_scalar_solves() {
        let real = StaticMatrix::from_triplets(
            2,
            2,
            &[(0, 0, 0.0), (0, 1, 0.0), (1, 0, 0.0), (1, 1, 0.0)],
        )
        .unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        matrix.add(0, 0, Complex64::new(4.0, 1.0));
        matrix.add(0, 1, Complex64::new(-1.0, 0.5));
        matrix.add(1, 0, Complex64::new(2.0, -0.25));
        matrix.add(1, 1, Complex64::new(5.0, -2.0));
        let rhs = [
            Complex64::new(1.0, 2.0),
            Complex64::new(-0.5, 0.75),
            Complex64::new(3.0, -1.0),
            Complex64::new(0.25, 2.5),
            Complex64::new(-2.0, 0.5),
            Complex64::new(1.25, -0.75),
        ];
        let mut actual = Vec::new();
        matrix.solve_many_into(&rhs, 3, &mut actual).unwrap();
        for rhs_index in 0..3 {
            let expected = matrix
                .solve(&rhs[rhs_index * 2..rhs_index * 2 + 2])
                .unwrap();
            for (&x, &want) in actual[rhs_index * 2..rhs_index * 2 + 2]
                .iter()
                .zip(&expected)
            {
                assert!((x - want).norm() <= 1.0e-12);
            }
        }
    }

    #[test]
    fn complex_operations_reject_nonfinite_and_rectangular_systems() {
        let real = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        matrix.add(0, 0, Complex64::new(Value::NAN, 0.0));
        assert!(matches!(
            matrix.solve(&[Complex64::new(1.0, 0.0)]),
            Err(SolverError::Overflow)
        ));

        matrix.clear_values();
        matrix.add_real(0, 0, 1.0);
        assert!(matches!(
            matrix.solve(&[Complex64::new(Value::INFINITY, 0.0)]),
            Err(SolverError::Overflow)
        ));
        assert!(matches!(
            matrix.multiply_vector(&[Complex64::new(0.0, Value::NAN)]),
            Err(SolverError::Overflow)
        ));

        let rectangular = StaticMatrix::from_triplets(1, 2, &[(0, 0, 1.0), (0, 1, 1.0)]).unwrap();
        let mut rectangular = ComplexMatrix::from_real_structure(&rectangular);
        assert!(matches!(
            rectangular.solve(&[Complex64::new(1.0, 0.0)]),
            Err(SolverError::InvalidCircuit(_))
        ));

        let mut checked = ComplexMatrix::from_real_structure(&real);
        checked.try_add_real(0, 0, 2.0).unwrap();
        assert!(matches!(
            checked.try_add(0, 0, Complex64::new(Value::NAN, 0.0)),
            Err(SolverError::Overflow)
        ));
        assert_eq!(
            checked.solve(&[Complex64::new(4.0, 0.0)]).unwrap()[0],
            Complex64::new(2.0, 0.0)
        );
    }

    #[test]
    fn checked_triplet_api_preserves_storage_invariants() {
        let mut matrix = TripletMatrix::new(2);
        matrix.try_push(0, 0, 1.0).unwrap();
        matrix.try_push(1, 1, 2.0).unwrap();
        assert!(matches!(
            matrix.try_push(2, 0, 3.0),
            Err(SolverError::InvalidCircuit(_))
        ));
        assert!(matches!(
            matrix.try_push(0, 1, Value::NAN),
            Err(SolverError::Overflow)
        ));
        assert_eq!(matrix.shape(), (2, 2));
        assert_eq!(
            matrix.entries().collect::<Vec<_>>(),
            vec![(0, 0, 1.0), (1, 1, 2.0)]
        );

        assert!(matches!(
            StaticMatrix::from_triplets(1, 1, &[(0, 0, Value::NAN)]),
            Err(SolverError::Overflow)
        ));
        let mut checked = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).unwrap();
        checked.try_add(0, 0, 2.0).unwrap();
        assert!(matches!(
            checked.try_add(0, 0, Value::INFINITY),
            Err(SolverError::Overflow)
        ));
        assert_relative_solution(&checked.solve(&[4.0]).unwrap(), &[2.0]);
    }

    #[test]
    fn real_row_and_column_entries_keep_orientation_and_structural_zeros() {
        let mut matrix =
            StaticMatrix::from_triplets(3, 3, &[(2, 0, 0.), (0, 0, 0.), (1, 1, 0.), (0, 2, 0.)])
                .unwrap();
        matrix.add(2, 0, 2.);
        matrix.add(0, 2, -3.);
        matrix.add(1, 1, 1.);
        matrix.solve(&[3., 1., 2.]).unwrap();
        assert_eq!(
            matrix.column_entries(0).unwrap().collect::<Vec<_>>(),
            [(0, 0.), (2, 2.)]
        );
        assert_eq!(
            matrix.row_entries(0).unwrap().collect::<Vec<_>>(),
            [(0, 0.), (2, -3.)]
        );
        assert!(matrix.row_entries(3).is_err());
        assert!(matrix.column_entries(3).is_err());
        matrix.add(1, 0, 2.);
        assert!(matrix.row_entries(0).is_err());
        assert!(matrix.column_entries(0).is_err());
    }

    #[test]
    fn complex_stored_entry_visitor_is_deterministic_and_keeps_structural_zeros() {
        let real = StaticMatrix::from_triplets(
            3,
            3,
            &[(2, 0, 0.0), (0, 0, 0.0), (1, 1, 0.0), (0, 2, 0.0)],
        )
        .unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&real);
        matrix.add(2, 0, Complex64::new(2.0, -1.0));
        matrix.add(0, 2, Complex64::new(-3.0, 0.5));

        let mut visited = Vec::new();
        matrix.for_each_stored(|row, column, value| visited.push((row, column, value)));
        assert_eq!(
            visited,
            vec![
                (0, 0, Complex64::new(0.0, 0.0)),
                (2, 0, Complex64::new(2.0, -1.0)),
                (1, 1, Complex64::new(0.0, 0.0)),
                (0, 2, Complex64::new(-3.0, 0.5)),
            ]
        );
        assert_eq!(
            matrix.row_entries(0).unwrap().collect::<Vec<_>>(),
            [
                (0, Complex64::new(0.0, 0.0)),
                (2, Complex64::new(-3.0, 0.5))
            ]
        );
        assert!(matrix.row_entries(3).is_err());
        assert_eq!(
            matrix.column_entries(0).unwrap().collect::<Vec<_>>(),
            [(0, Complex64::ZERO), (2, Complex64::new(2.0, -1.0))]
        );
        assert!(matrix.column_entries(3).is_err());
        matrix.add_real(1, 1, 3.0);
        let before = matrix.row_entries(0).unwrap().collect::<Vec<_>>();
        matrix.solve(&[Complex64::new(1.0, 0.0); 3]).unwrap();
        assert_eq!(matrix.row_entries(0).unwrap().collect::<Vec<_>>(), before);
        matrix.add_real(0, 2, 1.0);
        assert_eq!(
            matrix.row_entries(0).unwrap().nth(1).unwrap().1,
            Complex64::new(-2.0, 0.5)
        );
        assert_eq!(
            matrix.column_entries(2).unwrap().next(),
            Some((0, Complex64::new(-2.0, 0.5)))
        );
        matrix.add_real(2, 1, 1.);
        assert!(matrix.column_entries(0).is_err());
    }

    #[test]
    fn transpose_entry_visitor_certificate_maps_and_rejects_false_convergence() {
        let entries = [
            (0, 0, Complex64::new(2.0, 1.0)),
            (0, 1, Complex64::new(-1.0, 2.0)),
            (1, 0, Complex64::new(0.5, -1.0)),
            (1, 2, Complex64::new(3.0, -0.25)),
        ];
        let visit = |visitor: &mut dyn FnMut(usize, usize, Complex64)| {
            for &(row, column, value) in &entries {
                visitor(row, column, value);
            }
        };
        let transposed_solution = [Complex64::new(1.0, -0.25), Complex64::new(-0.5, 2.0)];
        let mut transpose_rhs = [Complex64::new(0.0, 0.0); 3];
        for &(row, column, value) in &entries {
            transpose_rhs[column] += value * transposed_solution[row];
        }
        certify_complex_transpose_solution_by_entry_visitor(
            2,
            3,
            &transposed_solution,
            &transpose_rhs,
            visit,
        )
        .expect("the transposed entry stream must certify");

        let epsilon = 1.0e-12;
        let weak_entries = [
            (0, 0, Complex64::new(1.0, 0.0)),
            (0, 1, Complex64::new(epsilon, 0.0)),
            (1, 0, Complex64::new(epsilon, 0.0)),
            (1, 1, Complex64::new(1.0, 0.0)),
        ];
        let visit_weak_entries = |visitor: &mut dyn FnMut(usize, usize, Complex64)| {
            for &(row, column, value) in &weak_entries {
                visitor(row, column, value);
            }
        };
        let rhs = [Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        let false_solution = [Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        let error = certify_complex_transpose_solution_by_entry_visitor(
            2,
            2,
            &false_solution,
            &rhs,
            visit_weak_entries,
        )
        .expect_err("a globally tiny residual must not hide a wholly wrong equation");
        let SolverError::InaccurateSolution(componentwise_error) = error else {
            panic!("expected componentwise rejection, got {error}");
        };
        assert_eq!(componentwise_error, 1.0);

        let report = analyze_complex_transpose_solution_by_entry_visitor(
            2,
            2,
            &false_solution,
            &rhs,
            visit_weak_entries,
        )
        .expect("finite false convergence must produce refinement evidence");
        assert!(!report.is_accepted());
        assert_eq!(report.componentwise_error(), 1.0);
        assert_eq!(report.residual()[0], Complex64::new(0.0, 0.0));
        assert_eq!(report.residual()[1], Complex64::new(-epsilon, 0.0));
        assert!(report.acceptance_ratio() > 1.0);
        assert!(
            report.refinement_row_scale(1).unwrap() > report.refinement_row_scale(0).unwrap(),
            "the weak equation must receive the larger refinement weight"
        );
        assert_eq!(report.refinement_row_scale(2), None);

        let denominator = 1.0 - epsilon * epsilon;
        let analytic_solution = [
            Complex64::new(1.0 / denominator, 0.0),
            Complex64::new(-epsilon / denominator, 0.0),
        ];
        certify_complex_transpose_solution_by_entry_visitor(
            2,
            2,
            &analytic_solution,
            &rhs,
            visit_weak_entries,
        )
        .expect("the analytic weak-coupling solution must certify");
    }

    #[test]
    fn transpose_entry_visitor_certificate_retains_duplicate_contributions_at_max_scale() {
        let duplicate_entries = [
            (0, 0, Complex64::new(2.0, 0.0)),
            (0, 0, Complex64::new(-1.0, 0.0)),
        ];
        certify_complex_transpose_solution_by_entry_visitor(
            1,
            1,
            &[Complex64::new(3.0, 0.0)],
            &[Complex64::new(3.0, 0.0)],
            |visitor| {
                for &(row, column, value) in &duplicate_entries {
                    visitor(row, column, value);
                }
            },
        )
        .expect("duplicate physical contributions must remain certifiable");

        certify_complex_transpose_solution_by_entry_visitor(
            1,
            1,
            &[Complex64::new(1.0, 0.0)],
            &[Complex64::new(0.0, 0.0)],
            |visitor| {
                visitor(0, 0, Complex64::new(Value::MAX, 0.0));
                visitor(0, 0, Complex64::new(-Value::MAX, 0.0));
            },
        )
        .expect("a finite MAX-scale cancellation must survive denominator saturation");
    }

    #[test]
    fn transpose_entry_visitor_certificate_rejects_subnormal_weak_equation() {
        let min_subnormal = Value::from_bits(1);
        let full_scale_result = certify_complex_transpose_solution_by_entry_visitor(
            2,
            2,
            &[Complex64::new(1.0, 0.0), Complex64::new(1.0, 0.0)],
            &[Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)],
            |visitor| {
                visitor(0, 0, Complex64::new(1.0, 0.0));
                visitor(1, 1, Complex64::new(min_subnormal, 0.0));
            },
        );

        assert!(matches!(
            full_scale_result,
            Err(SolverError::InaccurateSolution(error)) if error == 1.0
        ));

        let rounded_to_zero_result = certify_complex_transpose_solution_by_entry_visitor(
            2,
            2,
            &[Complex64::new(1.0, 0.0), Complex64::new(0.5, 0.0)],
            &[Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)],
            |visitor| {
                visitor(0, 0, Complex64::new(1.0, 0.0));
                visitor(1, 1, Complex64::new(min_subnormal, 0.0));
            },
        );
        assert!(matches!(
            rounded_to_zero_result,
            Err(SolverError::InaccurateSolution(error)) if error == Value::MAX
        ));

        let rounded_to_rhs_result = certify_complex_transpose_solution_by_entry_visitor(
            2,
            2,
            &[Complex64::new(1.0, 0.0), Complex64::new(0.75, 0.0)],
            &[Complex64::new(1.0, 0.0), Complex64::new(min_subnormal, 0.0)],
            |visitor| {
                visitor(0, 0, Complex64::new(1.0, 0.0));
                visitor(1, 1, Complex64::new(min_subnormal, 0.0));
            },
        );
        assert!(matches!(
            rounded_to_rhs_result,
            Err(SolverError::InaccurateSolution(error)) if error == Value::MAX
        ));
    }

    /// A balanced cell: a differential pair `y0 = -y1 = 0.5` drives the
    /// common node `y2` through `-y0 - y1`, which cancels exactly, and `y3`
    /// hangs off `y2` alone. Both common unknowns are zero, and the last
    /// equation's weight is whatever noise they carry.
    fn balanced_cell(visitor: &mut dyn FnMut(usize, usize, Complex64)) {
        let equations: [&[(usize, Value)]; 4] = [
            &[(0, 2.0), (2, -1.0)],
            &[(1, 2.0), (2, -1.0)],
            &[(0, -1.0), (1, -1.0), (2, 3.0), (3, -1.0)],
            &[(2, -1.0), (3, 2.0)],
        ];
        for (equation, coefficients) in equations.into_iter().enumerate() {
            for &(unknown, value) in coefficients {
                // The certificate reads A^T*x=b, so the equation is the column.
                visitor(unknown, equation, Complex64::new(value, 0.0));
            }
        }
    }

    const BALANCED_CELL_RHS: [Complex64; 4] = [
        Complex64::new(1.0, 0.0),
        Complex64::new(-1.0, 0.0),
        Complex64::new(0.0, 0.0),
        Complex64::new(0.0, 0.0),
    ];

    #[test]
    fn transpose_entry_visitor_certificate_accepts_a_balanced_row_whose_weight_is_roundoff() {
        // Noise at the common node, the size a solve leaves where two equal
        // currents cancel. The last equation's residual is a third of its
        // weight, so a pure componentwise test refuses this candidate, but
        // both are far below roundoff of the equation's own coefficients.
        let noise = Value::powi(2.0, -140);
        let candidate = [
            Complex64::new(0.5, 0.0),
            Complex64::new(-0.5, 0.0),
            Complex64::new(noise, 0.0),
            Complex64::new(noise, 0.0),
        ];
        let report = analyze_complex_transpose_solution_by_entry_visitor(
            4,
            4,
            &candidate,
            &BALANCED_CELL_RHS,
            balanced_cell,
        )
        .expect("finite candidate");
        assert_eq!(report.residual()[3], Complex64::new(-noise, 0.0));
        assert!(report.is_accepted(), "{}", report.componentwise_error());
        assert!(report.componentwise_error() < 1.0e-25);
        certify_complex_transpose_solution_by_entry_visitor(
            4,
            4,
            &candidate,
            &BALANCED_CELL_RHS,
            balanced_cell,
        )
        .expect("a balanced cell's roundoff row certifies");
    }

    #[test]
    fn transpose_entry_visitor_certificate_still_rejects_a_wrong_unknown_in_a_weighted_row() {
        let exact = [
            Complex64::new(0.5, 0.0),
            Complex64::new(-0.5, 0.0),
            Complex64::new(0.0, 0.0),
            Complex64::new(0.0, 0.0),
        ];
        certify_complex_transpose_solution_by_entry_visitor(
            4,
            4,
            &exact,
            &BALANCED_CELL_RHS,
            balanced_cell,
        )
        .expect("the exact balanced solution certifies");

        // One part in 1e9 on a driven unknown: its equations have real
        // weight, so they are judged componentwise and refuse it.
        let mut skewed = exact;
        skewed[0] *= 1.0 + 1.0e-9;
        let error = certify_complex_transpose_solution_by_entry_visitor(
            4,
            4,
            &skewed,
            &BALANCED_CELL_RHS,
            balanced_cell,
        )
        .expect_err("a perturbed driven unknown is refused");
        let SolverError::InaccurateSolution(componentwise_error) = error else {
            panic!("expected componentwise rejection, got {error}");
        };
        assert!(componentwise_error > 1.0e-10, "{componentwise_error}");

        // A common-node response well above roundoff gives the last equation
        // real weight, and the wrong ratio between its unknowns is refused.
        let mut unbalanced = exact;
        unbalanced[2] = Complex64::new(1.0e-9, 0.0);
        unbalanced[3] = Complex64::new(1.0e-9, 0.0);
        let error = certify_complex_transpose_solution_by_entry_visitor(
            4,
            4,
            &unbalanced,
            &BALANCED_CELL_RHS,
            balanced_cell,
        )
        .expect_err("a common-node response above roundoff is judged componentwise");
        let SolverError::InaccurateSolution(componentwise_error) = error else {
            panic!("expected componentwise rejection, got {error}");
        };
        assert!(componentwise_error > 0.1, "{componentwise_error}");
    }

    #[test]
    fn transpose_report_refinement_scales_remain_finite_at_binary64_extremes() {
        let report = ComplexTransposeBackwardErrorReport {
            residual: vec![Complex64::new(0.0, 0.0); 4],
            denominator: vec![0.0, Value::from_bits(1), Value::MAX, 1.0],
            row_nnz: vec![0, 1, 1, usize::MAX],
            componentwise_error: 0.0,
            acceptance_ratio: 0.0,
            accepted: true,
        };

        assert_eq!(report.refinement_row_scale(0), Some(1.0));
        for row in 1..4 {
            let scale = report.refinement_row_scale(row).unwrap();
            assert!(scale.is_finite() && scale > 0.0);
            assert!(scale.recip().is_finite() && scale.recip() > 0.0);
        }
        assert_eq!(report.refinement_row_scale(4), None);
    }

    #[test]
    fn transpose_entry_visitor_certificate_fails_closed_on_invalid_or_nonfinite_data() {
        let zero = Complex64::new(0.0, 0.0);
        let one = Complex64::new(1.0, 0.0);
        assert!(matches!(
            certify_complex_transpose_solution_by_entry_visitor(1, 1, &[], &[zero], |_| {},),
            Err(SolverError::InvalidCircuit(_))
        ));
        assert!(matches!(
            certify_complex_transpose_solution_by_entry_visitor(
                1,
                1,
                &[Complex64::new(Value::NAN, 0.0)],
                &[zero],
                |_| {},
            ),
            Err(SolverError::Overflow)
        ));
        assert!(matches!(
            certify_complex_transpose_solution_by_entry_visitor(
                1,
                1,
                &[one],
                &[Complex64::new(Value::INFINITY, 0.0)],
                |_| {},
            ),
            Err(SolverError::Overflow)
        ));
        assert!(matches!(
            certify_complex_transpose_solution_by_entry_visitor(1, 1, &[one], &[zero], |visitor| {
                visitor(1, 0, one)
            },),
            Err(SolverError::InvalidCircuit(_))
        ));
        assert!(matches!(
            certify_complex_transpose_solution_by_entry_visitor(1, 1, &[one], &[zero], |visitor| {
                visitor(0, 0, Complex64::new(Value::NEG_INFINITY, 0.0))
            },),
            Err(SolverError::Overflow)
        ));
        assert!(matches!(
            certify_complex_transpose_solution_by_entry_visitor(1, 1, &[one], &[zero], |visitor| {
                visitor(0, 0, Complex64::new(Value::MAX, 0.0));
                visitor(0, 0, Complex64::new(Value::MAX, 0.0));
            },),
            Err(SolverError::Overflow)
        ));
    }

    #[test]
    fn dense_fallback_is_scale_invariant_and_validates_shape() {
        let mut matrix = StaticMatrix::from_triplets(1, 1, &[(0, 0, 1.0e-300)]).unwrap();
        assert_relative_solution(&matrix.solve_dense(&[2.0e-300]).unwrap(), &[2.0]);

        assert!(matches!(
            DenseFactors::eliminate(vec![vec![1.0, 0.0]], &mut [1.0]),
            Err(SolverError::InvalidCircuit(_))
        ));
        assert!(matches!(
            DenseFactors::eliminate(vec![vec![Value::NAN]], &mut [1.0]),
            Err(SolverError::Overflow)
        ));
    }

    #[test]
    fn auto_retries_klu_after_a_numeric_factorization_failure() {
        let mut matrix = StaticMatrix::from_triplets_with_options(
            1,
            1,
            &[(0, 0, 1.0)],
            SolverOptions {
                real_backend: RealSolverBackend::Auto,
                ..SolverOptions::default()
            },
        )
        .unwrap();

        matrix.clear_values();
        matrix.add(0, 0, Value::NAN);
        assert!(matches!(matrix.solve(&[1.0]), Err(SolverError::Overflow)));

        matrix.clear_values();
        matrix.add(0, 0, 2.0);
        assert_relative_solution(&matrix.solve(&[4.0]).unwrap(), &[2.0]);
    }
}
