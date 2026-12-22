//! Charge/flux event equations and separate finite-current reconstruction.
//!
//! This operator consumes a prepared charge-incidence topology and physical
//! F/Q stamps. It does not infer device support or modify accepted history.
//! Non-nodal flux equations preserve physical linkage at finite-voltage
//! events. CCCS fanout has weighted current/impulse conservation. Voltage
//! impulses and impulsive CCVS controls still need a full descriptor transition.

use super::{AbortSignal, SimulationError, Value};
use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};
use crate::solver::{SolverOptions, StaticMatrix};

mod stamp;
pub(super) use stamp::{EventSample, EventStamp};
mod conservation;
mod flux;
use flux::FluxConservation;
mod rows;
use conservation::{CurrentConservation, EventCurrentControl, with_retained_values};
pub(super) use rows::EventBranchEquation;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
pub(super) mod circuit;
mod solve;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, SimulationError>;

fn error(message: impl Into<String>) -> SimulationError {
    SimulationError::Circuit(format!("charge event: {}", message.into()))
}

fn check_abort(abort: &dyn AbortSignal) -> Result<()> {
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(())
    }
}

fn sum(terms: impl Iterator<Item = (Value, Value)> + Clone) -> Result<Value> {
    let value = rspice_veriloga_runtime::arithmetic::sum_products(terms)
        .map_err(|_| error("unrepresentable equation sum"))?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(error("nonfinite equation sum"))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct EventVoltageControl {
    pub positive: usize,
    pub negative: usize,
    pub gain: Value,
}

// Descriptor plus sparse incidence and allocator headroom, in Value units.
const SOURCE_STORAGE_VALUES: usize = 16;
/// Relative rounding of an evaluated row per unit of `sum |J_ij x_j|`: one
/// ulp reading the state, one forming a junction voltage, one in the
/// exponential, with a factor of two to spare.
const STATE_RESOLUTION: Value = 8.0 * Value::EPSILON;

#[derive(Clone, Copy)]
pub(super) enum EventVoltageEquation {
    /// V(out) - gain * V(control) = value. Slope differentiates only the
    /// prescribed right-hand side; control-coordinate rates remain unknowns.
    Affine {
        value: Value,
        slope: Value,
        control: Option<EventVoltageControl>,
    },
    /// The physical sampler owns the complete nonlinear voltage residual,
    /// nodal Jacobian and explicit time partial in this source's branch row.
    Sampled,
}

#[derive(Clone, Copy)]
pub(super) struct EventVoltageSource {
    pub positive: usize,
    pub negative: usize,
    /// Zero-based coordinate in the original MNA solution.
    pub branch: usize,
    pub equation: EventVoltageEquation,
}

impl EventVoltageSource {
    fn affine(&self) -> Option<(Value, Value, Option<EventVoltageControl>)> {
        match self.equation {
            EventVoltageEquation::Affine {
                value,
                slope,
                control,
            } => Some((value, slope, control)),
            EventVoltageEquation::Sampled => None,
        }
    }

    fn valid(&self, nodes: usize) -> bool {
        self.affine().is_none_or(|(value, slope, control)| {
            value.is_finite()
                && slope.is_finite()
                && control.is_none_or(|control| {
                    control.positive <= nodes
                        && control.negative <= nodes
                        && control.gain.is_finite()
                })
        })
    }

    fn voltage_terms(&self) -> Option<impl Iterator<Item = (usize, Value)> + Clone> {
        let (_, _, control) = self.affine()?;
        Some(
            [(self.positive, 1.0), (self.negative, -1.0)]
                .into_iter()
                .chain(control.into_iter().flat_map(|control| {
                    [
                        (control.positive, -control.gain),
                        (control.negative, control.gain),
                    ]
                })),
        )
    }
}

#[derive(Clone)]
pub(super) struct EventOptions {
    pub limits: ResourceLimits,
    pub solver: SolverOptions,
    /// The actual transient numerical conductance on electrical nodal rows.
    pub nodal_gmin: Value,
    pub iterations: usize,
    pub backtracks: usize,
    pub voltage_tolerance: Value,
    pub current_tolerance: Value,
    pub charge_tolerance: Value,
    pub relative_tolerance: Value,
    /// What one event of the run computed and the next can use as it is.
    pub compiled: CompiledEventStructure,
}

/// The current-conservation basis a run's events last compiled and the
/// systems they last factored, shared by every copy of the run's
/// [`EventOptions`].
#[derive(Clone, Default)]
pub(super) struct CompiledEventStructure {
    basis: Arc<Mutex<Option<circuit::CompiledCurrentStructure>>>,
    factored: Arc<Mutex<VecDeque<FactoredSystem>>>,
}

/// An event's linear system with its factors.
struct FactoredSystem {
    entries: Vec<(usize, usize, Value)>,
    solver: SolverOptions,
    matrix: StaticMatrix,
}

/// An event solves its two sides and their rates.
const FACTORED_SYSTEMS: usize = 4;

impl CompiledEventStructure {
    fn reused(
        &self,
        matches: impl FnOnce(&circuit::CompiledCurrentStructure) -> bool,
    ) -> Option<Arc<CurrentConservation>> {
        let last = self.basis.lock().ok()?;
        last.as_ref()
            .filter(|last| matches(last))
            .map(|last| Arc::clone(&last.basis))
    }

    fn keep(&self, compiled: circuit::CompiledCurrentStructure) {
        if let Ok(mut last) = self.basis.lock() {
            *last = Some(compiled);
        }
    }

    /// Solves the system of these coefficients, on the factors an earlier
    /// event made of the very same ones if they are still held. Factors are
    /// a function of the coefficients, so the answer is a fresh solve's: a
    /// linear circuit's events differ only in their right-hand sides.
    fn solve(
        &self,
        size: usize,
        entries: Vec<(usize, usize, Value)>,
        solver: SolverOptions,
        rhs: &[Value],
    ) -> std::result::Result<Vec<Value>, crate::solver::SolverError> {
        let same = |held: &FactoredSystem| {
            held.solver == solver
                && held.matrix.nrows == size
                && held.entries.len() == entries.len()
                && held
                    .entries
                    .iter()
                    .zip(&entries)
                    .all(|(a, b)| (a.0, a.1, a.2.to_bits()) == (b.0, b.1, b.2.to_bits()))
        };
        let held = self.factored.lock().ok().and_then(|mut held| {
            let index = held.iter().position(same)?;
            held.remove(index)
        });
        let mut system = match held {
            Some(system) => system,
            None => FactoredSystem {
                matrix: StaticMatrix::from_triplets_with_options(size, size, &entries, solver)?,
                entries,
                solver,
            },
        };
        let solution = system.matrix.solve(rhs)?;
        if let Ok(mut held) = self.factored.lock() {
            held.truncate(FACTORED_SYSTEMS - 1);
            held.push_front(system);
        }
        Ok(solution)
    }
}

impl EventOptions {
    fn validate(&self) -> Result<()> {
        if !self.nodal_gmin.is_finite() || self.nodal_gmin < 0.0 {
            return Err(error("invalid transient nodal conditioning floor"));
        }
        if self.iterations == 0
            || self.backtracks == 0
            || ![
                self.voltage_tolerance,
                self.current_tolerance,
                self.charge_tolerance,
                self.relative_tolerance,
            ]
            .into_iter()
            .all(|value| value.is_finite() && value > 0.0)
        {
            return Err(error("invalid tolerances or iteration budgets"));
        }
        Ok(())
    }
}

/// The returned solution contains finite currents. Integrated current
/// impulses are separate coulomb values in the owning topology's branch order.
pub(super) struct ChargeEventState {
    pub solution: Vec<Value>,
    pub source_impulses: Vec<Value>,
    /// Rates resolved by the event operator. The finite-voltage kernel leaves
    /// ideal-source and capacitor branch-current derivatives unresolved.
    pub coordinate_rates: Vec<Option<Value>>,
}

/// Structural coupling of a prescribed, charge-free nodal current to the
/// jump constraints. This describes equations, not their regularity or a
/// license to discard propagated events. Ideal-source finite currents may
/// jump even when the forcing cancels from the jump equations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::engine::transient) enum CurrentJumpCoupling {
    Cancels,
    Present,
}

