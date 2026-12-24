//! The transient load of a circuit whose transistors are all BSIM4.
//!
//! One Newton iterate asks each transistor for its linearization, the current
//! it really carries, whether it has settled, and its charges: for the
//! matrix, the residual, the truncation error and the accepted history.
//! [`Bsim4TransientLoad`] evaluates every transistor once per iterate, shares
//! that work among a few threads, and answers all of them from the result.
//!
//! The residual is the sum of the currents of the devices, each taken from
//! the voltages across that device. It is not recovered from the assembled
//! system, whose companion terms are far larger than the currents at a small
//! step. Every device writes only its own part of the arrays, and each row
//! adds its parts in a fixed order, so the number of threads changes nothing
//! in the result.

use std::ops::Range;

use rspice_matrix::SharedTeam;

use super::*;
use crate::NodeId;
use crate::circuit::{CircuitData, TwoTerminalStamp};
use crate::device::{Bsim4v8Device, MatrixStamper, NonlinearConvergenceCriteria, NonlinearDevice};
use crate::solver::StaticMatrix;

/// Transistors evaluated as one piece of work: some ten microseconds, long
/// beside handing it to a thread and short beside the whole load.
const DEVICES_PER_BATCH: usize = 16;
/// Resistors or capacitors whose currents are taken as one piece of work.
const BRANCHES_PER_BATCH: usize = 1024;
/// Transistors whose truncation error is tested as one piece of work.
const DEVICES_PER_LIMIT: usize = 64;
/// Residual rows summed as one piece of work.
const ROWS_PER_BATCH: usize = 512;
/// Matrix values assembled as one piece of work.
const VALUES_PER_BATCH: usize = 4096;
/// Transistors from which sharing their load saves more than handing it out
/// costs.
const WORTH_SHARING: usize = 64;

/// Relative to a row's summed products, twice the rounding floor the
/// assembled system's residual test grants it: beyond this, that test would
/// not accept the row either.
const ROUNDING_IN_DOUBT: Value = 512.0 * Value::EPSILON;

/// How far past the expected position a load may resume its stamp order.
const RESYNC_WINDOW: usize = 4;

/// The currents of a row's terms leave the node where this bit is set.
const LEAVES: u32 = 1 << 31;

/// The charge states a load found at a solution, for the step it was taken
/// with.
#[derive(Clone, Copy)]
pub(super) struct Bsim4Charges<'a> {
    solution: &'a [Value],
    dt: Value,
    states: &'a [Bsim4ChargeState],
}

impl<'a> Bsim4Charges<'a> {
    /// The charge states at `solution` after a step of `dt`, where this load
    /// was of exactly that iterate.
    pub(super) fn at(self, solution: &[Value], dt: Value) -> Option<&'a [Bsim4ChargeState]> {
        (self.dt == dt && self.solution == solution).then_some(self.states)
    }
}

/// One stored matrix position a transistor reaches: the transistor's own row
/// among all of them, the unknown it multiplies, and where it is stored.
#[derive(Clone, Copy)]
struct Position {
    row: u32,
    column: u32,
    offset: u32,
}

/// Where one transistor's rows and positions begin.
#[derive(Clone, Copy, Default)]
struct Placement {
    rows: usize,
    positions: usize,
}

/// The matrix row, column and position of each stamp, in stamp order.
type StampOrder = Vec<(u32, u32, u32)>;

/// What the devices of one batch reported together.
#[derive(Clone, Copy)]
struct BatchOutcome {
    converged: bool,
    /// Every device was linearized at the iterate itself.
    unlimited: bool,
    /// Every device integrated its charges.
    charged: bool,
    /// A stamp at a position the matrix does not have.
    outside: Option<(usize, usize)>,
}

/// A stretch of the matrix values and the device-touched positions in it.
struct ValueRange {
    values: Range<usize>,
    touched: Range<usize>,
}

/// How a row's currents balance against its tolerance, best first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Balance {
    Within,
    /// Outside by no more than the rounding the assembled row would allow.
    Open,
    Outside,
}

/// Rows of `(column, value)` pairs.
#[derive(Default)]
struct SparseRows {
    start: Vec<u32>,
    entries: Vec<(u32, Value)>,
}

/// The load of one transient. See the module's documentation.
pub(super) struct Bsim4TransientLoad {
    team: SharedTeam,

