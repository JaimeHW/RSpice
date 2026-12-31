//! Certification of an event orbit before it is published.
//!
//! - **Periodicity** is the Newton exit itself: every coordinate closes to
//!   its tolerance, the correction Newton would still make is within it, and
//!   the discrete state comes back.
//! - **Mesh**: the orbit on the bisected mesh agrees with the orbit on the
//!   nominal one at every nominal point and every event, within the engine's
//!   transient tolerances. The state is compared pointwise, as SPICE holds
//!   its truncation error on charges and fluxes: every node a capacitor or a
//!   device charge reaches and every inductor's current, each held to its
//!   peak over the period as native shooting holds its waveforms. An
//!   algebraic node follows the state and jumps where a switch changes, so
//!   it is compared through the events' times, each against the run's time
//!   tolerance. Bisection goes on by Richardson's rule
//!   ([`MeshConvergence`]): the observed order and the error it extrapolates
//!   to the finer mesh decide, not a count.
//! - **Linearization**: `Φ` predicts the map's central differences along
//!   three seeded directions to the run's relative tolerance, for one of a
//!   few steps at least: over the longer ones they read the map's curvature
//!   and the mesh's error too.
//! - **Event margins**: no two state-dependent events of different sources
//!   lie within the guard of each other, and no crossing grazes: neither a
//!   crossing whose expression moves less than its tolerance across the
//!   guard, nor a detector whose expression turns back within its tolerance
//!   of zero without crossing.
//!
//! A failed check refuses the orbit by name; it is never returned.

use super::basis::{CoordinateUnit, ShootingBasis};
use super::boundary::ObservedEvent;
use super::instances::{Instances, StepTolerances};
use super::newton::{Accepted, FD_STEP, Orbit, Traversal, signature};
use super::pac::Linearizer;
use super::{MeshFailure, Refusal};
use crate::Value;
use crate::analysis::pss::RefinementTolerance;
use crate::engine::transient::state_capture::CapturedTransientState;
use crate::engine::{Engine, SimulationError};

/// How closely the linearization can be told to meet the map along a seeded
/// direction, however tight the run's tolerance.
const DIRECTION_RESOLUTION: Value = 1.0e-4;
/// The steps it is compared at, in turn, as shares of [`FD_STEP`].
pub(super) const DIRECTION_STEPS: [Value; 5] = [1.0, 0.25, 0.025, 0.0025, 0.00025];
/// The least response to an input that is told from none, per unit of a
/// volt or of a milliampere: two traversals repeat a state to some 1e-11, and
/// the shorter steps divide that by 1e-6. The shortest divides it by some
/// 1e-8, above this floor: there that error can refuse a response, and would
/// have to meet the recurrence by chance to pass one.
const RESPONSE_RESOLUTION: Value = 1.0e-4;
/// The relative tolerance of a `cross` expression, against the largest value
/// the expression takes over the orbit.
const EXPRESSION_TOLERANCE: Value = 1.0e-6;
/// The least order a bisection's prediction assumes: once its steps resolve
/// the waveform, a consistent integration's error falls at least in
/// proportion to its step, though short of that it may fall slower.
const MIN_MESH_ORDER: Value = 1.0;
/// The greatest order it assumes, the trapezoid's and Gear's. A deviation
/// that fell faster fell from a mesh that did not resolve the waveform, and
/// says nothing of how the next one falls.
const MAX_MESH_ORDER: Value = 2.0;

/// The deviation between two orbits, in units of the transient tolerances,
/// and where the worst of it is.
#[derive(Clone, Debug)]
pub(super) struct MeshDeviation {
    pub(super) deviation: Value,
    pub(super) worst: String,
}

/// Richardson's rule over a sequence of bisected meshes. From the deviation
/// `D_k` between each mesh's answer and its bisection's, in tolerances, the
/// observed order `p = log2(D_(k-1)/D_k)` and the error it extrapolates to
/// the finer mesh, `D_k/(2^p - 1)`, decide whether to bisect again. An order
/// below the first is taken as the first, a deviation near tolerance, where
/// the traversals' own errors weigh, falling irregularly, and one above the
/// second as the second. Two meshes too coarse for the waveform may agree
/// better than the finer of them does with the first mesh that resolves it,
/// so a deviation that does not fall once is bisected again, and one that
/// does not fall twice running has stalled.
#[derive(Debug, Default)]
pub(super) struct MeshConvergence {
    previous: Option<Value>,
    /// Whether the latest deviation did not fall.
    held: bool,
}

