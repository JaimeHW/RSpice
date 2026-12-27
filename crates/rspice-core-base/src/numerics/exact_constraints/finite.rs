//! Finite dynamics of a homogeneous constant descriptor, with exact rank.
//!
//! Algebraic closure removes infinite chains before any floating-point
//! eigensolve. The surviving coordinates obey x' = A*x. No small-pivot or
//! frequency threshold decides which coordinates survive.
use super::*;
use crate::resource::ResourceLimits;

#[derive(Debug, thiserror::Error)]
#[doc(hidden)]
pub enum FiniteDescriptorError {
    #[error(transparent)]
    Constraint(#[from] ConstraintError),
    #[error("the descriptor pencil is irregular")]
    Irregular,
}

/// Multiplicity and exact coefficients of a square-free factor, in descending degree.
#[doc(hidden)]
pub type Factors = Vec<(usize, Vec<BigInt>)>;

#[derive(Default)]
pub(super) struct FactoredBlocks {
    pub(super) removed: Vec<bool>,
    pub(super) factors: Factors,
}

/// The finite dynamics of a descriptor pencil and the evidence that qualifies
/// them. The fields stay private so only the descriptor
/// projection can construct a result.
#[doc(hidden)]
pub struct FiniteDynamics {
    origin: usize,
    blocks: FactoredBlocks,
    pub(crate) matrix: Vec<Vec<Value>>,
    /// Residual of G*T + C*T*A, where x=T*q spans the finite subspace.
    pub(crate) projection_error: Value,
    /// Strict Hurwitz classification before the exact finite equations round.
    pub(crate) asymptotically_stable: Option<bool>,
}

impl FiniteDynamics {
    /// Number of states, including blocks represented by exact factors.
    #[doc(hidden)]
    pub fn order(&self) -> usize {
        self.matrix.len().max(self.blocks.removed.len())
    }

    #[doc(hidden)]
    pub fn projection_error(&self) -> Value {
        self.projection_error
    }

    #[doc(hidden)]
    pub fn asymptotically_stable(&self) -> Option<bool> {
        self.asymptotically_stable
    }

    /// Algebraic multiplicity of the exact origin deflated by reversal.
    #[doc(hidden)]
    pub fn deflated_origin(&self) -> usize {
        self.origin
    }

    /// Remove whole diagonal blocks whose roots will be extracted from
    /// exact factors instead. No off-block coupling affects their spectrum.
    #[doc(hidden)]
    pub fn into_spectrum(mut self) -> (Vec<Vec<Value>>, Factors) {
        let FactoredBlocks { removed, factors } = self.blocks;
        if !removed.is_empty() {
            let mut keep = removed.iter();
            self.matrix.retain(|_| !*keep.next().unwrap());
            for row in &mut self.matrix {
                let mut keep = removed.iter();
                row.retain(|_| !*keep.next().unwrap());
            }
        }
        (self.matrix, factors)
    }

    #[doc(hidden)]
    pub fn into_matrix(self) -> Vec<Vec<Value>> {
        self.matrix
    }
}

type Reducer = ExactElimination<usize>;
type Row = ExactRow<usize>;

fn invalid(message: &str) -> FiniteDescriptorError {
    ConstraintError::Invalid(message.to_owned()).into()
}

fn check_abort(abort: &dyn AbortSignal) -> Result<(), ConstraintError> {
    if abort.is_aborted() {
        Err(ConstraintError::Aborted)
    } else {
        Ok(())
    }
}

fn project_equation(
    mut row: Row,
    reducer: &Reducer,
    abort: &dyn AbortSignal,
) -> Result<Row, FiniteDescriptorError> {
    reducer.reduce(&mut row, abort)?;
    if !row.nodes.is_empty() {
        return Err(FiniteDescriptorError::Irregular);
    }
    Ok(row)
}

fn rounded_projection(row: &Row, count: usize) -> Option<Vec<Value>> {
    let mut values = vec![0.0; count];
    for (&index, value) in &row.values {
        values[index] = -coefficient_ratio(value, &row.query)?;
    }
    Some(values)
}

/// Input matrices and all exact/floating workspace share the owner's limit.
#[doc(hidden)]
pub fn finite_dynamics(
    g: &[Vec<Value>],
    c: &[Vec<Value>],
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
    certify_stability: bool,
) -> Result<FiniteDynamics, FiniteDescriptorError> {
    project(g, c, limits, abort, Pencil::Natural { certify_stability })
}

/// Use the differentiated coordinates of the original descriptor when
/// independent. For a zero-output constraint, solving for the added
/// input via a tiny feedthrough can be ill-conditioned. Let pivoting
/// retain the input among the free coordinates in that case.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum Pencil {
    Natural {
        certify_stability: bool,
    },
    /// Keep repeated factors in the original dynamical coordinates.
    /// Stability certification is optional for numerator pencils.
    Poles {
        certify_stability: bool,
    },
    /// Deflate the origin and choose coordinates by pivot magnitude.
    TransmissionZeros,
}