pub(super) struct ChargeEventTopology {
    nodes: usize,
    size: usize,
    sources: Vec<EventVoltageSource>,
    roots: Vec<usize>,
    groups: Vec<Vec<usize>>,
    source_columns: Vec<bool>,
    /// Voltage-source and capacitor branch slots used for impulse unknowns.
    impulse_branches: Vec<usize>,
    /// Capacitor KCL incidence and its branch identity I_C - d(C*V)/dt.
    /// Kept separate from the compiled CCCS/voltage-source incidence.
    capacitor_incidence: Vec<Vec<(usize, Value)>>,
    /// Sparse source incidence for nodal audits; scanning every source for
    /// every node would make validation quadratic on source-rich circuits.
    source_incidence: Arc<Vec<Vec<(usize, Value)>>>,
    weighted: Option<Arc<CurrentConservation>>,
    flux: Option<Arc<FluxConservation>>,
    branch_equations: Vec<EventBranchEquation>,
}

impl ChargeEventTopology {
    /// A current contributes +u and -u to its terminal KCL rows. Only
    /// ungrounded group sums retain F in the jump system; equal group roots
    /// cancel this incidence identically, including all its derivatives.
    /// No numerical zero, current magnitude or capacitance threshold enters
    /// this test. Different groups conservatively retain direct coupling.
    ///
    /// With unchanged source constraints and locally smooth, nonsingular
    /// jump/rate equations, cancellation lets a current discontinuity affect
    /// coordinate rates without changing nodal values. Singular systems and
    /// higher-index/unsupported descriptors need a separate analysis; the
    /// ordinary event solve still has to establish its local regularity.
    pub(in crate::engine::transient) fn current_jump_coupling(
        &self,
        positive: usize,
        negative: usize,
    ) -> Result<CurrentJumpCoupling> {
        if positive > self.nodes || negative > self.nodes {
            return Err(error("current event port outside the node population"));
        }
        // Equal charge components cancel in every weighted law. For other
        // components conservatively retain coupling; rounded coefficient
        // equality cannot certify an exact cancellation.
        let cancels = self.weighted.as_ref().map_or_else(
            || self.roots[positive] == self.roots[negative],
            |basis| {
                basis.charge_roots[positive] == basis.charge_roots[negative]
                    || basis.rows.iter().all(Vec::is_empty)
            },
        );
        Ok(if cancels {
            CurrentJumpCoupling::Cancels
        } else {
            CurrentJumpCoupling::Present
        })
    }

