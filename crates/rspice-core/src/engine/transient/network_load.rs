//! The transient load of a network of resistors, capacitors, sources and
//! diodes.
//!
//! One Newton iterate asks a diode for its linearization, the current it
//! really carries, whether it has settled, and its charge: for the matrix, the
//! residual, the truncation error and the accepted history. [`NetworkLoad`]
//! evaluates every diode once per iterate and answers all of them from the
//! result, as [`Bsim4TransientLoad`] does for a circuit of transistors.
//!
//! The residual is the sum of the currents of the devices, each taken from
//! the voltages across that device. It is not recovered from the assembled
//! system, whose companion terms are far larger than the currents at a small
//! step.

use super::bsim4_load::{Balance, LEAVES, ROUNDING_IN_DOUBT, flatten};
use super::*;
use crate::NodeId;
use crate::circuit::{CircuitData, TwoTerminalStamp};
use crate::device::{NonlinearConvergenceCriteria, NonlinearDevice};
use crate::solver::StaticMatrix;

/// A diode at an iterate. Its conductances are those of the matrix entries,
/// taken where its Newton limiter put it.
#[derive(Clone, Copy, Default)]
pub(super) struct Junction {
    pub(super) voltage: Value,
    conductance: Value,
    charge_conductance: Value,
    pub(super) charge: Value,
    pub(super) charge_current: Value,
}

/// Where a diode is connected, and the matrix offsets of its anode's and its
/// cathode's rows against either column.
#[derive(Clone, Copy)]
struct JunctionPlace {
    anode: NodeId,
    cathode: NodeId,
    offsets: [Option<u32>; 4],
}

/// Matrix values with the rounding remainder of each. A 1 mOhm link's 1000 S
/// diagonal rounds away the picosiemens beside it, and a solve refined against
/// the rounded sums alone settles on a circuit the stamps do not describe.
#[derive(Clone)]
struct ExactValues {
    values: Vec<Value>,
    remainders: Vec<Value>,
}

/// Rows of `(column, value)` pairs, whose values add up exactly.
struct SparseRows {
    start: Vec<u32>,
    entries: Vec<(u32, Value)>,
}

/// The load of one transient. See the module's documentation.
pub(super) struct NetworkLoad {
    /// The constant stamps that are not resistors.
    fixed: SparseRows,
    fixed_values: ExactValues,
    fixed_rhs: Vec<Value>,
    /// The stored columns and offsets of each matrix row.
    layout_start: Vec<u32>,
    layout: Vec<(u32, u32)>,
    /// The currents summed in each row: resistors, then capacitors, then
    /// diodes.
    term_start: Vec<u32>,
    terms: Vec<u32>,
    junction_places: Vec<JunctionPlace>,
    /// The branch the first diode's current is kept at.
    first_junction: usize,

    // The attempted step.
    coeff: CompanionCoefficients,
    dt: Value,
    source_voltages: Vec<Value>,
    sources: Vec<Value>,
    /// The matrix without the diodes, and the capacitor gain it holds.
    base: ExactValues,
    base_gain: Option<Value>,

    // The last evaluation.
    solution: Vec<Value>,
    evaluated: bool,
    currents: Vec<Value>,
    junctions: Vec<Junction>,
    junctions_converged: bool,
    /// Whether the diodes' conductances and currents are the limiter's.
    junctions_limited: bool,
    /// The residual `b - A*x` at `solution`, once formed.
    residual: Vec<Value>,
    residual_formed: bool,
}

/// `sum` and `value` added, with the rounding remainder (Knuth's TwoSum).
#[inline]
fn two_sum(sum: Value, value: Value) -> (Value, Value) {
    let total = sum + value;
    let virtual_addend = total - sum;
    (
        total,
        (sum - (total - virtual_addend)) + (value - virtual_addend),
    )
}

#[inline]
fn at(solution: &[Value], node: NodeId) -> Value {
    if node == 0 { 0.0 } else { solution[node - 1] }
}