/// What [`MeshConvergence`] makes of one bisection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MeshVerdict {
    /// The finer mesh's error is within tolerance.
    Converged { error: Value },
    /// The error is above tolerance; `needed` more bisections bring it
    /// within at the observed order, when one is known.
    Refine { needed: Option<usize> },
    /// The deviation did not fall twice running: halving the steps does not
    /// converge.
    Stalled { order: Value },
}

impl MeshConvergence {
    /// Judge the deviation between the latest mesh and its bisection.
    pub(super) fn judge(&mut self, deviation: Value) -> MeshVerdict {
        let previous = self.previous.replace(deviation);
        if deviation <= 1.0 {
            return MeshVerdict::Converged { error: deviation };
        }
        let Some(previous) = previous else {
            return MeshVerdict::Refine { needed: None };
        };
        let order = (previous / deviation).log2();
        let falls = order > 0.0;
        let held = std::mem::replace(&mut self.held, !falls);
        if !falls {
            return if held {
                MeshVerdict::Stalled { order }
            } else {
                MeshVerdict::Refine { needed: None }
            };
        }
        let order = order.clamp(MIN_MESH_ORDER, MAX_MESH_ORDER);
        let error = deviation / (order.exp2() - 1.0);
        if error <= 1.0 {
            return MeshVerdict::Converged { error };
        }
        MeshVerdict::Refine {
            needed: Some((error.log2() / order).ceil().max(1.0) as usize),
        }
    }
}

/// Which MNA unknowns hold a circuit's state: the rows its charges and fluxes
/// reach at `image` (`C` is not zero there), every node a capacitor or a
/// device charge touches and every inductor's current. `interval` is about one
/// step.
///
/// A small-signal pass takes a `zi_*` filter at rest, where one that
/// integrates has no output. Where one runs, the modules' charges are read
/// with every filter's output held instead.
pub(super) fn reactive_rows(
    engine: &Engine,
    image: &CapturedTransientState,
    basis: &ShootingBasis,
    interval: Value,
) -> Result<Vec<usize>, SimulationError> {
    let structure = engine.build_matrix(&image.circuit)?;
    let charged = if basis.samples() {
        let tolerances = StepTolerances::of(engine);
        Instances::charged_rows(image, basis, interval, tolerances).ok()
    } else {
        None
    };
    let without_modules = charged.is_some().then(|| {
        #[cfg_attr(not(feature = "veriloga"), allow(unused_mut))]
        let mut circuit = image.circuit.clone();
        #[cfg(feature = "veriloga")]
        {
            *circuit.veriloga_devices_mut() = Default::default();
            circuit.mixed_signal_hosts.clear();
        }
        circuit
    });
    let circuit = without_modules.as_ref().unwrap_or(&image.circuit);
    let operator = Linearizer::new(engine, circuit, &structure, None)?.operator(
        image.time,
        circuit,
        &image.solution,
        1.0,
        false,
    )?;
    let mut rows: Vec<usize> = structure
        .stored_positions()
        .zip(&operator.c)
        .filter(|(_, charge)| **charge != 0.0)
        .map(|((row, _), _)| row)
        .chain(charged.into_iter().flatten())
        .collect();
    rows.sort_unstable();
    rows.dedup();
    Ok(rows)
}

/// The stretch of an orbit, straight between its accepted points, within a
/// distance in time of an instant.
struct Window<'a> {
    inside: &'a [Accepted],
    /// Where the stretch starts and ends: the points either side of each
    /// end, and how far along from the first it is.
    ends: [(&'a Accepted, &'a Accepted, Value); 2],
}

impl<'a> Window<'a> {
    fn around(accepted: &'a [Accepted], time: Value, distance: Value) -> Self {
        let (from, to) = (time - distance, time + distance);
        let first = accepted.partition_point(|point| point.time < from);
        let last = accepted.partition_point(|point| point.time <= to);
        let end = |next: usize, at: Value| {
            let next = next.min(accepted.len() - 1);
            let (a, b) = (&accepted[next.saturating_sub(1)], &accepted[next]);
            let along = if b.time > a.time {
                ((at - a.time) / (b.time - a.time)).clamp(0.0, 1.0)
            } else {
                1.0
            };
            (a, b, along)
        };
        Self {
            inside: &accepted[first..last],
            ends: [end(first, from), end(last, to)],
        }
    }

    /// The least and the greatest value `state` takes over the stretch.
    fn range(&self, state: usize) -> (Value, Value) {
        let ends = self
            .ends
            .iter()
            .map(|(a, b, along)| a.state[state] + along * (b.state[state] - a.state[state]));
        self.inside
            .iter()
            .map(|point| point.state[state])
            .chain(ends)
            .fold(
                (Value::INFINITY, Value::NEG_INFINITY),
                |(least, greatest), value| (least.min(value), greatest.max(value)),
            )
    }
}

