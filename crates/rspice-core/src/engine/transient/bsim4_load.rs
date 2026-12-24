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
use crate::device::mosfet::bsim4v8::{Bsim4v8Bias, Bsim4v8JunctionBias, Bsim4v8Op};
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
pub(super) const ROUNDING_IN_DOUBT: Value = 512.0 * Value::EPSILON;

/// The charge states of a transistor that carries its linearization: gate,
/// bulk, drain, and the source and drain junctions.
const CARRIED_CHARGES: [usize; 5] = [0, 2, 3, 4, 5];

/// How far past the expected position a load may resume its stamp order.
const RESYNC_WINDOW: usize = 4;

/// The part of the residual's relative tolerance a transistor's currents may
/// be off by where its linearization is carried from one iterate to another.
const CARRIED_ERROR: Value = 1e-4;

/// The largest part of the Newton update's tolerance that may be left to go
/// where the last update was taken over the Jacobian of the iterate before.
const LEFT_BY_HELD_JACOBIAN: Value = 1e-3;

/// The currents of a row's terms leave the node where this bit is set.
pub(super) const LEAVES: u32 = 1 << 31;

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

/// A linearization its transistor may carry on.
#[derive(Clone, Copy)]
struct Anchor {
    /// Where it was taken, and the charge states there.
    point: (Bsim4v8Bias, Bsim4v8JunctionBias, Value),
    charges: [Value; 8],
    /// The integration gain the transistor's positions hold.
    gain: Value,
}

/// The linearizations kept, in parts that serve every integration gain: each
/// position's conductance and capacitance, and each device row's constant
/// current and charge beside them and the unknown it was taken at.
struct Kept {
    anchors: Vec<Option<Anchor>>,
    at: Vec<Value>,
    conductances: Vec<Value>,
    capacitances: Vec<Value>,
    currents: Vec<Value>,
    charges: Vec<Value>,
}

/// Those of a run of transistors.
struct KeptPart<'a> {
    anchors: &'a mut [Option<Anchor>],
    at: &'a mut [Value],
    conductances: &'a mut [Value],
    capacitances: &'a mut [Value],
    currents: &'a mut [Value],
    charges: &'a mut [Value],
}

impl Kept {
    fn new(end: Placement, devices: usize) -> Self {
        Self {
            anchors: vec![None; devices],
            at: vec![0.0; end.rows],
            conductances: vec![0.0; end.positions],
            capacitances: vec![0.0; end.positions],
            currents: vec![0.0; end.rows],
            charges: vec![0.0; end.rows],
        }
    }

    fn all(&mut self) -> KeptPart<'_> {
        KeptPart {
            anchors: &mut self.anchors,
            at: &mut self.at,
            conductances: &mut self.conductances,
            capacitances: &mut self.capacitances,
            currents: &mut self.currents,
            charges: &mut self.charges,
        }
    }
}

impl<'a> KeptPart<'a> {
    /// Split off those of the next `devices` transistors.
    fn take(&mut self, devices: usize, rows: usize, positions: usize) -> KeptPart<'a> {
        KeptPart {
            anchors: take(&mut self.anchors, devices),
            at: take(&mut self.at, rows),
            conductances: take(&mut self.conductances, positions),
            capacitances: take(&mut self.capacitances, positions),
            currents: take(&mut self.currents, rows),
            charges: take(&mut self.charges, rows),
        }
    }
}

/// Where one transistor's rows and positions begin.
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
pub(super) enum Balance {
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

/// The Jacobian in the matrix, whose factors the solver keeps, as a stand-in
/// for the next iterate's.
///
/// Newton's second update of a step is small, and over the first iterate's
/// Jacobian it comes out nearly the same. Curvature turns a first update `u`
/// into a second one of about `c*u*u`; a third over the same Jacobian would be
/// `2*c*u` times the second, twice the ratio just measured, and so on. That
/// series bounds what the updates still to come would add. Where it is no
/// small part of the update's tolerance, the iteration goes on over a Jacobian
/// of its own.
#[derive(Default)]
struct HeldJacobian {
    /// The first update's largest share of its tolerance, once taken over the
    /// Jacobian in the matrix.
    first_update: Option<Value>,
    /// The system in hand was assembled over it.
    in_use: bool,
    /// The last `c` measured. It only foretells whether the next use is worth
    /// trying.
    curvature: Value,
}

impl HeldJacobian {
    /// Decide whether the system about to be assembled takes it.
    fn take(&mut self) -> bool {
        self.in_use = self.first_update.is_some_and(|first| {
            let ratio = self.curvature * first;
            left_to_go(ratio, ratio * first) <= LEFT_BY_HELD_JACOBIAN
        });
        if !self.in_use && self.first_update.take().is_some() {
            // A single hard step says little about the steps to come.
            self.curvature *= 0.5;
        }
        self.in_use
    }

