//! Numerical fingerprints for the generated Verilog-A built-ins.
//!
//! The backend that produced a Jacobian is the worst possible judge of whether
//! that Jacobian is right. This module supplies the two things a compact-model
//! backend rewrite needs and that no unit test in the crate currently provides:
//! a reproducible per-model record of what the devices actually compute, and an
//! oracle for the derivative half of it that does not share a line of code with
//! the chain rule under test.
//!
//! ## What a record contains
//!
//! [`GoldenRecord`] is the complete observable result of one device evaluation
//! at one bias: the conductance stamps, the right-hand side, the reactive
//! (charge) stamps, and the noise power spectral densities. Nothing is rounded,
//! summarized, or hashed — a rewrite has to be diffable against this, and a
//! digest only tells you that something moved.
//!
//! ## The derivative oracle
//!
//! [`GoldenHarness::jacobian_audit`] compares the stamped `J` against a
//! fourth-order central difference of the model's physical residual. A
//! quantization-limited plateau gets a wider sixth-order cross-check. The
//! probe accumulates the primal contributions directly. Reconstructing them
//! as `J*V - rhs` would let rounding in a large series conductance obscure a
//! small channel current before the difference even divides by the step.
//!
//! Finite differences on a compact model are not automatically trustworthy —
//! junction exponentials have derivatives large enough that no step size is
//! simultaneously free of truncation and round-off error. Rather than assert a
//! tolerance and hope, the audit evaluates each entry at several step sizes
//! and reports it as checked only where two adjacent estimates agree
//! ([`StampAuditEntry::converged`]). Entries where the difference itself has
//! not converged are reported as unchecked rather than silently passed, and the
//! checked fraction is part of the audit result — a model whose Jacobian cannot
//! be verified is a finding, not a blank.
//!
//! ## Determinism
//!
//! Bias points come from a counter-based generator seeded by the model name, so
//! the same model draws the same points on every machine and every run, and
//! adding a model never perturbs another model's points.

use rspice_core::Value;
use rspice_core::device::veriloga_builtins::{
    BuiltinVerilogAInstance, GeneratedAnalysisKind, GeneratedDdtCoefficients,
    GeneratedEvaluationError, GeneratedSimulationParameters, builtins,
};
use rspice_core::solver::{ComplexMatrix, StaticMatrix};
use serde::Serialize;

/// Format version of a captured record set.
///
/// Bumped when the shape of what is captured changes, so a stale fixture fails
/// loudly instead of comparing two different things.
pub const GOLDEN_FORMAT_VERSION: u32 = 1;

/// Node bias range for generated probe points, in volts.
///
/// Wide enough to move every model off its exact-zero fast paths and to put
/// junctions on both sides of turn-on, narrow enough that no shipped model
/// overflows its exponentials at the default card.
const PROBE_NODE_MIN: Value = -0.55;
const PROBE_NODE_MAX: Value = 0.85;

/// Branch-unknown seed magnitude, in amperes.
const PROBE_BRANCH_CURRENT: Value = 1.0e-6;

/// Operand scale used to choose a branch-current perturbation, in amperes.
///
/// Not the seed magnitude. A branch unknown enters a node's current equation
/// with a coefficient near one, so differencing it against a seed of 1e-6 A
/// perturbs a node current by ~1e-9 A — often twelve orders below the current
/// already flowing there, which is pure cancellation and reports as a wildly
/// wrong derivative rather than as a small one. Perturbing on a milliamp scale
/// resolves against the rest of the row.
/// The coarsest relative step is 1e-3, so one ampere here produces the
/// intended one-milliamp perturbation.
const PROBE_BRANCH_SCALE: Value = 1.0;

/// Relative steps tried, coarsest first.
///
/// A fourth-order central rule has truncation error `O(h^4)` and round-off
/// `O(eps/h)`; the two cross near `eps^(1/5)` ~ 7e-4 for well-scaled operands.
/// No single step suits a whole compact model, though — a linear branch wants
/// the largest step that avoids round-off while a junction near turn-on wants
/// the smallest step that avoids truncation, and both appear in the same
/// matrix. Each entry is therefore judged on whichever adjacent pair of these
/// agrees best, which is a cheap stand-in for Ridders' method and costs one
/// extra sweep. Include the outer point at 2h first. Adjacent rungs
/// share both of their inner samples with the next outer pair.
const AUDIT_OFFSETS: [Value; 4] = [2.0e-3, 1.0e-3, 5.0e-4, 2.5e-4];

/// Agreement between adjacent steps, relative to the entry scale, below which
/// the difference is treated as converged and the stamp is judged tightly.
const AUDIT_CONVERGENCE_TOLERANCE: Value = 1.0e-6;

/// Above this spread the difference carries no usable information and the entry
/// is reported as a coverage gap rather than compared.
const AUDIT_MAX_USABLE_UNCERTAINTY: Value = 1.0e-2;

/// How far the one-sided slopes on either side of the probe point may disagree,
/// relative to the entry, before the point is suspected of being a kink.
///
/// Compact models are full of guards that swap an exact expression for its
/// numerically stable limit form — Mextram's epilayer picks
/// `xi_w = pav / (pav + 1)` over `Ec / (Ec + Vc1c2)` inside
/// `abs(Vc1c2) < 1e-5 * Vt`. The two agree in *value* at the boundary and
/// generally not in *slope*, so the function is continuous but not
/// differentiable there. A device is right to stamp the derivative of the branch
/// it is actually in; a central difference straddling the boundary is measuring
/// something else entirely.
const AUDIT_DISCONTINUITY_JUMP: Value = 1.0e-1;

/// How much of the one-sided disagreement must survive a fourfold reduction in
/// step before it is read as a kink rather than as curvature.
///
/// This is what makes the test discriminating rather than a blanket excuse. For
/// a differentiable function the gap between the slopes measured on either side
/// is `O(h * f'')` and shrinks with the step — across the ladder's 4:1 span it
/// should fall to about a quarter. Across a kink it is the jump in slope itself,
/// which does not shrink at all. Requiring the disagreement to *persist* means a
/// merely stiff entry cannot excuse itself, and a real dropped term — which is a
/// smooth error — can never be mistaken for one.
const AUDIT_DISCONTINUITY_PERSISTENCE: Value = 6.0e-1;

/// How far outside its own error bar a difference may sit before disagreement
/// counts as real rather than as noise in the measurement.
const AUDIT_UNCERTAINTY_SLACK: Value = 10.0;

/// An entry is judged against the larger of its own magnitude and this fraction
/// of the largest entry in the same block.
///
/// Judging every entry against itself alone is the obvious approach and it is
/// wrong: a conductance of 1e-18 sitting in a matrix whose largest entry is
/// 1e-3 contributes nothing a solver can observe, but a per-entry relative test
/// demands the difference resolve it to six figures, which no finite difference
/// on a stiff junction can do. Such entries then report as unverifiable and
/// drag the checked fraction down for no reason. Scaling the floor to the block
/// makes the criterion mean "verified to a precision the solver would notice".
const AUDIT_BLOCK_RELATIVE_FLOOR: Value = 1.0e-9;

/// Absolute floor, for the case where the entire block is zero.
const AUDIT_ABSOLUTE_FLOOR: Value = 1.0e-30;

/// Minimum companion scales the charge oracle drives `ddt` with, in inverse seconds.
///
/// A charge has to be recovered by subtracting two current vectors, and the
/// charge term is `scale * q` while the conduction term is whatever the device
/// conducts, so the recovered charge carries a rounding error of about
/// `EPSILON * |I| / scale`. The scale has to dwarf the conduction current at
/// the probe points, not at an operating point: a drawn point puts each
/// internal node of a series resistance at its own voltage, and the current
/// through it is then hundreds of amperes to megaamperes against femtocoulombs
/// of charge. Mextram 504 drives 7.4e6 A through `c1` against 3.0e-14 C;
/// BSIM-CMG 107 drives 8.1e2 A through `si` against 9.8e-18 C; PSP 102's
/// correlated-noise node, at a drawn voltage across its `1 / mig`, conducts
/// 4.2e11 A against 2.4e-15 C, a ratio of 1.7e26. At 1e10 and 1e12 those rows
/// agreed only to 1e-6 and their reactive rows went unverified. At 1e24 the
/// worst of them is recovered to 4e-14, and nothing is lost where the current
/// is ordinary: the larger the scale, the closer the recovery comes to
/// `EPSILON`, until `scale * q` itself would overflow, which a microcoulomb
/// at 1e26 is nowhere near.
///
/// Two of them, two orders apart, because agreement between them is the test
/// that `ddt` enters the residual linearly — see [`GoldenHarness::charge_audit`].
const CHARGE_RECOVERY_SCALES: [Value; 2] = [1.0e24, 1.0e26];

/// Disagreement between the two recovery scales, relative to the recovered
/// charge, above which that row's charge is treated as unrecoverable.
const CHARGE_LINEARITY_TOLERANCE: Value = 1.0e-7;

/// Newton iterations allowed for a probe point's private states.
const SETTLE_MAX_ITERATIONS: usize = 50;

/// A Newton step on the private states, relative to the state it moves, below
/// which they count as solved; the absolute term covers a state that is zero.
const SETTLE_RELATIVE_STEP: Value = 1.0e-12;
const SETTLE_ABSOLUTE_STEP: Value = 1.0e-24;

#[derive(Debug, Clone, PartialEq)]
pub enum GoldenError {
    UnknownModel(String),
    Setup { model_name: String, detail: String },
    Evaluation { model_name: String, detail: String },
    NonFinite { model_name: String, detail: String },
    NoUnknowns { model_name: String },
}

impl std::fmt::Display for GoldenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownModel(name) => {
                write!(f, "'{name}' is not a compiled-in generated built-in")
            }
            Self::Setup { model_name, detail } => {
                write!(f, "{model_name}: golden harness setup failed: {detail}")
            }
            Self::Evaluation { model_name, detail } | Self::NonFinite { model_name, detail } => {
                write!(f, "{model_name}: evaluation failed: {detail}")
            }
            Self::NoUnknowns { model_name } => {
                write!(f, "{model_name}: model exposes no unknowns to probe")
            }
        }
    }
}

impl std::error::Error for GoldenError {}

