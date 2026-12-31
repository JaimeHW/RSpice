//! The period map over images and the Newton iteration on it.
//!
//! A traversal writes `z` into the boundary image, runs the transient engine
//! over the locked mesh for one period and reads `z` back at the end. The
//! inner Newton iteration solves `Π(z) − z = 0` with the discrete state held,
//! from `Φ = ∂Π/∂z`: the variational recurrence of the accepted steps
//! ([`super::variational`]) where it is exact, finite-difference columns
//! elsewhere.
//!
//! - **Periodicity.** Each coordinate is held to the card's TOL of its
//!   largest magnitude over the period, as Spectre's `relref=sigglobal`
//!   holds a signal, and never below the run's own resolution of it (VNTOL
//!   for a voltage, ABSTOL for a current) or the card's ABSTOL. The orbit is
//!   periodic when both the period's closing error and the correction Newton
//!   would still make are within it: along a slow mode (a multiplier `μ` near
//!   one) the residual is the start's error scaled by `1 − μ`, so the
//!   residual alone passes far from the orbit, as native shooting knows.
//! - **Damping.** A step is accepted by Deuflhard's natural monotonicity
//!   test: the simplified correction from the step's end, solved with the
//!   same factorization, must be shorter than the full correction by
//!   `1 − λ/4`. The test measures the start's error, not the residual, so it
//!   does not cut a step along a slow mode, whose small residual stands for a
//!   large correction. A rejected step is shortened to the damping the test's
//!   own estimate of the map's curvature admits, between a tenth and a half
//!   of it.
//! - **Events.** Every trial keeps the orbit's event signature (the ordered
//!   list of the discrete changes a period makes); a step that changes it is
//!   halved.
//! - **A free phase.** A code model's angle that nothing feeds back (a
//!   modulator whose frequency no loop sets) has the multiplier one: every
//!   start phase gives an orbit. It is held as a coordinate the map leaves
//!   untouched is, and the orbit must still close in it; one that turns a
//!   fraction of a turn more than whole turns per period has no steady state
//!   at that fundamental and is refused by its turn count.

use super::Refusal;
use super::basis::{AngleOwner, CoordinateUnit, DiscreteFingerprint, FilterPeaks, ShootingBasis};
use super::boundary::{self, ObservedEvent};
use crate::abort_signal::AbortSignal;
use crate::analysis::{PssConfig, whole_turns};
use crate::engine::pss::PssDenseLu;
use crate::engine::transient::state_capture::{
    AcceptedPointObserver, AcceptedStep, CapturedTransientState,
};
use crate::engine::{Engine, SimulationError, TransientResult};
use crate::{CircuitData, Netlist, Value};

/// Scheduler state belongs only at the two ends of a period. Including
/// future wake times in every probe would turn waiting into an event.
#[derive(Clone, PartialEq)]
pub(super) struct BoundaryState {
    pub(super) visible: DiscreteFingerprint,
    #[cfg(feature = "veriloga")]
    pending: Option<Box<crate::xspice::verilog::host::checkpoint::PeriodicHostState>>,
}

/// The finite-difference step, relative to each coordinate's scale: well
/// above what a traversal's Newton tolerance leaves in its end state, so a
/// difference over it is the map's and not the traversal's.
pub(super) const FD_STEP: Value = 1.0e-4;
/// The shortest damped Newton step tried: eight halvings of the full one.
const MIN_DAMPING: Value = 1.0 / 256.0;
/// How many Newton steps in a row may be cut by the signature before the
/// orbit's event structure is declared unreachable from the boundary.
const SIGNATURE_CUT_STREAK: usize = 4;
/// The natural contraction of an accepted step past which the next
/// correction forms a fresh Jacobian; a faster one keeps it.
const JACOBIAN_REUSE_CONTRACTION: Value = 0.1;

/// The formula a step was integrated with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum StepOrder {
    /// Backward Euler, which leaves every restart of the integration.
    One,
    /// A second-order formula, whose step of length `h` misses a state by
    /// `error_constant·h³·x‴`.
    Two { error_constant: Value },
}

impl StepOrder {
    fn of(step: &AcceptedStep) -> Self {
        let coefficients = &step.coefficients;
        if coefficients.coeff_i_n != 0.0 {
            // The trapezoid.
            Self::Two {
                error_constant: 1.0 / 12.0,
            }
        } else if coefficients.coeff_v_n_minus_1 != 0.0 {
            // Gear's, on equal steps.
            Self::Two {
                error_constant: 2.0 / 9.0,
            }
        } else {
            Self::One
        }
    }

    /// The order the local truncation error falls at.
    pub(super) fn error_order(self) -> Value {
        match self {
            Self::One => 2.0,
            Self::Two { .. } => 3.0,
        }
    }
}

/// One accepted point of a traversal.
#[derive(Clone, Debug)]
pub(super) struct Accepted {
    pub(super) time: Value,
    /// The formula of the step into it; the starting point has none.
    pub(super) order: Option<StepOrder>,
    /// Whether the step into it restarts the integration
    /// ([`AcceptedStep::restart`]).
    pub(super) restart: bool,
    /// Whether a `zi_*` filter's output jumps there.
    pub(super) jumps: bool,
    /// The orbit's states there: the unknowns of [`Orbit::states`], and then
    /// the part of each `laplace_*` filter's output that its states hold.
    pub(super) state: Vec<Value>,
}

