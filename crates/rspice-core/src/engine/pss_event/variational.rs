//! The period map's exact Jacobian, by the variational recurrence of the
//! accepted steps.
//!
//! A traversal integrates `f(x) + dQ(x)/dt + s(t) = 0`. The step of length
//! `h` to `t_k`, on the companion coefficients `(g, v₁, v₂, i₁)` the
//! transient integrated it with, solves `f(x_k) + Q̇_k + s(t_k) = 0` with
//! `Q̇_k = (g·Q_k − v₁·Q_{k−1} − v₂·Q_{k−2})/h − i₁·Q̇_{k−1}`. Its derivative at
//! the accepted solution is the recurrence `Φ = ∂Π/∂z` follows:
//!
//! - `(g/h·C_k + G_k)·δx_k = (v₁·δQ_{k−1} + v₂·δQ_{k−2})/h + i₁·δQ̇_{k−1}`,
//! - `δQ_k = C_k·δx_k` and `δQ̇_k = g/h·δQ_k − (the right-hand side)`,
//!
//! where `G_k` and `C_k` are the small-signal operator's two parts at the
//! accepted point, read in place as event PAC reads them, and each step's
//! matrix is factored once by the sparse solver the transient uses. A
//! segment leaves its image as from a breakpoint: every reactive history is
//! taken from the image's solution, `δQ_0 = δQ_{−1} = C_0·δz`, and the charge
//! derivative history is the image's own, `δQ̇_0 = 0`. A coordinate no charge
//! reads (an algebraic node, a source branch) maps to zero.
//!
//! **Saltation.** An ideal switch changes where its control `c(x)` crosses
//! its threshold. A locked step is landed a resolution short of the crossing,
//! where the switch still holds its state, and the switch changes at the
//! start of the next step, which leaves at order one over a tenth of the
//! mesh's step, before the step to the mesh's target resumes; the instant `τ`
//! the step into it ends at is the root of `c`, so it moves with the state.
//! That step, of length `h_A = τ − t_{k−1}`, ends at `x_τ = x_τ^fix + w·δτ`:
//! the derivative at a fixed end, and `w = ∂x_τ/∂τ`, which solves
//!
//! - `(g/h_A·C_τ + G_τ)·w = (Q̇_τ + i₁·Q̇_{k−1})/h_A + ḃ(τ)`,
//!
//! the step's own residual moved with its end: its charge derivative's
//! `1/h_A` and the sources' right-hand side `b`, read from the left. The
//! crossing holds `∇c·δx_τ = 0`, so `δτ = −∇c·δx_τ^fix / ∇c·w`, and
//!
//! - `δQ_τ += C_τ·w·δτ`, `δQ̇_τ += (g/h_A·C_τ·w − (Q̇_τ + i₁·Q̇_{k−1})/h_A)·δτ`.
//!
//! The steps leaving `τ` move with it. One whose start moves by `a·δτ` and
//! whose end by `b·δτ`, of length `h = t_{k+1} − t_k`, gains in its
//! right-hand side
//!
//! - `((b − a)·(Q̇_{k+1} + i₁·Q̇_k)/h + b·ḃ(t_{k+1}))·δτ`,
//!
//! and its charge derivative keeps the moved end's `b·ḃ(t_{k+1})·δτ`. Gear's
//! second-order formula holds the ratio `r = h/h_p` to the step before it
//! too, so where either length moves it gains
//!
//! - `−(g′·ΔQ_{k+1} + v₂′·ΔQ_k)/h·δr`, `δr = (δh − r·δh_p)/h_p`,
//!
//! with `g′` and `v₂′` the coefficients' rates in `r`, on the step after the
//! last one that moves as well. The first step has `a = 1`. The order-one
//! step that ends a fixed interval after `τ` has `b = 1`, so its length
//! stays, and the next one starts with `a = 1` too, as does one the longest
//! step cuts short of its target; an end at the mesh's target stays,
//! `b = 0`, and the steps after it do not move.
//!
//! Those charge derivatives are the companions' own,
//! `Q̇_k = (g·ΔQ_k + v₂·ΔQ_{k−1})/h − i₁·Q̇_{k−1}`, with the charge steps
//! `ΔQ_k` taken on the mean of the two points' `C`. A clock-driven switch's
//! control is fixed by its source, `∇c·δx_τ = 0`, and its saltation
//! vanishes.
//!
//! **Scope.** The recurrence is the map's exact derivative where every
//! charge the circuit stores is one a segment takes from its starting
//! solution and the small-signal operator linearizes what the transient
//! integrates on the step's companion coefficients. Capacitors, inductors,
//! their couplings and the native semiconductors' junction, diffusion and
//! gate charges are: a run's start evaluates each of them at the solution it
//! starts from, so a segment from an iterate integrates the iterate's
//! charges. A memoryless code model whose partials are its outputs' exact
//! derivatives (an OTA, a varistor) stores nothing, and is linearized at
//! each point's own solution. A runtime Verilog-A instance whose state is its
//! integrals and derivatives is carried with their outputs as unknowns
//! ([`super::instances`]). A device whose state is a coordinate of its own or
//! that the start leaves as the image held it (a Verilog-A module's events
//! and its other operators; any other code model; a core, a memristor, a
//! thermal resistor; the B3SOI FD/PD models), a stamp that is not `G + jωC`,
//! the Xyce dialect's one-step integration, or a step that arrives without
//! its coefficients keeps the finite-difference columns, and a recurrence the
//! orbit's seeded directions do not confirm gives way to them. A saltation is
//! exact where the charges are linear, the source-driven residual is the
//! independent sources' and the companions are
//! backward Euler's, the trapezoid's or Gear's; elsewhere it is the nearest
//! the recurrence states, and the directions decide.
//!
//! **Code models.** A logic gate, Schmitt trigger, flip-flop, phase
//! detector or sample-and-hold whose state event shooting carries changes
//! where an input crosses its level, and its landing is an instant as a
//! switch's is, its control the input's two nodes. An output's source `q`
//! is a state of the recurrence: over a step,
//!
//! - `δq_{k+1} = carried·δq_k + Σ rate_i·(δT_end,i − δT_start,i) +
//!   ∂q/∂u_k·δu_k + ∂q/∂u_{k+1}·δu_{k+1}`,
//!
//! each interval `i` running between the step's ends and the output's edge,
//! `Td` after the instant its input crossed at, and the port's current
//! moves by `∂i/∂q·δq_{k+1}` with it. A point the model asked for a fixed
//! interval after such an instant (the edge, `Tripdt` after it, a ramp's
//! end) moves with that instant as the end of the order-one step after a
//! landing does. An instant the step into it ends at moves each source by
//! its rate there, as it moves the circuit by `w`, and that rate joins
//! `ḃ(τ)`. The sources a code model holds as coordinates close `z`, and
//! their rows and columns close `Φ`.
//!
//! The noise response alone can continue through a drive corner where
//! the linearized operators stay constant (see [`continue_noise_trapezoids`]).
//! Its forward and transpose solves share that choice and production
//! still checks the response against the retained period map.

use std::cell::RefCell;

use super::instances::{Declined, HeldMove, Instances, SlotMap, Stamped, StepTolerances};
use super::newton::Orbit;
use super::pac::Linearizer;
use super::pnoise::{NoiseCatalog, PointNoise};
use crate::circuit::SourceTimeSide;
use crate::engine::SimulationError;
use crate::engine::transient::state_capture::{
    AcceptedPointObserver, AcceptedStep, CapturedTransientState,
};
use crate::numerics::integration::CompanionCoefficients;
use crate::solver::{FactorizationRequest, NumericFactorizationPolicy, StaticMatrix};
use crate::xspice::{EventSourceNodes, XspiceEventTime};
use crate::{CircuitData, Value};

/// How many columns go through the steps together.
const COLUMNS_PER_BLOCK: usize = 32;

/// An ideal switch as the recurrence reads it.
struct SwitchSite {
    /// The control: node voltages `(positive, negative)`, or a branch
    /// current at a solution index.
    control: SwitchControl,
    /// `1/RON` and `1/ROFF`.
    conductances: (Value, Value),
}

#[derive(Clone, Copy)]
enum SwitchControl {
    Voltage(usize, usize),
    Current(usize),
}

/// What an accepted point holds of one switch.
#[derive(Clone, Copy, PartialEq)]
struct SwitchSample {
    state: u64,
    conductance: Value,
}

/// One accepted point of the linearized traversal.
struct Point {
    time: Value,
    g: Vec<Value>,
    c: Vec<Value>,
    solution: Vec<Value>,
    step: Option<AcceptedStep>,
    switches: Vec<SwitchSample>,
    /// Every device noise source here, when the traversal collects them.
    noise: Vec<PointNoise>,
    /// The accepted state here of each code model the recurrence carries.
    models: Vec<Vec<Value>>,
    /// What the step to here does to each value the instances hold.
    held: Vec<HeldMove>,
    /// How fast the balance of a row here moves with time alone, beside the
    /// independent sources: an instance's output on a ramp.
    rates: Vec<(usize, Value)>,
}

impl Point {
    /// [`source_rate`] here, with what the instances add.
    fn source_rate(&self, circuit: &CircuitData, n: usize) -> Option<Vec<Value>> {
        let mut rate = source_rate(circuit, self.time, n)?;
        for &(row, value) in &self.rates {
            rate[row] += value;
        }
        Some(rate)
    }
}

/// The unknowns of a linearized period's matrices and the entries they
/// store: the circuit's, then those the runtime Verilog-A instances add.
pub(super) struct Layout {
    /// How many unknowns the circuit has, and how many there are.
    circuit: usize,
    pub(super) unknowns: usize,
    pub(super) positions: Vec<(usize, usize)>,
    /// Where the circuit's stored entries are among them; empty when no
    /// instance adds any.
    places: Vec<usize>,
    index: std::collections::HashMap<(usize, usize), usize>,
}

impl Layout {
    /// The layout beside a matrix that stores its entries and factors each
    /// step's once; `None` where that would not store what the circuit's does.
    pub(super) fn of(
        structure: &StaticMatrix,
        circuit: usize,
        instances: &Instances,
    ) -> Result<Option<(Self, StaticMatrix)>, SimulationError> {
        let unknowns = circuit + instances.unknowns();
        let stored: Vec<(usize, usize)> = structure.stored_positions().collect();
        let mut entries: std::collections::BTreeSet<(usize, usize)> =
            instances.positions().into_iter().collect();
        for position in &stored {
            entries.remove(position);
        }
        let pattern: Vec<(usize, usize, Value)> = stored
            .iter()
            .copied()
            .chain(entries)
            .map(|(row, col)| (row, col, 0.0))
            .collect();
        let mut options = structure.solver_options();
        options.numeric_factorization = NumericFactorizationPolicy::ReusePivotSequence;
        let template =
            StaticMatrix::from_triplets_with_options(unknowns, unknowns, &pattern, options)
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "the linearized period has no step matrix: {error}"
                    ))
                })?;
        let positions: Vec<(usize, usize)> = template.stored_positions().collect();
        let (mut places, mut index) = (Vec::new(), std::collections::HashMap::new());
        if instances.is_empty() {
            if positions != stored {
                return Ok(None);
            }
        } else {
            index.extend(positions.iter().copied().zip(0..));
            let Some(found) = stored
                .iter()
                .map(|position| index.get(position).copied())
                .collect::<Option<Vec<_>>>()
            else {
                return Ok(None);
            };
            places = found;
        }
        let layout = Self {
            circuit,
            unknowns,
            positions,
            places,
            index,
        };
        Ok(Some((layout, template)))
    }

    /// The circuit's operators `G` and `C` with what the instances add, and
    /// that `C` before the charges of the instances' equations; `None` where
    /// an entry has no place.
    pub(super) fn place(
        &self,
        (g, c): (Vec<Value>, Vec<Value>),
        stamped: &Stamped,
    ) -> Option<(Vec<Value>, Vec<Value>, Vec<Value>)> {
        let (mut g, mut taken) = (self.spread(g), self.spread(c));
        self.add(&mut g, &stamped.g)?;
        self.add(&mut taken, &stamped.integrals)?;
        let mut c = taken.clone();
        self.add(&mut c, &stamped.charges)?;
        Some((g, c, taken))
    }

    /// Values on the circuit's stored entries, on all of them.
    fn spread(&self, values: Vec<Value>) -> Vec<Value> {
        if self.places.is_empty() {
            return values;
        }
        let mut spread = vec![0.0; self.positions.len()];
        for (&place, value) in self.places.iter().zip(values) {
            spread[place] = value;
        }
        spread
    }

    /// Add `entries` to `values`; `None` where one has no place.
    fn add(&self, values: &mut [Value], entries: &[(usize, usize, Value)]) -> Option<()> {
        for &(row, col, value) in entries {
            values[*self.index.get(&(row, col))?] += value;
        }
        Some(())
    }
}

