//! KLU-class sparse LU for circuit matrices.
//!
//! Circuit Newton loops factor the *same sparsity pattern* hundreds of
//! thousands of times with changing values. This solver exploits that:
//!
//! * **analyze** — maximum structural matching, block-triangular form (BTF),
//!   then fill-reducing AMD inside each irreducible diagonal block, computed
//!   once per pattern;
//! * **factor** — left-looking Gilbert–Peierls LU with
//!   diagonal-preference threshold pivoting (KLU's default bias keeps
//!   circuit diagonals as pivots whenever they are within `PIVOT_TOL`
//!   of the column maximum, which keeps the pivot sequence reusable);
//! * **refactor** — the hot path: values-only replay over the frozen
//!   L/U pattern with the stored pivots — no symbolic work, no pivot
//!   search, no allocation. Factors with heavy fill are replayed in blocks
//!   ([`supernodes`]), the rest column by column, and large ones are shared
//!   among threads ([`subtrees`]), the solves with them too. A pivot-growth
//!   alarm falls back to a fresh full factorization (and the caller may fall
//!   back further).
//!
//! A solver analyzed for any pivots ([`KluSolver::analyze_for_any_pivots`])
//! orders its columns so that no choice of pivot rows can fill the factors
//! beyond a fixed bound; `PartialPivotLu` builds on it.
//!
//! This is the default real-valued backend (`RSPICE_SOLVER=faer` opts
//! out). Kernel conventions, all benchmark-gated (`rspice-bench klu`):
//! u32 row indices (half the index bandwidth), a precomputed pivot-space
//! scatter map for A's values, paired-slice iteration for bounds-check
//! elision, reciprocal pivot scaling (the contiguous multiplies
//! autovectorize — the gather/scatter loops themselves cannot, which is
//! also why KLU-class solvers are famously non-BLAS), and an
//! allocation-free solve path.

use crate::team::{SharedTeam, WorkerTeam};
use crate::{SolverError, Value};

mod steps;
mod subtrees;
mod supernodes;

use steps::Steps;
use subtrees::{Shared, TreePlan};
use supernodes::{Pattern, larger, scaled_entry};

#[inline]
fn finite_reciprocal_scale(max_abs: Value) -> Value {
    debug_assert!(max_abs.is_finite() && max_abs > 0.0);
    let small_number = Value::MIN_POSITIVE / Value::EPSILON;
    let large_number = 1.0 / small_number;
    (1.0 / max_abs).clamp(small_number, large_number)
}

#[inline]
fn reserve_for<T>(values: &mut Vec<T>, additional: usize) -> Result<(), SolverError> {
    values
        .try_reserve(additional)
        .map_err(|_| SolverError::OutOfMemory)
}

#[inline]
fn resize_fallible<T: Clone>(
    values: &mut Vec<T>,
    new_len: usize,
    value: T,
) -> Result<(), SolverError> {
    if new_len > values.len() {
        reserve_for(values, new_len - values.len())?;
    }
    values.resize(new_len, value);
    Ok(())
}

/// KLU's default partial-pivoting tolerance: the diagonal entry is kept
/// as the pivot when `|diag| >= PIVOT_TOL * colmax`.
const PIVOT_TOL: Value = 1e-3;

/// Refactor pivot-growth alarm. Reusing a stable pivot sequence is the KLU
/// hot path; the solve-level backward-error check remains the final authority
/// on accuracy and triggers the supernodal fallback when necessary. A Newton
/// solve keeps every nonzero pivot instead; see
/// [`KluSolver::refactor_keeping_nonzero_pivots`].
const REFACTOR_PIVOT_TOL: Value = 1e-8;

/// A pivot below this fraction of its column's largest scaled entry has lost
/// all but about four of its digits to cancellation. Rounding in the stamped
/// sums can then move the solution by more than `eps / 1e-12`, about 2e-4
/// relative, a fifth of SPICE's default RELTOL: a cluster of 10 mOhm links
/// held by picosiemens otherwise settles 0.7% off.
pub(crate) const CANCELLED_PIVOT_RATIO: Value = 1e-12;

/// A pivot search is not weighed against fewer refinement steps than this.
const FEWEST_REPAIRS: u32 = 4;

/// Reciprocal pivot growth below `sqrt(eps)` marks a pivot sequence that
/// threshold pivoting chose to the factors' numerical damage.
#[inline]
fn damaging_growth(reciprocal_pivot_growth: Value) -> bool {
    reciprocal_pivot_growth < Value::EPSILON.sqrt()
}

/// What a fill-reducing column order assumes about the pivot rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FillOrdering {
    /// Each column pivots on its matched row: minimum degree on the pattern
    /// of `A + A^T`. The least fill, as long as the pivots stay there.
    MatchedPivots,
    /// Each column pivots on any row: approximate minimum degree on the
    /// pattern of `A^T A` (Davis, Gilbert, Larimore and Ng, 2004), whose
    /// Cholesky factor holds the pattern of U for every sequence of row
    /// interchanges (George and Ng, 1985).
    AnyPivots,
}

/// Numeric quality indicators for the current factorization.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct KluDiagnostics {
    /// Smallest ratio of the largest scaled input entry to the largest U
    /// entry in the corresponding factor column. Values near zero indicate
    /// damaging element growth.
    pub reciprocal_pivot_growth: Value,
    /// Cheap reciprocal-condition proxy formed from the smallest and largest
    /// absolute U diagonal entries. This is conservative enough for backend
    /// routing but is not a replacement for a full condition estimator.
    pub diagonal_rcond: Value,
    /// Smallest absolute pivot in the row-equilibrated factorization.
    pub min_abs_pivot: Value,
    /// Largest absolute pivot in the row-equilibrated factorization.
    pub max_abs_pivot: Value,
}

/// What the pivots at hand have cost in repairs: refinement steps for solves
/// whose backward error they left too large.
///
/// Replayed pivots grow poor as the matrix leaves the values they were chosen
/// for. An inductor's branch has no diagonal at the operating point, and a
/// switch changes its conductance a billionfold. Their solves stay correct, at
/// the price of a refinement step each, so once those steps come to the work of
/// another pivot search, the next factorization makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PivotRepairs {
    /// The refinement steps since a search was last made for their sake.
    pub steps: u32,
    /// How many searches' work the steps are to come to before the next one:
    /// one, and twice as many after each that chose the same pivots again.
    pub patience: u32,
}

impl Default for PivotRepairs {
    fn default() -> Self {
        Self {
            steps: 0,
            patience: 1,
        }
    }
}

/// Accepted numeric factors, in their original elimination order.
///
/// Symbolic analysis and scratch buffers are reconstructed from the live
/// matrix. Keeping the factor-time scaling and actual L/U values preserves
/// both an unchanged-matrix solve and subsequent values-only refactors.
/// The enclosing sparse-solver checkpoint owns the wire-format version.
#[derive(Debug, Clone, PartialEq)]
pub struct KluNumericCheckpoint {
    /// Original row at each pivot position.
    pub row_perm: Vec<u32>,
    /// Strict-lower CSC column boundaries.
    pub l_col_ptr: Vec<usize>,
    /// Strict-lower pivot-space row indices in elimination order.
    pub l_rows: Vec<u32>,
    /// Strict-lower coefficients; the unit diagonal is implicit.
    pub l_values: Vec<Value>,
    /// Upper CSC column boundaries.
    pub u_col_ptr: Vec<usize>,
    /// Upper pivot-space row indices, with the diagonal last in each column.
    pub u_rows: Vec<u32>,
    /// Upper coefficients, including the nonzero diagonal.
    pub u_values: Vec<Value>,
    /// Factor-time row scaling indexed by original row.
    pub row_scale: Vec<Value>,
    /// Retained factorization quality indicators used by later refactors.
    pub diagnostics: KluDiagnostics,
    /// What decides when the pivots are searched for again.
    pub repairs: PivotRepairs,
}

impl KluNumericCheckpoint {
    /// Validate every index used by triangular solves and values-only refactors.
    pub fn validate(&self, dimension: usize) -> Result<(), SolverError> {
        let invalid =
            |detail: &str| SolverError::InvalidCircuit(format!("invalid KLU checkpoint: {detail}"));
        let n = dimension;
        if n == 0
            || n > u32::MAX as usize
            || self.row_perm.len() != n
            || self.row_scale.len() != n
            || n.checked_add(1) != Some(self.l_col_ptr.len())
            || n.checked_add(1) != Some(self.u_col_ptr.len())
        {
            return Err(invalid("dimension mismatch"));
        }
        if self.repairs.patience == 0 {
            return Err(invalid("a pivot search is due after no work"));
        }
        let mut seen = Vec::new();
        resize_fallible(&mut seen, n, false)?;
        for &row in &self.row_perm {
            let row = row as usize;
            if row >= n || seen[row] {
                return Err(invalid("pivot rows are not a permutation"));
            }
            seen[row] = true;
        }
        let mut row_seen = Vec::new();
        resize_fallible(&mut row_seen, n, usize::MAX)?;
        for (lower, ptr, rows, values) in [
            (true, &self.l_col_ptr, &self.l_rows, &self.l_values),
            (false, &self.u_col_ptr, &self.u_rows, &self.u_values),
        ] {
            if ptr[0] != 0
                || ptr[n] != rows.len()
                || rows.len() != values.len()
                || ptr.windows(2).any(|pair| pair[0] > pair[1])
                || values.iter().any(|value| !value.is_finite())
            {
                return Err(invalid("factor shape or values"));
            }
            row_seen.fill(usize::MAX);
            for col in 0..n {
                let (begin, end) = (ptr[col], ptr[col + 1]);
                if !lower
                    && (begin == end || rows[end - 1] as usize != col || values[end - 1] == 0.0)
                {
                    return Err(invalid("upper diagonal must be nonzero and stored last"));
                }
                for &row in &rows[begin..end] {
                    let row = row as usize;
                    if row >= n
                        || row_seen[row] == col
                        || (lower && row <= col)
                        || (!lower && row > col)
                    {
                        return Err(invalid("factor is not triangular or has duplicate rows"));
                    }
                    row_seen[row] = col;
                }
            }
        }
        let d = self.diagnostics;
        if self
            .row_scale
            .iter()
            .any(|value| !value.is_finite() || *value <= 0.0)
            || [
                d.reciprocal_pivot_growth,
                d.diagonal_rcond,
                d.min_abs_pivot,
                d.max_abs_pivot,
            ]
            .iter()
            .any(|value| !value.is_finite() || *value < 0.0)
            || d.diagonal_rcond > 1.0
            || d.min_abs_pivot == 0.0
            || d.max_abs_pivot < d.min_abs_pivot
        {
            return Err(invalid("row scaling or numeric diagnostics"));
        }
        Ok(())
    }
}

/// The current factors, for a caller that keeps many factorizations of one
/// pattern and solves with them itself.
///
/// With `P` the rows in `row_perm`'s order, `Q` the columns in `col_perm`'s
/// and `S` the diagonal of `row_scale`, `P*S*A*Q = L*U`.
#[derive(Debug, Clone, Copy)]
pub struct KluFactors<'a> {
    /// Original row at each pivot position.
    pub row_perm: &'a [u32],
    /// Original column at each pivot position.
    pub col_perm: &'a [u32],
    /// Row scaling indexed by original row.
    pub row_scale: &'a [Value],
    /// Column boundaries of the strictly lower factor.
    pub l_col_ptr: &'a [usize],
    /// Its pivot positions; the unit diagonal is implicit.
    pub l_rows: &'a [u32],
    /// Its coefficients.
    pub l_values: &'a [Value],
    /// Column boundaries of the upper factor.
    pub u_col_ptr: &'a [usize],
    /// Its pivot positions, each column's diagonal last.
    pub u_rows: &'a [u32],
    /// Its coefficients.
    pub u_values: &'a [Value],
}

/// How values-only refactorizations replay the current L/U pattern.
#[derive(Debug, Default)]
enum Replay {
    /// No refactorization has replayed this pattern yet.
    #[default]
    Undecided,
    /// By a plan from the next refactorization on, if one pays. The first
    /// replay goes by columns, so a pattern that is re-pivoted at once never
    /// pays for a plan.
    PlanNext,
    /// Column by column: the factors are sparse, and small.
    Columns,
    Planned(Box<TreePlan>),
}

/// The steps of the current L/U pattern, for [`KluSolver::replay_in_steps`].
#[derive(Debug)]
enum Listing {
    /// Not listed after so many solves. A pattern that is soon given up never
    /// pays for its list.
    After(u32),
    Listed(Box<Steps>),
    /// Never: the pattern is too large, or has a plan of its own.
    Declined,
}

impl Default for Listing {
    fn default() -> Self {
        Self::After(0)
    }
}

#[derive(Debug, Default)]
struct FactorWorkspace {
    /// The pivot position of each original row, or `u32::MAX` before it
    /// pivots.
    pinv: Vec<u32>,
    p_row: Vec<u32>,
    l_ptr: Vec<usize>,
    l_rows: Vec<u32>,
    l_vals: Vec<Value>,
    u_ptr: Vec<usize>,
    u_pos: Vec<u32>,
    u_vals: Vec<Value>,
    u_diag_recip: Vec<Value>,
    x: Vec<Value>,
    flag: Vec<u32>,
    topo: Vec<u32>,
    dfs_stack: Vec<(u32, usize)>,
    nonpivot_rows: Vec<u32>,
    last: LastPattern,
}

/// The pattern the last full factorization found, which the next one reads
/// where its own pivots leave a column's search unchanged.
#[derive(Debug, Default)]
struct LastPattern {
    l_ptr: Vec<usize>,
    /// L's rows, in original row indices.
    l_rows: Vec<u32>,
    u_ptr: Vec<usize>,
    /// The pivot positions of U's rows, each column's diagonal last.
    u_pos: Vec<u32>,
    pivot_rows: Vec<u32>,
    /// The columns whose pivot or L pattern is no longer the last one's.
    changed: Vec<bool>,
}

impl LastPattern {
    /// Whether a search of column `j` would find the last pattern again. It
    /// would when it still meets each row it met then unpivoted or as the
    /// pivot of the same column, and those columns hold the same rows of L.
    fn holds(&self, j: usize, pinv: &[u32]) -> bool {
        self.eliminating(j)
            .iter()
            .all(|&k| !self.changed[k as usize])
            && pinv[self.pivot_rows[j] as usize] == u32::MAX
            && self
                .below(j)
                .iter()
                .all(|&row| pinv[row as usize] == u32::MAX)
    }

    /// The pivots that eliminate column `j`, in an order of elimination.
    fn eliminating(&self, j: usize) -> &[u32] {
        &self.u_pos[self.u_ptr[j]..self.u_ptr[j + 1] - 1]
    }

    /// The rows of column `j` in L.
    fn below(&self, j: usize) -> &[u32] {
        &self.l_rows[self.l_ptr[j]..self.l_ptr[j + 1]]
    }

    /// Whether column `j`, just searched under stamp `j + 1`, has the pivot
    /// and the rows of L it had.
    fn matches(&self, j: usize, pivot_row: usize, l_len: usize, flag: &[u32]) -> bool {
        self.pivot_rows[j] as usize == pivot_row
            && self.below(j).len() == l_len
            && self
                .below(j)
                .iter()
                .all(|&row| flag[row as usize] as usize == j + 1)
    }
}