/// What one period from an image produced.
#[derive(Clone, Debug)]
pub(super) struct Traversal {
    pub(super) end: CapturedTransientState,
    pub(super) z_end: Vec<Value>,
    pub(super) result: TransientResult,
    pub(super) accepted: Vec<Accepted>,
    pub(super) events: Vec<ObservedEvent>,
    /// The cross detectors' expression values at every accepted point.
    pub(super) crossings: Vec<(Value, Vec<Value>)>,
    /// Every MNA unknown's largest magnitude over the accepted points.
    pub(super) peaks: Vec<Value>,
    /// How many turns each of the basis's angles made over the period, in
    /// [`ShootingBasis::angles`] order.
    pub(super) turns: Vec<Value>,
    /// Each of the basis's angles' largest magnitude over the period, read
    /// in the chart of the period's start, where it does not wrap: the peak
    /// of its unwrapped integral.
    pub(super) angle_peaks: Vec<Value>,
    /// The largest magnitudes of the `laplace_*` filters' coordinates and
    /// outputs.
    pub(super) filter_peaks: FilterPeaks,
    /// How far rounding may leave each `idtmod`'s own multiplier from one in
    /// the recurrence of these steps where nothing pulls its phase back
    /// ([`AngleTrack::multiplier_rounding`]); zero for a code model's angle.
    pub(super) angle_roundings: Vec<Value>,
}

/// One step of an `idtmod`'s integral.
#[derive(Clone, Copy, Debug)]
struct AngleStep {
    end: Value,
    /// The integral's mean rate over the step.
    rate: Value,
    /// How far the integral's rounding may move the rate the step's formula
    /// reads at its end.
    rounding: Value,
}

/// An angle followed over a traversal's accepted points.
#[derive(Clone, Debug, Default)]
struct AngleTrack {
    /// The model's reading at the last accepted point, within one turn.
    last: Option<Value>,
    /// The first reading.
    first: Value,
    /// The angle unwrapped since the first reading: each step's change is
    /// read within half a turn.
    unwrapped: Value,
    /// The largest magnitude of `unwrapped`.
    peak: Value,
    /// The steps of an `idtmod`'s integral.
    steps: Vec<AngleStep>,
}

impl AngleTrack {
    /// Follow the angle to `now`, the model's reading within one turn of
    /// `modulus`.
    fn read(&mut self, now: Value, modulus: Value) {
        match self.last {
            Some(last) => {
                let mut change = (now - last).rem_euclid(modulus);
                if change > 0.5 * modulus {
                    change -= modulus;
                }
                self.unwrapped += change;
            }
            None => {
                self.first = now;
                self.unwrapped = now;
            }
        }
        self.last = Some(now);
        self.peak = self.peak.max(self.unwrapped.abs());
    }

    /// Follow the angle to `integral`, a reading that is unwrapped already
    /// (an `idtmod`'s integral since its origin was reset), at `time`, which
    /// `step` reached.
    fn follow(&mut self, integral: Value, time: Value, step: Option<&AcceptedStep>) {
        let last = *self.last.get_or_insert(integral);
        let before = self.steps.last();
        if let Some(step) = step
            && before.is_none_or(|before| before.end < time)
        {
            // `(g·Δ_k + v₂·Δ_{k−1})/h − i₁·ẏ_{k−1}`, each `Δ` the difference
            // of two readings half an ulp off.
            let ulp = Value::EPSILON * integral.abs().max(last.abs());
            let formula = step.coefficients;
            let read = formula.coeff_g.abs() + formula.coeff_v_n_minus_1.abs();
            let carried = before.map_or(0.0, |before| before.rounding);
            self.steps.push(AngleStep {
                end: time,
                rate: (integral - last) / step.step,
                rounding: read * ulp / step.step + formula.coeff_i_n.abs() * carried,
            });
        }
        self.last = Some(integral);
        self.unwrapped = integral;
        self.peak = self.peak.max(integral.abs());
    }

    /// How far rounding may leave the multiplier of an `idtmod`'s phase from
    /// one in the recurrence of its steps where nothing pulls the phase back.
    ///
    /// A step hands the phase on to an ulp. A change at `τ` that the phase
    /// dates moves by `1/ẏ(τ)` for a unit of phase, and the recurrence
    /// takes the phase back by its rate before `τ` and on by its rate after
    /// it: on the step into `τ`, the step out of it, and the one after that,
    /// whose start moves with it. The rates cancel but for their rounding.
    fn multiplier_rounding(&self, events: &[ObservedEvent]) -> Value {
        let mut dated: Vec<usize> = events
            .iter()
            .map(|event| self.steps.partition_point(|step| step.end < event.before))
            .collect();
        dated.dedup();
        let moved: Value = dated
            .into_iter()
            .filter_map(|into| {
                let reading: Value = self
                    .steps
                    .iter()
                    .skip(into)
                    .take(3)
                    .map(|step| step.rounding)
                    .sum();
                Some(reading / self.steps.get(into)?.rate.abs())
            })
            .filter(|moved| moved.is_finite())
            .sum();
        self.steps.len() as Value * Value::EPSILON + moved
    }
}