impl NetworkLoad {
    /// The load of `circuit`'s transient, or None where another must serve
    /// it. `matrix` and `rhs` are scratch.
    pub(super) fn new(
        engine: &Engine,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        baseline_diag_gmin: Value,
    ) -> Option<Self> {
        let resistors = &circuit.resistors;
        let diodes = &circuit.diodes.devices;
        let first_junction = resistors.stamps.len() + circuit.capacitors.stamps.len();
        let branches = first_junction + diodes.len();
        if engine.config.spice_dialect == SpiceDialect::Xyce
            || !circuit.has_diode_network_transient_load()
            || matrix.values_mut().len().max(branches) >= LEAVES as usize
        {
            return None;
        }

        rhs.fill(0.0);
        let gmin = baseline_diag_gmin.max(0.0);
        let (values, remainders) = matrix.stamped_exactly(|matrix| {
            Engine::stamp_nodal_gmin_stage(circuit, matrix, gmin, baseline_diag_gmin);
            circuit.stamp_transient_linear_without_resistors_direct(matrix, rhs);
        });
        let size = rhs.len();
        let stored: Vec<_> = matrix.stored_entries().collect();
        let fixed = SparseRows::of(size, &stored, &remainders);
        let mut fixed_values = ExactValues { values, remainders };
        for (stamp, &conductance) in resistors.stamps.iter().zip(&resistors.conductances) {
            fixed_values.add_two_terminal(stamp, conductance);
        }

        let mut layout_rows = vec![Vec::new(); size];
        for (offset, &(row, column, _)) in stored.iter().enumerate() {
            layout_rows[row].push((column as u32, offset as u32));
        }
        let (layout_start, layout) = flatten(layout_rows);

        let mut row_terms = vec![Vec::new(); size];
        let stamps = [&resistors.stamps, &circuit.capacitors.stamps];
        let ends = stamps.into_iter().flatten();
        let ends = ends.map(|stamp| (stamp.pp.row, stamp.nn.row));
        let junction_ends = diodes.iter().map(|d| (d.node_anode, d.node_cathode));
        for (branch, (positive, negative)) in ends.chain(junction_ends).enumerate() {
            if positive == negative {
                continue;
            }
            if positive > 0 {
                row_terms[positive - 1].push(branch as u32 | LEAVES);
            }
            if negative > 0 {
                row_terms[negative - 1].push(branch as u32);
            }
        }
        let (term_start, terms) = flatten(row_terms);

        let offset = |row: NodeId, column: NodeId| {
            (row > 0 && column > 0)
                .then(|| matrix.get_index(row - 1, column - 1))
                .flatten()
                .map(|index| index.0 as u32)
        };
        let junction_places = diodes
            .iter()
            .map(|diode| (diode.node_anode, diode.node_cathode))
            .map(|(anode, cathode)| JunctionPlace {
                anode,
                cathode,
                offsets: [
                    offset(anode, anode),
                    offset(anode, cathode),
                    offset(cathode, anode),
                    offset(cathode, cathode),
                ],
            })
            .collect();
        Some(Self {
            fixed,
            base: fixed_values.clone(),
            fixed_values,
            fixed_rhs: rhs.to_vec(),
            layout_start,
            layout,
            term_start,
            terms,
            junction_places,
            first_junction,
            coeff: CompanionCoefficients::backward_euler(),
            dt: 0.0,
            source_voltages: Vec::with_capacity(circuit.voltage_sources.len()),
            sources: vec![0.0; size],
            base_gain: None,
            solution: Vec::with_capacity(size),
            evaluated: false,
            currents: vec![0.0; branches],
            junctions: vec![Junction::default(); diodes.len()],
            junctions_converged: false,
            junctions_limited: false,
            residual: vec![0.0; size],
            residual_formed: false,
        })
    }