/// One captured device evaluation.
///
/// Matrix blocks are dense row-major over `size * size` because the whole point
/// is to notice an entry that used to be structurally absent and now is not,
/// which a sparse triplet list would hide.
///
/// `capacitance` is the reactive stamp taken at `omega = 1`, so the recorded
/// numbers are the charge derivatives themselves rather than a frequency
/// scaling of them.
#[derive(Debug, Clone, PartialEq)]
pub struct GoldenRecord {
    pub jacobian: Vec<Value>,
    pub rhs: Vec<Value>,
    pub capacitance: Vec<Value>,
    pub noise: Vec<GoldenNoiseSample>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GoldenNoiseSample {
    pub mechanism: &'static str,
    pub active: bool,
    pub psd: Value,
    pub exponent: Option<Value>,
}

/// A stamped block that is singular by inspection, before any solver sees it.
///
/// Neither shape below depends on the bias point, the circuit around the
/// device, or the gmin the solver adds: each says the device's own contribution
/// is rank-deficient as written. That is worth a separate check because it is
/// precisely what a replay cannot notice. A fixture records what the backend
/// produced, not what it should have produced, so a backend that stamps a
/// singular block and a fixture captured from it agree with each other
/// perfectly — which is how the 2026-08-09 capture froze a codegen defect that
/// emitted every `V(br) <+ ...` unconditionally, ignoring the `if` guarding it,
/// and pinned one branch equation into several rows at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuralDefect {
    /// Distinct unknowns whose Jacobian rows are the same equation.
    ///
    /// Always a defect in a device block. Two rows of one device's stamp
    /// coincide only if the device asserted the same equation twice: even a
    /// symmetric internal conductance writes `+g, -g` and `-g, +g` into
    /// different columns, so its two rows differ.
    ///
    /// Rows the device left entirely empty are excluded and reported by
    /// [`StructuralDefect::UnwrittenBranchEquation`] and
    /// [`StructuralDefect::UnwrittenInternalNode`] instead, on the terms given
    /// there.
    DuplicatedEquation { rows: Vec<usize> },
    /// A branch unknown the device wrote nothing for, in any block.
    ///
    /// An empty *terminal* row is
    /// ordinary in a single device's block and several shipped models have one:
    /// a MOSFET gate conducts nothing at DC, and the netlist attached to that
    /// terminal supplies the rest of the node's equation. A branch unknown has
    /// no such rescue. It exists only because this device introduced it, no
    /// other device can write to its row, and a row left empty is an unknown
    /// with no equation anywhere in the assembled matrix.
    UnwrittenBranchEquation { unknown: usize },
    /// An internal node the device wrote nothing for, in any block.
    ///
    /// The terminal rows a gate leaves empty are completed by the netlist, but
    /// no other device reaches an internal node: a row left empty here is a
    /// floating node, which no solver can factor however it approaches it.
    UnwrittenInternalNode { node: usize },
}

impl std::fmt::Display for StructuralDefect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicatedEquation { rows } => {
                let listed = rows
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(
                    f,
                    "singular stamp: Jacobian rows {listed} are the same equation"
                )
            }
            Self::UnwrittenBranchEquation { unknown } => write!(
                f,
                "singular stamp: branch unknown {unknown} has no equation in any block"
            ),
            Self::UnwrittenInternalNode { node } => write!(
                f,
                "singular stamp: internal node {node} has no equation in any block"
            ),
        }
    }
}

/// `NaN` bits are not unique, and two rows that both went non-finite in the
/// same places are still the same broken equation twice over. Folding every
/// `NaN` onto one pattern keeps the comparison from missing that.
const CANONICAL_NAN_BITS: u64 = 0x7ff8_0000_0000_0000;

/// The nonzero entries of one dense row, in a form two rows can be compared by.
///
/// Zeros are dropped rather than compared, which also makes `0.0` and `-0.0`
/// the same row — they are the same number, and the fixture format already
/// renders neither.
fn row_signature(values: &[Value], size: usize, row: usize) -> Vec<(usize, u64)> {
    (0..size)
        .filter_map(|col| {
            let value = values.get(row * size + col).copied().unwrap_or(0.0);
            if value == 0.0 {
                return None;
            }
            Some((
                col,
                if value.is_nan() {
                    CANONICAL_NAN_BITS
                } else {
                    value.to_bits()
                },
            ))
        })
        .collect()
}

/// Every way `record` is singular on its own, in reporting order.
///
/// The first `terminal_count` of the `node_count` node rows are the device's
/// terminals, which the netlist completes; the rest are internal nodes.
///
/// Applied to a record on its way into a fixture and to a fixture on its way
/// back out, so neither a capture nor a replay can quietly carry a stamp no
/// solver could factor.
pub fn structural_defects(
    record: &GoldenRecord,
    terminal_count: usize,
    node_count: usize,
    branch_count: usize,
) -> Vec<StructuralDefect> {
    use std::collections::BTreeMap;

    let size = node_count + branch_count;
    let mut defects = Vec::new();

    let mut by_signature: BTreeMap<Vec<(usize, u64)>, Vec<usize>> = BTreeMap::new();
    for row in 0..size {
        let signature = row_signature(&record.jacobian, size, row);
        if signature.is_empty() {
            continue;
        }
        by_signature.entry(signature).or_default().push(row);
    }
    let mut duplicated: Vec<Vec<usize>> = by_signature
        .into_values()
        .filter(|rows| rows.len() > 1)
        .collect();
    duplicated.sort();
    defects.extend(
        duplicated
            .into_iter()
            .map(|rows| StructuralDefect::DuplicatedEquation { rows }),
    );

    for unknown in terminal_count.min(node_count)..size {
        let untouched = row_signature(&record.jacobian, size, unknown).is_empty()
            && row_signature(&record.capacitance, size, unknown).is_empty()
            && record
                .rhs
                .get(unknown)
                .copied()
                .is_none_or(|residual| residual == 0.0);
        if untouched {
            defects.push(if unknown < node_count {
                StructuralDefect::UnwrittenInternalNode { node: unknown }
            } else {
                StructuralDefect::UnwrittenBranchEquation { unknown }
            });
        }
    }

    defects
}

/// One entry of a stamped-versus-differenced comparison.
///
/// The same shape serves the conduction Jacobian and the reactive block: both
/// are a matrix the device stamped, held against a numerical derivative of a
/// quantity recovered from the device's own residual.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct StampAuditEntry {
    pub row: u32,
    pub col: u32,
    /// What the device stamped.
    pub stamped: Value,
    /// Best central difference found on the step ladder or its wider recheck.
    pub numeric: Value,
    /// Perturbation h of the selected central estimate.
    pub step: Option<Value>,
    /// Relative disagreement, including a rounding floor on quantized plateaus.
    ///
    /// This is the oracle's own error bar. Demanding that `stamped` match
    /// `numeric` more closely than this would be asking the difference to be
    /// more precise than it is, and every "failure" so produced would be an
    /// artifact.
    pub uncertainty: Value,
    /// Identical stencils whose spacing in binary64 is too coarse to trust.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub quantized: bool,
    /// `|stamped - numeric|` relative to the larger magnitude, floored.
    pub relative_error: Value,
    /// Whether the probe point sits on a kink in this entry's own dependence.
    ///
    /// Set when the slopes measured on either side of the point disagree and go
    /// on disagreeing as the step shrinks. Where this is true there is no single
    /// derivative for the stamp to be wrong about, so the entry is a coverage
    /// gap rather than a failure.
    pub discontinuous: bool,
}

impl StampAuditEntry {
    /// Whether the difference is precise enough to judge the stamp tightly.
    ///
    /// A kink fails this however tight the ladder looks. Steps either side of a
    /// slope discontinuity agree with each other beautifully and converge on the
    /// average of two slopes, neither of which the stamp is obliged to report.
    pub fn converged(&self) -> bool {
        self.stamped.is_finite()
            && !self.discontinuous
            && self.uncertainty <= AUDIT_CONVERGENCE_TOLERANCE
    }

    /// Whether the difference is too imprecise to say anything at all.
    ///
    /// A kink counts: a difference taken across one is precise and meaningless
    /// at the same time, which is exactly the case this has to exclude from
    /// comparison rather than let through as a tight failure.
    pub fn unverifiable(&self) -> bool {
        self.discontinuous
            || !matches!(
                self.uncertainty.partial_cmp(&AUDIT_MAX_USABLE_UNCERTAINTY),
                Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
            )
    }

    /// Whether either side of this entry is large enough for a solver to act on.
    ///
    /// `numeric` may be `NaN`; `f64::max` returns the other operand in that
    /// case, so an unverified entry is judged on its stamp alone.
    pub fn significant(&self, floor: Value) -> bool {
        self.stamped.abs().max(self.numeric.abs()) > floor
    }