#[doc(hidden)]
pub fn project(
    g: &[Vec<Value>],
    c: &[Vec<Value>],
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
    pencil: Pencil,
) -> Result<FiniteDynamics, FiniteDescriptorError> {
    extract_finite_dynamics(g, c, limits, abort, pencil).map_err(|mut error| {
        // Reducers reserve the other live matrices and integer coefficients
        // by shrinking their local budgets. Report the same excess against
        // the owner's total, including those reservations, at this boundary.
        if let FiniteDescriptorError::Constraint(ConstraintError::ResourceLimit(resource)) =
            &mut error
            && resource.resource == crate::resource::ResourceKind::ResultValues
        {
            resource.requested = resource
                .requested
                .saturating_add(limits.max_result_values.saturating_sub(resource.limit));
            resource.limit = limits.max_result_values;
        }
        error
    })
}

fn extract_finite_dynamics(
    g: &[Vec<Value>],
    c: &[Vec<Value>],
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
    pencil: Pencil,
) -> Result<FiniteDynamics, FiniteDescriptorError> {
    check_abort(abort)?;
    let certify_stability = matches!(
        pencil,
        Pencil::Natural {
            certify_stability: true
        } | Pencil::Poles {
            certify_stability: true
        }
    );
    let n = g.len();
    if n == 0 || c.len() != n || g.iter().chain(c).any(|row| row.len() != n) {
        return Err(invalid("invalid finite descriptor dimensions"));
    }
    // Matrices, row/vector headers, pivot maps, projections and their working
    // copies. Integer coefficients and multiplication temporaries are charged
    // separately by the shared elimination kernel.
    let overhead = n
        .saturating_mul(n)
        .saturating_mul(8)
        .saturating_add(n.saturating_mul(64))
        .saturating_add(16);
    Reducer::ensure_words(overhead, limits.max_result_values)?;
    let mut proof_limits = limits;
    proof_limits.max_result_values = limits.max_result_values.saturating_sub(overhead);
    let want_factors = matches!(pencil, Pencil::Poles { .. } | Pencil::TransmissionZeros);
    let certify = |matrix: Vec<Vec<Value>>, origin, projection_error, rows: Vec<Row>| {
        let asymptotically_stable = if certify_stability {
            Some(super::hurwitz::rational_rows_are_hurwitz(
                &rows,
                proof_limits,
                abort,
            )?)
        } else {
            None
        };
        // A subnormal feedthrough can require an entry of magnitude
        // 1/d when the individual roots grow only as (1/d)^(1/n).
        // In that case bypass the floating projection entirely and solve
        // each exact characteristic factor in its own coordinates.
        let exact_only = matrix.is_empty() && !rows.is_empty();
        let blocks = if want_factors && (exact_only || rows.len() >= 2) {
            super::hurwitz::spectral_factors(&rows, proof_limits, abort, exact_only)?
        } else {
            FactoredBlocks::default()
        };
        Ok::<_, FiniteDescriptorError>(FiniteDynamics {
            origin,
            blocks,
            matrix,
            projection_error,
            asymptotically_stable,
        })
    };
    if matches!(pencil, Pencil::Poles { .. })
        && c.iter().enumerate().all(|(i, row)| {
            row.iter()
                .enumerate()
                .all(|(j, &v)| v == if i == j { 1. } else { 0. })
        })
    {
        // A state-space model is already in these coordinates. Preserve
        // its exact binary entries without reducing two identity systems.
        let matrix: Vec<Vec<Value>> = g
            .iter()
            .map(|row| row.iter().map(|x| -x).collect())
            .collect();
        let rows = super::hurwitz::matrix_rows(&matrix, proof_limits, abort)?;
        return certify(matrix, 0, 0., rows);
    }
    let (mut algebraic, dynamic) = constraints(g, c, limits, overhead, abort)?;
    let mut origin = 0;
    if matches!(pencil, Pencil::TransmissionZeros) {
        // Reversing G+sC exchanges zero and infinity including *all*
        // generalized vectors of a multiple zero. The two sets of
        // constraints are independent for a regular pencil. Restricting
        // to both leaves exactly the finite nonzero modes.
        let reserved = overhead.saturating_add(algebraic.retained_words);
        let (reversed, _) = constraints(c, g, limits, reserved, abort)?;
        origin = reversed.rows.len();
        algebraic.limits.max_result_values = limits
            .max_result_values
            .saturating_sub(overhead.saturating_add(reversed.retained_words));
        for (_, row) in reversed.rows {
            if algebraic.admit(row, 1, abort)?.is_some() {
                return Err(FiniteDescriptorError::Irregular);
            }
        }
    }
    let mut free: Vec<_> = (1..=n)
        .filter(|&node| algebraic.pivots[node].is_none())
        .collect();
    if free.is_empty() {
        // Full-rank homogeneous algebraic closure proves a regular pencil
        // with no finite coordinates, including higher-index infinite chains.
        return Ok(FiniteDynamics {
            origin,
            blocks: FactoredBlocks::default(),
            matrix: Vec::new(),
            projection_error: 0.0,
            asymptotically_stable: certify_stability.then_some(true),
        });
    }
    let mut rate_limits = limits;
    rate_limits.max_result_values = limits
        .max_result_values
        .saturating_sub(overhead.saturating_add(algebraic.retained_words));
    let mut rates = Reducer::new(n + 1, rate_limits)?;
    // Derivatives obey every homogeneous algebraic constraint, including the
    // hidden constraints exposed by differentiated descriptor closure.
    for (_, row) in &algebraic.rows {
        rates.check_cost(row.words().saturating_mul(3))?;
        rates.admit(row.clone(), 1, abort)?;
    }
    for (g_row, c_row) in g.iter().zip(c) {
        let mut row = Row::default();
        for (column, (&static_value, &dynamic_value)) in g_row.iter().zip(c_row).enumerate() {
            check_abort(abort)?;
            rates.check_cost(row.words().saturating_add(320))?;
            if dynamic_value != 0.0 {
                row.nodes
                    .insert(column + 1, integer_coefficient(dynamic_value).unwrap());
            }
            if static_value != 0.0 {
                row.values
                    .insert(column + 1, integer_coefficient(static_value).unwrap());
            }
        }
        if let Some(remainder) = rates.admit(row, 1, abort)? {
            let mut equation = Row {
                nodes: remainder.values,
                ..Row::default()
            };
            algebraic.limits.max_result_values = limits
                .max_result_values
                .saturating_sub(overhead.saturating_add(rates.retained_words));
            algebraic.reduce(&mut equation, abort)?;
            if !equation.nodes.is_empty() {
                return Err(FiniteDescriptorError::Irregular);
            }
        }
    }
    if rates.rows.len() != n {
        return Err(FiniteDescriptorError::Irregular);
    }
    // If every differentiated coordinate is independent, use those
    // coordinates themselves. An algebraic pivot chosen by magnitude can
    // leave the voltage at a series resistor in place of the inductor
    // current. Subtracting the two nearly equal voltages to recover that
    // current then loses the damping in the rounded state matrix.
    if !matches!(pencil, Pencil::TransmissionZeros)
        && dynamic.iter().filter(|&&active| active).count() == free.len()
    {
        free.clear();
        free.extend((1..=n).filter(|&node| dynamic[node - 1]));
    }
    algebraic.limits.max_result_values = limits
        .max_result_values
        .saturating_sub(overhead.saturating_add(rates.retained_words));
    for (state, &node) in free.iter().enumerate() {
        let row = Row {
            nodes: BTreeMap::from([(node, BigInt::from(1))]),
            values: BTreeMap::from([(state, BigInt::from(-1))]),
            query: BigInt::default(),
        };
        if algebraic.admit(row, 1, abort)?.is_some() {
            return Err(FiniteDescriptorError::Irregular);
        }
    }
    let mut matrix = Vec::with_capacity(free.len());
    let mut representable = true;
    let range_error = || invalid("finite descriptor coefficient is not representable");
    let mut certificate_rows = Vec::new();
    let mut certificate_words = 0usize;
    for &node in &free {
        rates.limits.max_result_values = limits.max_result_values.saturating_sub(
            overhead
                .saturating_add(algebraic.retained_words)
                .saturating_add(certificate_words),
        );
        algebraic.limits.max_result_values = limits.max_result_values.saturating_sub(
            overhead
                .saturating_add(rates.retained_words)
                .saturating_add(certificate_words),
        );
        let mut query = Row {
            nodes: BTreeMap::from([(node, BigInt::from(-1))]),
            query: BigInt::from(1),
            ..Row::default()
        };
        rates.reduce(&mut query, abort)?;
        if !query.nodes.is_empty() {
            return Err(FiniteDescriptorError::Irregular);
        }
        // The rate equation's symbolic forcing is the original x vector.
        // Substitute its exact finite-state expansion before rounding once.
        query.nodes = std::mem::take(&mut query.values);
        let projected = project_equation(query, &algebraic, abort)?;
        if representable {
            match rounded_projection(&projected, free.len()) {
                Some(row) => matrix.push(row),
                None if want_factors => representable = false,
                None => return Err(range_error()),
            }
        }
        if certify_stability || want_factors {
            certificate_words = certificate_words.saturating_add(projected.words());
            Reducer::ensure_words(
                overhead
                    .saturating_add(algebraic.retained_words)
                    .saturating_add(rates.retained_words)
                    .saturating_add(certificate_words),
                limits.max_result_values,
            )?;
            certificate_rows.push(projected);
        }
    }
    // The rate reducer is no longer needed. Reserve the retained
    // rational rows while materializing the projection basis.
    drop(rates);
    algebraic.limits.max_result_values = limits
        .max_result_values
        .saturating_sub(overhead.saturating_add(certificate_words));
    if !representable {
        drop(algebraic);
        return certify(Vec::new(), origin, 0., certificate_rows);
    }
    let mut basis = Vec::with_capacity(n);
    for node in 1..=n {
        let query = Row {
            nodes: BTreeMap::from([(node, BigInt::from(-1))]),
            query: BigInt::from(1),
            ..Row::default()
        };
        let row = project_equation(query, &algebraic, abort)?;
        match rounded_projection(&row, free.len()) {
            Some(values) => basis.push(values),
            None if want_factors => {
                drop(algebraic);
                return certify(Vec::new(), origin, 0., certificate_rows);
            }
            None => return Err(range_error()),
        }
    }
    drop(algebraic);
    // Verify the projected finite invariant subspace against the original
    // binary64 pencil. Scale before products to avoid gratuitous overflow.
    let pencil_scale = g
        .iter()
        .chain(c)
        .flatten()
        .map(|v| v.abs())
        .fold(0.0_f64, Value::max);
    let basis_scale = basis
        .iter()
        .flatten()
        .map(|v| v.abs())
        .fold(1.0_f64, Value::max);
    let a_scale = matrix
        .iter()
        .flatten()
        .map(|v| v.abs())
        .fold(1.0_f64, Value::max);
    let norm = |rows: &[Vec<Value>], scale: Value| {
        rows.iter()
            .flatten()
            .fold(0.0_f64, |norm, value| norm.hypot(value / scale))
    };
    let denominator = (norm(g, pencil_scale) / a_scale
        + norm(c, pencil_scale) * norm(&matrix, a_scale))
        * norm(&basis, basis_scale);
    let mut residual_norm = 0.0_f64;
    let mut ct = vec![0.0; free.len()];
    for row in 0..n {
        check_abort(abort)?;
        for (state, value) in ct.iter_mut().enumerate() {
            *value = (0..n)
                .map(|column| {
                    (c[row][column] / pencil_scale) * (basis[column][state] / basis_scale)
                })
                .sum();
        }
        for state in 0..free.len() {
            check_abort(abort)?;
            let gt: Value = (0..n)
                .map(|column| {
                    (g[row][column] / pencil_scale) * (basis[column][state] / basis_scale) / a_scale
                })
                .sum();
            let cta: Value = ct
                .iter()
                .enumerate()
                .map(|(inner, value)| value * (matrix[inner][state] / a_scale))
                .sum();
            residual_norm = residual_norm.hypot(gt + cta);
        }
    }
    let projection_error = if denominator == 0.0 && residual_norm == 0.0 {
        0.0
    } else {
        residual_norm / denominator
    };
    check_abort(abort)?;
    drop(basis);
    certify(matrix, origin, projection_error, certificate_rows)
}