    /// Take up an attempted step of `dt` to `time`.
    pub(super) fn begin_attempt(
        &mut self,
        circuit: &CircuitData,
        time: Value,
        dt: Value,
        coeff: &CompanionCoefficients,
        source_time_side: SourceTimeSide,
    ) {
        self.evaluated = false;
        self.residual_formed = false;
        (self.coeff, self.dt) = (*coeff, dt);

        let num_nodes = circuit.num_nodes();
        self.sources.copy_from_slice(&self.fixed_rhs);
        circuit.voltage_sources.update_transient_rhs_on_side(
            &mut self.sources,
            time,
            |br_ordinal| num_nodes + br_ordinal,
            source_time_side,
        );
        self.source_voltages.clear();
        self.source_voltages.extend(
            (circuit.voltage_sources.branch_indices.iter())
                .map(|&ordinal| self.sources[num_nodes + ordinal - 1]),
        );
        circuit.current_sources.stamp_transient_rhs_on_side(
            &mut self.sources,
            time,
            source_time_side,
        );
        circuit.stamp_transient_injections(&mut self.sources, time);

        let gain = coeff.capacitor_geq(1.0, dt);
        if self.base_gain.replace(gain) == Some(gain) {
            return;
        }
        self.base.copy_from(&self.fixed_values);
        let capacitors = &circuit.capacitors;
        for (stamp, &capacitance) in capacitors.stamps.iter().zip(&capacitors.capacitances) {
            self.base
                .add_two_terminal(stamp, coeff.capacitor_geq(capacitance, dt));
        }
    }

    /// The voltage of every independent voltage source at the attempted time.
    pub(super) fn source_voltages(&self) -> &[Value] {
        &self.source_voltages
    }

    /// Whether the last evaluation was of `solution` in this attempt.
    fn holds(&self, solution: &[Value]) -> bool {
        self.evaluated && self.solution == solution
    }

    /// Move every diode to `solution` and take its current and charge, and
    /// the current of every other branch, there.
    pub(super) fn evaluate(
        &mut self,
        circuit: &mut CircuitData,
        history: &DiodeTransientHistory,
        criteria: NonlinearConvergenceCriteria,
        solution: &[Value],
    ) {
        let clock = circuit.device_evaluation_started();
        self.solution.clear();
        self.solution.extend_from_slice(solution);
        self.residual_formed = false;
        self.evaluated = true;

        let (branches, through_junctions) = self.currents.split_at_mut(self.first_junction);
        let resistors = &circuit.resistors;
        let (through_resistors, through_capacitors) = branches.split_at_mut(resistors.stamps.len());
        for ((current, stamp), conductance) in (through_resistors.iter_mut())
            .zip(&resistors.stamps)
            .zip(&resistors.conductances)
        {
            *current = conductance * (at(solution, stamp.pp.row) - at(solution, stamp.nn.row));
        }
        let capacitors = &circuit.capacitors;
        for (index, (current, stamp)) in (through_capacitors.iter_mut())
            .zip(&capacitors.stamps)
            .enumerate()
        {
            *current = self.coeff.capacitor_current(
                capacitors.capacitances[index],
                self.dt,
                at(solution, stamp.pp.row) - at(solution, stamp.nn.row),
                capacitors.v_prev[index],
                capacitors.v_prev_prev[index],
                capacitors.i_prev[index],
            );
        }

        self.junctions_converged = true;
        self.junctions_limited = false;
        for (index, ((diode, junction), through)) in (circuit.diodes.devices.iter_mut())
            .zip(&mut self.junctions)
            .zip(through_junctions)
            .enumerate()
        {
            diode.update(solution);
            // Judged against the linearization that led here, before another
            // replaces it.
            self.junctions_converged &= diode.is_converged(criteria);
            let voltage = diode.terminal_voltage(solution);
            let (current, conductance) = diode.candidate_stamped_current_and_conductance(voltage);
            *junction = Junction {
                voltage,
                conductance,
                ..Junction::default()
            };
            if diode.has_charge_storage() {
                let (charge, capacitance) =
                    diode.charge_and_capacitance_beside(voltage, || (current, conductance));
                (
                    junction.charge_conductance,
                    _,
                    junction.charge,
                    junction.charge_current,
                ) = nonlinear_charge_companion_terms(
                    &self.coeff,
                    self.dt,
                    capacitance,
                    voltage,
                    charge,
                    history.branch(index),
                );
            }
            *through = current + junction.charge_current;
        }
        circuit.add_device_evaluation(clock);
    }

    /// Whether every diode had settled at the last evaluated iterate.
    pub(super) fn devices_converged(&self) -> bool {
        self.junctions_converged
    }