/// The accepted points of a traversal, the part of the first one's `C` that
/// a segment takes from its solution, and how each coordinate a runtime
/// Verilog-A instance holds meets the recurrence.
struct Traversed {
    points: Vec<Point>,
    taken: Vec<Value>,
    slots: Vec<SlotMap>,
}

/// A corner of the independent drive restarts transient integration even
/// when the linearized noise system is constant across it. For an RC at
/// equilibrium, a backward Euler step of length h loses (h/(τ+h))² of kT/C
/// with the white current integrated over h. A trapezoid preserves kT/C.
///
/// Continue the neighboring trapezoids only for that homogeneous response.
/// Require fixed times and unchanged operators and noise. Bound the step
/// by the larger neighboring trapezoid so a stiff mode sees no larger
/// interval. Switch landings, the period boundary, changes in bias-dependent
/// stamps and other methods keep their original integration. The accepted
/// orbit itself is never modified.
fn continue_noise_trapezoids(points: &mut [Point]) {
    for index in 2..points.len().saturating_sub(1) {
        let (before, after, next) = (&points[index - 1], &points[index], &points[index + 1]);
        let Some(step) = after.step else { continue };
        if step.coefficients.coeff_i_n != 0.0 || step.coefficients.coeff_v_n_minus_1 != 0.0 {
            continue;
        }
        let (Some(left), Some(right)) = (before.step, next.step) else {
            continue;
        };
        if left.coefficients.coeff_i_n != 1.0
            || right.coefficients.coeff_i_n != 1.0
            || step.step > left.step.max(right.step)
            || [left, step, right]
                .iter()
                .any(|s| s.follows != 0.0 || s.dated_by.is_some() || s.dated_logic.is_some())
        {
            continue;
        }
        let same = |other: &Point| {
            other.switches == before.switches
                && other.g == before.g
                && other.c == before.c
                && other.noise == before.noise
        };
        if same(&points[index - 2]) && same(after) && same(next) {
            points[index].step = Some(AcceptedStep {
                coefficients: CompanionCoefficients::trapezoidal(),
                ..step
            });
        }
    }
}

/// A change at the start of a step, whose instant `τ` the step into it ended
/// at: with `δτ = −∇c·δx_τ / rate`, the step's start moves by
/// `δQ_τ += charge·δτ` and `δQ̇_τ += history·δτ`, and the step and each one
/// after it that the instant moves by its own [`Move`].
struct Saltation {
    /// Which of the traversal's instants this is, in the order they came.
    instant: usize,
    gradient: Vec<(usize, Value)>,
    /// `∇c·w`.
    rate: Value,
    /// `w = ∂x_τ/∂τ`.
    slope: Vec<Value>,
    /// `C_τ·w`.
    charge: Vec<Value>,
    /// `g/h_A·C_τ·w − (Q̇_τ + i₁·Q̇_{k−1})/h_A`.
    history: Vec<Value>,
    /// Each code model source's rate at `τ`, with the circuit's own move
    /// `w` read through the source's partials there: `δq_τ += rate·δτ`.
    sources: Vec<Value>,
    /// The last step the instant moves.
    last: usize,
}

/// The rows of a driven port's positive and negative nodes, and its
/// conductance.
type SourceDrive = ((Option<usize>, Option<usize>), Value);

/// A code model source over one step, or a value a Verilog-A instance holds
/// from one sample to the next:
/// `δq_end = carried·δq'_start + Σ_p rate_p·δτ_p + start·δx_start +
/// end·δx_end`, each port it drives moving its current by
/// `conductance·δq_end`. `q'` is the source itself, or the held value whose
/// place it takes.
struct SourceStep {
    /// Each port the source drives.
    drives: Vec<SourceDrive>,
    /// What a unit of it at the step's start adds to the balance of each row
    /// at the step's end.
    enters: Vec<(usize, Value)>,
    /// The place of `q'` among the sources.
    from: usize,
    carried: Value,
    /// Each instant that moves the source over the step, and how far.
    instants: Vec<(usize, Value)>,
    /// The partials in the variation at the step's start (at a fixed end,
    /// where an instant starts the step: the instant's own move of the
    /// start is among `instants`) and at its end.
    start: Vec<(usize, Value)>,
    end: Vec<(usize, Value)>,
    /// `∂q_end/∂t_end`, every other time held: how an instant the step
    /// ends at moves the source.
    end_rate: Value,
    /// Where `end` feeds the step's own balance back through the drives:
    /// `ζ = A⁻¹·u`, `u` the balance one unit of the source adds, and
    /// `1 − end·ζ`.
    coupling: Option<(Vec<Value>, Value)>,
}

/// A traversal's steps, the matrix they are solved in, and each code model
/// source they carry as its instance and accepted-state slot.
type RecurrenceSteps = (Vec<Step>, Working, Vec<(usize, usize)>);

/// Where a code model dated the change a time follows from.
enum Dated {
    /// At one of the traversal's instants.
    Instant(usize),
    /// Before the traversal, which keeps it.
    Before,
    /// Inside the traversal, but at no instant it dated.
    Unknown,
}

/// The instant whose landing dated a change at `since`: the latest whose
/// landing is at or before it, the change inside the step that leaves it.
/// `landings` holds each instant's point.
fn dated_instant(landings: &[usize], times: &[Value], since: Value) -> Dated {
    let slack = 4.0 * Value::EPSILON * since.abs();
    if since < times[0] - slack {
        return Dated::Before;
    }
    landings
        .iter()
        .enumerate()
        .rev()
        .find(|&(_, &point)| {
            times[point] - slack <= since
                && times
                    .get(point + 1)
                    .is_some_and(|&next| since <= next + slack)
        })
        .map_or(Dated::Unknown, |(instant, _)| Dated::Instant(instant))
}

/// The instant a point moves with and how far it follows it, where it
/// moves.
type Follows = Option<(usize, Value)>;

/// Add `value` to `instant`'s entry of `list`.
fn add_to(list: &mut Vec<(usize, Value)>, instant: usize, value: Value) {
    match list.iter_mut().find(|(known, _)| *known == instant) {
        Some((_, total)) => *total += value,
        None => list.push((instant, value)),
    }
}

impl SourceStep {
    /// The source `listed`, at `place` among the sources, over a step whose
    /// start and end move with the
    /// instants `ends`, each with its share, whose output edge moves with
    /// `edge`, and whose start moves by `w` with `moved` where an instant
    /// starts it; `None` where a jump the step's times do not cancel
    /// leaves it no finite derivative.
    fn of(
        (listed, place): (&EventSourceNodes, usize),
        ends: (Follows, Follows),
        edge: Follows,
        moved: Option<(usize, &[Value])>,
    ) -> Option<Self> {
        let source = &listed.source;
        let at = |time: XspiceEventTime| match time {
            XspiceEventTime::Start => ends.0,
            XspiceEventTime::Edge => edge,
            XspiceEventTime::End => ends.1,
        };
        let mut instants: Vec<(usize, Value)> = Vec::new();
        let mut end_rate = 0.0;
        for &(from, to, rate) in &source.intervals {
            if to == XspiceEventTime::End {
                end_rate += rate;
            }
            // The interval's length moves by its end's move less its
            // start's.
            let mut lengths: Vec<(usize, Value)> = Vec::new();
            for (time, sign) in [(to, 1.0), (from, -1.0)] {
                if let Some((instant, share)) = at(time) {
                    add_to(&mut lengths, instant, sign * share);
                }
            }
            for (instant, length) in lengths {
                if length == 0.0 {
                    continue;
                }
                if !rate.is_finite() {
                    return None;
                }
                add_to(&mut instants, instant, rate * length);
            }
        }
        let (mut start, mut end) = (Vec::new(), Vec::new());
        for &(nodes, at_start, at_end) in &listed.inputs {
            for (row, sign) in node_gradient(nodes) {
                if at_start != 0.0 {
                    start.push((row, sign * at_start));
                }
                if at_end != 0.0 {
                    end.push((row, sign * at_end));
                }
            }
        }
        // An instant at the step's start moves the inputs there by `w`.
        if let Some((instant, slope)) = moved {
            let shift: Value = start
                .iter()
                .map(|&(row, partial)| partial * slope[row])
                .sum();
            if shift != 0.0 {
                add_to(&mut instants, instant, shift);
            }
        }
        instants.retain(|&(_, value)| value != 0.0);
        if !source.carried.is_finite()
            || listed
                .drives
                .iter()
                .any(|(_, conductance)| !conductance.is_finite())
            || instants.iter().any(|(_, value)| !value.is_finite())
            || start
                .iter()
                .chain(&end)
                .any(|(_, value)| !value.is_finite())
        {
            return None;
        }
        Some(Self {
            drives: listed
                .drives
                .iter()
                .map(|&((positive, negative), conductance)| {
                    ((row(positive), row(negative)), conductance)
                })
                .collect(),
            enters: Vec::new(),
            from: place,
            carried: source.carried,
            instants,
            start,
            end,
            end_rate,
            coupling: None,
        })
    }

    /// The held value `moved` over its step, where the first held value is
    /// the source at `first`.
    fn held(moved: &HeldMove, first: usize) -> Self {
        Self {
            drives: Vec::new(),
            enters: moved.enters.clone(),
            from: first + moved.from.unwrap_or(0),
            carried: if moved.from.is_some() { 1.0 } else { 0.0 },
            instants: Vec::new(),
            start: Vec::new(),
            end: moved
                .takes
                .map(|unknown| (unknown, 1.0))
                .into_iter()
                .collect(),
            end_rate: 0.0,
            coupling: None,
        }
    }

    /// Whether the source moves the current of any port it drives.
    fn drives_any(&self) -> bool {
        self.drives
            .iter()
            .any(|&(_, conductance)| conductance != 0.0)
    }

    /// Add to `rhs` the balance `q` of the source adds: each driven port's
    /// current moves by `conductance·q`, out of its positive node.
    fn stamp(&self, rhs: &mut [Value], q: Value) {
        for &((positive, negative), conductance) in &self.drives {
            let current = conductance * q;
            if let Some(row) = positive {
                rhs[row] -= current;
            }
            if let Some(row) = negative {
                rhs[row] += current;
            }
        }
    }

    /// Add to `rhs` what the balance at the step's end takes of `q` of the
    /// source at its start.
    fn enter(&self, rhs: &mut [Value], q: Value) {
        for &(row, value) in &self.enters {
            rhs[row] += value * q;
        }
    }

    /// The transpose of [`SourceStep::enter`] for a unit `q`.
    fn enter_transposed(&self, adjoint: &[Value]) -> Value {
        self.enters
            .iter()
            .map(|&(row, value)| value * adjoint[row])
            .sum()
    }

