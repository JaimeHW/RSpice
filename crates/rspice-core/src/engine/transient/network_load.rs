//! The transient load of a network of resistors, capacitors, inductors,
//! sources, behavioral ones among them, diodes, bipolar, classic MOS and
//! power MOS transistors and ideal switches.
//!
//! One Newton iterate asks a diode or a transistor for its linearization, the
//! current it really carries, whether it has settled, and its charges: for
//! the matrix, the residual, the truncation error and the accepted history.
//! [`NetworkLoad`] evaluates every device once per iterate and answers all of
//! them from the result, as [`Bsim4TransientLoad`] does for a circuit of
//! BSIM4 transistors. A large circuit shares that work among a few threads.
//!
//! The residual is the sum of the currents of the devices, each taken from
//! the voltages across that device. It is not recovered from the assembled
//! system, whose companion terms are far larger than the currents at a small
//! step.

use std::cmp::Ordering;
use std::ops::Range;

use rspice_matrix::SharedTeam;

use super::behavioral_load::BehavioralPlaces;
use super::bipolar_load::{self, BipolarCharges, BipolarPiece, BipolarPlace};
use super::channel_load::{self, Channels, FamilyPiece, Lead};
use super::load_rows::{
    BRANCHES_PER_BATCH, Balance, DeviceEntries, LEAVES, ROWS_PER_BATCH, RowTolerance, Rows,
    add_branch_terms, add_currents, in_rounds, negated_where_marked, row_products, share,
    stored_columns, take, vectorized,
};
use super::solve_bound::RowSums;
use super::transistor_load::{
    EvaluationStep, HistoryPart, Kept, SLOPES, Settled, TERMINALS, Terminals, TransistorCharges,
    TransistorEvaluation, TransistorPiece, TransistorPlace, cards, least_gate_allowance,
};
use super::*;
use crate::NodeId;
use crate::circuit::{Capacitors, CircuitData, Inductors, Resistors, TwoTerminalStamp};
use crate::device::mosfet::Level1Record;
use crate::device::semiconductor::PreparedDiode;
use crate::device::{Diode, Jfet, NonlinearConvergenceCriteria, NonlinearDevice, Vdmos};
use crate::solver::StaticMatrix;

/// Diodes evaluated as one piece of work: some microseconds,
/// long beside handing it to a thread and short beside the whole load.
const DEVICES_PER_BATCH: usize = 32;
/// The same of the transistors, which take less time each.
pub(super) const TRANSISTORS_PER_PIECE: usize = 64;
/// Transistors whose truncation error is tested, or whose charges are
/// accepted, as one piece of work.
const TRANSISTORS_PER_BATCH: usize = 256;
/// Devices from which sharing their load saves more than handing it out
/// costs, also where most of them repeat what they had.
const WORTH_SHARING: usize = 1536;

/// How far from a step's solution an iterate may be that is taken for it by
/// that distance, as a part of the tolerance of each unknown. A step's
/// truncation error is allowed several times that tolerance.
const LEFT_WHERE_SOLVED: Value = 1.0e-4;

/// By how much of its own size a device's conductance may have changed since
/// the matrix was factored for those factors to serve another iterate.
const SERVICEABLE_DRIFT: Value = 0.2;
/// The part of the distance to the solution a solve over such factors may
/// leave. A larger one says that they do not suit the circuit.
const LEFT_BY_KEPT_FACTORS: Value = 0.25;
/// What is kept from one measurement to the next of how much solves over such
/// factors leave, so that few steps need another iterate for having tried.
const REMEMBERED: Value = 0.99;
/// The part of what a solved step may leave that such a solve is to leave at
/// the least for its measurement to tell something of the factors.
const TELLING: Value = 0.01;
/// What such a solve is taken to leave, before one was measured and at the
/// least: the part of its correction by which the conductances changed.
const LEAST_LEVERAGE: Value = 1.0;

/// A matrix value takes a device's conductance with its sign turned where
/// this bit is set.
pub(super) const NEGATED: u32 = 1 << 31;

/// The voltage the changing current of one winding induces in a winding: in
/// itself through its inductance, or in one it is coupled to through their
/// mutual inductance.
struct Induction {
    /// The row of the winding it is induced in.
    row: usize,
    /// The winding whose current changes, and that current's unknown.
    winding: usize,
    current: usize,
    inductance: Value,
    /// Whether the two are the same. The voltage before the step, which the
    /// rule may ask for, is all of a winding's.
    own: bool,
    /// The matrix value of `row` and `current`.
    offset: usize,
}

/// Where a switch between two resistances is.
struct SwitchPlace {
    nodes: [NodeId; 2],
    /// The unknown that is its current, where its conductance is so far from
    /// those beside it that the two cannot be added.
    current: Option<usize>,
}

/// The conductances kept of each switch: its own, and the resistance beside
/// it in the row of its current, that row scaled by the larger of one and the
/// conductance.
const PER_SWITCH: usize = 2;

/// A diode at an iterate.
#[derive(Clone, Copy, Default)]
pub(super) struct Junction {
    pub(super) voltage: Value,
    pub(super) charge: Value,
    pub(super) charge_current: Value,
}

/// The conductances kept of each diode: of its charge, and of its current
/// where its Newton limiter put it.
const PER_JUNCTION: usize = 2;

/// The accepted histories the devices integrate their charges from.
#[derive(Clone, Copy)]
pub(super) struct DeviceHistories<'a> {
    pub(super) bjt: &'a BjtTransientHistory,
    pub(super) diode: &'a DiodeTransientHistory,
    pub(super) mosfet: &'a MosfetTransientHistory,
    pub(super) vdmos: &'a VdmosTransientHistory,
    pub(super) jfet: &'a JfetTransientHistory,
}

/// Matrix values with the rounding remainder of each. A 1 mOhm link's 1000 S
/// diagonal rounds away the picosiemens beside it, and a solve refined against
/// the rounded sums alone settles on a circuit the stamps do not describe.
#[derive(Clone)]
struct ExactValues {
    values: Vec<Value>,
    remainders: Vec<Value>,
}

/// The sums of a circuit whose work is not shared among threads, each kind in
/// one pass over its entries, [`in_rounds`].
struct Passes {
    /// The row, the column and the value of the fixed matrix entries.
    fixed: Vec<(u32, (u32, Value))>,
    /// The row of each term, and the term, in the rows without a behavioral
    /// source.
    terms: Vec<(u32, u32)>,
    /// The other rows, and their terms.
    behavioral_rows: Vec<u32>,
    behavioral_terms: Vec<(u32, u32)>,
    /// The offset of the matrix value and the source of what a device adds.
    entries: Vec<(u32, u32)>,
    /// What the fixed products of each row lost to rounding, and that of each
    /// of the behavioral ones.
    tails: Vec<Value>,
    behavioral_tails: Vec<Value>,
}

impl Passes {
    /// Sum the residual of every row, as [`subtract_products`] and
    /// [`NetworkLoad::add_currents_to`] do.
    fn sum_residual(
        &mut self,
        (sources, source_tails): (&[Value], &rustc_hash::FxHashMap<usize, Value>),
        solution: &[Value],
        currents: &[Value],
        residual: &mut [Value],
    ) {
        residual.copy_from_slice(sources);
        let tails = &mut self.tails[..residual.len()];
        tails.fill(0.0);
        for &(row, (column, factor)) in &self.fixed {
            let value = solution[column as usize];
            let product = -(factor * value);
            let (total, mut remainder) = two_sum(residual[row as usize], product);
            residual[row as usize] = total;
            // An incidence of one multiplies exactly.
            if factor.abs() != 1.0 {
                tails[row as usize] += remainder;
                remainder = (-factor).mul_add(value, -product);
            }
            tails[row as usize] += remainder;
        }
        self.behavioral_tails.clear();
        for &row in &self.behavioral_rows {
            let tail = std::mem::take(&mut tails[row as usize]);
            let of_sources = source_tails.get(&(row as usize)).copied();
            (self.behavioral_tails).push(tail + of_sources.unwrap_or_default());
        }
        for (residual, tail) in residual.iter_mut().zip(&*tails) {
            *residual += *tail;
        }
        for &(row, term) in &self.terms {
            let current = currents[(term & !LEAVES) as usize];
            residual[row as usize] += negated_where_marked(current, term);
        }
        if self.behavioral_rows.is_empty() {
            return;
        }
        for (&row, &tail) in self.behavioral_rows.iter().zip(&self.behavioral_tails) {
            tails[row as usize] = tail;
        }
        for &(row, term) in &self.behavioral_terms {
            let current = currents[(term & !LEAVES) as usize];
            let current = negated_where_marked(current, term);
            let (total, remainder) = two_sum(residual[row as usize], current);
            residual[row as usize] = total;
            tails[row as usize] += remainder;
        }
        for &row in &self.behavioral_rows {
            residual[row as usize] += tails[row as usize];
        }
    }
}

/// The branches of a circuit other than its devices, over a step and at an
/// iterate.
struct Branches<'a> {
    resistors: &'a Resistors,
    capacitors: &'a Capacitors,
    inductors: &'a Inductors,
    inductions: &'a [Induction],
    step: (&'a CompanionCoefficients, Value),
    solution: &'a [Value],
}

impl Branches<'_> {
    /// Take the currents through the resistors from the `first` on.
    fn along_resistors(&self, first: usize, currents: &mut [Value]) {
        let solution = self.solution;
        for ((current, stamp), conductance) in (currents.iter_mut())
            .zip(&self.resistors.stamps[first..])
            .zip(&self.resistors.conductances[first..])
        {
            let (positive, negative) = ends(stamp);
            *current = conductance * (at(solution, positive) - at(solution, negative));
        }
    }

    /// Take the currents through the capacitors from the `first` on.
    fn along_capacitors(&self, first: usize, currents: &mut [Value]) {
        let ((coeff, dt), solution, capacitors) = (self.step, self.solution, self.capacitors);
        for (((((current, stamp), &capacitance), &v_prev), &v_prev_prev), &i_prev) in (currents
            .iter_mut())
        .zip(&capacitors.stamps[first..])
        .zip(&capacitors.capacitances[first..])
        .zip(&capacitors.v_prev[first..])
        .zip(&capacitors.v_prev_prev[first..])
        .zip(&capacitors.i_prev[first..])
        {
            let (positive, negative) = ends(stamp);
            let voltage = at(solution, positive) - at(solution, negative);
            *current =
                coeff.capacitor_current(capacitance, dt, voltage, v_prev, v_prev_prev, i_prev);
        }
    }

    /// Take the voltages induced across the windings from the `first` on.
    fn across_windings(&self, first: usize, voltages: &mut [Value]) {
        let ((coeff, dt), inductors) = (self.step, self.inductors);
        for (voltage, induction) in voltages.iter_mut().zip(&self.inductions[first..]) {
            let winding = induction.winding;
            let derivative = coeff.inductor_charge_derivative_correction(
                induction.inductance,
                dt,
                self.solution[induction.current],
                inductors.i_prev[winding],
                inductors.i_prev_prev[winding],
            );
            *voltage = if induction.own && coeff.coeff_i_n != 0.0 {
                derivative - coeff.coeff_i_n * inductors.v_prev[winding]
            } else {
                derivative
            };
        }
    }
}

/// The load of one transient. See the module's documentation.
pub(super) struct NetworkLoad {
    /// The threads a large circuit's work is shared among.
    team: Option<SharedTeam>,
    /// The constant stamps that are not resistors. The values of a row add up
    /// exactly.
    fixed: Rows<(u32, Value)>,
    fixed_values: ExactValues,
    fixed_rhs: Vec<Value>,
    /// The stored columns and offsets of each matrix row.
    layout: Rows<(u32, u32)>,
    /// The currents summed in each row: resistors, then capacitors, then
    /// diodes, then the terminals of the MOS transistors, then the
    /// [`bipolar_load::CURRENTS`] of each bipolar one, then the
    /// [`channel_load::CURRENTS`] of each of the channels, then the values of
    /// the behavioral sources. Between the capacitors and the diodes are the
    /// induced voltages, which the rows of the windings sum, the leads and the
    /// switches.
    terms: Rows<u32>,
    /// Where one thread sums the rows and the matrix.
    passes: Option<Passes>,
    inductions: Vec<Induction>,
    /// The constant conductances within the transistors that are channels.
    leads: Vec<Lead>,
    switches: Vec<SwitchPlace>,
    /// The anode and cathode of each diode.
    junction_nodes: Vec<[NodeId; 2]>,
    /// Of each diode, where its bottom junction is all that conducts.
    prepared: Vec<Option<PreparedDiode>>,
    transistors: Vec<TransistorPlace>,
    /// The nodes of each, close together: every iterate asks of every
    /// transistor whether they moved.
    terminals: Vec<Terminals>,
    bipolars: Vec<BipolarPlace>,
    channels: Channels,
    /// See [`TransistorEvaluation::cards`].
    cards: Vec<Option<Level1Record>>,
    /// The transistors whose gates hold charge, in runs of at most
    /// [`TRANSISTORS_PER_BATCH`].
    charged: Vec<Range<usize>>,
    behavioral: BehavioralPlaces,
    /// Of a circuit of resistors, capacitors, windings and independent
    /// sources alone.
    passive: Option<RowSums>,
    /// Step gain at which a volt's rounding on the largest capacitor
    /// reaches a fraction of the current tolerance.
    min_recovery_gain: Value,
    high_bias: bool,
    /// The matrix values the devices' conductances fall on.
    entries: DeviceEntries,
    /// Where the currents of the switches, the diodes and the transistors and
    /// the values of the behavioral sources begin.
    first_switch: usize,
    first_junction: usize,
    first_terminal: usize,
    first_bipolar: usize,
    first_channel: usize,
    first_behavioral: usize,
    /// Where the slopes of the channels and of the behavioral sources begin
    /// among the conductances.
    first_channel_slope: usize,
    first_behavioral_slope: usize,

    // The attempted step.
    coeff: CompanionCoefficients,
    dt: Value,
    time: Value,
    source_voltages: Vec<Value>,
    sources: Vec<Value>,
    source_tails: rustc_hash::FxHashMap<usize, Value>,
    /// The matrix without the devices, and the capacitor gain it holds.
    base: ExactValues,
    base_gain: Option<Value>,

    // The last evaluation, and the iterate of the one before.
    solution: Vec<Value>,
    previous: Vec<Value>,
    evaluated: bool,
    /// Whether the step is still the same since then, and nothing but this
    /// load has moved a device.
    undisturbed: bool,
    /// The nodes, ground first, whose voltages the latest evaluation changed.
    moved: Vec<bool>,
    /// Of each transistor.
    kept: Vec<Kept>,
    currents: Vec<Value>,
    /// [`PER_JUNCTION`] of each diode, then the [`SLOPES`] of each MOS
    /// transistor, then the [`bipolar_load::SLOPES`] of each bipolar one, then
    /// the [`channel_load::SLOPES`] of each of the channels, then the slopes of
    /// each behavioral source, then [`PER_SWITCH`] of each switch.
    conductances: Vec<Value>,
    junctions: Vec<Junction>,
    charges: Vec<TransistorCharges>,
    bipolar_charges: Vec<BipolarCharges>,
    /// Of each batch of diodes, then of bipolar transistors, then of channels,
    /// then of MOS transistors.
    settled: Vec<Settled>,
    /// Whether no switch changed, where the evaluation was to judge that.
    switches_settled: bool,
    /// Whether the linearization of every behavioral source foretold its value.
    behavioral_settled: bool,
    /// Whether the diodes' conductances and currents are the limiter's.
    junctions_limited: bool,
    /// Whether that was so of the last assembled system.
    limiter_shaped_matrix: bool,
    /// The residual `b - A*x` at `solution`, once formed.
    residual: Vec<Value>,
    residual_formed: bool,
    /// What the accuracy test of an accepted step says of it, once asked.
    judged: Option<Balance>,
    /// The Newton correction at `solution`, where [`Self::is_solved`] asked for
    /// it, and its size.
    left: Vec<Value>,
    left_size: Option<Value>,
    factors: KeptFactors,
}