    pub(in crate::engine::transient) fn source_branches(
        &self,
    ) -> impl ExactSizeIterator<Item = usize> + '_ {
        self.impulse_branches.iter().copied()
    }

    pub(super) fn new(
        nodes: usize,
        size: usize,
        charge_ports: &[(usize, usize)],
        sources: Vec<EventVoltageSource>,
        branch_equations: Vec<EventBranchEquation>,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<Self> {
        check_abort(abort)?;
        options.validate()?;
        ResourceLimitError::ensure(
            ResourceKind::MatrixUnknowns,
            size,
            options.limits.max_matrix_unknowns,
        )?;
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            size.saturating_mul(64)
                .saturating_add(charge_ports.len().saturating_mul(2))
                .saturating_add(sources.len().saturating_mul(SOURCE_STORAGE_VALUES)),
            options.limits.max_result_values,
        )?;
        if size == 0
            || nodes > size
            || branch_equations.len() != size - nodes
            || !branch_equations.iter().all(|row| row.valid())
        {
            return Err(error("invalid dimensions, tolerances or iteration budgets"));
        }
        let mut source_columns = vec![false; size];
        let mut source_incidence = vec![Vec::new(); nodes];
        for (index, source) in sources.iter().enumerate() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            if source.positive > nodes
                || source.negative > nodes
                || source.branch < nodes
                || source.branch >= size
                || source_columns[source.branch]
                || branch_equations[source.branch - nodes]
                    .storage_tolerance()
                    .is_some()
                || !source.valid(nodes)
            {
                return Err(error("invalid or duplicate voltage-source descriptor"));
            }
            source_columns[source.branch] = true;
            for (node, sign) in [(source.positive, 1.0), (source.negative, -1.0)] {
                if node != 0 {
                    source_incidence[node - 1].push((source.branch, sign));
                }
            }
        }
        let mut impulse_branches: Vec<_> = sources.iter().map(|source| source.branch).collect();
        let mut capacitor_incidence = Vec::new();
        for (index, equation) in branch_equations.iter().enumerate() {
            let Some((positive, negative)) = equation.current_port() else {
                continue;
            };
            check_abort(abort)?;
            let branch = nodes + index;
            if positive > nodes || negative > nodes || source_columns[branch] {
                return Err(error("invalid or duplicate capacitor-current descriptor"));
            }
            if capacitor_incidence.is_empty() {
                capacitor_incidence.resize_with(size, Vec::new);
            }
            source_columns[branch] = true;
            impulse_branches.push(branch);
            for (node, sign) in [(positive, 1.0), (negative, -1.0)] {
                if node != 0 {
                    capacitor_incidence[node - 1].push((branch, sign));
                }
            }
            capacitor_incidence[branch].push((branch, 1.0));
        }
        let mut parents: Vec<_> = (0..=nodes).collect();
        fn root(parents: &mut [usize], mut node: usize) -> usize {
            while parents[node] != node {
                parents[node] = parents[parents[node]];
                node = parents[node];
            }
            node
        }
        let mut degree = vec![0usize; nodes + 1];
        for (index, (p, n)) in charge_ports
            .iter()
            .copied()
            .chain(
                sources
                    .iter()
                    .map(|source| (source.positive, source.negative)),
            )
            .enumerate()
        {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            if p > nodes || n > nodes {
                return Err(error("charge port outside the node population"));
            }
            if p != n {
                degree[p] += 1;
                degree[n] += 1;
            }
            let p = root(&mut parents, p);
            let n = root(&mut parents, n);
            parents[p.max(n)] = p.min(n);
        }
        let mut roots = Vec::with_capacity(nodes + 1);
        for node in 0..=nodes {
            if node % 64 == 0 {
                check_abort(abort)?;
            }
            roots.push(root(&mut parents, node));
        }
        // Replace the charge row at a component's most connected node by
        // its algebraic KCL sum. Keeping the peripheral rows avoids forming
        // a tiny storage mode as the difference of two large hub charges
        // (for example GP Q_BE and a much smaller Q_BC). This is a structural
        // choice of equivalent equations, not a capacitance cutoff. Ground
        // remains the representative of every grounded component.
        let mut representatives = roots.clone();
        for node in 1..=nodes {
            if node % 64 == 0 {
                check_abort(abort)?;
            }
            let component = roots[node];
            if component != 0 && degree[node] > degree[representatives[component]] {
                representatives[component] = node;
            }
        }
        for (index, component) in roots.iter_mut().enumerate() {
            if index % 64 == 0 {
                check_abort(abort)?;
            }
            *component = representatives[*component];
        }
        let mut groups = vec![Vec::new(); nodes + 1];
        for node in 1..=nodes {
            if node % 64 == 0 {
                check_abort(abort)?;
            }
            groups[roots[node]].push(node - 1);
        }
        Ok(Self {
            nodes,
            size,
            sources,
            roots,
            groups,
            source_columns,
            impulse_branches,
            capacitor_incidence,
            source_incidence: Arc::new(source_incidence),
            weighted: None,
            flux: None,
            branch_equations,
        })
    }

    fn is_group_row(&self, row: usize) -> bool {
        row < self.nodes
            && self.weighted.as_ref().map_or_else(
                || self.roots[row + 1] == row + 1,
                |basis| !basis.rows[row].is_empty(),
            )
    }

    fn storage_tolerance(&self, row: usize, options: &EventOptions) -> Option<Value> {
        if row < self.nodes {
            Some(options.charge_tolerance)
        } else {
            self.branch_equations[row - self.nodes].storage_tolerance()
        }
    }

    fn impulse_incidence(&self, row: usize) -> impl Iterator<Item = (usize, Value)> + Clone {
        self.source_incidence
            .get(row)
            .into_iter()
            .flatten()
            .chain(self.capacitor_incidence.get(row).into_iter().flatten())
            .copied()
    }

    fn physical_probe(&self, trial: &[Value]) -> Vec<Value> {
        let mut state = trial.to_vec();
        for &branch in &self.impulse_branches {
            state[branch] = 0.0;
        }
        state
    }

    fn validate_sample(&self, sample: &EventSample, abort: &dyn AbortSignal) -> Result<()> {
        sample.validate(self.size)?;
        for (index, stamp) in [&sample.f, &sample.q].into_iter().enumerate() {
            for (row, entries) in stamp.rows.iter().enumerate() {
                if row % 64 == 0 {
                    check_abort(abort)?;
                }
                if entries
                    .iter()
                    .any(|&(column, value)| self.source_columns[column] && value != 0.0)
                {
                    return Err(error(
                        "physical F/Q must exclude ideal-source branch-current dependencies",
                    ));
                }
                if index == 1
                    && row >= self.nodes
                    && self.branch_equations[row - self.nodes]
                        .storage_tolerance()
                        .is_none()
                    && (stamp.values[row] != 0.0
                        || sample.q_time[row] != 0.0
                        || entries.iter().any(|(_, value)| *value != 0.0))
                {
                    return Err(error(
                        "non-nodal storage has no prepared flux or charge equation",
                    ));
                }
            }
        }
        Ok(())
    }

    fn jump_equations(
        &self,
        trial: &[Value],
        incoming_q: &[Value],
        sample: &EventSample,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<Equations> {
        self.validate_sample(sample, abort)?;
        let mut equations = Equations::new(self.size, options);
        for (row, &old_charge) in incoming_q.iter().enumerate() {
            if row % 64 == 0 {
                check_abort(abort)?;
            }
            if self.is_group_row(row) {
                for (node, weight) in self.conservation_terms(row) {
                    equations.add_weighted_row(row, &sample.f, node, weight)?;
                }
                equations.absolute[row] = options.current_tolerance;
            } else if let Some(terms) = self.flux_constraint(row) {
                for &(source, weight) in terms {
                    check_abort(abort)?;
                    equations.add_weighted_row(row, &sample.f, source, weight)?;
                }
                equations.absolute[row] = sum(terms.iter().map(|&(source, weight)| {
                    (
                        self.branch_equations[source - self.nodes].rate_tolerance(),
                        weight.abs(),
                    )
                }))?;
            } else if let Some(tolerance) = self.storage_tolerance(row, options) {
                equations.add_row(row, &sample.q, row)?;
                equations.values[row] =
                    sum([(sample.q.values[row], 1.0), (old_charge, -1.0)].into_iter())?;
                equations.scales[row] = sample.q.scales[row].max(old_charge.abs());
                equations.absolute[row] = tolerance;
            } else {
                equations.add_row(row, &sample.f, row)?;
                equations.absolute[row] = self.branch_equations[row - self.nodes].jump_tolerance();
            }
        }
        for row in 0..self
            .source_incidence
            .len()
            .max(self.capacitor_incidence.len())
        {
            check_abort(abort)?;
            if !self.is_group_row(row) {
                for (branch, coefficient) in self.impulse_incidence(row) {
                    equations.add(row, branch, coefficient)?;
                    equations.add_value(row, sum([(trial[branch], coefficient)].into_iter())?)?;
                }
            }
        }
        for source in &self.sources {
            let Some((value, _, control)) = source.affine() else {
                // The sampler's nonlinear constraint and Jacobian already
                // occupy this row; never replace them with an affine proxy.
                equations.absolute[source.branch] = options.voltage_tolerance;
                continue;
            };
            equations.source_row(source, value, options.voltage_tolerance)?;
            equations.values[source.branch] = sum(source
                .voltage_terms()
                .into_iter()
                .flatten()
                .map(|(node, coefficient)| (voltage(trial, node), coefficient))
                .chain([(value, -1.0)]))?;
            if let Some(control) = control {
                let controlled = sum([
                    (voltage(trial, control.positive), control.gain),
                    (voltage(trial, control.negative), -control.gain),
                ]
                .into_iter())?;
                equations.scales[source.branch] =
                    equations.scales[source.branch].max(controlled.abs());
            }
        }
        Ok(equations)
    }

    fn rate_equations(
        &self,
        sample: &EventSample,
        options: &EventOptions,
        abort: &dyn AbortSignal,
    ) -> Result<Equations> {
        self.validate_sample(sample, abort)?;
        let mut equations = Equations::new(self.size, options);
        for row in 0..self.size {
            if row % 64 == 0 {
                check_abort(abort)?;
            }
            if self.is_group_row(row) {
                for (node, weight) in self.conservation_terms(row) {
                    equations.add_weighted_row(row, &sample.f, node, weight)?;
                }
                equations.values[row] = sum(self
                    .conservation_terms(row)
                    .map(|(node, weight)| (sample.f_time[node], weight)))?;
            } else if let Some(terms) = self.flux_constraint(row) {
                for &(source, weight) in terms {
                    check_abort(abort)?;
                    equations.add_weighted_row(row, &sample.f, source, weight)?;
                }
                // Differentiate the algebraic voltage constraint in rate
                // units. No timestep converts a voltage floor to this row.
                equations.values[row] = sum(terms
                    .iter()
                    .map(|&(source, weight)| (sample.f_time[source], weight)))?;
            } else if self.storage_tolerance(row, options).is_some() {
                equations.add_row(row, &sample.q, row)?;
                equations.values[row] =
                    sum([(sample.f.values[row], 1.0), (sample.q_time[row], 1.0)].into_iter())?;
                equations.absolute[row] = if row < self.nodes {
                    options.current_tolerance
                } else {
                    self.branch_equations[row - self.nodes].rate_tolerance()
                };
            } else {
                equations.add_row(row, &sample.f, row)?;
                equations.values[row] = sample.f_time[row];
            }
        }
        for row in 0..self
            .source_incidence
            .len()
            .max(self.capacitor_incidence.len())
        {
            check_abort(abort)?;
            if !self.is_group_row(row) {
                for (branch, coefficient) in self.impulse_incidence(row) {
                    equations.add(row, branch, coefficient)?;
                }
            }
        }
        for source in &self.sources {
            // A differentiated constraint has units per second; its audit
            // uses componentwise relative backward error, not volt/amp floors.
            if let Some((_, slope, _)) = source.affine() {
                equations.source_row(source, slope, 0.0)?;
                equations.values[source.branch] = -slope;
            } else {
                equations.absolute[source.branch] = 0.0;
            }
        }
        Ok(equations)
    }
}