    /// Assemble the Newton system at `solution`: the Jacobian into `matrix`
    /// and the residual `b - A*x` into `correction`.
    pub(super) fn assemble(
        &mut self,
        circuit: &mut CircuitData,
        history: &DiodeTransientHistory,
        criteria: NonlinearConvergenceCriteria,
        solution: &[Value],
        matrix: &mut StaticMatrix,
        correction: &mut Vec<Value>,
    ) {
        if !self.holds(solution) {
            self.evaluate(circuit, history, criteria, solution);
        }
        self.linearize_junctions(circuit);
        if !self.residual_formed {
            self.form_residual(|_| Value::INFINITY, 0.0, 0.0);
        }
        correction.clear();
        correction.extend_from_slice(&self.residual);
        self.form_matrix(matrix);
    }

    /// Take the linearization of every diode, which its limiter may hold away
    /// from the evaluated iterate.
    fn linearize_junctions(&mut self, circuit: &CircuitData) {
        let currents = &mut self.currents[self.first_junction..];
        for ((diode, junction), through) in (circuit.diodes.devices.iter())
            .zip(&mut self.junctions)
            .zip(currents)
        {
            let voltage = junction.voltage;
            let (at, current, conductance) = diode.limited_linearization(voltage);
            if at.to_bits() != voltage.to_bits() {
                self.junctions_limited = true;
                junction.conductance = conductance;
                *through = current + conductance * (voltage - at) + junction.charge_current;
            }
        }
        if self.junctions_limited {
            self.residual_formed = false;
        }
    }

    fn form_matrix(&self, matrix: &mut StaticMatrix) {
        let (values, remainders) = matrix.values_and_remainders_mut();
        values.copy_from_slice(&self.base.values);
        if let Some(remainders) = remainders {
            remainders.copy_from_slice(&self.base.remainders);
            self.for_each_junction_entry(|offset, value| {
                let (sum, remainder) = two_sum(values[offset], value);
                values[offset] = sum;
                remainders[offset] += remainder;
            });
        } else {
            self.for_each_junction_entry(|offset, value| values[offset] += value);
        }
    }

    /// Every diode's matrix entries, as `add(offset, value)`.
    #[inline]
    fn for_each_junction_entry(&self, mut add: impl FnMut(usize, Value)) {
        for (place, junction) in self.junction_places.iter().zip(&self.junctions) {
            if place.anode == place.cathode {
                continue;
            }
            for conductance in [junction.charge_conductance, junction.conductance] {
                let entries = [conductance, -conductance, -conductance, conductance];
                for (offset, value) in place.offsets.into_iter().zip(entries) {
                    if let Some(offset) = offset {
                        add(offset as usize, value);
                    }
                }
            }
        }
    }

    /// Sum the residual of every row at the evaluated iterate and judge the
    /// worst: each is to be within `abstol(row)` plus `reltol` of the row's
    /// own currents, the scale the assembled system would give it, and is
    /// left open while `rounding` of its products could account for the rest.
    fn form_residual(
        &mut self,
        abstol: impl Fn(usize) -> Value,
        reltol: Value,
        rounding: Value,
    ) -> Balance {
        let mut residual = std::mem::take(&mut self.residual);
        let mut balance = Balance::Within;
        for (row, residual) in residual.iter_mut().enumerate() {
            let own = self.term_start[row] as usize..self.term_start[row + 1] as usize;
            let own = &self.terms[own];
            let mut sum = self
                .fixed
                .subtracted_from(self.sources[row], row, &self.solution);
            for &term in own {
                let current = self.currents[(term & !LEAVES) as usize];
                sum += if term & LEAVES == 0 {
                    current
                } else {
                    -current
                };
            }
            *residual = sum;
            let abstol = abstol(row);
            if sum.abs() <= abstol {
                continue;
            }
            let (product, gross) = self.assembled_products(row, own);
            let scale = product.abs().max((product + sum).abs());
            let tolerance = abstol + reltol * scale;
            let found = if sum.abs() <= tolerance {
                Balance::Within
            } else if sum.abs() > tolerance + rounding * gross {
                Balance::Outside
            } else {
                Balance::Open
            };
            balance = balance.max(found);
        }
        self.residual = residual;
        self.residual_formed = true;
        balance
    }