#[cfg(test)]
thread_local! {
    /// Has every iterate of a run solved over factors of its own.
    pub(super) static FACTORS_WITHHELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The factors of an earlier iterate's matrix, which a later one may be solved
/// over: a step hardly changes the conductance of most devices, and an iterate
/// ends a step by its measured distance from the solution, whatever led to it.
#[derive(Default)]
struct KeptFactors {
    allowed: bool,
    /// The assembly of the matrix they are of, with the capacitor gain and the
    /// conductances it holds.
    assembly: Option<u64>,
    gain: Value,
    conductances: Vec<Value>,
    /// Whether they were found not to suit the step.
    refused: bool,
    /// A conductance below this says little: every junction has it beside it.
    gmin: Value,
    /// While the system at hand is to be solved over them, how much the
    /// conductances have changed.
    drift: Option<Value>,
    /// The size of the correction the last such solve gave.
    correction: Value,
    /// That of the first solve of the last step, whatever its factors, and
    /// whether the step at hand has yet to have one.
    first_correction: Value,
    awaits_first: bool,
    /// How many times the part of the correction by which the conductances
    /// changed such solves leave in this circuit, as they were measured.
    leverage: Value,
}

impl KeptFactors {
    /// How far the conductances may have changed for a solve that gives a
    /// correction of `size`.
    fn serviceable_drift(&self, size: Value) -> Value {
        let leaves = self.leverage * size;
        if leaves * SERVICEABLE_DRIFT <= LEFT_WHERE_SOLVED {
            SERVICEABLE_DRIFT
        } else {
            LEFT_WHERE_SOLVED / leaves
        }
    }

    /// The largest change of one of `conductances` since the factors were
    /// made, as a part of what it was. None where it is more than `most`.
    fn drift(&self, conductances: &[Value], most: Value) -> Option<Value> {
        let mut drift = 0.0;
        for (now, before) in conductances.iter().zip(&self.conductances) {
            let (change, size) = ((now - before).abs(), before.abs() + self.gmin);
            if change <= drift * size {
                continue;
            }
            drift = change / size;
            // A conductance that is no number has no change either.
            if drift.partial_cmp(&most).is_none_or(Ordering::is_gt) {
                return None;
            }
        }
        Some(drift)
    }

    /// Learn from a solve over the factors that left `left` of its correction.
    fn learn(&mut self, drift: Value, left: Value) {
        self.refused =
            left > LEFT_BY_KEPT_FACTORS * self.correction && self.correction > LEFT_WHERE_SOLVED;
        // What is left where next to nothing should be is the rounding of the
        // residual, and says nothing of the factors.
        let measured = left / (drift * self.correction).max(TELLING * LEFT_WHERE_SOLVED);
        if measured.is_finite() {
            self.leverage = (measured.max(REMEMBERED * self.leverage)).max(LEAST_LEVERAGE);
        }
    }
}

/// One piece of an evaluation, with the part of the arrays it fills.
enum Piece<'a> {
    Resistors {
        first: usize,
        currents: &'a mut [Value],
    },
    Capacitors {
        first: usize,
        currents: &'a mut [Value],
    },
    Inductions {
        first: usize,
        voltages: &'a mut [Value],
    },
    Diodes(DiodePiece<'a>),
    Bipolars(BipolarPiece<'a>),
    Vdmoses(FamilyPiece<'a, Vdmos>),
    Jfets(FamilyPiece<'a, Jfet>),
    Transistors(TransistorPiece<'a>),
}

struct DiodePiece<'a> {
    first: usize,
    devices: &'a mut [Diode],
    junctions: &'a mut [Junction],
    conductances: &'a mut [Value],
    currents: &'a mut [Value],
    settled: &'a mut Settled,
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

/// The nodes a resistor or capacitor joins.
#[inline]
fn ends(stamp: &TwoTerminalStamp) -> (NodeId, NodeId) {
    (stamp.pp.row, stamp.nn.row)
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
        let numerical = engine.config.resolved_transient_numerical_policy();
        if numerical.nonlinear == NonlinearPolicy::Xyce || !circuit.has_network_transient_load() {
            return None;
        }
        let (resistors, capacitors) = (&circuit.resistors, &circuit.capacitors);
        let (diodes, mosfets) = (&circuit.diodes.devices, &circuit.mosfets.devices);
        let bipolars = BipolarPlace::all(circuit)?;
        let channels = Channels::of(circuit)?;
        let leads: Vec<_> = channels.leads().collect();
        let first_induction = resistors.stamps.len() + capacitors.stamps.len();
        let first_lead = first_induction
            + circuit.inductors.branch_indices.len()
            + 2 * circuit.coupled_inductor_pairs.len();
        let first_switch = first_lead + leads.len();
        let switches = switches(circuit);
        let first_junction = first_switch + switches.len();
        let first_terminal = first_junction + diodes.len();
        let first_bipolar = first_terminal + TERMINALS * mosfets.len();
        let first_channel = first_bipolar + bipolar_load::CURRENTS * bipolars.len();
        let first_behavioral = first_channel + channel_load::CURRENTS * channels.len();
        let behavioral = BehavioralPlaces::of(engine, circuit);
        let branches = first_behavioral + behavioral.len();
        let first_slope = PER_JUNCTION * diodes.len();
        let first_bipolar_slope = first_slope + SLOPES * mosfets.len();
        let first_channel_slope = first_bipolar_slope + bipolar_load::SLOPES * bipolars.len();
        let first_behavioral_slope = first_channel_slope + channel_load::SLOPES * channels.len();
        let first_switched = first_behavioral_slope + behavioral.slopes();
        let conductances = first_switched + PER_SWITCH * switches.len();
        let largest = matrix.values_mut().len().max(branches).max(conductances);
        if largest >= LEAVES as usize {
            return None;
        }

        rhs.fill(0.0);
        let gmin = baseline_diag_gmin.max(0.0);
        let (values, remainders) = matrix.stamped_exactly(|matrix| {
            Engine::stamp_nodal_gmin_stage(circuit, matrix, gmin, baseline_diag_gmin);
            circuit.stamp_transient_linear_without_resistors_direct(matrix, rhs);
            circuit.stamp_winding_incidence(matrix);
            for switch in &switches {
                let Some(current) = switch.current else {
                    continue;
                };
                for (node, sign) in switch.nodes.into_iter().zip([1.0, -1.0]) {
                    if node > 0 {
                        matrix.add(node - 1, current, sign);
                    }
                }
            }
            BehavioralPlaces::stamp_incidence(circuit, matrix);
        });
        let size = rhs.len();
        let stored: Vec<_> = matrix.stored_entries().collect();
        let fixed = exact_rows(size, &stored, &remainders);
        let mut fixed_values = ExactValues { values, remainders };
        for (stamp, &conductance) in resistors.stamps.iter().zip(&resistors.conductances) {
            fixed_values.add_two_terminal(stamp, conductance);
        }
        for &([positive, negative], conductance) in &leads {
            for (row, column, value) in [
                (positive, positive, conductance),
                (positive, negative, -conductance),
                (negative, positive, -conductance),
                (negative, negative, conductance),
            ] {
                if row > 0 && column > 0 {
                    fixed_values.add(matrix.get_index(row - 1, column - 1)?.0, value);
                }
            }
        }

        let inductions = inductions(circuit, matrix)?;
        debug_assert_eq!(first_induction + inductions.len(), first_lead);
        let junction_nodes: Vec<_> = (diodes.iter())
            .map(|diode| [diode.node_anode, diode.node_cathode])
            .collect();
        let transistors: Vec<_> = mosfets.iter().map(TransistorPlace::of).collect();
        let mut row_terms = vec![Vec::new(); size];
        let linear = resistors.stamps.iter().chain(&capacitors.stamps).map(ends);
        add_branch_terms(&mut row_terms, 0, linear);
        for (index, induction) in (first_induction..).zip(&inductions) {
            row_terms[induction.row].push(index as u32);
        }
        let through = leads.iter().map(|&(nodes, _)| nodes.into());
        add_branch_terms(&mut row_terms, first_lead, through);
        for (index, switch) in (first_switch..).zip(&switches) {
            if let Some(current) = switch.current {
                row_terms[current].push(index as u32 | LEAVES);
            } else {
                add_branch_terms(&mut row_terms, index, [switch.nodes.into()]);
            }
        }
        let through = junction_nodes
            .iter()
            .map(|&[anode, cathode]| (anode, cathode));
        add_branch_terms(&mut row_terms, first_junction, through);
        let active: Vec<_> = transistors.iter().map(TransistorPlace::active).collect();
        for (index, (transistor, (_, carries))) in transistors.iter().zip(&active).enumerate() {
            for (terminal, &node) in transistor.nodes.iter().enumerate() {
                if node > 0 && carries[terminal] {
                    let current = first_terminal + TERMINALS * index + terminal;
                    row_terms[node - 1].push(current as u32 | LEAVES);
                }
            }
        }
        for (index, bipolar) in bipolars.iter().enumerate() {
            bipolar.add_terms(
                &mut row_terms,
                first_bipolar + bipolar_load::CURRENTS * index,
            );
        }
        channels.add_terms(&mut row_terms, first_channel);
        behavioral.add_terms(&mut row_terms, first_behavioral);

        // What falls on each stored value, in the order it is added.
        let mut entries = Vec::new();
        for (index, &nodes) in junction_nodes.iter().enumerate() {
            let [anode, cathode] = nodes;
            if anode == cathode {
                continue;
            }
            for conductance in 0..PER_JUNCTION {
                let source = (PER_JUNCTION * index + conductance) as u32;
                for (row, column) in [
                    (anode, anode),
                    (anode, cathode),
                    (cathode, anode),
                    (cathode, cathode),
                ] {
                    if row > 0 && column > 0 {
                        let offset = matrix.get_index(row - 1, column - 1)?.0 as u32;
                        let sign = if row == column { 0 } else { NEGATED };
                        entries.push((offset, source | sign));
                    }
                }
            }
        }
        for (index, (transistor, (conducts, _))) in transistors.iter().zip(&active).enumerate() {
            for (row, &row_node) in transistor.nodes.iter().enumerate() {
                for (column, &column_node) in transistor.nodes.iter().enumerate() {
                    let slope = TERMINALS * row + column;
                    if row_node > 0 && column_node > 0 && conducts[slope] {
                        let offset = matrix.get_index(row_node - 1, column_node - 1)?.0 as u32;
                        entries.push((offset, (first_slope + SLOPES * index + slope) as u32));
                    }
                }
            }
        }
        for (index, bipolar) in bipolars.iter().enumerate() {
            let first = first_bipolar_slope + bipolar_load::SLOPES * index;
            bipolar.add_entries(matrix, &mut entries, first, NEGATED)?;
        }
        channels.add_entries(matrix, &mut entries, first_channel_slope, NEGATED)?;
        behavioral.add_entries(matrix, first_behavioral_slope, &mut entries)?;

        for (index, switch) in switches.iter().enumerate() {
            let own = (first_switched + PER_SWITCH * index) as u32;
            let [positive, negative] = switch.nodes;
            if positive == negative && switch.current.is_none() {
                continue;
            }
            let rows = if let Some(current) = switch.current {
                entries.push((
                    matrix.get_index(current, current)?.0 as u32,
                    (own + 1) | NEGATED,
                ));
                [(current + 1, 0), (0, 0)]
            } else {
                [(positive, 0), (negative, NEGATED)]
            };
            for (row, turned) in rows {
                for (column, sign) in [(positive, turned), (negative, turned ^ NEGATED)] {
                    if row > 0 && column > 0 {
                        let offset = matrix.get_index(row - 1, column - 1)?.0 as u32;
                        entries.push((offset, own | sign));
                    }
                }
            }
        }

        let batches = diodes.len().div_ceil(DEVICES_PER_BATCH)
            + bipolars.len().div_ceil(DEVICES_PER_BATCH)
            + channels.batches()
            + mosfets.len().div_ceil(TRANSISTORS_PER_PIECE);
        let devices = diodes.len() + bipolars.len() + channels.len() + mosfets.len();
        let shares = devices >= WORTH_SHARING;
        let passive = (branches == first_lead && conductances == 0).then(|| {
            let inductions = inductions.iter();
            let inductions = inductions.map(|winding| (winding.row, winding.inductance));
            RowSums::of(circuit, &fixed, size, inductions)
        });
        let terms = Rows::of(row_terms);
        let entries = DeviceEntries::of(entries, fixed_values.values.len());
        let passes = (!shares).then(|| {
            let (of_behavioral, others): (Vec<_>, Vec<_>) =
                (terms.iter()).partition(|(_, own)| ends_behavioral(own, first_behavioral));
            Passes {
                fixed: in_rounds(fixed.iter()),
                terms: in_rounds(others.into_iter()),
                behavioral_rows: of_behavioral.iter().map(|&(row, _)| row).collect(),
                behavioral_terms: in_rounds(of_behavioral.into_iter()),
                entries: entries.in_rounds(),
                tails: vec![0.0; size],
                behavioral_tails: Vec::new(),
            }
        });
        // On each node the R and C terms come first. A diode or a
        // transistor elsewhere does not prevent balancing a clean plate.
        // If no plate has a usable end, keep the ordinary fast path.
        let clean = |node: usize| {
            node > 0
                && terms
                    .row(node - 1)
                    .last()
                    .is_some_and(|term| (term & !LEAVES) < first_induction as u32)
        };
        let mut largest_plate = 0.0_f64;
        for (stamp, &c) in capacitors.stamps.iter().zip(&capacitors.capacitances) {
            if c.abs() > largest_plate {
                let (p, n) = ends(stamp);
                if p != n && (passive.is_some() || clean(p) || clean(n)) {
                    largest_plate = c.abs();
                }
            }
        }
        Some(Self {
            team: shares.then(|| matrix.team().clone()),
            fixed,
            passes,
            base: fixed_values.clone(),
            entries,
            fixed_values,
            fixed_rhs: rhs.to_vec(),
            layout: stored_columns(size, &stored),
            terms,
            inductions,
            leads,
            switches,
            junction_nodes,
            prepared: diodes.iter().map(PreparedDiode::of).collect(),
            charges: vec![TransistorCharges::default(); transistors.len()],
            charged: charged_runs(&transistors),
            terminals: transistors.iter().map(Terminals::of).collect(),
            cards: cards(mosfets, &transistors),
            transistors,
            bipolar_charges: vec![BipolarCharges::default(); bipolars.len()],
            bipolars,
            channels,
            first_switch,
            passive,
            high_bias: false,
            min_recovery_gain: engine.current_abstol() / (32.0 * Value::EPSILON) / largest_plate,
            behavioral,
            first_junction,
            first_terminal,
            first_bipolar,
            first_channel,
            first_behavioral,
            first_channel_slope,
            first_behavioral_slope,
            coeff: CompanionCoefficients::backward_euler(),
            dt: 0.0,
            time: 0.0,
            source_voltages: Vec::with_capacity(circuit.voltage_sources.len()),
            sources: vec![0.0; size],
            source_tails: Default::default(),
            base_gain: None,
            solution: Vec::with_capacity(size),
            previous: Vec::with_capacity(size),
            evaluated: false,
            undisturbed: false,
            moved: Vec::with_capacity(size + 1),
            kept: vec![Kept::Nothing; mosfets.len()],
            currents: vec![0.0; branches],
            conductances: vec![0.0; conductances],
            junctions: vec![Junction::default(); diodes.len()],
            settled: vec![Settled::NOT; batches],
            switches_settled: false,
            behavioral_settled: false,
            junctions_limited: false,
            limiter_shaped_matrix: false,
            left: Vec::with_capacity(size),
            left_size: None,
            factors: KeptFactors {
                gmin: engine
                    .effective_device_junction_gmin(engine.config.convergence_config.gmin_target),
                leverage: LEAST_LEVERAGE,
                ..KeptFactors::default()
            },
            judged: None,
            residual: vec![0.0; size],
            residual_formed: false,
        })
    }

    /// The threads the load is shared among, if it is. Work beside a load that
    /// is not would keep them watching for more all through the run.
    pub(super) fn team(&self) -> Option<&SharedTeam> {
        self.team.as_ref()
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
        self.undisturbed = false;
        self.residual_formed = false;
        self.factors.refused = false;
        self.factors.awaits_first = true;
        self.high_bias = false;
        (self.coeff, self.dt, self.time) = (*coeff, dt, time);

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
        self.source_tails.clear();
        self.source_tails
            .extend(circuit.current_sources.transient_rhs_with_tails(
                &mut self.sources,
                time,
                source_time_side,
                !self.behavioral.is_empty(),
            ));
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
        for induction in &self.inductions {
            let resistance = coeff.inductor_req(induction.inductance, dt);
            self.base.add(induction.offset, -resistance);
        }
    }

    /// Fold the bias check into the usual non-finite guard. A capacitor
    /// well resolved around a volt can lose an entire current on a high
    /// common-mode voltage. A value below this bound is also finite.
    pub(super) fn solution_is_finite(&mut self, circuit: &CircuitData, x: &[Value]) -> bool {
        if !self.high_bias
            && self.min_recovery_gain.is_finite()
            && let Some(gain) = self.base_gain
            && gain.abs() < self.min_recovery_gain
        {
            let limit = self.min_recovery_gain / gain.abs();
            let (voltages, currents) = x.split_at(circuit.num_nodes());
            if voltages.iter().all(|v| v.abs() < limit) {
                return currents.iter().all(|i| i.is_finite());
            }
            self.high_bias = true;
        }
        x.iter().all(|v| v.is_finite())
    }

    /// Only a fully passive load takes the extra solve or serves as
    /// the whole device state on the incoming side of an event.
    pub(super) fn checks_capacitor_currents(&self) -> bool {
        self.passive.is_some() && self.capacitor_current_at_risk()
    }

    fn capacitor_current_at_risk(&self) -> bool {
        self.base_gain
            .is_some_and(|gain| self.high_bias || gain.abs() >= self.min_recovery_gain)
    }

    /// A capacitor's voltage change can round away while each other
    /// current at one terminal is well resolved. Use only rows whose
    /// currents are known without another nonlinear device evaluation.
    /// Recover the missing digits before the next step uses the charge
    /// and current histories.
    pub(super) fn recover_capacitor_currents(&self, circuit: &mut CircuitData, x: &[Value]) {
        for (index, state) in self.capacitor_corrections(circuit, x, None) {
            circuit.capacitors.v_prev[index] = state.voltage;
            circuit.capacitors.i_prev[index] = state.current;
        }
    }

    /// Read the trial before the history rotates, or the accepted point
    /// after it rotates. In either case every estimate uses the original
    /// currents, independent of the order in which plates are visited.
    pub(super) fn capacitor_corrections(
        &self,
        circuit: &CircuitData,
        x: &[Value],
        trial: Option<&[CapacitorAcceptedState]>,
    ) -> Vec<(usize, CapacitorAcceptedState)> {
        if !self.capacitor_current_at_risk() {
            return Vec::new();
        }
        let caps = &circuit.capacitors;
        let previous = if trial.is_some() {
            &caps.v_prev
        } else {
            &caps.v_prev_prev
        };
        let state = |index: usize| match trial {
            Some(states) => states[index],
            None => CapacitorAcceptedState {
                voltage: caps.v_prev[index],
                current: caps.i_prev[index],
            },
        };
        let mut recovered = Vec::new();
        for (index, stamp) in caps.stamps.iter().enumerate() {
            let (p, n) = ends(stamp);
            let geq = self.coeff.capacitor_geq(caps.capacitances[index], self.dt);
            if p == n || geq == 0.0 || !geq.is_finite() {
                continue;
            }
            let current = state(index).current;
            let resolution = Value::EPSILON
                * geq.abs()
                * (at(x, p).abs() + at(x, n).abs() + previous[index].abs());
            if !resolution.is_finite() || resolution <= 1e-6 * current.abs() {
                continue;
            }
            let parallel = |other| {
                let (a, b) = ends(&caps.stamps[other]);
                (a, b) == (p, n) || (a, b) == (n, p)
            };
            let r = &circuit.resistors;
            let mut parallel_plates = false;
            let mut estimate = |node: usize| {
                let row = node.checked_sub(1)?;
                let (mut sum, mut tail) = (0.0, 0.0);
                let mut gross = 0.0;
                let mut total = caps.capacitances[index];
                // Device terms follow the capacitors. Reject them before
                // walking a potentially long list of resistors.
                for &term in self.terms.row(row).iter().rev() {
                    let slot = (term & !LEAVES) as usize;
                    let value = if let Some(other) = slot.checked_sub(r.len()) {
                        if other >= caps.stamps.len() {
                            return None;
                        }
                        if other == index {
                            continue;
                        }
                        if parallel(other) {
                            // Parallel linear plates see the same derivative.
                            // Only their last member balances the whole set.
                            if other > index
                                || caps.capacitances[other] <= 0.0
                                || caps.capacitances[index] <= 0.0
                                || caps.ic[other].is_some()
                                || caps.ic[index].is_some()
                                || caps.is_internal(other)
                                || caps.is_internal(index)
                            {
                                return None;
                            }
                            parallel_plates = true;
                            total += caps.capacitances[other];
                            continue;
                        }
                        if caps.capacitances[other].abs() >= 1e-6 * caps.capacitances[index].abs() {
                            return None;
                        }
                        let (a, b) = ends(&caps.stamps[other]);
                        let g = self.coeff.capacitor_geq(caps.capacitances[other], self.dt);
                        gross +=
                            g.abs() * (at(x, a).abs() + at(x, b).abs() + previous[other].abs());
                        state(other).current
                    } else {
                        let (a, b) = ends(&r.stamps[slot]);
                        let g = r.conductances[slot];
                        gross += g.abs() * (at(x, a).abs() + at(x, b).abs());
                        g * (at(x, a) - at(x, b))
                    };
                    crate::numerics::compensated_add(
                        &mut sum,
                        &mut tail,
                        negated_where_marked(value, term),
                    );
                }
                let fixed = self.fixed.row(row);
                let (base, rest) = subtract_products(self.sources[row], fixed, x);
                for &(col, factor) in fixed {
                    gross += (factor * x[col as usize]).abs();
                }
                gross += self.sources[row].abs();
                crate::numerics::compensated_add(&mut sum, &mut tail, base);
                let lead = sum + (tail + rest);
                let share = caps.capacitances[index] / total;
                let amps = if node == p {
                    lead * share
                } else {
                    -lead * share
                };
                let difference = (amps - current).abs();
                let uncertainty = 8.0 * Value::EPSILON * gross * share;
                // Even the tightest nonempty linear row certificate
                // admits a little more than the final voltage rounding.
                let bound = rspice_matrix::certified_backward_error(1) / Value::EPSILON;
                (total.is_finite()
                    && gross > 0.0
                    && difference > uncertainty
                    && uncertainty < 0.01 * resolution
                    && difference <= bound * resolution)
                    .then_some((uncertainty, node, lead, total, difference))
            };
            let best = if p == 0 || n == 0 {
                // A grounded plate has only one usable row.
                estimate(p.max(n)).filter(|e| e.4 <= 16.0 * resolution)
            } else {
                let estimates = [estimate(p), estimate(n)];
                // Beyond the final rounding, require two independent leads
                // that agree within their own rounding and the tightest
                // per-row solve certificate, as with a pair of meters.
                let agree = match estimates {
                    [Some((u, _, a, _, _)), Some((v, _, b, _, _))] => {
                        let error =
                            rspice_matrix::certified_backward_error(1) * (a.abs() + b.abs());
                        (a + b).abs() <= u + v + error
                    }
                    _ => false,
                };
                estimates
                    .into_iter()
                    .flatten()
                    .filter(|e| agree || e.4 <= 16.0 * resolution)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
            };
            if let Some((_, node, lead, total, _)) = best {
                // The companion has slope geq. Adjust the stored drop
                // without changing either published terminal voltage.
                let mut save = |k: usize, amps: Value, g: Value| {
                    let original = state(k);
                    let voltage = original.voltage + (amps - original.current) / g;
                    if voltage.is_finite() {
                        let repaired = CapacitorAcceptedState {
                            voltage,
                            current: amps,
                        };
                        recovered.push((k, repaired));
                    }
                };
                if !parallel_plates {
                    save(index, if node == p { lead } else { -lead }, geq);
                    continue;
                }
                for &term in self.terms.row(node - 1).iter().rev() {
                    let Some(k) = ((term & !LEAVES) as usize).checked_sub(r.len()) else {
                        break;
                    };
                    if parallel(k) {
                        let c = caps.capacitances[k];
                        let amps = -negated_where_marked(lead * (c / total), term);
                        let g = self.coeff.capacitor_geq(c, self.dt);
                        save(k, amps, g);
                    }
                }
            }
        }
        recovered
    }

    /// The voltage of every independent voltage source at the attempted time.
    pub(super) fn source_voltages(&self) -> &[Value] {
        &self.source_voltages
    }

    /// Whether the last evaluation was of `solution` in this attempt.
    fn holds(&self, solution: &[Value]) -> bool {
        self.evaluated && self.solution == solution
    }

    /// Move every device to `solution` and take its currents and charges, and
    /// the current of every other branch, there. `criteria` has it judge
    /// whether the devices have converged. It fails, before it moves one,
    /// where a behavioral source has no finite value or slope.
    pub(super) fn evaluate(
        &mut self,
        circuit: &mut CircuitData,
        history: DeviceHistories<'_>,
        criteria: Option<NonlinearConvergenceCriteria>,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        let clock = circuit.device_evaluation_started();
        if self.passive.is_some() {
            self.evaluate_branches(circuit, solution);
            self.switches_settled = criteria.is_some();
            circuit.add_device_evaluation(clock);
            return Ok(());
        }
        let judged = std::mem::replace(&mut self.evaluated, false);
        self.behavioral_settled = self.behavioral.evaluate(
            circuit,
            solution,
            self.time,
            judged,
            &mut self.currents[self.first_behavioral..],
            &mut self.conductances[self.first_behavioral_slope..],
        )?;
        if self.transistors.is_empty() {
            // Only they ask what moved.
        } else if std::mem::replace(&mut self.undisturbed, true) {
            let moved = (self.solution.iter().zip(solution))
                .map(|(before, now)| before.to_bits() != now.to_bits());
            self.moved.clear();
            // Ground stays where it is.
            self.moved.push(false);
            self.moved.extend(moved);
        } else {
            self.kept.fill(Kept::Nothing);
        }
        // A transistor at rest carries just what its last linearization has it
        // carry, which only a tolerance of nothing refuses.
        let rest_converges = criteria.is_some_and(|criteria| {
            criteria.voltage_tolerance() > 0.0 && criteria.current_tolerance() > 0.0
        });
        std::mem::swap(&mut self.solution, &mut self.previous);
        self.solution.clear();
        self.solution.extend_from_slice(solution);
        self.residual_formed = false;
        self.junctions_limited = false;
        self.evaluated = true;
        self.evaluate_switches(circuit, criteria, solution);

        let step = EvaluationStep {
            coeff: &self.coeff,
            dt: self.dt,
            criteria,
            solution,
        };
        let (resistors, capacitors) = (&circuit.resistors, &circuit.capacitors);
        let (inductors, inductions) = (&circuit.inductors, &self.inductions);
        let branches = Branches {
            resistors,
            capacitors,
            inductors,
            inductions,
            step: (step.coeff, step.dt),
            solution,
        };
        let prepared = &self.prepared;
        let evaluation = TransistorEvaluation {
            places: &self.transistors,
            terminals: &self.terminals,
            cards: &self.cards,
            moved: &self.moved,
            rest_converges,
            step,
            history: history.mosfet,
        };
        let (diodes, mosfets) = (&mut circuit.diodes.devices, &mut circuit.mosfets.devices);
        let (bjts, places) = (&mut circuit.bjts.devices, &self.bipolars);
        let channels = (
            circuit.vdmoses.devices.as_mut_slice(),
            circuit.jfets.as_mut_slice(),
        );

        let mut currents = self.currents.as_mut_slice();
        let through_resistors = take(&mut currents, resistors.stamps.len());
        let through_capacitors = take(&mut currents, capacitors.stamps.len());
        let induced = take(&mut currents, inductions.len());
        for (current, &(nodes, conductance)) in take(&mut currents, self.leads.len())
            .iter_mut()
            .zip(&self.leads)
        {
            let [positive, negative] = nodes.map(|node| at(solution, node));
            *current = conductance * (positive - negative);
        }
        take(&mut currents, self.switches.len());
        let through_junctions = take(&mut currents, diodes.len());
        let through_mosfets = take(&mut currents, TERMINALS * mosfets.len());
        let through_bipolars = take(&mut currents, bipolar_load::CURRENTS * bjts.len());
        let mut conductances = self.conductances.as_mut_slice();
        let of_junctions = take(&mut conductances, PER_JUNCTION * diodes.len());
        let slopes = take(&mut conductances, SLOPES * mosfets.len());
        let bipolar_slopes = take(&mut conductances, bipolar_load::SLOPES * bjts.len());
        let mut settled = self.settled.as_mut_slice();
        let junctions_settled = take(&mut settled, diodes.len().div_ceil(DEVICES_PER_BATCH));
        let bipolars_settled = take(&mut settled, bjts.len().div_ceil(DEVICES_PER_BATCH));
        let channels_settled = take(&mut settled, self.channels.batches());
        let firsts = |batch: usize| (0..).step_by(batch);
        let (has_diodes, has_bipolars) = (!diodes.is_empty(), !bjts.is_empty());
        let (has_transistors, has_channels) = (!mosfets.is_empty(), self.channels.len() > 0);
        let diode_pieces = || {
            (diodes.chunks_mut(DEVICES_PER_BATCH))
                .zip(self.junctions.chunks_mut(DEVICES_PER_BATCH))
                .zip(of_junctions.chunks_mut(PER_JUNCTION * DEVICES_PER_BATCH))
                .zip(through_junctions.chunks_mut(DEVICES_PER_BATCH))
                .zip(junctions_settled)
                .zip(firsts(DEVICES_PER_BATCH))
                .map(
                    |(((((devices, junctions), conductances), currents), settled), first)| {
                        DiodePiece {
                            first,
                            devices,
                            junctions,
                            conductances,
                            currents,
                            settled,
                        }
                    },
                )
        };
        let transistor_pieces = || {
            (mosfets.chunks_mut(TRANSISTORS_PER_PIECE))
                .zip(self.charges.chunks_mut(TRANSISTORS_PER_PIECE))
                .zip(self.kept.chunks_mut(TRANSISTORS_PER_PIECE))
                .zip(slopes.chunks_mut(SLOPES * TRANSISTORS_PER_PIECE))
                .zip(through_mosfets.chunks_mut(TERMINALS * TRANSISTORS_PER_PIECE))
                .zip(settled)
                .zip(firsts(TRANSISTORS_PER_PIECE))
                .map(
                    |((((((devices, charges), kept), slopes), currents), settled), first)| {
                        TransistorPiece {
                            first,
                            devices,
                            charges,
                            kept,
                            slopes: slopes.as_chunks_mut().0,
                            currents: currents.as_chunks_mut().0,
                            settled,
                        }
                    },
                )
        };
        let bipolar_pieces = || {
            (bjts.chunks_mut(DEVICES_PER_BATCH))
                .zip(self.bipolar_charges.chunks_mut(DEVICES_PER_BATCH))
                .zip(bipolar_slopes.chunks_mut(bipolar_load::SLOPES * DEVICES_PER_BATCH))
                .zip(through_bipolars.chunks_mut(bipolar_load::CURRENTS * DEVICES_PER_BATCH))
                .zip(bipolars_settled)
                .zip(firsts(DEVICES_PER_BATCH))
                .map(
                    |(((((devices, charges), slopes), currents), settled), first)| BipolarPiece {
                        first,
                        devices,
                        charges,
                        slopes: slopes.as_chunks_mut().0,
                        currents: currents.as_chunks_mut().0,
                        settled,
                    },
                )
        };
        let across_diodes = |piece: DiodePiece<'_>| {
            let DiodePiece {
                first,
                devices,
                junctions,
                conductances,
                currents,
                settled,
            } = piece;
            *settled = Settled::ALL;
            for (((index, diode), junction), (conductances, through)) in (first..)
                .zip(devices)
                .zip(junctions)
                .zip(conductances.chunks_exact_mut(PER_JUNCTION).zip(currents))
            {
                let prepared = prepared[index].as_ref();
                let voltage = diode.terminal_voltage(solution);
                // Judged against the linearization that led here, before
                // another replaces it.
                let found = diode.load(prepared, voltage, criteria);
                settled.foretold &= found.foretold;
                settled.converged &= found.converged;
                let (mut of_charge, mut charge, mut charge_current) = (0.0, 0.0, 0.0);
                if diode.has_charge_storage() {
                    (of_charge, _, charge, charge_current) = charge_companion_at(
                        diode,
                        prepared,
                        (voltage, found.current, found.conductance),
                        (step.coeff, step.dt),
                        history.diode.branch(index),
                    );
                }
                *junction = Junction {
                    voltage,
                    charge,
                    charge_current,
                };
                conductances.copy_from_slice(&[of_charge, found.conductance]);
                *through = found.current + charge_current;
            }
        };
        if let Some(team) = &self.team {
            let resistor_pieces = through_resistors
                .chunks_mut(BRANCHES_PER_BATCH)
                .zip(firsts(BRANCHES_PER_BATCH))
                .map(|(currents, first)| Piece::Resistors { first, currents });
            let capacitor_pieces = through_capacitors
                .chunks_mut(BRANCHES_PER_BATCH)
                .zip(firsts(BRANCHES_PER_BATCH))
                .map(|(currents, first)| Piece::Capacitors { first, currents });
            let induction_pieces = induced
                .chunks_mut(BRANCHES_PER_BATCH)
                .zip(firsts(BRANCHES_PER_BATCH))
                .map(|(voltages, first)| Piece::Inductions { first, voltages });
            let (vdmos_pieces, jfet_pieces) =
                (self.channels).pieces(channels, conductances, currents, channels_settled);
            // The transistors first: theirs are the longest pieces.
            let pieces = (transistor_pieces().map(Piece::Transistors))
                .chain(bipolar_pieces().map(Piece::Bipolars))
                .chain(vdmos_pieces.map(Piece::Vdmoses))
                .chain(jfet_pieces.map(Piece::Jfets))
                .chain(diode_pieces().map(Piece::Diodes))
                .chain(resistor_pieces)
                .chain(capacitor_pieces)
                .chain(induction_pieces);
            share(Some(team), pieces, |piece| match piece {
                Piece::Resistors { first, currents } => branches.along_resistors(first, currents),
                Piece::Capacitors { first, currents } => branches.along_capacitors(first, currents),
                Piece::Inductions { first, voltages } => branches.across_windings(first, voltages),
                Piece::Diodes(piece) => across_diodes(piece),
                Piece::Bipolars(piece) => piece.run(places, step, history.bjt),
                Piece::Vdmoses(piece) => piece.run(step, history.vdmos),
                Piece::Jfets(piece) => piece.run(step, history.jfet),
                Piece::Transistors(piece) => evaluation.run(piece),
            });
        } else {
            branches.along_resistors(0, through_resistors);
            branches.along_capacitors(0, through_capacitors);
            branches.across_windings(0, induced);
            // Even to find that there are no pieces takes time.
            if has_diodes {
                diode_pieces().for_each(across_diodes);
            }
            if has_bipolars {
                bipolar_pieces().for_each(|piece| piece.run(places, step, history.bjt));
            }
            if has_channels {
                let (vdmos_pieces, jfet_pieces) =
                    (self.channels).pieces(channels, conductances, currents, channels_settled);
                vdmos_pieces.for_each(|piece| piece.run(step, history.vdmos));
                jfet_pieces.for_each(|piece| piece.run(step, history.jfet));
            }
            if has_transistors {
                transistor_pieces().for_each(|piece| evaluation.run(piece));
            }
        }
        circuit.add_device_evaluation(clock);
        Ok(())
    }

    /// [`Self::evaluate`] for a circuit that has nothing but branches.
    fn evaluate_branches(&mut self, circuit: &CircuitData, solution: &[Value]) {
        self.behavioral_settled = true;
        self.solution.clear();
        self.solution.extend_from_slice(solution);
        self.residual_formed = false;
        self.junctions_limited = false;
        self.evaluated = true;
        let (resistors, capacitors) = (&circuit.resistors, &circuit.capacitors);
        let branches = Branches {
            resistors,
            capacitors,
            inductors: &circuit.inductors,
            inductions: &self.inductions,
            step: (&self.coeff, self.dt),
            solution,
        };
        let (through_resistors, others) = self.currents.split_at_mut(resistors.stamps.len());
        let (through_capacitors, induced) = others.split_at_mut(capacitors.stamps.len());
        branches.along_resistors(0, through_resistors);
        branches.along_capacitors(0, through_capacitors);
        branches.across_windings(0, induced);
    }

    /// Whether the value of every behavioral source at the last evaluated
    /// iterate was what its linearization at the one before made of it.
    pub(super) fn behavioral_converged(&self) -> bool {
        self.behavioral_settled
    }

    /// Move every switch to `solution`.
    fn evaluate_switches(
        &mut self,
        circuit: &mut CircuitData,
        criteria: Option<NonlinearConvergenceCriteria>,
        solution: &[Value],
    ) {
        self.switches_settled = criteria.is_some();
        if self.switches.is_empty() {
            return;
        }
        let first = self.conductances.len() - PER_SWITCH * self.switches.len();
        let kept = self.conductances[first..].as_chunks_mut::<PER_SWITCH>().0;
        let currents = &mut self.currents[self.first_switch..self.first_junction];
        let mut places = self.switches.iter().zip(kept).zip(currents);
        let mut switched = |conductance: Value| {
            let ((place, kept), through) = places.next().expect("every switch has a place");
            let [positive, negative] = place.nodes.map(|node| at(solution, node));
            let across = positive - negative;
            let (scale, own) = match place.current {
                Some(current) => (1.0 / conductance.max(1.0), solution[current]),
                None => (1.0, 0.0),
            };
            *kept = [conductance * scale, scale];
            *through = (conductance * across - own) * scale;
        };
        let mut settled = true;
        for switch in &mut circuit.vswitches {
            switch.update(solution);
            settled &= criteria.is_none_or(|criteria| switch.is_converged(criteria));
            switched(switch.state_conductance());
        }
        for switch in &mut circuit.iswitches {
            switch.update(solution);
            settled &= criteria.is_none_or(|criteria| switch.is_converged(criteria));
            switched(switch.state_conductance());
        }
        self.switches_settled &= settled;
    }

    /// Whether every device had converged at the last evaluated iterate, which
    /// was to be judged.
    pub(super) fn devices_converged(&self) -> bool {
        self.switches_settled && self.settled.iter().all(|settled| settled.converged)
    }

    /// Whether iterates may be solved over the factors of earlier ones, in a
    /// run whose steps end by [`Self::is_solved`] too.
    pub(super) fn allow_kept_factors(&mut self, allowed: bool) {
        self.factors.allowed = allowed;
        #[cfg(test)]
        {
            self.factors.allowed &= !FACTORS_WITHHELD.get();
        }
    }

    /// Solve the next iterate over factors of its own, as a run does that
    /// starts here.
    pub(super) fn forget_factors(&mut self) {
        self.factors.assembly = None;
        self.factors.leverage = LEAST_LEVERAGE;
    }

    /// Whether the last solve was over the factors of an earlier iterate.
    pub(super) fn solved_over_kept_factors(&self) -> bool {
        self.factors.drift.is_some()
    }

    /// Assemble the Newton system at `solution`: the Jacobian into `matrix`
    /// and the residual `b - A*x` into `correction`. The matrix may stay that
    /// of an earlier iterate, where [`Self::solve`] can do with its factors.
    pub(super) fn assemble(
        &mut self,
        circuit: &mut CircuitData,
        history: DeviceHistories<'_>,
        solution: &[Value],
        matrix: &mut StaticMatrix,
        correction: &mut Vec<Value>,
    ) -> Result<(), SimulationError> {
        if !self.holds(solution) {
            self.evaluate(circuit, history, None, solution)?;
        }
        self.linearize_junctions(circuit, history.diode);
        self.limiter_shaped_matrix =
            self.junctions_limited || !self.settled.iter().all(|settled| settled.unlimited);
        if !self.residual_formed {
            self.form_residual(RowTolerance::NONE);
        }
        correction.clear();
        correction.extend_from_slice(&self.residual);
        let factors = &self.factors;
        self.factors.drift = (factors.allowed
            && !factors.refused
            && !self.limiter_shaped_matrix
            && factors.assembly == Some(matrix.assembly())
            && self.base_gain == Some(factors.gain))
        .then(|| {
            let size = self.correction_size().unwrap_or(factors.first_correction);
            factors.drift(&self.conductances, factors.serviceable_drift(size))
        })
        .flatten();
        if self.factors.drift.is_none() {
            self.form_matrix(matrix);
        }
        Ok(())
    }

    /// Solve the system assembled last for its `correction`, of which
    /// `solution` takes the answer.
    ///
    /// Over the factors of an earlier iterate that answer is off by the part of
    /// it by which the conductances have changed since, or a small multiple of
    /// that. They serve where so much is within what a solved step may leave,
    /// and [`Self::is_solved`] then measures what they did leave.
    pub(super) fn solve(
        &mut self,
        engine: &Engine,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
        correction: &[Value],
        solution: &mut Vec<Value>,
    ) -> Result<(), crate::solver::SolverError> {
        let found = self.correction_size();
        if let Some(drift) = self.factors.drift {
            let size = if found.is_some() {
                solution.clone_from(&self.left);
                found
            } else {
                (matrix.estimate_on_factors(correction, solution))
                    .then(|| self.size(engine, circuit, solution))
            };
            if let Some(size) = size
                && drift <= self.factors.serviceable_drift(size)
            {
                self.factors.correction = size;
                if std::mem::take(&mut self.factors.awaits_first) {
                    self.factors.first_correction = size;
                }
                return Ok(());
            }
            self.factors.drift = None;
            self.form_matrix(matrix);
        }
        Engine::solve_transient_newton_iteration(matrix, correction, solution, false)?;
        // A linear step can accept its first iterate. Small voltage
        // corrections can still move a series ammeter by most of its
        // reading. Only a known loss at a stiff capacitor step warrants
        // one repeat against the retained sums.
        if matrix.unsettled_correction().is_some()
            && correction.len() <= Engine::largest_certified_transient_solve()
            && !matrix.extends_unsettled_solves()
            && self.checks_capacitor_currents()
        {
            matrix.extend_unsettled_solves();
            self.form_matrix(matrix);
            Engine::solve_transient_newton_iteration(matrix, correction, solution, false)?;
        }
        if std::mem::take(&mut self.factors.awaits_first) && self.factors.allowed {
            self.factors.first_correction = self.size(engine, circuit, solution);
        }
        Ok(())
    }

    /// The size of the correction at the evaluated iterate, where it was found
    /// when that was judged.
    fn correction_size(&self) -> Option<Value> {
        self.left_size.filter(|_| self.residual_formed)
    }

    /// The largest part of `correction`, each as a multiple of its unknown's
    /// tolerance at the evaluated iterate; infinite where one is no number.
    fn size(&self, engine: &Engine, circuit: &CircuitData, correction: &[Value]) -> Value {
        let nodes = circuit.num_nodes();
        let (voltage, current) = (engine.voltage_abstol(), engine.current_abstol());
        let relative = engine.voltage_reltol();
        let (mut size, mut sum) = (0.0, 0.0);
        for (row, (correction, value)) in correction.iter().zip(&self.solution).enumerate() {
            let absolute = if row < nodes { voltage } else { current };
            let tolerance = absolute + relative * value.abs();
            let correction = correction.abs();
            sum += correction;
            if correction > size * tolerance {
                size = correction / tolerance;
            }
        }
        if sum.is_finite() {
            size
        } else {
            Value::INFINITY
        }
    }

    /// Take the linearization of every diode, which its limiter may hold away
    /// from the evaluated iterate. A transistor's evaluation is its
    /// linearization.
    fn linearize_junctions(&mut self, circuit: &CircuitData, history: &DiodeTransientHistory) {
        let currents = &mut self.currents[self.first_junction..];
        for ((((index, diode), junction), conductances), through) in
            (circuit.diodes.devices.iter().enumerate())
                .zip(&self.junctions)
                .zip(self.conductances.chunks_exact_mut(PER_JUNCTION))
                .zip(currents)
        {
            let voltage = junction.voltage;
            let (at, current, conductance) = diode.limited_linearization(voltage);
            if at.to_bits() != voltage.to_bits() {
                self.junctions_limited = true;
                let (of_charge, charge_current) = if diode.has_charge_storage() {
                    let prepared = self.prepared[index].as_ref();
                    let (of_charge, _, _, charge_current) = charge_companion_at(
                        diode,
                        prepared,
                        (at, current, conductance),
                        (&self.coeff, self.dt),
                        history.branch(index),
                    );
                    (of_charge, charge_current)
                } else {
                    (0.0, 0.0)
                };
                conductances.copy_from_slice(&[of_charge, conductance]);
                *through = (current + charge_current) + (conductance + of_charge) * (voltage - at);
            }
        }
        if self.junctions_limited {
            self.residual_formed = false;
        }
    }

    fn form_matrix(&mut self, matrix: &mut StaticMatrix) {
        let (base, entries, conductances) = (&self.base, &self.entries, &self.conductances);
        let of = |source: u32| {
            let conductance = conductances[(source & !NEGATED) as usize];
            if source & NEGATED == 0 {
                conductance
            } else {
                -conductance
            }
        };
        let (mut values, remainders) = matrix.values_and_remainders_mut();
        let team = self.team.as_ref();
        if let Some(mut remainders) = remainders {
            let ranges = entries.ranges().iter().map(|range| {
                let count = range.values.len();
                let values = take(&mut values, count);
                (range, values, take(&mut remainders, count))
            });
            share(team, ranges, |(range, values, remainders)| {
                values.copy_from_slice(&base.values[range.values.clone()]);
                remainders.copy_from_slice(&base.remainders[range.values.clone()]);
                for (at, sources) in entries.within(range) {
                    for &source in sources {
                        let (sum, remainder) = two_sum(values[at], of(source));
                        values[at] = sum;
                        remainders[at] += remainder;
                    }
                }
            });
        } else {
            if let Some(passes) = &self.passes {
                values.copy_from_slice(&base.values);
                for &(at, source) in &passes.entries {
                    let conductance = conductances[(source & !NEGATED) as usize];
                    values[at as usize] += negated_where_marked(conductance, source);
                }
            }
            let ranges = (entries.ranges().iter())
                .filter(|_| self.passes.is_none())
                .map(|range| (range, take(&mut values, range.values.len())));
            share(team, ranges, |(range, values)| {
                values.copy_from_slice(&base.values[range.values.clone()]);
                for (at, sources) in entries.within(range) {
                    for &source in sources {
                        values[at] += of(source);
                    }
                }
            });
        }
        // A transistor's slopes are sums themselves, rounded before they get
        // here.
        if self.transistors.is_empty() {
            matrix.vouch_for_exact_sums();
        }
        if self.factors.allowed {
            self.factors.assembly = Some(matrix.assembly());
            self.factors.gain = self.base_gain.unwrap_or_default();
            self.factors.conductances.clone_from(&self.conductances);
        }
    }

    /// The sum of the currents of a row's `own` terms on top of what is `fixed`
    /// of it. Those of the behavioral sources come last, and the linear part
    /// keeps its rounding until they have canceled.
    #[inline]
    fn add_currents_to(&self, row: usize, fixed: (Value, Value), own: &[u32]) -> Value {
        if !ends_behavioral(own, self.first_behavioral) {
            return add_currents(fixed.0 + fixed.1, own, &self.currents);
        }
        let tail = self.source_tails.get(&row).copied().unwrap_or_default();
        with_behavioral_currents((fixed.0, fixed.1 + tail), own, &self.currents)
    }

    /// Sum the residual of every row at the evaluated iterate and judge the
    /// worst by `tolerance`.
    fn form_residual(&mut self, tolerance: RowTolerance) -> Balance {
        let mut residual = std::mem::take(&mut self.residual);
        if let Some(passes) = &mut self.passes {
            let sources = (self.sources.as_slice(), &self.source_tails);
            passes.sum_residual(sources, &self.solution, &self.currents, &mut residual);
        }
        let load = &*self;
        let mut worst = Balance::Within;
        if load.passes.is_none() {
            let team = load.team.as_ref();
            let mut balances = vec![Balance::Within; residual.len().div_ceil(ROWS_PER_BATCH)];
            let batches = (residual.chunks_mut(ROWS_PER_BATCH))
                .zip(&mut balances)
                .enumerate();
            share(team, batches, |(batch, (residual, balance))| {
                for (row, residual) in (batch * ROWS_PER_BATCH..).zip(residual) {
                    let own = load.terms.row(row);
                    let fixed =
                        subtract_products(load.sources[row], load.fixed.row(row), &load.solution);
                    let sum = load.add_currents_to(row, fixed, own);
                    *residual = sum;
                    let found = tolerance.judge(row, sum, || load.assembled_products(row, own));
                    *balance = (*balance).max(found);
                }
            });
            worst = balances.into_iter().max().unwrap_or(worst);
        } else if !tolerance.accepts_all() {
            for (row, &sum) in residual.iter().enumerate() {
                let products = || load.assembled_products(row, load.terms.row(row));
                worst = worst.max(tolerance.judge(row, sum, products));
            }
        }
        self.residual = residual;
        self.residual_formed = true;
        self.left_size = None;
        self.judged = None;
        worst
    }

    /// The sum of a row's matrix entries times the solution, and of the
    /// magnitudes of those products. `own` are the currents the row sums.
    fn assembled_products(&self, row: usize, own: &[u32]) -> (Value, Value) {
        let solution = &self.solution;
        let (mut product, mut gross) =
            row_products(self.layout.row(row), &self.base.values, solution);
        for &term in own {
            let current = (term & !LEAVES) as usize;
            if let Some(source) = current.checked_sub(self.first_behavioral) {
                let slopes = &self.conductances[self.first_behavioral_slope..];
                let (sum, magnitudes) = self.behavioral.products(source, slopes, solution);
                product += if term & LEAVES == 0 { -sum } else { sum };
                gross += magnitudes;
            } else if let Some(current) = current.checked_sub(self.first_channel) {
                let slopes = &self.conductances[self.first_channel_slope..];
                let (sum, magnitudes) = self.channels.products(current, slopes, solution);
                product += if term & LEAVES == 0 { -sum } else { sum };
                gross += magnitudes;
            } else if let Some(current) = current.checked_sub(self.first_bipolar) {
                const CURRENTS: usize = bipolar_load::CURRENTS;
                let (index, current) = (current / CURRENTS, current % CURRENTS);
                let first = PER_JUNCTION * self.junctions.len()
                    + SLOPES * self.transistors.len()
                    + bipolar_load::SLOPES * index;
                let slopes = &self.conductances[first..][..bipolar_load::SLOPES];
                let (sum, magnitudes) = self.bipolars[index].products(slopes, current, solution);
                product += if term & LEAVES == 0 { -sum } else { sum };
                gross += magnitudes;
            } else if let Some(terminal) = current.checked_sub(self.first_terminal) {
                let (index, terminal) = (terminal / TERMINALS, terminal % TERMINALS);
                let first =
                    PER_JUNCTION * self.junctions.len() + SLOPES * index + TERMINALS * terminal;
                let slopes = &self.conductances[first..first + TERMINALS];
                for (slope, &node) in slopes.iter().zip(&self.transistors[index].nodes) {
                    let term = slope * at(solution, node);
                    product += term;
                    gross += term.abs();
                }
            } else if let Some(index) = current.checked_sub(self.first_junction) {
                let [of_charge, conductance] =
                    [0, 1].map(|kept| self.conductances[PER_JUNCTION * index + kept]);
                let conductance = conductance + of_charge;
                let [anode, cathode] =
                    self.junction_nodes[index].map(|node| conductance * at(solution, node));
                product += if term & LEAVES == 0 {
                    cathode - anode
                } else {
                    anode - cathode
                };
                gross += anode.abs() + cathode.abs();
            } else if let Some(index) = current.checked_sub(self.first_switch) {
                let place = &self.switches[index];
                let first = self.conductances.len() - PER_SWITCH * (self.switches.len() - index);
                let conductance = self.conductances[first];
                let [positive, negative] = place.nodes.map(|node| conductance * at(solution, node));
                let own = place.current.map_or(0.0, |current| {
                    self.conductances[first + 1] * solution[current]
                });
                product += if term & LEAVES == 0 {
                    negative - positive
                } else {
                    positive - negative - own
                };
                gross += positive.abs() + negative.abs() + own.abs();
            }
        }
        (product, gross)
    }

    /// The accuracy test of an accepted step: whether the true currents at
    /// the evaluated iterate balance in every row to within the row's
    /// tolerance.
    pub(super) fn balance(&mut self, engine: &Engine, circuit: &CircuitData) -> Balance {
        debug_assert!(self.evaluated && !self.junctions_limited);
        if let (Some(judged), true) = (self.judged, self.residual_formed) {
            return judged;
        }
        let mut balance = self.form_residual(RowTolerance::of(engine, circuit.num_nodes()));
        if balance == Balance::Outside && !self.behavioral.is_empty() {
            // The rounding within a source's own expression may account for
            // the rest, and only the assembled system's test weighs that.
            balance = Balance::Open;
        }
        self.judged = Some(balance);
        balance
    }

    /// Whether the evaluated iterate, to which the last assembled system led,
    /// solves the step, although an unknown or a device moved by more than its
    /// own test allows.
    ///
    /// Those tests ask that the iterates stand still, and so for one more than
    /// is needed: a junction that blocks fifty volts moves in any step, and is
    /// as good as linear all the way. The distance left is measured instead:
    /// the residual of the true currents, solved once more over the factors at
    /// hand. They serve while every device carried what its linearization
    /// said, so that its conductances have hardly changed.
    ///
    /// Where those factors are of an earlier iterate, they say how much the
    /// solve over them left, which is little while they are close to the
    /// circuit's. An iterate solved over them ends a step in no other way. So
    /// they are refused where the next one would be refused like this one: its
    /// balance is a matter of rounding, or it hardly moved.
    pub(super) fn is_solved(
        &mut self,
        engine: &Engine,
        circuit: &CircuitData,
        matrix: &mut StaticMatrix,
    ) -> bool {
        let foretold = self.switches_settled
            && self.behavioral_settled
            && !self.limiter_shaped_matrix
            && (self.settled.iter()).all(|settled| settled.foretold && settled.unlimited);
        let balance = if foretold {
            self.balance(engine, circuit)
        } else {
            Balance::Outside
        };
        // An open behavioral row can still be within its expression's
        // rounding floor. Test the correction distance here and leave
        // acceptance to the full residual proof in residual_converged.
        let left_to_proof = balance == Balance::Open && !self.behavioral.is_empty();
        if balance != Balance::Within && !left_to_proof {
            self.factors.refused |= self.factors.drift.is_some()
                && (balance == Balance::Open || self.factors.correction <= LEFT_WHERE_SOLVED);
            return false;
        }
        // A digit of the distance is enough.
        let mut left = std::mem::take(&mut self.left);
        let found = matrix.estimate_on_factors(&self.residual, &mut left)
            || Engine::solve_transient_newton_iteration(matrix, &self.residual, &mut left, false)
                .is_ok();
        self.left_size = found.then(|| self.size(engine, circuit, &left));
        self.left = left;
        let Some(size) = self.left_size else {
            return false;
        };
        if let Some(drift) = self.factors.drift {
            self.factors.learn(drift, size);
        }
        let solved = size <= LEFT_WHERE_SOLVED && !self.factors.refused;
        // The next iterate over the same factors would fail a proof that
        // this one fails.
        self.factors.refused |= left_to_proof && self.factors.drift.is_some();
        solved
    }

    /// Whether `solved`, to which the system assembled last led from the
    /// evaluated iterate in a step from `accepted`, is sure to pass
    /// [`Self::balance`] without being evaluated.
    pub(super) fn surely_balances(
        &self,
        engine: &Engine,
        circuit: &CircuitData,
        accepted: &[Value],
        solved: &[Value],
    ) -> bool {
        let certified = solved.len() <= Engine::largest_certified_transient_solve();
        certified
            && self.passive.as_ref().is_some_and(|sums| {
                sums.balance(
                    circuit,
                    (&self.coeff, self.dt),
                    [accepted, &self.solution, solved],
                    &self.residual,
                    [engine.current_abstol(), engine.voltage_abstol()],
                )
            })
    }

    /// The accuracy test of an accepted step at `solution`, the evaluated
    /// iterate: whether the true currents there balance in every row to
    /// within the row's tolerance. The general assembly judges what this one
    /// leaves open: a transistor linearized away from the iterate, or a row
    /// whose imbalance may be rounding alone.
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
        debug_assert!(self.holds(solution) && !self.junctions_limited);
        if self.settled.iter().all(|settled| settled.unlimited) {
            match self.balance(engine, circuit) {
                Balance::Within => return Ok(true),
                Balance::Outside => return Ok(false),
                Balance::Open => {}
            }
        }
        self.undisturbed = false;
        // A behavioral source is allowed the rounding of its value in the
        // system the iterate was solved from as well as in its own.
        let solved_from = (!self.behavioral.is_empty()).then_some(self.previous.as_slice());
        for iterate in solved_from.into_iter().chain([solution]) {
            if !self.bipolars.is_empty() {
                circuit.update_bjt_static_linearizations(iterate);
            }
            engine.stamp_transient_system_with_generated_mode(
                circuit,
                matrix,
                rhs,
                iterate,
                time,
                self.dt,
                ctx,
                &mut [],
                false,
                residual::CoreEvaluation::ReuseCandidate,
                0.0,
                crate::device::veriloga_builtins::GeneratedEvaluationMode::StaticProbe,
                Some(&mut *correction),
            )?;
        }
        let correction = correction.as_slice();
        Ok(
            engine.transient_direct_residual_converged(circuit, matrix, solution, rhs, correction)
                || engine.converged_within_behavioral_rounding(
                    circuit,
                    matrix,
                    solution,
                    rhs,
                    Some(correction),
                ),
        )
    }

    /// Whether the last evaluation was of `solution` after a step of `dt`.
    pub(super) fn is_at(&self, solution: &[Value], dt: Value) -> bool {
        self.dt == dt && self.holds(solution)
    }

    /// Every diode at `solution` after a step of `dt`, or None where the last
    /// evaluation was of another iterate.
    pub(super) fn junctions_at(&self, solution: &[Value], dt: Value) -> Option<&[Junction]> {
        self.is_at(solution, dt)
            .then_some(self.junctions.as_slice())
    }

    /// Whether the last evaluation was of `solution` after a step of `dt`, and
    /// of every bipolar transistor just there.
    pub(super) fn holds_bipolars_at(&self, solution: &[Value], dt: Value) -> bool {
        let first = self.junctions.len().div_ceil(DEVICES_PER_BATCH);
        let batches = self.bipolars.len().div_ceil(DEVICES_PER_BATCH);
        self.is_at(solution, dt)
            && (self.settled[first..][..batches].iter()).all(|settled| settled.unlimited)
    }

    /// Have `history` take the charges and currents of every bipolar
    /// transistor at the last evaluation, but for its steps.
    pub(super) fn accept_bipolars(&self, circuit: &CircuitData, history: &mut BjtTransientHistory) {
        bipolar_load::accept(
            &circuit.bjts.devices,
            &self.bipolars,
            &self.bipolar_charges,
            &self.currents[self.first_bipolar..],
            &self.solution,
            history,
        );
    }

    /// [`Engine::bjt_ngspice_truncation_limit`] at `solution`, from the
    /// charges of the last evaluation; None where they are of another iterate.
    pub(super) fn bipolar_truncation_limit(
        &self,
        solution: &[Value],
        dt: Value,
        history: &BjtTransientHistory,
        truncation: Option<&NgspiceChargeTruncationContext>,
    ) -> Option<Option<Value>> {
        self.holds_bipolars_at(solution, dt).then(|| {
            let charges = &self.bipolar_charges;
            bipolar_load::truncation_limit(&self.bipolars, charges, history, truncation?)
        })
    }

    /// Whether the last evaluation was of `solution` after a step of `dt`, and
    /// of every transistor that is a channel just there.
    pub(super) fn holds_channels_at(&self, solution: &[Value], dt: Value) -> bool {
        let first = self.junctions.len().div_ceil(DEVICES_PER_BATCH)
            + self.bipolars.len().div_ceil(DEVICES_PER_BATCH);
        self.is_at(solution, dt)
            && (self.settled[first..][..self.channels.batches()].iter())
                .all(|settled| settled.unlimited)
    }

    /// Have `history` take the charges of every VDMOS at the last evaluation,
    /// but for its steps.
    pub(super) fn accept_vdmoses(
        &self,
        circuit: &CircuitData,
        history: &mut VdmosTransientHistory,
    ) {
        (self.channels.vdmoses).accept(&circuit.vdmoses.devices, &self.solution, history);
    }

    /// [`Engine::vdmos_ngspice_truncation_limit`] at `solution`, from the
    /// charges of the last evaluation; None where they are of another iterate.
    pub(super) fn vdmos_truncation_limit(
        &self,
        solution: &[Value],
        dt: Value,
        history: &VdmosTransientHistory,
        truncation: Option<&NgspiceChargeTruncationContext>,
    ) -> Option<Option<Value>> {
        self.holds_channels_at(solution, dt)
            .then(|| (self.channels.vdmoses).truncation_limit(history, truncation?))
    }

    /// Have `history` take the charges of every JFET at the last evaluation,
    /// but for its steps.
    pub(super) fn accept_jfets(&self, circuit: &CircuitData, history: &mut JfetTransientHistory) {
        (self.channels.jfets).accept(&circuit.jfets, &self.solution, history);
    }

    /// [`Engine::jfet_ngspice_truncation_limit`] at `solution`, from the
    /// charges of the last evaluation; None where they are of another iterate.
    pub(super) fn jfet_truncation_limit(
        &self,
        solution: &[Value],
        dt: Value,
        history: &JfetTransientHistory,
        truncation: Option<&NgspiceChargeTruncationContext>,
    ) -> Option<Option<Value>> {
        self.holds_channels_at(solution, dt)
            .then(|| (self.channels.jfets).truncation_limit(history, truncation?))
    }

    /// Have `history`, whose gate generations have been rotated, take the
    /// charges of every transistor at the last evaluation.
    pub(super) fn accept_transistors(&self, history: &mut MosfetTransientHistory) {
        let mut rest = HistoryPart::all(history);
        let batches = (self.transistors.chunks(TRANSISTORS_PER_BATCH))
            .zip(self.charges.chunks(TRANSISTORS_PER_BATCH))
            .map(|(places, charges)| (places, charges, rest.take(places.len())));
        share(
            self.team.as_ref(),
            batches,
            |(places, charges, mut history)| history.accept(places, charges),
        );
    }

    /// [`Engine::diode_ngspice_truncation_limit`] at `solution`, from the
    /// charges of the last evaluation; None where they are of another iterate.
    pub(super) fn diode_truncation_limit(
        &self,
        solution: &[Value],
        dt: Value,
        history: &DiodeTransientHistory,
        truncation: Option<&NgspiceChargeTruncationContext>,
    ) -> Option<Option<Value>> {
        let junctions = self.junctions_at(solution, dt)?.iter();
        let charges = junctions.map(|junction| (junction.charge, junction.charge_current));
        Some(truncation.and_then(|truncation| {
            Engine::diode_charge_truncation_limit(charges, history, truncation)
        }))
    }

    /// [`Engine::mosfet_ngspice_truncation_limit`] at `solution`, from the
    /// charges of the last evaluation; None where they are of another iterate.
    pub(super) fn mosfet_truncation_limit(
        &self,
        solution: &[Value],
        step: TruncationStep,
        history: &MosfetTransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Option<Value>> {
        if !self.is_at(solution, step.dt) {
            return None;
        }
        let context = NgspiceChargeTruncationContext::new(
            step.dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            step.method,
            step.trap_order,
            tolerances,
        );
        let Some(context) = context else {
            return Some(None);
        };
        // The charge of every other gate stays zero.
        let holding: usize = self.charged.iter().map(ExactSizeIterator::len).sum();
        let uncharged = if holding < self.transistors.len() {
            context.uncharged_gate_allowance()
        } else {
            Value::INFINITY
        };
        let least_of = |run: &Range<usize>| {
            let (places, charges) = (&self.transistors[run.clone()], &self.charges[run.clone()]);
            least_gate_allowance(run.start, places, charges, history, &context)
        };
        let charged = if let Some(team) = &self.team {
            let mut runs: Vec<_> = (self.charged.iter())
                .map(|run| (run, Value::INFINITY))
                .collect();
            share(Some(team), runs.iter_mut(), |(run, least)| {
                *least = least_of(run);
            });
            (runs.into_iter().map(|(_, least)| least)).fold(uncharged, Value::min)
        } else {
            vectorized(|| {
                self.charged
                    .iter()
                    .map(least_of)
                    .fold(uncharged, Value::min)
            })
        };
        Some(context.gate_limit(charged))
    }
}

/// The runs of transistors whose gates hold charge, none longer than
/// [`TRANSISTORS_PER_BATCH`].
fn charged_runs(transistors: &[TransistorPlace]) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (index, transistor) in transistors.iter().enumerate() {
        if !transistor.gate_stores_charge() {
            continue;
        }
        match runs.last_mut() {
            Some(run) if run.end == index && run.len() < TRANSISTORS_PER_BATCH => {
                run.end += 1;
            }
            _ => runs.push(index..index + 1),
        }
    }
    runs
}

/// The companion of a diode's charge at `voltage`, where its junction carries
/// `current` and conducts by `conductance`.
#[inline]
fn charge_companion_at(
    diode: &Diode,
    prepared: Option<&PreparedDiode>,
    (voltage, current, conductance): (Value, Value, Value),
    (coeff, dt): (&CompanionCoefficients, Value),
    history: BranchChargeHistory,
) -> (Value, Value, Value, Value) {
    let (charge, capacitance) = if let Some(prepared) = prepared {
        prepared.charge_and_capacitance(voltage, current, conductance)
    } else {
        diode.charge_and_capacitance_beside(voltage, || (current, conductance))
    };
    nonlinear_charge_companion_terms(coeff, dt, capacitance, voltage, charge, history)
}

impl ExactValues {
    fn copy_from(&mut self, other: &Self) {
        self.values.copy_from_slice(&other.values);
        self.remainders.copy_from_slice(&other.remainders);
    }

    #[inline]
    fn add(&mut self, offset: usize, value: Value) {
        let (sum, remainder) = two_sum(self.values[offset], value);
        self.values[offset] = sum;
        self.remainders[offset] += remainder;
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
                self.add(index.0, value);
            }
        }
    }
}