    /// What the balance `stamp` adds reads of `adjoint`: the transpose of
    /// [`SourceStep::stamp`] for a unit `q`.
    fn stamp_transposed(&self, adjoint: &[Value]) -> Value {
        let mut reads = self
            .drives
            .iter()
            .map(|&((positive, negative), conductance)| {
                let positive = positive.map_or(0.0, |row| adjoint[row]);
                let negative = negative.map_or(0.0, |row| adjoint[row]);
                conductance * (negative - positive)
            });
        let first = reads.next().unwrap_or(0.0);
        reads.fold(first, |total, read| total + read)
    }

    /// `end·δx`.
    fn read_end(&self, x: &[Value]) -> Value {
        self.end
            .iter()
            .map(|&(row, partial)| partial * x[row])
            .sum()
    }
}

/// What an instant does to a step whose start moves by `a·δτ` and whose end
/// by `b·δτ`: its right-hand side moves by `rhs·δτ` and its charge derivative
/// by `end_rate·δτ`.
struct Move {
    /// What the step's lengths and its moved end add to its balance.
    rhs: Vec<Value>,
    /// `b·ḃ(t_{k+1})`; empty for an end that stays.
    end_rate: Vec<Value>,
}

/// One step of the recurrence.
struct Step {
    /// `G_k` on the structure's stored positions.
    g: Vec<Value>,
    /// `C_k` on the structure's stored positions.
    c: Vec<Value>,
    /// `g/h`, `v₁/h`, `v₂/h` and `i₁`.
    weights: (Value, Value, Value, Value),
    /// How far the step's end moves with the landing it follows.
    follows: Value,
    /// The instant the step's end moves with, when it moves.
    end_follows: Option<usize>,
    /// The change at the step's start.
    saltation: Option<Box<Saltation>>,
    /// What each instant that moves the step, its start, its end or the
    /// length of the step before it, does to it, the latest instant first.
    moves: Vec<(usize, Move)>,
    /// Each source over the step.
    sources: Vec<SourceStep>,
    /// The inputs of the filters that sample where it ends.
    sampled: Vec<usize>,
}

/// The matrix every step is solved in, one step's values at a time. An orbit
/// that rings takes 1e5 steps, and a factored matrix for each was kilobytes
/// a step where its values are a few hundred bytes.
struct Working {
    matrix: StaticMatrix,
    /// The step whose values it holds.
    step: Option<usize>,
}

impl Working {
    /// The matrix of `step`, the recurrence's `index`th, whose charge operator
    /// is `c`.
    ///
    /// It is `A_k = g/h·C_k + G_k`, with what each sum rounds away: a node
    /// that a blocked junction holds, beside one that conducts, keeps its
    /// conductance there alone.
    fn of(&mut self, index: usize, step: &Step, c: &[Value]) -> &mut StaticMatrix {
        if self.step.replace(index) != Some(index) {
            let weight = step.weights.0;
            let (values, remainders) = self.matrix.values_and_remainders_mut();
            for ((value, g), c) in values.iter_mut().zip(&step.g).zip(c) {
                *value = g + weight * c;
            }
            for (((lo, value), &g), c) in (remainders.into_iter().flatten())
                .zip(values)
                .zip(&step.g)
                .zip(c)
            {
                let product = weight * c;
                let added = *value - g;
                *lo = (g - (*value - added)) + (product - added) + weight.mul_add(*c, -product);
            }
            self.matrix.vouch_for_exact_sums();
        }
        &mut self.matrix
    }
}

fn row(node: usize) -> Option<usize> {
    node.checked_sub(1)
}

/// `e₊ − e₋` on the rows of the nodes `(positive, negative)`.
fn node_gradient((positive, negative): (usize, usize)) -> Vec<(usize, Value)> {
    [(positive, 1.0), (negative, -1.0)]
        .into_iter()
        .filter_map(|(node, sign)| row(node).map(|index| (index, sign)))
        .collect()
}

impl SwitchSite {
    fn sites(circuit: &CircuitData) -> Vec<Self> {
        let voltage = circuit.vswitches.iter().map(|switch| Self {
            control: SwitchControl::Voltage(switch.ctrl_pos, switch.ctrl_neg),
            conductances: (1.0 / switch.ron, 1.0 / switch.roff),
        });
        let current = circuit.iswitches.iter().map(|switch| Self {
            control: SwitchControl::Current(switch.ctrl_branch.unwrap_or(0)),
            conductances: (1.0 / switch.ron, 1.0 / switch.roff),
        });
        voltage.chain(current).collect()
    }

    fn gradient(&self) -> Vec<(usize, Value)> {
        match self.control {
            SwitchControl::Voltage(positive, negative) => node_gradient((positive, negative)),
            SwitchControl::Current(index) => {
                row(index).map(|index| (index, 1.0)).into_iter().collect()
            }
        }
    }

    /// Whether `from → to` is the ideal step between `1/ROFF` and `1/RON`.
    fn is_ideal_change(&self, from: &SwitchSample, to: &SwitchSample) -> bool {
        let (on, off) = self.conductances;
        let close = |a: Value, b: Value| (a - b).abs() <= 1.0e-12 * a.abs().max(b.abs());
        from.state != to.state
            && ((close(from.conductance, off) && close(to.conductance, on))
                || (close(from.conductance, on) && close(to.conductance, off)))
    }
}

/// The sample of every switch at a point, in [`SwitchSite::sites`] order.
fn sample_switches(
    circuit: &CircuitData,
    sites: &[SwitchSite],
    solution: &[Value],
) -> Vec<SwitchSample> {
    let mut samples = Vec::with_capacity(sites.len());
    let mut conductances = circuit
        .vswitches
        .iter()
        .map(|switch| {
            (
                switch.state() as u64,
                switch.small_signal_conductance(solution),
            )
        })
        .chain(circuit.iswitches.iter().map(|switch| {
            (
                switch.state() as u64,
                switch.small_signal_conductance(solution),
            )
        }));
    for _ in sites {
        let (state, conductance) = conductances.next().unwrap_or((0, 0.0));
        samples.push(SwitchSample { state, conductance });
    }
    samples
}

