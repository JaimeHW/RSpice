//! A `.TRAN ... STEADY` run's watch on its circuit: the clock it counts cycles by, each
//! capacitor's voltage and each inductor's flux at every clock edge, the test that finds the
//! periodic steady state, and the window the run ends with.
//!
//! The clock is the common period of the deck's periodic independent sources, or the rising
//! crossings of the node `.OPTIONS STSTNODE` names for a circuit that clocks itself. At each
//! edge every state is compared with itself one cycle earlier: the change must be within SSTOL
//! of the state's swing in that cycle, and so must the drift still to come, extrapolated from
//! the last three edges as a geometric tail. A circuit counts as steady once every state has
//! passed at enough edges in a row; the run then keeps STSTCLOCKS more cycles, ending on an
//! edge, and drops the rows before them unless the card says NODISCARD.

use crate::Value;
use crate::analysis::transient::{SteadyStateClock, TransientResult, TransientSteadyState};
use crate::circuit::{CircuitData, SteadyDrive};
use crate::engine::SimulationError;
use crate::netlist::Netlist;
use crate::numerics::integration::BreakpointManager;
use crate::numerics::is_integral_cycle_count;

use super::interpolant;
use super::result_rows::TransientRows;

/// The tolerances a state's change is measured against.
#[derive(Debug, Clone, Copy)]
pub(super) struct SteadyStateTolerances {
    /// RELTOL: a state's change is also measured against this fraction of its value, so a
    /// state that does not swing in a cycle is held to the solver's own resolution of it.
    pub(super) reltol: Value,
    /// VNTOL: the smallest change in a capacitor's voltage the solver resolves.
    pub(super) vntol: Value,
    /// ABSTOL: the smallest change in an inductor's current the solver resolves.
    pub(super) abstol: Value,
    /// How close an accepted point must come to a clock edge to stand on it: the breakpoint
    /// merge tolerance.
    pub(super) landing: Value,
}

/// One state the test watches.
struct Element {
    name: String,
    read: Read,
    /// The smallest change in the state the solver resolves.
    floor: Value,
}

enum Read {
    /// A capacitor's voltage: the solution indices of its nodes, `None` for ground.
    Voltage {
        pos: Option<usize>,
        neg: Option<usize>,
    },
    /// An inductor's flux over its own inductance, in amperes: its current, plus each coupled
    /// winding's current scaled by the mutual inductance over its own.
    Flux { terms: Vec<(usize, Value)> },
}

impl Read {
    fn at(&self, solution: &[Value]) -> Value {
        let value = |index: Option<usize>| index.map_or(0.0, |index| solution[index]);
        match self {
            Self::Voltage { pos, neg } => value(*pos) - value(*neg),
            Self::Flux { terms } => terms
                .iter()
                .map(|&(index, scale)| scale * solution[index])
                .sum(),
        }
    }
}

enum Clock {
    /// Edges at `origin + k × period`.
    Sources { period: Value, origin: Value },
    /// Rising crossings of the node at solution index `index`.
    Node { name: String, index: usize },
}

/// Where the run stands.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Looking for the steady state.
    Searching,
    /// Steady state was found; the window begins at the clock edge `start`.
    Found { start: Value },
    /// In the window, which ends at the clock edge `end`.
    Window { start: Value, end: Value },
    /// The window is over.
    Ended { start: Value, end: Value },
}

/// What the run does after an accepted point.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct SteadyStep {
    /// A clock edge the solver must land on.
    pub(super) breakpoint: Option<Value>,
    /// The point is the window's first: drop every row before it.
    pub(super) restart: bool,
    /// The point is the window's last: the run ends here.
    pub(super) stop: bool,
}

/// A rising-crossing detector for a self-clocked circuit: the PSS period detector's rule,
/// a positive-going crossing of the node's mid level located by linear interpolation, applied
/// point by point.
#[derive(Debug, Clone, Copy)]
struct Crossings {
    /// The node's range over its last full cycle, or over the run so far before one.
    range: (Value, Value),
    /// The node's range since its last rising crossing.
    cycle: (Value, Value),
    /// Whether a full cycle has been seen.
    cycled: bool,
    /// The node has come down into the lower quarter of its range since its last rising
    /// crossing: ringing about the mid level is not a new cycle.
    armed: bool,
}

impl Crossings {
    fn new(value: Value) -> Self {
        Self {
            range: (value, value),
            cycle: (value, value),
            cycled: false,
            armed: false,
        }
    }