    /// The sum of a row's matrix entries times the solution, and of the
    /// magnitudes of those products. `own` are the currents the row sums.
    fn assembled_products(&self, row: usize, own: &[u32]) -> (Value, Value) {
        let solution = &self.solution;
        let (mut product, mut gross) = (0.0, 0.0);
        let stored = self.layout_start[row] as usize..self.layout_start[row + 1] as usize;
        for &(column, offset) in &self.layout[stored] {
            let term: Value = self.base.values[offset as usize] * solution[column as usize];
            product += term;
            gross += term.abs();
        }
        for &term in own {
            let Some(index) = ((term & !LEAVES) as usize).checked_sub(self.first_junction) else {
                continue;
            };
            let (place, junction) = (&self.junction_places[index], &self.junctions[index]);
            let conductance = junction.conductance + junction.charge_conductance;
            let anode = conductance * at(solution, place.anode);
            let cathode = conductance * at(solution, place.cathode);
            product += if term & LEAVES == 0 {
                cathode - anode
            } else {
                anode - cathode
            };
            gross += anode.abs() + cathode.abs();
        }
        (product, gross)
    }

    /// The accuracy test of an accepted step: whether the true currents at
    /// the evaluated iterate balance in every row to within the row's
    /// tolerance.
    pub(super) fn balance(&mut self, engine: &Engine, circuit: &CircuitData) -> Balance {
        debug_assert!(self.evaluated && !self.junctions_limited);
        let nodes = circuit.num_nodes();
        let (current, voltage) = (engine.current_abstol(), engine.voltage_abstol());
        let abstol = |row| if row < nodes { current } else { voltage };
        self.form_residual(abstol, engine.residual_reltol(), ROUNDING_IN_DOUBT)
    }

    /// [`Self::balance`] at `solution`, the evaluated iterate. The general
    /// assembly judges what that one leaves open: a row whose imbalance may be
    /// rounding alone.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn residual_converged(
        &mut self,
        engine: &Engine,
        circuit: &mut CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        correction: &mut Vec<Value>,
        solution: &[Value],
        time: Value,
        ctx: &residual::TransientSystemContext<'_>,
    ) -> Result<bool, SimulationError> {
        if solution.iter().any(|value| !value.is_finite()) {
            return Ok(false);
        }
        debug_assert!(self.holds(solution));
        match self.balance(engine, circuit) {
            Balance::Within => return Ok(true),
            Balance::Outside => return Ok(false),
            Balance::Open => {}
        }
        engine.stamp_transient_system_with_generated_mode(
            circuit,
            matrix,
            rhs,
            solution,
            time,
            self.dt,
            ctx,
            &mut [],
            false,
            residual::CoreEvaluation::ReuseCandidate,
            0.0,
            crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
            Some(correction),
        )?;
        Ok(engine.transient_direct_residual_converged(circuit, matrix, solution, rhs, correction))
    }

    /// Every diode at `solution` after a step of `dt`, or None where the last
    /// evaluation was of another iterate.
    pub(super) fn junctions_at(&self, solution: &[Value], dt: Value) -> Option<&[Junction]> {
        (self.dt == dt && self.holds(solution)).then_some(self.junctions.as_slice())
    }

    /// [`Engine::diode_ngspice_truncation_limit`] at `solution`, from the
    /// charges of the last evaluation; None where they are of another iterate.
    pub(super) fn diode_truncation_limit(
        &self,
        solution: &[Value],
        step: TruncationStep,
        history: &DiodeTransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Option<Value>> {
        let junctions = self.junctions_at(solution, step.dt)?.iter();
        let charges = junctions.map(|junction| (junction.charge, junction.charge_current));
        Some(Engine::diode_charge_truncation_limit(
            charges, step, history, tolerances,
        ))
    }
}

impl ExactValues {
    fn copy_from(&mut self, other: &Self) {
        self.values.copy_from_slice(&other.values);
        self.remainders.copy_from_slice(&other.remainders);
    }

    /// Add a conductance between the two nodes of `stamp`.
    #[inline]
    fn add_two_terminal(&mut self, stamp: &TwoTerminalStamp, conductance: Value) {
        if stamp.pp.row == stamp.nn.row {
            return;
        }
        for (index, value) in [
            (stamp.csc_pp, conductance),
            (stamp.csc_pn, -conductance),
            (stamp.csc_np, -conductance),
            (stamp.csc_nn, conductance),
        ] {
            if let Some(index) = index {
                let (sum, remainder) = two_sum(self.values[index.0], value);
                self.values[index.0] = sum;
                self.remainders[index.0] += remainder;
            }
        }
    }
}