impl Orbit<'_> {
    /// Whether the recurrence is the exact derivative of this circuit's
    /// traversals, before any is linearized, with the code models event
    /// shooting carries whose every move the recurrence states; or why not.
    pub(super) fn admits_variational(
        &self,
        image: &CapturedTransientState,
    ) -> Result<(), Declined> {
        let circuit = &image.circuit;
        Instances::admits(circuit)?;
        // The continuous stamp alone omits the digital scheduler. Difference
        // full, signature-preserving traversals of a mixed orbit instead.
        #[cfg(feature = "veriloga")]
        if circuit.has_mixed_signal_hosts() {
            return Err(Declined::default());
        }
        let coordinates = self.basis.code_model_slots().len() + self.basis.instance_slots();
        let charges = circuit.segment_takes_every_other_charge_from_its_start();
        // A solution-controlled capacitance steps `½(C₀ + C₁)·Δv`, whose
        // derivative no charge at either end carries; its law joins the
        // operators of a forced period instead.
        let admitted = self.engine.config.resolved_numerical_policy().periodic
            != crate::config::PeriodicPolicy::Xyce
            && self.basis.dimension() == image.solution.len() + coordinates
            && charges
            && !circuit.capacitors.has_solution_controlled_values();
        admitted.then_some(()).ok_or_else(Declined::default)
    }

    /// `Φ` at `z` by the variational recurrence of one traversal over `mesh`,
    /// or `None` where it is not the map's exact derivative.
    pub(super) fn variational_jacobian(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
    ) -> Result<Option<Vec<Vec<Value>>>, SimulationError> {
        match self.linearize_with_noise(image, z, mesh, None)? {
            Ok(linearized) => Ok(Some(linearized.recurrence.monodromy()?)),
            Err(Declined(reason)) => {
                log::debug!("event PSS: no recurrence states the period: {reason:?}");
                Ok(None)
            }
        }
    }

    /// The variational recurrence of one traversal from `image` with `z`
    /// written over `mesh`, with the traversal's accepted points beside it,
    /// or why it is not the map's exact derivative.
    pub(super) fn linearize(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
    ) -> Result<Result<Linearized, Declined>, SimulationError> {
        self.linearize_with_noise(image, z, mesh, None)
    }

    /// [`Orbit::linearize`], with every device noise source read at every
    /// accepted point when `noise` asks for them.
    pub(super) fn linearize_with_noise(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
        noise: Option<&NoiseCatalog>,
    ) -> Result<Result<Linearized, Declined>, SimulationError> {
        if let Err(declined) = self.admits_variational(image) {
            return Ok(Err(declined));
        }
        let start = self.basis.write(image, z)?;
        let carried: Vec<usize> = start
            .circuit
            .xspice_instances
            .iter()
            .enumerate()
            .filter(|(_, instance)| instance.event_sources_are_complete())
            .map(|(index, _)| index)
            .collect();
        let structure = self.engine.build_matrix(&start.circuit)?;
        let mut instances = match self.instances(&start, mesh.len()) {
            Ok(instances) => instances,
            Err(declined) => return Ok(Err(declined)),
        };
        let Some((layout, mut template)) =
            Layout::of(&structure, start.solution.len(), &instances)?
        else {
            return Ok(Err(Declined::default()));
        };
        // No shorter step is left to try where one does not solve.
        template.extend_unsettled_solves();
        let working = Working {
            matrix: template,
            step: None,
        };
        // A step keeps its matrix, its charges' operator and its solution.
        crate::ResourceLimitError::ensure(
            crate::ResourceKind::ResultValues,
            mesh.len()
                .saturating_mul(2 * layout.positions.len() + layout.unknowns),
            self.engine.config.resource_limits.max_result_values,
        )?;
        let traversed = self.linearized_points(
            &start,
            mesh,
            (&structure, &layout),
            noise,
            &carried,
            &mut instances,
        )?;
        let Traversed {
            mut points,
            taken,
            slots,
        } = match traversed {
            Ok(traversed) => traversed,
            Err(declined) => return Ok(Err(declined)),
        };
        if noise.is_some() {
            continue_noise_trapezoids(&mut points);
        }
        let sites = SwitchSite::sites(&start.circuit);
        let Some((steps, working, sources)) = Self::recurrence_steps(
            &start.circuit,
            &mut points,
            (&layout, working),
            &sites,
            &carried,
        )?
        else {
            return Ok(Err(Declined::default()));
        };
        // Each source a code model holds as a coordinate of `z`.
        let Some(coordinates) = self
            .basis
            .code_model_slots()
            .into_iter()
            .map(|slot| sources.iter().position(|source| *source == slot))
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(Err(Declined::default()));
        };
        let kept = instances.constants();
        let constants = (layout.circuit..)
            .zip(&slots)
            .filter(|(_, slot)| matches!(slot, SlotMap::Unknown(unknown) if kept.contains(unknown)))
            .map(|(coordinate, _)| coordinate)
            .collect();
        let instants = steps.iter().filter(|step| step.saltation.is_some()).count();
        let c0 = std::mem::take(&mut points[0].c);
        NoiseCatalog::complete(noise, points.iter_mut().map(|point| &mut point.noise));
        let noise = points
            .iter_mut()
            .map(|point| std::mem::take(&mut point.noise))
            .collect();
        let (times, solutions) = points
            .into_iter()
            .map(|mut point| {
                point.solution.truncate(layout.circuit);
                (point.time, point.solution)
            })
            .unzip();
        Ok(Ok(Linearized {
            recurrence: Recurrence {
                samplers: instances.samplers(),
                circuit: layout.circuit,
                n: layout.unknowns,
                positions: layout.positions,
                c0,
                taken,
                slots,
                constants,
                steps,
                instants,
                held: sources.len(),
                sources: sources.len() + instances.held(),
                coordinates,
                working: RefCell::new(working),
            },
            times,
            solutions,
            noise,
        }))
    }

    /// The runtime Verilog-A instances of the traversal of `steps` steps that
    /// leaves `start`.
    pub(super) fn instances(
        &self,
        start: &CapturedTransientState,
        steps: usize,
    ) -> Result<Instances, Declined> {
        let newton = &self.engine.config.convergence_config;
        Instances::of(
            start,
            self.basis,
            self.config.period() / steps.max(1) as Value,
            StepTolerances {
                relative: newton.voltage_reltol,
                current: newton.current_abstol,
                voltage: newton.voltage_abstol,
            },
        )
    }

    /// One traversal from `start`, linearized at every accepted point, with
    /// the device noise sources there when `noise` asks for them; or why it
    /// is not: its stamps are not `G + jωC`, or an instance does something
    /// the recurrence does not state.
    fn linearized_points(
        &self,
        start: &CapturedTransientState,
        mesh: &[Value],
        (structure, layout): (&StaticMatrix, &Layout),
        noise: Option<&NoiseCatalog>,
        carried: &[usize],
        instances: &mut Instances,
    ) -> Result<Result<Traversed, Declined>, SimulationError> {
        let sites = SwitchSite::sites(&start.circuit);
        let models = |circuit: &CircuitData| -> Vec<Vec<Value>> {
            carried
                .iter()
                .map(|&index| circuit.xspice_instances[index].accepted_states())
                .collect()
        };
        let with_noise = noise.is_some();
        let mut linearizer = Linearizer::new(self.engine, &start.circuit, structure, noise)?;
        if !instances.is_empty() {
            linearizer = linearizer.without_instances();
        }
        let first =
            linearizer.operator(start.time, &start.circuit, &start.solution, 1.0, with_noise)?;
        let doubled =
            linearizer.operator(start.time, &start.circuit, &start.solution, 2.0, false)?;
        let scale = first
            .g
            .iter()
            .chain(&first.c)
            .fold(0.0, |m: Value, v| m.max(v.abs()));
        if first
            .g
            .iter()
            .zip(&doubled.g)
            .chain(first.c.iter().zip(&doubled.c))
            .any(|(a, b)| (a - b).abs() > 1.0e-9 * a.abs().max(b.abs()).max(1.0e-12 * scale))
        {
            return Ok(Err(Declined::default()));
        }
        // The instances' operators at a point beside the circuit's, their
        // unknowns closing its solution; with `C` before their charges.
        let extended = |instances: &mut Instances,
                        point: Point,
                        circuit: &CircuitData|
         -> Result<(Point, Vec<Value>), Declined> {
            if instances.is_empty() {
                return Ok((point, Vec::new()));
            }
            let stamped =
                instances.stamp(point.time, circuit, &point.solution, point.step.as_ref())?;
            let (g, c, taken) = layout
                .place((point.g, point.c), &stamped)
                .ok_or_else(Declined::default)?;
            let mut solution = point.solution;
            solution.extend(stamped.unknowns);
            Ok((
                Point {
                    g,
                    c,
                    solution,
                    held: stamped.held,
                    rates: stamped.rates,
                    ..point
                },
                taken,
            ))
        };
        let first = Point {
            time: start.time,
            switches: sample_switches(&start.circuit, &sites, &start.solution),
            g: first.g,
            c: first.c,
            solution: start.solution.clone(),
            step: None,
            noise: first.noise,
            models: models(&start.circuit),
            held: Vec::new(),
            rates: Vec::new(),
        };
        let (mut first, mut taken) = match extended(&mut *instances, first, &start.circuit) {
            Ok(first) => first,
            Err(declined) => return Ok(Err(declined)),
        };
        if let Some(noise) = noise {
            let solution = &start.solution;
            noise.collect_instances(&mut first.noise, instances, &start.circuit, solution)?;
        }
        let linearizer = RefCell::new(linearizer);
        let carried_instances = RefCell::new(&mut *instances);
        let declined = RefCell::new(None);
        let points = RefCell::new(vec![first]);
        let observer =
            |time: Value, circuit: &CircuitData, solution: &[Value], step: Option<AcceptedStep>| {
                if declined.borrow().is_some() {
                    return Ok(());
                }
                let operator = linearizer
                    .borrow_mut()
                    .operator(time, circuit, solution, 1.0, with_noise)?;
                let point = Point {
                    time,
                    switches: sample_switches(circuit, &sites, solution),
                    g: operator.g,
                    c: operator.c,
                    solution: solution.to_vec(),
                    step,
                    noise: operator.noise,
                    models: models(circuit),
                    held: Vec::new(),
                    rates: Vec::new(),
                };
                let mut instances = carried_instances.borrow_mut();
                let mut point = match extended(&mut instances, point, circuit) {
                    Ok((point, _)) => point,
                    Err(reason) => {
                        *declined.borrow_mut() = Some(reason);
                        return Ok(());
                    }
                };
                if let Some(noise) = noise {
                    noise.collect_instances(&mut point.noise, &instances, circuit, solution)?;
                }
                let mut points = points.borrow_mut();
                // The segment offers its start, and an instant it accepts twice
                // keeps its later state, which the next step starts from.
                // Its step is the first acceptance's, which moved the time.
                match points.last_mut() {
                    Some(last) if time <= last.time => {
                        let step = match point.step {
                            Some(step) if step.step > 0.0 => Some(step),
                            _ => last.step,
                        };
                        *last = Point { step, ..point };
                    }
                    _ => points.push(point),
                }
                Ok(())
            };
        let observer: &AcceptedPointObserver<'_> = &observer;
        self.engine.run_tran_segment_from_image(
            self.netlist,
            start,
            (&self.sampled_mesh(start, mesh), None),
            self.max_step,
            Some(observer),
            self.abort,
        )?;
        if let Some(declined) = declined.into_inner() {
            return Ok(Err(declined));
        }
        let points = points.into_inner();
        if points.len() < 2 || points[1..].iter().any(|point| point.step.is_none()) {
            return Ok(Err(Declined::default()));
        }
        if instances.is_empty() {
            taken.clone_from(&points[0].c);
        }
        Ok(instances.slots().map(|slots| Traversed {
            points,
            taken,
            slots,
        }))
    }

    /// Each step's matrix, charge operator, weights and saltation, with the
    /// matrix they are solved in and the code model sources the steps carry,
    /// each as its instance and accepted-state slot; or `None` for a step the
    /// recurrence cannot state. The steps take the operators of `points`,
    /// all but the first's. `carried` lists the code models whose sources
    /// the recurrence carries.
    fn recurrence_steps(
        circuit: &CircuitData,
        points: &mut [Point],
        (layout, mut working): (&Layout, Working),
        sites: &[SwitchSite],
        carried: &[usize],
    ) -> Result<Option<RecurrenceSteps>, SimulationError> {
        let n = layout.unknowns;
        let positions = &layout.positions;
        // The companions' charge derivatives at the latest three points, and
        // the latest two charge steps, which a saltation moves with its
        // instant. A circuit with no switch and no code model has none.
        let mut derivatives = Derivatives::new(if sites.is_empty() && carried.is_empty() {
            0
        } else {
            n
        });
        let mut steps: Vec<Step> = Vec::with_capacity(points.len() - 1);
        // The instant each point's time moves with, and how far: a
        // landing's own, and a point a fixed interval after it.
        let mut moves_with: Vec<Follows> = vec![None; points.len()];
        let times: Vec<Value> = points.iter().map(|point| point.time).collect();
        // Each instant's landing point, and the sources the steps carry.
        let mut landings: Vec<usize> = Vec::new();
        let mut sources: Vec<(usize, usize)> = Vec::new();
        let mut instants = 0;
        for index in 0..points.len() - 1 {
            let (earlier, later) = points.split_at_mut(index + 1);
            let (before, after) = (&earlier[index], &mut later[0]);
            let Some(step) = after.step else {
                return Ok(None);
            };
            let h = step.step;
            let coefficients = step.coefficients;
            if h.is_nan()
                || h <= 0.0
                || (after.time - before.time - h).abs()
                    > 1.0e-9 * h.max(after.time.abs() * Value::EPSILON)
            {
                return Ok(None);
            }
            let weights = (
                coefficients.coeff_g / h,
                coefficients.coeff_v_n / h,
                coefficients.coeff_v_n_minus_1 / h,
                coefficients.coeff_i_n,
            );
            let g = std::mem::take(&mut after.g);
            let after = &*after;
            derivatives.advance(positions, before, after, weights);
            let stretch = Stretch::of(&step, before.step.as_ref());
            let mut saltation = None;
            // The step's start moves once, with the switch whose crossing it
            // is, however many switches change there. A start no landing
            // dated lies within the search's resolution of the crossing.
            let changes = |site: &usize| {
                sites[*site].is_ideal_change(&before.switches[*site], &after.switches[*site])
            };
            // A logic input's landing changes its device, which no switch
            // sample shows.
            let gradient = match step.dated_by.filter(changes) {
                Some(site) => sites[site].gradient(),
                None => step.dated_logic.map(node_gradient).unwrap_or_else(|| {
                    (0..sites.len())
                        .find(changes)
                        .map_or_else(Vec::new, |site| sites[site].gradient())
                }),
            };
            // Where an output jumps at a sample, whatever it changes changes at
            // that instant, which nothing moves. A change at a sample that no
            // output jumps at met it by chance.
            let sampled = before.held.iter().any(|held| held.takes.is_some());
            let fixed = sampled && before.held.iter().any(|held| held.jumps);
            if sampled && !fixed && !gradient.is_empty() {
                return Ok(None);
            }
            // A change on the step from the image has no step into its
            // instant: the image is where it was dated.
            if let (Some(previous), false) = (index.checked_sub(1), gradient.is_empty() || fixed) {
                let Some(into) = before.step else {
                    return Ok(None);
                };
                let into_g = into.coefficients.coeff_g;
                // The step into `τ`'s charge derivative moved with its end.
                let stretch = Stretch::of(&into, earlier[previous].step.as_ref());
                let reach = derivatives.stretched(1, &stretch, (1.0, 0.0));
                let Some(sources) = before.source_rate(circuit, n) else {
                    return Ok(None);
                };
                let mut moved: Vec<Value> =
                    reach.iter().zip(&sources).map(|(a, b)| a + b).collect();
                // A code model source moves with the step's end too, unless
                // its end partials feed the step back.
                let into_sources = &steps[previous].sources;
                if into_sources.iter().any(|source| source.coupling.is_some()) {
                    return Ok(None);
                }
                // A control that does not move into `τ`, or a source that
                // jumps there, was carried across by a code model's jump at
                // an instant already dated: the point moves with that one,
                // and its steps with it.
                let dated = moves_with[index].is_some_and(|(_, share)| share == 1.0);
                let (rate, w) = if into_sources
                    .iter()
                    .any(|source| !source.end_rate.is_finite())
                {
                    (0.0, Vec::new())
                } else {
                    for source in into_sources {
                        source.stamp(&mut moved, source.end_rate);
                    }
                    let mut w = vec![0.0; n];
                    working
                        .of(previous, &steps[previous], &before.c)
                        .solve_many_into_with_factorization(
                            &moved,
                            1,
                            &mut w,
                            FactorizationRequest::Automatic,
                        )
                        .map_err(|error| {
                            SimulationError::Circuit(format!(
                                "the period map's recurrence does not solve the instant of \
                                 its step {index}: {error}"
                            ))
                        })?;
                    let rate: Value = gradient.iter().map(|&(row, weight)| weight * w[row]).sum();
                    (rate, w)
                };
                if !rate.is_finite() || (rate == 0.0 && !dated) {
                    return Ok(None);
                }
                if rate != 0.0 {
                    let mut charge = vec![0.0; n];
                    multiply(positions, &before.c, &w, &mut charge);
                    let history = charge
                        .iter()
                        .zip(&reach)
                        .map(|(q, reach)| into_g / into.step * q - reach)
                        .collect();
                    let source_rates = into_sources
                        .iter()
                        .map(|source| source.end_rate + source.read_end(&w))
                        .collect();
                    saltation = Some(Box::new(Saltation {
                        instant: instants,
                        gradient,
                        rate,
                        slope: w,
                        charge,
                        history,
                        sources: source_rates,
                        last: index,
                    }));
                    moves_with[index] = Some((instants, 1.0));
                    landings.push(index);
                    instants += 1;
                }
            }
            // The order-one step that leaves a landing, and a step the longest
            // step cut short, end a fixed interval after their start; a code
            // model's breakpoint lies a fixed interval after the instant it
            // dated its change from.
            if step.follows != 0.0 {
                moves_with[index + 1] =
                    moves_with[index].map(|(instant, share)| (instant, share * step.follows));
            } else {
                let mut moving = None;
                for (model, &instance) in carried.iter().enumerate() {
                    let Some(since) = circuit.xspice_instances[instance]
                        .event_moves(&after.models[model], after.time)
                    else {
                        continue;
                    };
                    match dated_instant(&landings, &times, since) {
                        Dated::Instant(instant) => {
                            if moving
                                .replace(instant)
                                .is_some_and(|other| other != instant)
                            {
                                return Ok(None);
                            }
                        }
                        Dated::Before => {}
                        Dated::Unknown => return Ok(None),
                    }
                }
                moves_with[index + 1] = moving.map(|instant| (instant, 1.0));
            }
            let end_follows = moves_with[index + 1].map(|(instant, _)| instant);
            // Each instant moves the step by how much its start and its end
            // follow it, and the step before it by how much that one grew.
            let mut touching: Vec<usize> = [
                index
                    .checked_sub(1)
                    .and_then(|previous| moves_with[previous]),
                moves_with[index],
                moves_with[index + 1],
            ]
            .into_iter()
            .flatten()
            .map(|(instant, _)| instant)
            .collect();
            touching.sort_unstable_by(|a, b| b.cmp(a));
            touching.dedup();
            let mut moves = Vec::with_capacity(touching.len());
            for instant in touching {
                let share = |point: Option<usize>| -> Value {
                    match point.and_then(|point| moves_with[point]) {
                        Some((moving, share)) if moving == instant => share,
                        _ => 0.0,
                    }
                };
                let start = share(Some(index));
                let end = share(Some(index + 1));
                let grown = start - share(index.checked_sub(1));
                if start == 0.0 && end == 0.0 && (grown == 0.0 || stretch.one_step()) {
                    continue;
                }
                let end_rate: Vec<Value> = if end == 0.0 {
                    Vec::new()
                } else {
                    let Some(rates) = after.source_rate(circuit, n) else {
                        return Ok(None);
                    };
                    rates.into_iter().map(|rate| end * rate).collect()
                };
                let mut rhs = derivatives.stretched(0, &stretch, (end - start, grown));
                for (rhs, rate) in rhs.iter_mut().zip(&end_rate) {
                    *rhs += rate;
                }
                moves.push((instant, Move { rhs, end_rate }));
            }
            // The code model sources over the step, in one order throughout.
            let mut step_sources = Vec::new();
            let mut listed_here = Vec::new();
            for (model, &instance) in carried.iter().enumerate() {
                let Some(listed) = circuit.xspice_instances[instance].event_sources(
                    &before.models[model],
                    &after.models[model],
                    (before.time, after.time),
                ) else {
                    return Ok(None);
                };
                for listed in listed {
                    listed_here.push((instance, listed.source.slot));
                    let edge = match listed.source.dated {
                        None => None,
                        Some(since) => match dated_instant(&landings, &times, since) {
                            Dated::Instant(instant) => Some((instant, 1.0)),
                            Dated::Before => None,
                            Dated::Unknown => return Ok(None),
                        },
                    };
                    let moved = saltation
                        .as_ref()
                        .map(|saltation| (saltation.instant, saltation.slope.as_slice()));
                    let Some(source) = SourceStep::of(
                        (&listed, step_sources.len()),
                        (moves_with[index], moves_with[index + 1]),
                        edge,
                        moved,
                    ) else {
                        return Ok(None);
                    };
                    step_sources.push(source);
                }
            }
            if index == 0 {
                sources = listed_here;
            } else if listed_here != sources {
                return Ok(None);
            }
            // The values the instances hold follow the code models' sources.
            let first = step_sources.len();
            let held = after.held.iter();
            step_sources.extend(held.map(|moved| SourceStep::held(moved, first)));
            // One source at most may read the step's end and drive it too.
            let mut coupled = (0..step_sources.len()).filter(|&source| {
                let source = &step_sources[source];
                source.drives_any() && !source.end.is_empty()
            });
            let coupled = match (coupled.next(), coupled.next()) {
                (_, Some(_)) => return Ok(None),
                (coupled, None) => coupled,
            };
            if let Some(previous) = index.checked_sub(1) {
                steps[previous].c = std::mem::take(&mut earlier[index].c);
            }
            steps.push(Step {
                g,
                c: Vec::new(),
                weights,
                follows: step.follows,
                end_follows,
                saltation,
                moves,
                sampled: after.held.iter().filter_map(|held| held.samples).collect(),
                sources: step_sources,
            });
            if let Some(coupled) = coupled {
                let mut unit = vec![0.0; n];
                steps[index].sources[coupled].stamp(&mut unit, 1.0);
                let mut response = vec![0.0; n];
                working
                    .of(index, &steps[index], &after.c)
                    .solve_many_into_with_factorization(
                        &unit,
                        1,
                        &mut response,
                        FactorizationRequest::Automatic,
                    )
                    .map_err(|error| {
                        SimulationError::Circuit(format!(
                            "the period map's recurrence does not solve the source of its \
                             step {index}: {error}"
                        ))
                    })?;
                let source = &mut steps[index].sources[coupled];
                let remaining = 1.0 - source.read_end(&response);
                if !remaining.is_finite() || remaining == 0.0 {
                    return Ok(None);
                }
                source.coupling = Some((response, remaining));
            }
        }
        // Each instant's saltation knows the last step it moves.
        let mut salted = vec![0; instants];
        for (index, step) in steps.iter().enumerate() {
            if let Some(saltation) = &step.saltation {
                salted[saltation.instant] = index;
            }
        }
        for index in 0..steps.len() {
            for moved in 0..steps[index].moves.len() {
                let instant = steps[index].moves[moved].0;
                if let Some(saltation) = steps[salted[instant]].saltation.as_mut() {
                    saltation.last = saltation.last.max(index);
                }
            }
        }
        if let (Some(step), Some(point)) = (steps.last_mut(), points.last_mut()) {
            step.c = std::mem::take(&mut point.c);
        }
        Ok(Some((steps, working, sources)))
    }
}