    /// The step from `(t0, v0)` to `(t1, v1)`: the time of its rising crossing, if it has one.
    fn step(&mut self, (t0, v0): (Value, Value), (t1, v1): (Value, Value)) -> Option<Value> {
        self.cycle = (self.cycle.0.min(v1), self.cycle.1.max(v1));
        if !self.cycled {
            self.range = self.cycle;
        }
        let (low, high) = self.range;
        if low.is_nan() || high.is_nan() || high <= low {
            return None;
        }
        let level = 0.5 * (low + high);
        if v1 <= low + 0.25 * (high - low) {
            self.armed = true;
        }
        if !(self.armed && v0 < level && v1 >= level && t1 > t0) {
            return None;
        }
        self.armed = false;
        self.range = self.cycle;
        self.cycled = true;
        self.cycle = (v1, v1);
        Some(t0 + (level - v0) / (v1 - v0) * (t1 - t0))
    }
}

pub(super) struct SteadyStateMonitor {
    clock: Clock,
    elements: Vec<Element>,
    tolerance: Value,
    tolerances: SteadyStateTolerances,
    /// No edge before this counts: the run's start, STSTDELAY, and the time each source
    /// that settles or starts repeating late does so.
    hold: Value,
    window_cycles: usize,
    /// The node clock's crossings still to come before its window ends.
    window_crossings: usize,
    keep_startup: bool,
    /// The last accepted point: its time, its states and the clock node's voltage.
    last_time: Value,
    last_states: Vec<Value>,
    last_node: Value,
    /// Scratch for the states at the point being accepted, and at an edge.
    now: Vec<Value>,
    edge: Vec<Value>,
    /// The states at the last three edges, the latest last.
    history: [Vec<Value>; 3],
    /// Each state's least and greatest value since the last edge.
    low: Vec<Value>,
    high: Vec<Value>,
    /// Edges at which each state passed, in a row.
    streaks: Vec<usize>,
    /// Edges at which every state passed, in a row.
    circuit_streak: usize,
    residuals: Vec<Value>,
    /// Edges counted since the hold.
    edges: usize,
    /// The next source clock edge.
    next_edge: Option<Value>,
    /// The time of the last edge counted.
    last_edge: Option<Value>,
    crossings: Option<Crossings>,
    period: Option<Value>,
    phase: Phase,
    detected_at: Option<Value>,
    detected_cycles: Option<usize>,
    last_settled: Option<(String, Value)>,
}