/// A converged inner iteration.
#[derive(Clone, Debug)]
pub(super) struct Solved {
    pub(super) z: Vec<Value>,
    pub(super) traversal: Traversal,
    /// `Φ`, row-major, at `z`.
    pub(super) jacobian: Vec<Vec<Value>>,
    /// Whether `jacobian` is the variational recurrence's, the map's exact
    /// derivative; else it is differences of the map.
    pub(super) exact: bool,
    pub(super) iterations: usize,
    /// The largest residual in units of its coordinate's tolerance.
    pub(super) residual: Value,
}

/// Why the inner iteration ended without a periodic orbit.
pub(super) enum SolveFailure {
    /// No correction from `z` is one the map follows: on this mesh the map's
    /// derivative there is not the way it moves.
    Stuck {
        z: Vec<Value>,
        /// How far from periodic `z` is, in tolerances.
        residual: Value,
        refusal: SimulationError,
    },
    /// Anything a finer mesh would not change.
    Refused(SimulationError),
}

impl From<SimulationError> for SolveFailure {
    fn from(refusal: SimulationError) -> Self {
        Self::Refused(refusal)
    }
}

/// Everything a traversal needs that does not change between them.
pub(super) struct Orbit<'a> {
    pub(super) engine: &'a Engine,
    pub(super) netlist: &'a Netlist,
    pub(super) basis: &'a ShootingBasis,
    /// The MNA unknowns that hold the orbit's state: every node a capacitor
    /// or a device charge reaches and every inductor's current.
    pub(super) states: &'a [usize],
    pub(super) config: &'a PssConfig,
    pub(super) max_step: Value,
    pub(super) guard: Value,
    /// The relative tolerance, and the absolute ones of a voltage and of a
    /// current, an orbit's mesh is certified against, by the rule native
    /// shooting reads ([`crate::engine::Engine::periodic_refinement_tolerances`]).
    pub(super) mesh_tolerance: (Value, Value, Value),
    /// The run's absolute tolerances of a voltage and of a current (VNTOL and
    /// ABSTOL): no periodicity finer than these is asked of a coordinate.
    pub(super) abstol: (Value, Value),
    pub(super) abort: &'a dyn AbortSignal,
}

/// The ordered discrete changes of one period.
pub(super) fn signature(events: &[ObservedEvent]) -> Vec<(usize, u64)> {
    events
        .iter()
        .map(|event| (event.quantity, event.value))
        .collect()
}

/// `Φ − I`, factored on the coordinates the map moves.
struct Correction {
    n: usize,
    /// A coordinate the map leaves untouched (its row of `Φ` is the unit
    /// row) is periodic at any value, so it is held and its equation dropped.
    /// So is an angle whose own multiplier is one, whose start phase nothing
    /// in the circuit pulls back.
    active: Vec<usize>,
    lu: Option<PssDenseLu>,
}

impl Correction {
    /// `Φ − I` on the coordinates the map moves; `angles` are the indices of
    /// the basis's angles, each with how far from one its own multiplier may
    /// read and still be one.
    fn factor(phi: &[Vec<Value>], angles: &[(usize, Value)]) -> Result<Self, SimulationError> {
        let n = phi.len();
        let active: Vec<usize> = (0..n)
            .filter(|&row| {
                let untouched = phi[row].iter().enumerate().all(|(column, value)| {
                    let unit = if row == column { 1.0 } else { 0.0 };
                    (value - unit).abs() <= 1.0e-12
                });
                let free = angles.iter().any(|&(angle, resolution)| {
                    angle == row && (phi[row][row] - 1.0).abs() <= resolution
                });
                !(untouched || free)
            })
            .collect();
        if active.is_empty() {
            return Ok(Self {
                n,
                active,
                lu: None,
            });
        }
        let matrix: Vec<Vec<Value>> = active
            .iter()
            .map(|&row| {
                active
                    .iter()
                    .map(|&column| phi[row][column] - if row == column { 1.0 } else { 0.0 })
                    .collect()
            })
            .collect();
        let lu = PssDenseLu::factor(&matrix).ok_or_else(|| {
            SimulationError::Circuit(
                "PSS cannot find the periodic steady state: part of the circuit returns after one \
                 period to whatever value it started from, so there is no single steady state. A \
                 capacitor with no DC path to ground does this, for example; give it one, such as \
                 a large resistor to ground."
                    .to_string(),
            )
        })?;
        Ok(Self {
            n,
            active,
            lu: Some(lu),
        })
    }

    /// Whether coordinate `index` is held rather than solved for.
    fn holds(&self, index: usize) -> bool {
        !self.active.contains(&index)
    }

    /// The correction `Δ` with `(Φ − I)·Δ = −r`.
    fn solve(&self, residual: &[Value]) -> Vec<Value> {
        let mut delta = vec![0.0; self.n];
        if let Some(lu) = &self.lu {
            let rhs: Vec<Value> = self.active.iter().map(|&row| -residual[row]).collect();
            for (value, &index) in lu.solve(&rhs).into_iter().zip(&self.active) {
                delta[index] = value;
            }
        }
        delta
    }
}