/// The switches of `circuit`, those with a controlling voltage first.
fn switches(circuit: &CircuitData) -> Vec<SwitchPlace> {
    let by_voltage = (circuit.vswitches.iter())
        .map(|switch| ([switch.node_pos, switch.node_neg], switch.current_row));
    let by_current = (circuit.iswitches.iter())
        .map(|switch| ([switch.node_pos, switch.node_neg], switch.current_row));
    by_voltage
        .chain(by_current)
        .map(|(nodes, row)| SwitchPlace {
            nodes,
            current: row.map(|row| row - 1),
        })
        .collect()
}

/// What the windings of `circuit` induce, each in itself first; None where
/// `matrix` has no place for one of them.
fn inductions(circuit: &CircuitData, matrix: &StaticMatrix) -> Option<Vec<Induction>> {
    let inductors = &circuit.inductors;
    let unknown = |ordinal: usize| circuit.num_nodes() + ordinal - 1;
    let own = (inductors.branch_indices.iter().enumerate())
        .map(|(winding, &ordinal)| (ordinal, winding, inductors.inductances[winding], true));
    let coupled = (circuit.coupled_windings())
        .flat_map(|(first, second, mutual)| [(first, second, mutual), (second, first, mutual)])
        .map(|(into, winding, mutual)| (inductors.branch_indices[into], winding, mutual, false));
    own.chain(coupled)
        .map(|(into, winding, inductance, own)| {
            let row = unknown(into);
            let current = unknown(inductors.branch_indices[winding]);
            Some(Induction {
                row,
                winding,
                current,
                inductance,
                own,
                offset: matrix.get_index(row, current)?.0,
            })
        })
        .collect()
}