impl SteadyStateMonitor {
    /// The watch a `.TRAN ... STEADY` card asks for, or `None` for a run without one. A
    /// circuit with nothing to count cycles by is refused here, before it is solved.
    pub(super) fn new(
        netlist: &Netlist,
        circuit: &CircuitData,
        tstop: Value,
        tolerances: SteadyStateTolerances,
    ) -> Result<Option<Self>, SimulationError> {
        let options = &netlist.options.steady_state;
        if !options.requested {
            return Ok(None);
        }
        let refuse = |message: String| SimulationError::Circuit(message);
        if let Some(name) = random_source(netlist) {
            return Err(refuse(never_repeats(name)));
        }
        let mut periods = Vec::new();
        let mut origin: Option<Value> = None;
        let mut hold = options.delay();
        for (name, drive) in circuit.independent_source_steady_drives() {
            match drive {
                SteadyDrive::Constant => {}
                SteadyDrive::Periodic {
                    periods: more,
                    from,
                } => {
                    periods.extend(more);
                    origin = Some(origin.map_or(from, |origin: Value| origin.max(from)));
                    // A node clock replaces the source edges, but must still
                    // wait for every periodic drive to finish starting up.
                    hold = hold.max(from);
                }
                SteadyDrive::Settles { at } => hold = hold.max(at),
                SteadyDrive::Decays { from } => hold = hold.max(from),
                SteadyDrive::Aperiodic => return Err(refuse(never_repeats(name))),
            }
        }
        let clock = match (&options.node, origin) {
            (Some(node), _) => {
                let index = circuit
                    .get_node_by_name(node)
                    .filter(|&index| index != 0)
                    .ok_or_else(|| {
                        refuse(format!(
                            "STSTNODE names node {node}, which is not a node of this circuit."
                        ))
                    })?;
                Clock::Node {
                    name: node.clone(),
                    index: index - 1,
                }
            }
            (None, Some(origin)) => {
                let period =
                    common_period(&periods, tstop - origin.max(hold)).ok_or_else(|| {
                        refuse(format!(
                            "A .TRAN STEADY run counts cycles by the sources' common period, but \
                         no common cycle could be verified before the stop time for these \
                         periods ({}). Name the switching node with \
                         .OPTIONS STSTNODE=<node> to count cycles by its crossings instead.",
                            periods
                                .iter()
                                .map(|&period| seconds(period))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))
                    })?;
                Clock::Sources {
                    period,
                    origin: source_clock_origin(origin, period),
                }
            }
            (None, None) => {
                return Err(refuse(
                    "A .TRAN STEADY run needs a clock to count cycles by, and no source of \
                     this circuit repeats. Name the switching node with \
                     .OPTIONS STSTNODE=<node> to count cycles by its rising crossings."
                        .to_owned(),
                ));
            }
        };
        let elements = Self::elements(circuit, tolerances);
        let count = elements.len();
        Ok(Some(Self {
            period: match clock {
                Clock::Sources { period, .. } => Some(period),
                Clock::Node { .. } => None,
            },
            clock,
            elements,
            tolerance: options.tolerance(),
            tolerances,
            hold,
            window_cycles: options.cycles(),
            window_crossings: 0,
            keep_startup: options.keep_startup,
            last_time: 0.0,
            last_states: vec![0.0; count],
            last_node: 0.0,
            now: vec![0.0; count],
            edge: vec![0.0; count],
            history: [vec![0.0; count], vec![0.0; count], vec![0.0; count]],
            low: vec![0.0; count],
            high: vec![0.0; count],
            streaks: vec![0; count],
            circuit_streak: 0,
            residuals: vec![0.0; count],
            edges: 0,
            next_edge: None,
            last_edge: None,
            crossings: None,
            phase: Phase::Searching,
            detected_at: None,
            detected_cycles: None,
            last_settled: None,
        }))
    }

    /// Every capacitor's voltage and every inductor's flux.
    fn elements(circuit: &CircuitData, tolerances: SteadyStateTolerances) -> Vec<Element> {
        let node = |row: usize| row.checked_sub(1);
        let capacitors = &circuit.capacitors;
        let mut elements: Vec<Element> = capacitors
            .stamps
            .iter()
            .zip(&capacitors.names)
            .filter(|(stamp, _)| stamp.pp.row != stamp.nn.row)
            .map(|(stamp, name)| Element {
                name: name.clone(),
                read: Read::Voltage {
                    pos: node(stamp.pp.row),
                    neg: node(stamp.nn.row),
                },
                floor: tolerances.vntol,
            })
            .collect();
        let inductors = &circuit.inductors;
        let branch = |ordinal: usize| circuit.num_nodes() + ordinal - 1;
        for (index, name) in inductors.names.iter().enumerate() {
            let ordinal = inductors.branch_indices[index];
            let inductance = inductors.inductances[index];
            if ordinal == 0 {
                continue;
            }
            let mut terms = vec![(branch(ordinal), 1.0)];
            if inductance.is_finite() && inductance != 0.0 {
                for pair in &circuit.coupled_inductor_pairs {
                    let other = if pair.branch1_ordinal == ordinal {
                        pair.branch2_ordinal
                    } else if pair.branch2_ordinal == ordinal {
                        pair.branch1_ordinal
                    } else {
                        continue;
                    };
                    terms.push((branch(other), pair.device.m / inductance));
                }
            }
            elements.push(Element {
                name: name.clone(),
                read: Read::Flux { terms },
                floor: tolerances.abstol,
            });
        }
        elements
    }

    /// Count an accepted point within `landing` of a clock edge as standing on it: the
    /// breakpoint merge tolerance, within which the solver lands on a requested time.
    pub(super) fn land_within(&mut self, landing: Value) {
        self.tolerances.landing = landing;
    }

    /// The run's first point, at `time`: the first clock edge is the solver's to land on.
    pub(super) fn start(&mut self, time: Value, solution: &[Value]) -> SteadyStep {
        SteadyStep {
            breakpoint: self.begin(time, solution),
            ..SteadyStep::default()
        }
    }