    // The transistors' places, fixed for the run.
    placements: Vec<Placement>,
    /// The matrix row of each device row.
    rows: Vec<u32>,
    /// In row order, each device row's beginning at `row_positions`.
    positions: Vec<Position>,
    row_positions: Vec<u32>,
    orders: Vec<StampOrder>,
    /// The charge states each transistor's truncation error is tested on.
    tested_charges: Vec<[bool; 8]>,
    /// The offsets devices write to, ascending, and the positions of each.
    touched: Vec<u32>,
    touched_start: Vec<u32>,
    touched_positions: Vec<u32>,
    value_ranges: Vec<ValueRange>,

    // The network of resistors, capacitors and constant stamps.
    /// The nodes of each resistor and each capacitor.
    resistor_nodes: Vec<[u32; 2]>,
    capacitor_nodes: Vec<[u32; 2]>,
    /// The constant stamps that are not resistors.
    fixed: SparseRows,
    fixed_values: Vec<Value>,
    fixed_rhs: Vec<Value>,
    /// The stored columns and offsets of each matrix row.
    layout_start: Vec<u32>,
    layout: Vec<(u32, u32)>,
    /// The currents summed in each row: device rows, then resistors, then
    /// capacitors.
    term_start: Vec<u32>,
    terms: Vec<u32>,

    // The attempted step.
    coeff: CompanionCoefficients,
    trnqs_coeff: CompanionCoefficients,
    dt: Value,
    sources: Vec<Value>,
    /// The matrix without the transistors, and the capacitor gain it holds.
    base: Vec<Value>,
    base_gain: Option<Value>,

    // The last evaluation.
    solution: Vec<Value>,
    evaluated: bool,
    outcomes: Vec<BatchOutcome>,
    values: Vec<Value>,
    affine: Vec<Value>,
    products: Vec<Value>,
    currents: Vec<Value>,
    states: Vec<Bsim4ChargeState>,
    /// The residual `b - A*x` at `solution`, once formed.
    residual: Vec<Value>,
    residual_formed: bool,
}

/// Stamps one transistor into its own rows and positions.
struct DeviceStamper<'a> {
    first_row: usize,
    rows: &'a [u32],
    positions: &'a [Position],
    order: &'a mut StampOrder,
    cursor: usize,
    values: &'a mut [Value],
    affine: &'a mut [Value],
    outside: &'a mut Option<(usize, usize)>,
}

impl DeviceStamper<'_> {
    fn position(&mut self, row: usize, column: usize) -> Option<usize> {
        let (row, column) = (row as u32, column as u32);
        let end = self.order.len().min(self.cursor + RESYNC_WINDOW);
        for next in self.cursor..end {
            let (r, c, position) = self.order[next];
            if r == row && c == column {
                self.cursor = next + 1;
                return Some(position as usize);
            }
        }
        let position = self.positions.iter().position(|position| {
            position.column == column && self.rows[position.row as usize - self.first_row] == row
        })?;
        self.order
            .insert(self.cursor, (row, column, position as u32));
        self.cursor += 1;
        Some(position)
    }
}

impl MatrixStamper for DeviceStamper<'_> {
    #[inline]
    fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
        if row > 0 && col > 0 {
            match self.position(row - 1, col - 1) {
                Some(position) => self.values[position] += value,
                None => *self.outside = Some((row - 1, col - 1)),
            }
        }
    }

    #[inline]
    fn stamp_rhs(&mut self, index: NodeId, value: Value) {
        if index > 0
            && let Some(row) = self.rows.iter().position(|&row| row as usize == index - 1)
        {
            self.affine[row] += value;
        }
    }
}

/// One piece of an evaluation, with the part of the arrays it fills.
enum Piece<'a> {
    Devices {
        first: usize,
        devices: &'a mut [Bsim4v8Device],
        orders: &'a mut [StampOrder],
        states: &'a mut [Bsim4ChargeState],
        values: &'a mut [Value],
        affine: &'a mut [Value],
        products: &'a mut [Value],
        currents: &'a mut [Value],
        outcome: &'a mut BatchOutcome,
    },
    Resistors {
        first: usize,
        currents: &'a mut [Value],
    },
    Capacitors {
        first: usize,
        currents: &'a mut [Value],
    },
}

/// Split the first `count` elements off `rest`.
fn take<'a, T>(rest: &mut &'a mut [T], count: usize) -> &'a mut [T] {
    let (taken, left) = std::mem::take(rest).split_at_mut(count);
    *rest = left;
    taken
}

/// The voltage from the first of `nodes` to the second.
#[inline]
fn across(solution: &[Value], nodes: [u32; 2]) -> Value {
    let [positive, negative] = nodes.map(|node| match node as usize {
        0 => 0.0,
        node => solution[node - 1],
    });
    positive - negative
}