/// How a step's charge derivative reads its own length and the one before.
struct Stretch {
    h: Value,
    /// `i₁`.
    carried: Value,
    /// `r`, the step before's length, and the rates of `g` and `v₂` in `r`,
    /// on a formula that reads it.
    ratio: Option<(Value, Value, (Value, Value))>,
}

impl Stretch {
    fn of(step: &AcceptedStep, previous: Option<&AcceptedStep>) -> Self {
        let ratio = previous
            .filter(|_| step.coefficients.coeff_v_n_minus_1 != 0.0)
            .map(|previous| {
                let ratio = step.step / previous.step;
                let rates = CompanionCoefficients::gear2_ratio_rates(ratio);
                (ratio, previous.step, rates)
            });
        Self {
            h: step.step,
            carried: step.coefficients.coeff_i_n,
            ratio,
        }
    }

    /// Whether the step's formula reads its own length alone.
    fn one_step(&self) -> bool {
        self.ratio.is_none()
    }
}

/// The companions' charge derivatives along the traversal, newest first,
/// and the latest three charge steps.
struct Derivatives {
    rates: [Vec<Value>; 3],
    changes: [Vec<Value>; 3],
}

impl Derivatives {
    fn new(n: usize) -> Self {
        Self {
            rates: std::array::from_fn(|_| vec![0.0; n]),
            changes: std::array::from_fn(|_| vec![0.0; n]),
        }
    }

    /// What the step `back` steps ago loses of its charge derivative, its
    /// charges held, when it grows by `own` and the one before it by
    /// `before`.
    fn stretched(
        &self,
        back: usize,
        stretch: &Stretch,
        (own, before): (Value, Value),
    ) -> Vec<Value> {
        let h = stretch.h;
        let mut lost: Vec<Value> = self.rates[back]
            .iter()
            .zip(&self.rates[back + 1])
            .map(|(now, then)| own * (now + stretch.carried * then) / h)
            .collect();
        if let Some((ratio, previous, (g, v2))) = stretch.ratio {
            let moved = (own - ratio * before) / previous;
            for ((lost, change), earlier) in lost
                .iter_mut()
                .zip(&self.changes[back])
                .zip(&self.changes[back + 1])
            {
                *lost -= (g * change + v2 * earlier) / h * moved;
            }
        }
        lost
    }

    /// Take the step from `before` to `after` on `weights`: `ΔQ_k` on the
    /// mean of the two points' `C`, and `Q̇_k = (g·ΔQ_k + v₂·ΔQ_{k−1})/h −
    /// i₁·Q̇_{k−1}`, the companion's own, since `g = v₁ + v₂`. The image's
    /// derivative history is not known and reads zero; a segment leaves its
    /// image at order one, which does not read it.
    fn advance(
        &mut self,
        positions: &[(usize, usize)],
        before: &Point,
        after: &Point,
        (g, _, v2, i1): (Value, Value, Value, Value),
    ) {
        if self.rates[0].is_empty() {
            return;
        }
        self.changes.rotate_right(1);
        self.rates.rotate_right(1);
        let difference: Vec<Value> = after
            .solution
            .iter()
            .zip(&before.solution)
            .map(|(a, b)| a - b)
            .collect();
        let [change, earlier, _] = &mut self.changes;
        change.fill(0.0);
        multiply(positions, &after.c, &difference, change);
        multiply(positions, &before.c, &difference, change);
        change.iter_mut().for_each(|value| *value *= 0.5);
        let [now, then, _] = &mut self.rates;
        for (((rate, change), earlier), then) in
            now.iter_mut().zip(&*change).zip(&*earlier).zip(&*then)
        {
            *rate = g * change + v2 * earlier - i1 * then;
        }
    }
}

/// `ḃ(t)`, the rate of the independent sources' right-hand side at `time`,
/// from the left: the step into `t` ends there and reads the sources' left
/// limit. `None` where a source has no finite slope. A jump has the slope
/// that leads up to it.
pub(super) fn source_rate(circuit: &CircuitData, time: Value, n: usize) -> Option<Vec<Value>> {
    let nodes = circuit.num_nodes();
    let mut rate = vec![0.0; n];
    circuit.voltage_sources.update_transient_rhs_rate_on_side(
        &mut rate,
        time,
        |ordinal| nodes + ordinal,
        SourceTimeSide::LeftLimit,
    )?;
    circuit.current_sources.stamp_transient_rhs_rate_on_side(
        &mut rate,
        time,
        SourceTimeSide::LeftLimit,
    )?;
    Some(rate)
}

/// One traversal's variational recurrence, with the traversal's accepted
/// points beside it.
pub(super) struct Linearized {
    pub(super) recurrence: Recurrence,
    /// Every accepted point's time.
    pub(super) times: Vec<Value>,
    /// Every accepted point's solution.
    pub(super) solutions: Vec<Vec<Value>>,
    /// Every accepted point's device noise sources, when collected.
    pub(super) noise: Vec<Vec<PointNoise>>,
}