    fn begin(&mut self, time: Value, solution: &[Value]) -> Option<Value> {
        self.hold = self.hold.max(time);
        self.read(solution);
        self.last_time = time;
        self.last_states.copy_from_slice(&self.now);
        self.low.copy_from_slice(&self.now);
        self.high.copy_from_slice(&self.now);
        match &self.clock {
            Clock::Sources { period, origin } => {
                self.next_edge = first_source_edge(*origin, *period, self.hold);
                let first = self.next_edge?;
                if first <= time + self.tolerances.landing {
                    self.record_edge(time, None);
                    return self.advance_edge();
                }
                Some(first)
            }
            Clock::Node { index, .. } => {
                self.last_node = solution[*index];
                self.crossings = Some(Crossings::new(self.last_node));
                None
            }
        }
    }

    /// An accepted point at `time`.
    pub(super) fn accept(&mut self, time: Value, solution: &[Value]) -> SteadyStep {
        let mut step = SteadyStep::default();
        let landing = self.tolerances.landing;
        match self.phase {
            Phase::Searching => {
                self.read(solution);
                match self.clock {
                    Clock::Sources { .. } => {
                        while let Some(edge) = self.next_edge
                            && edge <= time + landing
                        {
                            let on_point = edge >= time - landing;
                            self.record_edge(edge, (!on_point).then_some(time));
                            step.breakpoint = self.advance_edge();
                            if self.phase != Phase::Searching {
                                break;
                            }
                        }
                    }
                    Clock::Node { index, .. } => {
                        if let Some(edge) = self.crossing(time, solution[index])
                            && edge >= self.hold
                        {
                            if let Some(last) = self.last_edge {
                                self.period = Some(edge - last);
                            }
                            self.record_edge(edge, Some(time));
                        }
                    }
                }
                self.extend_cycle();
                self.last_time = time;
                self.last_states.copy_from_slice(&self.now);
                if let Phase::Found { start } = self.phase {
                    if start <= time + landing {
                        return self.open_window(time);
                    }
                    step.breakpoint = Some(start);
                }
            }
            Phase::Found { start } if start <= time + landing => return self.open_window(time),
            Phase::Window { start, end } => {
                let ended = match self.clock {
                    Clock::Sources { .. } => end <= time + landing,
                    Clock::Node { index, .. } => {
                        let crossed = self.crossing(time, solution[index]).is_some();
                        self.last_time = time;
                        if crossed {
                            self.window_crossings = self.window_crossings.saturating_sub(1);
                        }
                        crossed && self.window_crossings == 0
                    }
                };
                if ended {
                    self.phase = Phase::Ended { start, end: time };
                    step.stop = true;
                }
            }
            Phase::Found { .. } | Phase::Ended { .. } => {}
        }
        step
    }

    /// The clock node's rising crossing in the step to `time`, where it reads `value`.
    fn crossing(&mut self, time: Value, value: Value) -> Option<Value> {
        let from = (self.last_time, self.last_node);
        self.last_node = value;
        self.crossings
            .as_mut()
            .and_then(|crossings| crossings.step(from, (time, value)))
    }

    /// The window begins at the point at `time`. A source clock's window ends on the edge its
    /// cycles reach, which the solver is made to land on. A node clock's ends at the point
    /// after the node's crossing that closes its last cycle: a time the solver were made to
    /// land on would move the switching of a circuit that clocks itself.
    fn open_window(&mut self, time: Value) -> SteadyStep {
        let cycles = self.window_cycles as Value;
        let end = self
            .period
            .map_or(time, |period| period.mul_add(cycles, time));
        let stop = self.window_cycles == 0;
        self.window_crossings = self.window_cycles;
        self.phase = if stop {
            Phase::Ended {
                start: time,
                end: time,
            }
        } else {
            Phase::Window { start: time, end }
        };
        SteadyStep {
            breakpoint: match self.clock {
                Clock::Sources { .. } if !stop => Some(end),
                _ => None,
            },
            restart: !self.keep_startup,
            stop,
        }
    }

    /// The next source clock edge, once the last was counted.
    fn advance_edge(&mut self) -> Option<Value> {
        let Clock::Sources { period, origin } = self.clock else {
            return None;
        };
        let edge = self.next_edge?;
        let cycles = source_clock_cycles(edge, origin, period).round() + 1.0;
        let next = period.mul_add(cycles, origin);
        // A collapsed clock cannot certify another completed cycle.
        self.next_edge = (next > edge && next.is_finite()).then_some(next);
        match self.phase {
            Phase::Searching => self.next_edge,
            Phase::Found { start } => Some(start),
            Phase::Window { .. } | Phase::Ended { .. } => None,
        }
    }