/// The nonzero `stored` entries of each row, by column. An entry with a
/// rounding remainder is followed by the remainder at the same place.
fn exact_rows(
    size: usize,
    stored: &[(usize, usize, Value)],
    remainders: &[Value],
) -> Rows<(u32, Value)> {
    let mut rows = vec![Vec::new(); size];
    for (&(row, column, value), &remainder) in stored.iter().zip(remainders) {
        for part in [value, remainder] {
            if part != 0.0 {
                rows[row].push((column as u32, part));
            }
        }
    }
    Rows::of(rows)
}

/// `value` less the products of a row's `entries` and `solution`, with
/// its rounding tail. The two large products of a high gain that all but cancel leave the
/// difference they really have.
#[inline]
fn subtract_products(value: Value, entries: &[(u32, Value)], solution: &[Value]) -> (Value, Value) {
    let (mut sum, mut tail) = (value, 0.0);
    for &(column, factor) in entries {
        let product = -(factor * solution[column as usize]);
        let (total, remainder) = two_sum(sum, product);
        sum = total;
        tail += remainder;
        // An incidence of one multiplies exactly.
        if factor.abs() != 1.0 {
            tail += (-factor).mul_add(solution[column as usize], -product);
        }
    }
    (sum, tail)
}

/// Whether the last of a row's `terms`, where such stand, is the current of a
/// behavioral source, which `first_behavioral` is the first of.
#[inline]
fn ends_behavioral(terms: &[u32], first_behavioral: usize) -> bool {
    (terms.last()).is_some_and(|term| (term & !LEAVES) as usize >= first_behavioral)
}