/// The recurrence of one traversal's accepted steps. It carries blocks of
/// variations forward, each step optionally forced at its end, and adjoints
/// back through the transposed steps; `Φ`, a forced periodic response and
/// its adjoint are all its arithmetic.
///
/// The variations at an accepted point are `δx` (at a switch's landing, the
/// variation at a fixed end), the charges' `δQ` and their derivative `δQ̇`,
/// the previous point's `δQ` that the next step's history reads, and the
/// latest steps' instants' `δτ`. With `δτ = ℓ·δx_k`, `ℓ = −∇c/(∇c·w)`, for a
/// change at the start of the step to `t_{k+1}`:
///
/// - `q = C_k·δx_k + charge·δτ` and `r = δQ̇_k + history·δτ`;
/// - `rhs = v₁·q + v₂·δQ_{k−1} + i₁·r + Σ rhs_p·δτ_p`, `p` this step and the
///   ones before it whose change moves it;
/// - `A_{k+1}·δx_{k+1} = rhs + f_{k+1}`, with `f` the forcing at the step's
///   end, which the charges' derivative does not see;
/// - `δQ_k ← q` and `δQ̇_{k+1} = g/h·C_{k+1}·δx_{k+1} − rhs + Σ end_rate_p·δτ_p`.
///
/// Each change is the rank-one term `u·ℓᵀ` of its step, so the
/// transposed step ([`Recurrence::retreat`]) is the same arithmetic in
/// reverse. A period starts as a segment leaves its image, `δQ_{−1} = δQ_0 =
/// C_0·δx_0` and `δQ̇_0 = 0`, so the period's map is `δx_0 → δx_N`. The part of
/// `C_0` that runtime Verilog-A instances store starts from their own slots
/// instead ([`super::instances`]).
pub(super) struct Recurrence {
    /// Each `zi_*` filter's input, by its unknown, and what a sentence calls
    /// the filter.
    samplers: Vec<(usize, String)>,
    /// How many unknowns the circuit has; the instances' close the `n`.
    circuit: usize,
    n: usize,
    positions: Vec<(usize, usize)>,
    /// `C_0`.
    c0: Vec<Value>,
    /// The part of `C_0` whose charges a period takes from `δx_0`.
    taken: Vec<Value>,
    /// How each coordinate of `z` a runtime Verilog-A instance holds meets
    /// the variations.
    slots: Vec<SlotMap>,
    /// The coordinates of the period's state that nothing moves.
    constants: Vec<usize>,
    steps: Vec<Step>,
    /// How many instants the traversal's landings date.
    instants: usize,
    /// How many code model sources the steps carry, which the values the
    /// instances hold follow, and how many both are.
    held: usize,
    sources: usize,
    /// The source each code model coordinate of `z` is, in `z`'s order
    /// after the circuit's unknowns.
    coordinates: Vec<usize>,
    working: RefCell<Working>,
}

/// A change's crossing gradient and how its crossing answers a unit current
/// into each row at its instant ([`Recurrence::instantaneous_reach`]).
pub(super) type InstantReach<'a> = (&'a [(usize, Value)], Vec<Value>);

/// A block of `count` variations at an accepted point, `n` values apiece.
pub(super) struct Variations {
    pub(super) count: usize,
    /// `δx`.
    pub(super) x: Vec<Value>,
    /// `C_k·δx_k`, the charge the next step starts from before its changes.
    charge: Vec<Value>,
    /// `δQ_{k−1}`.
    earlier: Vec<Value>,
    /// `δQ̇_k`.
    rate: Vec<Value>,
    /// Every variation's `δτ` of each instant dated so far; empty for one
    /// still to come.
    delays: Vec<Vec<Value>>,
    /// The instant of the change at the start of the step that reached the
    /// point.
    latest: Option<usize>,
    /// `δq` of each source.
    sources: Vec<Value>,
}

impl Variations {
    /// Every variation's `δτ` of the change at the start of the step that
    /// reached the point; empty when there is none.
    pub(super) fn delays(&self) -> &[Value] {
        self.latest.map_or(&[], |instant| &self.delays[instant])
    }
}

/// A block of `count` adjoints at an accepted point: each the gradient of a
/// linear functional of the period's variations with respect to the parts
/// of [`Variations`] there. PNOISE's transposed run carries them.
pub(super) struct Adjoints {
    pub(super) count: usize,
    /// With respect to `δx`.
    pub(super) x: Vec<Value>,
    earlier: Vec<Value>,
    rate: Vec<Value>,
    /// With respect to each instant's `δτ`.
    delays: Vec<Vec<Value>>,
    /// The instant of the change at the start of the step that reached the
    /// point, which the next transposed step dates.
    latest: Option<usize>,
    /// What a step that starts with no change takes and drops.
    unused: Vec<Value>,
    /// With respect to `δq` of each source.
    sources: Vec<Value>,
    /// With respect to the charge a period starts with, once its first step
    /// is transposed.
    charge: Vec<Value>,
}

impl Adjoints {
    /// With respect to the `δτ` of the change at the start of the step that
    /// reached the point.
    pub(super) fn delays_mut(&mut self) -> &mut [Value] {
        match self.latest {
            Some(instant) => &mut self.delays[instant],
            None => {
                self.unused.clear();
                self.unused.resize(self.count, 0.0);
                &mut self.unused
            }
        }
    }
}

impl Adjoints {
    /// The gradient of each functional with respect to `δQ̇` here.
    pub(super) fn rate(&self) -> &[Value] {
        &self.rate
    }
}

/// Scratch space a sweep reuses from step to step.
#[derive(Default)]
pub(super) struct Work {
    rhs: Vec<Value>,
    total: Vec<Value>,
    /// The transposed step's own.
    charge: Vec<Value>,
    product: Vec<Value>,
    /// The sources at the step's end.
    sources: Vec<Value>,
}

impl Recurrence {
    pub(super) fn dimension(&self) -> usize {
        self.n
    }

    /// How many of them are the circuit's own, which come first.
    pub(super) fn circuit_dimension(&self) -> usize {
        self.circuit
    }

    /// The coordinates of the period's state that nothing moves over it.
    pub(super) fn constants(&self) -> &[usize] {
        &self.constants
    }

    /// How many coordinates the period's state has: the circuit's unknowns,
    /// then each runtime Verilog-A instance's and each code model's
    /// coordinates of `z`.
    pub(super) fn state_dimension(&self) -> usize {
        self.circuit + self.slots.len() + self.coordinates.len()
    }