    fn read(&mut self, solution: &[Value]) {
        for (state, element) in self.now.iter_mut().zip(&self.elements) {
            *state = element.read.at(solution);
        }
    }

    /// Fold the point just read into each state's range since the last edge.
    fn extend_cycle(&mut self) {
        for ((low, high), &state) in self.low.iter_mut().zip(&mut self.high).zip(&self.now) {
            *low = low.min(state);
            *high = high.max(state);
        }
    }

    /// Count the clock edge at `edge`. `between` is the time of the point just read when the
    /// edge lies inside the step that ends there; its states at the edge are then read off
    /// the step's linear interpolant.
    fn record_edge(&mut self, edge: Value, between: Option<Value>) {
        match between {
            Some(time) => interpolant::read_between(
                (self.last_time, time),
                edge,
                &self.last_states,
                &self.now,
                &mut self.edge,
            ),
            None => self.edge.copy_from_slice(&self.now),
        }
        for ((low, high), &state) in self.low.iter_mut().zip(&mut self.high).zip(&self.edge) {
            *low = low.min(state);
            *high = high.max(state);
        }
        self.history.rotate_left(1);
        self.history[2].copy_from_slice(&self.edge);
        self.edges += 1;
        self.last_edge = Some(edge);
        if self.edges >= 3 {
            self.judge(edge, between.is_some());
        }
        self.low.copy_from_slice(&self.edge);
        self.high.copy_from_slice(&self.edge);
    }

    /// The test at an edge with two cycles behind it; `interpolated` when the edge fell
    /// between accepted points.
    fn judge(&mut self, edge: Value, interpolated: bool) {
        let [before, last, now] = &self.history;
        let mut all = true;
        for (index, element) in self.elements.iter().enumerate() {
            let change = now[index] - last[index];
            let earlier = last[index] - before[index];
            let swing = self.high[index] - self.low[index];
            let scale = swing.max(self.tolerances.reltol * now[index].abs());
            let limit = self.tolerance.mul_add(scale, element.floor);
            // The drift still to come if the change shrinks by the same ratio each cycle:
            // Aitken's extrapolation of the last three edges. A change that does not shrink
            // has no bound.
            let tail = if change == 0.0 {
                0.0
            } else if change == earlier {
                Value::INFINITY
            } else {
                change * change / (change - earlier).abs()
            };
            let passed = change.abs() <= limit && tail <= limit;
            self.streaks[index] = if passed { self.streaks[index] + 1 } else { 0 };
            self.residuals[index] = if scale > 0.0 {
                change.abs() / scale
            } else {
                0.0
            };
            all &= passed;
        }
        self.circuit_streak = if all { self.circuit_streak + 1 } else { 0 };
        // The state that has passed for the fewest edges is the last to settle; of those, the
        // one furthest from its limit.
        self.last_settled = (0..self.elements.len())
            .min_by(|&a, &b| {
                self.streaks[a]
                    .cmp(&self.streaks[b])
                    .then(self.residuals[b].total_cmp(&self.residuals[a]))
            })
            .map(|index| (self.elements[index].name.clone(), self.residuals[index]));
        // A slow oscillation passes through stationary points that a short look takes for a
        // steady state, so the circuit must stay within tolerance for a tenth of the cycles
        // it took to get there, and for three edges at least.
        let cycles = self.edges - 1;
        if self.circuit_streak < cycles.div_ceil(10).max(3) {
            return;
        }
        self.detected_at = Some(edge);
        self.detected_cycles = Some(cycles);
        // The window starts on an accepted point: at a source clock's edge, which the solver
        // lands on, or one period on when it stepped past it; at the point that closes a node
        // clock's crossing.
        let start = match (&self.clock, self.period) {
            (Clock::Sources { .. }, Some(period)) if interpolated => edge + period,
            _ => edge,
        };
        self.phase = Phase::Found { start };
    }