#[inline]
fn with_behavioral_currents(
    (mut sum, mut tail): (Value, Value),
    terms: &[u32],
    currents: &[Value],
) -> Value {
    for &term in terms {
        let current = currents[(term & !LEAVES) as usize];
        let signed = if term & LEAVES == 0 {
            current
        } else {
            -current
        };
        let (total, remainder) = two_sum(sum, signed);
        sum = total;
        tail += remainder;
    }
    sum + tail
}

#[cfg(test)]
mod tests {
    use super::residual::{CoreEvaluation, TransientSystemContext};
    use super::*;
    use crate::Netlist;
    use crate::device::veriloga_builtins::GeneratedEvaluationMode;

    #[test]
    fn behavioral_residual_keeps_the_linear_tail_across_large_opposing_currents() {
        let fixed = subtract_products(10., &[(0, 1e-14)], &[1.]);
        assert_eq!(
            with_behavioral_currents(fixed, &[0, 1 | LEAVES], &[1e-14, 10.]),
            0.
        );
        let fixed = subtract_products(0., &[(0, 1e-14)], &[1.]);
        assert_eq!(
            with_behavioral_currents(fixed, &[0, 1, 2 | LEAVES], &[10., 1e-14, 10.]),
            0.
        );
    }

    /// Diodes that store charge and break down, a link whose conductance
    /// rounds theirs away, and controlled sources.
    const DIODE_NETWORK: &str = "\
Diode network
Vdd supply 0 5
Vin in 0 PULSE(0 1.2 20p 30p 30p 300p 700p)
Ib out 0 10u
Ijump far 0 PWL(0 0 41e-12 0 41e-12 3u 1 3u)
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