/// One period of a solved orbit, rebuilt for a small-signal analysis.
#[derive(Clone)]
pub(super) struct RebuiltPeriod {
    /// The boundary image with the retained coordinates written in.
    pub(super) start: CapturedTransientState,
    /// The retained mesh at the image's time.
    pub(super) mesh: Vec<Value>,
    /// Where the period lands between the mesh's points
    /// ([`super::mesh::landings`]).
    pub(super) landings: Vec<Value>,
}

/// A small-signal answer that did not settle as the orbit's mesh was halved.
pub(super) struct Unsettled<W> {
    /// How many times every step was halved.
    pub(super) refinements: usize,
    /// How far the latest two answers are apart, in tolerances, and where.
    pub(super) deviation: Value,
    pub(super) worst: W,
    pub(super) failure: MeshFailure,
}

impl Orbit<'_> {
    /// `solve`'s small-signal answer on the rebuilt `period`'s mesh, every
    /// step halved until two answers agree: the one rule PAC, PNOISE and the
    /// loop gain certify by, which is the orbit's own
    /// ([`MeshConvergence`]). `None` as soon as `solve` gives none.
    ///
    /// The mesh resolves the orbit, which says nothing of the small signal
    /// carried on it. Every step is held under the ceiling `highest`, the
    /// greatest frequency the answer is read at, sets, as Spectre's
    /// `maxacfreq` does: a trapezoidal step of length `h` misses a wave of
    /// angular frequency `Ω` by `(Ωh)²/12` of it, held to `reltol`.
    /// `compare` gives how far apart two answers are, in tolerances, and
    /// where.
    pub(super) fn settle<P, A, W>(
        &self,
        period: &RebuiltPeriod,
        (highest, reltol): (Value, Value),
        solve: impl Fn(&[Value]) -> Result<Option<(P, A)>, SimulationError>,
        compare: impl Fn(&A, &A) -> (Value, W),
        refusal: impl Fn(Unsettled<W>) -> SimulationError,
    ) -> Result<Option<(P, A)>, SimulationError> {
        let ceiling = (12.0 * reltol).sqrt() / (std::f64::consts::TAU * highest);
        let (t0, landings) = (period.start.time, &period.landings);
        let mut mesh = super::mesh::under_ceiling(&period.mesh, landings, t0, ceiling, self.guard);
        let longest = super::mesh::longest(&mesh, t0);
        let Some((_, mut coarse)) = solve(&mesh)? else {
            return Ok(None);
        };
        let mut convergence = MeshConvergence::default();
        let mut refinements = 0;
        loop {
            refinements += 1;
            mesh = super::mesh::halved(&mesh, landings, t0);
            let Some((period, fine)) = solve(&mesh)? else {
                return Ok(None);
            };
            let (deviation, worst) = compare(&coarse, &fine);
            log::debug!(
                "small signal on the event orbit: {} steps, {deviation} tolerances from half as \
                 many",
                mesh.len()
            );
            let failure = match convergence.judge(deviation) {
                MeshVerdict::Converged { .. } => return Ok(Some((period, fine))),
                MeshVerdict::Refine { needed }
                    if self.resolves(longest, refinements + needed.unwrap_or(1)) =>
                {
                    coarse = fine;
                    continue;
                }
                MeshVerdict::Refine { .. } => MeshFailure::TooFine,
                MeshVerdict::Stalled { .. } => MeshFailure::Stalled,
            };
            return Err(refusal(Unsettled {
                refinements,
                deviation,
                worst,
                failure,
            }));
        }
    }

    /// Whether a mesh whose longest step is `longest`, bisected `bisections`
    /// times, still steps by at least the guard, the instant two events are
    /// told apart by.
    pub(super) fn resolves(&self, longest: Value, bisections: usize) -> bool {
        longest * super::halved_length(bisections) >= self.guard
    }

    /// The tolerance of every orbit state ([`Accepted::state`]) over
    /// `traversals`, the same period taken once or more: the run's relative
    /// tolerance of its largest magnitude, with the absolute one of a voltage
    /// or of a current. The part of a filter's output that its states hold
    /// has the output's own, however much of it the input takes back.
    pub(super) fn state_tolerances(&self, traversals: &[&Traversal]) -> Vec<RefinementTolerance> {
        let (reltol, vntol, abstol) = self.mesh_tolerance;
        let peak = |of: &dyn Fn(&Traversal) -> Value| {
            traversals
                .iter()
                .map(|traversal| of(traversal))
                .fold(0.0, Value::max)
        };
        let unknowns = self.states.iter().map(|&row| {
            let floor = match self.basis.unit(row) {
                CoordinateUnit::Ampere => abstol,
                _ => self.basis.potential_abstol(row, vntol),
            };
            RefinementTolerance::from_peak(peak(&|over| over.peaks[row]), reltol, floor)
        });
        let filters = self.basis.filter_outputs().enumerate();
        let filters = filters.map(|(place, (_, floor))| {
            let output = |over: &Traversal| over.filter_peaks.outputs.get(place).copied();
            RefinementTolerance::from_peak(peak(&|over| output(over).unwrap_or(0.0)), reltol, floor)
        });
        unknowns.chain(filters).collect()
    }

    /// What a refusal calls orbit state `state`.
    fn state_name(&self, state: usize) -> String {
        match self.states.get(state) {
            Some(&row) => super::plain_name(self.basis.name(row)),
            None => {
                let filter = self.basis.filter_outputs().nth(state - self.states.len());
                format!("the output of {}", filter.map_or("?", |(name, _)| name))
            }
        }
    }

    /// Compare an orbit with its refinement: its state at every point of the
    /// coarser mesh, and its events by time.
    ///
    /// The guard is the least time the orbit tells apart, so a state is met
    /// where the finer orbit takes its value within the guard of the point: a
    /// closing switch moves a node it loads lightly in picoseconds, in which
    /// two meshes are never at the same place. Next to an event the two
    /// orbits put at two instants, they are met within the distance between
    /// those, which is judged once, as the event's. Neither window is wider
    /// than the time a sine of one cycle a period takes to move by its own
    /// tolerance, so what they forgive a waveform stays within that.
    pub(super) fn mesh_deviation(&self, coarse: &Traversal, fine: &Traversal) -> MeshDeviation {
        let mut worst = MeshDeviation {
            deviation: 0.0,
            worst: String::new(),
        };
        let mut note = |deviation: Value, what: &dyn Fn() -> String| {
            if deviation > worst.deviation {
                worst.deviation = deviation;
                worst.worst = what();
            }
        };
        let tolerances = self.state_tolerances(&[coarse, fine]);
        let moved: Vec<Value> = coarse
            .events
            .iter()
            .zip(&fine.events)
            .map(|(a, b)| (a.time - b.time).abs())
            .collect();
        let period = traversal_period(coarse);
        let widest = self.mesh_tolerance.0 * period / std::f64::consts::TAU;
        for point in &coarse.accepted {
            if fine
                .accepted
                .binary_search_by(|probe| probe.time.total_cmp(&point.time))
                .is_err()
            {
                continue;
            }
            let next = coarse
                .events
                .partition_point(|event| event.time <= point.time);
            let window = [
                next.checked_sub(1).or(moved.len().checked_sub(1)),
                Some(next),
            ]
            .into_iter()
            .filter_map(|event| moved.get(event?))
            .fold(self.guard, |window, &moved| window.max(moved))
            .min(widest);
            let near = Window::around(&fine.accepted, point.time, window);
            for (state, tolerance) in tolerances.iter().enumerate() {
                let a = point.state[state];
                let (least, greatest) = near.range(state);
                note(tolerance.deviation(a, a.clamp(least, greatest)), &|| {
                    format!(
                        "{} at {}",
                        self.state_name(state),
                        super::instant(point.time)
                    )
                });
            }
        }
        let time_tolerance = (self.mesh_tolerance.0 * period).max(self.guard);
        for (a, b) in coarse.events.iter().zip(&fine.events) {
            note((a.time - b.time).abs() / time_tolerance, &|| {
                format!(
                    "the instant {} changes state (at {})",
                    self.basis.discrete_name(a.quantity),
                    super::instant(a.time)
                )
            });
        }
        worst
    }

    /// Check `Φ` against the map along three seeded directions; return the
    /// worst relative miss.
    ///
    /// Each direction's derivative is the map's central difference, which has
    /// two errors of its own. Both fall with its step, where a miss of `Φ`
    /// stays, so the miss is the least over [`DIRECTION_STEPS`], and the
    /// orbit is refused only where that is more than the run's relative
    /// tolerance, at the coordinate it is largest at:
    ///
    /// - The map's curvature, second order in the step: Richardson's
    ///   extrapolation from each step and the one before it removes it.
    /// - The mesh's. A change that the trials move past points of the mesh
    ///   divides the steps beside it anew each time, and their errors with
    ///   them, so a difference over several points reads how the error
    ///   differs from one to the next. Within one interval there is none.
    ///
    /// The relative tolerance is what the orbit's states are certified
    /// within, and `Φ`, which takes the mesh's error in with them, is no
    /// better known: the largest multiplier of a ringing closed-loop buck
    /// moves by 5e-4 of itself between one certified mesh and the next.
    pub(super) fn certify_linearization(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        base: &Traversal,
        mesh: &[Value],
        phi: &[Vec<Value>],
    ) -> Result<Value, SimulationError> {
        let n = z.len();
        if n == 0 {
            return Ok(0.0);
        }
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as Value / (1u64 << 53) as Value * 2.0 - 1.0
        };
        let agreement = self.response_tolerance();
        let mut worst: Value = 0.0;
        for _ in 0..3 {
            let direction: Vec<Value> = (0..n)
                .map(|index| next() * self.basis.scale(index, z[index]))
                .collect();
            let predicted: Vec<Value> = phi
                .iter()
                .map(|row| row.iter().zip(&direction).map(|(a, b)| a * b).sum())
                .collect();
            // A response below a millionth of the direction is what the
            // traversals' Newton tolerance leaves, not the map's: a map that
            // contracts it away (a clamped capacitor) has nothing to miss.
            let floor = 1.0e-6 * direction.iter().map(|d| d.abs()).fold(0.0, Value::max);
            let (row, miss) = least_miss(
                agreement,
                |measured| worst_miss(measured, &predicted, floor),
                |epsilon| {
                    self.central_difference(image, z, &direction, mesh, &base.events, epsilon)?
                        .ok_or_else(|| Refusal::grazing_under_perturbation(None))
                        .map(Some)
                },
            )?
            .expect("every step is measured or refused");
            if miss > agreement {
                return Err(Refusal::linearization(self.basis.name(row), miss));
            }
            worst = worst.max(miss);
        }
        Ok(worst)
    }

    /// How closely a response the recurrence gives must meet the map's
    /// difference.
    pub(super) fn response_tolerance(&self) -> Value {
        DIRECTION_RESOLUTION.max(self.mesh_tolerance.0)
    }

    /// Whether the recurrence over `mesh` answers a steady `excitation` as
    /// the map does: `response`, where it leaves every unknown with the
    /// period's start held, against the map's central difference with the
    /// excitation added to the circuit's sources.
    ///
    /// [`Orbit::certify_linearization`] says nothing of an edge that the
    /// start does not move, which is every edge of an open-loop converter.
    /// The input that does move it is checked here, over the same steps and
    /// to the same tolerance. The states are held to the largest of their own
    /// unit: an input of one volt is no measure of an inductor's current.
    ///
    /// A step whose two trials do not change the same switches in the same
    /// order measures nothing and is passed over, as is one the period is not
    /// solved with. Where every one is, the answer stands as the recurrence
    /// gives it.
    ///
    /// A trial that moves a landing past points of the mesh divides the steps
    /// beside it anew, and the difference reads how the mesh's error changes
    /// with them. A diode's turn-off lays points a tenth of a picosecond
    /// apart, which even the shortest step's 2.5 ps move past, and a right
    /// answer missed by 0.3%. Where the answer is not met over `mesh`, each
    /// trial is run again over a mesh that moves with its landings
    /// ([`super::mesh::carried`]). An answer that is wrong about an edge
    /// misses there as well.
    pub(super) fn confirms_response(
        &self,
        start: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
        excitation: &[Value],
        response: &[Value],
    ) -> Result<bool, SimulationError> {
        let driven: Vec<(usize, Value)> = (0..).zip(excitation.iter().copied()).collect();
        let nodes = start.circuit.num_nodes();
        let peak = |rows: std::ops::Range<usize>| {
            rows.filter_map(|row| start.solution.get(row))
                .fold(0.0, |peak: Value, value| peak.max(value.abs()))
        };
        // The excitation grown until its largest entry is as large as the
        // circuit's own voltages or currents.
        let (volts, amperes) = (
            CoordinateUnit::Volt.scale(peak(0..nodes)),
            CoordinateUnit::Ampere.scale(peak(nodes..start.solution.len())),
        );
        let size = driven
            .iter()
            .filter(|(_, value)| *value != 0.0)
            .map(|&(row, value)| if row < nodes { amperes } else { volts } / value.abs())
            .fold(Value::INFINITY, Value::min);
        if !size.is_finite() {
            return Ok(true);
        }
        let predicted: Vec<Value> = response.iter().map(|value| size * value).collect();
        // A nudge the period cannot be solved with measures nothing.
        let end = |share: Value, mesh: &[Value]| -> Result<Option<Traversal>, SimulationError> {
            let mut driving = start.clone();
            driving.circuit.inject_steadily(
                driven
                    .iter()
                    .filter(|(_, value)| *value != 0.0)
                    .map(|&(row, value)| (row, share * size * value)),
            );
            match self.traverse(&driving, z, mesh) {
                Err(error) if !self.abort.is_aborted() => {
                    log::debug!("event orbit: a nudge of {share} is not solved: {error}");
                    Ok(None)
                }
                traversal => traversal.map(Some),
            }
        };
        let agreement = self.response_tolerance();
        let least = |end: &dyn Fn(Value) -> Result<Option<Traversal>, SimulationError>| {
            least_miss(
                agreement,
                |measured| ((), self.worst_state_miss(measured, &predicted)),
                |epsilon| {
                    let (Some(after), Some(before)) = (end(epsilon)?, end(-epsilon)?) else {
                        return Ok(None);
                    };
                    if signature(&after.events) != signature(&before.events) {
                        return Ok(None);
                    }
                    let derivative = after
                        .z_end
                        .iter()
                        .zip(&before.z_end)
                        .map(|(after, before)| (after - before) / (2.0 * epsilon))
                        .collect();
                    Ok(Some((epsilon, derivative)))
                },
            )
        };
        let mut miss = least(&|share| end(share, mesh))?;
        if miss.is_some_and(|(_, miss)| miss > agreement)
            && let Some(still) = end(0.0, mesh)?
        {
            let landings = super::mesh::landings(&still, mesh);
            let corners = super::mesh::corners(&still, mesh);
            let carried = least(&|share| {
                let Some(moved) = end(share, mesh)? else {
                    return Ok(None);
                };
                let moved = super::mesh::landings(&moved, mesh);
                super::mesh::carried(mesh, start.time, &corners, (&landings, &moved))
                    .map_or(Ok(None), |mesh| end(share, &mesh))
            })?;
            miss = carried.or(miss);
        }
        Ok(miss.is_none_or(|(_, miss)| miss <= agreement))
    }

    /// The largest miss of `measured` against `predicted` over the orbit's
    /// states, each against the largest response of its own unit.
    fn worst_state_miss(&self, measured: &[Value], predicted: &[Value]) -> Value {
        let mut worst: Value = 0.0;
        for unit in [CoordinateUnit::Volt, CoordinateUnit::Ampere] {
            let of_unit = |values: &[Value]| -> Vec<Value> {
                self.states
                    .iter()
                    .filter(|&&row| self.basis.unit(row) == unit)
                    .map(|&row| values[row])
                    .collect()
            };
            let floor = RESPONSE_RESOLUTION * unit.scale(0.0);
            worst = worst.max(worst_miss(&of_unit(measured), &of_unit(predicted), floor).1);
        }
        worst
    }

    /// The smallest gap between state-dependent events of different sources
    /// and the smallest crossing rate on the orbit; refuses an ambiguous
    /// order or a grazing crossing.
    pub(super) fn certify_margins(
        &self,
        traversal: &Traversal,
    ) -> Result<(Option<Value>, Option<Value>), SimulationError> {
        let period = traversal_period(traversal);
        let crossing_offset = self.basis.crossing_offset();
        let dependent: Vec<&ObservedEvent> = traversal
            .events
            .iter()
            .filter(|event| event.state_dependent)
            .collect();
        let mut min_gap: Option<Value> = None;
        for (index, event) in dependent.iter().enumerate() {
            for other in dependent.iter().skip(index + 1) {
                // Two switches changing together are solved at one accepted
                // point; their order has no meaning to compete over.
                if other.quantity == event.quantity
                    || (event.quantity < crossing_offset && other.quantity < crossing_offset)
                {
                    continue;
                }
                let direct = (other.time - event.time).abs();
                let gap = direct.min((period - direct).abs());
                min_gap = Some(min_gap.map_or(gap, |best: Value| best.min(gap)));
                if gap <= self.guard {
                    return Err(Refusal::order_ambiguous(
                        (self.basis.discrete_name(event.quantity), event.time),
                        (self.basis.discrete_name(other.quantity), other.time),
                        self.guard,
                    ));
                }
            }
        }
        let detectors = traversal
            .crossings
            .first()
            .map_or(0, |(_, values)| values.len());
        let mut scale = vec![0.0_f64; detectors];
        for (_, values) in &traversal.crossings {
            for (slot, value) in scale.iter_mut().zip(values) {
                *slot = slot.max(value.abs());
            }
        }
        let tolerance: Vec<Value> = scale
            .iter()
            .map(|scale| (EXPRESSION_TOLERANCE * scale).max(1.0e-12))
            .collect();
        let mut min_slope: Option<Value> = None;
        for event in &dependent {
            let Some(slope) = event.slope else {
                continue;
            };
            let detector = event.quantity.saturating_sub(crossing_offset);
            let floor = tolerance.get(detector).copied().unwrap_or(1.0e-12);
            min_slope = Some(min_slope.map_or(slope.abs(), |best: Value| best.min(slope.abs())));
            if slope.abs() * self.guard < floor {
                return Err(Refusal::grazing(
                    self.basis.discrete_name(event.quantity),
                    event.time,
                ));
            }
        }
        for (detector, &floor) in tolerance.iter().enumerate() {
            let series: Vec<(Value, Value)> = traversal
                .crossings
                .iter()
                .filter_map(|(time, values)| values.get(detector).map(|value| (*time, *value)))
                .collect();
            for window in series.windows(3) {
                let [(t0, a), (t1, b), (t2, c)] = [window[0], window[1], window[2]];
                let turning = (b - a) * (c - b) < 0.0;
                if !turning || a.signum() != b.signum() || b.signum() != c.signum() {
                    continue;
                }
                let extremum = parabolic_extremum((t0, a), (t1, b), (t2, c));
                if extremum.abs() < floor {
                    return Err(Refusal::grazing(
                        self.basis.discrete_name(crossing_offset + detector),
                        t1,
                    ));
                }
            }
        }
        Ok((min_gap, min_slope))
    }
}