    /// Agreement this entry must show, given how precise the oracle managed to
    /// be here.
    ///
    /// Tight where the difference converged; widened in proportion to the
    /// oracle's own spread where it did not, because an entry cannot be held to
    /// a precision the measurement never had.
    pub fn required_tolerance(&self, base: Value) -> Value {
        if self.quantized {
            // A resolution bound prompts a new measurement. It must not
            // give a defective stamp any more room to pass.
            base
        } else {
            base.max(self.uncertainty * AUDIT_UNCERTAINTY_SLACK)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StampAudit {
    pub model_name: &'static str,
    pub entries: Vec<StampAuditEntry>,
    /// Magnitude below which an entry cannot influence a solve of this block.
    ///
    /// Derived from the largest entry the device stamped, so it scales with the
    /// model rather than being a universal constant that would be meaningless
    /// across a resistor and a power MOSFET.
    pub significance_floor: Value,
    probes: ProbeGrid,
}

impl StampAudit {
    /// A tiny slope beside a large constant can move the residual by
    /// exactly N, 2N and 4N ulps. Both adjacent stencils then give the
    /// *same* rounded answer, with no evidence of actual convergence.
    fn recheck_quantized_currents(
        &mut self,
        point: &[Value],
        mut evaluate: impl FnMut(&[Value]) -> Result<Vec<Value>, GoldenError>,
    ) -> Result<(), GoldenError> {
        let mut moved = point.to_vec();
        let numeric_floor = self
            .entries
            .iter()
            .filter(|e| e.numeric.is_finite())
            .fold(0.0, |m: Value, e| m.max(e.numeric.abs()))
            * AUDIT_BLOCK_RELATIVE_FLOOR;
        for entry in &mut self.entries {
            let Some(step) = entry.step else { continue };
            if entry.uncertainty != 0.0
                || entry.discontinuous
                || entry.numeric.abs() <= numeric_floor
            {
                continue;
            }
            let (row, col) = (entry.row as usize, entry.col as usize);
            let center = self.probes.center[row].abs();
            let ulp = center.next_up() - center;
            // Each mirrored difference carries up to one ulp of input
            // rounding. The fourth-order rule weights them by 8 and -1.
            // Both original estimates were identical, so take the tighter
            // resolution of the coarser member of the pair (step 2h).
            let rounding = (9.0 / 12.0) * ulp / (2.0 * step);
            let target = AUDIT_CONVERGENCE_TOLERANCE * entry.numeric.abs();
            if rounding <= target {
                continue;
            }
            let scale = entry.numeric.abs().max(self.significance_floor);
            entry.quantized = true;
            entry.uncertainty = rounding / scale;

            if self.probes.columns[col]
                .iter()
                .flatten()
                .any(|s| !s.rows[row].is_finite())
            {
                continue;
            }
            // Choose h from the residual alone, never the stamp. Spread
            // the signal across about 1/tolerance ulps. Both independent
            // sixth-order stencils stay outside the original 0.002 span
            // (0.003 / sqrt(2) > 0.002) and within 0.15 of the input scale.
            let unit = point[col].abs().max(1.0);
            let h = (ulp / target).clamp(0.003 * unit, 0.05 * unit);
            let wider = self
                .probes
                .rechecks
                .entry((entry.row, entry.col))
                .or_default();
            let mut slope = |h: Value| -> Result<Value, GoldenError> {
                let mut sum = 0.0;
                for (distance, weight) in [(1.0, 45.0), (2.0, -9.0), (3.0, 1.0)] {
                    let mut delta = 0.0;
                    for (sign, side) in [-1.0, 1.0].into_iter().zip(&mut *wider) {
                        let offset = sign * distance * h;
                        moved[col] = point[col] + offset;
                        let sample = Sample::new(offset, evaluate(&moved), point.len())?;
                        delta += sign * sample.rows[row];
                        side.push(sample);
                    }
                    sum += weight * delta;
                }
                Ok(sum / (60.0 * h))
            };
            let coarse = slope(h)?;
            let fine = slope(h * std::f64::consts::FRAC_1_SQRT_2)?;
            moved[col] = point[col];
            // A wider probe can meet another branch. Only replace the
            // narrow estimate inside its rounding envelope, with finite
            // measurements that improve on the original resolution.
            let error = (coarse - fine).abs().max((55.0 / 60.0) * ulp / h);
            if (coarse - entry.numeric).abs() <= rounding
                && (fine - entry.numeric).abs() <= rounding
                && error <= target
            {
                entry.step = Some(h);
                entry.numeric = coarse;
                entry.uncertainty = error / coarse.abs().max(self.significance_floor);
                entry.relative_error = (entry.stamped - coarse).abs()
                    / magnitude_scale(entry.stamped, coarse, self.significance_floor);
            }
        }
        Ok(())
    }

    /// Reuse the actual samples, including refusals, for the requested cell.
    pub fn diagnostics(&self, entry: &StampAuditEntry) -> CellDiagnostics {
        let row = entry.row as usize;
        let local = &self.probes.columns[entry.col as usize];
        let wider = self.probes.rechecks.get(&(entry.row, entry.col));
        let center = self.probes.center[row];
        let recovery = self.probes.recovery.get(row).copied();
        let resolved = recovery.is_none_or(|check| check.resolved);
        let side = |index: usize| {
            SideDiagnostics::measure(
                &local[index],
                wider.map_or(&[][..], |pair| pair[index].as_slice()),
                row,
                center,
                self.significance_floor,
                resolved,
            )
        };
        CellDiagnostics {
            center,
            recovery,
            negative: side(0),
            positive: side(1),
        }
    }

    /// Entries the difference resolved tightly.
    pub fn checked(&self) -> impl Iterator<Item = &StampAuditEntry> {
        self.entries.iter().filter(|entry| entry.converged())
    }

    /// Entries carrying enough information to be compared at all.
    pub fn comparable(&self) -> impl Iterator<Item = &StampAuditEntry> {
        self.entries.iter().filter(|entry| !entry.unverifiable())
    }

    /// Entries the oracle learned nothing about that are nonetheless large
    /// enough to change a solve, largest first.
    ///
    /// This is the real coverage question. A finite difference will always be
    /// imprecise on some entries of a compact model; what matters is whether it
    /// was so imprecise on an entry the solver would notice that the stamp went
    /// entirely unexamined.
    pub fn unverified_significant(&self) -> Vec<StampAuditEntry> {
        let mut significant: Vec<StampAuditEntry> = self
            .entries
            .iter()
            .filter(|entry| {
                entry.stamped.is_finite()
                    && entry.unverifiable()
                    && entry.stamped.abs() > self.significance_floor
            })
            .copied()
            .collect();
        significant.sort_by(|left, right| right.stamped.abs().total_cmp(&left.stamped.abs()));
        significant
    }

    /// Worst relative disagreement among the entries the difference resolved
    /// tightly.
    pub fn worst_relative_error(&self) -> Value {
        self.checked()
            .map(|entry| entry.relative_error)
            .fold(0.0, Value::max)
    }

    /// Entries disagreeing by more than the oracle's precision there allows,
    /// worst first.
    ///
    /// `base` is the tolerance demanded where the difference converged; entries
    /// the difference resolved less well are held to their own error bar
    /// instead, so a stiff junction cannot manufacture a failure.
    ///
    /// Entries beneath the significance floor are skipped, which
    /// [`Self::unverified_significant`] already did and this did not. The
    /// inconsistency mattered: a reactive block whose largest entry is 4e-14 F
    /// carries entries at 1e-24 F, and against an exactly-zero stamp those read
    /// as a whole percent of disagreement while being ten orders below anything
    /// the solver can represent. Judged as failures they are noise; judged
    /// against the floor they are what the floor exists to describe.
    pub fn failures(&self, base: Value) -> Vec<StampAuditEntry> {
        let mut failures: Vec<StampAuditEntry> = self
            .entries
            .iter()
            .copied()
            .filter(|entry| {
                !entry.stamped.is_finite()
                    || (!entry.unverifiable()
                        && entry.significant(self.significance_floor)
                        && entry.relative_error > entry.required_tolerance(base))
            })
            .collect();
        failures.sort_by(|left, right| right.relative_error.total_cmp(&left.relative_error));
        failures
    }
}

/// A model instantiated once, reusable across bias points.
///
/// Setup is not cheap — the matrix pattern is dense over every unknown and the
/// static stamp cache is linked against it — and a sweep re-does none of it.
pub struct GoldenHarness {
    model_name: &'static str,
    instance: BuiltinVerilogAInstance,
    matrix: StaticMatrix,
    rhs: Vec<Value>,
    node_count: usize,
    branch_count: usize,
    /// Private states whose own equation determines them: the current of a
    /// probed flow source, whose row is `i - sum(f) = 0`. The descriptor counts
    /// private states among the internal nodes, which follow the terminals.
    /// Their values follow from the electrical unknowns, so a probe point
    /// solves them instead of drawing them, and the audits hold them rather
    /// than perturb them.
    private_states: Vec<usize>,
    /// Private states that carry the current of a switched branch on its
    /// potential arm. Their row is the branch's voltage equation, which does
    /// not contain them: like the branch unknowns they were before they became
    /// private states, their value is set by the circuit around the device, so
    /// they are drawn and perturbed as branch currents.
    branch_states: Vec<usize>,
}

impl GoldenHarness {
    /// Instantiate `model_name` with `overrides` applied as instance parameters.
    ///
    /// Every terminal is left ungrounded so the Jacobian block is structurally
    /// dense. That is the worst case, and more importantly it is the same case
    /// for every model and every revision, which is what makes captured records
    /// comparable.
    pub fn new(model_name: &str, overrides: &[(String, Value)]) -> Result<Self, GoldenError> {
        let model_name = builtins::builtin_names()
            .iter()
            .find(|name| name.eq_ignore_ascii_case(model_name))
            .copied()
            .ok_or_else(|| GoldenError::UnknownModel(model_name.to_string()))?;

        let setup_error = |detail: String| GoldenError::Setup {
            model_name: model_name.to_string(),
            detail,
        };

        let node_count = builtins::total_node_count(model_name)
            .ok_or_else(|| setup_error("model exposes no node count".to_string()))?;
        let branch_count = builtins::branch_count(model_name).unwrap_or(0);
        let size = node_count + branch_count;
        if size == 0 {
            return Err(GoldenError::NoUnknowns {
                model_name: model_name.to_string(),
            });
        }
        let states: Vec<usize> =
            builtins::descriptor(model_name).map_or_else(Vec::new, |descriptor| {
                descriptor
                    .internal_state_nodes
                    .iter()
                    .map(|&internal| descriptor.terminals.len() + internal)
                    .collect()
            });
        if let Some(&outside) = states.iter().find(|&&index| index >= node_count) {
            return Err(setup_error(format!(
                "private state at unknown {outside} lies outside the {node_count} nodes"
            )));
        }

        // Rows 0..node_count are the ungrounded nodes; branch unknowns follow,
        // matching `GeneratedStaticStampCache`'s index convention.
        let nodes: Vec<usize> = (1..=node_count).collect();
        let branches: Vec<usize> = (1..=branch_count).collect();

        let mut triplets = Vec::with_capacity(size * size);
        for row in 0..size {
            for col in 0..size {
                triplets.push((row, col, 0.0));
            }
        }
        let matrix = StaticMatrix::from_triplets(size, size, &triplets)
            .map_err(|error| setup_error(format!("matrix assembly failed: {error}")))?;

        let mut instance = BuiltinVerilogAInstance::standalone(
            model_name,
            format!("xgolden_{model_name}"),
            nodes,
            branches,
            rspice_core::constants::TEMP_REFERENCE,
            overrides,
        )
        .map_err(setup_error)?;
        instance.link_static_stamps(&matrix, node_count);
        // Each oracle sample is an independent initial DC observation. Models
        // such as VBIC derive temperature and parameter state in initial_step;
        // probing their zero-initialized event slots tests an unstarted model.
        // Keep the event active for perturbed samples and gmin changes too, so
        // the relation being differentiated has identical initialization rules.
        instance.set_analysis_step(true, false);

        let mut harness = Self {
            model_name,
            instance,
            matrix,
            rhs: vec![0.0; size],
            node_count,
            branch_count,
            private_states: Vec::new(),
            branch_states: Vec::new(),
        };
        if !states.is_empty() {
            // A state's own row contains it when it balances a flow source,
            // `i - sum(f)`, and not when it carries the current of a switched
            // branch on its potential arm, whose row is the branch voltage. The
            // arm is the one equilibrium selects.
            let (jacobian, _) = harness.stamp_dense(&vec![0.0; size])?;
            (harness.private_states, harness.branch_states) = states
                .into_iter()
                .partition(|&state| jacobian[state * size + state] != 0.0);
        }
        Ok(harness)
    }

    pub fn model_name(&self) -> &'static str {
        self.model_name
    }

    pub fn node_count(&self) -> usize {
        self.node_count
    }

    pub fn branch_count(&self) -> usize {
        self.branch_count
    }

    pub fn size(&self) -> usize {
        self.node_count + self.branch_count
    }

    /// Deterministic probe points for this model.
    ///
    /// Seeded by the model name so points are stable across runs and machines,
    /// and so adding a model cannot shift the points another model draws.
    ///
    /// A private state takes no draw and is left at zero: its value follows
    /// from the electrical unknowns, which [`Self::settled_probe_points`]
    /// solves for. A switched branch's current is drawn as the branch unknown
    /// it was before it became a private state. Together these leave the
    /// electrical unknowns with the values they had before the model carried
    /// private states.
    pub fn probe_points(&self, count: usize) -> Vec<Vec<Value>> {
        let size = self.size();
        let mut points = Vec::with_capacity(count + 1);

        // Equilibrium first: every model must be evaluable at zero bias, and it
        // is the one point whose expected behavior is known by inspection.
        points.push(vec![0.0; size]);

        let mut state = seed_for(self.model_name);
        for _ in 1..count.max(1) {
            let mut point = Vec::with_capacity(size);
            for index in 0..size {
                if self.private_states.contains(&index) {
                    point.push(0.0);
                    continue;
                }
                let unit = next_unit(&mut state);
                if index < self.node_count && !self.branch_states.contains(&index) {
                    point.push(PROBE_NODE_MIN + unit * (PROBE_NODE_MAX - PROBE_NODE_MIN));
                } else {
                    // Branch unknowns are currents; span both directions across
                    // a decade so a branch equation is exercised, not pinned.
                    point.push(PROBE_BRANCH_CURRENT * (2.0 * unit - 1.0) * 10.0);
                }
            }
            points.push(point);
        }
        points
    }

    /// [`Self::probe_points`] with every private state at the value its own
    /// equation gives it there.
    ///
    /// A drawn value for a state that is really a probed current, say, puts
    /// the model at a point no circuit can reach: half an ampere through a
    /// device biased at a few hundred millivolts. Newton on the states' own
    /// rows, with the electrical unknowns held, puts each where the model's
    /// equations put it instead.
    pub fn settled_probe_points(&mut self, count: usize) -> Result<Vec<Vec<Value>>, GoldenError> {
        let mut points = self.probe_points(count);
        for point in &mut points {
            self.settle_private_states(point)?;
        }
        Ok(points)
    }

    fn settle_private_states(&mut self, point: &mut [Value]) -> Result<(), GoldenError> {
        let states = self.private_states.clone();
        if states.is_empty() {
            return Ok(());
        }
        let size = self.size();
        let count = states.len();
        for _ in 0..SETTLE_MAX_ITERATIONS {
            let (jacobian, rhs) = self.stamp_dense(point)?;
            let mut block = vec![0.0; count * count];
            let mut residual = vec![0.0; count];
            for (i, &row) in states.iter().enumerate() {
                residual[i] = (0..size)
                    .map(|col| jacobian[row * size + col] * point[col])
                    .sum::<Value>()
                    - rhs[row];
                for (j, &col) in states.iter().enumerate() {
                    block[i * count + j] = jacobian[row * size + col];
                }
            }
            let step = solve_dense(&mut block, residual, count).ok_or_else(|| {
                GoldenError::Evaluation {
                    model_name: self.model_name.to_string(),
                    detail: "the private states' own block of the Jacobian is singular".to_string(),
                }
            })?;
            let mut solved = true;
            for (&index, delta) in states.iter().zip(step) {
                point[index] -= delta;
                solved &=
                    delta.abs() <= SETTLE_RELATIVE_STEP * point[index].abs() + SETTLE_ABSOLUTE_STEP;
            }
            if solved {
                return Ok(());
            }
        }
        Err(GoldenError::Evaluation {
            model_name: self.model_name.to_string(),
            detail: format!(
                "the private states did not settle in {SETTLE_MAX_ITERATIONS} Newton steps"
            ),
        })
    }

    /// Stamp once at `unknowns` and return everything observable.
    pub fn evaluate(&mut self, unknowns: &[Value]) -> Result<GoldenRecord, GoldenError> {
        let (jacobian, rhs) = self.stamp_dense(unknowns)?;
        let capacitance = self.stamp_capacitance_dense(unknowns)?;
        let noise = self.noise_samples(unknowns)?;
        Ok(GoldenRecord {
            jacobian,
            rhs,
            capacitance,
            noise,
        })
    }

    /// The device's current vector at `unknowns`, from its physical residual.
    ///
    /// This is the function the derivative oracle differentiates. It is a pure
    /// function of the unknowns only because the probe stamp runs with Newton
    /// limiting disabled; with limiting on, the stamp depends on the previous
    /// iterate and no numerical derivative of it would mean anything.
    pub fn device_currents(&mut self, unknowns: &[Value]) -> Result<Vec<Value>, GoldenError> {
        self.matrix.clear_values();
        self.rhs.fill(0.0);
        self.instance
            .stamp_physical_probe(
                &mut self.matrix,
                &mut self.rhs,
                unknowns,
                self.node_count,
                GeneratedAnalysisKind::Dc,
                GeneratedSimulationParameters::new(),
            )
            .map_err(|error| self.evaluation_error(error))?;
        // The Newton correction receives -F(x).
        Ok(self.rhs.iter().map(|value| -value).collect())
    }

    /// Compare the stamped Jacobian against a numerical derivative of the
    /// current vector across the step ladder.
    pub fn jacobian_audit(&mut self, unknowns: &[Value]) -> Result<StampAudit, GoldenError> {
        let (stamped, _) = self.stamp_dense(unknowns)?;

        let center = self.device_currents(unknowns)?;
        let probes = ProbeGrid::measure(
            unknowns,
            center,
            self.node_count,
            &self.private_states.clone(),
            |point| self.device_currents(point),
        )?;
        let mut audit = self.audit_electrical_columns(stamped, probes);
        audit.recheck_quantized_currents(unknowns, |point| self.device_currents(point))?;
        Ok(audit)
    }

    /// Hold `stamped` against the probe ladder over the electrical columns alone. A
    /// private state is never perturbed, so its column has no difference to be
    /// held against and takes no part in the block's scale either.
    fn audit_electrical_columns(&self, mut stamped: Vec<Value>, probes: ProbeGrid) -> StampAudit {
        let size = self.size();
        for row in 0..size {
            for &col in &self.private_states {
                stamped[row * size + col] = 0.0;
            }
        }
        let mut audit = probes.audit(self.model_name, &stamped);
        audit
            .entries
            .retain(|entry| !self.private_states.contains(&(entry.col as usize)));
        audit
    }

    /// Compare the stamped reactive block against a numerical derivative of the
    /// charge vector, recovered from the residual.
    ///
    /// The reactive stamp is produced by the same chain rule as the conduction
    /// stamp and shares the whole differentiated body with it, so comparing the
    /// two says nothing. What does not share code with either is the *residual*:
    /// a `ddt` reaches it through a companion form that this harness controls
    /// the coefficients of. Drive the device once with `ddt` inert and once with
    /// its derivative scale set to `k` and every history weight at zero, and the
    /// operator returns exactly `k * q`, so
    ///
    /// ```text
    /// q(V) = (I_active(V) - I_inert(V)) / k
    /// ```
    ///
    /// is an ordinary function of the unknowns recovered through
    /// [`Self::device_currents`] — the primal path — with no derivative
    /// information involved. Differencing it gives `dq/dV` to hold the reactive
    /// stamp against.
    ///
    /// The recovery assumes the operator's result enters the residual linearly,
    /// which is how a compact model contributes a charge and is not something
    /// the language guarantees: a body is free to compute `f(ddt(q))`. Rather
    /// than assume it, the charge is recovered at two scales two orders apart
    /// and rows where the two disagree are reported as coverage gaps — the same
    /// discipline the step ladder applies to the difference itself.
    pub fn charge_audit(&mut self, unknowns: &[Value]) -> Result<StampAudit, GoldenError> {
        let size = self.size();
        let stamped = self.stamp_capacitance_dense(unknowns)?;

        let scales = self.charge_scales(unknowns)?;
        let [coarse_scale, fine_scale] = scales;
        let (coarse, rounding) = self.recovered_charges(unknowns, coarse_scale)?;
        let fine = self.device_charges(unknowns, fine_scale)?;

        let charge_floor = fine
            .iter()
            .chain(coarse.iter())
            .filter(|value| value.is_finite())
            .fold(0.0, |worst: Value, value| worst.max(value.abs()))
            * AUDIT_BLOCK_RELATIVE_FLOOR;
        // Two scales that agree are no evidence when the charge was lost to
        // rounding at both: a row conducting 1e40 A rounds `scale * q` away
        // entirely, recovers exactly zero twice, and would hold the stamp
        // against a derivative of nothing. So the coarser recovery's own
        // rounding has to sit inside the same tolerance.
        let mut probes = ProbeGrid::measure(
            unknowns,
            fine,
            self.node_count,
            &self.private_states.clone(),
            |point| self.device_charges(point, fine_scale),
        )?;
        probes.recovery = (0..size)
            .map(|row| {
                ChargeRecovery::check(
                    scales,
                    coarse[row],
                    probes.center[row],
                    rounding[row],
                    charge_floor,
                )
            })
            .collect();

        Ok(self.audit_electrical_columns(stamped, probes))
    }

    /// The charge the device stores at `unknowns`, at the oracle's own scale.
    ///
    /// The quantity the reactive stamp claims to be the derivative of, obtained
    /// without consulting the reactive stamp.
    pub fn stored_charges(&mut self, unknowns: &[Value]) -> Result<Vec<Value>, GoldenError> {
        let [_, fine] = self.charge_scales(unknowns)?;
        self.device_charges(unknowns, fine)
    }

    /// Select both weights from the primal DC residual alone, then hold
    /// them fixed for the entire stencil. PSPNQS102EVA can drive 5e47 A
    /// through its correlated-noise node at an unconstrained probe. Even
    /// the larger nominal weight then loses CGeff * V(NOI) completely.
    /// Bound EPSILON * |I| / k by the absolute charge floor where possible.
    /// Leave headroom for products. The two-scale check must still pass.
    fn charge_scales(&mut self, unknowns: &[Value]) -> Result<[Value; 2], GoldenError> {
        self.set_ddt_scale(None);
        let inert = self.device_currents(unknowns)?;
        let peak = inert.into_iter().map(Value::abs).fold(0.0, Value::max);
        let ratio = (Value::EPSILON * peak / CHARGE_RECOVERY_SCALES[0] / AUDIT_ABSOLUTE_FLOOR)
            .clamp(1.0, 1e100);
        Ok(CHARGE_RECOVERY_SCALES.map(|k| k * ratio))
    }

    /// The charge the device stores at `unknowns`, recovered from its residual.
    ///
    /// `scale` is the companion derivative weight `ddt` is driven with; see
    /// [`Self::charge_audit`] for why the answer should not depend on it.
    pub fn device_charges(
        &mut self,
        unknowns: &[Value],
        scale: Value,
    ) -> Result<Vec<Value>, GoldenError> {
        Ok(self.recovered_charges(unknowns, scale)?.0)
    }

    /// [`Self::device_charges`] beside the rounding each recovered charge
    /// carries: the last place of the larger current it was subtracted from,
    /// divided by `scale`.
    fn recovered_charges(
        &mut self,
        unknowns: &[Value],
        scale: Value,
    ) -> Result<(Vec<Value>, Vec<Value>), GoldenError> {
        // Inert first. `rspice_eval_ddt` latches its history on the inert path,
        // so running it first leaves every slot initialised and makes the active
        // pass depend on nothing but the value it is handed. `ddt` goes back
        // to inert even when a pass is refused, since a refusal at a perturbed
        // point does not end the audit.
        self.set_ddt_scale(None);
        let inert = self.device_currents(unknowns);
        self.set_ddt_scale(Some(scale));
        let passes =
            inert.and_then(|inert| self.device_currents(unknowns).map(|active| (inert, active)));
        self.set_ddt_scale(None);
        let (inert, active) = passes?;

        Ok(inert
            .iter()
            .zip(active.iter())
            .map(|(inert, active)| {
                (
                    (active - inert) / scale,
                    Value::EPSILON * inert.abs().max(active.abs()) / scale,
                )
            })
            .unzip())
    }

    /// Drive `ddt` with a bare derivative weight, or make it inert.
    ///
    /// Every history weight is zero, so the operator reduces to `scale * value`
    /// with no dependence on what a previous timestep left behind. The timestep
    /// is zero for the same reason: it is what `idt` integrates over, and a zero
    /// step holds an integral at its accepted value across both passes so it
    /// subtracts out instead of appearing as charge.
    fn set_ddt_scale(&mut self, scale: Option<Value>) {
        let coefficients = match scale {
            Some(derivative_scale) => GeneratedDdtCoefficients {
                active: true,
                derivative_scale,
                previous_value_scale: 0.0,
                older_value_scale: 0.0,
                previous_derivative_scale: 0.0,
            },
            None => GeneratedDdtCoefficients::inactive(),
        };
        self.instance.set_timepoint(0.0, 0.0, coefficients);
    }

    /// Stamp at `unknowns` with simulation parameters of the caller's choosing.
    ///
    /// Everything else here runs at the simulator's defaults, which is what
    /// makes captured records comparable. A `$simparam` read is only observable
    /// by varying them — a device that folded the call to its literal fallback
    /// and one that reads it at run time are indistinguishable at a single
    /// value. This is the entry point that tells them apart, and so the one
    /// that makes gmin stepping checkable at all.
    pub fn stamp_with(
        &mut self,
        unknowns: &[Value],
        simparams: GeneratedSimulationParameters,
    ) -> Result<(Vec<Value>, Vec<Value>), GoldenError> {
        self.matrix.clear_values();
        self.rhs.fill(0.0);
        self.instance
            .stamp_probe(
                &mut self.matrix,
                &mut self.rhs,
                unknowns,
                self.node_count,
                GeneratedAnalysisKind::Dc,
                simparams,
            )
            .map_err(|error| self.evaluation_error(error))?;
        Ok((self.dense_matrix(), self.rhs.clone()))
    }

    /// The conduction stamp at `unknowns` with `ddt` driven at the bare
    /// companion weight `scale`, as a transient step stamps it: dense
    /// row-major matrix and right-hand side.
    pub fn stamp_dynamic(
        &mut self,
        unknowns: &[Value],
        scale: Value,
    ) -> Result<(Vec<Value>, Vec<Value>), GoldenError> {
        // Inert first, so every `ddt` slot holds its history; see
        // [`Self::device_charges`].
        self.set_ddt_scale(None);
        let inert = self.stamp_dense(unknowns);
        self.set_ddt_scale(Some(scale));
        let active = inert.and_then(|_| self.stamp_dense(unknowns));
        self.set_ddt_scale(None);
        active
    }

    fn stamp_dense(&mut self, unknowns: &[Value]) -> Result<(Vec<Value>, Vec<Value>), GoldenError> {
        self.stamp_with(unknowns, GeneratedSimulationParameters::new())
    }

    /// Reactive stamp at `omega = 1`, so the imaginary block is `dQ/dV` itself.
    ///
    /// A generated `stamp_reactive` writes cached charge derivatives that the
    /// conduction stamp computed; it does not re-evaluate the body. So the
    /// conduction stamp is run here at the same bias rather than left to the
    /// caller — otherwise the block returned is the reactive stamp of whatever
    /// bias happened to be evaluated last, which is a silent wrong answer.
    fn stamp_capacitance_dense(&mut self, unknowns: &[Value]) -> Result<Vec<Value>, GoldenError> {
        let size = self.size();
        self.stamp_dense(unknowns)?;
        let mut complex = ComplexMatrix::from_real_structure(&self.matrix);
        complex.clear_values();
        self.instance
            .stamp_reactive(
                &mut complex,
                unknowns,
                self.node_count,
                1.0,
                GeneratedSimulationParameters::new(),
            )
            .map_err(|error| self.evaluation_error(error))?;

        let rows = complex.to_dense_imag();
        let mut dense = vec![0.0; size * size];
        for (row, values) in rows.iter().enumerate().take(size) {
            for (col, value) in values.iter().enumerate().take(size) {
                dense[row * size + col] = *value;
            }
        }
        Ok(dense)
    }

    fn noise_samples(&mut self, unknowns: &[Value]) -> Result<Vec<GoldenNoiseSample>, GoldenError> {
        let evaluated = self
            .instance
            .evaluate_noise_sources(
                unknowns,
                self.node_count,
                GeneratedSimulationParameters::new(),
            )
            .map_err(|error| GoldenError::Evaluation {
                model_name: self.model_name.to_string(),
                detail: error.to_string(),
            })?;
        let descriptors = self.instance.noise_descriptors();
        Ok(evaluated
            .iter()
            .enumerate()
            .map(|(index, source)| GoldenNoiseSample {
                mechanism: descriptors
                    .get(index)
                    .map_or("<missing descriptor>", |descriptor| descriptor.mechanism),
                active: source.evaluation.active,
                psd: source.evaluation.psd,
                exponent: source.evaluation.exponent,
            })
            .collect())
    }

    fn dense_matrix(&mut self) -> Vec<Value> {
        let size = self.size();
        let mut dense = vec![0.0; size * size];
        for row in 0..size {
            for col in 0..size {
                if let Some(index) = self.matrix.get_index(row, col) {
                    dense[row * size + col] = self.matrix.values_mut()[index.offset()];
                }
            }
        }
        dense
    }

    fn evaluation_error(&self, error: GeneratedEvaluationError) -> GoldenError {
        let model_name = self.model_name.to_string();
        let detail = error.to_string();
        match error {
            GeneratedEvaluationError::NonFiniteContribution { .. } => {
                GoldenError::NonFinite { model_name, detail }
            }
            _ => GoldenError::Evaluation { model_name, detail },
        }
    }
}

/// Hold a stamped block against a ladder of numerical estimates of it.
///
/// Shared by both oracles because the judgement is the same one in both cases:
/// what varies between them is only which quantity was differenced to build the
/// ladder.
fn audit_against_ladder(
    model_name: &'static str,
    size: usize,
    stamped: &[Value],
    ladder: &[DifferenceRung],
) -> StampAudit {
    // Everything is judged relative to the largest entry the device actually
    // stamped, so "verified" means "verified to a precision the solver could act
    // on" rather than "resolved to six figures in isolation".
    let block_scale = stamped
        .iter()
        .chain(ladder.iter().flat_map(|rung| rung.derivative.iter()))
        .filter(|value| value.is_finite())
        .fold(0.0, |worst: Value, value| worst.max(value.abs()));
    let floor = (block_scale * AUDIT_BLOCK_RELATIVE_FLOOR).max(AUDIT_ABSOLUTE_FLOOR);

    let mut entries = Vec::with_capacity(size * size);
    for row in 0..size {
        for col in 0..size {
            let index = row * size + col;
            let stamped_value = stamped[index];

            // Best-agreeing adjacent pair on the ladder. The finer member is the
            // estimate, because within a converged pair it carries the smaller
            // truncation error.
            let mut best: Option<(Value, Value, Value)> = None;
            for window in ladder.windows(2) {
                let (coarser, finer) = (window[0].derivative[index], window[1].derivative[index]);
                if !coarser.is_finite() || !finer.is_finite() {
                    continue;
                }
                let disagreement = (coarser - finer).abs() / magnitude_scale(coarser, finer, floor);
                if best.is_none_or(|(worst, ..)| disagreement < worst) {
                    best = Some((disagreement, finer, window[1].steps[col]));
                }
            }

            // Two outer rungs can agree perfectly even if the inner
            // sample enters a forbidden domain. Never certify that cell.
            if ladder
                .last()
                .is_some_and(|r| !r.derivative[index].is_finite())
            {
                best = None;
            }
            let (uncertainty, numeric, _) = best.unwrap_or((Value::INFINITY, Value::NAN, 0.0));
            let relative_error = if numeric.is_finite() {
                (stamped_value - numeric).abs() / magnitude_scale(stamped_value, numeric, floor)
            } else {
                Value::NAN
            };

            // A kink shows up as a one-sided disagreement that is both large
            // against the entry and stubborn against the step. Curvature clears
            // the first test and fails the second; a dropped term is smooth and
            // fails both, which is what keeps this from excusing a real defect.
            let discontinuous = match (ladder.first(), ladder.last()) {
                (Some(coarsest), Some(finest)) if ladder.len() > 1 => {
                    let (coarse_gap, fine_gap) =
                        (coarsest.asymmetry[index], finest.asymmetry[index]);
                    let scale = magnitude_scale(stamped_value, numeric, floor);
                    fine_gap / scale > AUDIT_DISCONTINUITY_JUMP
                        && fine_gap > coarse_gap * AUDIT_DISCONTINUITY_PERSISTENCE
                }
                _ => false,
            };

            entries.push(StampAuditEntry {
                row: row as u32,
                col: col as u32,
                stamped: stamped_value,
                step: best.map(|(_, _, step)| step),
                numeric,
                uncertainty,
                quantized: false,
                relative_error,
                discontinuous,
            });
        }
    }

    StampAudit {
        model_name,
        entries,
        significance_floor: floor,
        probes: ProbeGrid::default(),
    }
}

fn magnitude_scale(left: Value, right: Value, floor: Value) -> Value {
    left.abs().max(right.abs()).max(floor)
}

/// What the two companion scales could recover at the reference bias.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ChargeRecovery {
    pub companion_scales: [Value; 2],
    pub coarse: Value,
    pub fine: Value,
    pub rounding: Value,
    pub scale: Value,
    pub resolved: bool,
}

impl ChargeRecovery {
    fn check(
        companion_scales: [Value; 2],
        coarse: Value,
        fine: Value,
        rounding: Value,
        floor: Value,
    ) -> Self {
        let scale = magnitude_scale(coarse, fine, floor.max(AUDIT_ABSOLUTE_FLOOR));
        let resolved = coarse.is_finite()
            && fine.is_finite()
            && (coarse - fine).abs() / scale <= CHARGE_LINEARITY_TOLERANCE
            && rounding / scale <= CHARGE_LINEARITY_TOLERANCE;
        Self {
            companion_scales,
            coarse,
            fine,
            rounding,
            scale,
            resolved,
        }
    }
}

/// One perturbation produces all rows. A non-finite model contribution
/// invalidates this sample only. Other errors must abort the measurement.
#[derive(Debug, Clone, PartialEq)]
struct Sample {
    offset: Value,
    rows: Vec<Value>,
    refusal: Option<String>,
}

impl Sample {
    fn new(
        offset: Value,
        result: Result<Vec<Value>, GoldenError>,
        size: usize,
    ) -> Result<Self, GoldenError> {
        let (rows, refusal) = match result {
            Err(GoldenError::NonFinite { detail, .. }) => (vec![Value::NAN; size], Some(detail)),
            other => (other?, None),
        };
        Ok(Self {
            offset,
            rows,
            refusal,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct ProbeGrid {
    center: Vec<Value>,
    columns: Vec<[Vec<Sample>; 2]>,
    // A wider offset chosen for one row can be outside the domain of
    // another. Keep its measurements out of the shared local ladder.
    rechecks: std::collections::BTreeMap<(u32, u32), [Vec<Sample>; 2]>,
    recovery: Vec<ChargeRecovery>,
}

impl ProbeGrid {
    fn measure(
        point: &[Value],
        center: Vec<Value>,
        node_count: usize,
        held: &[usize],
        mut evaluate: impl FnMut(&[Value]) -> Result<Vec<Value>, GoldenError>,
    ) -> Result<Self, GoldenError> {
        let mut moved = point.to_vec();
        let mut columns = Vec::with_capacity(point.len());
        for (col, &value) in point.iter().enumerate() {
            let scale = value.abs().max(if col < node_count {
                1.0
            } else {
                PROBE_BRANCH_SCALE
            });
            let mut pair = [Vec::new(), Vec::new()];
            if !held.contains(&col) {
                // If a whole side is outside the real domain, try up to three
                // smaller ladders. Keep all refused samples for diagnostics.
                // The first offset of each ladder halves the preceding last.
                for reduction in [1.0, 16.0, 256.0, 4096.0] {
                    let start = pair[0].len();
                    for (sign, samples) in [-1.0, 1.0].into_iter().zip(&mut pair) {
                        samples.reserve(AUDIT_OFFSETS.len());
                        for relative in AUDIT_OFFSETS {
                            let offset = sign * scale * relative / reduction;
                            moved[col] = value + offset;
                            samples.push(Sample::new(offset, evaluate(&moved), point.len())?);
                        }
                    }
                    if start == 0 {
                        if pair
                            .iter()
                            .all(|side| side.iter().any(|s| s.refusal.is_none()))
                        {
                            break;
                        }
                    } else if pair
                        .iter()
                        .all(|side| side[start..].iter().all(|s| s.refusal.is_none()))
                    {
                        break;
                    }
                }
                moved[col] = value;
            }
            columns.push(pair);
        }
        Ok(Self {
            center,
            columns,
            ..Self::default()
        })
    }

    fn audit(self, model_name: &'static str, stamped: &[Value]) -> StampAudit {
        let mut audit =
            audit_against_ladder(model_name, self.columns.len(), stamped, &self.ladder());
        // A row lost to cancellation at both scales has no oracle. A zero
        // derivative in that row cannot certify even a matching zero stamp.
        for entry in &mut audit.entries {
            if self
                .recovery
                .get(entry.row as usize)
                .is_some_and(|check| !check.resolved)
            {
                entry.step = None;
                entry.numeric = Value::NAN;
                entry.uncertainty = Value::INFINITY;
                entry.relative_error = Value::NAN;
            }
        }
        audit.probes = self;
        audit
    }

    /// The same fourth-order central rule for current and charge, with the
    /// signed offsets shared between rungs and retained for later inspection.
    fn ladder(&self) -> Vec<DifferenceRung> {
        let n = self.columns.len();
        (1..AUDIT_OFFSETS.len())
            .map(|k| {
                let mut rung = DifferenceRung {
                    steps: vec![0.0; n],
                    derivative: vec![0.0; n * n],
                    asymmetry: vec![0.0; n * n],
                };
                for (col, [left, right]) in self.columns.iter().enumerate() {
                    if left.is_empty() {
                        continue;
                    }
                    // Only compare adjacent offsets from the same ladder.
                    let k = left.len() - AUDIT_OFFSETS.len() + k;
                    let h = right[k].offset;
                    rung.steps[col] = h;
                    for row in 0..n {
                        let samples = [
                            left[k - 1].rows[row],
                            left[k].rows[row],
                            right[k].rows[row],
                            right[k - 1].rows[row],
                        ];
                        let i = row * n + col;
                        // Subtract mirrored samples before scaling. A
                        // constant offset then cancels exactly, even for a
                        // small charge beside a large common-mode current.
                        rung.derivative[i] = (8.0 * (samples[2] - samples[1])
                            - (samples[3] - samples[0]))
                            / (12.0 * h);
                        rung.asymmetry[i] = one_sided_gap(samples, h);
                    }
                }
                rung
            })
            .collect()
    }
}

#[derive(Debug, Serialize)]
pub struct CellDiagnostics {
    pub center: Value,
    pub recovery: Option<ChargeRecovery>,
    pub negative: SideDiagnostics,
    pub positive: SideDiagnostics,
}

#[derive(Debug, Serialize)]
pub struct SideDiagnostics {
    /// Signed offset and sampled residual or charge. Missing values are null.
    pub samples: Vec<(Value, Option<Value>)>,
    pub finite_range: Option<[Value; 2]>,
    pub first_nonfinite: Option<(Value, String)>,
    pub slope: Option<Value>,
    pub relative_uncertainty: Option<Value>,
    pub converged: bool,
}

impl SideDiagnostics {
    fn measure(
        samples: &[Sample],
        wider: &[Sample],
        row: usize,
        center: Value,
        floor: Value,
        resolved: bool,
    ) -> Self {
        let mut finite_range: Option<[Value; 2]> = None;
        let mut first_nonfinite = None;
        let values = wider
            .iter()
            .chain(samples)
            .map(|sample| {
                let value = sample.rows[row];
                if value.is_finite() {
                    let [lo, hi] = finite_range.get_or_insert([value, value]);
                    *lo = lo.min(value);
                    *hi = hi.max(value);
                } else if first_nonfinite.is_none() {
                    let reason = sample
                        .refusal
                        .clone()
                        .unwrap_or_else(|| format!("row {row}: {value}"));
                    first_nonfinite = Some((sample.offset, reason));
                }
                (sample.offset, value.is_finite().then_some(value))
            })
            .collect();

        // Second-order one-sided rule based at the probe itself. Use the
        // finest adjacent pair: a finite outer region must not certify a side
        // whose closest samples are undefined. These slopes never change the
        // central oracle's judgement or turn a coverage gap into a pass.
        let mut slopes = samples.windows(2).rev().map(|pair| {
            let [outer, inner] = [&pair[0], &pair[1]];
            let slope = (4.0 * (inner.rows[row] - center) - (outer.rows[row] - center))
                / (2.0 * inner.offset);
            slope.is_finite().then_some(slope)
        });
        let slope = slopes.next().flatten();
        let relative_uncertainty = slope
            .zip(slopes.next().flatten())
            .map(|(fine, coarse)| (fine - coarse).abs() / magnitude_scale(fine, coarse, floor));
        let converged = resolved
            && relative_uncertainty.is_some_and(|spread| spread <= AUDIT_CONVERGENCE_TOLERANCE);
        Self {
            samples: values,
            finite_range,
            first_nonfinite,
            slope,
            relative_uncertainty,
            converged,
        }
    }
}

/// `x` with `matrix * x = rhs`, by Gaussian elimination with partial pivoting
/// over a dense row-major `size * size` matrix; `None` when it is singular.
fn solve_dense(matrix: &mut [Value], mut rhs: Vec<Value>, size: usize) -> Option<Vec<Value>> {
    for pivot in 0..size {
        let best = (pivot..size).max_by(|&left, &right| {
            matrix[left * size + pivot]
                .abs()
                .total_cmp(&matrix[right * size + pivot].abs())
        })?;
        let lead = matrix[best * size + pivot];
        if lead == 0.0 || !lead.is_finite() {
            return None;
        }
        if best != pivot {
            for col in 0..size {
                matrix.swap(best * size + col, pivot * size + col);
            }
            rhs.swap(best, pivot);
        }
        for row in pivot + 1..size {
            let factor = matrix[row * size + pivot] / lead;
            for col in pivot..size {
                matrix[row * size + col] -= factor * matrix[pivot * size + col];
            }
            rhs[row] -= factor * rhs[pivot];
        }
    }
    for row in (0..size).rev() {
        let tail: Value = (row + 1..size)
            .map(|col| matrix[row * size + col] * rhs[col])
            .sum();
        rhs[row] = (rhs[row] - tail) / matrix[row * size + row];
    }
    rhs.iter().all(|value| value.is_finite()).then_some(rhs)
}

/// One step of the ladder: the derivative it estimates, and how much the two
/// sides of the probe point disagreed while estimating it.
struct DifferenceRung {
    steps: Vec<Value>,
    derivative: Vec<Value>,
    asymmetry: Vec<Value>,
}

/// How far the slope left of the probe point differs from the slope right of it.
///
/// `samples` are the values at `[-2h, -h, +h, +2h]`. Each side gives a slope
/// from its own outer pair, so neither straddles the point and the two together
/// say whether the function has a single tangent there. For a differentiable
/// function both estimate `f'` and the gap closes as `O(h)`; across a kink they
/// estimate the two one-sided derivatives and the gap is the jump between them.
///
/// Returned unscaled — the caller divides by the same magnitude it judges the
/// entry against, so a kink in a femtofarad and a kink in an amp are read alike.
fn one_sided_gap(samples: [Value; 4], step: Value) -> Value {
    let backward = (samples[1] - samples[0]) / step;
    let forward = (samples[3] - samples[2]) / step;
    if !backward.is_finite() || !forward.is_finite() {
        return 0.0;
    }
    (forward - backward).abs()
}

/// SplitMix64 seeded from the model name.
///
/// Any stable string hash would do; this one is written out rather than taken
/// from `DefaultHasher` because `DefaultHasher`'s output is explicitly not
/// guaranteed stable across Rust releases, and a fixture keyed to it would
/// silently re-randomize on a toolchain bump.
fn seed_for(model_name: &str) -> u64 {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    for byte in model_name.as_bytes() {
        state ^= u64::from(*byte);
        state = state.wrapping_mul(0x0100_0000_01b3);
    }
    state
}

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Uniform in `[0, 1)` from the top 53 bits, which is the only part of a
/// SplitMix64 word with full equidistribution.
fn next_unit(state: &mut u64) -> Value {
    (next_u64(state) >> 11) as Value / (1u64 << 53) as Value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "veriloga-builtins")]
    fn initial_dc_probe_is_finite_and_independent_of_previous_bias() {
        for model in ["vbic13_3t_et", "vbic13_4t", "vbic_4T_et_cf"] {
            let mut harness = GoldenHarness::new(model, &[]).unwrap();
            let points = harness.probe_points(3);
            let expected = harness.evaluate(&points[1]).unwrap();
            harness.evaluate(&points[2]).unwrap();
            let repeated = harness.evaluate(&points[1]).unwrap();
            for values in [&expected.rhs, &expected.jacobian, &expected.capacitance] {
                assert!(values.iter().all(|value| value.is_finite()), "{model}");
            }
            assert_eq!(expected, repeated, "{model}: probe retained previous bias");
        }
    }

    /// A record over `size` unknowns whose conduction block is `jacobian` and
    /// whose other blocks are empty.
    fn conduction_only(jacobian: Vec<Value>, size: usize) -> GoldenRecord {
        GoldenRecord {
            jacobian,
            rhs: vec![0.0; size],
            capacitance: vec![0.0; size * size],
            noise: Vec::new(),
        }
    }

    #[test]
    fn a_nonsingular_stamp_reports_nothing() {
        #[rustfmt::skip]
        let record = conduction_only(vec![
            1.0, -1.0,
            -1.0, 2.0,
        ], 2);
        assert_eq!(structural_defects(&record, 2, 2, 0), Vec::new());
    }

    #[test]
    fn two_rows_holding_one_equation_are_reported() {
        // Rows 1 and 2 both say `x2 = ...`: the shape the 2026-08-09 fixtures
        // froze, where a guarded potential contribution was stamped anyway.
        #[rustfmt::skip]
        let record = conduction_only(vec![
            1.0, 0.0, -1.0,
            0.0, 0.0, 1.0,
            0.0, 0.0, 1.0,
        ], 3);
        assert_eq!(
            structural_defects(&record, 3, 3, 0),
            vec![StructuralDefect::DuplicatedEquation { rows: vec![1, 2] }]
        );
    }

    #[test]
    fn a_symmetric_conductance_is_not_a_duplicate() {
        // The obvious false positive: both rows carry `+g` and `-g`, and they
        // are different equations because the columns differ.
        #[rustfmt::skip]
        let record = conduction_only(vec![
            2.5, -2.5,
            -2.5, 2.5,
        ], 2);
        assert_eq!(structural_defects(&record, 2, 2, 0), Vec::new());
    }

    #[test]
    fn rows_differing_only_in_the_sign_of_zero_are_the_same_equation() {
        #[rustfmt::skip]
        let record = conduction_only(vec![
            1.0, 0.0,
            1.0, -0.0,
        ], 2);
        assert_eq!(
            structural_defects(&record, 2, 2, 0),
            vec![StructuralDefect::DuplicatedEquation { rows: vec![0, 1] }]
        );
    }

    #[test]
    fn rows_that_went_non_finite_in_the_same_places_still_compare_equal() {
        #[rustfmt::skip]
        let record = conduction_only(vec![
            Value::NAN, 1.0,
            Value::NAN, 1.0,
        ], 2);
        assert_eq!(
            structural_defects(&record, 2, 2, 0),
            vec![StructuralDefect::DuplicatedEquation { rows: vec![0, 1] }]
        );
    }

    #[test]
    fn a_branch_unknown_with_no_equation_is_reported() {
        // Unknown 1 is a branch this device introduced and then never wrote.
        #[rustfmt::skip]
        let record = conduction_only(vec![
            1.0, 1.0,
            0.0, 0.0,
        ], 2);
        assert_eq!(
            structural_defects(&record, 1, 1, 1),
            vec![StructuralDefect::UnwrittenBranchEquation { unknown: 1 }]
        );
    }

    #[test]
    fn a_branch_equation_carried_by_the_reactive_block_alone_is_not_empty() {
        #[rustfmt::skip]
        let mut record = conduction_only(vec![
            1.0, 1.0,
            0.0, 0.0,
        ], 2);
        // Row 1, column 1 of a 2x2 block.
        record.capacitance[3] = 3.0e-15;
        assert_eq!(structural_defects(&record, 1, 1, 1), Vec::new());
    }

    #[test]
    fn an_untouched_terminal_row_is_left_alone() {
        // A MOSFET gate conducts nothing at DC and the netlist completes the
        // node's equation, so an empty terminal row is not a finding. Two of
        // them are not a duplicate pair either.
        let mut record = conduction_only(vec![0.0; 9], 3);
        record.jacobian[0] = 1.0;
        assert_eq!(structural_defects(&record, 3, 3, 0), Vec::new());
    }

    #[test]
    fn an_internal_node_with_no_equation_is_reported() {
        // The same record with node 2 internal: nothing outside the device
        // completes that row, so it is a floating node. Terminal row 1 is
        // still left alone.
        let mut record = conduction_only(vec![0.0; 9], 3);
        record.jacobian[0] = 1.0;
        assert_eq!(
            structural_defects(&record, 2, 3, 0),
            vec![StructuralDefect::UnwrittenInternalNode { node: 2 }]
        );
    }

    #[test]
    fn probe_points_are_stable_for_a_model_name() {
        let mut first = seed_for("bsimbulk");
        let mut second = seed_for("bsimbulk");
        for _ in 0..8 {
            assert_eq!(next_u64(&mut first), next_u64(&mut second));
        }
    }

    #[test]
    fn smooth_matrix_rejects_wrong_sign_scale_and_cell_for_current_and_charge() {
        let point = [2.0, -0.25];
        for unit in [1.0, 1e-15] {
            let evaluate = |x: &[Value]| vec![unit * (x[0] * x[0] + 3.0 * x[1]), unit * x[0]];
            let mut calls = 0;
            let grid = ProbeGrid::measure(&point, evaluate(&point), 2, &[], |p| {
                calls += 1;
                Ok(evaluate(p))
            })
            .unwrap();
            assert_eq!(calls, 16, "two columns, four offsets, two sides");
            let stamped = [4.0 * unit, 3.0 * unit, unit, 0.0];
            let audit = grid.clone().audit("smooth", &stamped);
            assert!(audit.failures(1e-5).is_empty());
            assert_eq!(audit.checked().count(), 4);
            let cell = audit.diagnostics(&audit.entries[0]);
            for side in [cell.negative, cell.positive] {
                assert!(side.converged);
                assert!((side.slope.unwrap() / unit - 4.0).abs() < 1e-9);
                assert_eq!(side.samples[0].0.abs(), 4e-3);
            }
            for wrong in [-unit, 1.01 * unit, Value::NAN, Value::INFINITY] {
                let mut mutated = stamped;
                mutated[2] = wrong;
                let bad = grid.clone().audit("wrong stamp", &mutated).failures(1e-3);
                assert_eq!(bad.len(), 1);
                assert_eq!((bad[0].row, bad[0].col), (1, 0));
            }
            let mut moved = stamped;
            moved.swap(1, 3);
            assert_eq!(grid.audit("wrong cell", &moved).failures(1e-3).len(), 2);
        }
    }

    #[test]
    fn quantized_currents_require_independent_steps_and_keep_the_strict_tolerance() {
        let center: Value = 1025.0;
        // At the three smallest offsets the fractional 0.1, 0.2 and
        // 0.4 ulps all round away. Both estimates miss 16 ppm.
        let slope = (center.next_up() - center) * 6250.1 / 2.5e-4;
        let sample = |p: &[Value]| Ok(vec![center + slope * p[0]]);
        let grid = ProbeGrid::measure(&[0.0], vec![center], 1, &[], sample).unwrap();
        for scale in [1.0, 1.0 - 1.01e-5, 1.0 + 1.01e-5, -1.0] {
            let mut audit = grid.clone().audit("quantized", &[scale * slope]);
            assert_eq!(audit.entries[0].uncertainty, 0.0);
            assert!(audit.entries[0].numeric < slope * (1.0 - 1e-5));
            audit.recheck_quantized_currents(&[0.0], sample).unwrap();
            let entry = audit.entries[0];
            assert!(entry.quantized && entry.converged() && entry.uncertainty > 0.0);
            assert!((entry.numeric / slope - 1.0).abs() < 1.0e-8);
            assert_eq!(entry.required_tolerance(1.0e-7), 1.0e-7);
            assert_eq!(audit.failures(1.0e-5).is_empty(), scale == 1.0);
        }

        // A change of branch beyond the local ladder must not substitute
        // a different slope even when the two wider estimates agree.
        let mut audit = grid.audit("near a switch", &[2.0 * slope]);
        let local = audit.entries[0].numeric;
        audit
            .recheck_quantized_currents(&[0.0], |p| Ok(vec![center + 2.0 * slope * p[0]]))
            .unwrap();
        assert_eq!(audit.entries[0].numeric, local);
        assert_eq!(audit.failures(1.0e-5).len(), 1);
        assert_eq!(audit.entries[0].required_tolerance(1.0e-5), 1.0e-5);
    }

    #[test]
    fn a_wide_refusal_does_not_block_a_narrower_recheck_in_the_same_column() {
        let center: Value = 1025.0;
        let unit = (center.next_up() - center) / 2.5e-4;
        // The first stencil reaches 0.12 and the second only 0.046875.
        let slopes = [6250.1 * unit, 16000.1 * unit];
        let sample = |p: &[Value]| {
            if p[0].abs() > 0.05 {
                return Err(GoldenError::NonFinite {
                    model_name: "limited".into(),
                    detail: "outside domain".into(),
                });
            }
            Ok(slopes.map(|s| center + s * p[0]).to_vec())
        };
        let grid = ProbeGrid::measure(&[0.0; 2], vec![center; 2], 2, &[1], sample).unwrap();
        let mut audit = grid.audit("limited", &[slopes[0], 0.0, slopes[1], 0.0]);
        audit.recheck_quantized_currents(&[0.0; 2], sample).unwrap();
        let (wide, narrow) = (&audit.entries[0], &audit.entries[2]);
        assert!(wide.quantized && !wide.converged());
        assert!(narrow.quantized && narrow.converged());
        assert!(audit.diagnostics(wide).positive.first_nonfinite.is_some());
        assert!(audit.diagnostics(narrow).positive.first_nonfinite.is_none());
    }

    #[test]
    fn unresolved_samples_preserve_each_sides_domain_and_refusal() {
        for invalid_both in [false, true] {
            let grid = ProbeGrid::measure(&[0.0], vec![0.0], 1, &[], |p| {
                if p[0] < 0.0 {
                    return Err(GoldenError::NonFinite {
                        model_name: "restricted".into(),
                        detail: "sqrt(x)".into(),
                    });
                }
                Ok(vec![if invalid_both { Value::NAN } else { 2.0 * p[0] }])
            })
            .unwrap();
            let audit = grid.audit("restricted", &[2.0]);
            assert_eq!(audit.unverified_significant().len(), 1);
            let CellDiagnostics {
                negative, positive, ..
            } = audit.diagnostics(&audit.entries[0]);
            assert_eq!(negative.first_nonfinite, Some((-2e-3, "sqrt(x)".into())));
            assert!(negative.finite_range.is_none());
            assert!(!negative.converged);
            assert_eq!(positive.converged, !invalid_both);
            if invalid_both {
                assert!(positive.first_nonfinite.is_some());
                assert!(positive.slope.is_none());
            } else {
                assert_eq!(positive.slope, Some(2.0));
                assert_eq!(positive.finite_range, Some([5e-4 / 4096.0, 4e-3]));
            }
        }
    }

    #[test]
    fn a_narrow_domain_keeps_the_refusals_and_still_catches_a_wrong_sign() {
        let grid = ProbeGrid::measure(&[0.0], vec![0.0], 1, &[], |p| {
            if p[0] < -1e-5 {
                return Err(GoldenError::NonFinite {
                    model_name: "narrow".into(),
                    detail: "pow".into(),
                });
            }
            Ok(vec![2.0 * p[0]])
        })
        .unwrap();
        let valid = grid.clone().audit("narrow", &[2.0]);
        assert_eq!(valid.checked().count(), 1);
        let cell = valid.diagnostics(&valid.entries[0]);
        assert_eq!(cell.negative.samples.len(), 12);
        assert_eq!(cell.negative.first_nonfinite, Some((-2e-3, "pow".into())));
        assert!(cell.negative.converged && cell.positive.converged);
        assert_eq!(grid.audit("narrow", &[-2.0]).failures(1e-5).len(), 1);
    }

    #[test]
    fn agreement_farther_out_cannot_hide_an_invalid_inner_sample() {
        let grid = ProbeGrid::measure(&[0.0], vec![0.0], 1, &[], |p| {
            Ok(vec![if p[0] > 0.0 && p[0] < 4e-4 {
                Value::NAN
            } else {
                p[0]
            }])
        })
        .unwrap();
        let audit = grid.audit("invalid inner", &[1.0]);
        assert_eq!(audit.unverified_significant().len(), 1);
        let cell = audit.diagnostics(&audit.entries[0]);
        assert!(!cell.positive.converged && cell.negative.converged);
    }

    #[test]
    fn distinct_one_sided_limits_do_not_certify_a_central_derivative() {
        let grid = ProbeGrid::measure(&[0.0], vec![0.0], 1, &[], |p| Ok(vec![p[0].abs()])).unwrap();
        let audit = grid.audit("absolute", &[1.0]);
        assert!(audit.entries[0].discontinuous);
        let CellDiagnostics {
            negative, positive, ..
        } = audit.diagnostics(&audit.entries[0]);
        assert!(negative.converged && positive.converged);
        assert_eq!((negative.slope, positive.slope), (Some(-1.0), Some(1.0)));
    }

    #[test]
    fn two_masked_zero_charges_are_no_evidence_of_convergence() {
        let shunt: Value = 1e40;
        let [a, b] = CHARGE_RECOVERY_SCALES;
        let charge = |x: Value, k: Value| ((shunt + k * x * 1e-15) - shunt) / k;
        let mut grid = ProbeGrid::measure(&[1.0], vec![charge(1.0, b)], 1, &[], |p| {
            Ok(vec![charge(p[0], b)])
        })
        .unwrap();
        grid.recovery.push(ChargeRecovery::check(
            CHARGE_RECOVERY_SCALES,
            charge(1.0, a),
            charge(1.0, b),
            Value::EPSILON * shunt / a,
            0.0,
        ));
        let audit = grid.audit("masked", &[1e-15]);
        assert_eq!(audit.unverified_significant().len(), 1);
        let cell = audit.diagnostics(&audit.entries[0]);
        assert!(!cell.recovery.unwrap().resolved);
        assert!(!cell.negative.converged && !cell.positive.converged);
    }

    /// Build a one-entry ladder by hand: the same derivative at every step, with
    /// the one-sided gap shrinking or holding as the caller dictates.
    fn rung(derivative: Value, asymmetry: Value) -> DifferenceRung {
        DifferenceRung {
            steps: vec![1.0],
            derivative: vec![derivative],
            asymmetry: vec![asymmetry],
        }
    }

    #[test]
    fn a_persistent_one_sided_gap_reads_as_a_kink() {
        // The gap does not shrink as the step falls fourfold, which no
        // differentiable function does.
        let ladder = [rung(1.0, 0.8), rung(1.0, 0.8), rung(1.0, 0.8)];
        let audit = audit_against_ladder("kinked", 1, &[1.0], &ladder);

        let entry = audit.entries[0];
        assert!(entry.discontinuous, "a standing slope jump is a kink");
        assert!(!entry.converged(), "a kink is never tightly checked");
        assert!(entry.unverifiable(), "a kink is a coverage gap");
        assert!(
            audit.failures(1.0e-9).is_empty(),
            "there is no single derivative here for a stamp to contradict"
        );
    }

    #[test]
    fn a_shrinking_one_sided_gap_is_only_curvature() {
        // Halving the step halves the gap: ordinary second-derivative behaviour,
        // and no excuse for anything.
        let ladder = [rung(1.0, 0.8), rung(1.0, 0.4), rung(1.0, 0.2)];
        let audit = audit_against_ladder("curved", 1, &[1.0], &ladder);

        assert!(
            !audit.entries[0].discontinuous,
            "curvature must not be mistaken for a discontinuity"
        );
    }

    #[test]
    fn a_wrong_stamp_is_still_a_failure_where_the_difference_is_smooth() {
        // The guard against the detector going soft: a stamp that disagrees by
        // half, with no asymmetry at all, has to keep failing.
        let ladder = [rung(1.0, 0.0), rung(1.0, 0.0), rung(1.0, 0.0)];
        let audit = audit_against_ladder("wrong", 1, &[1.5], &ladder);

        let entry = audit.entries[0];
        assert!(!entry.discontinuous);
        assert_eq!(
            audit.failures(1.0e-3).len(),
            1,
            "a smooth error still fails"
        );
    }

    #[test]
    fn a_kink_cannot_excuse_a_stamp_that_is_orders_out() {
        // A slope jump is judged against the entry it belongs to. One that is
        // tiny beside a stamp two orders larger says nothing about that stamp,
        // so the failure must survive.
        let ladder = [rung(1.0, 1.0e-3), rung(1.0, 1.0e-3), rung(1.0, 1.0e-3)];
        let audit = audit_against_ladder("loud", 1, &[100.0], &ladder);

        let entry = audit.entries[0];
        assert!(
            !entry.discontinuous,
            "a gap below the jump threshold is not a kink"
        );
        assert_eq!(audit.failures(1.0e-3).len(), 1);
    }

    #[test]
    fn probe_points_differ_between_models() {
        let mut left = seed_for("bsimbulk");
        let mut right = seed_for("bsimcmg_va");
        assert_ne!(next_u64(&mut left), next_u64(&mut right));
    }

    #[test]
    fn unit_draws_stay_in_range() {
        let mut state = seed_for("psp104va");
        for _ in 0..4096 {
            let unit = next_unit(&mut state);
            assert!((0.0..1.0).contains(&unit), "draw out of range: {unit}");
        }
    }

    #[test]
    fn magnitude_scale_takes_the_larger_operand_or_the_floor() {
        assert_eq!(magnitude_scale(0.0, 0.0, 1.0e-12), 1.0e-12);
        assert_eq!(magnitude_scale(1.0, -3.0, 1.0e-12), 3.0);
        assert_eq!(magnitude_scale(1.0e-20, 0.0, 1.0e-12), 1.0e-12);
    }

    fn entry(stamped: Value, numeric: Value, uncertainty: Value) -> StampAuditEntry {
        StampAuditEntry {
            row: 0,
            col: 0,
            stamped,
            step: None,
            numeric,
            uncertainty,
            quantized: false,
            relative_error: (stamped - numeric).abs() / stamped.abs().max(numeric.abs()).max(1e-30),
            discontinuous: false,
        }
    }

    #[test]
    fn a_difference_that_learned_nothing_is_a_gap_not_a_pass() {
        let audit = StampAudit {
            model_name: "fixture",
            significance_floor: 1.0e-9,
            probes: ProbeGrid::default(),
            entries: vec![entry(1.0, 1.0, 0.0), entry(1.0, 9.0e9, Value::INFINITY)],
        };
        assert_eq!(audit.checked().count(), 1);
        // The wild entry must not be reported as a numerical failure — the
        // difference is what failed — but it must surface as a coverage gap.
        assert!(audit.failures(1.0e-6).is_empty());
        assert_eq!(audit.unverified_significant().len(), 1);
    }

    #[test]
    fn negligible_entries_do_not_count_as_coverage_gaps() {
        let audit = StampAudit {
            model_name: "fixture",
            significance_floor: 1.0e-9,
            probes: ProbeGrid::default(),
            entries: vec![entry(1.0e-18, Value::NAN, Value::INFINITY)],
        };
        assert!(audit.unverified_significant().is_empty());
    }

    #[test]
    fn an_entry_is_not_held_tighter_than_the_difference_resolved_it() {
        // Stamp and difference agree to 7e-6, and the difference's own spread
        // there was 7e-7. Ten error bars covers it, so this is measurement
        // noise rather than a wrong derivative.
        let noisy = entry(1.0, 1.000_007, 7.0e-7);
        assert!(noisy.relative_error > 1.0e-6);
        assert!(noisy.relative_error <= noisy.required_tolerance(1.0e-6));

        // Same disagreement, but the difference was precise there. Now it is
        // real.
        let precise = entry(1.0, 1.000_007, 1.0e-12);
        assert!(precise.relative_error > precise.required_tolerance(1.0e-6));
    }

    /// DIODE_CMC's four probed currents were branch unknowns before they
    /// became private states, and the points it draws must not have moved.
    /// The values are its point 1 as captured before that change.
    #[test]
    #[cfg(feature = "veriloga-model-diode-cmc")]
    fn probe_points_keep_the_draws_they_had_before_private_states() {
        let harness = GoldenHarness::new("DIODE_CMC", &[]).unwrap();
        assert!(harness.private_states.is_empty());
        assert_eq!(harness.branch_states, [6, 7, 8, 9]);
        let captured = [
            1.2636193337415502e-1,
            -1.529240517555175e-1,
            -4.576902112364065e-1,
            4.82496879558429e-1,
            -2.15036597201961e-1,
            1.7702206126322195e-1,
            8.235827103139369e-7,
            -7.738490387561529e-6,
            1.3699321372351522e-6,
            -9.511787582260333e-6,
        ];
        let point = harness.probe_points(2).remove(1);
        let bits = |values: &[Value]| {
            values
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(bits(&point), bits(&captured));
    }

    /// Covers whichever compiled-in built-ins carry private states: a settled
    /// point satisfies every private state's own equation, and the audits
    /// leave those columns out.
    #[test]
    fn private_states_are_solved_and_held_out_of_the_audits() {
        for model_name in builtins::builtin_names() {
            let Ok(mut harness) = GoldenHarness::new(model_name, &[]) else {
                continue;
            };
            if harness.private_states.is_empty() {
                continue;
            }
            let states = harness.private_states.clone();
            let size = harness.size();
            for point in harness.probe_points(3) {
                assert!(states.iter().all(|&state| point[state] == 0.0));
            }
            let points = harness.settled_probe_points(3).unwrap();
            for point in &points {
                let (jacobian, rhs) = harness.stamp_dense(point).unwrap();
                for &row in &states {
                    let terms = (0..size).map(|col| jacobian[row * size + col] * point[col]);
                    let scale = terms.clone().map(Value::abs).sum::<Value>() + rhs[row].abs();
                    let residual = terms.sum::<Value>() - rhs[row];
                    assert!(
                        residual.abs() <= 1.0e-12 * scale + 1.0e-30,
                        "{model_name}: row {row} left {residual:e} against {scale:e}"
                    );
                }
            }
            for audit in [
                harness.jacobian_audit(&points[1]).unwrap(),
                harness.charge_audit(&points[1]).unwrap(),
            ] {
                assert_eq!(audit.entries.len(), size * (size - states.len()));
                assert!(
                    audit
                        .entries
                        .iter()
                        .all(|entry| !states.contains(&(entry.col as usize)))
                );
            }
        }
    }

    #[test]
    #[cfg(feature = "veriloga-model-diode-cmc")]
    fn a_non_finite_refusal_at_a_perturbed_point_is_a_sample_that_says_nothing() {
        let harness = GoldenHarness::new("DIODE_CMC", &[]).unwrap();
        let refused = harness.evaluation_error(GeneratedEvaluationError::NonFiniteContribution {
            target: "right-hand side",
        });
        let sample = Sample::new(-1e-3, Err(refused), 3).unwrap();
        assert_eq!(sample.rows.len(), 3);
        assert!(sample.rows.iter().all(|value| value.is_nan()));
        assert!(sample.refusal.unwrap().contains("right-hand side"));

        let failed = harness.evaluation_error(GeneratedEvaluationError::DiscontinuityDegree);
        assert!(matches!(
            Sample::new(1e-3, Err(failed), 3),
            Err(GoldenError::Evaluation { .. })
        ));
    }
}