impl Bsim4TransientLoad {
    /// The load of `circuit`'s transient, or None where the general assembly
    /// must serve it. `matrix` and `rhs` are scratch.
    pub(super) fn new(
        engine: &Engine,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        baseline_diag_gmin: Value,
    ) -> Option<Self> {
        if engine.config.spice_dialect == SpiceDialect::Xyce || !circuit.has_bsim4_transient_load()
        {
            return None;
        }
        let offset_limit = LEAVES as usize;
        if matrix.values_mut().len() >= offset_limit {
            return None;
        }

        matrix.clear_values();
        rhs.fill(0.0);
        let gmin = baseline_diag_gmin.max(0.0);
        Engine::stamp_nodal_gmin_stage(circuit, matrix, gmin, baseline_diag_gmin);
        circuit.stamp_transient_linear_without_resistors_direct(matrix, rhs);
        let size = rhs.len();
        let stored: Vec<_> = matrix.stored_entries().collect();
        let fixed = SparseRows::of(size, &stored);
        circuit.resistors.stamp_all_direct(matrix);
        let fixed_values = matrix.values_mut().to_vec();

        let mut layout_rows = vec![Vec::new(); size];
        for (offset, &(row, column, _)) in stored.iter().enumerate() {
            layout_rows[row].push((column as u32, offset as u32));
        }
        let (layout_start, layout) = flatten(layout_rows);

        let devices = &circuit.bsim4v8.devices;
        let mut placements = Vec::with_capacity(devices.len() + 1);
        let (mut rows, mut positions) = (Vec::new(), Vec::new());
        let mut row_positions = Vec::new();
        for device in devices {
            let first = rows.len();
            placements.push(Placement {
                rows: first,
                positions: positions.len(),
            });
            for node in device.stamp_nodes() {
                if node > 0 && !rows[first..].contains(&(node as u32 - 1)) {
                    rows.push(node as u32 - 1);
                }
            }
            for row in first..rows.len() {
                row_positions.push(positions.len() as u32);
                for column in first..rows.len() {
                    let index = matrix.get_index(rows[row] as usize, rows[column] as usize);
                    if let Some(index) = index {
                        positions.push(Position {
                            row: row as u32,
                            column: rows[column],
                            offset: index.0 as u32,
                        });
                    }
                }
            }
        }
        placements.push(Placement {
            rows: rows.len(),
            positions: positions.len(),
        });
        row_positions.push(positions.len() as u32);

        let mut order: Vec<u32> = (0..positions.len() as u32).collect();
        order.sort_by_key(|&position| (positions[position as usize].offset, position));
        let (mut touched, mut touched_start) = (Vec::new(), Vec::new());
        for (index, &position) in order.iter().enumerate() {
            let offset = positions[position as usize].offset;
            if touched.last() != Some(&offset) {
                touched.push(offset);
                touched_start.push(index as u32);
            }
        }
        touched_start.push(order.len() as u32);
        let mut value_ranges = Vec::new();
        for start in (0..fixed_values.len()).step_by(VALUES_PER_BATCH) {
            let end = fixed_values.len().min(start + VALUES_PER_BATCH);
            let below = |limit: usize| touched.partition_point(|&at| (at as usize) < limit);
            value_ranges.push(ValueRange {
                values: start..end,
                touched: below(start)..below(end),
            });
        }

        let mut row_terms = vec![Vec::new(); size];
        for (index, &row) in rows.iter().enumerate() {
            row_terms[row as usize].push(index as u32);
        }
        let mut branch = rows.len();
        let stamps = [&circuit.resistors.stamps, &circuit.capacitors.stamps];
        for stamp in stamps.into_iter().flatten() {
            let (positive, negative) = (stamp.pp.row, stamp.nn.row);
            if positive != negative {
                if positive > 0 {
                    row_terms[positive - 1].push(branch as u32 | LEAVES);
                }
                if negative > 0 {
                    row_terms[negative - 1].push(branch as u32);
                }
            }
            branch += 1;
        }
        if branch >= offset_limit {
            return None;
        }
        let (term_start, terms) = flatten(row_terms);
        let nodes_of = |stamps: &[TwoTerminalStamp]| {
            let nodes = |stamp: &TwoTerminalStamp| [stamp.pp.row as u32, stamp.nn.row as u32];
            stamps.iter().map(nodes).collect()
        };

        let settled = BatchOutcome {
            converged: false,
            unlimited: false,
            charged: false,
            outside: None,
        };
        Some(Self {
            team: if devices.len() < WORTH_SHARING {
                SharedTeam::default()
            } else {
                matrix.team().clone()
            },
            orders: vec![StampOrder::new(); devices.len()],
            states: vec![Bsim4ChargeState::default(); devices.len()],
            outcomes: vec![settled; devices.len().div_ceil(DEVICES_PER_BATCH)],
            values: vec![0.0; positions.len()],
            affine: vec![0.0; rows.len()],
            products: vec![0.0; rows.len()],
            currents: vec![0.0; branch],
            tested_charges: devices.iter().map(Engine::bsim4_tested_charges).collect(),
            placements,
            rows,
            positions,
            row_positions,
            touched,
            touched_start,
            touched_positions: order,
            value_ranges,
            resistor_nodes: nodes_of(&circuit.resistors.stamps),
            capacitor_nodes: nodes_of(&circuit.capacitors.stamps),
            fixed,
            base: fixed_values.clone(),
            fixed_values,
            fixed_rhs: rhs.to_vec(),
            layout_start,
            layout,
            term_start,
            terms,
            coeff: CompanionCoefficients::backward_euler(),
            trnqs_coeff: CompanionCoefficients::backward_euler(),
            dt: 0.0,
            sources: vec![0.0; size],
            base_gain: None,
            solution: Vec::with_capacity(size),
            evaluated: false,
            residual: vec![0.0; size],
            residual_formed: false,
        })
    }