    /// What the run found, once it ended at `end`.
    pub(super) fn report(&self, end: Value) -> TransientSteadyState {
        let cycles_in = |start: Value, end: Value| {
            self.period
                .filter(|period| *period > 0.0)
                .map_or(0.0, |period| (end - start) / period)
        };
        let (window, warning) = match self.phase {
            Phase::Searching => (
                None,
                Some(format!(
                    "The circuit had not reached a periodic steady state by the stop time, {}; \
                     the run keeps every point.",
                    seconds(end)
                )),
            ),
            Phase::Found { .. } => (
                None,
                Some(format!(
                    "The circuit reached a periodic steady state at {}, but the stop time came \
                     before the steady-state window began; the run keeps every point.",
                    seconds(self.detected_at.unwrap_or(end))
                )),
            ),
            Phase::Window {
                start,
                end: window_end,
            } => (
                Some((start, end)),
                (end + self.tolerances.landing < window_end).then(|| {
                    format!(
                        "The stop time ended the steady-state window after {:.1} of its {} \
                         cycles.",
                        cycles_in(start, end),
                        self.window_cycles
                    )
                }),
            ),
            Phase::Ended { start, end } => (Some((start, end)), None),
        };
        // A run that found no steady state, or found it too late for its window, is stated by
        // the run's report with every fact here; a window the stop time cut short is stated
        // here alone, since only the engine knows the cycles the window asked for.
        if let (Phase::Window { .. }, Some(warning)) = (&self.phase, &warning) {
            log::warn!("{warning}");
        }
        TransientSteadyState {
            clock: match &self.clock {
                Clock::Sources { .. } => SteadyStateClock::Sources,
                Clock::Node { name, .. } => SteadyStateClock::Node(name.clone()),
            },
            period: self.period,
            cycles: self.detected_cycles.unwrap_or(self.edges.saturating_sub(1)),
            detected_at: self.detected_at,
            discarded_startup: window.is_some() && !self.keep_startup,
            window,
            last_settled: self.last_settled.clone(),
            warning,
        }
    }

    /// Whether the run ended because its window did.
    pub(super) fn ended(&self) -> bool {
        matches!(self.phase, Phase::Ended { .. })
    }
}

/// The first TRNOISE or TRRANDOM source of `netlist`, a subcircuit's included. The circuit
/// plays each as a table of samples drawn for the run, which says nothing of their being
/// random, so they are looked for in the netlist.
fn random_source(netlist: &Netlist) -> Option<&str> {
    use crate::netlist::ElementKind;
    netlist
        .elements
        .iter()
        .chain(
            netlist
                .subcircuits
                .iter()
                .flat_map(|definition| definition.elements()),
        )
        .find(|element| {
            matches!(
                &element.kind,
                ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec)
                    if super::noise::spec_contains_transient_random(spec)
            )
        })
        .map(|element| element.name.as_str())
}

fn never_repeats(source: &str) -> String {
    format!(
        "A .TRAN STEADY run looks for a periodic steady state, but source {source} never \
         repeats, so the circuit has none."
    )
}

/// Carry out `step` for the point at `time`: land on its edge, and drop the rows before the
/// window when it opens. Returns whether the run ends here.
pub(super) fn apply(
    step: SteadyStep,
    (time, tstop): (Value, Value),
    breakpoints: &mut BreakpointManager,
    rows: &mut TransientRows<'_>,
    result: &mut TransientResult,
    retained: &mut usize,
) -> Result<bool, SimulationError> {
    if let Some(edge) = step.breakpoint
        && edge > time
        && edge <= tstop
    {
        breakpoints.add(edge);
    }
    if step.restart {
        let dropped = rows.restart_from_last_row()?;
        // A sink holds every per-point value of its rows; a run in memory holds some in its
        // result beside them.
        result.drop_startup(if rows.keeps_rows() { dropped } else { 0 }, time);
        *retained = crate::engine::Engine::transient_result_value_count(result)
            .saturating_add(rows.unfilled_values());
    }
    Ok(step.stop)
}

/// Remove complete cycles before the run without rounding away the phase
/// or a later cycle increment. Keep the signed remainder on or before zero.
pub(super) fn source_clock_origin(origin: Value, period: Value) -> Value {
    if origin <= -period {
        origin % period
    } else {
        origin
    }
}

/// A distant hold and an advanced origin can differ by more than the
/// largest float even when the clock and its edge are representable.
pub(super) fn source_clock_cycles(time: Value, origin: Value, period: Value) -> Value {
    let elapsed = time - origin;
    if elapsed.is_finite() {
        elapsed / period
    } else {
        time / period - origin / period
    }
}