/// The least miss of a response over [`DIRECTION_STEPS`], with where it is:
/// what `miss` finds between the recurrence's and each of `difference`'s, the
/// map's central difference at a step and the step it took, or `None` where it
/// has none to give. It stops at the first within `agreement`, and is `None`
/// where no step was measured.
fn least_miss<W: Copy>(
    agreement: Value,
    miss: impl Fn(&[Value]) -> (W, Value),
    mut difference: impl FnMut(Value) -> Result<Option<(Value, Vec<Value>)>, SimulationError>,
) -> Result<Option<(W, Value)>, SimulationError> {
    let mut previous: Option<(Value, Vec<Value>)> = None;
    let mut least: Option<(W, Value)> = None;
    for share in DIRECTION_STEPS {
        let Some((epsilon, derivative)) = difference(share * FD_STEP)? else {
            continue;
        };
        let longer = previous.as_ref().filter(|(longer, _)| *longer > epsilon);
        let extrapolated = longer.map(|(longer, coarse)| {
            let ratio = (longer / epsilon).powi(2);
            derivative
                .iter()
                .zip(coarse)
                .map(|(fine, coarse)| fine + (fine - coarse) / (ratio - 1.0))
                .collect::<Vec<Value>>()
        });
        for measured in extrapolated.iter().chain([&derivative]) {
            let found = miss(measured);
            if least.is_none_or(|(_, least)| found.1 < least) {
                least = Some(found);
            }
        }
        let reached = least.map_or(Value::INFINITY, |(_, miss)| miss);
        log::debug!("event orbit: the response misses by {reached} on differences of {epsilon}");
        if reached <= agreement {
            break;
        }
        previous = Some((epsilon, derivative));
    }
    Ok(least)
}