/// Sparse LU with a reusable pivot sequence.
#[derive(Debug, Default)]
pub struct KluSolver {
    n: usize,
    pivot_tolerance: Value,
    absolute_pivot_tolerance: Value,
    /// Validated CSC column pointers for the analyzed matrix. Keeping these
    /// with the factorization makes a values-only refactor structurally safe:
    /// callers cannot accidentally replay values against another pattern.
    a_col_ptr: Vec<usize>,
    /// Original CSC row indices narrowed after validation. Full re-pivoting
    /// needs the original rows; storing them here also removes a pointer-sized
    /// row-index load from the cold factorization path.
    a_rows: Vec<u32>,
    /// Fill-reducing column order: pivot column k eliminates original
    /// column `col_perm[k]`.
    col_perm: Vec<u32>,
    /// Structural transversal: preferred pivot row for each original column.
    matched_row_for_col: Vec<u32>,
    /// The pivot row ngspice's MNA preorder gives an original column, or
    /// `u32::MAX`: set from the values of each fresh factorization
    /// ([`Self::update_twin_pivots`]) and preferred over the transversal.
    twin_row_for_col: Vec<u32>,
    /// Preorder workspace: the original column at each position.
    twin_col_at: Vec<u32>,
    /// Whether a full factorization prefers the pivot rows of the one before
    /// it to the transversal and the preorder.
    prefers_last_pivots: bool,
    /// BTF block identifier for every original row and column. Numeric pivots
    /// are restricted to the current diagonal block.
    row_block: Vec<u32>,
    col_block: Vec<u32>,
    /// Number of irreducible blocks. Zero means matching failed and numeric
    /// factorization uses unrestricted pivots before reporting singularity.
    block_count: usize,
    /// Pivot row order: pivot position k sits on original row
    /// `row_perm[k]`.
    row_perm: Vec<u32>,
    /// Unit-lower-triangular L in CSC over *pivot-space* rows, strictly
    /// below the diagonal (the implicit unit diagonal is not stored).
    /// Row indices are `u32` — half the index memory traffic of `usize`
    /// in the gather/scatter inner loops (n is bounded far below 2³²).
    l_col_ptr: Vec<usize>,
    l_rows: Vec<u32>,
    l_vals: Vec<Value>,
    /// Upper-triangular U in CSC over pivot-space rows, diagonal last in
    /// each column; off-diagonal rows in elimination (stored) order.
    u_col_ptr: Vec<usize>,
    u_rows: Vec<u32>,
    u_vals: Vec<Value>,
    /// Reciprocals of U's diagonal, one per pivot column. Sparse back solve
    /// otherwise performs one hardware divide per unknown; ordinary circuit
    /// pivots are normal values, so replacing those divides with multiplies
    /// materially reduces repeated-RHS solve latency.
    u_diag_recip: Vec<Value>,
    /// False only when a finite, nonzero subnormal pivot has an infinite
    /// reciprocal. That rare scale is still solved correctly with division.
    use_diag_recip: bool,
    /// Force SuiteSparse-style direct division while forming L, rather than
    /// multiplying every entry by one cached pivot reciprocal.
    direct_factorization_division: bool,
    /// Force SuiteSparse-style direct division in triangular diagonal solves
    /// even when every cached reciprocal is finite.
    direct_diagonal_division: bool,
    /// Disable RSpice's protective extreme-row equilibration. Amesos_Klu sets
    /// SuiteSparse KLU's scale method to zero in Xyce's default configuration.
    row_scaling_disabled: bool,
    /// Disable RSpice's second full factorization at maximum pivot tolerance
    /// after a severe reciprocal-pivot-growth measurement.
    growth_retry_disabled: bool,
    /// Refactor scatter targets: pivot-space destination for every entry
    /// of A's value array (aligned to the original CSC value index), so
    /// the refactor scatter is one indexed load + store per nonzero with
    /// no row-index load and no permutation lookup.
    a_scatter: Vec<u32>,
    /// Left row equilibration applied to both A and b. The solution is in the
    /// original coordinates because no column scaling is applied.
    row_scale: Vec<Value>,
    /// Whether the last scaling pass left `row_scale` and `a_entry_scale`
    /// the identity.
    unit_row_scale: bool,
    /// Factor-time row scale aligned with the original CSC values. Reusing
    /// these scales during refactor removes a random row-scale gather from
    /// every nonzero on the Newton hot path.
    a_entry_scale: Vec<Value>,
    /// Scatter workspace (pivot space).
    work: Vec<Value>,
    /// Retained row-major workspace for multi-right-hand-side solves.
    batch_work: Vec<Value>,
    diagnostics: KluDiagnostics,
    /// Whether a pivot of the current factors lost its digits to
    /// cancellation: measured by each numeric factorization as it scatters
    /// its columns, and on demand for factors restored from a checkpoint.
    lost_digits: Option<bool>,
    /// Cleared until the next pivot search when the L/U pattern has no
    /// elimination updates below off-diagonal pivots.
    check_lower_updates: bool,
    /// Successful full numeric factorizations performed by this solver.
    #[cfg(test)]
    full_factorization_count: u64,
    /// Those of them that confirmed the stored pivot sequence instead of
    /// searching for it.
    #[cfg(test)]
    confirmed_factorization_count: u64,
    /// For each pivot column, where its pivot row stood among the column's
    /// unpivoted rows in the order the factorization's reach found them:
    /// L keeps that order with the pivot row taken out.
    pivot_slot: Vec<u32>,
    /// Whether the pivot order, the L/U pattern and the pivot slots are the
    /// ones a full factorization built, rather than a checkpoint's.
    searched_pattern: bool,
    factor_workspace: FactorWorkspace,
    replay: Replay,
    listing: Listing,
    /// Threads a planned refactorization may share its work with.
    team: SharedTeam,
    /// Whether L/U currently hold a valid factorization.
    factored: bool,
    /// Whether the current factors replay pivots chosen for earlier values.
    pivots_reused: bool,
    /// Whether the last full factorization chose the pivots of the one before.
    pivots_confirmed: bool,
    repairs: PivotRepairs,
    /// Whether the repairs have come to what another pivot search is worth.
    search_due: bool,
}