/// The residual that rounding `state` alone can leave in a row with these
/// Jacobian entries: [`STATE_RESOLUTION`] times `sum |J_ij x_j|`.
fn state_resolution(entries: &[(usize, Value)], state: &[Value]) -> Value {
    STATE_RESOLUTION
        * entries
            .iter()
            .map(|&(column, value)| (value * state[column]).abs())
            .sum::<Value>()
}

fn voltage(state: &[Value], node: usize) -> Value {
    if node == 0 { 0.0 } else { state[node - 1] }
}

struct Equations {
    rows: Vec<Vec<(usize, Value)>>,
    values: Vec<Value>,
    scales: Vec<Value>,
    absolute: Vec<Value>,
    terms: usize,
    limit: usize,
}

impl Equations {
    fn new(size: usize, options: &EventOptions) -> Self {
        Self {
            rows: vec![Vec::new(); size],
            values: vec![0.0; size],
            scales: vec![0.0; size],
            absolute: vec![0.0; size],
            terms: 0,
            limit: options
                .limits
                .max_result_values
                .saturating_sub(size.saturating_mul(64))
                / 256,
        }
    }
    fn add(&mut self, row: usize, column: usize, value: Value) -> Result<()> {
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            self.terms.saturating_add(1).saturating_mul(256),
            self.limit.saturating_mul(256),
        )?;
        self.rows[row].push((column, value));
        self.terms += 1;
        Ok(())
    }
    fn add_value(&mut self, row: usize, value: Value) -> Result<()> {
        self.values[row] = sum([(self.values[row], 1.0), (value, 1.0)].into_iter())?;
        self.scales[row] = self.scales[row].max(value.abs());
        Ok(())
    }
    fn add_row(&mut self, row: usize, stamp: &EventStamp, source: usize) -> Result<()> {
        self.add_value(row, stamp.values[source])?;
        self.scales[row] = self.scales[row].max(stamp.scales[source]);
        for &(column, value) in &stamp.rows[source] {
            self.add(row, column, value)?;
        }
        Ok(())
    }
    fn add_weighted_row(
        &mut self,
        row: usize,
        stamp: &EventStamp,
        source: usize,
        weight: Value,
    ) -> Result<()> {
        if weight == 1.0 {
            return self.add_row(row, stamp, source);
        }
        self.add_value(row, sum([(stamp.values[source], weight)].into_iter())?)?;
        self.scales[row] =
            self.scales[row].max(sum([(stamp.scales[source], weight.abs())].into_iter())?);
        for &(column, value) in &stamp.rows[source] {
            self.add(row, column, sum([(value, weight)].into_iter())?)?;
        }
        Ok(())
    }
    fn source_row(
        &mut self,
        source: &EventVoltageSource,
        value: Value,
        tolerance: Value,
    ) -> Result<()> {
        let row = source.branch;
        self.terms -= self.rows[row].len();
        self.rows[row].clear();
        let terms = source
            .voltage_terms()
            .ok_or_else(|| error("nonlinear voltage equation has no affine source row"))?;
        for (node, coefficient) in terms {
            if node != 0 {
                self.add(row, node - 1, coefficient)?;
            }
        }
        self.scales[row] = value.abs();
        self.absolute[row] = tolerance;
        Ok(())
    }
    fn solve(&self, options: &EventOptions, abort: &dyn AbortSignal) -> Result<Vec<Value>> {
        check_abort(abort)?;
        let entries: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .flat_map(|(row, entries)| {
                entries
                    .iter()
                    .map(move |&(column, value)| (row, column, value))
            })
            .collect();
        let rhs: Vec<_> = self.values.iter().map(|value| -value).collect();
        let result = options
            .compiled
            .solve(self.values.len(), entries, options.solver, &rhs)
            .map_err(SimulationError::Solver)?;
        check_abort(abort)?;
        Ok(result)
    }
    /// The largest residual scaled by its row's tolerance.
    ///
    /// Given the `rounded` state another solver produced, a row also
    /// tolerates the residual that rounding it alone leaves: an evaluation
    /// reads each coordinate to an ulp, so a row cannot balance below about
    /// `EPSILON * sum |J_ij x_j|`. That floor is far below every tolerance
    /// until a junction runs far forward: a BJT with 6 V across its
    /// base-emitter junction carries 1e84 A, its collector row's Jacobian
    /// times the state is 1.3e87, and the operating point that ngspice-46
    /// and this engine both solve leaves 1.5e71 A in that row. A state this
    /// solve iterates itself keeps the strict test.
    fn norm(&self, options: &EventOptions, rounded: Option<&[Value]>) -> Result<Value> {
        let mut norm: Value = 0.0;
        for row in 0..self.values.len() {
            let denominator = self.absolute[row]
                + options.relative_tolerance * self.scales[row]
                + rounded.map_or(0.0, |state| state_resolution(&self.rows[row], state));
            if !denominator.is_finite() || !self.values[row].is_finite() {
                return Err(error("nonfinite residual scale"));
            }
            let value = if denominator == 0.0 {
                if self.values[row] == 0.0 {
                    0.0
                } else {
                    Value::INFINITY
                }
            } else {
                self.values[row].abs() / denominator
            };
            norm = norm.max(value);
        }
        Ok(norm)
    }
}