/// The largest miss of `measured` against `predicted`, relative to the
/// largest magnitude either takes and at least `floor`, and its row.
fn worst_miss(measured: &[Value], predicted: &[Value], floor: Value) -> (usize, Value) {
    let reference = measured
        .iter()
        .chain(predicted)
        .map(|value| value.abs())
        .fold(floor, Value::max)
        .max(Value::MIN_POSITIVE);
    measured
        .iter()
        .zip(predicted)
        .map(|(a, b)| (a - b).abs() / reference)
        .enumerate()
        .fold(
            (0, 0.0),
            |best, (row, miss)| {
                if miss > best.1 { (row, miss) } else { best }
            },
        )
}

/// The span a traversal covered.
fn traversal_period(traversal: &Traversal) -> Value {
    traversal.end.time - traversal.result.time.first().copied().unwrap_or(0.0)
}

/// The extreme value of the parabola through three points.
fn parabolic_extremum(a: (Value, Value), b: (Value, Value), c: (Value, Value)) -> Value {
    let (x0, y0) = a;
    let (x1, y1) = b;
    let (x2, y2) = c;
    let denominator = (x0 - x1) * (x0 - x2) * (x1 - x2);
    if denominator == 0.0 {
        return y1;
    }
    let p = (x2 * (y1 - y0) + x1 * (y0 - y2) + x0 * (y2 - y1)) / denominator;
    let q = (x2 * x2 * (y0 - y1) + x1 * x1 * (y2 - y0) + x0 * x0 * (y1 - y2)) / denominator;
    let r = (x1 * x2 * (x1 - x2) * y0 + x2 * x0 * (x2 - x0) * y1 + x0 * x1 * (x0 - x1) * y2)
        / denominator;
    if p == 0.0 {
        return y1;
    }
    let vertex = -q / (2.0 * p);
    if vertex < x0.min(x2) || vertex > x0.max(x2) {
        return y1;
    }
    r - q * q / (4.0 * p)
}