impl KluSolver {
    /// The current factors, once a factorization has succeeded.
    pub fn factors(&self) -> Option<KluFactors<'_>> {
        self.factored.then_some(KluFactors {
            row_perm: &self.row_perm,
            col_perm: &self.col_perm,
            row_scale: &self.row_scale,
            l_col_ptr: &self.l_col_ptr,
            l_rows: &self.l_rows,
            l_values: &self.l_vals,
            u_col_ptr: &self.u_col_ptr,
            u_rows: &self.u_rows,
            u_values: &self.u_vals,
        })
    }

    pub(crate) fn capture_numeric_checkpoint(&self) -> Option<KluNumericCheckpoint> {
        self.factored.then(|| KluNumericCheckpoint {
            row_perm: self.row_perm.clone(),
            l_col_ptr: self.l_col_ptr.clone(),
            l_rows: self.l_rows.clone(),
            l_values: self.l_vals.clone(),
            u_col_ptr: self.u_col_ptr.clone(),
            u_rows: self.u_rows.clone(),
            u_values: self.u_vals.clone(),
            row_scale: self.row_scale.clone(),
            diagnostics: self.diagnostics,
            repairs: self.repairs,
        })
    }

    pub(crate) fn restore_numeric_checkpoint(
        &mut self,
        checkpoint: &KluNumericCheckpoint,
    ) -> Result<(), SolverError> {
        checkpoint.validate(self.n)?;
        if !self.is_analyzed_for(self.n) {
            return Err(SolverError::InvalidCircuit(
                "KLU checkpoint needs an analyzed target".into(),
            ));
        }
        let n = self.n;
        let mut inverse = Vec::new();
        resize_fallible(&mut inverse, n, 0u32)?;
        for (pivot, &row) in checkpoint.row_perm.iter().enumerate() {
            inverse[row as usize] = pivot as u32;
        }
        let mut scatter = Vec::new();
        reserve_for(&mut scatter, self.a_rows.len())?;
        scatter.extend(self.a_rows.iter().map(|&row| inverse[row as usize]));
        let mut entry_scale = Vec::new();
        reserve_for(&mut entry_scale, self.a_rows.len())?;
        entry_scale.extend(
            self.a_rows
                .iter()
                .map(|&row| checkpoint.row_scale[row as usize]),
        );
        let mut reciprocal = Vec::new();
        reserve_for(&mut reciprocal, n)?;
        reciprocal.extend(
            checkpoint.u_col_ptr[1..]
                .iter()
                .map(|&end| 1.0 / checkpoint.u_values[end - 1]),
        );
        let mut work = Vec::new();
        resize_fallible(&mut work, n, 0.0)?;
        // All shape checks and derived-buffer allocations precede mutation.
        self.row_perm.clone_from(&checkpoint.row_perm);
        self.l_col_ptr.clone_from(&checkpoint.l_col_ptr);
        self.l_rows.clone_from(&checkpoint.l_rows);
        self.l_vals.clone_from(&checkpoint.l_values);
        self.u_col_ptr.clone_from(&checkpoint.u_col_ptr);
        self.u_rows.clone_from(&checkpoint.u_rows);
        self.u_vals.clone_from(&checkpoint.u_values);
        self.row_scale.clone_from(&checkpoint.row_scale);
        self.use_diag_recip = reciprocal.iter().all(|value| value.is_finite());
        self.u_diag_recip = reciprocal;
        self.a_scatter = scatter;
        self.a_entry_scale = entry_scale;
        self.work = work;
        self.diagnostics = checkpoint.diagnostics;
        self.set_repairs(checkpoint.repairs);
        self.lost_digits = None;
        self.check_lower_updates = true;
        self.factored = true;
        self.pivots_reused = false;
        self.searched_pattern = false;
        // The run that left the checkpoint had its plan already.
        self.replay = Replay::PlanNext;
        self.listing = Listing::default();
        self.unit_row_scale = self.row_scale.iter().all(|&scale| scale == 1.0);
        Ok(())
    }

    /// Create an empty solver. Call [`Self::analyze`] once for a pattern, then
    /// [`Self::factor`] or [`Self::refactor`] before solving.
    pub fn new() -> Self {
        Self {
            pivot_tolerance: PIVOT_TOL,
            ..Self::default()
        }
    }

    /// Share the work of large refactorizations with `team`. The factors do
    /// not depend on it.
    pub fn set_team(&mut self, team: &SharedTeam) {
        if !self.team.is(team) {
            self.team = team.clone();
        }
    }

    /// Set the relative threshold-pivoting tolerance used by subsequent full
    /// factors and values-only refactors.
    pub fn set_pivot_tolerance(&mut self, tolerance: Value) -> Result<(), SolverError> {
        if !tolerance.is_finite() || tolerance <= 0.0 || tolerance > 1.0 {
            return Err(SolverError::InvalidCircuit(format!(
                "KLU pivot tolerance must be finite and in (0, 1], got {tolerance}"
            )));
        }
        if tolerance.to_bits() != self.pivot_tolerance.to_bits() {
            self.pivot_tolerance = tolerance;
            self.factored = false;
        }
        Ok(())
    }

    /// Set the absolute pivot threshold in original matrix units. Zero
    /// disables the threshold.
    pub fn set_absolute_pivot_tolerance(&mut self, tolerance: Value) -> Result<(), SolverError> {
        if !tolerance.is_finite() || tolerance < 0.0 {
            return Err(SolverError::InvalidCircuit(format!(
                "KLU absolute pivot tolerance must be finite and non-negative, got {tolerance}"
            )));
        }
        if tolerance.to_bits() != self.absolute_pivot_tolerance.to_bits() {
            self.absolute_pivot_tolerance = tolerance;
            self.factored = false;
        }
        Ok(())
    }

    /// Select direct diagonal division instead of cached reciprocal
    /// multiplication for subsequent triangular solves.
    ///
    /// This changes only solve arithmetic; an existing numeric factor remains
    /// valid and is deliberately retained.
    pub fn set_direct_diagonal_division(&mut self, enabled: bool) {
        self.direct_diagonal_division = enabled;
    }

    /// Select direct pivot division while forming lower-triangular factors.
    /// Changing the arithmetic invalidates an existing numeric factor while
    /// preserving symbolic analysis and allocated workspaces.
    pub fn set_direct_factorization_division(&mut self, enabled: bool) {
        if self.direct_factorization_division != enabled {
            self.direct_factorization_division = enabled;
            self.factored = false;
        }
    }

    /// Enable or disable protective row scaling for subsequent factors.
    pub fn set_row_scaling_enabled(&mut self, enabled: bool) {
        let disabled = !enabled;
        if self.row_scaling_disabled != disabled {
            self.row_scaling_disabled = disabled;
            self.factored = false;
        }
    }

    /// Enable or disable the RSpice-specific maximum-pivot growth retry.
    pub fn set_growth_retry_enabled(&mut self, enabled: bool) {
        let disabled = !enabled;
        if self.growth_retry_disabled != disabled {
            self.growth_retry_disabled = disabled;
            self.factored = false;
        }
    }

    #[inline]
    fn effective_pivot_tolerance(&self) -> Value {
        if self.pivot_tolerance > 0.0 {
            self.pivot_tolerance
        } else {
            // Preserve the public `Default` contract even though the derived
            // zero initializes numeric storage fields.
            PIVOT_TOL
        }
    }

    /// Drop every symbolic and numeric association with the prior pattern.
    /// Capacities are retained so a caller that rebuilds a same-sized circuit
    /// does not pay avoidable allocator traffic.
    pub(crate) fn invalidate_analysis(&mut self) {
        self.n = 0;
        self.a_col_ptr.clear();
        self.a_rows.clear();
        self.col_perm.clear();
        self.matched_row_for_col.clear();
        self.twin_row_for_col.clear();
        self.twin_col_at.clear();
        self.prefers_last_pivots = false;
        self.row_block.clear();
        self.col_block.clear();
        self.block_count = 0;
        self.row_perm.clear();
        self.l_col_ptr.clear();
        self.l_rows.clear();
        self.l_vals.clear();
        self.u_col_ptr.clear();
        self.u_rows.clear();
        self.u_vals.clear();
        self.u_diag_recip.clear();
        self.a_scatter.clear();
        self.row_scale.clear();
        self.a_entry_scale.clear();
        self.work.clear();
        self.batch_work.clear();
        self.diagnostics = KluDiagnostics::default();
        self.lost_digits = None;
        self.use_diag_recip = false;
        self.factored = false;
        self.pivots_confirmed = false;
        self.pivot_slot.clear();
        self.searched_pattern = false;
        self.replay = Replay::Undecided;
        self.listing = Listing::default();
        self.unit_row_scale = false;
    }

    /// Whether the symbolic analysis matches this pattern instance.
    pub(crate) fn is_analyzed_for(&self, n: usize) -> bool {
        self.n == n && self.a_col_ptr.len() == n.saturating_add(1)
    }

    /// Whether a valid numeric factorization is currently available.
    pub(crate) fn is_factored(&self) -> bool {
        self.factored
    }

    /// Start the next factorization from the analyzed pattern alone. Keep
    /// the allocations, but neither replay nor prefer the old pivots.
    pub(crate) fn reset_numeric_history(&mut self) {
        self.factored = false;
        self.searched_pattern = false;
    }

    /// `(L, U)` stored nonzero counts of the current factorization —
    /// fill diagnostics for ordering quality.
    pub fn factor_nnz(&self) -> (usize, usize) {
        (self.l_vals.len(), self.u_vals.len())
    }

    /// Number of irreducible diagonal BTF blocks found by analysis.
    pub fn block_count(&self) -> usize {
        self.block_count
    }

    /// Numeric quality indicators for the current factorization.
    pub fn diagnostics(&self) -> KluDiagnostics {
        self.diagnostics
    }

    /// Whether factors that replay earlier pivots show, for `values`, the
    /// element growth that makes [`Self::factor`] rebuild with maximum partial
    /// pivoting.
    ///
    /// A values-only refactor keeps the reciprocal pivot growth measured when
    /// its pivots were chosen; this measures it for the values the factors now
    /// hold, with the same column-wise ratio `factor` uses. Fresh factors
    /// already had that test.
    pub(crate) fn reused_pivots_show_damaging_growth(&self, values: &[Value]) -> bool {
        if !self.factored || !self.pivots_reused || values.len() != self.a_rows.len() {
            return false;
        }
        let mut reciprocal_pivot_growth = Value::INFINITY;
        for (j, &a_col) in self.col_perm.iter().enumerate() {
            let input_col_max = self.scaled_input_column_max(values, a_col as usize);
            let u_col_max = self.u_vals[self.u_col_ptr[j]..self.u_col_ptr[j + 1]]
                .iter()
                .fold(0.0_f64, |max, value| max.max(value.abs()));
            if u_col_max > 0.0 {
                reciprocal_pivot_growth = reciprocal_pivot_growth.min(input_col_max / u_col_max);
            }
        }
        damaging_growth(reciprocal_pivot_growth)
    }

    /// Whether a pivot of the factors for `values` lost its digits to
    /// cancellation: it fell below [`CANCELLED_PIVOT_RATIO`] times the largest
    /// scaled input entry of its column.
    ///
    /// Elimination reaches such a pivot by subtracting entries far larger than
    /// itself, as a cluster of milliohm links reaches the picosiemens that
    /// alone tie it to the rest of the circuit. The solve can then be wrong
    /// by percent along that pivot's direction while its residual stays at
    /// the rounding level of the large entries, which the backward-error
    /// certificate accepts. Each numeric factorization measures it as it
    /// scatters its columns; factors restored from a checkpoint are measured
    /// once, on demand, with the same column scan as
    /// [`Self::reused_pivots_show_damaging_growth`].
    pub(crate) fn pivots_lost_digits(&mut self, values: &[Value]) -> bool {
        if !self.factored || values.len() != self.a_rows.len() {
            return false;
        }
        if let Some(lost) = self.lost_digits {
            return lost;
        }
        let lost = self.col_perm.iter().enumerate().any(|(j, &a_col)| {
            let (u_begin, u_end) = (self.u_col_ptr[j], self.u_col_ptr[j + 1]);
            u_end > u_begin
                && self.u_vals[u_end - 1].abs()
                    < CANCELLED_PIVOT_RATIO * self.scaled_input_column_max(values, a_col as usize)
        }) || self.lost_below_pivot();
        self.lost_digits = Some(lost);
        lost
    }

    /// A meter can supply a unit pivot while elimination nearly cancels
    /// a much larger conductance in a different row of the same column.
    /// The remainder enters L and can set a later pivot. Check these
    /// off-diagonal pivots only on ill-scaled factors.
    fn lost_below_pivot(&mut self) -> bool {
        self.check_lower_updates
            && self.diagnostics.diagonal_rcond < CANCELLED_PIVOT_RATIO
            && self.has_cancelled_multiplier()
    }

    #[cold]
    fn has_cancelled_multiplier(&mut self) -> bool {
        self.check_lower_updates = false;
        for (j, &column) in self.col_perm.iter().enumerate() {
            let lower = self.l_col_ptr[j]..self.l_col_ptr[j + 1];
            let upper = self.u_col_ptr[j]..self.u_col_ptr[j + 1] - 1;
            if self.row_perm[j] == column || lower.is_empty() || upper.is_empty() {
                continue;
            }

            // Each update L[i,k] U[k,j] below the pivot has a slot in
            // L[:,j], even when that slot is fill. Compare its magnitude
            // with what survived elimination there, L[i,j] U[j,j].
            let pivot = self.u_vals[upper.end].abs();
            for i in lower {
                self.work[self.l_rows[i] as usize] = self.l_vals[i].abs() * pivot;
            }
            for slot in upper {
                let k = self.u_rows[slot] as usize;
                let u = self.u_vals[slot].abs();
                for i in self.l_col_ptr[k]..self.l_col_ptr[k + 1] {
                    let row = self.l_rows[i] as usize;
                    if row > j {
                        self.check_lower_updates = true;
                        let update = self.l_vals[i].abs() * u;
                        if update > pivot && self.work[row] < CANCELLED_PIVOT_RATIO * update {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// [`Self::pivots_lost_digits`] of the factorization just performed, which
    /// measured it.
    pub(crate) fn fresh_pivots_lost_digits(&self) -> bool {
        self.factored && self.lost_digits == Some(true)
    }

    /// Largest row-scaled magnitude in one original input column.
    fn scaled_input_column_max(&self, values: &[Value], a_col: usize) -> Value {
        let (a_begin, a_end) = (self.a_col_ptr[a_col], self.a_col_ptr[a_col + 1]);
        values[a_begin..a_end]
            .iter()
            .zip(&self.a_entry_scale[a_begin..a_end])
            .fold(0.0_f64, |max, (&value, &scale)| {
                max.max((value * scale).abs())
            })
    }

    /// Note that a solve with these factors took `steps` refinement steps.
    pub(crate) fn note_repair(&mut self, steps: u32) {
        self.set_repairs(PivotRepairs {
            steps: self.repairs.steps.saturating_add(steps),
            ..self.repairs
        });
    }

    pub(crate) fn repairs(&self) -> PivotRepairs {
        self.repairs
    }

    pub(crate) fn set_repairs(&mut self, repairs: PivotRepairs) {
        self.repairs = repairs;
        // A factorization that failed left no factors to repair with, and the
        // next one searches in any case.
        let stands = self.l_col_ptr.len() > self.n;
        self.search_due = stands && repairs.steps >= FEWEST_REPAIRS && {
            // In multiply-adds: a step solves with the factors and takes a
            // residual of twice the working precision. A search eliminates,
            // and finds its way through the pattern as it goes, which costs
            // about as much as eight operations for every entry it meets.
            let factors = (self.l_vals.len() + self.u_vals.len()) as u64;
            let step = 2 * factors + 4 * self.a_rows.len() as u64;
            let elimination = (self.u_rows.iter())
                .map(|&k| (self.l_col_ptr[k as usize + 1] - self.l_col_ptr[k as usize]) as u64)
                .sum::<u64>();
            let search = 8 * (factors + elimination);
            u64::from(repairs.steps) * step >= u64::from(repairs.patience) * search
        };
    }

    /// Whether the next factorization is to search for its pivots, because
    /// repairing the solves of those at hand has cost as much.
    pub(crate) fn search_is_due(&self) -> bool {
        self.search_due
    }

    /// Start to count repairs anew after the search that was due. One that
    /// changed nothing is not made again so soon.
    pub(crate) fn settle_repairs(&mut self) {
        let patience = if self.pivots_confirmed {
            self.repairs.patience.saturating_mul(2)
        } else {
            1
        };
        self.set_repairs(PivotRepairs { steps: 0, patience });
    }

    /// Whether the current factors replay pivots chosen for earlier values.
    pub(crate) fn replays_pivots(&self) -> bool {
        self.factored && self.pivots_reused
    }

    /// Whether the last full factorization chose, for its values, the very
    /// pivots of the factorization before it.
    pub(crate) fn pivots_confirmed(&self) -> bool {
        self.factored && self.pivots_confirmed
    }

    /// Give up the numeric factors, so that no later request can take them
    /// for those of a system solved elsewhere.
    pub(crate) fn discard_factors(&mut self) {
        self.factored = false;
    }

    #[cfg(test)]
    pub(crate) fn full_factorization_count(&self) -> u64 {
        self.full_factorization_count
    }

    /// One-time symbolic phase for a pattern: structural matching, BTF, and
    /// AMD on each symmetrized diagonal block. Structurally singular patterns
    /// fall back to global AMD so [`Self::factor`] can report the numeric
    /// singularity. The L/U pattern is discovered during first factorization.
    pub fn analyze(
        &mut self,
        n: usize,
        col_ptr: &[usize],
        row_idx: &[usize],
    ) -> Result<(), SolverError> {
        self.analyze_with_ordering(n, col_ptr, row_idx, FillOrdering::MatchedPivots)
    }

    /// [`Self::analyze`] for a matrix whose values may call for any pivot
    /// rows. The columns take an order that bounds the fill whichever rows
    /// they pivot on, at the price of more fill than [`Self::analyze`]'s
    /// while the pivots stay on the diagonal. Successive factorizations then
    /// prefer the pivots of the last one, so that values which only drift
    /// keep their pivot sequence.
    pub(crate) fn analyze_for_any_pivots(
        &mut self,
        n: usize,
        col_ptr: &[usize],
        row_idx: &[usize],
    ) -> Result<(), SolverError> {
        self.analyze_with_ordering(n, col_ptr, row_idx, FillOrdering::AnyPivots)?;
        self.prefers_last_pivots = true;
        Ok(())
    }

    fn analyze_with_ordering(
        &mut self,
        n: usize,
        col_ptr: &[usize],
        row_idx: &[usize],
        ordering: FillOrdering,
    ) -> Result<(), SolverError> {
        // Analysis is fail-closed: after any rejected pattern the old matrix
        // cannot accidentally be factored or solved under the assumption that
        // this call succeeded.
        self.invalidate_analysis();
        validate_csc_pattern(n, col_ptr, row_idx)?;
        self.n = n;
        if let Some(order) = btf_fill_order(n, col_ptr, row_idx, ordering)? {
            reserve_for(&mut self.col_perm, order.col_perm.len())?;
            self.col_perm
                .extend(order.col_perm.into_iter().map(|col| col as u32));
            self.matched_row_for_col = order.matched_row_for_col;
            self.row_block = order.row_block;
            self.col_block = order.col_block;
            self.block_count = order.block_count;
        } else {
            let order = fill_order(n, col_ptr, row_idx, ordering)?;
            reserve_for(&mut self.col_perm, order.len())?;
            self.col_perm
                .extend(order.into_iter().map(|col| col as u32));
        }
        reserve_for(&mut self.a_col_ptr, col_ptr.len())?;
        self.a_col_ptr.extend_from_slice(col_ptr);
        reserve_for(&mut self.a_rows, row_idx.len())?;
        self.a_rows.extend(row_idx.iter().map(|&row| row as u32));
        resize_fallible(&mut self.work, n, 0.0)?;
        self.work.fill(0.0);
        resize_fallible(&mut self.row_scale, n, 1.0)?;
        resize_fallible(&mut self.a_entry_scale, row_idx.len(), 1.0)?;
        Ok(())
    }

    /// Compute max-row equilibration, matching the robust default used by
    /// KLU-family production solvers. A numerically empty row is singular.
    fn update_row_scaling(&mut self, values: &[Value]) -> Result<(), SolverError> {
        self.unit_row_scale = false;
        self.row_scale.resize(self.n, 0.0);
        self.row_scale.fill(0.0);
        for col in 0..self.n {
            let span = self.a_col_ptr[col]..self.a_col_ptr[col + 1];
            for (&value, &row) in values[span.clone()].iter().zip(&self.a_rows[span]) {
                if !value.is_finite() {
                    return Err(SolverError::Overflow);
                }
                let slot = &mut self.row_scale[row as usize];
                *slot = slot.max(value.abs());
            }
        }
        let mut smallest = Value::INFINITY;
        let mut largest: Value = 0.0;
        for &scale in &self.row_scale {
            if scale == 0.0 {
                return Err(SolverError::SingularMatrix);
            }
            smallest = smallest.min(scale);
            largest = largest.max(scale);
        }
        // Equilibration materially improves values near the floating-point
        // range limits, but needlessly rescales ordinary circuit rows and can
        // perturb a nonlinear Newton trajectory for no conditioning benefit.
        // The solve-level backward-error gate still routes other difficult
        // systems to the independently equilibrated supernodal backend.
        const ROW_SCALING_SMALL_LIMIT: Value = 1.0e-150;
        const ROW_SCALING_LARGE_LIMIT: Value = 1.0e150;
        if !self.row_scaling_disabled
            && (smallest < ROW_SCALING_SMALL_LIMIT || largest > ROW_SCALING_LARGE_LIMIT)
        {
            for scale in &mut self.row_scale {
                *scale = finite_reciprocal_scale(*scale);
            }
            self.unit_row_scale = false;
        } else {
            self.row_scale.fill(1.0);
            self.unit_row_scale = true;
        }
        self.a_entry_scale.resize(values.len(), 1.0);
        for (index, &row) in self.a_rows.iter().enumerate() {
            self.a_entry_scale[index] = self.row_scale[row as usize];
        }
        Ok(())
    }

    /// ngspice's MNA preorder (`spMNA_Preorder`, sputils.c). A column whose
    /// diagonal is zero and that shares a pair of unit twins with column `r`,
    /// `|a(r, j)| = |a(j, r)| = 1` as an ideal source's branch shares with
    /// its node, trades places with that column, so each of the two unknowns
    /// pivots on its twin: the node's voltage on the source's unit entry,
    /// and the branch current on the node's. Columns with a lone twin trade
    /// first; then the first zero diagonal with several twins trades with
    /// its first, and the search repeats. The circuit pattern stores every
    /// diagonal, so a zero value here stands for ngspice's absent diagonal.
    fn update_twin_pivots(&mut self, values: &[Value]) -> Result<(), SolverError> {
        let n = self.n;
        resize_fallible(&mut self.twin_row_for_col, n, u32::MAX)?;
        self.twin_row_for_col.fill(u32::MAX);
        resize_fallible(&mut self.twin_col_at, n, 0)?;
        for (position, column) in self.twin_col_at.iter_mut().enumerate() {
            *column = position as u32;
        }
        let col_ptr = &self.a_col_ptr;
        let rows = &self.a_rows;
        let col_at = &mut self.twin_col_at;
        let value = |row: usize, col: usize| -> Value {
            let span = col_ptr[col]..col_ptr[col + 1];
            rows[span.clone()]
                .binary_search(&(row as u32))
                .map_or(0.0, |offset| values[span.start + offset])
        };
        // The number of twins of the column at `position`, and the position
        // of its first.
        let twins = |col_at: &[u32], position: usize| -> (usize, usize) {
            let col = col_at[position] as usize;
            let mut count = 0;
            let mut first = usize::MAX;
            for index in col_ptr[col]..col_ptr[col + 1] {
                let row = rows[index] as usize;
                if values[index].abs() == 1.0 && value(position, col_at[row] as usize).abs() == 1.0
                {
                    count += 1;
                    if count == 1 {
                        first = row;
                    } else {
                        break;
                    }
                }
            }
            (count, first)
        };
        let zero_diagonal =
            |col_at: &[u32], position: usize| value(position, col_at[position] as usize) == 0.0;
        let mut start = 0;
        // Every trade removes a zero diagonal, so `n` passes always suffice.
        for _ in 0..=n {
            let mut several_twins_at = None;
            let mut swapped = false;
            for position in start..n {
                if !zero_diagonal(col_at, position) {
                    continue;
                }
                match twins(col_at, position) {
                    (1, twin) => {
                        col_at.swap(position, twin);
                        swapped = true;
                    }
                    (count, _) if count > 1 && several_twins_at.is_none() => {
                        several_twins_at = Some(position);
                    }
                    _ => {}
                }
            }
            let Some(position) = several_twins_at else {
                break;
            };
            start = position;
            if !swapped {
                // No lone twin is left, and nothing has moved this zero
                // diagonal since the scan: it trades with its first twin.
                let (_, twin) = twins(col_at, position);
                col_at.swap(position, twin);
            }
        }
        for (position, &column) in self.twin_col_at.iter().enumerate() {
            if column as usize != position {
                self.twin_row_for_col[column as usize] = position as u32;
            }
        }
        Ok(())
    }

    /// Full Gilbert–Peierls factorization with fresh pivot selection.
    pub fn factor(&mut self, values: &[Value]) -> Result<(), SolverError> {
        self.factor_with_pivot_tolerance(values, self.effective_pivot_tolerance(), false)?;
        // Preserve the sparse diagonal on the normal path, but rebuild once
        // with maximum partial pivoting when measured element growth shows
        // that threshold pivoting selected a numerically damaging sequence.
        if !self.growth_retry_disabled && damaging_growth(self.diagnostics.reciprocal_pivot_growth)
        {
            let confirmed = self.pivots_confirmed;
            self.factor_with_pivot_tolerance(values, 1.0, false)?;
            self.pivots_confirmed &= confirmed;
        }
        Ok(())
    }

    /// [`Self::factor`] that stops with `PivotGrowth` at the first column
    /// whose element growth would make `factor` rebuild with maximum partial
    /// pivots. That rebuild leaves the order the columns were given for
    /// pivots near the diagonal, and its fill has no useful bound.
    pub(crate) fn factor_refusing_growth(&mut self, values: &[Value]) -> Result<(), SolverError> {
        self.factor_with_pivot_tolerance(values, self.effective_pivot_tolerance(), true)
    }

    fn factor_with_pivot_tolerance(
        &mut self,
        values: &[Value],
        pivot_tolerance: Value,
        refuse_growth: bool,
    ) -> Result<(), SolverError> {
        self.factored = false;
        self.pivots_confirmed = false;
        if self.a_col_ptr.len() != self.n.saturating_add(1) {
            return Err(SolverError::InvalidCircuit(
                "KLU factorization requires a successfully analyzed pattern".to_string(),
            ));
        }
        if values.len() != self.a_rows.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "KLU values length {} does not match analyzed nonzero count {}",
                values.len(),
                self.a_rows.len()
            )));
        }
        // With row scaling off, a confirmation over the identity scale needs
        // no scaling pass first: it reads no scale, and it confirms no matrix
        // that pass refuses, because a non-finite entry or a numerically
        // empty row leaves some column without a confirmable pivot.
        let confirm_unscaled =
            self.searched_pattern && self.row_scaling_disabled && self.unit_row_scale;
        if !confirm_unscaled {
            self.update_row_scaling(values)?;
        }
        if !self.prefers_last_pivots {
            self.update_twin_pivots(values)?;
        }
        let follows_last = self.prefers_last_pivots && self.searched_pattern;
        if !follows_last
            && self.searched_pattern
            && self.confirm_pivot_sequence(values, pivot_tolerance)
        {
            if refuse_growth && damaging_growth(self.diagnostics.reciprocal_pivot_growth) {
                self.factored = false;
                return Err(SolverError::PivotGrowth);
            }
            self.pivots_confirmed = true;
            return Ok(());
        }
        self.searched_pattern = false;
        self.replay = Replay::Undecided;
        self.listing = Listing::default();
        if confirm_unscaled {
            self.update_row_scaling(values)?;
        }
        let n = self.n;
        self.pivot_slot.clear();
        reserve_for(&mut self.pivot_slot, n)?;
        let col_ptr = &self.a_col_ptr;
        let row_idx = &self.a_rows;
        let ws = &mut self.factor_workspace;
        if follows_last {
            let last = &mut ws.last;
            std::mem::swap(&mut last.l_ptr, &mut self.l_col_ptr);
            std::mem::swap(&mut last.l_rows, &mut ws.l_rows);
            std::mem::swap(&mut last.u_ptr, &mut self.u_col_ptr);
            std::mem::swap(&mut last.u_pos, &mut ws.u_pos);
            std::mem::swap(&mut last.pivot_rows, &mut self.row_perm);
            last.changed.clear();
            resize_fallible(&mut last.changed, n, false)?;
        }
        let mut pivots_moved = !follows_last;

        // Move the current factor storage into the build workspace so a full
        // repivot reuses its capacity. The workspace receives empty vectors
        // again on success; no second factor-sized allocation is retained.
        if !self.u_col_ptr.is_empty() {
            ws.l_ptr = Vec::new();
            ws.l_vals = Vec::new();
            ws.u_ptr = Vec::new();
            ws.u_vals = Vec::new();
            ws.u_diag_recip = Vec::new();
            ws.p_row = Vec::new();
            std::mem::swap(&mut self.l_col_ptr, &mut ws.l_ptr);
            std::mem::swap(&mut self.l_vals, &mut ws.l_vals);
            std::mem::swap(&mut self.u_col_ptr, &mut ws.u_ptr);
            std::mem::swap(&mut self.u_vals, &mut ws.u_vals);
            std::mem::swap(&mut self.u_diag_recip, &mut ws.u_diag_recip);
            std::mem::swap(&mut self.row_perm, &mut ws.p_row);
        }

        resize_fallible(&mut ws.pinv, n, u32::MAX)?;
        ws.pinv.fill(u32::MAX);
        resize_fallible(&mut ws.p_row, n, u32::MAX)?;
        ws.p_row.fill(u32::MAX);

        // Working L/U with ORIGINAL row indices (remapped to pivot space
        // once the full pivot sequence is known).
        ws.l_ptr.clear();
        reserve_for(&mut ws.l_ptr, n.saturating_add(1))?;
        ws.l_rows.clear();
        ws.l_vals.clear();
        ws.u_ptr.clear();
        reserve_for(&mut ws.u_ptr, n.saturating_add(1))?;
        ws.u_pos.clear();
        ws.u_vals.clear();
        ws.u_diag_recip.clear();
        reserve_for(&mut ws.u_diag_recip, n)?;
        let mut use_diag_recip = true;
        let mut reciprocal_pivot_growth = Value::INFINITY;
        let mut min_abs_pivot = Value::INFINITY;
        let mut max_abs_pivot: Value = 0.0;
        ws.l_ptr.push(0);
        ws.u_ptr.push(0);

        // Dense scatter workspace indexed by original row, as SuiteSparse's
        // X is: an elimination update addresses its row directly, and only
        // the reach and the pivot bookkeeping consult `pinv`. Every column
        // leaves it zero.
        resize_fallible(&mut ws.x, n, 0.0)?;
        ws.x.fill(0.0);
        // DFS state: flag[row] == j+1 marks visitation in column j.
        resize_fallible(&mut ws.flag, n, 0)?;
        ws.flag.fill(0);
        ws.topo.clear();
        reserve_for(&mut ws.topo, n)?;
        ws.dfs_stack.clear();
        reserve_for(&mut ws.dfs_stack, n)?;
        ws.nonpivot_rows.clear();
        reserve_for(&mut ws.nonpivot_rows, n)?;

        let FactorWorkspace {
            pinv,
            p_row,
            l_ptr,
            l_rows,
            l_vals,
            u_ptr,
            u_pos,
            u_vals,
            u_diag_recip,
            x,
            flag,
            topo,
            dfs_stack,
            nonpivot_rows,
            last,
        } = ws;

        let direct_factorization_division = self.direct_factorization_division;
        let mut lost_digits = false;
        for j in 0..n {
            let a_col = self.col_perm[j] as usize;
            let stamp = j as u32 + 1;
            topo.clear();
            nonpivot_rows.clear();
            let mut input_col_max: Value = 0.0;

            // Symbolic + numeric scatter: reach of the column's pattern
            // through already-built L columns (depth-first, postorder
            // gives the topological elimination order reversed).
            let known = follows_last && (!pivots_moved || last.holds(j, pinv));
            if known {
                topo.extend_from_slice(last.eliminating(j));
                nonpivot_rows.push(last.pivot_rows[j]);
                nonpivot_rows.extend_from_slice(last.below(j));
            }
            for idx in col_ptr[a_col]..col_ptr[a_col + 1] {
                let row = row_idx[idx] as usize;
                let scaled_value = values[idx] * self.row_scale[row];
                input_col_max = input_col_max.max(scaled_value.abs());
                if known || flag[row] == stamp {
                    x[row] += scaled_value;
                    continue;
                }
                Self::dfs_reach(
                    row as u32,
                    stamp,
                    flag,
                    pinv,
                    l_ptr,
                    l_rows,
                    dfs_stack,
                    topo,
                    nonpivot_rows,
                );
                x[row] += scaled_value;
            }

            // Numeric left-looking elimination in topological order, which is
            // the search's postorder reversed.
            if !known {
                topo.reverse();
            }
            reserve_for(u_pos, topo.len().saturating_add(1))?;
            reserve_for(u_vals, topo.len().saturating_add(1))?;
            u_pos.extend_from_slice(topo);
            for &k in topo.iter() {
                let pivot_row_k = p_row[k as usize] as usize;
                let alpha = x[pivot_row_k];
                if !alpha.is_finite() {
                    return Err(SolverError::Overflow);
                }
                u_vals.push(alpha);
                if alpha != 0.0 {
                    // An entry that leaves the finite range never comes
                    // back, so it is met as `alpha` or among the candidates.
                    let column = l_ptr[k as usize]..l_ptr[k as usize + 1];
                    for (&row, &lv) in l_rows[column.clone()].iter().zip(&l_vals[column]) {
                        x[row as usize] -= alpha * lv;
                    }
                }
                x[pivot_row_k] = 0.0;
            }

            // Pivot selection over the unpivoted rows: column maximum
            // with structural-transversal preference within PIVOT_TOL. When
            // BTF is available, never pivot across a diagonal block boundary.
            let current_block = self.col_block.get(a_col).copied();
            let preferred_row = match self.twin_row_for_col.get(a_col) {
                Some(&row) if row != u32::MAX => row as usize,
                _ => self
                    .matched_row_for_col
                    .get(a_col)
                    .map_or(a_col, |&row| row as usize),
            };
            let mut max_abs = 0.0_f64;
            let mut max_row = usize::MAX;
            let mut max_slot = 0;
            let mut diag_abs = -1.0_f64;
            let mut diag_slot = 0;
            reserve_for(l_rows, nonpivot_rows.len())?;
            reserve_for(l_vals, nonpivot_rows.len())?;
            for (slot, &row) in nonpivot_rows.iter().enumerate() {
                let row = row as usize;
                if !x[row].is_finite() {
                    return Err(SolverError::Overflow);
                }
                if current_block.is_some_and(|block| self.row_block[row] != block) {
                    continue;
                }
                let v = x[row].abs();
                if v > max_abs {
                    max_abs = v;
                    max_row = row;
                    max_slot = slot;
                }
                if row == preferred_row {
                    diag_abs = v;
                    diag_slot = slot;
                }
            }
            if max_row == usize::MAX || max_abs == 0.0 || !max_abs.is_finite() {
                return Err(SolverError::SingularMatrix);
            }
            let (pivot_row, pivot_slot) = if diag_abs >= pivot_tolerance * max_abs {
                (preferred_row, diag_slot)
            } else {
                (max_row, max_slot)
            };
            self.pivot_slot.push(pivot_slot as u32);
            let pivot_val = x[pivot_row];
            let pivot_abs = pivot_val.abs();
            if self.absolute_pivot_tolerance > 0.0
                && pivot_abs / self.row_scale[pivot_row] < self.absolute_pivot_tolerance
            {
                return Err(SolverError::SingularMatrix);
            }
            min_abs_pivot = min_abs_pivot.min(pivot_abs);
            max_abs_pivot = max_abs_pivot.max(pivot_abs);
            lost_digits |= pivot_abs < CANCELLED_PIVOT_RATIO * input_col_max;
            let pivot_recip = 1.0 / pivot_val;
            use_diag_recip &= pivot_recip.is_finite();
            u_diag_recip.push(pivot_recip);

            // Emit U's diagonal last so solves can read it directly.
            u_pos.push(j as u32);
            u_vals.push(pivot_val);

            let u_col_max = u_vals[u_ptr[j]..]
                .iter()
                .fold(0.0_f64, |max, value| max.max(value.abs()));
            if u_col_max > 0.0 {
                reciprocal_pivot_growth = reciprocal_pivot_growth.min(input_col_max / u_col_max);
                if refuse_growth && damaging_growth(reciprocal_pivot_growth) {
                    return Err(SolverError::PivotGrowth);
                }
            }

            // Emit L column (unpivoted rows except the pivot). The native
            // optimized profile scales by one cached reciprocal; compatibility
            // profiles may request SuiteSparse's direct division per entry.
            // Numeric zeros are kept: the pattern is
            // *symbolic* — a value that cancels at this factorization can
            // be nonzero at the next refactor, which replays these slots.
            for &row in nonpivot_rows.iter() {
                let v = x[row as usize];
                x[row as usize] = 0.0;
                if row as usize == pivot_row {
                    continue;
                }
                l_rows.push(row);
                let factor_value = if direct_factorization_division {
                    v / pivot_val
                } else if pivot_recip.is_finite() {
                    v * pivot_recip
                } else {
                    v / pivot_val
                };
                if !factor_value.is_finite() {
                    return Err(SolverError::Overflow);
                }
                l_vals.push(factor_value);
            }
            l_ptr.push(l_rows.len());
            u_ptr.push(u_pos.len());

            pinv[pivot_row] = j as u32;
            p_row[j] = pivot_row as u32;
            if follows_last {
                let same = if known {
                    last.pivot_rows[j] as usize == pivot_row
                } else {
                    last.matches(j, pivot_row, l_ptr[j + 1] - l_ptr[j], flag)
                };
                last.changed[j] = !same;
                pivots_moved |= last.pivot_rows[j] as usize != pivot_row;
            }
        }

        // Remap L's original row indices into pivot space (after a full
        // factorization every row holds a pivot position) and narrow the
        // index arrays to u32 for the hot loops.
        self.l_rows.clear();
        reserve_for(&mut self.l_rows, l_rows.len())?;
        self.l_rows
            .extend(l_rows.iter().map(|&row| pinv[row as usize]));
        self.u_rows.clear();
        reserve_for(&mut self.u_rows, u_pos.len())?;
        self.u_rows.extend(u_pos.iter().copied());

        // Precompute the refactor scatter: pivot-space target of every
        // entry of A's value array, aligned to the original value index.
        self.a_scatter.clear();
        reserve_for(&mut self.a_scatter, row_idx.len())?;
        self.a_scatter
            .extend(row_idx.iter().map(|&row| pinv[row as usize]));

        std::mem::swap(&mut self.row_perm, p_row);
        std::mem::swap(&mut self.l_col_ptr, l_ptr);
        std::mem::swap(&mut self.l_vals, l_vals);
        std::mem::swap(&mut self.u_col_ptr, u_ptr);
        std::mem::swap(&mut self.u_vals, u_vals);
        std::mem::swap(&mut self.u_diag_recip, u_diag_recip);
        self.use_diag_recip = use_diag_recip;
        self.diagnostics = KluDiagnostics {
            reciprocal_pivot_growth: if reciprocal_pivot_growth.is_finite() {
                reciprocal_pivot_growth
            } else {
                0.0
            },
            diagonal_rcond: if max_abs_pivot > 0.0 {
                min_abs_pivot / max_abs_pivot
            } else {
                0.0
            },
            min_abs_pivot,
            max_abs_pivot,
        };
        self.check_lower_updates = true;
        self.lost_digits = Some(lost_digits || self.lost_below_pivot());
        self.factored = true;
        self.pivots_reused = false;
        self.pivots_confirmed = !pivots_moved;
        self.searched_pattern = true;
        if self.prefers_last_pivots {
            resize_fallible(&mut self.matched_row_for_col, n, 0)?;
            for (&col, &row) in self.col_perm.iter().zip(&self.row_perm) {
                self.matched_row_for_col[col as usize] = row;
            }
        }
        #[cfg(test)]
        {
            self.full_factorization_count = self.full_factorization_count.saturating_add(1);
        }
        Ok(())
    }

    /// A full factorization's reach, its elimination order and the order of
    /// each L column follow from the pattern and the pivot sequence alone,
    /// so one that selects the pivots the last full factorization selected
    /// repeats that factorization's searches exactly. This performs its
    /// arithmetic over the stored pattern instead, confirming each pivot
    /// with the same threshold test over the column's unpivoted rows in the
    /// order the search visited them, and keeps the result only if every
    /// pivot is confirmed: the factors are then bit for bit the full
    /// factorization's. False, with the work vector clean, means a pivot
    /// moved or the full factorization would refuse a value here; the
    /// caller then factors from the search.
    fn confirm_pivot_sequence(&mut self, values: &[Value], pivot_tolerance: Value) -> bool {
        if self.eliminate_on_stored_pivots(values, pivot_tolerance) {
            #[cfg(test)]
            {
                self.full_factorization_count = self.full_factorization_count.saturating_add(1);
                self.confirmed_factorization_count =
                    self.confirmed_factorization_count.saturating_add(1);
            }
            true
        } else {
            self.factored = false;
            self.work.fill(0.0);
            false
        }
    }

    /// [`Self::confirm_pivot_sequence`]'s elimination, column for column the
    /// full factorization's, in pivot space. False at the first column that
    /// does not confirm its stored pivot.
    fn eliminate_on_stored_pivots(&mut self, values: &[Value], pivot_tolerance: Value) -> bool {
        let x = &mut self.work;
        // The full factorization leaves every row's pivot position here.
        let pivot_of_row = &self.factor_workspace.pinv;
        let blocked = self.block_count > 1;
        let direct_factorization_division = self.direct_factorization_division;
        let mut use_diag_recip = true;
        let mut reciprocal_pivot_growth = Value::INFINITY;
        let mut min_abs_pivot = Value::INFINITY;
        let mut max_abs_pivot: Value = 0.0;
        let mut lost_digits = false;
        for j in 0..self.n {
            let a_col = self.col_perm[j] as usize;
            let mut input_col_max: Value = 0.0;
            for idx in self.a_col_ptr[a_col]..self.a_col_ptr[a_col + 1] {
                let scaled_value = values[idx] * self.a_entry_scale[idx];
                input_col_max = input_col_max.max(scaled_value.abs());
                // The search zeroes each row it reaches and then adds the
                // entry, which turns a negative zero positive.
                x[self.a_scatter[idx] as usize] = 0.0 + scaled_value;
            }

            let (u_begin, u_end) = (self.u_col_ptr[j], self.u_col_ptr[j + 1]);
            let mut u_col_max = 0.0_f64;
            for ui in u_begin..u_end - 1 {
                let k = self.u_rows[ui] as usize;
                let alpha = x[k];
                if !alpha.is_finite() {
                    return false;
                }
                self.u_vals[ui] = alpha;
                u_col_max = u_col_max.max(alpha.abs());
                if alpha != 0.0 {
                    let (ls, le) = (self.l_col_ptr[k], self.l_col_ptr[k + 1]);
                    // A value out of the finite range is met below, as in the
                    // full factorization.
                    for (&row, &lv) in self.l_rows[ls..le].iter().zip(&self.l_vals[ls..le]) {
                        x[row as usize] -= alpha * lv;
                    }
                }
                x[k] = 0.0;
            }

            // Form L with the stored pivot while running the threshold test
            // over the unpivoted rows in the search's order, the pivot row in
            // the slot L leaves out for it.
            let pivot_val = x[j];
            x[j] = 0.0;
            if !pivot_val.is_finite() {
                return false;
            }
            let pivot_recip = 1.0 / pivot_val;
            let current_block = self.col_block.get(a_col).copied();
            let preferred_row = match self.twin_row_for_col.get(a_col) {
                Some(&row) if row != u32::MAX => row as usize,
                _ => self
                    .matched_row_for_col
                    .get(a_col)
                    .map_or(a_col, |&row| row as usize),
            };
            let preferred_pos = pivot_of_row[preferred_row] as usize;
            let mut max_abs = 0.0_f64;
            let mut max_pos = usize::MAX;
            let mut diag_abs = -1.0_f64;
            let mut consider = |pos: usize, value: Value| {
                if blocked
                    && current_block
                        .is_some_and(|block| self.row_block[self.row_perm[pos] as usize] != block)
                {
                    return;
                }
                let magnitude = value.abs();
                if magnitude > max_abs {
                    max_abs = magnitude;
                    max_pos = pos;
                }
                if pos == preferred_pos {
                    diag_abs = magnitude;
                }
            };
            let (l_begin, l_end) = (self.l_col_ptr[j], self.l_col_ptr[j + 1]);
            let slot = l_begin + self.pivot_slot[j] as usize;
            for li in l_begin..l_end {
                if li == slot {
                    consider(j, pivot_val);
                }
                let pos = self.l_rows[li] as usize;
                let v = x[pos];
                x[pos] = 0.0;
                if !v.is_finite() {
                    return false;
                }
                consider(pos, v);
                let factor_value = if direct_factorization_division {
                    v / pivot_val
                } else if pivot_recip.is_finite() {
                    v * pivot_recip
                } else {
                    v / pivot_val
                };
                if !factor_value.is_finite() {
                    return false;
                }
                self.l_vals[li] = factor_value;
            }
            if slot == l_end {
                consider(j, pivot_val);
            }
            if max_pos == usize::MAX || max_abs == 0.0 || !max_abs.is_finite() {
                return false;
            }
            let pivot_pos = if diag_abs >= pivot_tolerance * max_abs {
                preferred_pos
            } else {
                max_pos
            };
            if pivot_pos != j {
                return false;
            }
            let pivot_abs = pivot_val.abs();
            if self.absolute_pivot_tolerance > 0.0
                && pivot_abs / self.row_scale[self.row_perm[j] as usize]
                    < self.absolute_pivot_tolerance
            {
                return false;
            }
            min_abs_pivot = min_abs_pivot.min(pivot_abs);
            max_abs_pivot = max_abs_pivot.max(pivot_abs);
            lost_digits |= pivot_abs < CANCELLED_PIVOT_RATIO * input_col_max;
            use_diag_recip &= pivot_recip.is_finite();
            self.u_diag_recip[j] = pivot_recip;
            self.u_vals[u_end - 1] = pivot_val;
            u_col_max = u_col_max.max(pivot_abs);
            if u_col_max > 0.0 {
                reciprocal_pivot_growth = reciprocal_pivot_growth.min(input_col_max / u_col_max);
            }
        }
        self.use_diag_recip = use_diag_recip;
        self.diagnostics = KluDiagnostics {
            reciprocal_pivot_growth: if reciprocal_pivot_growth.is_finite() {
                reciprocal_pivot_growth
            } else {
                0.0
            },
            diagonal_rcond: if max_abs_pivot > 0.0 {
                min_abs_pivot / max_abs_pivot
            } else {
                0.0
            },
            min_abs_pivot,
            max_abs_pivot,
        };
        self.lost_digits = Some(lost_digits || self.lost_below_pivot());
        self.factored = true;
        self.pivots_reused = false;
        true
    }

    /// Depth-first reach over L's columns from an unvisited row, marking
    /// visited rows and recording the pivoted reach in postorder.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dfs_reach(
        start_row: u32,
        stamp: u32,
        flag: &mut [u32],
        pinv: &[u32],
        l_ptr: &[usize],
        l_rows: &[u32],
        dfs_stack: &mut Vec<(u32, usize)>,
        topo: &mut Vec<u32>,
        nonpivot_rows: &mut Vec<u32>,
    ) {
        debug_assert!(dfs_stack.is_empty());
        flag[start_row as usize] = stamp;
        let mut k = pinv[start_row as usize];
        if k == u32::MAX {
            nonpivot_rows.push(start_row);
            return;
        }
        let mut at = l_ptr[k as usize];
        loop {
            let end = l_ptr[k as usize + 1];
            let mut below = u32::MAX;
            while at < end {
                let next = l_rows[at];
                at += 1;
                if flag[next as usize] != stamp {
                    flag[next as usize] = stamp;
                    below = pinv[next as usize];
                    if below != u32::MAX {
                        break;
                    }
                    // An unpivoted row is a leaf of the reach.
                    nonpivot_rows.push(next);
                }
            }
            if below != u32::MAX {
                dfs_stack.push((k, at));
                k = below;
                at = l_ptr[k as usize];
            } else {
                topo.push(k);
                let Some((above, resume)) = dfs_stack.pop() else {
                    return;
                };
                (k, at) = (above, resume);
            }
        }
    }

    /// Values-only refactorization over the frozen pattern and pivots.
    /// Returns `PivotGrowth` when a stored pivot has become numerically
    /// inadequate — the caller refactors fully.
    pub fn refactor(&mut self, values: &[Value]) -> Result<(), SolverError> {
        self.refactor_with_pivot_alarm(values, REFACTOR_PIVOT_TOL)
    }

    /// [`Self::refactor`] that keeps every nonzero stored pivot, however small
    /// beside its column, as SPICE's values-only factorization does: Sparse
    /// 1.3's `spFactor` refuses only an exactly zero pivot (ngspice-46
    /// spfactor.c:370 and 404), and ngspice reorders only on that refusal
    /// (niiter.c:198-205). The caller measures what the reused pivots do to
    /// this system and re-pivots when they show damaging growth.
    pub(crate) fn refactor_keeping_nonzero_pivots(
        &mut self,
        values: &[Value],
    ) -> Result<(), SolverError> {
        self.refactor_with_pivot_alarm(values, 0.0)
    }

    fn refactor_with_pivot_alarm(
        &mut self,
        values: &[Value],
        relative_pivot_alarm: Value,
    ) -> Result<(), SolverError> {
        if self.absolute_pivot_tolerance > 0.0 {
            self.refactor_impl::<true>(values, relative_pivot_alarm)
        } else {
            self.refactor_impl::<false>(values, relative_pivot_alarm)
        }
    }

    fn refactor_impl<const CHECK_ABSOLUTE_PIVOT: bool>(
        &mut self,
        values: &[Value],
        relative_pivot_alarm: Value,
    ) -> Result<(), SolverError> {
        if !self.factored {
            return self.factor(values);
        }
        if values.len() != self.a_rows.len() {
            self.factored = false;
            return Err(SolverError::InvalidCircuit(format!(
                "KLU values length {} does not match analyzed nonzero count {}",
                values.len(),
                self.a_rows.len()
            )));
        }
        // Keep the factor-time row scaling during values-only refactors. Any
        // nonzero diagonal scaling remains algebraically exact; large numeric
        // drift is caught by the pivot-growth test and triggers a fresh factor
        // (which recomputes max-row scaling). This avoids an extra random row
        // scatter over A on every Newton iteration.
        if !CHECK_ABSOLUTE_PIVOT
            && !self.direct_factorization_division
            && let Some(plan) = self.replay_plan()
        {
            let team = self.team.clone();
            return self.refactor_planned(plan, values, relative_pivot_alarm, &mut team.lock());
        }
        let n = self.n;
        let absolute_pivot_tolerance = self.absolute_pivot_tolerance;
        // Slices held here, outside the vectors, stay in registers across the
        // stores of the inner loops.
        let x = self.work.as_mut_slice();
        let col_ptr = self.a_col_ptr.as_slice();
        let (l_col_ptr, l_rows) = (self.l_col_ptr.as_slice(), self.l_rows.as_slice());
        let (u_col_ptr, u_rows) = (self.u_col_ptr.as_slice(), self.u_rows.as_slice());
        let (l_vals, u_vals) = (self.l_vals.as_mut_slice(), self.u_vals.as_mut_slice());
        let mut use_diag_recip = true;
        let reciprocal_pivot_growth = self.diagnostics.reciprocal_pivot_growth;
        let mut min_abs_pivot = Value::INFINITY;
        let mut max_abs_pivot: Value = 0.0;
        let direct_factorization_division = self.direct_factorization_division;
        let unit_row_scale = self.unit_row_scale;
        let mut lost_digits = false;

        for j in 0..n {
            let a_col = self.col_perm[j] as usize;
            // Scatter A's column into pivot space through the precomputed
            // targets — one u32 load + one store per nonzero, no
            // row-index load, no permutation lookup.
            let (a_begin, a_end) = (col_ptr[a_col], col_ptr[a_col + 1]);
            let mut input_max = 0.0_f64;
            // `value * 0.0` adds zero for a finite value and NaN for any
            // other. An overflow stays non-finite until the column stores it
            // in U or L, so one test per column finds it and the update loop
            // needs none.
            let mut poison = 0.0_f64;
            let slots = &self.a_scatter[a_begin..a_end];
            if unit_row_scale {
                for (&slot, &v) in slots.iter().zip(&values[a_begin..a_end]) {
                    x[slot as usize] = v;
                    poison += v * 0.0;
                    input_max = larger(input_max, v.abs());
                }
            } else {
                for ((&slot, &scale), &v) in slots
                    .iter()
                    .zip(&self.a_entry_scale[a_begin..a_end])
                    .zip(&values[a_begin..a_end])
                {
                    let scaled = match scaled_entry(v, scale) {
                        Ok(scaled) => scaled,
                        Err(error) => {
                            self.factored = false;
                            return Err(error);
                        }
                    };
                    x[slot as usize] = scaled;
                    input_max = larger(input_max, scaled.abs());
                }
            }

            let (u_begin, u_end) = (u_col_ptr[j], u_col_ptr[j + 1]);
            // Off-diagonal U entries replay in stored elimination order;
            // the diagonal is the final slot.
            let mut col_max = 0.0_f64;
            for (&k, u) in u_rows[u_begin..u_end - 1]
                .iter()
                .zip(&mut u_vals[u_begin..u_end - 1])
            {
                let k = k as usize;
                let alpha = std::mem::take(&mut x[k]);
                poison += alpha * 0.0;
                *u = alpha;
                col_max = larger(col_max, alpha.abs());
                if alpha != 0.0 {
                    let (ls, le) = (l_col_ptr[k], l_col_ptr[k + 1]);
                    // Paired slice iteration elides the per-element bounds
                    // checks on the index/value arrays. (A 2-way manual
                    // unroll was measured and rejected: −3% on the long
                    // expander columns but +7-9% on circuit-typical 3-5
                    // entry columns, where chunking overhead dominates.)
                    for (&row, &lv) in l_rows[ls..le].iter().zip(&l_vals[ls..le]) {
                        x[row as usize] -= alpha * lv;
                    }
                }
            }

            let pivot = x[j];
            x[j] = 0.0;
            // Cache the pivot reciprocal for the optimized factor/solve path.
            let pivot_recip = 1.0 / pivot;
            let multiply = !direct_factorization_division && pivot_recip.is_finite();
            let (ls, le) = (l_col_ptr[j], l_col_ptr[j + 1]);
            for (&row, slot) in l_rows[ls..le].iter().zip(&mut l_vals[ls..le]) {
                let v = std::mem::take(&mut x[row as usize]);
                poison += v * 0.0;
                col_max = larger(col_max, v.abs());
                *slot = if multiply { v * pivot_recip } else { v / pivot };
            }
            col_max = larger(col_max, pivot.abs());

            if poison != 0.0 || poison.is_nan() || !pivot.is_finite() {
                self.factored = false;
                return Err(SolverError::Overflow);
            }
            if pivot == 0.0 || pivot.abs() < relative_pivot_alarm * col_max {
                self.factored = false;
                return Err(SolverError::PivotGrowth);
            }
            let pivot_abs = pivot.abs();
            if CHECK_ABSOLUTE_PIVOT {
                let original_row = self.row_perm[j] as usize;
                if pivot_abs / self.row_scale[original_row] < absolute_pivot_tolerance {
                    self.factored = false;
                    return Err(SolverError::PivotGrowth);
                }
            }
            min_abs_pivot = min_abs_pivot.min(pivot_abs);
            max_abs_pivot = max_abs_pivot.max(pivot_abs);
            lost_digits |= pivot_abs < CANCELLED_PIVOT_RATIO * input_max;
            u_vals[u_end - 1] = pivot;
            use_diag_recip &= pivot_recip.is_finite();
            self.u_diag_recip[j] = pivot_recip;
        }
        self.use_diag_recip = use_diag_recip;
        self.diagnostics = KluDiagnostics {
            reciprocal_pivot_growth,
            diagonal_rcond: if max_abs_pivot > 0.0 {
                min_abs_pivot / max_abs_pivot
            } else {
                0.0
            },
            min_abs_pivot,
            max_abs_pivot,
        };
        self.lost_digits = Some(lost_digits || self.lost_below_pivot());
        self.pivots_reused = true;
        Ok(())
    }

    /// The plan of the current pattern, once a second refactorization replays
    /// it and one pays. A pattern whose plan cannot be stored stays with the
    /// column loop.
    fn replay_plan(&mut self) -> Option<Box<TreePlan>> {
        match std::mem::take(&mut self.replay) {
            Replay::Planned(plan) => return Some(plan),
            Replay::PlanNext => {
                let filled = supernodes::blocks_pay(&self.l_col_ptr, &self.u_col_ptr, &self.u_rows);
                if let Ok(Some(plan)) = TreePlan::new(&self.pattern(), filled) {
                    return Some(Box::new(plan));
                }
                self.replay = Replay::Columns;
            }
            Replay::Undecided => self.replay = Replay::PlanNext,
            Replay::Columns => self.replay = Replay::Columns,
        }
        None
    }

    /// Note a solve with the current factors, and list the steps of their
    /// pattern once it has served a few.
    pub(crate) fn list_steps_in_time(&mut self) {
        const SOLVES: u32 = 8;
        if !self.factored {
            return;
        }
        self.listing = match self.listing {
            Listing::After(_) if self.n > steps::MOST_UNKNOWNS => Listing::Declined,
            Listing::After(SOLVES) => {
                let filled = supernodes::blocks_pay(&self.l_col_ptr, &self.u_col_ptr, &self.u_rows);
                match TreePlan::new(&self.pattern(), filled) {
                    Ok(None) => match Steps::new(&self.pattern(), &self.a_rows, &self.row_perm) {
                        Ok(Some(steps)) => Listing::Listed(steps),
                        _ => Listing::Declined,
                    },
                    _ => Listing::Declined,
                }
            }
            Listing::After(solves) => Listing::After(solves + 1),
            _ => return,
        };
    }

    /// Whether [`Self::replay_in_steps`] and [`Self::solve_in_steps`] can
    /// serve the current factors.
    #[inline]
    pub(crate) fn goes_by_steps(&self) -> bool {
        matches!(self.listing, Listing::Listed(_))
            && self.factored
            && self.unit_row_scale
            && self.use_diag_recip
            && self.lost_digits == Some(false)
    }

    /// [`Self::refactor`] for a small system whose factors go by steps.
    /// `keep_nonzero_pivots` makes it [`Self::refactor_keeping_nonzero_pivots`].
    ///
    /// False leaves the factors of no matrix at all: where a pivot is to be
    /// refused, lost its digits or comes close to either, and where a value
    /// is not finite. The caller then refactors in the ordinary way, which
    /// tells these apart.
    pub(crate) fn replay_in_steps(&mut self, values: &[Value], keep_nonzero_pivots: bool) -> bool {
        let Listing::Listed(steps) = &mut self.listing else {
            return false;
        };
        let factors = steps::Factors {
            l: &mut self.l_vals,
            u: &mut self.u_vals,
            reciprocals: &mut self.u_diag_recip,
        };
        let pivot_alarm = if keep_nonzero_pivots {
            0.0
        } else {
            REFACTOR_PIVOT_TOL
        };
        let Some((min_abs_pivot, max_abs_pivot)) = steps.refactor(values, factors, pivot_alarm)
        else {
            return false;
        };
        self.diagnostics = KluDiagnostics {
            reciprocal_pivot_growth: self.diagnostics.reciprocal_pivot_growth,
            diagonal_rcond: min_abs_pivot / max_abs_pivot,
            min_abs_pivot,
            max_abs_pivot,
        };
        if self.lost_below_pivot() {
            self.lost_digits = Some(true);
            return false;
        }
        self.pivots_reused = true;
        true
    }

    /// [`Self::solve`] with factors that go by steps. False, with `out` as it
    /// was, where that would fail.
    pub(crate) fn solve_in_steps(&mut self, b: &[Value], out: &mut Vec<Value>) -> bool {
        let Listing::Listed(steps) = &mut self.listing else {
            return false;
        };
        let factors = (&*self.l_vals, &*self.u_vals, &*self.u_diag_recip);
        matches!(steps.solve(b, factors, out), Ok(true))
    }

    /// Whether the last [`Self::solve_in_steps`] leaves the residual of every
    /// equation of `values * x = b` within `limit` of the sum of its terms'
    /// magnitudes.
    pub(crate) fn steps_leave_within(
        &mut self,
        values: &[Value],
        b: &[Value],
        limit: Value,
    ) -> bool {
        let Listing::Listed(steps) = &mut self.listing else {
            return false;
        };
        steps.leaves_within(values, b, limit)
    }

    fn pattern(&self) -> Pattern<'_> {
        Pattern {
            a_col_ptr: &self.a_col_ptr,
            col_perm: &self.col_perm,
            scatter: &self.a_scatter,
            l_col_ptr: &self.l_col_ptr,
            l_rows: &self.l_rows,
            u_col_ptr: &self.u_col_ptr,
            u_rows: &self.u_rows,
        }
    }

    fn refactor_planned(
        &mut self,
        mut plan: Box<TreePlan>,
        values: &[Value],
        relative_pivot_alarm: Value,
        team: &mut WorkerTeam,
    ) -> Result<(), SolverError> {
        let outcome = plan.refactor(
            &Pattern {
                a_col_ptr: &self.a_col_ptr,
                col_perm: &self.col_perm,
                scatter: &self.a_scatter,
                l_col_ptr: &self.l_col_ptr,
                l_rows: &self.l_rows,
                u_col_ptr: &self.u_col_ptr,
                u_rows: &self.u_rows,
            },
            subtrees::Input {
                entry_scale: &self.a_entry_scale,
                values,
            },
            &subtrees::Factors {
                l_vals: Shared::new(&mut self.l_vals),
                u_vals: Shared::new(&mut self.u_vals),
                u_diag_recip: Shared::new(&mut self.u_diag_recip),
            },
            relative_pivot_alarm,
            team,
        );
        self.replay = Replay::Planned(plan);
        let pivots = match outcome {
            Ok(pivots) => pivots,
            Err(error) => {
                self.factored = false;
                return Err(error);
            }
        };
        self.use_diag_recip = pivots.finite_reciprocals;
        self.diagnostics = KluDiagnostics {
            reciprocal_pivot_growth: self.diagnostics.reciprocal_pivot_growth,
            diagonal_rcond: if pivots.max_abs > 0.0 {
                pivots.min_abs / pivots.max_abs
            } else {
                0.0
            },
            min_abs_pivot: pivots.min_abs,
            max_abs_pivot: pivots.max_abs,
        };
        self.lost_digits = Some(pivots.lost_digits || self.lost_below_pivot());
        self.pivots_reused = true;
        Ok(())
    }

    /// Solve `A x = b` with the current factorization. Allocation-free
    /// after warmup: the un-permutation stages through the persistent
    /// scratch instead of cloning.
    pub fn solve(&mut self, b: &[Value], out: &mut Vec<Value>) -> Result<(), SolverError> {
        if !self.factored {
            return Err(SolverError::SingularMatrix);
        }
        let n = self.n;
        if b.len() != n {
            return Err(SolverError::InvalidCircuit(format!(
                "KLU right-hand side length {} does not match matrix dimension {}",
                b.len(),
                n
            )));
        }
        if matches!(&self.replay, Replay::Planned(plan) if plan.shares_solves()) {
            return self.solve_planned(b, out);
        }
        let x = &mut self.work;

        // Permute b into pivot space: pivot position k reads original row.
        for (slot, &row) in x[..n].iter_mut().zip(&self.row_perm) {
            let row = row as usize;
            let scaled = b[row] * self.row_scale[row];
            if !scaled.is_finite() {
                return Err(SolverError::Overflow);
            }
            *slot = scaled;
        }
        // Forward solve L y = Pb (unit diagonal).
        for k in 0..n {
            let xk = x[k];
            if xk != 0.0 {
                let (ls, le) = (self.l_col_ptr[k], self.l_col_ptr[k + 1]);
                for (&row, &lv) in self.l_rows[ls..le].iter().zip(&self.l_vals[ls..le]) {
                    x[row as usize] -= xk * lv;
                }
            }
        }
        // Back solve U z = y; columns hold the diagonal last. Ordinary
        // circuit pivots use cached reciprocals, avoiding one serial hardware
        // divide per unknown. Keep an exact-division path for subnormal pivots
        // whose reciprocal overflows even though the original system may be
        // representable.
        if self.use_diag_recip && !self.direct_diagonal_division {
            for j in (0..n).rev() {
                let u_begin = self.u_col_ptr[j];
                let u_end = self.u_col_ptr[j + 1];
                let zj = x[j] * self.u_diag_recip[j];
                if !zj.is_finite() {
                    return Err(SolverError::Overflow);
                }
                x[j] = zj;
                if zj != 0.0 {
                    for (&row, &uv) in self.u_rows[u_begin..u_end - 1]
                        .iter()
                        .zip(&self.u_vals[u_begin..u_end - 1])
                    {
                        x[row as usize] -= zj * uv;
                    }
                }
            }
        } else {
            for j in (0..n).rev() {
                let u_begin = self.u_col_ptr[j];
                let u_end = self.u_col_ptr[j + 1];
                let diag = self.u_vals[u_end - 1];
                let zj = x[j] / diag;
                if !zj.is_finite() {
                    return Err(SolverError::Overflow);
                }
                x[j] = zj;
                if zj != 0.0 {
                    for (&row, &uv) in self.u_rows[u_begin..u_end - 1]
                        .iter()
                        .zip(&self.u_vals[u_begin..u_end - 1])
                    {
                        x[row as usize] -= zj * uv;
                    }
                }
            }
        }
        // Un-permute columns into the output: the solution component for
        // original column `col_perm[j]` is z[j].
        resize_fallible(out, n, 0.0)?;
        for (&col, &zj) in self.col_perm.iter().zip(&x[..n]) {
            out[col as usize] = zj;
        }
        Ok(())
    }

    fn solve_planned(&mut self, b: &[Value], out: &mut Vec<Value>) -> Result<(), SolverError> {
        resize_fallible(out, self.n, 0.0)?;
        let Replay::Planned(mut plan) = std::mem::take(&mut self.replay) else {
            return Err(SolverError::SingularMatrix);
        };
        let reciprocals = self.use_diag_recip && !self.direct_diagonal_division;
        let outcome = plan.solve(
            &self.pattern(),
            &subtrees::Solve {
                row_perm: &self.row_perm,
                row_scale: &self.row_scale,
                l_vals: &self.l_vals,
                u_vals: &self.u_vals,
                u_diag_recip: reciprocals.then_some(&self.u_diag_recip),
            },
            b,
            out,
            &mut self.team.lock(),
        );
        self.replay = Replay::Planned(plan);
        outcome
    }

    /// Solve `A^T x = b` with the current factorization. The transposed
    /// triangular kernels reuse the same factors and perform no refactor.
    pub fn solve_transpose(
        &mut self,
        b: &[Value],
        out: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_many_impl(b, 1, out, true)
    }

    /// Solve `A X = B` for column-major right-hand sides. `b` and `out` use
    /// dense column-major layout with `n` consecutive values per RHS.
    pub fn solve_many(
        &mut self,
        b: &[Value],
        rhs_count: usize,
        out: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_many_impl(b, rhs_count, out, false)
    }

    /// Solve `A^T X = B` for column-major right-hand sides.
    pub fn solve_many_transpose(
        &mut self,
        b: &[Value],
        rhs_count: usize,
        out: &mut Vec<Value>,
    ) -> Result<(), SolverError> {
        self.solve_many_impl(b, rhs_count, out, true)
    }

    fn solve_many_impl(
        &mut self,
        b: &[Value],
        rhs_count: usize,
        out: &mut Vec<Value>,
        transpose: bool,
    ) -> Result<(), SolverError> {
        if !self.factored {
            return Err(SolverError::SingularMatrix);
        }
        let required = self.n.checked_mul(rhs_count).ok_or_else(|| {
            SolverError::InvalidCircuit("KLU right-hand-side size overflow".to_string())
        })?;
        if b.len() != required {
            return Err(SolverError::InvalidCircuit(format!(
                "KLU batched RHS length {} does not match {}x{}",
                b.len(),
                self.n,
                rhs_count
            )));
        }
        if rhs_count == 0 {
            out.clear();
            return Ok(());
        }

        let n = self.n;
        let work = &mut self.batch_work;
        resize_fallible(work, required, 0.0)?;
        if transpose {
            // P_c^T b. Work is pivot-major so values for every RHS touched by
            // a sparse edge are contiguous and the inner loops vectorize.
            for (j, &col) in self.col_perm.iter().enumerate() {
                let col = col as usize;
                for rhs in 0..rhs_count {
                    let value = b[rhs * n + col];
                    if !value.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                    work[j * rhs_count + rhs] = value;
                }
            }

            // U^T y = P_c^T b.
            for j in 0..n {
                let (us, ue) = (self.u_col_ptr[j], self.u_col_ptr[j + 1]);
                let target = j * rhs_count;
                for (&row, &uv) in self.u_rows[us..ue - 1].iter().zip(&self.u_vals[us..ue - 1]) {
                    let source = row as usize * rhs_count;
                    for rhs in 0..rhs_count {
                        work[target + rhs] -= uv * work[source + rhs];
                    }
                }
                for rhs in 0..rhs_count {
                    let solved = if self.use_diag_recip && !self.direct_diagonal_division {
                        work[target + rhs] * self.u_diag_recip[j]
                    } else {
                        work[target + rhs] / self.u_vals[ue - 1]
                    };
                    if !solved.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                    work[target + rhs] = solved;
                }
            }
            // L^T w = y (unit diagonal).
            for j in (0..n).rev() {
                let (ls, le) = (self.l_col_ptr[j], self.l_col_ptr[j + 1]);
                let target = j * rhs_count;
                for (&row, &lv) in self.l_rows[ls..le].iter().zip(&self.l_vals[ls..le]) {
                    let source = row as usize * rhs_count;
                    for rhs in 0..rhs_count {
                        work[target + rhs] -= lv * work[source + rhs];
                    }
                }
            }

            resize_fallible(out, required, 0.0)?;
            for (j, &row) in self.row_perm.iter().enumerate() {
                let row = row as usize;
                let scale = self.row_scale[row];
                for rhs in 0..rhs_count {
                    let value = work[j * rhs_count + rhs] * scale;
                    if !value.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                    out[rhs * n + row] = value;
                }
            }
        } else {
            // P_r D_r B.
            for (j, &row) in self.row_perm.iter().enumerate() {
                let row = row as usize;
                let scale = self.row_scale[row];
                for rhs in 0..rhs_count {
                    let value = b[rhs * n + row] * scale;
                    if !value.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                    work[j * rhs_count + rhs] = value;
                }
            }
            // L Y = P_r D_r B.
            for j in 0..n {
                let (ls, le) = (self.l_col_ptr[j], self.l_col_ptr[j + 1]);
                for (&row, &lv) in self.l_rows[ls..le].iter().zip(&self.l_vals[ls..le]) {
                    let target = row as usize * rhs_count;
                    let source = j * rhs_count;
                    for rhs in 0..rhs_count {
                        work[target + rhs] -= work[source + rhs] * lv;
                    }
                }
            }
            // U Z = Y.
            for j in (0..n).rev() {
                let (us, ue) = (self.u_col_ptr[j], self.u_col_ptr[j + 1]);
                let source = j * rhs_count;
                for rhs in 0..rhs_count {
                    let solved = if self.use_diag_recip && !self.direct_diagonal_division {
                        work[source + rhs] * self.u_diag_recip[j]
                    } else {
                        work[source + rhs] / self.u_vals[ue - 1]
                    };
                    if !solved.is_finite() {
                        return Err(SolverError::Overflow);
                    }
                    work[source + rhs] = solved;
                }
                for (&row, &uv) in self.u_rows[us..ue - 1].iter().zip(&self.u_vals[us..ue - 1]) {
                    let target = row as usize * rhs_count;
                    for rhs in 0..rhs_count {
                        work[target + rhs] -= work[source + rhs] * uv;
                    }
                }
            }

            resize_fallible(out, required, 0.0)?;
            for (j, &col) in self.col_perm.iter().enumerate() {
                let col = col as usize;
                for rhs in 0..rhs_count {
                    out[rhs * n + col] = work[j * rhs_count + rhs];
                }
            }
        }
        Ok(())
    }
}