impl SparseRows {
    /// The nonzero `stored` entries. An entry with a rounding remainder is
    /// followed by the remainder at the same place.
    fn of(size: usize, stored: &[(usize, usize, Value)], remainders: &[Value]) -> Self {
        let mut rows = vec![Vec::new(); size];
        for (&(row, column, value), &remainder) in stored.iter().zip(remainders) {
            for part in [value, remainder] {
                if part != 0.0 {
                    rows[row].push((column as u32, part));
                }
            }
        }
        let (start, entries) = flatten(rows);
        Self { start, entries }
    }

    /// `value` less the products of `row` and `solution`, rounded once. The
    /// two large products of a high gain that all but cancel leave the
    /// difference they really have.
    #[inline]
    fn subtracted_from(&self, value: Value, row: usize, solution: &[Value]) -> Value {
        let (mut sum, mut tail) = (value, 0.0);
        let entries = self.start[row] as usize..self.start[row + 1] as usize;
        for &(column, factor) in &self.entries[entries] {
            let product = -(factor * solution[column as usize]);
            let (total, remainder) = two_sum(sum, product);
            sum = total;
            tail += remainder;
            // An incidence of one multiplies exactly.
            if factor.abs() != 1.0 {
                tail += (-factor).mul_add(solution[column as usize], -product);
            }
        }
        sum + tail
    }
}

#[cfg(test)]
mod tests {
    use super::residual::{CoreEvaluation, TransientSystemContext};
    use super::*;
    use crate::Netlist;
    use crate::device::veriloga_builtins::GeneratedEvaluationMode;

    /// Diodes that store charge and break down, a link whose conductance
    /// rounds theirs away, and controlled sources.
    const DIODE_NETWORK: &str = "\
Diode network
Vdd supply 0 5
Vin in 0 PULSE(0 1.2 20p 30p 30p 300p 700p)
Ib out 0 10u
R1 supply out 2k
R2 in out 5k
Rlink out far 1m
C1 out 0 2p
C2 far in 1p
D1 out 0 junction
D2 in out junction
D3 0 far zener
E1 amp 0 out in 100k
Rl amp 0 1k
G1 0 far in out 1m
.model junction D IS=1e-14 N=1.05 RS=2 CJO=0.3p M=0.4 VJ=0.8 TT=20p
.model zener D IS=1e-14 BV=3 CJO=1p
.end
";