#[cfg(test)]
mod tests {
    use super::{MeshConvergence, MeshVerdict, parabolic_extremum};

    /// The tight-tolerance DCM boost's mesh deviations, falling fourfold per
    /// bisection (second order): the error extrapolated from the third
    /// bisection is 2.97 tolerances and one more is predicted; the fourth's
    /// is 0.77, within tolerance, where a count of three refused it.
    #[test]
    fn richardsons_rule_converges_a_second_order_mesh_by_its_extrapolated_error() {
        let mut rule = MeshConvergence::default();
        assert_eq!(rule.judge(142.45), MeshVerdict::Refine { needed: None });
        assert!(matches!(
            rule.judge(35.685),
            MeshVerdict::Refine { needed: Some(2) }
        ));
        assert!(matches!(
            rule.judge(8.9141),
            MeshVerdict::Refine { needed: Some(1) }
        ));
        let MeshVerdict::Converged { error } = rule.judge(2.2623) else {
            panic!("a second-order mesh at 2.26 tolerances has converged");
        };
        assert!((error - 0.769).abs() < 1.0e-3, "{error}");
    }

    /// The DCM buck without a snubber: the deviation falls from 649 to 203
    /// and then to 133 tolerances, slower than first order. At first order
    /// 133 tolerances take eight more bisections, which the caller weighs
    /// against the guard.
    #[test]
    fn richardsons_rule_predicts_a_slow_mesh_at_first_order() {
        let mut rule = MeshConvergence::default();
        assert_eq!(rule.judge(648.94), MeshVerdict::Refine { needed: None });
        assert!(matches!(
            rule.judge(203.12),
            MeshVerdict::Refine { needed: Some(4) }
        ));
        assert_eq!(rule.judge(132.83), MeshVerdict::Refine { needed: Some(8) });
    }