    /// Windings alone, coupled and grounded, beside a diode they drive and a
    /// link whose conductance rounds the rest of its row away.
    /// L2 and L4 are uncoupled. Keep the two signed couplings to L1
    /// inside the passive region k12² + k14² <= 1.
    const MAGNETIC_NETWORK: &str = "\
Magnetic network
Vin in 0 PULSE(0 12 20p 30p 30p 300p 700p)
Ijump far 0 PWL(0 0 41e-12 0 41e-12 3u 1 3u)
Rin in a 1m
L1 a sw 22u
L2 sec 0 5u
L3 0 far 47n
L4 far sec 10n
K1 L1 L2 0.98
K2 L1 L4 -0.18
C1 sw 0 100p
C2 out 0 1n
D1 sw out junction
D2 0 sec junction
R1 out 0 50
R2 sec 0 1meg
R3 far 0 1k
.model junction D IS=1e-12 RS=10m CJO=20p TT=1n
.end
";

    /// Switches of either kind, open and closed, one of them so conductive
    /// that its current is an unknown, beside a chargeless diode.
    const SWITCHED_NETWORK: &str = "\
Switched network
Vin in 0 PULSE(0 12 20p 30p 30p 300p 700p)
Ijump far 0 PWL(0 0 41e-12 0 41e-12 3u 1 3u)
Vgate gate 0 PWL(0 0 30p 5 1 5)
Vsense far mid 0
Rgate gate 0 1k
S1 in sw gate 0 strong
S2 sw 0 gate in weak
S3 0 far 0 gate weak
W1 mid out Vsense sensed
L1 sw out 22u
C1 out 0 47n
D1 0 sw plain
D2 far 0 plain
Rload out 0 10
.model strong SW(RON=1u ROFF=1meg VT=2.5 VH=0.5)
.model weak SW(RON=3 ROFF=10k VT=1 VH=0)
.model sensed CSW(RON=5 ROFF=1meg IT=1u IH=0.1u)
.model plain D IS=1e-9 RS=0.02
.end
";

    /// Transistors of every level with and without charged junctions, tied
    /// terminals, a floating bulk and a source above its drain, beside a
    /// diode.
    const TRANSISTOR_NETWORK: &str = "\
Transistor network
Vdd supply 0 5
Vin in 0 PULSE(0 5 20p 30p 30p 300p 700p)
Ib supply mirror 20u
Ijump far 0 PWL(0 0 41e-12 0 41e-12 3u 1 3u)
M1 a in 0 0 n1 W=10u L=2u AD=20p AS=20p PD=14u PS=14u
M2 a in supply supply p1 W=20u L=2u AD=40p AS=40p PD=24u PS=24u
M3 mirror mirror 0 0 n2 W=8u L=4u AD=20p AS=20p
M4 b mirror tail tail n2 W=8u L=4u AD=20p AS=20p
M5 b a supply supply p3 W=12u L=1u AD=30p AS=30p PD=18u PS=18u
M6 c b tail well n3 W=6u L=1u AD=15p AS=15p
M7 c c supply supply p6 W=6u L=2u
M8 supply b out 0 n6 W=9u L=2u
M9 far in out well n9 W=9u L=1u AD=15p AS=15p
M10 out out out 0 n1 W=5u L=2u AD=10p AS=10p
M11 far a supply supply bare W=4u L=1u
M12 b far tail tail bare W=4u L=1u
Rtail tail 0 5k
Rwell well 0 100k
Rout out 0 10k
Rfar far supply 20k
Cout out 0 50f
Ca a 0 20f
Cfar far in 5f
D1 0 far junction
E1 amp 0 out in 10
Rl amp 0 1k
.model n1 NMOS LEVEL=1 VTO=.8 KP=60u GAMMA=.5 PHI=.65 LAMBDA=.02 TOX=40n CGSO=.3n CGDO=.3n CGBO=.2n CJ=.3m CJSW=.3n
.model p1 PMOS LEVEL=1 VTO=-.8 KP=25u GAMMA=.4 PHI=.65 LAMBDA=.03 TOX=40n CGSO=.3n CGDO=.3n CJ=.4m CJSW=.3n
.model bare PMOS LEVEL=1 VTO=-.7 KP=30u GAMMA=.4 PHI=.65
.model n2 NMOS LEVEL=2 VTO=.9 UO=600 NSUB=1e16 TOX=40n CGSO=.3n CGDO=.3n CJ=.3m
.model n3 NMOS LEVEL=3 VTO=.7 UO=550 NSUB=2e16 TOX=25n THETA=.1 ETA=.05 KAPPA=.3 VMAX=1.5e5 CGSO=.3n CGDO=.3n CJ=.3m
.model p3 PMOS LEVEL=3 VTO=-.8 UO=200 NSUB=2e16 TOX=25n THETA=.1 ETA=.05 CGSO=.3n CGDO=.3n CJ=.4m CJSW=.3n
.model n6 NMOS LEVEL=6 VTO=.8 TOX=30n CGSO=.3n CGDO=.3n
.model p6 PMOS LEVEL=6 VTO=-.8 TOX=30n
.model n9 NMOS LEVEL=9 VTO=.7 UO=500 NSUB=2e16 TOX=25n THETA=.1 CGSO=.3n CGDO=.3n CJ=.3m
.model junction D IS=1e-14 CJO=.1p
.end
";

    /// Voltages and currents worked out from node voltages, branch currents
    /// and the time, with a gain that rounds the rest of its row away, beside
    /// a diode. The same test runs with and without compiled kernels.
    const BEHAVIORAL_NETWORK: &str = "\
Behavioral network
Vdd supply 0 5
Vin in 0 PULSE(0 1.2 20p 30p 30p 300p 700p)
Ijump far 0 PWL(0 0 41e-12 0 41e-12 3u 1 3u)
B1 product supply V=V(in)*V(out)+0.1*V(out)**2+1e3*I(Vdd)
B2 0 out I=1m*tanh(V(product,out))
B3 out far I=1u*V(out)*(1+time*1e9)*exp(-V(far)/10)
B4 clock 0 V=2*sin(6.28e9*time)
B5 scaled 0 V=1e6*(V(clock)-V(far))
B6 in in I=V(out)
E1 amp 0 value={if(V(out)>V(far),V(out),V(far))}
G1 0 far value={max(V(in),V(out))*1u}
R1 supply out 2k
R2 product far 5k
R3 scaled 0 1meg
R4 amp far 1k
R5 clock out 10k
R6 far 0 1k
C1 out 0 2p
C2 far in 1p
D1 out 0 junction
.model junction D IS=1e-14 N=1.05 RS=2 CJO=0.3p M=0.4 VJ=0.8 TT=20p
.end
";

    /// Bipolar transistors of either polarity with and without charges, series
    /// resistances and a substrate, scaled, saturated and tied, beside a diode
    /// and a MOS transistor.
    const BIPOLAR_NETWORK: &str = "\
Bipolar network
Vdd supply 0 5
Vin in 0 PULSE(0.7 1.4 20p 30p 30p 300p 700p)
Ib supply mirror 200u
Ijump far 0 PWL(0 0 41e-12 0 41e-12 3u 1 3u)
Rb in base 1k
Q1 a base 0 0 npn
Q2 a a supply 0 pnp 2
Q3 mirror mirror 0 plain
Q4 tail mirror 0 0 whole M=2
Q5 b in tail 0 whole AREA=1.5
Q6 supply a tail 0 npn
Q7 b b supply supply lateral
Q8 c b supply 0 lateral
Q9 low far 0 0 npn
Q10 far low supply 0 pnp
Q11 c c 0 0 whole
Q12 supply c out 0 plain
Rsat low supply 200k
Rout out 0 1k
Rc c 0 10k
Rfar far supply 50k
Cout out 0 50f
Cfar far in 5f
Ca a b 20f
D1 0 far junction
M1 low c 0 0 nmos W=10u L=2u
E1 amp 0 out in 10
Rl amp 0 1k
.model npn NPN IS=1e-16 BF=120 VAF=60 IKF=20m ISE=1e-14 NE=1.6 BR=3 VAR=15 CJE=60f CJC=40f XCJC=.6 CJS=50f TF=20p TR=2n RB=80 RC=10 RE=1
.model whole NPN IS=2e-16 BF=100 VAF=50 VAR=10 IKF=5m IKR=1m ISE=1e-14 NE=1.7 ISC=1e-14 NC=1.4 NF=1.02 CJE=80f VJE=.8 MJE=.35 CJC=50f VJC=.6 MJC=.3 CJS=40f VJS=.55 MJS=.4 TF=30p XTF=3 VTF=4 ITF=2m TR=1n FC=.6 RE=.5
.model pnp PNP IS=3e-16 BF=60 VAF=40 CJE=70f CJC=60f CJS=30f TF=40p TR=3n RC=20
.model lateral PNP IS=1e-16 BF=40 VAF=30 CJE=50f CJC=80f CJS=90f TF=1n SUBS=-1
.model plain NPN IS=1e-16 BF=100
.model nmos NMOS LEVEL=1 VTO=.8 KP=60u TOX=40n CGSO=.3n CGDO=.3n
.model junction D IS=1e-14 CJO=.1p
.end
";

    /// Power MOS transistors of either polarity with and without charges,
    /// series resistances and a shunt, scaled, diode connected and tied, whose
    /// body diodes block, conduct and break down.
    const POWER_NETWORK: &str = "\
Power network
Vdd supply 0 12
Vin in 0 PULSE(0 9 20p 30p 30p 300p 700p)
Vneg neg 0 -2
Ijump far 0 PWL(0 0 41e-12 0 41e-12 3u 1 3u)
Rg in gate 10
M1 out gate 0 whole
M2 out gate supply high
M3 b b 0 plain
Rb supply b 1k
M4 supply out c bare
Rc c 0 100
M5 far gate out whole M=2
Rfar far 0 5k
M6 d 0 0 plain
Rd d neg 1k
M7 z 0 0 whole
Rz supply z 100k
M8 0 d far high
Lout out load 1u
Cload load 0 1n
Rload load 0 50
D1 0 far junction
.model whole VDMOS(VTO=3 KP=20 LAMBDA=.02 RD=20m RS=10m RG=3 RB=15m RDS=1meg MTRIODE=1.2 KSUBTHRES=.1 THETA=.05 CGS=.8n CGDMAX=1n CGDMIN=20p A=.8 IS=1p N=1.1 CJO=.6n M=.4 VJ=.7 TT=20n BV=11 IBV=1u)
.model high VDMOS(PCHAN VTO=-3 KP=8 LAMBDA=.03 RS=20m RG=2 CGS=1n CGDMAX=.8n CGDMIN=30p IS=2p CJO=.5n TT=30n)
.model plain VDMOS(VTO=2 KP=1 CGS=50p CGDMAX=80p CGDMIN=12p IS=.04p CJO=50p)
.model bare VDMOS(VTO=1 KP=2 CGS=0 CGDMAX=0 CGDMIN=0 IS=1f CJO=0)
.model junction D IS=1e-14 CJO=.1p
.end
";

    /// Junction field-effect transistors of either polarity with and without
    /// charges and series resistances, scaled, off, reversed and with a gate
    /// that conducts.
    const JUNCTION_NETWORK: &str = "\
Junction transistor network
Vdd supply 0 15
Vin in 0 PULSE(-1 0.8 20p 30p 30p 300p 700p)
Ijump far 0 PWL(0 0 41e-12 0 41e-12 3u 1 3u)
Rg in gate 1k
J1 a gate s whole
Rs s 0 500
Ra supply a 2k
J2 b a supply high 2
Rb b 0 3k
J3 supply c d plain
Rd d c 1k
Rc c 0 10k
J4 0 gate e whole
Re e supply 5k
J5 far b 0 high M=3
Rfar far 0 50k
J6 f forward 0 half
Rforward supply forward 100k
Rf supply f 1k
Lout a out 1u
Rout out 0 10k
Cout b 0 1p
D1 0 far junction
.model whole NJF(VTO=-2 BETA=1m LAMBDA=.02 RD=20 RS=15 CGS=3p CGD=1.5p PB=.8 FC=.4 IS=10f N=1.1 B=.9)
.model high PJF(VTO=-2.5 BETA=.8m LAMBDA=.03 CGS=4p CGD=3p IS=20f)
.model plain NJF(VTO=-1 BETA=.5m)
.model half NJF(VTO=-3 BETA=2m CGS=2p RS=10)
.model junction D IS=1e-14 CJO=.1p
.end
";