/// First represented source edge on or after the hold. Rounding the
/// inverse clock up can skip an edge even when the hold is exactly on it.
fn first_source_edge(origin: Value, period: Value, hold: Value) -> Option<Value> {
    let cycle = source_clock_cycles(hold, origin, period).round().max(0.0);
    let mut edge = period.mul_add(cycle, origin);
    if edge < hold {
        edge = period.mul_add(cycle + 1.0, origin);
    }
    (edge.is_finite() && edge >= hold).then_some(edge)
}

/// Two periods share an edge after `multiple` turns of the longer one.
/// When the rounding interval of a cycle count is wider than the 1e-10
/// cycle allowance, division alone can manufacture an integer. Compare
/// both products' residuals at the same represented edge as well.
fn shares_edge(longest: Value, multiple: u64, period: Value) -> bool {
    let turns = multiple as Value;
    let span = longest * turns;
    let cycles = span / period;
    if !is_integral_cycle_count(cycles) {
        return false;
    }
    let count = cycles.round();
    count.next_up() - count <= 2e-10
        || (longest.mul_add(turns, -span) - period.mul_add(count, -span)).abs() / period <= 1e-10
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Recover a whole-Hz clock only when that frequency maps back to the exact
/// period and neither adjacent frequency does.
fn whole_hertz(period: Value) -> Option<u64> {
    let hz = period.recip().round();
    ((1.0..(1_u64 << 53) as Value).contains(&hz)
        && hz.recip() == period
        && (hz + 1.0).recip() != period
        && (hz - 1.0).recip() != period)
        .then_some(hz as u64)
}

/// Denominator of the reduced ratio longest/period. Euclidean remainders
/// give its continued-fraction candidates without walking the time axis.
fn period_multiple(longest: Value, period: Value, horizon: Value) -> Option<u64> {
    if shares_edge(longest, 1, period) {
        return Some(1);
    }
    let (mut a, mut b) = (longest, period);
    let (mut previous, mut denominator) = (1_u64, 0_u64);
    while b > 0.0 {
        let mut digit = (a / b).floor() as u64;
        // Division may have rounded up to the next digit.
        if b.mul_add(digit as Value, -a) > 0.0 {
            digit -= 1;
        }
        let next = denominator.checked_mul(digit)?.checked_add(previous)?;
        let span = next as Value * longest;
        // Distinct fractions with denominators up to d are at least 1/d²
        // apart. Stop before two such ratios could fit the ±32ε relative
        // tolerance of is_integral_cycle_count.
        if span > horizon || 64.0 * Value::EPSILON * next as Value * (span / period) >= 1.0 {
            return None;
        }
        if shares_edge(longest, next, period) {
            return Some(next);
        }
        (previous, denominator) = (denominator, next);
        (a, b) = (b, a % b);
    }
    None
}

/// The smallest span every one of `periods` repeats in, if one fits in `horizon`.
pub(super) fn common_period(periods: &[Value], horizon: Value) -> Option<Value> {
    let longest = periods.iter().copied().fold(0.0, Value::max);
    if longest <= 0.0 || periods.iter().any(|p| !p.is_finite() || *p <= 0.0) {
        return None;
    }
    if periods.iter().all(|&p| p == longest) {
        return Some(longest);
    }
    let horizon = horizon.max(longest);
    // A 1 Hz beat on MHz or GHz carriers can be lost in the rounded
    // period ratio. Use exact integer frequencies where recoverable,
    // then check each forward clock against the shared edge.
    if let Some(hz) = periods.iter().try_fold(0, |common, &period| {
        whole_hertz(period).map(|rate| gcd(common, rate))
    }) {
        let span = 1.0 / hz as Value;
        return (span <= horizon
            && periods.iter().all(|&p| {
                let cycles = p.recip().round() / hz as Value;
                p.mul_add(cycles, -span).abs() <= Value::EPSILON * span
            }))
        .then_some(span);
    }
    let mut multiple = 1_u64;
    for &period in periods {
        let factor = period_multiple(longest, period, horizon)?;
        multiple = multiple.checked_mul(factor / gcd(multiple, factor))?;
        if multiple > 1 << 53 || longest * multiple as Value > horizon {
            return None;
        }
    }
    periods
        .iter()
        .all(|&p| shares_edge(longest, multiple, p))
        .then_some(longest * multiple as Value)
}

/// A time in seconds as an engineer reads it, to four significant digits.
fn seconds(value: Value) -> String {
    const PREFIXES: [(Value, &str); 5] = [
        (1.0, "s"),
        (1e-3, "ms"),
        (1e-6, "us"),
        (1e-9, "ns"),
        (1e-12, "ps"),
    ];
    let magnitude = value.abs();
    let (scale, unit) = PREFIXES
        .iter()
        .copied()
        .find(|&(scale, _)| magnitude >= scale)
        .unwrap_or(PREFIXES[PREFIXES.len() - 1]);
    let scaled = value / scale;
    let decimals = if scaled.abs() >= 100.0 {
        1
    } else if scaled.abs() >= 10.0 {
        2
    } else {
        3
    };
    format!("{scaled:.decimals$} {unit}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_clock_edge_respects_both_sides_of_a_hold() {
        let period = 0.1_f64;
        for origin in [0.0, -0.1, 1.0] {
            let hold = period.mul_add(3.0, origin);
            let edge = |time| first_source_edge(origin, period, time);
            assert_eq!(edge(hold.next_down()), Some(hold));
            assert_eq!(edge(hold), Some(hold));
            assert_eq!(edge(hold.next_up()), Some(period.mul_add(4.0, origin)));
        }
        let tiny = Value::from_bits(1);
        assert_eq!(first_source_edge(-tiny, 1e100, 0.0), Some(1e100));
        assert_eq!(first_source_edge(tiny, 1e100, 0.0), Some(tiny));
        let huge = 2.0_f64.powi(1023);
        assert_eq!(
            first_source_edge(-0.5 * huge, huge, 1.5 * huge),
            Some(1.5 * huge)
        );
    }

    #[test]
    fn the_common_period_of_two_tones_is_their_least_common_multiple() {
        assert_eq!(common_period(&[2e-6, 3e-6], 1.0), Some(6e-6));
        assert_eq!(common_period(&[1e-6], 1.0), Some(1e-6));
        // 1 us and the square root of 2 us never line up.
        assert_eq!(common_period(&[1e-6, 2f64.sqrt() * 1e-6], 1e-3), None);
    }

    #[test]
    fn common_period_certifies_beats_without_counting_every_cycle() {
        for hz in [1e6, 1e9, 1e12] {
            let clocks = [1.0 / hz, 1.0 / (hz + 1.0)];
            assert_eq!(common_period(&clocks, 1.0), Some(1.0));
            assert_eq!(common_period(&clocks, 1.0_f64.next_down()), None);
        }
        assert_eq!(common_period(&[0.1, 0.25, 0.3], 2.0), Some(1.5));
        let tiny = Value::from_bits(1);
        assert_eq!(
            common_period(&[2.0 * tiny, 3.0 * tiny], 8.0 * tiny),
            Some(6.0 * tiny)
        );
        for ratio in [
            2.0_f64.sqrt(),
            std::f64::consts::PI,
            std::f64::consts::E,
            1.0 + 1e-10,
        ] {
            assert_eq!(common_period(&[1.0, 1.0 / ratio], Value::MAX), None);
        }
        assert_eq!(common_period(&[1.0, tiny], Value::MAX), None);
    }

    #[test]
    fn a_rising_crossing_is_counted_once_per_cycle_despite_ringing() {
        let mut crossings = Crossings::new(0.0);
        // A first swing sets the range: 0 to 10 V.
        assert_eq!(crossings.step((0.0, 0.0), (1.0, 10.0)), None);
        assert_eq!(crossings.step((1.0, 10.0), (2.0, 0.0)), None);
        // Rising through 5 V halfway through the step.
        let crossing = crossings.step((2.0, 0.0), (3.0, 10.0)).expect("a crossing");
        assert!((crossing - 2.5).abs() < 1e-12);
        // Ringing about the mid level without falling into the lower quarter is not a cycle.
        assert_eq!(crossings.step((3.0, 10.0), (4.0, 4.0)), None);
        assert_eq!(crossings.step((4.0, 4.0), (5.0, 6.0)), None);
        // Down to the floor and up again is.
        assert_eq!(crossings.step((5.0, 6.0), (6.0, 0.0)), None);
        assert!(crossings.step((6.0, 0.0), (7.0, 10.0)).is_some());
    }

    #[test]
    fn times_read_to_four_significant_digits() {
        assert_eq!(seconds(1.5e-3), "1.500 ms");
        assert_eq!(seconds(250e-6), "250.0 us");
        assert_eq!(seconds(2.0), "2.000 s");
    }
}