/// Validate the complete structural contract required by the KLU kernels.
///
/// In particular, rows must be strictly increasing within each column. The
/// refactor scatter uses assignment rather than accumulation, so admitting
/// duplicate coordinates would make the first factorization and later
/// refactorizations represent different matrices.
fn validate_csc_pattern(n: usize, col_ptr: &[usize], row_idx: &[usize]) -> Result<(), SolverError> {
    if n > u32::MAX as usize {
        return Err(SolverError::InvalidCircuit(format!(
            "KLU matrix dimension {n} exceeds the u32 kernel index limit"
        )));
    }
    let expected_col_ptr = n
        .checked_add(1)
        .ok_or_else(|| SolverError::InvalidCircuit("KLU matrix dimension overflow".to_string()))?;
    if col_ptr.len() != expected_col_ptr {
        return Err(SolverError::InvalidCircuit(format!(
            "KLU column-pointer length {} does not match dimension {}",
            col_ptr.len(),
            n
        )));
    }
    if col_ptr.first().copied() != Some(0) {
        return Err(SolverError::InvalidCircuit(
            "KLU column pointers must start at zero".to_string(),
        ));
    }
    if col_ptr.last().copied() != Some(row_idx.len()) {
        return Err(SolverError::InvalidCircuit(format!(
            "KLU final column pointer {:?} does not match row-index length {}",
            col_ptr.last(),
            row_idx.len()
        )));
    }
    for col in 0..n {
        let begin = col_ptr[col];
        let end = col_ptr[col + 1];
        if begin > end || end > row_idx.len() {
            return Err(SolverError::InvalidCircuit(format!(
                "KLU column {col} has invalid range {begin}..{end} for {} row indices",
                row_idx.len()
            )));
        }
        let mut previous = None;
        for &row in &row_idx[begin..end] {
            if row >= n {
                return Err(SolverError::InvalidCircuit(format!(
                    "KLU row index {row} in column {col} exceeds dimension {n}"
                )));
            }
            if previous.is_some_and(|value| row <= value) {
                return Err(SolverError::InvalidCircuit(format!(
                    "KLU row indices in column {col} must be strictly increasing"
                )));
            }
            previous = Some(row);
        }
    }
    Ok(())
}