    /// `deck`'s circuit at its operating point, and the load of its
    /// transient.
    fn at_rest(deck: &str) -> (Engine, CircuitData, StaticMatrix, Vec<Value>, NetworkLoad) {
        at_rest_in(SpiceDialect::BestAvailable, deck)
    }

    /// [`at_rest`] in `dialect`.
    fn at_rest_in(
        dialect: SpiceDialect,
        deck: &str,
    ) -> (Engine, CircuitData, StaticMatrix, Vec<Value>, NetworkLoad) {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let config = crate::SimulationConfig::default().with_spice_dialect(dialect);
        let engine = Engine::new(config).resolved_for_netlist(&netlist);
        let mut circuit = engine
            .build_transient_circuit_with_abort(&netlist, 1e-9, &NoAbort)
            .expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let settled = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let gmin = engine.config.convergence_config.gmin_target.max(0.0);
        let load = NetworkLoad::new(&engine, &circuit, &mut matrix, &mut rhs, gmin).unwrap();
        (engine, circuit, matrix, settled, load)
    }

    /// `solution` with its unknowns moved by up to `reach`, unevenly.
    fn moved(solution: &[Value], reach: Value) -> Vec<Value> {
        let shares = [1.0, -0.5, 0.25].into_iter().cycle();
        (solution.iter().zip(shares))
            .map(|(value, share)| value + reach * share)
            .collect()
    }

    /// The load's matrix and residuals are the general assembly's to within
    /// the rounding of their sums, also where a device is linearized away
    /// from an iterate too far to follow in one move.
    #[test]
    fn the_load_assembles_the_general_system() {
        let best = SpiceDialect::BestAvailable;
        for (dialect, deck) in [
            (best, DIODE_NETWORK),
            (best, MAGNETIC_NETWORK),
            (best, SWITCHED_NETWORK),
            (best, TRANSISTOR_NETWORK),
            (best, BEHAVIORAL_NETWORK),
            (best, BIPOLAR_NETWORK),
            (best, POWER_NETWORK),
            // It loads GMIN across other branches.
            (SpiceDialect::Ngspice, POWER_NETWORK),
            (best, JUNCTION_NETWORK),
            (SpiceDialect::Ngspice, JUNCTION_NETWORK),
        ] {
            assembles_the_general_system_of(dialect, deck, SourceTimeSide::Published);
            let [before, after] = [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit]
                .map(|side| assembles_the_general_system_of(dialect, deck, side));
            assert_ne!(before, after, "a source is meant to jump at the time");
        }
    }