    /// Judge an update that is `converged` by its own test and reaches
    /// `share` of its tolerance.
    fn judge(&mut self, converged: bool, share: impl FnOnce() -> Value) -> bool {
        let first = self.first_update.take();
        let Some(first) = first.filter(|_| self.in_use) else {
            self.first_update = (!converged).then(share);
            return converged;
        };
        self.in_use = false;
        let share = share();
        let ratio = share / first;
        self.curvature = if ratio.is_finite() {
            ratio / first
        } else {
            1.0
        };
        converged && left_to_go(ratio, share) <= LEFT_BY_HELD_JACOBIAN
    }
}

/// What the updates after one of `share` would add over the same Jacobian,
/// where that one was `ratio` times the first. See [`HeldJacobian`].
fn left_to_go(ratio: Value, share: Value) -> Value {
    let contraction = 2.0 * ratio;
    if contraction < 1.0 {
        share * contraction / (1.0 - contraction)
    } else {
        Value::INFINITY
    }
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
    /// The transistors whose linearization may be carried between iterates,
    /// and how far off its currents may be, relative to their scale.
    carries: Vec<bool>,
    carried_error: Value,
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

    held: HeldJacobian,

    // The last evaluation.
    solution: Vec<Value>,
    evaluated: bool,
    outcomes: Vec<BatchOutcome>,
    values: Vec<Value>,
    affine: Vec<Value>,
    products: Vec<Value>,
    currents: Vec<Value>,
    states: Vec<Bsim4ChargeState>,
    kept: Kept,
    /// The residual `b - A*x` at `solution`, once formed.
    residual: Vec<Value>,
    residual_formed: bool,
}

/// Stamps one transistor into its own rows and positions.
struct DeviceStamper<'a> {
    site: Site<'a>,
    cursor: usize,
    values: &'a mut [Value],
    affine: &'a mut [Value],
}

/// Where one transistor's stamps go: its unknowns and positions, and the order
/// it stamps them in.
struct Site<'a> {
    first_row: usize,
    rows: &'a [u32],
    positions: &'a [Position],
    order: &'a mut StampOrder,
    /// Set where a stamp falls outside the positions.
    outside: &'a mut Option<(usize, usize)>,
}

impl<'a> Site<'a> {
    fn again(&mut self) -> Site<'_> {
        Site {
            order: &mut *self.order,
            outside: &mut *self.outside,
            ..*self
        }
    }

    fn stamper(self, values: &'a mut [Value], affine: &'a mut [Value]) -> DeviceStamper<'a> {
        DeviceStamper {
            site: self,
            cursor: 0,
            values,
            affine,
        }
    }
}

impl DeviceStamper<'_> {
    fn position(&mut self, row: usize, column: usize) -> Option<usize> {
        let (row, column) = (row as u32, column as u32);
        let end = self.site.order.len().min(self.cursor + RESYNC_WINDOW);
        for next in self.cursor..end {
            let (r, c, position) = self.site.order[next];
            if r == row && c == column {
                self.cursor = next + 1;
                return Some(position as usize);
            }
        }
        let position = self.site.positions.iter().position(|position| {
            position.column == column
                && self.site.rows[position.row as usize - self.site.first_row] == row
        })?;
        self.site
            .order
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
                None => *self.site.outside = Some((row - 1, col - 1)),
            }
        }
    }

    #[inline]
    fn stamp_rhs(&mut self, index: NodeId, value: Value) {
        if index > 0
            && let Some(row) = self
                .site
                .rows
                .iter()
                .position(|&row| row as usize == index - 1)
        {
            self.affine[row] += value;
        }
    }
}