    /// The load's matrix and residuals are the general assembly's to within
    /// the rounding of their sums, also where a device is linearized away
    /// from an iterate too far to follow in one move.
    #[test]
    fn the_load_assembles_the_general_system() {
        let netlist = Netlist::parse(DIODE_NETWORK).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let settled = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let gmin = engine.config.convergence_config.gmin_target.max(0.0);
        let mut load = NetworkLoad::new(&engine, &circuit, &mut matrix, &mut rhs, gmin).unwrap();

        let tline_dc_refs = Engine::initialize_tline_history(&mut circuit, &settled, 0.0);
        let coupled_tline_refs =
            Engine::initialize_coupled_tline_history(&mut circuit, &settled, 0.0);
        let seed = ReactiveHistorySeed::SolvedBias;
        let (dt, time) = (2e-12, 41e-12);
        let coeff = CompanionCoefficients::trapezoidal();
        let diode_history = Engine::initialize_diode_history(&circuit, &settled, seed);
        let ctx = TransientSystemContext {
            #[cfg(feature = "veriloga")]
            abort: &crate::abort_signal::NoAbort,
            bjt_phase: Default::default(),
            source_time_side: SourceTimeSide::Published,
            coeff: &coeff,
            xyce_one_step: false,
            xyce_one_step_order2: false,
            xyce_static_history: None,
            bsim4_trnqs_coeff: &coeff,
            bjt_history: &Engine::initialize_bjt_history(&circuit, &settled, seed).unwrap(),
            jfet_history: &Engine::initialize_jfet_history(&circuit, &settled, seed),
            diode_history: &diode_history,
            mosfet_history: &Engine::initialize_mosfet_history(&circuit, &settled, seed),
            mosfet_companion_slots: &Engine::link_mosfet_companion_slots(&circuit, &matrix),
            vdmos_history: &Engine::initialize_vdmos_history(&circuit, &settled),
            vdmos_companion_slots: &Engine::link_vdmos_companion_slots(&circuit, &matrix),
            b3soi_history: &Engine::initialize_b3soi_history(&circuit, &settled),
            b3soi_zero_first_transient_charge_derivative: false,
            bsim3_history: &Engine::initialize_bsim3_history(&circuit, &settled),
            bsim4_history: &Engine::initialize_bsim4_history(&circuit, &settled),
            suppress_gate_charge: false,
            baseline_diag_gmin: gmin,
            tline_dc_refs: &tline_dc_refs,
            coupled_tline_refs: &coupled_tline_refs,
            analysis_initial_step: false,
            analysis_final_step: false,
        };
        let side = ctx.source_time_side;
        load.begin_attempt(&circuit, time, dt, &coeff, side);

        let criteria = engine.transient_device_convergence_criteria();
        let mut limited = false;
        for reach in [0.0, 1e-3, 1.5, -1.5] {
            let mut iterate = settled.clone();
            for (index, value) in iterate.iter_mut().enumerate() {
                *value += reach * [1.0, -0.5, 0.25][index % 3];
            }
            let mut general = circuit.clone();
            engine
                .update_transient_nonlinear_devices(&mut general, &Default::default(), &iterate)
                .expect("devices follow");
            let converged = general.nonlinear_converged(criteria);
            let mut assemble = |mode, matrix: &mut StaticMatrix| {
                let mut correction = Vec::new();
                engine
                    .stamp_transient_system_with_generated_mode(
                        &mut general,
                        matrix,
                        &mut rhs,
                        &iterate,
                        time,
                        dt,
                        &ctx,
                        &mut Vec::new(),
                        false,
                        CoreEvaluation::ReuseCandidate,
                        0.0,
                        mode,
                        Some(&mut correction),
                    )
                    .expect("general assembly");
                let entries: Vec<_> = matrix.stored_entries().collect();
                let mut gross: Vec<Value> = rhs.iter().map(|value| value.abs()).collect();
                for &(row, column, value) in &entries {
                    gross[row] += (value * iterate[column]).abs();
                }
                (entries, correction, gross)
            };
            // Neither sum has a hundred terms, and none is larger than the
            // row's own scale.
            let rounding = 128.0 * Value::EPSILON;
            let same_residual = |expected: &[Value], own: &[Value], gross: &[Value]| {
                for (row, (value, own)) in expected.iter().zip(own).enumerate() {
                    assert!(
                        (value - own).abs() <= rounding * gross[row],
                        "reach {reach}, residual {row}: {own:e} for {value:e} of {:e}",
                        gross[row]
                    );
                }
            };

            let mut fused = circuit.clone();
            load.evaluate(&mut fused, &diode_history, criteria, &iterate);
            assert_eq!(load.devices_converged(), converged);
            let (_, expected, gross) = assemble(GeneratedEvaluationMode::StaticProbe, &mut matrix);
            load.form_residual(|_| Value::INFINITY, 0.0, 0.0);
            same_residual(&expected, &load.residual, &gross);

            let (entries, expected, gross) =
                assemble(GeneratedEvaluationMode::NewtonLimited, &mut matrix);
            let mut residual = Vec::new();
            load.assemble(
                &mut fused,
                &diode_history,
                criteria,
                &iterate,
                &mut matrix,
                &mut residual,
            );
            limited |= load.junctions_limited;
            let mut largest = vec![0.0; gross.len()];
            for &(row, _, value) in &entries {
                largest[row] = Value::max(largest[row], value.abs());
            }
            for ((row, column, value), (_, _, own)) in
                entries.into_iter().zip(matrix.stored_entries())
            {
                assert!(
                    (value - own).abs() <= rounding * largest[row],
                    "reach {reach}, matrix ({row}, {column}): {own:e} for {value:e}"
                );
            }
            same_residual(&expected, &residual, &gross);
        }
        assert!(limited, "one iterate is meant to be out of a diode's reach");
    }
}