    /// The switch across its own control at RELTOL=5e-5: 1.40 and then 1.21
    /// tolerances, near tolerance where the deviation falls irregularly, is
    /// bisected once more, and so is one that rises or holds once. It is
    /// refused when it does so twice running.
    #[test]
    fn richardsons_rule_stops_only_a_mesh_whose_deviation_does_not_fall() {
        let mut near = MeshConvergence::default();
        near.judge(1.401_080_9);
        assert_eq!(
            near.judge(1.213_797_7),
            MeshVerdict::Refine { needed: Some(1) }
        );
        let mut rising = MeshConvergence::default();
        rising.judge(3.0);
        assert_eq!(rising.judge(4.0), MeshVerdict::Refine { needed: None });
        assert!(matches!(rising.judge(5.0), MeshVerdict::Stalled { .. }));
        let mut holding = MeshConvergence::default();
        holding.judge(5.0);
        assert_eq!(holding.judge(5.0), MeshVerdict::Refine { needed: None });
        assert!(matches!(holding.judge(5.0), MeshVerdict::Stalled { .. }));
        // A ringing buck's, whose first two meshes miss its ring.
        let mut ringing = MeshConvergence::default();
        ringing.judge(158.6);
        assert_eq!(ringing.judge(582.8), MeshVerdict::Refine { needed: None });
        assert!(matches!(
            ringing.judge(60.0),
            MeshVerdict::Refine { needed: Some(_) }
        ));
    }

    #[test]
    fn the_parabola_through_three_samples_finds_a_touching_peak() {
        // y = 1 - (x - 1)^2 peaks at 1 between its samples at 0.5 and 1.25.
        let at = |x: f64| 1.0 - (x - 1.0) * (x - 1.0);
        let peak = parabolic_extremum((0.5, at(0.5)), (0.75, at(0.75)), (1.25, at(1.25)));
        assert!((peak - 1.0).abs() <= 1.0e-12, "{peak}");
    }
}