impl KeptPart<'_> {
    /// Those of transistor `index` alone, with its `rows` and `positions`.
    fn of(&mut self, index: usize, rows: Range<usize>, positions: Range<usize>) -> KeptPart<'_> {
        KeptPart {
            anchors: &mut self.anchors[index..=index],
            at: &mut self.at[rows.clone()],
            conductances: &mut self.conductances[positions.clone()],
            capacitances: &mut self.capacitances[positions],
            currents: &mut self.currents[rows.clone()],
            charges: &mut self.charges[rows],
        }
    }

    /// Take the linearization of `device` at `solution`: the one its update
    /// there `evaluated`, or without that the one it would have there without
    /// limiting.
    fn linearize(
        &mut self,
        device: &Bsim4v8Device,
        solution: &[Value],
        evaluated: Option<&Bsim4v8Op>,
        site: Site<'_>,
    ) -> Anchor {
        for (at, &row) in self.at.iter_mut().zip(site.rows) {
            *at = solution[row as usize];
        }
        for part in [
            &mut *self.conductances,
            &mut *self.capacitances,
            &mut *self.currents,
            &mut *self.charges,
        ] {
            part.fill(0.0);
        }
        let mut stamper = site.stamper(self.conductances, self.currents);
        let probe = evaluated.is_none();
        if probe {
            device.stamp_static_probe(solution, &mut stamper);
        } else {
            device.stamp_nonlinear(solution, &mut stamper, &mut []);
        }
        // The stamp order goes on where the static stamps left it.
        (stamper.values, stamper.affine) = (&mut *self.capacitances, &mut *self.charges);
        Anchor {
            charges: device.stamp_charge_slopes(evaluated, solution, 1.0, &mut stamper, probe),
            point: device.linearization_point(),
            gain: Value::NAN,
        }
    }
}

/// `sum = constant + gain * rate`, entry by entry.
fn join(sum: &mut [Value], constant: &[Value], gain: Value, rate: &[Value]) {
    for ((sum, constant), rate) in sum.iter_mut().zip(constant).zip(rate) {
        *sum = constant + gain * rate;
    }
}