pub(crate) struct BtfOrder {
    pub(crate) col_perm: Vec<usize>,
    matched_row_for_col: Vec<u32>,
    row_block: Vec<u32>,
    col_block: Vec<u32>,
    block_count: usize,
}

/// Find a structural transversal with a greedy diagonal-first seed followed
/// by explicit-stack augmenting paths. The common MNA case matches almost
/// entirely in the two linear seed passes; the augmenting phase handles ideal
/// source rows and other missing-diagonal structures without recursion.
fn structural_matching(
    n: usize,
    col_ptr: &[usize],
    row_idx: &[usize],
) -> Option<(Vec<usize>, Vec<usize>)> {
    let unmatched = usize::MAX;
    let mut matched_row_for_col = vec![unmatched; n];
    let mut matched_col_for_row = vec![unmatched; n];

    // Preserve ordinary circuit diagonals whenever they are structurally
    // available; this minimizes augmenting work and keeps pivots intuitive.
    for col in 0..n {
        if row_idx[col_ptr[col]..col_ptr[col + 1]]
            .binary_search(&col)
            .is_ok()
            && matched_col_for_row[col] == unmatched
        {
            matched_row_for_col[col] = col;
            matched_col_for_row[col] = col;
        }
    }
    // Greedily consume any free row for columns without a diagonal match.
    for col in 0..n {
        if matched_row_for_col[col] != unmatched {
            continue;
        }
        if let Some(&row) = row_idx[col_ptr[col]..col_ptr[col + 1]]
            .iter()
            .find(|&&row| matched_col_for_row[row] == unmatched)
        {
            matched_row_for_col[col] = row;
            matched_col_for_row[row] = col;
        }
    }

    let mut seen_rows = vec![0usize; n];
    let mut seen_cols = vec![0usize; n];
    let mut parent_col_for_row = vec![unmatched; n];
    let mut stack = Vec::<(usize, usize)>::new();
    let work_limit = row_idx.len().saturating_mul(8).max(n);
    let mut work = 0usize;
    for start_col in 0..n {
        if matched_row_for_col[start_col] != unmatched {
            continue;
        }
        let stamp = start_col.saturating_add(1);
        stack.clear();
        seen_cols[start_col] = stamp;
        stack.push((start_col, col_ptr[start_col]));
        let mut augmented = false;

        while let Some((col, next_entry)) = stack.last_mut() {
            work = work.saturating_add(1);
            if work > work_limit {
                return None;
            }
            let col = *col;
            if *next_entry >= col_ptr[col + 1] {
                stack.pop();
                continue;
            }
            let row = row_idx[*next_entry];
            *next_entry += 1;
            if seen_rows[row] == stamp {
                continue;
            }
            seen_rows[row] = stamp;
            parent_col_for_row[row] = col;

            let next_col = matched_col_for_row[row];
            if next_col == unmatched {
                // Flip the alternating path from the free row back to the
                // unmatched start column.
                let mut free_row = row;
                loop {
                    let path_col = parent_col_for_row[free_row];
                    let previous_row = matched_row_for_col[path_col];
                    matched_row_for_col[path_col] = free_row;
                    matched_col_for_row[free_row] = path_col;
                    if previous_row == unmatched {
                        break;
                    }
                    free_row = previous_row;
                }
                augmented = true;
                break;
            }
            if seen_cols[next_col] != stamp {
                seen_cols[next_col] = stamp;
                stack.push((next_col, col_ptr[next_col]));
            }
        }
        if !augmented {
            return None;
        }
    }

    Some((matched_row_for_col, matched_col_for_row))
}