/// The largest of `values` in units of their `tolerances`.
fn scaled_max(values: &[Value], tolerances: &[Value]) -> Value {
    worst(values, tolerances).1
}

/// The coordinate whose value is largest in units of its tolerance, and
/// that size.
fn worst(values: &[Value], tolerances: &[Value]) -> (usize, Value) {
    values
        .iter()
        .zip(tolerances)
        .map(|(value, tolerance)| value.abs() / tolerance)
        .enumerate()
        .fold((0, 0.0), |best, (index, scaled)| {
            if scaled > best.1 {
                (index, scaled)
            } else {
                best
            }
        })
}

/// The root mean square of `values` in units of their `tolerances`.
fn scaled_rms(values: &[Value], tolerances: &[Value]) -> Value {
    if values.is_empty() {
        return 0.0;
    }
    let sum: Value = values
        .iter()
        .zip(tolerances)
        .map(|(value, tolerance)| (value / tolerance).powi(2))
        .sum();
    (sum / values.len() as Value).sqrt()
}

impl Orbit<'_> {
    /// One period of the map from `image` with its coordinates set to `z`.
    pub(super) fn traverse(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        mesh: &[Value],
    ) -> Result<Traversal, SimulationError> {
        if self.abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let start = self.basis.write(image, z)?;
        let mesh = self.sampled_mesh(&start, mesh);
        let angles = self.basis.angles();
        // Each angle's last reading, its first, its value unwrapped since,
        // each step's change read within half a turn, and that value's peak
        // magnitude.
        let turning: std::cell::RefCell<Vec<AngleTrack>> =
            std::cell::RefCell::new(vec![AngleTrack::default(); angles.len()]);
        let probes = std::cell::RefCell::new(Vec::with_capacity(mesh.len() + 8));
        let peaks: std::cell::RefCell<Vec<Value>> =
            std::cell::RefCell::new(vec![0.0; start.solution.len()]);
        let accepted: std::cell::RefCell<Vec<Accepted>> =
            std::cell::RefCell::new(Vec::with_capacity(mesh.len() + 8));
        let observer =
            |time: Value, circuit: &CircuitData, solution: &[Value], step: Option<AcceptedStep>| {
                let probe = super::basis::probe(time, circuit)?;
                let states = self.states.iter().map(|&row| solution[row]);
                let state = states.chain(self.basis.held_outputs(&probe)).collect();
                let step = step.as_ref().filter(|step| step.step > 0.0);
                let order = step.map(StepOrder::of);
                let restart = step.is_some_and(|step| step.restart);
                let mut probes = probes.borrow_mut();
                let jumps = probes
                    .last()
                    .is_some_and(|earlier| probe.jumped_since(earlier));
                probes.push(probe);
                let mut accepted = accepted.borrow_mut();
                // An instant accepted twice keeps its later state and the step
                // that reached it.
                match accepted.last_mut() {
                    Some(last) if time <= last.time => {
                        last.state = state;
                        last.jumps |= jumps;
                        if order.is_some() {
                            last.order = order;
                            last.restart = restart;
                        }
                    }
                    _ => accepted.push(Accepted {
                        time,
                        order,
                        restart,
                        jumps,
                        state,
                    }),
                }
                for (peak, value) in peaks.borrow_mut().iter_mut().zip(solution) {
                    *peak = peak.max(value.abs());
                }
                for (track, angle) in turning.borrow_mut().iter_mut().zip(&angles) {
                    match angle.owner {
                        AngleOwner::CodeModel(instance) => {
                            let Some(instance) = circuit.xspice_instances.get(instance) else {
                                continue;
                            };
                            track.read(instance.accepted_state(angle.slot), angle.modulus);
                        }
                        AngleOwner::VerilogA(_) => {
                            let integral = self.basis.idtmod_integral(angle, circuit, 0.0)?;
                            track.follow(integral, time, step);
                        }
                    }
                }
                Ok(())
            };
        let observer: &AcceptedPointObserver<'_> = &observer;
        let (result, end) = self.engine.run_tran_segment_from_image(
            self.netlist,
            &start,
            (&mesh, None),
            self.max_step,
            Some(observer),
            self.abort,
        )?;
        let mut z_end = self.basis.read(&end)?;
        self.basis.chart(&mut z_end, z, &end.circuit)?;
        let probes = probes.into_inner();
        let mut events = boundary::events(self.basis, &probes);
        boundary::order_simultaneous(&mut events, self.guard);
        let crossings = probes
            .iter()
            .map(|probe| {
                (
                    probe.time,
                    probe
                        .crossings
                        .iter()
                        .map(|crossing| crossing.value)
                        .collect(),
                )
            })
            .collect();
        // An idtmod's end is its start plus its exact advance less the whole
        // turns held.
        let turns = turning
            .borrow()
            .iter()
            .zip(&angles)
            .map(|(track, angle)| match angle.owner {
                AngleOwner::CodeModel(_) => (track.unwrapped - track.first) / angle.modulus,
                AngleOwner::VerilogA(_) => {
                    (z_end[angle.index] - z[angle.index]) / angle.modulus + angle.turns
                }
            })
            .collect();
        let angle_roundings = turning
            .borrow()
            .iter()
            .map(|track| track.multiplier_rounding(&events))
            .collect();
        Ok(Traversal {
            end,
            z_end,
            result,
            accepted: accepted.into_inner(),
            events,
            crossings,
            peaks: peaks.into_inner(),
            turns,
            angle_peaks: turning.borrow().iter().map(|track| track.peak).collect(),
            filter_peaks: self.basis.filter_peaks(&probes),
            angle_roundings,
        })
    }

    /// Coordinate `index`'s periodicity tolerance in a period over which its
    /// largest magnitude is `peak`.
    fn tolerance(&self, index: usize, peak: Value) -> Value {
        let resolution = match self.basis.unit(index) {
            CoordinateUnit::Volt => self.abstol.0,
            CoordinateUnit::Ampere => self.abstol.1,
            // An angle is the integral of its frequency, wrapped into one
            // turn. Its test is the one the transient applies to that
            // integral unwrapped, `θ = idt(f)`: TOL of its peak magnitude
            // plus ABSTOL. `peak` is read in the chart of the period's start
            // ([`Self::tolerances`]), where `θ` runs from `z` to `z + k·M` over
            // `k` turns of `M`: at most `(|k| + 1)·M`, so the test is
            // TOL·max(|k|, 1)·M to within a factor of two, and ABSTOL holds
            // where `|k|` is small. The integration error grows with that
            // run: a ten-turn FM phase misses its integral by 1.3e-5 rad over
            // the period, within TOL of its 63 rad. An angle error `δ` moves
            // an output of amplitude `A` by at most `A·δ`, so nothing here
            // divides by `A`, and amplitude zero is held too.
            CoordinateUnit::Angle => 0.0,
            CoordinateUnit::Model => self.basis.filter_floor(index).unwrap_or(0.0),
        };
        let floor = self
            .basis
            .potential_abstol(index, resolution.max(self.config.abstol));
        (self.config.tolerance * peak)
            .max(floor)
            .max(Value::MIN_POSITIVE)
    }

    /// Every coordinate's periodicity tolerance over the period `traversal`
    /// took from `z`.
    pub(super) fn tolerances(&self, z: &[Value], traversal: &Traversal) -> Vec<Value> {
        let angles = self.basis.angles();
        let filtered = self.basis.filter_coordinates();
        z.iter()
            .zip(&traversal.z_end)
            .enumerate()
            .map(|(index, (start, end))| {
                // An angle's peak is its unwrapped one, and its end is read in
                // the start's chart already.
                let angle = angles.iter().position(|angle| angle.index == index);
                let filter = filtered.binary_search(&index).ok();
                let over_period = match (angle, filter) {
                    (Some(place), _) => traversal.angle_peaks.get(place),
                    (None, Some(place)) => traversal.filter_peaks.coordinates.get(place),
                    (None, None) => traversal.peaks.get(index),
                };
                let peak = over_period
                    .copied()
                    .unwrap_or(0.0)
                    .max(start.abs())
                    .max(end.abs());
                self.tolerance(index, peak)
            })
            .collect()
    }

    /// `Φ` at `z`, and whether it is exact: the variational recurrence of the
    /// accepted steps where it is the map's derivative, and forward
    /// differences elsewhere.
    pub(super) fn jacobian(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        base: &Traversal,
        mesh: &[Value],
    ) -> Result<(Vec<Vec<Value>>, bool), SimulationError> {
        match self.variational_jacobian(image, z, mesh)? {
            Some(phi) => Ok((phi, true)),
            None => Ok((
                self.finite_difference_jacobian(image, z, base, mesh)?,
                false,
            )),
        }
    }

    /// `Φ` at `z` by forward differences, each column taken on a trial that
    /// keeps `base`'s event signature.
    pub(super) fn finite_difference_jacobian(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        base: &Traversal,
        mesh: &[Value],
    ) -> Result<Vec<Vec<Value>>, SimulationError> {
        let n = z.len();
        let wanted = signature(&base.events);
        let mut phi = vec![vec![0.0; n]; n];
        for column in 0..n {
            let mut step = FD_STEP * self.basis.scale(column, z[column]);
            let mut taken = None;
            'attempts: for _ in 0..4 {
                for sign in [1.0, -1.0] {
                    let mut trial = z.to_vec();
                    trial[column] += sign * step;
                    let traversal = self.traverse(image, &trial, mesh)?;
                    if signature(&traversal.events) == wanted {
                        taken = Some((traversal.z_end, sign * step));
                        break 'attempts;
                    }
                }
                step *= 0.1;
            }
            let Some((end, delta)) = taken else {
                return Err(Refusal::grazing_under_perturbation(Some(
                    self.basis.name(column),
                )));
            };
            for (row, value) in phi.iter_mut().enumerate() {
                value[column] = (end[row] - base.z_end[row]) / delta;
            }
        }
        Ok(phi)
    }

    /// `Φ` at `z` by central differences, whose error is second order in the
    /// step where forward differences' is first; both trials of a column keep
    /// `base`'s event signature.
    pub(super) fn central_difference_jacobian(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        base: &Traversal,
        mesh: &[Value],
    ) -> Result<Vec<Vec<Value>>, SimulationError> {
        let n = z.len();
        let mut phi = vec![vec![0.0; n]; n];
        for column in 0..n {
            let mut direction = vec![0.0; n];
            direction[column] = self.basis.scale(column, z[column]);
            let Some((_, derivative)) =
                self.central_difference(image, z, &direction, mesh, &base.events, FD_STEP)?
            else {
                return Err(Refusal::grazing_under_perturbation(Some(
                    self.basis.name(column),
                )));
            };
            for (row, value) in phi.iter_mut().enumerate() {
                value[column] = derivative[row] / direction[column];
            }
        }
        Ok(phi)
    }

    /// [`Orbit::central_difference_jacobian`] with each column's step
    /// shortened along [`super::certify::DIRECTION_STEPS`] until two lengths
    /// agree within `agreement`. A step that carries a landing across a mesh
    /// point reads the map on both sides of it, where the period takes
    /// different steps; the shorter steps stay on the start's side. A column
    /// that never settles keeps its shortest step, for the check to judge.
    pub(super) fn settled_central_difference_jacobian(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        base: &Traversal,
        mesh: &[Value],
        agreement: Value,
    ) -> Result<Vec<Vec<Value>>, SimulationError> {
        let n = z.len();
        let mut phi = vec![vec![0.0; n]; n];
        for column in 0..n {
            let mut direction = vec![0.0; n];
            direction[column] = self.basis.scale(column, z[column]);
            // A response below a millionth of the step is the traversals'
            // Newton tolerance, as the check takes it.
            let floor = 1.0e-6 * direction[column].abs();
            let mut previous: Option<Vec<Value>> = None;
            let mut settled = None;
            for share in super::certify::DIRECTION_STEPS {
                let Some((_, derivative)) = self.central_difference(
                    image,
                    z,
                    &direction,
                    mesh,
                    &base.events,
                    share * FD_STEP,
                )?
                else {
                    continue;
                };
                if let Some(previous) = &previous {
                    let scale = derivative
                        .iter()
                        .chain(previous)
                        .fold(floor, |most, value| most.max(value.abs()));
                    if derivative
                        .iter()
                        .zip(previous)
                        .all(|(a, b)| (a - b).abs() <= agreement * scale)
                    {
                        settled = Some(derivative);
                        break;
                    }
                }
                previous = Some(derivative);
            }
            let Some(derivative) = settled.or(previous) else {
                return Err(Refusal::grazing_under_perturbation(Some(
                    self.basis.name(column),
                )));
            };
            for (row, value) in phi.iter_mut().enumerate() {
                value[column] = derivative[row] / direction[column];
            }
        }
        Ok(phi)
    }

    /// The map's derivative along `direction`, by central differences of
    /// relative step `epsilon` shortened tenfold, up to three times, until
    /// both trials keep the signature of `events`; with the step taken.
    /// `None` when none does: an event grazes its threshold along it.
    pub(super) fn central_difference(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        direction: &[Value],
        mesh: &[Value],
        events: &[ObservedEvent],
        epsilon: Value,
    ) -> Result<Option<(Value, Vec<Value>)>, SimulationError> {
        let wanted = signature(events);
        let mut epsilon = epsilon;
        for _ in 0..4 {
            let end = |sign: Value| -> Result<Option<Vec<Value>>, SimulationError> {
                let trial: Vec<Value> = z
                    .iter()
                    .zip(direction)
                    .map(|(value, step)| value + sign * epsilon * step)
                    .collect();
                let traversal = self.traverse(image, &trial, mesh)?;
                Ok((signature(&traversal.events) == wanted).then_some(traversal.z_end))
            };
            if let Some(after) = end(1.0)?
                && let Some(before) = end(-1.0)?
            {
                let derivative = after
                    .iter()
                    .zip(&before)
                    .map(|(after, before)| (after - before) / (2.0 * epsilon))
                    .collect();
                return Ok(Some((epsilon, derivative)));
            }
            epsilon *= 0.1;
        }
        Ok(None)
    }

    /// The inner iteration from the period `traversal` took from `z` over
    /// `mesh`, with the discrete state of `image` held. `reuse` is a Jacobian
    /// to start from, and whether it is exact.
    pub(super) fn solve(
        &self,
        image: &CapturedTransientState,
        (z, traversal): (Vec<Value>, Traversal),
        mesh: &[Value],
        reuse: Option<(Vec<Vec<Value>>, bool)>,
    ) -> Result<Solved, SolveFailure> {
        let (mut z, mut traversal) = (z, traversal);
        let angles: Vec<usize> = self
            .basis
            .angles()
            .iter()
            .map(|angle| angle.index)
            .collect();
        let mut phi = reuse;
        // Whether `phi` was formed at `z`.
        let mut fresh = false;
        let mut iterations = 0;
        let mut cut_streak = 0;
        loop {
            let residual: Vec<Value> = traversal
                .z_end
                .iter()
                .zip(&z)
                .map(|(end, start)| end - start)
                .collect();
            let tolerances = self.tolerances(&z, &traversal);
            let scaled = scaled_max(&residual, &tolerances);
            // A closed period is judged by the correction a Jacobian formed
            // at it still asks for.
            if scaled <= 1.0 && !fresh {
                phi = None;
            }
            if phi.is_none() {
                phi = Some(self.jacobian(image, &z, &traversal, mesh)?);
                fresh = true;
            }
            let (matrix, exact) = phi.as_ref().expect("a Jacobian");
            let correction =
                Correction::factor(matrix, &self.free_resolutions(&z, &traversal, *exact))?;
            let delta = correction.solve(&residual);
            // A free angle that the period leaves a fraction of a turn from
            // where it started, once everything else has closed, turns a
            // number of times the fundamental does not hold: no correction
            // reaches it. A Jacobian formed at the point judges it.
            let open = angles.iter().copied().find(|&index| {
                correction.holds(index) && residual[index].abs() > tolerances[index]
            });
            if let Some(open) = open {
                let rest_closed = (0..residual.len())
                    .filter(|&index| index != open && !angles.contains(&index))
                    .all(|index| residual[index].abs() <= tolerances[index])
                    && scaled_max(&delta, &tolerances) <= 1.0;
                if rest_closed {
                    if !fresh {
                        phi = None;
                        continue;
                    }
                    return Err(self.refuse_turning(&traversal, open).into());
                }
            }
            if scaled <= 1.0 && scaled_max(&delta, &tolerances) <= 1.0 {
                let (jacobian, exact) = phi.expect("a Jacobian");
                return Ok(Solved {
                    z,
                    traversal,
                    jacobian,
                    exact,
                    iterations,
                    residual: scaled,
                });
            }
            if iterations >= self.config.max_iterations {
                let left = if scaled > 1.0 {
                    let (at, _) = worst(&residual, &tolerances);
                    format!(
                        "{} still ends the period {} times its tolerance away from where it \
                         started",
                        super::plain_name(self.basis.name(at)),
                        super::three_figures(scaled)
                    )
                } else {
                    let (at, size) = worst(&delta, &tolerances);
                    format!(
                        "the next correction would still move {} by {} times its tolerance",
                        super::plain_name(self.basis.name(at)),
                        super::three_figures(size)
                    )
                };
                return Err(SimulationError::Circuit(format!(
                    "PSS cannot find the periodic steady state within {} Newton iterations: \
                     {left}. Raise the maximum number of iterations (maxiter), or the \
                     stabilization time (tstab) so that the search starts nearer the steady \
                     state.",
                    self.config.max_iterations
                ))
                .into());
            }
            let wanted = signature(&traversal.events);
            let full = scaled_rms(&delta, &tolerances);
            let mut lambda: Value = 1.0;
            let mut accepted = None;
            let mut changed = None;
            // Whether any trial kept the events: a search none did failed for
            // the events, one some did for want of a shorter correction.
            let mut kept = false;
            while lambda >= MIN_DAMPING {
                let trial: Vec<Value> = z
                    .iter()
                    .zip(&delta)
                    .map(|(value, step)| value + lambda * step)
                    .collect();
                let candidate = self.traverse(image, &trial, mesh)?;
                if signature(&candidate.events) != wanted {
                    if changed.is_none() {
                        changed = Some(candidate.events.clone());
                    }
                    lambda *= 0.5;
                    continue;
                }
                kept = true;
                let left: Vec<Value> = candidate
                    .z_end
                    .iter()
                    .zip(&trial)
                    .map(|(end, start)| end - start)
                    .collect();
                let simplified = correction.solve(&left);
                let contraction = if full > 0.0 {
                    scaled_rms(&simplified, &tolerances) / full
                } else {
                    0.0
                };
                if contraction <= 1.0 - lambda / 4.0 {
                    accepted = Some((trial, candidate, contraction));
                    break;
                }
                // How far the simplified correction strays from the linear
                // model's `(1 − λ)·Δ` measures the map's curvature, and with it
                // the damping the step admits.
                let stray: Vec<Value> = simplified
                    .iter()
                    .zip(&delta)
                    .map(|(simplified, full)| simplified - (1.0 - lambda) * full)
                    .collect();
                let stray = scaled_rms(&stray, &tolerances);
                let admitted = if stray > 0.0 {
                    lambda * lambda * full / (2.0 * stray)
                } else {
                    0.5 * lambda
                };
                lambda = admitted.clamp(0.1 * lambda, 0.5 * lambda);
            }
            iterations += 1;
            match accepted {
                Some((trial, candidate, contraction)) => {
                    cut_streak = if changed.is_some() { cut_streak + 1 } else { 0 };
                    if cut_streak >= SIGNATURE_CUT_STREAK {
                        let refusal = self
                            .refuse_unstable(&traversal, changed.as_deref().unwrap_or_default());
                        return Err(SolveFailure::Stuck {
                            z,
                            residual: scaled,
                            refusal,
                        });
                    }
                    if contraction > JACOBIAN_REUSE_CONTRACTION {
                        phi = None;
                    }
                    fresh = false;
                    z = trial;
                    traversal = candidate;
                }
                None if !fresh => phi = None,
                // A closed period whose correction no step shortens is as
                // periodic as the traversals resolve.
                None if scaled <= 1.0 => {
                    let (jacobian, exact) = phi.expect("a Jacobian");
                    return Ok(Solved {
                        z,
                        traversal,
                        jacobian,
                        exact,
                        iterations,
                        residual: scaled,
                    });
                }
                None if kept => {
                    let (at, _) = worst(&residual, &tolerances);
                    let refusal = SimulationError::Circuit(format!(
                        "PSS cannot find the periodic steady state: no correction of the state \
                         the period starts from brings its end nearer to its start, and {} still \
                         ends the period {} times its tolerance away from where it started. \
                         Raise the stabilization time (tstab) so that the search starts nearer \
                         the steady state, or run a transient analysis long enough to settle \
                         instead.",
                        super::plain_name(self.basis.name(at)),
                        super::three_figures(scaled)
                    ));
                    return Err(SolveFailure::Stuck {
                        z,
                        residual: scaled,
                        refusal,
                    });
                }
                None => {
                    let refusal =
                        self.refuse_unstable(&traversal, changed.as_deref().unwrap_or_default());
                    return Err(SolveFailure::Stuck {
                        z,
                        residual: scaled,
                        refusal,
                    });
                }
            }
        }
    }

    /// Each angle's index, with how far from one its own multiplier may read
    /// and still be one: `1e-12`, or an `idtmod`'s own rounding where that is
    /// more. The recurrence rounds the phase's rate where a change moves
    /// ([`AngleTrack::multiplier_rounding`]). Differences read the multiplier
    /// no finer than the rounding the traversal's steps leave in the phase's
    /// end, an ulp of its unwrapped peak per step, over the difference's step.
    fn free_resolutions(
        &self,
        z: &[Value],
        traversal: &Traversal,
        exact: bool,
    ) -> Vec<(usize, Value)> {
        let steps = traversal.accepted.len() as Value;
        self.basis
            .angles()
            .iter()
            .enumerate()
            .map(|(place, angle)| {
                let rounding = match angle.owner {
                    AngleOwner::VerilogA(_) if exact => {
                        traversal.angle_roundings.get(place).copied().unwrap_or(0.0)
                    }
                    AngleOwner::VerilogA(_) => {
                        let peak = traversal
                            .angle_peaks
                            .get(place)
                            .copied()
                            .unwrap_or(0.0)
                            .max(z[angle.index].abs());
                        let step = FD_STEP * CoordinateUnit::Angle.scale(z[angle.index]);
                        steps * Value::EPSILON * peak / step
                    }
                    AngleOwner::CodeModel(_) => 0.0,
                };
                (angle.index, rounding.max(1.0e-12))
            })
            .collect()
    }

    /// The refusal for a free angle, coordinate `index`, that `traversal`
    /// leaves a fraction of a turn from where it started.
    fn refuse_turning(&self, traversal: &Traversal, index: usize) -> SimulationError {
        let angles = self.basis.angles();
        let place = angles.iter().position(|angle| angle.index == index);
        let turns = place
            .and_then(|place| traversal.turns.get(place))
            .copied()
            .unwrap_or(0.0);
        let subject = place.map_or_else(
            || "A code model".to_string(),
            |place| {
                self.basis
                    .angle_subject(&angles[place], &traversal.end.circuit)
            },
        );
        let period = match (traversal.accepted.first(), traversal.accepted.last()) {
            (Some(first), Some(last)) => last.time - first.time,
            _ => 0.0,
        };
        SimulationError::Circuit(whole_turns::refusal(&subject, turns, 1.0 / period))
    }

    /// The refusal for an iteration that cannot keep the held orbit's events.
    /// A held orbit that grazes a threshold, or holds two events whose order
    /// is not physical, is refused by that name: the event structure moves
    /// because of it.
    pub(super) fn refuse_unstable(
        &self,
        held: &Traversal,
        changed: &[ObservedEvent],
    ) -> SimulationError {
        if let Err(specific) = self.certify_margins(held) {
            return specific;
        }
        let difference = held
            .events
            .iter()
            .zip(changed)
            .find(|(a, b)| (a.quantity, a.value) != (b.quantity, b.value))
            .map(|(a, _)| a)
            .or_else(|| {
                if held.events.len() > changed.len() {
                    held.events.get(changed.len())
                } else {
                    changed.get(held.events.len())
                }
            });
        Refusal::events_moved(
            difference.map(|event| (self.basis.discrete_name(event.quantity), event.time)),
        )
    }

    /// The discrete state at an image.
    pub(super) fn discrete_state(
        &self,
        image: &CapturedTransientState,
    ) -> Result<BoundaryState, SimulationError> {
        let probe = super::basis::probe(image.time, &image.circuit)?;
        Ok(BoundaryState {
            visible: self.basis.fingerprint(&probe),
            #[cfg(feature = "veriloga")]
            pending: image
                .circuit
                .mixed_periodic_state(image.time)
                .map_err(|reason| {
                    Refusal::refusal(
                        super::OPAQUE_MODEL_STATE,
                        format!("PSS cannot compare the accepted digital state because {reason}."),
                    )
                })?
                .map(Box::new),
        })
    }
}