/// One piece of an evaluation, with the part of the arrays it fills.
enum Piece<'a> {
    Devices {
        first: usize,
        devices: &'a mut [Bsim4v8Device],
        orders: &'a mut [StampOrder],
        states: &'a mut [Bsim4ChargeState],
        kept: KeptPart<'a>,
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
        history: &Bsim4TransientHistory,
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
        let mut load = Self {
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
            carries: (devices.iter())
                .map(Bsim4v8Device::carries_linearization)
                .collect(),
            carried_error: CARRIED_ERROR * engine.residual_reltol(),
            kept: Kept::new(placements[devices.len()], devices.len()),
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
            held: HeldJacobian {
                curvature: history.newton_curvature,
                ..Default::default()
            },
            solution: Vec::with_capacity(size),
            evaluated: false,
            residual: vec![0.0; size],
            residual_formed: false,
        };
        load.resume_linearizations(circuit, history);
        Some(load)
    }

    /// Take up the linearizations a checkpoint kept, as the run that wrote it
    /// had them.
    fn resume_linearizations(&mut self, circuit: &CircuitData, history: &Bsim4TransientHistory) {
        let mut solution = vec![0.0; self.residual.len()];
        let mut kept = self.kept.all();
        let devices = &circuit.bsim4v8.devices;
        for (index, device) in devices.iter().enumerate() {
            let (from, to) = (self.placements[index], self.placements[index + 1]);
            let (rows, positions) = (from.rows..to.rows, from.positions..to.positions);
            let mut own = kept.take(1, rows.len(), positions.len());
            let unknowns = &self.rows[rows];
            let Some(at) = (history.linearized_at.get(index))
                .filter(|at| at.len() == unknowns.len() && self.carries[index])
            else {
                continue;
            };
            for (&row, &value) in unknowns.iter().zip(at) {
                solution[row as usize] = value;
            }
            let site = Site {
                first_row: from.rows,
                rows: unknowns,
                positions: &self.positions[positions],
                order: &mut self.orders[index],
                outside: &mut None,
            };
            own.anchors[0] = Some(own.linearize(device, &solution, None, site));
        }
    }

    /// Have `history`, the accepted step's, carry what a run resumed from it
    /// needs to go on as this one does.
    pub(super) fn record_linearizations(
        &self,
        circuit: &CircuitData,
        history: &mut Bsim4TransientHistory,
    ) {
        history.newton_curvature = self.held.curvature;
        history.linearized_at = (circuit.bsim4v8.devices.iter().zip(&self.kept.anchors))
            .zip(self.placements.windows(2))
            .map(|((device, anchor), placement)| match anchor {
                Some(anchor) if anchor.point == device.linearization_point() => {
                    self.kept.at[placement[0].rows..placement[1].rows].to_vec()
                }
                _ => Vec::new(),
            })
            .collect();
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
        self.held.first_update = None;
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
    ///
    /// A transistor whose terminals hardly moved since it was last evaluated
    /// is not evaluated again. Its currents and charges follow from the
    /// linearization it has, which leaves out no more than [`CARRIED_ERROR`] of
    /// what the residual's own test allows.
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
        let (carries, carried_error) = (&self.carries, self.carried_error);
        let step = Bsim4CompanionStep {
            coeff: &self.coeff,
            trnqs_coeff: &self.trnqs_coeff,
            dt: self.dt,
        };
        let gain = Engine::jfet_companion_geq(step.coeff, 1.0, step.dt);
        let history_states = history.states();
        let (resistors, capacitors) = (&circuit.resistors, &circuit.capacitors);
        let (resistor_nodes, capacitor_nodes) = (&self.resistor_nodes, &self.capacitor_nodes);

        let mut pieces = Vec::new();
        let mut devices = circuit.bsim4v8.devices.as_mut_slice();
        let mut orders = self.orders.as_mut_slice();
        let mut states = self.states.as_mut_slice();
        let mut kept = self.kept.all();
        let mut values = self.values.as_mut_slice();
        let mut affine = self.affine.as_mut_slice();
        let mut products = self.products.as_mut_slice();
        let mut currents = self.currents.as_mut_slice();
        let mut first = 0;
        for outcome in &mut self.outcomes {
            let count = devices.len().min(DEVICES_PER_BATCH);
            let (from, to) = (placements[first], placements[first + count]);
            let row_count = to.rows - from.rows;
            let position_count = to.positions - from.positions;
            pieces.push(Piece::Devices {
                first,
                devices: take(&mut devices, count),
                orders: take(&mut orders, count),
                states: take(&mut states, count),
                kept: kept.take(count, row_count, position_count),
                values: take(&mut values, position_count),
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
                    kept,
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
                    products.fill(0.0);
                    let origin = placements[*first];
                    for (local, device) in devices.iter_mut().enumerate() {
                        let index = *first + local;
                        let (from, to) = (placements[index], placements[index + 1]);
                        let own_rows = from.rows - origin.rows..to.rows - origin.rows;
                        let own_values =
                            from.positions - origin.positions..to.positions - origin.positions;
                        let own_positions = &positions[from.positions..to.positions];
                        let unknowns = &rows[from.rows..to.rows];
                        let mut kept = kept.of(local, own_rows.clone(), own_values.clone());
                        let own_values = &mut values[own_values];
                        let own_affine = &mut affine[own_rows];
                        let mut site = Site {
                            first_row: from.rows,
                            rows: unknowns,
                            positions: own_positions,
                            order: &mut orders[local],
                            outside: &mut outcome.outside,
                        };

                        let anchor = kept.anchors[0].take().filter(|anchor| {
                            let moved = (unknowns.iter().zip(&*kept.at))
                                .map(|(&row, was)| (solution[row as usize] - was).abs())
                                .fold(0.0, Value::max);
                            anchor.point == device.linearization_point()
                                && device.linearization_reaches(
                                    solution,
                                    moved,
                                    carried_error,
                                    criteria,
                                )
                        });
                        let mut unlimited = true;
                        let in_parts = carries[index] && gain > 0.0;
                        let mut evaluated = None;
                        if anchor.is_none() {
                            if in_parts {
                                evaluated = Some(device.update_with_charges(solution));
                            } else {
                                device.update(solution);
                            }
                            unlimited = device.is_linearized_at(solution);
                            outcome.converged &= device.is_converged(criteria);
                            outcome.unlimited &= unlimited;
                        }
                        if in_parts {
                            let mut linearization = anchor.unwrap_or_else(|| {
                                kept.linearize(device, solution, evaluated.as_ref(), site.again())
                            });
                            if linearization.gain != gain {
                                linearization.gain = gain;
                                join(own_values, kept.conductances, gain, kept.capacitances);
                            }
                            join(own_affine, kept.currents, gain, kept.charges);
                            let mut state = Bsim4ChargeState::default();
                            let mut charges = linearization.charges;
                            Engine::integrate_bsim4_charge_states(
                                &mut state,
                                0..charges.len(),
                                charges,
                                index,
                                step.coeff,
                                step.dt,
                                &history_states,
                            );
                            device.stamp_charge_currents(
                                CARRIED_CHARGES.map(|index| state.currents[index]),
                                &mut site.stamper(&mut [], own_affine),
                            );
                            if anchor.is_some() {
                                let changes = device.charge_changes(solution);
                                for (state, change) in CARRIED_CHARGES.into_iter().zip(changes) {
                                    charges[state] += change;
                                }
                                Engine::integrate_bsim4_charge_states(
                                    &mut state,
                                    CARRIED_CHARGES,
                                    charges,
                                    index,
                                    step.coeff,
                                    step.dt,
                                    &history_states,
                                );
                            }
                            states[local] = state;
                            kept.anchors[0] = unlimited.then_some(linearization);
                        } else {
                            own_values.fill(0.0);
                            own_affine.fill(0.0);
                            let mut stamper = site.stamper(own_values, own_affine);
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
                        }
                        for (position, value) in own_positions.iter().zip(&*own_values) {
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

    /// Assemble the Newton system at `solution`: the Jacobian into `matrix`,
    /// unless the one it holds serves, and the residual `b - A*x` into
    /// `correction`.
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
        if !self.held.take() {
            self.form_matrix(matrix);
        }
    }

    /// Whether an update of the last assembled system that is `converged` by
    /// the Newton test, and reaches `share` of that test's tolerance, ends
    /// the iteration.
    pub(super) fn update_ends_iteration(
        &mut self,
        converged: bool,
        share: impl FnOnce() -> Value,
    ) -> bool {
        self.held.judge(converged, share)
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
        self.held.first_update = None;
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
        context: &NgspiceChargeTruncationContext,
    ) -> Option<Option<Value>> {
        self.charges()?.at(solution, step.dt)?;
        let (states, tested) = (&self.states, &self.tested_charges);
        let mut limits = vec![None; states.len().div_ceil(DEVICES_PER_LIMIT)];
        self.team.lock().for_each_mut(&mut limits, |batch, limit| {
            let first = batch * DEVICES_PER_LIMIT;
            *limit = (first..states.len().min(first + DEVICES_PER_LIMIT))
                .filter_map(|index| {
                    let charges = &states[index].charges;
                    let tested = tested[index];
                    Engine::bsim4_charge_limit(tested, index, charges, step, history, context)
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
pub(super) fn flatten<T>(rows: Vec<Vec<T>>) -> (Vec<u32>, Vec<T>) {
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

    /// A chain at its operating point and the load of its transient.
    fn at_rest(
        stages: usize,
    ) -> (
        Engine,
        CircuitData,
        StaticMatrix,
        Vec<Value>,
        Bsim4TransientLoad,
    ) {
        let netlist = Netlist::parse(&inverter_chain(stages)).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let settled = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let gmin = engine.config.convergence_config.gmin_target.max(0.0);
        let history = Engine::initialize_bsim4_history(&circuit, &settled);
        let load =
            Bsim4TransientLoad::new(&engine, &circuit, &history, &mut matrix, &mut rhs, gmin)
                .unwrap();
        (engine, circuit, matrix, settled, load)
    }

    /// `solution` with its unknowns moved by up to `reach`, unevenly.
    fn moved(solution: &[Value], reach: Value) -> Vec<Value> {
        let shares = [1.0, -0.5, 0.25].into_iter().cycle();
        (solution.iter().zip(shares))
            .map(|(value, share)| value + reach * share)
            .collect()
    }

    /// The load's matrix and residual are the general assembly's to within
    /// the rounding of their sums, also where a transistor is linearized
    /// away from an iterate too far to follow in one move.
    #[test]
    fn the_load_assembles_the_general_system() {
        let (engine, mut circuit, mut matrix, settled, mut load) = at_rest(4);
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let gmin = engine.config.convergence_config.gmin_target.max(0.0);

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
            let iterate = moved(&settled, reach);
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
            load.kept.anchors.fill(None);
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
            // row's largest entry: a coefficient may be a small difference of
            // others. The residual takes each entry with that rounding.
            let rounding = 128.0 * Value::EPSILON;
            let mut largest = vec![0.0; rhs.len()];
            for &(row, _, value) in &entries {
                largest[row] = Value::max(largest[row], value.abs());
            }
            let mut gross: Vec<Value> = rhs.iter().map(|value| value.abs()).collect();
            for &(row, column, _) in &entries {
                gross[row] += (largest[row] * iterate[column]).abs();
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

    /// A transistor that is not evaluated again has the currents and charges
    /// an evaluation would give it, to second order in the move.
    #[test]
    fn a_carried_linearization_follows_the_transistor() {
        for next_step in [2e-12, 3e-12] {
            a_carried_linearization_follows_into_a_step_of(next_step);
        }
    }

    fn a_carried_linearization_follows_into_a_step_of(next_step: Value) {
        let (engine, mut circuit, _, settled, mut load) = at_rest(4);
        let history = Engine::initialize_bsim4_history(&circuit, &settled);
        let criteria = engine.transient_device_convergence_criteria();
        let coeff = CompanionCoefficients::trapezoidal();
        let side = SourceTimeSide::Published;
        let mut evaluate = |load: &mut Bsim4TransientLoad, dt: Value, solution: &[Value]| {
            load.begin_attempt(&circuit, 41e-12, dt, &coeff, &coeff, side);
            load.evaluate(&mut circuit, &history, criteria, solution);
            assert!(load.outcomes.iter().all(|outcome| outcome.unlimited));
            (load.currents.clone(), load.states.clone())
        };

        let step = 1e-5;
        let (here, near) = (moved(&settled, 0.02), moved(&settled, 0.02 + step));
        evaluate(&mut load, 2e-12, &settled);
        evaluate(&mut load, 2e-12, &here);
        let (carried_currents, carried_states) = evaluate(&mut load, next_step, &near);
        let at_near = |load: &Bsim4TransientLoad, device: usize| {
            let own = load.placements[device].rows..load.placements[device + 1].rows;
            own.into_iter()
                .all(|row| load.kept.at[row] == near[load.rows[row] as usize])
        };
        let carried: Vec<_> = (0..load.states.len())
            .filter(|&device| load.carries[device] && !at_near(&load, device))
            .collect();
        let late = load.carries.iter().filter(|carries| !**carries).count();
        assert_eq!((carried.len(), late), (7, 1));

        load.kept.anchors.fill(None);
        let (currents_before, states_before) = evaluate(&mut load, next_step, &here);
        load.kept.anchors.fill(None);
        let (currents, states) = evaluate(&mut load, next_step, &near);
        let distance = |from: &[Value], to: &[Value]| -> Value {
            from.iter()
                .zip(to)
                .map(|(from, to)| (from - to).abs())
                .sum()
        };
        for device in carried {
            let own = load.placements[device].rows..load.placements[device + 1].rows;
            let own = |currents: &[Value]| currents[own.clone()].to_vec();
            let charges = |states: &[Bsim4ChargeState]| states[device].charges[..6].to_vec();
            let charging = |states: &[Bsim4ChargeState]| states[device].currents[..6].to_vec();
            for (kind, before, carried, evaluated) in [
                (
                    "currents",
                    own(&currents_before),
                    own(&carried_currents),
                    own(&currents),
                ),
                (
                    "charges",
                    charges(&states_before),
                    charges(&carried_states),
                    charges(&states),
                ),
                (
                    "charging currents",
                    charging(&states_before),
                    charging(&carried_states),
                    charging(&states),
                ),
            ] {
                let change = distance(&before, &evaluated);
                let error = distance(&carried, &evaluated);
                assert!(
                    change > 0.0 && error <= 2.0 * step / 0.02 * change,
                    "{kind} of transistor {device}: off by {error:e} after a change of {change:e}"
                );
            }
        }
    }

    /// An iteration that ends on the Jacobian of the iterate before is as
    /// near the solution as it promises, however curved the equation.
    #[test]
    fn a_held_jacobian_ends_an_iteration_only_at_the_solution() {
        let mut ended_on_held = 0;
        // Distances count in tolerances: `x + c*x*x = 0` from `start`.
        for curvature in [0.0, 1e-6, 1e-4, -1e-4, 1e-3, -3e-3, 1e-2, 0.05] {
            let mut held = HeldJacobian::default();
            for start in [0.3, 2.0, 40.0, 5.0, -5.0, 11.0, 1.5] {
                let (mut x, mut slope) = (start, 0.0);
                held.first_update = None;
                for _ in 0..50 {
                    let over_held = held.take();
                    if !over_held {
                        slope = 1.0 + 2.0 * curvature * x;
                    }
                    let update: Value = (x + curvature * x * x) / slope;
                    x -= update;
                    if held.judge(update.abs() < 1.0, || update.abs()) {
                        if over_held {
                            ended_on_held += 1;
                            assert!(
                                x.abs() <= LEFT_BY_HELD_JACOBIAN,
                                "curvature {curvature} from {start}: {x:e} left"
                            );
                        }
                        break;
                    }
                }
                assert!(x.abs() < 1.0, "curvature {curvature} from {start}: {x:e}");
            }
        }
        assert!(
            ended_on_held >= 10,
            "only {ended_on_held} iterations used it"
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