#[derive(Debug)]
struct FlatGraph {
    ptr: Vec<usize>,
    nodes: Vec<usize>,
}

impl FlatGraph {
    #[inline]
    fn len(&self) -> usize {
        self.ptr.len().saturating_sub(1)
    }

    #[inline]
    fn neighbors(&self, node: usize) -> &[usize] {
        &self.nodes[self.ptr[node]..self.ptr[node + 1]]
    }

    fn transpose(&self) -> Self {
        let n = self.len();
        let mut ptr = vec![0usize; n + 1];
        for &target in &self.nodes {
            ptr[target + 1] += 1;
        }
        for node in 0..n {
            ptr[node + 1] += ptr[node];
        }
        let mut cursor = ptr[..n].to_vec();
        let mut nodes = vec![0usize; self.nodes.len()];
        for source in 0..n {
            for &target in self.neighbors(source) {
                nodes[cursor[target]] = source;
                cursor[target] += 1;
            }
        }
        Self { ptr, nodes }
    }
}

/// Iterative Kosaraju SCC decomposition over flat CSR storage. Avoiding one
/// heap allocation per graph node matters for large reducible MNA systems.
fn strongly_connected_components(adjacency: &FlatGraph) -> (Vec<usize>, usize) {
    let n = adjacency.len();
    let reverse = adjacency.transpose();

    let mut seen = vec![false; n];
    let mut finish = Vec::with_capacity(n);
    let mut dfs = Vec::<(usize, usize)>::new();
    for start in 0..n {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        dfs.push((start, adjacency.ptr[start]));
        while let Some((node, next)) = dfs.last_mut() {
            if *next < adjacency.ptr[*node + 1] {
                let target = adjacency.nodes[*next];
                *next += 1;
                if !seen[target] {
                    seen[target] = true;
                    dfs.push((target, adjacency.ptr[target]));
                }
            } else {
                if let Some((finished, _)) = dfs.pop() {
                    finish.push(finished);
                }
            }
        }
    }

    let mut component_of = vec![usize::MAX; n];
    let mut stack = Vec::new();
    let mut component_count = 0;
    for &start in finish.iter().rev() {
        if component_of[start] != usize::MAX {
            continue;
        }
        let component = component_count;
        component_count += 1;
        component_of[start] = component;
        stack.push(start);
        while let Some(node) = stack.pop() {
            for &target in reverse.neighbors(node) {
                if component_of[target] == usize::MAX {
                    component_of[target] = component;
                    stack.push(target);
                }
            }
        }
    }
    (component_of, component_count)
}

/// KLU symbolic ordering: maximum transversal, BTF, then AMD within blocks.
pub(crate) fn btf_fill_order(
    n: usize,
    col_ptr: &[usize],
    row_idx: &[usize],
    ordering: FillOrdering,
) -> Result<Option<BtfOrder>, SolverError> {
    if n == 0 {
        return Ok(Some(BtfOrder {
            col_perm: Vec::new(),
            matched_row_for_col: Vec::new(),
            row_block: Vec::new(),
            col_block: Vec::new(),
            block_count: 0,
        }));
    }
    let Some((matched_row_for_col, matched_col_for_row)) = structural_matching(n, col_ptr, row_idx)
    else {
        return Ok(None);
    };

    let mut adjacency_ptr = vec![0usize; n + 1];
    for col in 0..n {
        for &row in &row_idx[col_ptr[col]..col_ptr[col + 1]] {
            let target = matched_col_for_row[row];
            if target != col {
                adjacency_ptr[col + 1] += 1;
            }
        }
    }
    for col in 0..n {
        adjacency_ptr[col + 1] += adjacency_ptr[col];
    }
    let mut adjacency_nodes = Vec::with_capacity(adjacency_ptr[n]);
    for col in 0..n {
        for &row in &row_idx[col_ptr[col]..col_ptr[col + 1]] {
            let target = matched_col_for_row[row];
            if target != col {
                adjacency_nodes.push(target);
            }
        }
    }
    let adjacency = FlatGraph {
        ptr: adjacency_ptr,
        nodes: adjacency_nodes,
    };
    let (component_of, block_count) = strongly_connected_components(&adjacency);
    let mut component_ptr = vec![0usize; block_count + 1];
    for &component in &component_of {
        component_ptr[component + 1] += 1;
    }
    for component in 0..block_count {
        component_ptr[component + 1] += component_ptr[component];
    }
    let mut component_cursor = component_ptr[..block_count].to_vec();
    let mut component_nodes = vec![0usize; n];
    for (col, &component) in component_of.iter().enumerate() {
        component_nodes[component_cursor[component]] = col;
        component_cursor[component] += 1;
    }
    let mut col_block = vec![0u32; n];
    let mut row_block = vec![0u32; n];
    let mut col_perm = Vec::with_capacity(n);
    let mut local_position = vec![usize::MAX; n];
    let mut local_col_ptr = Vec::new();
    let mut local_rows = Vec::new();

    for block in 0..block_count {
        let nodes = &mut component_nodes[component_ptr[block]..component_ptr[block + 1]];
        nodes.sort_unstable();
        for (local, &col) in nodes.iter().enumerate() {
            local_position[col] = local;
            col_block[col] = block as u32;
            row_block[matched_row_for_col[col]] = block as u32;
        }

        if nodes.len() == 1 {
            col_perm.push(nodes[0]);
        } else {
            local_col_ptr.clear();
            local_rows.clear();
            reserve_for(&mut local_col_ptr, nodes.len().saturating_add(1))?;
            let block_input_nnz = nodes.iter().fold(0usize, |count, &col| {
                count.saturating_add(col_ptr[col + 1].saturating_sub(col_ptr[col]))
            });
            reserve_for(&mut local_rows, block_input_nnz)?;
            local_col_ptr.push(0);
            for &original_col in nodes.iter() {
                let local_begin = local_rows.len();
                for &row in &row_idx[col_ptr[original_col]..col_ptr[original_col + 1]] {
                    let target_col = matched_col_for_row[row];
                    if component_of[target_col] == component_of[original_col] {
                        local_rows.push(local_position[target_col]);
                    }
                }
                local_rows[local_begin..].sort_unstable();
                local_col_ptr.push(local_rows.len());
            }
            let local_order = fill_order(nodes.len(), &local_col_ptr, &local_rows, ordering)?;
            col_perm.extend(local_order.into_iter().map(|local| nodes[local]));
        }

        for &col in nodes.iter() {
            local_position[col] = usize::MAX;
        }
    }

    Ok(Some(BtfOrder {
        col_perm,
        matched_row_for_col: matched_row_for_col
            .into_iter()
            .map(|row| row as u32)
            .collect(),
        row_block,
        col_block,
        block_count,
    }))
}