    /// Take up an attempted step of `dt` to `time`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin_attempt(
        &mut self,
        circuit: &CircuitData,
        time: Value,
        dt: Value,
        coeff: &CompanionCoefficients,
        trnqs_coeff: &CompanionCoefficients,
        source_time_side: SourceTimeSide,
    ) {
        self.evaluated = false;
        self.residual_formed = false;
        (self.coeff, self.trnqs_coeff, self.dt) = (*coeff, *trnqs_coeff, dt);

        let num_nodes = circuit.num_nodes();
        self.sources.copy_from_slice(&self.fixed_rhs);
        circuit.voltage_sources.update_transient_rhs_on_side(
            &mut self.sources,
            time,
            |br_ordinal| num_nodes + br_ordinal,
            source_time_side,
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
        self.base.copy_from_slice(&self.fixed_values);
        let capacitors = &circuit.capacitors;
        for (stamp, &capacitance) in capacitors.stamps.iter().zip(&capacitors.capacitances) {
            if stamp.pp.row == stamp.nn.row {
                continue;
            }
            let geq = coeff.capacitor_geq(capacitance, dt);
            for (index, value) in [
                (stamp.csc_pp, geq),
                (stamp.csc_pn, -geq),
                (stamp.csc_np, -geq),
                (stamp.csc_nn, geq),
            ] {
                if let Some(index) = index {
                    self.base[index.0] += value;
                }
            }
        }
    }

    /// Whether the last evaluation was of `solution` in this attempt.
    fn holds(&self, solution: &[Value]) -> bool {
        self.evaluated && self.solution == solution
    }

    /// Move every transistor to `solution` and take its linearization,
    /// currents and charges there.
    pub(super) fn evaluate(
        &mut self,
        circuit: &mut CircuitData,
        history: &Bsim4TransientHistory,
        criteria: NonlinearConvergenceCriteria,
        solution: &[Value],
    ) {
        let clock = circuit.device_evaluation_started();
        self.solution.clear();
        self.solution.extend_from_slice(solution);
        self.residual_formed = false;
        self.evaluated = true;

        let (placements, rows, positions) = (&self.placements, &self.rows, &self.positions);
        let step = Bsim4CompanionStep {
            coeff: &self.coeff,
            trnqs_coeff: &self.trnqs_coeff,
            dt: self.dt,
        };
        let (resistors, capacitors) = (&circuit.resistors, &circuit.capacitors);
        let (resistor_nodes, capacitor_nodes) = (&self.resistor_nodes, &self.capacitor_nodes);

        let mut pieces = Vec::new();
        let mut devices = circuit.bsim4v8.devices.as_mut_slice();
        let mut orders = self.orders.as_mut_slice();
        let mut states = self.states.as_mut_slice();
        let mut values = self.values.as_mut_slice();
        let mut affine = self.affine.as_mut_slice();
        let mut products = self.products.as_mut_slice();
        let mut currents = self.currents.as_mut_slice();
        let mut first = 0;
        for outcome in &mut self.outcomes {
            let count = devices.len().min(DEVICES_PER_BATCH);
            let (from, to) = (placements[first], placements[first + count]);
            let row_count = to.rows - from.rows;
            pieces.push(Piece::Devices {
                first,
                devices: take(&mut devices, count),
                orders: take(&mut orders, count),
                states: take(&mut states, count),
                values: take(&mut values, to.positions - from.positions),
                affine: take(&mut affine, row_count),
                products: take(&mut products, row_count),
                currents: take(&mut currents, row_count),
                outcome,
            });
            first += count;
        }
        let through_resistors = take(&mut currents, resistor_nodes.len());
        for (batch, currents) in through_resistors.chunks_mut(BRANCHES_PER_BATCH).enumerate() {
            let first = batch * BRANCHES_PER_BATCH;
            pieces.push(Piece::Resistors { first, currents });
        }
        for (batch, currents) in currents.chunks_mut(BRANCHES_PER_BATCH).enumerate() {
            let first = batch * BRANCHES_PER_BATCH;
            pieces.push(Piece::Capacitors { first, currents });
        }

        self.team
            .lock()
            .for_each_mut(&mut pieces, |_, piece| match piece {
                Piece::Devices {
                    first,
                    devices,
                    orders,
                    states,
                    values,
                    affine,
                    products,
                    currents,
                    outcome,
                } => {
                    **outcome = BatchOutcome {
                        converged: true,
                        unlimited: true,
                        charged: true,
                        outside: None,
                    };
                    values.fill(0.0);
                    affine.fill(0.0);
                    products.fill(0.0);
                    let origin = placements[*first];
                    for (local, device) in devices.iter_mut().enumerate() {
                        let index = *first + local;
                        let (from, to) = (placements[index], placements[index + 1]);
                        let own_rows = from.rows - origin.rows..to.rows - origin.rows;
                        let own_values =
                            from.positions - origin.positions..to.positions - origin.positions;
                        device.update(solution);
                        outcome.converged &= device.is_converged(criteria);
                        outcome.unlimited &= device.is_linearized_at(solution);
                        let own_positions = &positions[from.positions..to.positions];
                        let mut stamper = DeviceStamper {
                            first_row: from.rows,
                            rows: &rows[from.rows..to.rows],
                            positions: own_positions,
                            order: &mut orders[local],
                            cursor: 0,
                            values: &mut values[own_values.clone()],
                            affine: &mut affine[own_rows],
                            outside: &mut outcome.outside,
                        };
                        device.stamp_nonlinear(solution, &mut stamper, &mut []);
                        let state = Engine::stamp_bsim4_companion(
                            device,
                            index,
                            solution,
                            step,
                            history,
                            false,
                            &mut stamper,
                        );
                        outcome.charged &= state.is_some();
                        states[local] = state.unwrap_or_default();
                        for (position, value) in own_positions.iter().zip(&values[own_values]) {
                            products[position.row as usize - origin.rows] +=
                                value * solution[position.column as usize];
                        }
                    }
                    for ((current, affine), product) in
                        currents.iter_mut().zip(&**affine).zip(&**products)
                    {
                        *current = affine - product;
                    }
                }
                Piece::Resistors { first, currents } => {
                    let conductances = &resistors.conductances[*first..];
                    let nodes = &resistor_nodes[*first..];
                    for ((current, &nodes), conductance) in
                        currents.iter_mut().zip(nodes).zip(conductances)
                    {
                        *current = conductance * across(solution, nodes);
                    }
                }
                Piece::Capacitors { first, currents } => {
                    for (index, current) in (*first..).zip(&mut **currents) {
                        *current = step.coeff.capacitor_current(
                            capacitors.capacitances[index],
                            step.dt,
                            across(solution, capacitor_nodes[index]),
                            capacitors.v_prev[index],
                            capacitors.v_prev_prev[index],
                            capacitors.i_prev[index],
                        );
                    }
                }
            });
        circuit.add_device_evaluation(clock);
    }

    /// Whether every transistor had settled at the last evaluation.
    pub(super) fn devices_converged(&self) -> bool {
        self.outcomes.iter().all(|outcome| outcome.converged)
    }

    /// Assemble the Newton system at `solution`: the Jacobian into `matrix`
    /// and the residual `b - A*x` into `correction`.
    pub(super) fn assemble(
        &mut self,
        circuit: &mut CircuitData,
        history: &Bsim4TransientHistory,
        criteria: NonlinearConvergenceCriteria,
        solution: &[Value],
        matrix: &mut StaticMatrix,
        correction: &mut Vec<Value>,
    ) {
        if !self.holds(solution) {
            self.evaluate(circuit, history, criteria, solution);
        }
        if !self.residual_formed {
            self.form_residual(|_| Value::INFINITY, 0.0, 0.0);
        }
        correction.clear();
        correction.extend_from_slice(&self.residual);
        self.form_matrix(matrix);
    }

    fn form_matrix(&mut self, matrix: &mut StaticMatrix) {
        let (base, touched, touched_start) = (&self.base, &self.touched, &self.touched_start);
        let (touched_positions, device_values) = (&self.touched_positions, &self.values);
        let mut rest = matrix.values_mut();
        let mut ranges: Vec<_> = (self.value_ranges.iter())
            .map(|range| (range, take(&mut rest, range.values.len())))
            .collect();
        self.team
            .lock()
            .for_each_mut(&mut ranges, |_, (range, values)| {
                values.copy_from_slice(&base[range.values.clone()]);
                for entry in range.touched.clone() {
                    let own = touched_start[entry] as usize..touched_start[entry + 1] as usize;
                    let value = &mut values[touched[entry] as usize - range.values.start];
                    for &position in &touched_positions[own] {
                        *value += device_values[position as usize];
                    }
                }
            });
        // A stamp the pattern has no place for is the matrix's error to
        // report, as it is for a stamp made directly.
        for (row, column) in self.outcomes.iter().filter_map(|outcome| outcome.outside) {
            matrix.add(row, column, 0.0);
        }
    }

    /// Sum the residual of every row at the evaluated iterate and judge the
    /// worst: each is to be within `abstol(row)` plus `reltol` of the row's
    /// own currents, the scale the assembled system would give it, and is
    /// left open while `rounding` of its products could account for the rest.
    fn form_residual(
        &mut self,
        abstol: impl Fn(usize) -> Value + Sync,
        reltol: Value,
        rounding: Value,
    ) -> Balance {
        let (solution, sources, fixed) = (&self.solution, &self.sources, &self.fixed);
        let (terms, term_start) = (&self.terms, &self.term_start);
        let (layout, layout_start) = (&self.layout, &self.layout_start);
        let (base, currents, products) = (&self.base, &self.currents, &self.products);
        let (positions, row_positions) = (&self.positions, &self.row_positions);
        let values = &self.values;
        let device_rows = self.rows.len();
        let mut batches: Vec<_> = (self.residual.chunks_mut(ROWS_PER_BATCH))
            .map(|residual| (residual, Balance::Within))
            .collect();
        self.team
            .lock()
            .for_each_mut(&mut batches, |batch, (residual, balance)| {
                for (local, residual) in residual.iter_mut().enumerate() {
                    let row = batch * ROWS_PER_BATCH + local;
                    let own = &terms[term_start[row] as usize..term_start[row + 1] as usize];
                    let mut sum = sources[row];
                    for &(column, value) in fixed.row(row) {
                        sum -= value * solution[column as usize];
                    }
                    for &term in own {
                        let current = currents[(term & !LEAVES) as usize];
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
                    let (mut product, mut gross) = (0.0, 0.0);
                    for &(column, offset) in
                        &layout[layout_start[row] as usize..layout_start[row + 1] as usize]
                    {
                        let term: Value = base[offset as usize] * solution[column as usize];
                        product += term;
                        gross += term.abs();
                    }
                    let device_terms = own.iter().map(|&term| term as usize);
                    for term in device_terms.filter(|&term| term < device_rows) {
                        product += products[term];
                        let own = row_positions[term] as usize..row_positions[term + 1] as usize;
                        for (position, value) in positions[own.clone()].iter().zip(&values[own]) {
                            gross += (value * solution[position.column as usize]).abs();
                        }
                    }
                    let scale = product.abs().max((product + sum).abs());
                    let tolerance = abstol + reltol * scale;
                    let found = if sum.abs() <= tolerance {
                        Balance::Within
                    } else if sum.abs() > tolerance + rounding * gross {
                        Balance::Outside
                    } else {
                        Balance::Open
                    };
                    *balance = (*balance).max(found);
                }
            });
        self.residual_formed = true;
        (batches.iter().map(|&(_, balance)| balance).max()).unwrap_or(Balance::Within)
    }

    /// The accuracy test of an accepted step: whether the true currents at
    /// `solution`, the evaluated iterate, balance in every row to within the
    /// row's tolerance. The general assembly judges what this one leaves
    /// open: a transistor linearized away from the iterate, or a row whose
    /// imbalance may be rounding alone.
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
        if self.outcomes.iter().all(|outcome| outcome.unlimited) {
            let (nodes, current, voltage) = (
                circuit.num_nodes(),
                engine.current_abstol(),
                engine.voltage_abstol(),
            );
            let abstol = |row| if row < nodes { current } else { voltage };
            match self.form_residual(abstol, engine.residual_reltol(), ROUNDING_IN_DOUBT) {
                Balance::Within => return Ok(true),
                Balance::Outside => return Ok(false),
                Balance::Open => {}
            }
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

    /// The charge states of the last evaluation, where every transistor
    /// integrated its charges.
    pub(super) fn charges(&self) -> Option<Bsim4Charges<'_>> {
        (self.evaluated && self.outcomes.iter().all(|outcome| outcome.charged)).then_some(
            Bsim4Charges {
                solution: &self.solution,
                dt: self.dt,
                states: &self.states,
            },
        )
    }

    /// [`Engine::bsim4_ngspice_truncation_limit`] at `solution`, from the
    /// charges of the last evaluation; None where they are of another iterate.
    pub(super) fn truncation_limit(
        &mut self,
        solution: &[Value],
        step: TruncationStep,
        history: &Bsim4TransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Option<Value>> {
        self.charges()?.at(solution, step.dt)?;
        let Some(context) = Engine::bsim4_truncation_context(step, history, tolerances) else {
            return Some(None);
        };
        let (states, tested) = (&self.states, &self.tested_charges);
        let mut limits = vec![None; states.len().div_ceil(DEVICES_PER_LIMIT)];
        self.team.lock().for_each_mut(&mut limits, |batch, limit| {
            let first = batch * DEVICES_PER_LIMIT;
            *limit = (first..states.len().min(first + DEVICES_PER_LIMIT))
                .filter_map(|index| {
                    let charges = &states[index].charges;
                    let tested = tested[index];
                    Engine::bsim4_charge_limit(tested, index, charges, step, history, &context)
                })
                .reduce(Value::min);
        });
        let limit = limits.into_iter().flatten().reduce(Value::min);
        Some(limit.map(|limit| limit.min(2.0 * step.dt)))
    }
}

impl SparseRows {
    fn of(size: usize, stored: &[(usize, usize, Value)]) -> Self {
        let mut rows = vec![Vec::new(); size];
        for &(row, column, value) in stored {
            if value != 0.0 {
                rows[row].push((column as u32, value));
            }
        }
        let (start, entries) = flatten(rows);
        Self { start, entries }
    }

    fn row(&self, row: usize) -> &[(u32, Value)] {
        &self.entries[self.start[row] as usize..self.start[row + 1] as usize]
    }
}

/// The rows end to end, with where each begins and the end of the last.
fn flatten<T>(rows: Vec<Vec<T>>) -> (Vec<u32>, Vec<T>) {
    let mut start = Vec::with_capacity(rows.len() + 1);
    let mut entries = Vec::new();
    start.push(0);
    for row in rows {
        entries.extend(row);
        start.push(entries.len() as u32);
    }
    (start, entries)
}

#[cfg(test)]
mod tests {
    use super::residual::{CoreEvaluation, TransientSystemContext};
    use super::*;
    use crate::Netlist;

    /// `stages` inverters in a row with wire resistance and load between
    /// them, their bodies on a network and every third gate charging late.
    fn inverter_chain(stages: usize) -> String {
        let mut deck = String::from(
            "BSIM4 inverter chain\n\
             Vdd supply 0 1.8\nVin n0 0 PULSE(0 1.8 20p 30p 30p 300p 700p)\n\
             .model n nmos level=54 rbodymod=1\n\
             .model p pmos level=54 rbodymod=2\n\
             .model late nmos level=54 trnqsmod=1 xrcrg1=12\n",
        );
        for stage in 0..stages {
            let nmos = if stage % 3 == 2 { "late" } else { "n" };
            let next = stage + 1;
            deck += &format!(
                "Mn{stage} o{stage} n{stage} 0 0 {nmos} L=0.1u W=1u\n\
                 Mp{stage} o{stage} n{stage} supply supply p L=0.1u W=2u\n\
                 Rw{stage} o{stage} n{next} 50\nCw{stage} n{next} 0 2f\n"
            );
        }
        deck + ".end\n"
    }

    /// The load's matrix and residual are the general assembly's to within
    /// the rounding of their sums, also where a transistor is linearized
    /// away from an iterate too far to follow in one move.
    #[test]
    fn the_load_assembles_the_general_system() {
        let netlist = Netlist::parse(&inverter_chain(4)).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let settled = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let gmin = engine.config.convergence_config.gmin_target.max(0.0);
        let mut load =
            Bsim4TransientLoad::new(&engine, &circuit, &mut matrix, &mut rhs, gmin).unwrap();

        let tline_dc_refs = Engine::initialize_tline_history(&mut circuit, &settled, 0.0);
        let coupled_tline_refs =
            Engine::initialize_coupled_tline_history(&mut circuit, &settled, 0.0);
        let seed = ReactiveHistorySeed::SolvedBias;
        let (dt, time) = (2e-12, 41e-12);
        let coeff = CompanionCoefficients::trapezoidal();
        let bsim4_history = Engine::initialize_bsim4_history(&circuit, &settled);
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
            diode_history: &Engine::initialize_diode_history(&circuit, &settled, seed),
            diode_attempt_cache: None,
            mosfet_history: &Engine::initialize_mosfet_history(&circuit, &settled, seed),
            mosfet_companion_slots: &Engine::link_mosfet_companion_slots(&circuit, &matrix),
            vdmos_history: &Engine::initialize_vdmos_history(&circuit, &settled),
            vdmos_companion_slots: &Engine::link_vdmos_companion_slots(&circuit, &matrix),
            b3soi_history: &Engine::initialize_b3soi_history(&circuit, &settled),
            b3soi_zero_first_transient_charge_derivative: false,
            bsim3_history: &Engine::initialize_bsim3_history(&circuit, &settled),
            bsim4_history: &bsim4_history,
            suppress_gate_charge: false,
            baseline_diag_gmin: gmin,
            tline_dc_refs: &tline_dc_refs,
            coupled_tline_refs: &coupled_tline_refs,
            analysis_initial_step: false,
            analysis_final_step: false,
        };
        let side = ctx.source_time_side;
        load.begin_attempt(&circuit, time, dt, &coeff, &coeff, side);

        let mut limited = false;
        for reach in [0.0, 1e-3, 1.5] {
            let mut iterate = settled.clone();
            for (index, value) in iterate.iter_mut().enumerate() {
                *value += reach * [1.0, -0.5, 0.25][index % 3];
            }
            let mut general = circuit.clone();
            let mut expected = Vec::new();
            engine
                .stamp_transient_system(
                    &mut general,
                    &mut matrix,
                    &mut rhs,
                    &iterate,
                    time,
                    dt,
                    &ctx,
                    &mut Vec::new(),
                    true,
                    CoreEvaluation::NewCandidate,
                    0.0,
                    Some(&mut expected),
                )
                .expect("general assembly");
            let entries: Vec<_> = matrix.stored_entries().collect();

            let mut fused = circuit.clone();
            let criteria = engine.transient_device_convergence_criteria();
            let mut residual = Vec::new();
            load.evaluated = false;
            load.assemble(
                &mut fused,
                &bsim4_history,
                criteria,
                &iterate,
                &mut matrix,
                &mut residual,
            );
            assert_eq!(
                load.devices_converged(),
                general.nonlinear_converged(criteria)
            );
            limited |= load.outcomes.iter().any(|outcome| !outcome.unlimited);

            // Neither sum has a hundred terms, and none is larger than the
            // row's own scale.
            let rounding = 128.0 * Value::EPSILON;
            let mut largest = vec![0.0; rhs.len()];
            let mut gross: Vec<Value> = rhs.iter().map(|value| value.abs()).collect();
            for &(row, column, value) in &entries {
                largest[row] = Value::max(largest[row], value.abs());
                gross[row] += (value * iterate[column]).abs();
            }
            for ((row, column, value), (_, _, own)) in
                entries.into_iter().zip(matrix.stored_entries())
            {
                assert!(
                    (value - own).abs() <= rounding * largest[row],
                    "reach {reach}, matrix ({row}, {column}): {own:e} for {value:e}"
                );
            }
            for (row, (value, own)) in expected.iter().zip(&residual).enumerate() {
                assert!(
                    (value - own).abs() <= rounding * gross[row],
                    "reach {reach}, residual {row}: {own:e} for {value:e} of {:e}",
                    gross[row]
                );
            }
        }
        assert!(
            limited,
            "one iterate is meant to be out of a transistor's reach"
        );
    }

    #[test]
    #[cfg(feature = "parallel")]
    fn the_number_of_threads_changes_nothing() {
        let netlist = Netlist::parse(&inverter_chain(60)).expect("deck parses");
        let run = |workers| {
            let mut engine = Engine::default();
            engine.config.resource_limits.max_parallel_workers = workers;
            let result = engine
                .run_tran(&netlist, 60e-12, 5e-12)
                .expect("run completes");
            (result.time, result.voltages)
        };
        assert_eq!(run(1), run(4));
    }
}