    /// A state's parts: the circuit's unknowns, the instances' coordinates
    /// and the code models'.
    fn parts<'a>(&self, state: &'a [Value]) -> (&'a [Value], &'a [Value], &'a [Value]) {
        let (unknowns, rest) = state.split_at(self.circuit);
        let (slots, models) = rest.split_at(self.slots.len());
        (unknowns, slots, models)
    }

    /// How many steps the traversal took.
    pub(super) fn len(&self) -> usize {
        self.steps.len()
    }

    /// The change at step `index`'s start, whose instant moves with the
    /// state: `w = ∂x_τ/∂τ`, and how far the ends of the step and of those
    /// after it follow the instant.
    pub(super) fn change(
        &self,
        index: usize,
    ) -> Option<(&[Value], impl Iterator<Item = Value> + '_)> {
        let saltation = self.steps[index].saltation.as_ref()?;
        let instant = saltation.instant;
        let follows = self.steps[index..=saltation.last].iter().map(move |step| {
            if step.end_follows == Some(instant) {
                step.follows
            } else {
                0.0
            }
        });
        Some((&saltation.slope, follows))
    }

    /// The instant whose change is at step `index`'s start.
    fn instant(&self, index: usize) -> Option<usize> {
        self.steps[index]
            .saltation
            .as_ref()
            .map(|saltation| saltation.instant)
    }

    /// `C_k`, the charges' operator at point `point`.
    fn charges(&self, point: usize) -> &[Value] {
        match point.checked_sub(1) {
            Some(step) => &self.steps[step].c,
            None => &self.c0,
        }
    }

    /// The variations a period starts from, `δx_0` for each of `count`.
    #[cfg(test)]
    pub(super) fn start(&self, x: Vec<Value>, count: usize) -> Variations {
        self.start_with_sources(x, vec![0.0; self.sources * count], count)
    }

    /// The variations a period starts from, `count` states of
    /// [`Recurrence::state_dimension`] values apiece: `δx_0`, then each
    /// instance's slots and each code model coordinate's `δq_0`. A source
    /// that is no coordinate of `z` is dated inside the period and starts
    /// from zero.
    pub(super) fn start_state(&self, state: &[Value], count: usize) -> Variations {
        let (n, m) = (self.n, self.sources);
        let mut x = vec![0.0; n * count];
        let mut entered = vec![0.0; if self.slots.is_empty() { 0 } else { n * count }];
        let mut sources = vec![0.0; m * count];
        for (j, column) in state.chunks_exact(self.state_dimension()).enumerate() {
            let (unknowns, slots, models) = self.parts(column);
            let x = &mut x[j * n..(j + 1) * n];
            x[..self.circuit].copy_from_slice(unknowns);
            for (slot, &value) in self.slots.iter().zip(slots) {
                match slot {
                    SlotMap::Unknown(unknown) => x[*unknown] = value,
                    SlotMap::Charge { enters, .. } => {
                        for &(row, weight) in enters {
                            entered[j * n + row] += weight * value;
                        }
                    }
                    SlotMap::Held(place) => sources[j * m + self.held + place] = value,
                }
            }
            for (&source, &value) in self.coordinates.iter().zip(models) {
                sources[j * m + source] = value;
            }
        }
        let mut start = self.start_with_sources(x, sources, count);
        for (charge, entered) in start.charge.iter_mut().zip(&entered) {
            *charge += entered;
        }
        if !entered.is_empty() {
            start.earlier.clone_from(&start.charge);
        }
        start
    }

    /// Each variation's state where `variations` stands, as
    /// [`Recurrence::start_state`] takes it.
    pub(super) fn state(&self, variations: &Variations) -> Vec<Value> {
        let (n, m) = (self.n, self.sources);
        let mut state = Vec::with_capacity(self.state_dimension() * variations.count);
        for j in 0..variations.count {
            let x = &variations.x[j * n..(j + 1) * n];
            state.extend_from_slice(&x[..self.circuit]);
            state.extend(self.slots.iter().map(|slot| match slot {
                SlotMap::Unknown(unknown) => x[*unknown],
                SlotMap::Charge { reads, .. } => {
                    reads.iter().map(|&(col, partial)| partial * x[col]).sum()
                }
                SlotMap::Held(place) => variations.sources[j * m + self.held + place],
            }));
            state.extend(
                self.coordinates
                    .iter()
                    .map(|&source| variations.sources[j * m + source]),
            );
        }
        state
    }

    /// [`Recurrence::start`], with the sources' `δq_0`.
    fn start_with_sources(&self, x: Vec<Value>, sources: Vec<Value>, count: usize) -> Variations {
        let n = self.n;
        let mut charge = vec![0.0; n * count];
        for (x, charge) in x.chunks_exact(n).zip(charge.chunks_exact_mut(n)) {
            multiply(&self.positions, &self.taken, x, charge);
        }
        Variations {
            count,
            x,
            earlier: charge.clone(),
            charge,
            rate: vec![0.0; n * count],
            delays: vec![Vec::new(); self.instants],
            latest: None,
            sources,
        }
    }

    /// Carry `variations` over step `index`, with `forcing`, `n` values per
    /// variation, added to the step's right-hand side at its end.
    pub(super) fn advance(
        &self,
        index: usize,
        variations: &mut Variations,
        forcing: Option<&[Value]>,
        work: &mut Work,
    ) -> Result<(), SimulationError> {
        let (n, m) = (self.n, self.sources);
        let count = variations.count;
        let step = &self.steps[index];
        let (g, v1, v2, i1) = step.weights;
        let Variations {
            x,
            charge,
            earlier,
            rate,
            delays,
            latest,
            sources,
            ..
        } = variations;
        // An instant at the step's start moves the charges and their
        // derivative there.
        *latest = None;
        if let Some(saltation) = &step.saltation {
            *latest = Some(saltation.instant);
            let dated = &mut delays[saltation.instant];
            dated.clear();
            for j in 0..count {
                let moved: Value = saltation
                    .gradient
                    .iter()
                    .map(|&(row, weight)| weight * x[j * n + row])
                    .sum();
                let delay = -moved / saltation.rate;
                dated.push(delay);
                for (q, rate) in sources[j * m..(j + 1) * m]
                    .iter_mut()
                    .zip(&saltation.sources)
                {
                    *q += rate * delay;
                }
                let range = j * n..(j + 1) * n;
                for ((q, qdot), (shift, history)) in charge[range.clone()]
                    .iter_mut()
                    .zip(&mut rate[range])
                    .zip(saltation.charge.iter().zip(&saltation.history))
                {
                    *q += shift * delay;
                    *qdot += history * delay;
                }
            }
        }
        let rhs = &mut work.rhs;
        rhs.clear();
        rhs.extend(
            charge
                .iter()
                .zip(earlier.iter())
                .zip(rate.iter())
                .map(|((q1, q2), qdot)| v1 * q1 + v2 * q2 + i1 * qdot),
        );
        // It moves the step's length too, and an earlier one may move its
        // start and its end.
        for (instant, moved) in &step.moves {
            for (rhs, delay) in rhs.chunks_exact_mut(n).zip(&delays[*instant]) {
                for (b, shift) in rhs.iter_mut().zip(&moved.rhs) {
                    *b += shift * delay;
                }
            }
        }
        let solve = |rhs: &[Value], out: &mut Vec<Value>| {
            self.working
                .borrow_mut()
                .of(index, step, &step.c)
                .solve_many_into_with_factorization(
                    rhs,
                    count,
                    out,
                    FactorizationRequest::Automatic,
                )
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "the period map's recurrence does not solve at its step {index}: {error}"
                    ))
                })
        };
        // The sources at the step's end, but for their end partials.
        let next = &mut work.sources;
        next.clear();
        for j in 0..count {
            let start = &x[j * n..(j + 1) * n];
            for source in &step.sources {
                let mut q = source.carried * sources[j * m + source.from];
                for &(instant, rate) in &source.instants {
                    q += rate * delays[instant][j];
                }
                for &(row, partial) in &source.start {
                    q += partial * start[row];
                }
                next.push(q);
            }
        }
        let driven = step
            .sources
            .iter()
            .any(|source| source.drives_any() || !source.enters.is_empty());
        match (forcing, driven) {
            (None, false) => solve(rhs, x)?,
            (forcing, _) => {
                let total = &mut work.total;
                total.clone_from(rhs);
                if let Some(forcing) = forcing {
                    for (b, f) in total.iter_mut().zip(forcing) {
                        *b += f;
                    }
                }
                for j in 0..count {
                    let total = &mut total[j * n..(j + 1) * n];
                    for (s, source) in step.sources.iter().enumerate() {
                        source.stamp(total, next[j * m + s]);
                        source.enter(total, sources[j * m + s]);
                    }
                }
                solve(total, x)?;
            }
        }
        if m > 0 {
            for j in 0..count {
                let end = &mut x[j * n..(j + 1) * n];
                // `δq = δq_e + end·δx` drives the balance it is read from:
                // `δx = y + ζ·(end·y)/(1 − end·ζ)`.
                for source in &step.sources {
                    if let Some((response, remaining)) = &source.coupling {
                        let shift = source.read_end(end) / remaining;
                        for (x, z) in end.iter_mut().zip(response) {
                            *x += z * shift;
                        }
                    }
                }
                for (s, source) in step.sources.iter().enumerate() {
                    next[j * m + s] += source.read_end(end);
                }
            }
            std::mem::swap(sources, next);
        }
        std::mem::swap(earlier, charge);
        charge.fill(0.0);
        for j in 0..count {
            let range = j * n..(j + 1) * n;
            multiply(
                &self.positions,
                &step.c,
                &x[range.clone()],
                &mut charge[range.clone()],
            );
            for ((qdot, q), b) in rate[range.clone()]
                .iter_mut()
                .zip(&charge[range.clone()])
                .zip(&rhs[range.clone()])
            {
                *qdot = g * q - b;
            }
        }
        for (instant, moved) in &step.moves {
            for (rate, delay) in rate.chunks_exact_mut(n).zip(&delays[*instant]) {
                for (qdot, shift) in rate.iter_mut().zip(&moved.end_rate) {
                    *qdot += shift * delay;
                }
            }
        }
        Ok(())
    }

    /// `Φ`, row-major, through the steps a block of columns at a time. A
    /// coordinate no charge reads maps to zero.
    pub(super) fn monodromy(&self) -> Result<Vec<Vec<Value>>, SimulationError> {
        let dimension = self.state_dimension();
        let mut read = vec![false; self.n];
        for (&(_, col), value) in self.positions.iter().zip(&self.taken) {
            read[col] |= *value != 0.0;
        }
        let columns: Vec<usize> = (0..self.circuit)
            .filter(|&col| read[col])
            .chain(self.circuit..dimension)
            .collect();
        let mut phi = vec![vec![0.0; dimension]; dimension];
        let mut work = Work::default();
        for chunk in columns.chunks(COLUMNS_PER_BLOCK) {
            let count = chunk.len();
            let mut units = vec![0.0; dimension * count];
            for (unit, &col) in units.chunks_exact_mut(dimension).zip(chunk) {
                unit[col] = 1.0;
            }
            let mut variations = self.start_state(&units, count);
            for index in 0..self.steps.len() {
                self.advance(index, &mut variations, None, &mut work)?;
            }
            let ends = self.state(&variations);
            for (end, &col) in ends.chunks_exact(dimension).zip(chunk) {
                for (values, end) in phi.iter_mut().zip(end) {
                    values[col] = *end;
                }
            }
        }
        Ok(phi)
    }

    /// The charge a unit current added to each step's balance carries into
    /// the period, on the steps' own companions, when the charges' rate does
    /// not carry it on: with `C = 1` and `G = 0` it moves the step's charge
    /// by `h/g`, and the steps after hold or grow that as their coefficients
    /// do (the trapezoid holds `h/2`; backward Euler gives `h`, and so does
    /// the second-order backward difference once its history settles). The
    /// charge a period ends with is what the next one starts from, so a
    /// step's share is the derivative of the period's final charge.
    pub(super) fn step_charges(&self) -> Vec<Value> {
        let steps = self.steps.len();
        // A step to `t_{k+1}` holds `q_{k+1} = (v₁·q_k + v₂·q_{k−1})/g` of
        // the charge before it; `reach[k]` is `∂q_N/∂q_k`.
        let mut reach = vec![0.0; steps + 2];
        reach[steps] = 1.0;
        for k in (0..steps).rev() {
            let (g, v1, _, _) = self.steps[k].weights;
            let earlier = self
                .steps
                .get(k + 1)
                .map_or(0.0, |next| next.weights.2 / next.weights.0);
            reach[k] = v1 / g * reach[k + 1] + earlier * reach[k + 2];
        }
        self.steps
            .iter()
            .enumerate()
            .map(|(k, step)| reach[k + 1] / step.weights.0)
            .collect()
    }

    /// Which rows of step `index` hold a charge at either of its ends; the
    /// others are algebraic there.
    pub(super) fn dynamic_rows(&self, index: usize) -> Vec<bool> {
        let mut dynamic = vec![false; self.n];
        for charges in [self.charges(index), self.charges(index + 1)] {
            for (&(row, _), value) in self.positions.iter().zip(charges) {
                dynamic[row] |= *value != 0.0;
            }
        }
        dynamic
    }

    /// How the crossing of the change at step `index`'s start answers a unit
    /// current into each row at its instant, in the limit of a step too short
    /// for any charge to move: each unknown that holds a charge there is
    /// held, and the crossing reads the others through the conductances
    /// alone. A row that holds a charge reads zero, since a current into it
    /// moves the crossing only as it integrates. Each of the rows `also` is
    /// held as though it held a charge. Gives the crossing's gradient beside
    /// it, or `None` where no change starts the step or the conductances
    /// alone do not solve.
    pub(super) fn instantaneous_reach(
        &self,
        index: usize,
        also: &[usize],
    ) -> Option<InstantReach<'_>> {
        let saltation = self.steps.get(index)?.saltation.as_deref()?;
        let reach = self.end_reach(index.checked_sub(1)?, &saltation.gradient, also)?;
        Some((saltation.gradient.as_slice(), reach))
    }

    /// What a sentence calls the `zi_*` filter whose input is the unknown
    /// `input`.
    pub(super) fn sampler(&self, input: usize) -> Option<&str> {
        let mut samplers = self.samplers.iter();
        samplers
            .find(|(unknown, _)| *unknown == input)
            .map(|(_, name)| name.as_str())
    }

    /// The inputs of the filters that sample where step `index` ends, by
    /// their unknowns.
    pub(super) fn sampled_inputs(&self, index: usize) -> &[usize] {
        &self.steps[index].sampled
    }

    /// How `gradient` of the unknowns where step `index` ends answers a unit
    /// current into each row there, as [`Self::instantaneous_reach`] has it.
    pub(super) fn end_reach(
        &self,
        index: usize,
        gradient: &[(usize, Value)],
        also: &[usize],
    ) -> Option<Vec<Value>> {
        let into = self.steps.get(index)?;
        let n = self.n;
        let mut held = vec![false; n];
        for &row in also {
            held[row] = true;
        }
        for (&(row, column), &charge) in self.positions.iter().zip(&into.c) {
            if charge != 0.0 {
                held[row] = true;
                held[column] = true;
            }
        }
        // A held unknown's row becomes `δx = 0`; the others keep `G`.
        let mut diagonal = vec![false; n];
        let values: Vec<Value> = self
            .positions
            .iter()
            .zip(&into.g)
            .map(|(&(row, column), &value)| {
                if !held[row] {
                    value
                } else if row == column {
                    diagonal[row] = true;
                    1.0
                } else {
                    0.0
                }
            })
            .collect();
        if held
            .iter()
            .zip(&diagonal)
            .any(|(&held, &diagonal)| held && !diagonal)
        {
            return None;
        }
        let mut read = vec![0.0; n];
        for &(row, weight) in gradient {
            if !held[row] {
                read[row] += weight;
            }
        }
        let mut reach = Vec::with_capacity(n);
        let mut working = self.working.borrow_mut();
        working.step = None;
        working.matrix.values_mut().copy_from_slice(&values);
        let solved = working.matrix.solve_many_transpose_into_with_factorization(
            &read,
            1,
            &mut reach,
            FactorizationRequest::Automatic,
        );
        working.step = None;
        solved.ok()?;
        for (value, &held) in reach.iter_mut().zip(&held) {
            if held {
                *value = 0.0;
            }
        }
        reach.iter().all(|value| value.is_finite()).then_some(reach)
    }

    /// How much of step `index`'s balance, of length `h`, its start's
    /// currents hold: `i₁/g`, a half on the trapezoid, none on a backward
    /// difference, whose balance is its end's alone.
    pub(super) fn start_share(&self, index: usize, h: Value) -> Value {
        let (g, _, _, i1) = self.steps[index].weights;
        i1 / (g * h)
    }

    /// Whether step `index` is a backward difference on its own two ends, so
    /// its balance holds the values its end does.
    pub(super) fn first_order(&self, index: usize) -> bool {
        let (_, _, earlier, rate) = self.steps[index].weights;
        earlier == 0.0 && rate == 0.0
    }

    /// `i₁`, how much of step `index`'s start rate its balance carries.
    pub(super) fn carried_rate(&self, index: usize) -> Value {
        self.steps[index].weights.3
    }

    /// The adjoints at the period's end of the functionals of the state
    /// there, one per [`Recurrence::state_dimension`] values of `state`:
    /// `δx_N`, then each instance's slots and each code model coordinate's
    /// `δq_N`.
    pub(super) fn end_adjoints(&self, state: &[Value], count: usize) -> Adjoints {
        let (n, m) = (self.n, self.sources);
        let mut x = vec![0.0; n * count];
        let mut sources = vec![0.0; m * count];
        for (j, column) in state.chunks_exact(self.state_dimension()).enumerate() {
            let (unknowns, slots, models) = self.parts(column);
            let x = &mut x[j * n..(j + 1) * n];
            x[..self.circuit].copy_from_slice(unknowns);
            for (slot, &value) in self.slots.iter().zip(slots) {
                match slot {
                    SlotMap::Unknown(unknown) => x[*unknown] += value,
                    SlotMap::Charge { reads, .. } => {
                        for &(col, partial) in reads {
                            x[col] += partial * value;
                        }
                    }
                    SlotMap::Held(place) => sources[j * m + self.held + place] = value,
                }
            }
            for (&source, &value) in self.coordinates.iter().zip(models) {
                sources[j * m + source] = value;
            }
        }
        Adjoints {
            count,
            x,
            earlier: vec![0.0; n * count],
            rate: vec![0.0; n * count],
            delays: vec![vec![0.0; count]; self.instants],
            latest: self
                .steps
                .len()
                .checked_sub(1)
                .and_then(|last| self.instant(last)),
            unused: Vec::new(),
            sources,
            charge: Vec::new(),
        }
    }

    /// The gradient of each functional with respect to the period's start
    /// state, as [`Recurrence::start_state`] takes it, from its adjoints at
    /// the period's start.
    pub(super) fn start_gradient(&self, adjoints: &Adjoints) -> Vec<Value> {
        let (n, m) = (self.n, self.sources);
        let mut gradient = Vec::with_capacity(self.state_dimension() * adjoints.count);
        for (j, (x, earlier)) in adjoints
            .x
            .chunks_exact(n)
            .zip(adjoints.earlier.chunks_exact(n))
            .enumerate()
        {
            // `δQ_{−1}` and `δQ_0` start alike: what `retreat` made of the
            // second in `x`, the first adds.
            let mut start = x.to_vec();
            multiply_transposed(&self.positions, &self.taken, earlier, &mut start);
            gradient.extend_from_slice(&start[..self.circuit]);
            gradient.extend(self.slots.iter().map(|slot| {
                match slot {
                    SlotMap::Unknown(unknown) => start[*unknown],
                    SlotMap::Charge { enters, .. } => enters
                        .iter()
                        .map(|&(row, weight)| {
                            weight * (earlier[row] + adjoints.charge[j * n + row])
                        })
                        .sum(),
                    SlotMap::Held(place) => adjoints.sources[j * m + self.held + place],
                }
            }));
            gradient.extend(
                self.coordinates
                    .iter()
                    .map(|&source| adjoints.sources[j * m + source]),
            );
        }
        gradient
    }

    /// Carry `adjoints` from step `index`'s end back to its start, the
    /// transpose of [`Recurrence::advance`]. `forcing` receives each
    /// functional's gradient with respect to the forcing at the step's end,
    /// `n` values apiece.
    pub(super) fn retreat(
        &self,
        index: usize,
        adjoints: &mut Adjoints,
        forcing: &mut Vec<Value>,
        work: &mut Work,
    ) -> Result<(), SimulationError> {
        let (n, m) = (self.n, self.sources);
        let count = adjoints.count;
        let step = &self.steps[index];
        let (g, v1, v2, i1) = step.weights;
        let Adjoints {
            x,
            earlier,
            rate,
            delays,
            latest,
            sources,
            charge: started,
            ..
        } = adjoints;
        let dot = |a: &[Value], b: &[Value]| -> Value { a.iter().zip(b).map(|(a, b)| a * b).sum() };
        // `δQ̇_{k+1} = g/h·C_{k+1}·δx_{k+1} − rhs + Σ end_rate_p·δτ_p`.
        for (instant, moved) in &step.moves {
            if !moved.end_rate.is_empty() {
                for (delay, rate) in delays[*instant].iter_mut().zip(rate.chunks_exact(n)) {
                    *delay += dot(&moved.end_rate, rate);
                }
            }
        }
        let total = &mut work.total;
        total.clone_from(x);
        for j in 0..count {
            let range = j * n..(j + 1) * n;
            let product = &mut work.product;
            product.clear();
            product.resize(n, 0.0);
            multiply_transposed(&self.positions, &step.c, &rate[range.clone()], product);
            for (value, added) in total[range.clone()].iter_mut().zip(product.iter()) {
                *value += g * added;
            }
        }
        // `δq_end = δq_e + end·δx` with every coupling's `δx += ζ·(end·δx)/(1
        // − end·ζ)` before it, in reverse: the sources at the step's end read
        // its final `δx`, and each coupling is transposed last to first.
        let next = &mut work.sources;
        next.clone_from(sources);
        if m > 0 {
            for j in 0..count {
                let end = &mut total[j * n..(j + 1) * n];
                for (s, source) in step.sources.iter().enumerate() {
                    for &(row, partial) in &source.end {
                        end[row] += partial * next[j * m + s];
                    }
                }
                for source in step.sources.iter().rev() {
                    if let Some((response, remaining)) = &source.coupling {
                        let shift = dot(response, end) / remaining;
                        for &(row, partial) in &source.end {
                            end[row] += partial * shift;
                        }
                    }
                }
            }
        }
        let rhs = &mut work.rhs;
        rhs.clear();
        rhs.extend(rate.iter().map(|value| -value));
        // `δQ_k ← q`.
        let charge = &mut work.charge;
        std::mem::swap(charge, earlier);
        // `A_{k+1}·δx_{k+1} = rhs + f`.
        self.working
            .borrow_mut()
            .of(index, step, &step.c)
            .solve_many_transpose_into_with_factorization(
                total,
                count,
                forcing,
                FactorizationRequest::Automatic,
            )
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "the period map's transposed recurrence does not solve at its step \
                     {index}: {error}"
                ))
            })?;
        for (b, f) in rhs.iter_mut().zip(forcing.iter()) {
            *b += f;
        }
        // Each source's current enters the balance the forcing does.
        for j in 0..count {
            let balance = &forcing[j * n..(j + 1) * n];
            for (s, source) in step.sources.iter().enumerate() {
                next[j * m + s] += source.stamp_transposed(balance);
            }
        }
        // `rhs = v₁·q + v₂·δQ_{k−1} + i₁·r + Σ rhs_p·δτ_p`.
        for (instant, moved) in &step.moves {
            for (delay, rhs) in delays[*instant].iter_mut().zip(rhs.chunks_exact(n)) {
                *delay += dot(&moved.rhs, rhs);
            }
        }
        for (q, b) in charge.iter_mut().zip(rhs.iter()) {
            *q += v1 * b;
        }
        earlier.clear();
        earlier.extend(rhs.iter().map(|b| v2 * b));
        rate.clear();
        rate.extend(rhs.iter().map(|b| i1 * b));
        x.clear();
        x.resize(n * count, 0.0);
        let charges = if index == 0 {
            started.clone_from(charge);
            &self.taken
        } else {
            self.charges(index)
        };
        for (charge, x) in charge.chunks_exact(n).zip(x.chunks_exact_mut(n)) {
            multiply_transposed(&self.positions, charges, charge, x);
        }
        // `δq_e = carried·δq + Σ rate_p·δτ_p + start·δx_k`.
        sources.clear();
        sources.resize(m * count, 0.0);
        for j in 0..count {
            for (s, source) in step.sources.iter().enumerate() {
                let weight = next[j * m + s];
                let balance = &forcing[j * n..(j + 1) * n];
                sources[j * m + source.from] += source.carried * weight;
                sources[j * m + s] += source.enter_transposed(balance);
                for &(instant, rate) in &source.instants {
                    delays[instant][j] += rate * weight;
                }
                for &(row, partial) in &source.start {
                    x[j * n + row] += partial * weight;
                }
            }
        }
        if let Some(saltation) = &step.saltation {
            let dated = &mut delays[saltation.instant];
            for (j, delay) in dated.iter_mut().enumerate() {
                let delay = std::mem::take(delay);
                let range = j * n..(j + 1) * n;
                // `r = δQ̇_k + history·δτ`, `q = C_k·δx_k + charge·δτ` and
                // `δq = δq_k + sources·δτ`.
                let delay = delay
                    + dot(&saltation.history, &rate[range.clone()])
                    + dot(&saltation.charge, &charge[range.clone()])
                    + dot(&saltation.sources, &sources[j * m..(j + 1) * m]);
                // `δτ = ℓ·δx_k`.
                for &(row, weight) in &saltation.gradient {
                    x[j * n + row] -= weight / saltation.rate * delay;
                }
            }
        }
        *latest = index
            .checked_sub(1)
            .and_then(|previous| self.instant(previous));
        Ok(())
    }
}