/// Close all algebraic constraints of the homogeneous pencil. Mark the
/// differentiated coordinates on the same scan as exact conversion.
fn constraints(
    g: &[Vec<Value>],
    c: &[Vec<Value>],
    limits: ResourceLimits,
    overhead: usize,
    abort: &dyn AbortSignal,
) -> Result<(Reducer, Vec<bool>), FiniteDescriptorError> {
    let n = g.len();
    let mut rows = Vec::with_capacity(n);
    let mut dynamic = vec![false; n];
    let mut words = overhead;
    for (g_row, c_row) in g.iter().zip(c) {
        let mut row = Row::default();
        for (column, &value) in g_row.iter().chain(c_row).enumerate() {
            check_abort(abort)?;
            if value == 0.0 {
                continue;
            }
            if column >= n {
                dynamic[column - n] = true;
            }
            Reducer::ensure_words(words.saturating_add(160), limits.max_result_values)?;
            let value = integer_coefficient(value)
                .ok_or_else(|| invalid("nonfinite descriptor coefficient"))?;
            words = words.saturating_add(16 + value.bits().div_ceil(64) as usize);
            row.nodes.insert(column + 1, value);
        }
        words = words.saturating_add(16); // zero query coordinate
        rows.push(row);
    }
    let algebraic =
        close_descriptor::<_, ConstraintError>(n, rows, limits, overhead, abort, Ok, |_| {
            Ok(ConstraintDisposition::RetainAtOwner)
        })?
        .expect("homogeneous closure never defers");
    Ok((algebraic, dynamic))
}