pub(crate) fn fill_order(
    n: usize,
    col_ptr: &[usize],
    row_idx: &[usize],
    ordering: FillOrdering,
) -> Result<Vec<usize>, SolverError> {
    match ordering {
        FillOrdering::MatchedPivots => amd_order(n, col_ptr, row_idx),
        FillOrdering::AnyPivots => any_pivot_order(n, col_ptr, row_idx),
    }
}

/// Column approximate minimum degree order via faer, for factors that may
/// pivot on any row; see [`FillOrdering::AnyPivots`]. Step k eliminates
/// column `perm[k]`. The rows of each column must ascend.
fn any_pivot_order(
    n: usize,
    col_ptr: &[usize],
    row_idx: &[usize],
) -> Result<Vec<usize>, SolverError> {
    use faer::dyn_stack::{MemBuffer, MemStack};
    use faer::sparse::linalg::colamd;
    use faer::sparse::{FaerError, SymbolicSparseColMatRef};

    if n == 0 {
        return Ok(Vec::new());
    }
    let csc = SymbolicSparseColMatRef::new_checked(n, n, col_ptr, None, row_idx);
    let mut perm = Vec::new();
    resize_fallible(&mut perm, n, 0usize)?;
    let mut perm_inv = Vec::new();
    resize_fallible(&mut perm_inv, n, 0usize)?;
    let mut mem = MemBuffer::try_new(colamd::order_scratch::<usize>(n, n, row_idx.len()))
        .map_err(|_| SolverError::OutOfMemory)?;
    // A supply rail's row meets every column, so counting it would make
    // `A^T A` full and the order meaningless. The authors of the method set
    // rows and columns of more than 10 sqrt(n) entries aside; faer takes that
    // limit as a fraction of n.
    let dense = 10.0 / (n as f64).sqrt();
    colamd::order(
        &mut perm,
        &mut perm_inv,
        csc,
        colamd::Control {
            dense_row: dense,
            dense_col: dense,
            ..colamd::Control::default()
        },
        MemStack::new(&mut mem),
    )
    .map_err(|error| match error {
        FaerError::OutOfMemory => SolverError::OutOfMemory,
        _ => SolverError::InvalidCircuit("column ordering failed".to_string()),
    })?;
    Ok(perm)
}