/// `y += M·x` for the operator `M` on `positions`.
fn multiply(positions: &[(usize, usize)], values: &[Value], x: &[Value], y: &mut [Value]) {
    for (&(row, col), &value) in positions.iter().zip(values) {
        if value != 0.0 {
            y[row] += value * x[col];
        }
    }
}

/// `y += Mᵀ·x` for the operator `M` on `positions`.
fn multiply_transposed(
    positions: &[(usize, usize)],
    values: &[Value],
    x: &[Value],
    y: &mut [Value],
) {
    for (&(row, col), &value) in positions.iter().zip(values) {
        if value != 0.0 {
            y[col] += value * x[row];
        }
    }
}

#[test]
fn noise_restarts_only_continue_across_a_constant_linear_system() {
    let point = |index: usize| Point {
        time: index as Value,
        g: vec![1.0],
        c: vec![0.25],
        switches: vec![SwitchSample {
            state: 1,
            conductance: 1.0,
        }],
        noise: vec![PointNoise {
            pos: 1,
            density: 0.01,
            ..PointNoise::default()
        }],
        solution: vec![index as Value],
        step: Some(AcceptedStep {
            step: 1.0,
            coefficients: if index == 2 {
                CompanionCoefficients::backward_euler()
            } else {
                CompanionCoefficients::trapezoidal()
            },
            follows: 0.0,
            dated_by: None,
            dated_logic: None,
            restart: index == 2,
        }),
        models: Vec::new(),
        held: Vec::new(),
        rates: Vec::new(),
    };
    let carries_history = |edit: fn(&mut [Point])| {
        let mut points = (0..4).map(point).collect::<Vec<_>>();
        edit(&mut points);
        continue_noise_trapezoids(&mut points);
        points[2].step.unwrap().coefficients.coeff_i_n != 0.0
    };
    assert!(carries_history(|_| {}));
    assert!(!carries_history(
        |p| p[2].step.as_mut().unwrap().dated_by = Some(0)
    ));
    assert!(!carries_history(|p| p[2].switches[0].state = 0));
    assert!(!carries_history(|p| p[2].g[0] *= 2.0));
    assert!(!carries_history(|p| p[2].c[0] *= 2.0));
    assert!(!carries_history(|p| p[2].noise[0].density = 0.0));
    assert!(!carries_history(|p| p[2].step.as_mut().unwrap().step = 2.0));
    assert!(!carries_history(|p| {
        p[1].step.as_mut().unwrap().coefficients = CompanionCoefficients::backward_euler();
    }));
}