    /// Returns what the sources of the load are at the time.
    fn assembles_the_general_system_of(
        dialect: SpiceDialect,
        deck: &str,
        side: SourceTimeSide,
    ) -> Vec<Value> {
        let (engine, mut circuit, mut matrix, settled, mut load) = at_rest_in(dialect, deck);
        let mut rhs = vec![0.0; circuit.matrix_size()];
        let gmin = engine.config.convergence_config.gmin_target.max(0.0);

        let tline_dc_refs = Engine::initialize_tline_history(&mut circuit, &settled, 0.0);
        let coupled_tline_refs =
            Engine::initialize_coupled_tline_history(&mut circuit, &settled, 0.0);
        let seed = ReactiveHistorySeed::SolvedBias;
        let (dt, time) = (2e-12, 41e-12);
        let coeff = CompanionCoefficients::trapezoidal();
        let diode_history = Engine::initialize_diode_history(&circuit, &settled, seed);
        let mosfet_history = Engine::initialize_mosfet_history(&circuit, &settled, seed);
        let bjt_history = Engine::initialize_bjt_history(&circuit, &settled, seed).unwrap();
        let vdmos_history = Engine::initialize_vdmos_history(&circuit, &settled);
        let jfet_history = Engine::initialize_jfet_history(&circuit, &settled, seed);
        let ctx = TransientSystemContext {
            #[cfg(feature = "veriloga")]
            abort: &crate::abort_signal::NoAbort,
            source_time_side: side,
            coeff: &coeff,
            xyce_one_step: false,
            xyce_one_step_order2: false,
            xyce_static_history: None,
            bsim4_trnqs_coeff: &coeff,
            bjt_history: &bjt_history,
            jfet_history: &jfet_history,
            diode_history: &diode_history,
            mosfet_history: &mosfet_history,
            mosfet_companion_slots: &Engine::link_mosfet_companion_slots(&circuit, &matrix),
            vdmos_history: &vdmos_history,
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
        load.begin_attempt(&circuit, time, dt, &coeff, side);

        let criteria = engine.transient_device_convergence_criteria();
        let history = DeviceHistories {
            bjt: &bjt_history,
            diode: &diode_history,
            mosfet: &mosfet_history,
            vdmos: &vdmos_history,
            jfet: &jfet_history,
        };
        let foretell = |circuit: &mut CircuitData, iterate: &[Value]| {
            let (relative, voltage) = (engine.voltage_reltol(), engine.voltage_abstol());
            circuit
                .behavioral_linearizations_converged(
                    iterate,
                    time,
                    relative,
                    voltage,
                    engine.current_abstol(),
                )
                .expect("behavioral sources have values")
        };
        // From here on the behavioral sources are judged by their
        // linearizations at the start.
        load.evaluate(&mut circuit, history, None, &settled)
            .expect("evaluates");
        let (mut followed, mut limited) = (false, false);
        for reach in [0.0, 1e-3, 1.5, -1.5, 4.0] {
            let iterate = moved(&settled, reach);
            let mut general = circuit.clone();
            // A JFET otherwise keeps an evaluation near by.
            for jfet in &mut general.jfets {
                jfet.set_analysis_temperature(jfet.analysis_temperature());
            }
            engine
                .update_transient_nonlinear_devices(&mut general, &Default::default(), &iterate)
                .expect("devices follow");
            let converged = general.nonlinear_converged(criteria);
            let foretold = foretell(&mut general, &iterate);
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
            // row's own scale. A bipolar transistor's current also has what
            // rounding its exponent, of less than fifty, did to it, which
            // either sum did by another two operations.
            let exponent = if circuit.bjts.is_empty() { 0.0 } else { 50.0 };
            let rounding = (128.0 + 4.0 * exponent) * Value::EPSILON;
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
            load.evaluate(&mut fused, history, Some(criteria), &iterate)
                .expect("evaluates");
            assert_eq!(load.devices_converged(), converged);
            assert_eq!(load.behavioral_converged(), foretold, "reach {reach}");
            let (_, expected, gross) = assemble(GeneratedEvaluationMode::StaticProbe, &mut matrix);
            if load.settled.iter().all(|settled| settled.unlimited) {
                followed = true;
                load.form_residual(RowTolerance::NONE);
                same_residual(&expected, &load.residual, &gross);
            } else {
                limited = true;
            }

            let (entries, expected, gross) =
                assemble(GeneratedEvaluationMode::NewtonLimited, &mut matrix);
            let mut residual = Vec::new();
            load.assemble(&mut fused, history, &iterate, &mut matrix, &mut residual)
                .expect("assembles");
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
        assert!(
            followed && limited,
            "one iterate is meant to be out of a device's reach"
        );
        load.sources
    }

    /// An evaluation that keeps what it can from the one before finds what one
    /// of every device does.
    /// The load takes a behavioral source for a function of the unknowns and
    /// the time, so one that remembers or draws noise is not its to serve.
    #[test]
    fn a_behavioral_source_with_a_memory_is_left_to_the_general_path() {
        for (expression, served) in [
            ("V(in)*tanh(1e3*time)+I(Vin)", true),
            ("if(V(in)>0.5,1,table(V(in),0,0,1,2))", true),
            ("sdt(V(in))", false),
            ("idtmod(V(in),0,1)", false),
            ("V(in)*rand(1e6*time)", false),
            ("white(1e6*time)", false),
        ] {
            let deck = format!(
                "Source with or without a memory\nVin in 0 SIN(0 1 1k)\n\
                 B1 out 0 V={expression}\nR1 out 0 1k\n.end\n"
            );
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let engine = Engine::default().resolved_for_netlist(&netlist);
            let circuit = engine.build_circuit(&netlist).expect("circuit builds");
            assert_eq!(circuit.has_network_transient_load(), served, "{expression}");
        }
    }

    #[test]
    fn a_still_transistor_keeps_what_it_carries() {
        let (engine, mut circuit, _, settled, mut keeping) = at_rest(TRANSISTOR_NETWORK);
        let (_, mut other_circuit, _, _, mut whole) = at_rest(TRANSISTOR_NETWORK);
        let seed = ReactiveHistorySeed::SolvedBias;
        let diode = Engine::initialize_diode_history(&circuit, &settled, seed);
        let mosfet = Engine::initialize_mosfet_history(&circuit, &settled, seed);
        let history = DeviceHistories {
            bjt: &BjtTransientHistory::default(),
            diode: &diode,
            mosfet: &mosfet,
            vdmos: &VdmosTransientHistory::default(),
            jfet: &JfetTransientHistory::default(),
        };
        let criteria = Some(engine.transient_device_convergence_criteria());
        let coeff = CompanionCoefficients::trapezoidal();
        let (mut kept, mut converged) = (0, 0);
        for (dt, reach) in [(2e-12, 0.0), (3e-12, 0.05), (1e-12, 4.0)] {
            let start = moved(&settled, reach);
            let mut one_moved = start.clone();
            one_moved[2] += 1e-3;
            for load in [&mut keeping, &mut whole] {
                load.begin_attempt(&circuit, 41e-12, dt, &coeff, SourceTimeSide::Published);
            }
            for iterate in [&start, &start, &start, &one_moved, &one_moved, &start] {
                keeping
                    .evaluate(&mut circuit, history, criteria, iterate)
                    .unwrap();
                whole.undisturbed = false;
                whole
                    .evaluate(&mut other_circuit, history, criteria, iterate)
                    .unwrap();
                assert_eq!(keeping.currents, whole.currents);
                assert_eq!(keeping.conductances, whole.conductances);
                assert_eq!(keeping.devices_converged(), whole.devices_converged());
                kept += keeping
                    .kept
                    .iter()
                    .filter(|&&kept| kept == Kept::All)
                    .count();
                converged += usize::from(keeping.devices_converged());
            }
        }
        assert!(kept > 0 && converged > 0);
    }

    /// The charges of an evaluation give the truncation limit and the
    /// accepted history the general path finds, bit for bit.
    #[test]
    fn transistor_charges_match_the_general_path() {
        let (_, mut circuit, _, settled, mut load) = at_rest(TRANSISTOR_NETWORK);
        let seed = ReactiveHistorySeed::SolvedBias;
        let diode = Engine::initialize_diode_history(&circuit, &settled, seed);
        let mut history = Engine::initialize_mosfet_history(&circuit, &settled, seed);
        let mut general_history = history.clone();
        let tolerances = NgspiceTruncationTolerances {
            reltol: 1e-3,
            current_abstol: 1e-12,
            charge_abstol: 1e-14,
            trtol: 7.0,
        };
        let coeff = CompanionCoefficients::trapezoidal();
        let mut limits = 0;
        // The last step is out of the limiters' reach.
        for (dt, reach) in [(2e-12, 0.01), (3e-12, 0.05), (3e-12, -0.1), (1e-12, 4.0)] {
            let solution = moved(&settled, reach);
            let side = SourceTimeSide::Published;
            load.begin_attempt(&circuit, 41e-12, dt, &coeff, side);
            load.evaluate(
                &mut circuit,
                DeviceHistories {
                    bjt: &BjtTransientHistory::default(),
                    diode: &diode,
                    mosfet: &history,
                    vdmos: &VdmosTransientHistory::default(),
                    jfet: &JfetTransientHistory::default(),
                },
                None,
                &solution,
            )
            .unwrap();
            let step = TruncationStep {
                method: IntegrationMethod::Trapezoidal,
                trap_order: 2,
                dt,
                coeff,
            };
            let limit = load.mosfet_truncation_limit(&solution, step, &history, tolerances);
            let general = Engine::mosfet_ngspice_truncation_limit(
                &circuit,
                &solution,
                step,
                &general_history,
                tolerances,
                None,
            );
            assert_eq!(limit, Some(general));
            limits += usize::from(general.is_some_and(|limit| limit < 2.0 * dt));

            history.rotate_gate_generations(false);
            load.accept_transistors(&mut history);
            general_history.rotate_gate_generations(false);
            Engine::accept_mosfet_histories_after_rotation(
                &circuit.mosfets.devices,
                &mut general_history,
                mosfet::MosfetHistoryStep {
                    solution: &solution,
                    coeff: &coeff,
                    dt,
                    suppress_gate_charge: false,
                    capacitances: None,
                },
            );
            for history in [&mut history, &mut general_history] {
                history.accepted_dt_prev_prev = history.accepted_dt_prev;
                history.accepted_dt_prev = dt;
            }
            assert_eq!(history, general_history);
        }
        assert!(limits > 0, "a charge is meant to limit a step");
    }

    /// The charges of an evaluation give the truncation limit and the
    /// accepted history the general path finds, but for rounding.
    #[test]
    fn bipolar_charges_match_the_general_path() {
        let (_, mut circuit, _, settled, mut load) = at_rest(BIPOLAR_NETWORK);
        let seed = ReactiveHistorySeed::SolvedBias;
        let diode = Engine::initialize_diode_history(&circuit, &settled, seed);
        let mosfet = Engine::initialize_mosfet_history(&circuit, &settled, seed);
        let mut history = Engine::initialize_bjt_history(&circuit, &settled, seed).unwrap();
        let tolerances = NgspiceTruncationTolerances {
            reltol: 1e-3,
            current_abstol: 1e-12,
            charge_abstol: 1e-14,
            trtol: 7.0,
        };
        let coeff = CompanionCoefficients::trapezoidal();
        let (mut limits, mut kept) = (0, 0);
        // The last step is out of the limiters' reach.
        for (dt, reach) in [(2e-12, 0.01), (3e-12, 0.02), (3e-12, -0.03), (1e-12, 4.0)] {
            let solution = moved(&settled, reach);
            let side = SourceTimeSide::Published;
            load.begin_attempt(&circuit, 41e-12, dt, &coeff, side);
            let histories = DeviceHistories {
                bjt: &history,
                diode: &diode,
                mosfet: &mosfet,
                vdmos: &VdmosTransientHistory::default(),
                jfet: &JfetTransientHistory::default(),
            };
            // A limiter lets go of an iterate it has followed.
            for _ in 0..3 {
                load.evaluate(&mut circuit, histories, None, &solution)
                    .unwrap();
            }
            let step = TruncationStep {
                method: IntegrationMethod::Trapezoidal,
                trap_order: 2,
                dt,
                coeff,
            };
            let general = Engine::bjt_ngspice_truncation_limit(
                &circuit,
                &solution,
                0.0,
                step,
                &history,
                &[],
                tolerances,
            );
            let prepared =
                Engine::prepare_bjt_history(&circuit, &history, &solution, &coeff, dt, 0.0, None)
                    .expect("every charge is finite");
            let mut general_history = history.clone();
            Engine::commit_bjt_history(&mut general_history, prepared);
            let widths = (history.accepted_dt_prev, history.accepted_dt_prev_prev);
            let truncation = NgspiceChargeTruncationContext::of(step, widths, tolerances);
            let limit = load.bipolar_truncation_limit(&solution, dt, &history, truncation.as_ref());
            if let Some(limit) = limit {
                kept += 1;
                // There is none after the first step.
                assert_eq!(limit.is_some(), general.is_some());
                if let (Some(limit), Some(general)) = (limit, general) {
                    assert!(
                        (limit - general).abs() <= 1e-9 * general,
                        "{limit:e} {general:e}"
                    );
                    limits += usize::from(limit < 2.0 * dt);
                }
                load.accept_bipolars(&circuit, &mut history);
                history.pass_step(dt);
                assert_same_history(&history, &general_history, 1e-9);
            }
            history = general_history;
        }
        assert!(kept == 3 && limits > 0, "{kept} {limits}");
    }

    /// The charges of an evaluation give the truncation limit and the
    /// accepted history the general path finds, to the last digit.
    #[test]
    fn power_transistor_charges_match_the_general_path() {
        let (_, mut circuit, _, settled, mut load) = at_rest(POWER_NETWORK);
        let seed = ReactiveHistorySeed::SolvedBias;
        let diode = Engine::initialize_diode_history(&circuit, &settled, seed);
        let mut history = Engine::initialize_vdmos_history(&circuit, &settled);
        let tolerances = NgspiceTruncationTolerances {
            reltol: 1e-3,
            current_abstol: 1e-12,
            charge_abstol: 1e-14,
            trtol: 7.0,
        };
        let coeff = CompanionCoefficients::trapezoidal();
        let (mut limits, mut kept) = (0, 0);
        // The last step is out of the limiters' reach.
        for (dt, reach) in [(2e-10, 0.01), (3e-10, 0.05), (3e-10, -0.1), (1e-10, -4.0)] {
            let solution = moved(&settled, reach);
            let side = SourceTimeSide::Published;
            load.begin_attempt(&circuit, 41e-12, dt, &coeff, side);
            let histories = DeviceHistories {
                bjt: &BjtTransientHistory::default(),
                diode: &diode,
                mosfet: &MosfetTransientHistory::default(),
                vdmos: &history,
                jfet: &JfetTransientHistory::default(),
            };
            // A limiter lets go of an iterate it has followed.
            for _ in 0..3 {
                load.evaluate(&mut circuit, histories, None, &solution)
                    .unwrap();
            }
            let step = TruncationStep {
                method: IntegrationMethod::Trapezoidal,
                trap_order: 2,
                dt,
                coeff,
            };
            let widths = (history.accepted_dt_prev, history.accepted_dt_prev_prev);
            let truncation = NgspiceChargeTruncationContext::of(step, widths, tolerances);
            let limit = load.vdmos_truncation_limit(&solution, dt, &history, truncation.as_ref());
            let general = Engine::vdmos_ngspice_truncation_limit(
                &circuit, &solution, step, &history, tolerances,
            );
            let mut general_history = history.clone();
            Engine::accept_vdmos_history(&circuit, &mut general_history, &solution, &coeff, dt);
            if let Some(limit) = limit {
                kept += 1;
                assert_eq!(limit, general);
                limits += usize::from(limit.is_some_and(|limit| limit < 2.0 * dt));
                load.accept_vdmoses(&circuit, &mut history);
                history.pass_step(dt);
                assert_same_history(&history, &general_history, 0.0);
            }
            history = general_history;
        }
        assert!(kept == 3 && limits > 0, "{kept} {limits}");
    }

    /// The charges of an evaluation give the truncation limit and the
    /// accepted history the general path finds, to the last digit.
    #[test]
    fn junction_transistor_charges_match_the_general_path() {
        let (_, mut circuit, _, settled, mut load) = at_rest(JUNCTION_NETWORK);
        let seed = ReactiveHistorySeed::SolvedBias;
        let diode = Engine::initialize_diode_history(&circuit, &settled, seed);
        let mut history = Engine::initialize_jfet_history(&circuit, &settled, seed);
        let tolerances = NgspiceTruncationTolerances {
            reltol: 1e-3,
            current_abstol: 1e-12,
            charge_abstol: 1e-14,
            trtol: 7.0,
        };
        let coeff = CompanionCoefficients::trapezoidal();
        let (mut limits, mut kept) = (0, 0);
        // The last step has gates conduct, to which the limiter goes little
        // by little.
        for (dt, reach) in [
            (2e-10, 0.01),
            (3e-10, 0.05),
            (3e-10, -0.1),
            (1e-10, -4.0),
            (1e-10, 4.0),
        ] {
            let solution = moved(&settled, reach);
            let side = SourceTimeSide::Published;
            load.begin_attempt(&circuit, 41e-12, dt, &coeff, side);
            let histories = DeviceHistories {
                bjt: &BjtTransientHistory::default(),
                diode: &diode,
                mosfet: &MosfetTransientHistory::default(),
                vdmos: &VdmosTransientHistory::default(),
                jfet: &history,
            };
            // A limiter lets go of an iterate it has followed.
            for _ in 0..3 {
                load.evaluate(&mut circuit, histories, None, &solution)
                    .unwrap();
            }
            let step = TruncationStep {
                method: IntegrationMethod::Trapezoidal,
                trap_order: 2,
                dt,
                coeff,
            };
            let widths = (history.accepted_dt_prev, history.accepted_dt_prev_prev);
            let truncation = NgspiceChargeTruncationContext::of(step, widths, tolerances);
            let limit = load.jfet_truncation_limit(&solution, dt, &history, truncation.as_ref());
            let general = Engine::jfet_ngspice_truncation_limit(
                &circuit, &solution, step, &history, false, tolerances,
            );
            let mut general_history = history.clone();
            Engine::accept_jfet_history(
                &circuit,
                &mut general_history,
                &solution,
                &coeff,
                dt,
                false,
            );
            if let Some(limit) = limit {
                kept += 1;
                assert_eq!(limit, general);
                limits += usize::from(limit.is_some_and(|limit| limit < 2.0 * dt));
                load.accept_jfets(&circuit, &mut history);
                history.pass_step(dt);
                assert_same_history(&history, &general_history, 0.0);
            }
            history = general_history;
        }
        assert!(kept == 4 && limits > 0, "{kept} {limits}");
    }

    /// The load leaves a circuit to the general path whose power transistor
    /// has more to it than it knows of.
    #[test]
    fn an_unusual_power_transistor_is_left_to_the_general_path() {
        for (card, served) in [
            ("VTO=3 KP=20 RD=10m RS=5m RG=2 RB=8m CJO=1n TT=10n", true),
            ("VTO=3 KP=20 RQ=.1 VQ=2", false),
            ("VTO=3 KP=20 CDS=10p", false),
            ("LEVEL=18", false),
        ] {
            let deck = format!(
                "Power transistor\nVdd dd 0 12\nVg g 0 5\nM1 dd g s s power\nR1 s 0 10\n\
                 .model power VDMOS({card})\n.end\n"
            );
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let engine = Engine::default().resolved_for_netlist(&netlist);
            let circuit = engine.build_circuit(&netlist).expect("circuit builds");
            assert_eq!(circuit.has_network_transient_load(), served, "{card}");
        }
    }

    /// The load leaves a circuit to the general path whose junction transistor
    /// is not of the level-1 model, or has two of its terminals tied.
    #[test]
    fn an_unusual_junction_transistor_is_left_to_the_general_path() {
        for (source, card, served) in [
            ("s", "VTO=-2 BETA=1m RD=10 RS=5 CGS=2p B=.8", true),
            ("s", "LEVEL=2 VTO=-2 BETA=1m", false),
            ("g", "VTO=-2 BETA=1m", false),
        ] {
            let deck = format!(
                "Junction transistor\nVdd dd 0 12\nVg g 0 1\nJ1 dd g {source} field\n\
                 R1 {source} 0 1k\n.model field NJF({card})\n.end\n"
            );
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let engine = Engine::default().resolved_for_netlist(&netlist);
            let circuit = engine.build_circuit(&netlist).expect("circuit builds");
            assert_eq!(circuit.has_network_transient_load(), served, "{card}");
        }
    }

    /// Every number of `own` is that of `general` to within a part `rounding`
    /// of it.
    #[track_caller]
    fn assert_same_history<T: std::fmt::Debug>(own: &T, general: &T, rounding: Value) {
        let (own, general) = (format!("{own:?}"), format!("{general:?}"));
        let words = |text: &str| -> Vec<String> {
            text.split([' ', ',', '[', ']', '(', ')', '{', '}'])
                .map(str::to_owned)
                .collect()
        };
        for (own, general) in words(&own).into_iter().zip(words(&general)) {
            match (own.parse::<Value>(), general.parse::<Value>()) {
                // A current is the difference of two charges over the step.
                (Ok(own), Ok(general)) => assert!(
                    (own - general).abs() <= rounding * (general.abs() + 1e-7),
                    "{own:e} for {general:e}"
                ),
                _ => assert_eq!(own, general),
            }
        }
    }

    /// A junction that stores charge is turned on in a few iterations, however
    /// far past its knee the first of them lies.
    #[test]
    fn a_junction_that_stores_charge_comes_down_from_past_its_knee() {
        let (engine, circuit, mut matrix, settled, mut load) = at_rest(
            "Diode turned on\nI1 0 a 1m\nR1 a 0 100\nD1 a 0 junction\n\
             .model junction D IS=1e-9 RS=20m CJO=100p TT=5n\n.end\n",
        );
        let seed = ReactiveHistorySeed::SolvedBias;
        let history = DeviceHistories {
            bjt: &BjtTransientHistory::default(),
            diode: &Engine::initialize_diode_history(&circuit, &settled, seed),
            mosfet: &Engine::initialize_mosfet_history(&circuit, &settled, seed),
            vdmos: &VdmosTransientHistory::default(),
            jfet: &JfetTransientHistory::default(),
        };
        let coeff = CompanionCoefficients::trapezoidal();
        let nodes = circuit.num_nodes();
        let mut from = |start: Vec<Value>| {
            load.begin_attempt(&circuit, 1e-9, 1e-9, &coeff, SourceTimeSide::Published);
            let mut devices = circuit.clone();
            let (mut iterate, mut next, mut correction) = (start, Vec::new(), Vec::new());
            for iterations in 1..50 {
                load.assemble(
                    &mut devices,
                    history,
                    &iterate,
                    &mut matrix,
                    &mut correction,
                )
                .unwrap();
                matrix
                    .solve_newton_into(&correction, &mut next)
                    .expect("solves");
                Engine::add_iterate(&mut next, &iterate);
                let moved = engine.transient_newton_update_norm(&iterate, &next, nodes, None);
                std::mem::swap(&mut iterate, &mut next);
                if moved <= 1.0e-3 {
                    return (iterations, iterate);
                }
            }
            panic!("no solution");
        };
        let (_, solution) = from(settled.clone());
        let (iterations, found) = from(vec![1.0; settled.len()]);
        assert!(iterations <= 8, "{iterations} iterations");
        let apart = engine.transient_newton_update_norm(&found, &solution, nodes, None);
        assert!(apart <= 1.0e-3, "{apart:e} apart");
    }

    /// An iterate that ends a step by its distance from the solution is that
    /// near to it, however far from it the iteration began.
    #[test]
    fn an_iterate_taken_for_the_solution_is_at_it() {
        for deck in [DIODE_NETWORK, POWER_NETWORK, JUNCTION_NETWORK] {
            for keeps_factors in [false, true] {
                takes_what_is_at_the_solution_of(deck, keeps_factors);
            }
        }
    }

    fn takes_what_is_at_the_solution_of(deck: &str, keeps_factors: bool) {
        let (engine, circuit, mut matrix, settled, mut load) = at_rest(deck);
        let seed = ReactiveHistorySeed::SolvedBias;
        let history = DeviceHistories {
            bjt: &BjtTransientHistory::default(),
            diode: &Engine::initialize_diode_history(&circuit, &settled, seed),
            mosfet: &Engine::initialize_mosfet_history(&circuit, &settled, seed),
            vdmos: &Engine::initialize_vdmos_history(&circuit, &settled),
            jfet: &Engine::initialize_jfet_history(&circuit, &settled, seed),
        };
        let coeff = CompanionCoefficients::trapezoidal();
        let criteria = engine.transient_device_convergence_criteria();
        let nodes = circuit.num_nodes();
        let (mut taken, mut refused) = (Vec::new(), Vec::new());
        let mut solves_over_kept_factors = 0;
        load.allow_kept_factors(keeps_factors);
        for step in 0..60 {
            // From a tenth of a microvolt to a tenth of a volt off.
            let reach = 1.0e-7 * (0.3 * Value::from(step)).exp2();
            load.begin_attempt(&circuit, 25e-12, 5e-12, &coeff, SourceTimeSide::Published);
            let mut devices = circuit.clone();
            let (mut correction, mut next) = (Vec::new(), Vec::new());
            let mut iterate = settled.clone();
            let mut newton =
                |load: &mut NetworkLoad, devices: &mut CircuitData, iterate: &mut Vec<_>| {
                    load.assemble(devices, history, iterate, &mut matrix, &mut correction)
                        .unwrap();
                    load.solve(&engine, devices, &mut matrix, &correction, &mut next)
                        .expect("solves");
                    solves_over_kept_factors += usize::from(load.solved_over_kept_factors());
                    Engine::add_iterate(&mut next, iterate);
                    std::mem::swap(iterate, &mut next);
                    load.evaluate(devices, history, Some(criteria), iterate)
                        .unwrap();
                };
            for _ in 0..12 {
                newton(&mut load, &mut devices, &mut iterate);
            }
            let exact = iterate.clone();
            // That step began a source's edge away from its solution, and one
            // with so large a first correction trusts no factors but its own.
            // This one begins near by, as most do.
            load.begin_attempt(&circuit, 25e-12, 5e-12, &coeff, SourceTimeSide::Published);
            newton(&mut load, &mut devices, &mut iterate);
            iterate = moved(&exact, reach);
            load.evaluate(&mut devices, history, Some(criteria), &iterate)
                .unwrap();
            newton(&mut load, &mut devices, &mut iterate);
            let left = engine.transient_newton_update_norm(&iterate, &exact, nodes, None);
            if load.is_solved(&engine, &devices, &mut matrix) {
                taken.push(left);
            } else {
                refused.push(left);
            }
        }
        assert_eq!(solves_over_kept_factors > 0, keeps_factors);
        // The distance was measured over the Jacobian of an iterate before,
        // which is wrong by less than half where Newton's method converges.
        let furthest = taken.iter().copied().fold(0.0, Value::max);
        assert!(furthest <= 2.0 * LEFT_WHERE_SOLVED, "{furthest:e} left");
        assert!(
            taken.len() >= 10 && refused.len() >= 10,
            "{taken:?} {refused:?}"
        );
    }

    /// Chains of inverters large enough to be shared among threads: one of MOS
    /// transistors, one of bipolar, one of power MOS and one of junction
    /// field-effect transistors.
    #[test]
    #[cfg(feature = "parallel")]
    fn the_number_of_threads_changes_nothing() {
        let mut complementary = String::from(
            "Inverter chain\n\
             Vdd supply 0 5\nVin n0 0 PULSE(0 5 .1n .1n .1n 2n 5n)\n\
             .model n NMOS LEVEL=1 VTO=.8 KP=60u GAMMA=.5 TOX=40n CGSO=.3n CGDO=.3n CJ=.3m\n\
             .model p PMOS LEVEL=1 VTO=-.8 KP=25u GAMMA=.4 TOX=40n CGSO=.3n CGDO=.3n CJ=.4m\n",
        );
        for stage in 0..WORTH_SHARING.div_ceil(2) + 40 {
            let next = stage + 1;
            complementary += &format!(
                "Mn{stage} n{next} n{stage} 0 0 n W=10u L=2u AD=20p AS=20p\n\
                 Mp{stage} n{next} n{stage} supply supply p W=20u L=2u AD=40p AS=40p\n\
                 Cw{stage} n{next} 0 10f\n"
            );
        }
        let mut bipolar = String::from(
            "Resistor-transistor chain\n\
             Vcc supply 0 3\nVin n0 0 PULSE(0 3 .1n .1n .1n 2n 5n)\n\
             .model q NPN IS=1e-16 BF=100 VAF=50 IKF=5m CJE=80f CJC=50f CJS=40f TF=30p TR=1n\n",
        );
        for stage in 0..WORTH_SHARING + 40 {
            let next = stage + 1;
            bipolar += &format!(
                "Rb{stage} n{stage} b{stage} 5k\n\
                 Rc{stage} supply n{next} 2k\n\
                 Q{stage} n{next} b{stage} 0 0 q\n"
            );
        }
        let mut power = String::from(
            "Power inverter chain\n\
             Vdd supply 0 10\nVin n0 0 PULSE(0 10 .1n .1n .1n 2n 5n)\n\
             .model m VDMOS(VTO=3 KP=.2 RS=.1 RG=2 CGS=2p CGDMAX=2p CGDMIN=.1p IS=1p CJO=2p TT=1n)\n",
        );
        for stage in 0..WORTH_SHARING + 40 {
            let next = stage + 1;
            power += &format!(
                "Rd{stage} supply n{next} 100\n\
                 M{stage} n{next} n{stage} 0 m\n"
            );
        }
        let mut junction = String::from(
            "Follower chain\n\
             Vdd supply 0 10\nVneg low 0 -10\nVin n0 0 PULSE(-1 1 .1n .1n .1n 2n 5n)\n\
             .model j NJF(VTO=-2 BETA=1m LAMBDA=.02 RS=10 CGS=1p CGD=.5p)\n",
        );
        for stage in 0..WORTH_SHARING + 40 {
            let next = stage + 1;
            junction += &format!(
                "J{stage} supply n{stage} n{next} j\n\
                 Rs{stage} n{next} low 5k\n"
            );
        }
        for deck in [complementary, bipolar, power, junction] {
            let netlist = Netlist::parse(&(deck + ".end\n")).expect("deck parses");
            let run = |workers| {
                let mut engine = Engine::default();
                engine.config.resource_limits.max_parallel_workers = workers;
                let result = engine
                    .run_tran(&netlist, 1e-9, 1e-10)
                    .expect("run completes");
                (result.time, result.voltages)
            };
            assert_eq!(run(1), run(4));
        }
    }
}