/// AMD ordering on the symmetrized pattern via faer (the fill-reducing
/// ordering KLU applies inside its blocks). Returns the permutation as
/// "step k eliminates original column `perm[k]`", or `None` when the
/// pattern is rejected (caller falls back to natural order).
fn amd_order(n: usize, col_ptr: &[usize], row_idx: &[usize]) -> Result<Vec<usize>, SolverError> {
    use faer::dyn_stack::{MemBuffer, MemStack};
    use faer::sparse::SymbolicSparseColMatRef;
    use faer::sparse::linalg::amd;

    if n == 0 {
        return Ok(Vec::new());
    }
    let csc = SymbolicSparseColMatRef::new_checked(n, n, col_ptr, None, row_idx);

    let mut perm = Vec::new();
    resize_fallible(&mut perm, n, 0usize)?;
    let mut perm_inv = Vec::new();
    resize_fallible(&mut perm_inv, n, 0usize)?;
    let mut mem = MemBuffer::try_new(amd::order_scratch::<usize>(n, row_idx.len()))
        .map_err(|_| SolverError::OutOfMemory)?;
    amd::order(
        &mut perm,
        &mut perm_inv,
        csc,
        amd::Control::default(),
        MemStack::new(&mut mem),
    )
    .map_err(|error| match error {
        faer::sparse::FaerError::OutOfMemory => SolverError::OutOfMemory,
        faer::sparse::FaerError::IndexOverflow => {
            SolverError::InvalidCircuit("AMD ordering exceeded the backend index range".to_string())
        }
        _ => SolverError::InvalidCircuit("AMD ordering failed".to_string()),
    })?;
    Ok(perm)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dense reference solve (partial pivoting) for validation.
    fn dense_solve(n: usize, a: &[Vec<Value>], b: &[Value]) -> Option<Vec<Value>> {
        let mut m: Vec<Vec<Value>> = a.to_vec();
        let mut x: Vec<Value> = b.to_vec();
        for col in 0..n {
            let piv =
                (col..n).max_by(|&i, &j| m[i][col].abs().partial_cmp(&m[j][col].abs()).unwrap())?;
            if m[piv][col].abs() < 1e-300 {
                return None;
            }
            m.swap(col, piv);
            x.swap(col, piv);
            for row in col + 1..n {
                // `row > col`, so the split keeps the pivot row in `above` and
                // puts the row being eliminated at the head of `below`.
                let (above, below) = m.split_at_mut(row);
                let pivot_row = &above[col];
                let target_row = &mut below[0];
                let f = target_row[col] / pivot_row[col];
                if f != 0.0 {
                    for (target, &pivot) in target_row[col..n].iter_mut().zip(&pivot_row[col..n]) {
                        *target -= f * pivot;
                    }
                    x[row] -= f * x[col];
                }
            }
        }
        for col in (0..n).rev() {
            x[col] /= m[col][col];
            for row in 0..col {
                let f = m[row][col];
                x[row] -= f * x[col];
                m[row][col] = 0.0;
            }
        }
        Some(x)
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut v = self.0;
            v ^= v >> 12;
            v ^= v << 25;
            v ^= v >> 27;
            self.0 = v;
            v.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn unit(&mut self) -> Value {
            (self.next() >> 11) as Value / (1u64 << 53) as Value
        }
    }

    /// Random circuit-like sparse matrix: dominant diagonal plus a few
    /// symmetric-ish couplings and one asymmetric entry per column.
    fn random_system(
        rng: &mut Rng,
        n: usize,
    ) -> (Vec<usize>, Vec<usize>, Vec<Value>, Vec<Vec<Value>>) {
        let mut dense = vec![vec![0.0; n]; n];
        // Each column touches `dense[j][j]`, `dense[i][j]` and `dense[j][i]`
        // for a random `i`, so there is no single row to iterate over.
        #[allow(clippy::needless_range_loop)]
        for j in 0..n {
            dense[j][j] = 1.0 + 4.0 * rng.unit();
            let couplings = 1 + (rng.next() as usize % 3);
            for _ in 0..couplings {
                let i = rng.next() as usize % n;
                if i != j {
                    let v = (rng.unit() - 0.5) * 1.5;
                    dense[i][j] += v;
                    dense[j][i] += v * (0.5 + rng.unit()); // asymmetric
                }
            }
        }
        // CSC of the dense reference.
        let mut col_ptr = vec![0usize];
        let mut rows = Vec::new();
        let mut vals = Vec::new();
        for j in 0..n {
            for (i, row) in dense.iter().enumerate() {
                if row[j] != 0.0 {
                    rows.push(i);
                    vals.push(row[j]);
                }
            }
            col_ptr.push(rows.len());
        }
        (col_ptr, rows, vals, dense)
    }

    fn assert_close(a: &[Value], b: &[Value]) {
        for (x, y) in a.iter().zip(b) {
            let scale = x.abs().max(y.abs()).max(1.0);
            assert!(
                (x - y).abs() <= 1e-9 * scale,
                "solutions diverge: {x} vs {y}"
            );
        }
    }

    #[test]
    fn factor_solve_matches_dense_reference() {
        let mut rng = Rng(0xC1AC_0001);
        for trial in 0..60 {
            let n = 2 + (rng.next() as usize % 40);
            let (col_ptr, rows, vals, dense) = random_system(&mut rng, n);
            let b: Vec<Value> = (0..n).map(|_| rng.unit() * 2.0 - 1.0).collect();
            let expected = dense_solve(n, &dense, &b).expect("dense solvable");

            let mut klu = KluSolver::new();
            klu.analyze(n, &col_ptr, &rows).expect("analyze");
            klu.factor(&vals)
                .unwrap_or_else(|e| panic!("factor failed on trial {trial}: {e:?}"));
            let mut out = Vec::new();
            klu.solve(&b, &mut out).expect("solve");
            assert_close(&out, &expected);
        }
    }

    #[test]
    fn transpose_and_batched_solves_match_dense_references() {
        let mut rng = Rng(0xC1AC_0003);
        for _ in 0..30 {
            let n = 2 + (rng.next() as usize % 30);
            let (col_ptr, rows, vals, dense) = random_system(&mut rng, n);
            let transpose = (0..n)
                .map(|row| (0..n).map(|col| dense[col][row]).collect::<Vec<_>>())
                .collect::<Vec<_>>();
            let rhs_count = 4;
            let mut rhs = Vec::with_capacity(n * rhs_count);
            let mut normal_expected = Vec::with_capacity(n * rhs_count);
            let mut transpose_expected = Vec::with_capacity(n * rhs_count);
            for _ in 0..rhs_count {
                let one_rhs = (0..n).map(|_| rng.unit() * 2.0 - 1.0).collect::<Vec<_>>();
                normal_expected.extend(dense_solve(n, &dense, &one_rhs).unwrap());
                transpose_expected.extend(dense_solve(n, &transpose, &one_rhs).unwrap());
                rhs.extend(one_rhs);
            }

            let mut klu = KluSolver::new();
            klu.analyze(n, &col_ptr, &rows).unwrap();
            klu.factor(&vals).unwrap();

            let mut actual = Vec::new();
            klu.solve_many(&rhs, rhs_count, &mut actual).unwrap();
            assert_close(&actual, &normal_expected);
            klu.solve_many_transpose(&rhs, rhs_count, &mut actual)
                .unwrap();
            assert_close(&actual, &transpose_expected);
            klu.solve_transpose(&rhs[..n], &mut actual).unwrap();
            assert_close(&actual, &transpose_expected[..n]);
        }
    }

    #[test]
    fn refactor_tracks_changing_values() {
        let mut rng = Rng(0xC1AC_0002);
        for _ in 0..25 {
            let n = 3 + (rng.next() as usize % 30);
            let (col_ptr, rows, mut vals, mut dense) = random_system(&mut rng, n);
            let mut klu = KluSolver::new();
            klu.analyze(n, &col_ptr, &rows).expect("analyze");
            klu.factor(&vals).expect("factor");

            // Newton-like value drift on the same pattern.
            for _step in 0..6 {
                for (k, v) in vals.iter_mut().enumerate() {
                    *v *= 1.0 + 0.1 * (rng.unit() - 0.5);
                    let _ = k;
                }
                // Rebuild the dense mirror.
                for col in dense.iter_mut() {
                    for x in col.iter_mut() {
                        *x = 0.0;
                    }
                }
                for j in 0..n {
                    for idx in col_ptr[j]..col_ptr[j + 1] {
                        dense[rows[idx]][j] = vals[idx];
                    }
                }
                let b: Vec<Value> = (0..n).map(|_| rng.unit() * 2.0 - 1.0).collect();
                let expected = dense_solve(n, &dense, &b).expect("dense solvable");

                match klu.refactor(&vals) {
                    Ok(()) => {}
                    Err(SolverError::PivotGrowth) => {
                        klu.factor(&vals).expect("re-factor");
                    }
                    Err(e) => panic!("refactor error: {e:?}"),
                }
                let mut out = Vec::new();
                klu.solve(&b, &mut out).expect("solve");
                assert_close(&out, &expected);
            }
        }
    }

    #[test]
    fn singular_matrix_is_reported_not_panicked() {
        // Column of zeros.
        let n = 3;
        let col_ptr = vec![0, 1, 1, 2];
        let rows = vec![0, 2];
        let vals = vec![1.0, 1.0];
        let mut klu = KluSolver::new();
        klu.analyze(n, &col_ptr, &rows).expect("analyze");
        assert!(matches!(
            klu.factor(&vals),
            Err(SolverError::SingularMatrix)
        ));
    }

    #[test]
    fn malformed_patterns_are_rejected_without_panicking() {
        let mut klu = KluSolver::new();
        for (n, col_ptr, rows) in [
            (2, vec![0, 1], vec![0]),
            (2, vec![1, 1, 1], vec![0]),
            (2, vec![0, 2, 1], vec![0]),
            (2, vec![0, 1, 1], vec![2]),
            (2, vec![0, 2, 2], vec![0, 0]),
            (2, vec![0, 2, 2], vec![1, 0]),
        ] {
            assert!(
                matches!(
                    klu.analyze(n, &col_ptr, &rows),
                    Err(SolverError::InvalidCircuit(_))
                ),
                "accepted malformed CSC pattern: n={n}, col_ptr={col_ptr:?}, rows={rows:?}"
            );
        }

        klu.analyze(1, &[0, 1], &[0]).expect("valid analysis");
        klu.factor(&[2.0]).expect("valid factorization");
        assert!(klu.analyze(2, &[0, 1], &[0]).is_err());
        assert!(matches!(
            klu.solve(&[1.0], &mut Vec::new()),
            Err(SolverError::SingularMatrix)
        ));
        assert!(matches!(
            klu.factor(&[]),
            Err(SolverError::InvalidCircuit(_))
        ));
    }

    #[test]
    fn public_kernel_rejects_invalid_numeric_dimensions_and_values() {
        let mut klu = KluSolver::new();
        let col_ptr = [0, 1, 2];
        let rows = [0, 1];
        klu.analyze(2, &col_ptr, &rows).expect("analyze");

        assert!(matches!(
            klu.factor(&[1.0]),
            Err(SolverError::InvalidCircuit(_))
        ));
        assert!(matches!(
            klu.factor(&[1.0, Value::NAN]),
            Err(SolverError::Overflow)
        ));

        klu.factor(&[2.0, 4.0]).expect("factor");
        assert!(matches!(
            klu.solve(&[1.0], &mut Vec::new()),
            Err(SolverError::InvalidCircuit(_))
        ));
        assert!(matches!(
            klu.solve(&[1.0, Value::INFINITY], &mut Vec::new()),
            Err(SolverError::Overflow)
        ));
        assert!(matches!(
            klu.refactor(&[2.0]),
            Err(SolverError::InvalidCircuit(_))
        ));

        let mut lower = KluSolver::new();
        lower.analyze(2, &[0, 2, 3], &[0, 1, 1]).unwrap();
        lower.factor(&[1.0, 0.5, 1.0]).unwrap();
        assert!(matches!(
            lower.refactor(&[1.0, Value::NAN, 1.0]),
            Err(SolverError::Overflow)
        ));

        for invalid in [Value::NAN, 0.0, -1.0, 1.0 + Value::EPSILON] {
            assert!(matches!(
                lower.set_pivot_tolerance(invalid),
                Err(SolverError::InvalidCircuit(_))
            ));
        }
        for invalid in [Value::NAN, Value::INFINITY, -Value::EPSILON] {
            assert!(matches!(
                lower.set_absolute_pivot_tolerance(invalid),
                Err(SolverError::InvalidCircuit(_))
            ));
        }

        let mut absolute = KluSolver::new();
        absolute.analyze(1, &[0, 1], &[0]).unwrap();
        absolute.set_absolute_pivot_tolerance(1.0e-3).unwrap();
        assert!(matches!(
            absolute.factor(&[1.0e-4]),
            Err(SolverError::SingularMatrix)
        ));
        absolute.set_absolute_pivot_tolerance(0.0).unwrap();
        absolute.factor(&[1.0e-4]).unwrap();

        let mut default_solver = KluSolver::default();
        default_solver.analyze(1, &[0, 1], &[0]).unwrap();
        default_solver.factor(&[2.0]).unwrap();
        let mut solution = Vec::new();
        default_solver.solve(&[4.0], &mut solution).unwrap();
        assert_eq!(solution, [2.0]);
    }

    #[test]
    fn direct_division_controls_factor_and_every_solve_kernel() {
        let direct = 5.0_f64 / 3.0;
        let reciprocal_product = 5.0_f64 * (1.0_f64 / 3.0);
        assert_ne!(direct.to_bits(), reciprocal_product.to_bits());

        // This irreducible 2x2 pattern retains row zero as the preferred first
        // pivot, making L(1,0) exactly the policy-sensitive 5/3 operation.
        let mut factor = KluSolver::new();
        factor
            .analyze(2, &[0, 2, 4], &[0, 1, 0, 1])
            .expect("analyze factor probe");
        factor
            .factor(&[3.0, 5.0, 1.0, 2.0])
            .expect("reciprocal factor");
        assert_eq!(factor.l_vals, [reciprocal_product]);

        factor.set_direct_factorization_division(true);
        assert!(!factor.factored);
        factor.factor(&[3.0, 5.0, 1.0, 2.0]).expect("direct factor");
        assert_eq!(factor.l_vals, [direct]);

        factor
            .refactor(&[3.0, 5.0, 1.0, 3.0])
            .expect("direct refactor");
        assert_eq!(factor.l_vals, [direct]);

        // A scalar diagonal exercises the normal, transpose, and batched
        // triangular kernels without other arithmetic obscuring the division.
        let mut solve = KluSolver::new();
        solve
            .analyze(1, &[0, 1], &[0])
            .expect("analyze solve probe");
        solve.factor(&[3.0]).expect("factor solve probe");

        for direct_division in [false, true] {
            solve.set_direct_diagonal_division(direct_division);
            let expected = if direct_division {
                direct
            } else {
                reciprocal_product
            };
            let mut output = Vec::new();
            solve.solve(&[5.0], &mut output).expect("normal solve");
            assert_eq!(output, [expected]);
            solve
                .solve_transpose(&[5.0], &mut output)
                .expect("transpose solve");
            assert_eq!(output, [expected]);
            solve
                .solve_many(&[5.0, 5.0], 2, &mut output)
                .expect("batched normal solve");
            assert_eq!(output, [expected, expected]);
            solve
                .solve_many_transpose(&[5.0, 5.0], 2, &mut output)
                .expect("batched transpose solve");
            assert_eq!(output, [expected, expected]);
        }
    }

    #[test]
    fn full_factor_reselects_a_pivot_that_refactor_safely_reuses() {
        let mut solver = KluSolver::new();
        solver
            .analyze(2, &[0, 2, 4], &[0, 1, 0, 1])
            .expect("analyze pivot lifecycle probe");

        let first_column = solver.col_perm[0] as usize;
        let preferred_row = solver.matched_row_for_col[first_column] as usize;
        let alternate_row = 1 - preferred_row;
        let other_column = 1 - first_column;
        let offset = |row: usize, column: usize| column * 2 + row;

        // The preferred row is the strongest scaled entry in the first
        // eliminated column, and the second column keeps the matrix
        // nonsingular regardless of the symbolic matching orientation.
        let mut values = vec![0.0; 4];
        values[offset(preferred_row, first_column)] = 1.0;
        values[offset(alternate_row, first_column)] = 1.0;
        values[offset(preferred_row, other_column)] = 1.0;
        values[offset(alternate_row, other_column)] = 2.0;
        solver.factor(&values).expect("initial full factor");
        assert_eq!(solver.row_perm[0] as usize, preferred_row);

        // The stored pivot remains far above the conservative refactor alarm,
        // but falls below the ordinary full-factor threshold. A values-only
        // refactor must retain it; a new numeric factorization must reselect
        // the alternate row.
        values[offset(preferred_row, first_column)] = 1.0e-4;
        solver.refactor(&values).expect("safe values-only refactor");
        assert_eq!(solver.row_perm[0] as usize, preferred_row);

        let checkpoint = solver.capture_numeric_checkpoint().unwrap();
        let mut restored = KluSolver::new();
        restored.analyze(2, &[0, 2, 4], &[0, 1, 0, 1]).unwrap();
        restored.restore_numeric_checkpoint(&checkpoint).unwrap();
        assert_eq!(restored.capture_numeric_checkpoint().unwrap(), checkpoint);
        let mut expected = Vec::new();
        let mut actual = Vec::new();
        for scale in [1.0, 1.1, 0.9] {
            solver.solve(&[1.3, 2.7], &mut expected).unwrap();
            restored.solve(&[1.3, 2.7], &mut actual).unwrap();
            assert_eq!(
                actual.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
            );
            values[offset(preferred_row, other_column)] *= scale;
            solver.refactor(&values).unwrap();
            restored.refactor(&values).unwrap();
        }

        solver.factor(&values).expect("fresh numeric factor");
        assert_eq!(solver.row_perm[0] as usize, alternate_row);
    }

    /// Everything a full factorization leaves for solves and diagnostics,
    /// printed so negative zeros count.
    fn factor_image(solver: &KluSolver) -> String {
        format!(
            "{:?} {:?} {:?} {} {:?} {}",
            solver.capture_numeric_checkpoint(),
            solver.u_diag_recip,
            solver.pivot_slot,
            solver.use_diag_recip,
            solver.lost_digits,
            solver.pivots_reused
        )
    }

    /// A full factorization that selects the pivots the last one selected
    /// confirms them over the stored pattern instead of searching, and
    /// leaves the factors a search from scratch leaves, bit for bit, with
    /// and without row scaling and across an extreme row. One whose pivot
    /// moves, or whose values a search refuses, searches.
    #[test]
    fn a_full_factorization_confirms_unmoved_pivots_bit_for_bit() {
        let mut rng = Rng(0xC1AC_0011);
        for n in [5, 17, 40] {
            let (col_ptr, rows, base, _) = random_system(&mut rng, n);
            for (row_scaling, extreme_row) in [(false, None), (true, None), (true, Some(n / 2))] {
                let mut values = base.clone();
                if let Some(extreme) = extreme_row {
                    for (value, &row) in values.iter_mut().zip(&rows) {
                        if row == extreme {
                            *value *= 1e160;
                        }
                    }
                }
                let fresh = |values: &[Value]| {
                    let mut searched = KluSolver::new();
                    searched.set_row_scaling_enabled(row_scaling);
                    searched.analyze(n, &col_ptr, &rows).unwrap();
                    searched.factor(values).map(|()| searched)
                };
                let mut solver = KluSolver::new();
                solver.set_row_scaling_enabled(row_scaling);
                solver.analyze(n, &col_ptr, &rows).unwrap();
                solver.factor(&values).unwrap();
                for _ in 0..4 {
                    for value in &mut values {
                        *value *= 1.0 + 1e-3 * (rng.unit() - 0.5);
                    }
                    solver.factor(&values).unwrap();
                    assert_eq!(
                        factor_image(&solver),
                        factor_image(&fresh(&values).unwrap())
                    );
                }
                assert_eq!(solver.confirmed_factorization_count, 4, "n={n}");

                let mut refused = values.clone();
                refused[n] = Value::NAN;
                assert_eq!(
                    format!("{:?}", solver.factor(&refused).unwrap_err()),
                    format!("{:?}", fresh(&refused).err().unwrap())
                );
                solver.factor(&values).unwrap();
                assert_eq!(
                    factor_image(&solver),
                    factor_image(&fresh(&values).unwrap())
                );
            }
        }

        // The preferred row falls below the threshold beside its column.
        let mut solver = KluSolver::new();
        solver.analyze(2, &[0, 2, 4], &[0, 1, 0, 1]).unwrap();
        let first_column = solver.col_perm[0] as usize;
        let preferred_row = solver.matched_row_for_col[first_column] as usize;
        let offset = |row: usize, column: usize| column * 2 + row;
        let mut values = vec![1.0, 1.0, 1.0, 1.0];
        values[offset(1 - preferred_row, 1 - first_column)] = 2.0;
        solver.factor(&values).unwrap();
        values[offset(preferred_row, first_column)] = 1.0e-4;
        solver.factor(&values).unwrap();
        assert_eq!(solver.confirmed_factorization_count, 0);
        assert_eq!(solver.row_perm[0] as usize, 1 - preferred_row);
    }

    #[test]
    fn row_scaling_can_match_amesos_scale_method_zero() {
        let mut adaptive = KluSolver::new();
        adaptive
            .analyze(1, &[0, 1], &[0])
            .expect("analyze adaptive scaling probe");
        adaptive
            .factor(&[1.0e200])
            .expect("factor adaptively scaled probe");
        assert_ne!(adaptive.row_scale, [1.0]);

        let mut disabled = KluSolver::new();
        disabled.set_row_scaling_enabled(false);
        disabled.set_growth_retry_enabled(false);
        disabled
            .analyze(1, &[0, 1], &[0])
            .expect("analyze unscaled probe");
        disabled.factor(&[1.0e200]).expect("factor unscaled probe");
        assert_eq!(disabled.row_scale, [1.0]);
        assert!(disabled.growth_retry_disabled);
    }

    #[test]
    fn reused_pivots_report_the_growth_of_the_values_they_now_factor() {
        // Diagonal pivots suit the first matrix. Replayed on the second, whose
        // diagonal is 1.2e-8 of its off-diagonal in either elimination order,
        // they pass the refactor's own pivot alarm yet grow U by 1/1.2e-8.
        let (col_ptr, row_idx) = ([0, 2, 4], [0, 1, 0, 1]);
        let suited = [1.0, 0.5, 0.5, 1.0];
        let tiny = 1.2e-8;
        let grown = [tiny, 1.0, 1.0, tiny];
        let mut solver = KluSolver::new();
        solver
            .analyze(2, &col_ptr, &row_idx)
            .expect("analyze 2x2 probe");
        solver.factor(&suited).expect("factor with diagonal pivots");
        assert!(!solver.reused_pivots_show_damaging_growth(&suited));

        solver
            .refactor(&grown)
            .expect("reused pivots pass the refactor alarm");
        assert!(solver.reused_pivots_show_damaging_growth(&grown));

        solver
            .factor(&grown)
            .expect("fresh pivots for the grown matrix");
        assert!(!solver.reused_pivots_show_damaging_growth(&grown));
    }

    #[test]
    fn subnormal_input_is_safely_equilibrated_before_factorization() {
        let tiny = Value::from_bits(1);
        let mut klu = KluSolver::new();
        klu.analyze(1, &[0, 1], &[0]).expect("analyze");
        klu.factor(&[tiny]).expect("factor");
        assert!(klu.use_diag_recip);
        assert!(klu.row_scale[0].is_finite());

        let mut solution = Vec::new();
        klu.solve(&[tiny], &mut solution).expect("solve");
        assert_eq!(solution, [1.0]);
    }

    /// A solver goes back to where it stood after a factorization that
    /// failed, which leaves no factors to weigh a pivot search against.
    #[test]
    fn repairs_are_restored_after_a_failed_factorization() {
        // A full 2 x 2 matrix, by columns.
        let (col_ptr, rows) = (vec![0, 2, 4], vec![0, 1, 0, 1]);
        let mut solver = KluSolver::new();
        solver.analyze(2, &col_ptr, &rows).expect("analyzed");
        solver.factor(&[2.0, 1.0, 1.0, 3.0]).expect("regular");
        solver.factor(&[1.0, 1.0, 1.0, 1.0]).expect_err("singular");
        solver.set_repairs(PivotRepairs {
            steps: FEWEST_REPAIRS,
            ..solver.repairs()
        });
        assert!(!solver.search_is_due());
        solver.factor(&[2.0, 1.0, 1.0, 3.0]).expect("regular again");
    }

    /// Factors that follow their last pivots read the last pattern back where
    /// no pivot moved and search the rest again; either way they are factors
    /// of the new values.
    #[test]
    fn factors_that_follow_their_last_pivots_solve_every_new_matrix() {
        let mut rng = Rng(0x5eed_0f1e_a57f_00d5);
        let (mut kept, mut moved) = (0, 0);
        for n in [5, 17, 60, 140] {
            let (col_ptr, rows, mut vals, _) = random_system(&mut rng, n);
            let b: Vec<Value> = (0..n).map(|_| rng.unit() - 0.5).collect();
            let mut solver = KluSolver::new();
            solver.analyze_for_any_pivots(n, &col_ptr, &rows).unwrap();
            let mut x = Vec::new();
            for round in 0..40 {
                // Every third matrix only drifts; the others also shrink or
                // enlarge a few entries enough to move their columns' pivots.
                for value in vals.iter_mut() {
                    *value *= 1.0 + 1e-3 * (rng.unit() - 0.5);
                }
                if round % 3 != 0 {
                    for _ in 0..1 + n / 20 {
                        let entry = rng.next() as usize % vals.len();
                        vals[entry] *= [0.02, 50.0][rng.next() as usize % 2];
                    }
                }
                solver.factor(&vals).unwrap();
                if round > 0 {
                    *(if solver.pivots_confirmed() {
                        &mut kept
                    } else {
                        &mut moved
                    }) += 1;
                }
                solver.solve(&b, &mut x).unwrap();
                let mut residual = b.clone();
                let mut magnitude: Vec<Value> = b.iter().map(|value| value.abs()).collect();
                for col in 0..n {
                    for entry in col_ptr[col]..col_ptr[col + 1] {
                        residual[rows[entry]] -= vals[entry] * x[col];
                        magnitude[rows[entry]] += (vals[entry] * x[col]).abs();
                    }
                }
                for (row, (residual, magnitude)) in residual.iter().zip(&magnitude).enumerate() {
                    assert!(
                        residual.abs() <= 1e-9 * magnitude,
                        "n {n} round {round} row {row}: {residual:e} of {magnitude:e}"
                    );
                }
            }
        }
        assert!(kept > 0 && moved > 0, "{kept} kept, {moved} moved");
    }

    #[test]
    fn amd_ordering_keeps_banded_fill_near_minimal() {
        // Tridiagonal pattern: a good ordering factors with (near) zero
        // fill — L+U nonzeros stay close to the matrix's own count.
        let n: usize = 64;
        let mut col_ptr = vec![0usize];
        let mut rows = Vec::new();
        let mut vals = Vec::new();
        for j in 0..n {
            for i in j.saturating_sub(1)..=(j + 1).min(n - 1) {
                rows.push(i);
                vals.push(if i == j { 3.0 } else { -1.0 });
            }
            col_ptr.push(rows.len());
        }
        let a_nnz = vals.len();

        let mut klu = KluSolver::new();
        klu.analyze(n, &col_ptr, &rows).expect("analyze");
        klu.factor(&vals).expect("factor");
        let (l_nnz, u_nnz) = klu.factor_nnz();
        assert!(
            l_nnz + u_nnz <= a_nnz + n / 4,
            "banded fill blew up: {} from {}",
            l_nnz + u_nnz,
            a_nnz
        );
    }

    #[test]
    fn btf_separates_reducible_blocks_and_preserves_the_solution() {
        // Two irreducible 2x2 blocks with one-way coupling from the first
        // block into the second. A global ordering is unnecessary and can
        // introduce fill across the boundary; BTF must retain two blocks.
        let n = 4;
        let col_ptr = [0, 3, 6, 8, 10];
        let rows = [0, 1, 2, 0, 1, 3, 2, 3, 2, 3];
        let values = [4.0, -1.0, 0.5, -1.0, 4.0, 0.25, 3.0, -1.0, -1.0, 3.0];
        let dense = vec![
            vec![4.0, -1.0, 0.0, 0.0],
            vec![-1.0, 4.0, 0.0, 0.0],
            vec![0.5, 0.0, 3.0, -1.0],
            vec![0.0, 0.25, -1.0, 3.0],
        ];
        let rhs = [1.0, 2.0, 3.0, 4.0];
        let expected = dense_solve(n, &dense, &rhs).unwrap();

        let mut klu = KluSolver::new();
        klu.analyze(n, &col_ptr, &rows).unwrap();
        assert_eq!(klu.block_count(), 2);
        klu.factor(&values).unwrap();
        assert!(
            klu.factor_nnz().0 + klu.factor_nnz().1 <= values.len() + 1,
            "unexpected fill: {:?}",
            klu.factor_nnz()
        );
        let mut solution = Vec::new();
        klu.solve(&rhs, &mut solution).unwrap();
        assert_close(&solution, &expected);
    }

    #[test]
    fn structural_matching_handles_a_missing_original_diagonal() {
        let mut klu = KluSolver::new();
        klu.analyze(2, &[0, 1, 2], &[1, 0]).unwrap();
        assert_eq!(klu.block_count(), 2);
        klu.factor(&[3.0, 2.0]).unwrap();

        let mut solution = Vec::new();
        klu.solve(&[4.0, 9.0], &mut solution).unwrap();
        assert_close(&solution, &[3.0, 2.0]);
    }

    #[test]
    fn a_node_an_ideal_source_pins_pivots_on_the_sources_unit_entry() {
        // V1 out 0 1 beside R1 out 0 R: the stored branch diagonal is zero.
        // The node's own conductance is within the pivot tolerance of the
        // column maximum, and as the node's pivot it rounded V(out) one bit
        // short of the source's value at each of these R. ngspice's preorder
        // pivots the node on the source's unit entry instead, and ngspice-46
        // prints v(out) = 1 exactly.
        for resistance in [
            990.740_832_502_120_4,
            622.655_891_499_922_5,
            794.603_178_434_565_3,
            739.418_777_590_450_9,
            2.771_312_478_129_574_6,
        ] {
            let conductance = 1.0 / resistance;
            let mut klu = KluSolver::new();
            klu.analyze(2, &[0, 2, 4], &[0, 1, 0, 1]).unwrap();
            klu.factor(&[conductance, 1.0, 1.0, 0.0]).unwrap();
            let mut solution = Vec::new();
            klu.solve(&[0.0, 1.0], &mut solution).unwrap();
            assert_eq!(
                solution[0], 1.0,
                "R = {resistance}: V(out) = {:e}",
                solution[0]
            );
            assert_eq!(solution[1], -conductance, "R = {resistance}");
        }
    }
}
