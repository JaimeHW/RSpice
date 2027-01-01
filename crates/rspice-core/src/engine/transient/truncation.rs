//! Charge truncation and transient LTE control helpers.

use super::*;
#[cfg(feature = "veriloga")]
use crate::device::veriloga::RuntimeDynamicCharge;
#[cfg(feature = "veriloga")]
use crate::engine::transient::carried_error::CarriedErrors;
use crate::numerics::integration::{LtePrefixWindow, integrated_charge_current};

#[cfg(feature = "veriloga")]
use rspice_veriloga::device::{LaplaceControlSlot, SolvedStep, VerilogADevice};

/// State controls independent of charge truncation. Each explicit filter owns
/// a slot. A single extra entry per applicable instance covers internal
/// integrals and filters sharing the solver's default tolerance.
#[cfg(feature = "veriloga")]
pub(super) enum StateControl {
    Analog {
        device: usize,
        slot: Option<LaplaceControlSlot>,
    },
    Mixed {
        host: usize,
        slot: Option<LaplaceControlSlot>,
    },
}

#[cfg(feature = "veriloga")]
impl StateControl {
    pub(super) fn collect(circuit: &crate::circuit::CircuitData) -> Vec<Self> {
        fn controls(
            instance: &VerilogADevice,
        ) -> impl Iterator<Item = Option<LaplaceControlSlot>> + '_ {
            instance
                .laplace_error_control_slots()
                .map(Some)
                .chain(instance.has_default_state_control().then_some(None))
        }
        let mut sites = Vec::new();
        for (device, instance) in circuit.veriloga_devices().iter().enumerate() {
            for slot in controls(instance) {
                sites.push(Self::Analog { device, slot });
            }
        }
        for (host, instance) in circuit.mixed_signal_hosts.iter().enumerate() {
            for slot in controls(instance.analog_device()) {
                sites.push(Self::Mixed { host, slot });
            }
        }
        sites
    }

    /// Only called when the normal candidate rejection policy cannot
    /// enforce the result (a fixed grid, an iteration controller or a floor).
    pub(super) fn unmet_integration_bound<'a>(
        &self,
        circuit: &'a crate::circuit::CircuitData,
        dt: Value,
    ) -> Option<(&'a str, rspice_veriloga_runtime::IntegrationBound)> {
        let (instance, solved) = match *self {
            Self::Analog { device, slot: None } => (circuit.veriloga_devices().get(device)?, None),
            Self::Mixed { host, slot: None } => {
                let host = &circuit.mixed_signal_hosts[host];
                (host.analog_device(), Some(host.solved_step()?))
            }
            _ => return None,
        };
        let bound = instance.integration_truncation_limit(solved, dt)?;
        (bound.estimate.error > bound.tolerance).then_some((&instance.name, bound))
    }

    pub(super) fn limit(
        &self,
        circuit: &crate::circuit::CircuitData,
        dt: Value,
        previous_dt: Value,
        reltol: Value,
        abstol: Value,
    ) -> Option<Value> {
        let (instance, solved, slot) = match *self {
            Self::Analog { device, slot } => (circuit.veriloga_devices().get(device)?, None, slot),
            // The module's charge walk refuses the estimate where nothing was
            // kept.
            Self::Mixed { host, slot } => {
                let host = &circuit.mixed_signal_hosts[host];
                (host.analog_device(), Some(host.solved_step()?), slot)
            }
        };
        match slot {
            Some(slot) => instance.laplace_truncation_limit(solved, slot, dt, previous_dt, reltol),
            None => {
                instance.default_state_truncation_limit(solved, dt, previous_dt, reltol, abstol)
            }
        }
    }
}

/// The three Meyer capacitances of one MOSFET on a candidate step:
/// gate-source, gate-drain, gate-bulk.
type MeyerCapacitanceTriple = (Value, Value, Value);

/// The tolerances ngspice's charge-truncation estimator holds a candidate step
/// to: the relative tolerance, the current and charge absolute floors, and the
/// `TRTOL` truncation-error factor. ngspice forms one bound from all four, so a
/// caller that set three of them would be asking for a bound nobody specified.
#[derive(Clone, Copy)]
pub(super) struct NgspiceTruncationTolerances {
    pub reltol: Value,
    pub current_abstol: Value,
    pub charge_abstol: Value,
    pub trtol: Value,
}

/// The integration a candidate step is being taken with: the method, the
/// trapezoidal sub-order ngspice tracks beside it, the step size, and the
/// coefficients the step's derivatives are formed with. A walk that needs a
/// charge's rate at the candidate takes it from these coefficients: the
/// method's name does not say how a step was taken.
#[derive(Clone, Copy)]
pub(super) struct TruncationStep {
    pub method: IntegrationMethod,
    pub trap_order: u8,
    pub dt: Value,
    pub coeff: CompanionCoefficients,
}

#[cfg(test)]
impl TruncationStep {
    /// The step `method` takes at `trap_order` after an accepted one of
    /// `prev_dt`.
    pub fn by_method(method: IntegrationMethod, trap_order: u8, dt: Value, prev_dt: Value) -> Self {
        Self {
            method,
            trap_order,
            dt,
            coeff: CompanionCoefficients::for_method_with_previous_step(
                Engine::effective_companion_method(method, trap_order),
                dt,
                prev_dt,
            ),
        }
    }
}

/// The charge history one branch's truncation bound is formed from: the
/// candidate and the two accepted charges before it, the third for the
/// third-order term, and the companion currents at the candidate and the
/// previous step.
#[derive(Clone, Copy)]
pub(super) struct ChargeSamples {
    pub q_curr: Value,
    pub q_prev: Value,
    pub q_prev_prev: Value,
    pub q_prev_prev_prev: Value,
    pub cq_curr: Value,
    pub cq_prev: Value,
}

/// Convert the voltage tolerance to a charge tolerance for a Verilog-A
/// one-port. The secant ΔQ/ΔV is exactly C for a linear capacitor, including
/// a floating one. The last Newton load already produced the charges.
#[cfg(feature = "veriloga")]
#[derive(Clone, Copy)]
pub(super) struct ChargeInterpolation<'a> {
    pub relative: Value,
    pub voltage_abstol: Value,
    pub circuit: &'a crate::circuit::CircuitData,
    pub accepted: &'a [Value],
    pub candidate: &'a [Value],
}

/// What only the walk over the runtime modules' charges takes.
#[cfg(feature = "veriloga")]
#[derive(Default)]
pub(super) struct RuntimeChargeWalk<'a> {
    pub interpolation: Option<ChargeInterpolation<'a>>,
    /// Notes the errors the trapezoid carries, where the step's rule is the
    /// one the run goes on with.
    pub carried: Option<&'a mut CarriedErrors>,
}

#[cfg(feature = "veriloga")]
impl ChargeInterpolation<'_> {
    fn voltage_scale(&self, device: &crate::device::veriloga::VerilogADevice) -> Option<Value> {
        if device.num_terminals() != 2 {
            return None;
        }
        let p = device.node_for_terminal(0);
        let n = device.node_for_terminal(1);
        let change = (Engine::differential_voltage(self.candidate, p, n)
            - Engine::differential_voltage(self.accepted, p, n))
        .abs();
        (change > 0.0).then(|| {
            let mut limit = self.voltage_abstol;
            if !self.circuit.nature_tolerances.is_empty() {
                for node in [p, n] {
                    if let Some(bound) = self.circuit.node_nature_tolerances(node).potential {
                        limit = limit.min(bound);
                    }
                }
            }
            limit / change
        })
    }
}

/// What one Verilog-A implementation route answers about the charges it owns.
///
/// The three cases are not interchangeable, and collapsing them into an
/// `Option` is what makes a missing bound indistinguishable from an absent
/// one: `min_truncation_limit` treats `None` as "no opinion" and lets the
/// other route's answer stand, so a route that genuinely could not form its
/// charges would have its refusal masked by a route that has no instances at
/// all — and the deck would claim a charge-truncation shortcut for a step
/// nobody estimated.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum VerilogaRouteBound {
    /// The route carries no instance in this deck, so it bounds nothing and
    /// withholds nothing.
    Absent,
    /// The route carries instances and bounded their charges.
    Bounded(Value),
    /// The route carries instances whose charge state could not be formed.
    Unformed,
}

/// How the voltage-domain LTE estimator is configured for this circuit: the
/// estimator itself and the two exclusion sets that keep unbounded nodes out
/// of the norm.
#[derive(Clone, Copy)]
pub(super) struct VoltageLteConfig<'a> {
    pub estimator: &'a LteEstimator,
    pub excluded_nodes: &'a [usize],
    pub xyce_excluded_indices: &'a [usize],
}

/// Capacitors one thread of a shared truncation walk takes at a time.
const CAPACITORS_PER_BATCH: usize = 512;

#[inline]
pub(super) fn lte_debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RSPICE_LTE_DEBUG").is_some())
}

/// Per-device-family invariants for ngspice's `CKTterr` divided-difference
/// charge test. One family evaluates this same timestep/tolerance geometry for
/// every charge branch, so validate and precompute it once outside hot loops.
#[derive(Clone, Copy)]
pub(super) struct NgspiceChargeTruncationContext {
    dt: Value,
    prev_dt: Value,
    prev_prev_dt: Value,
    first_span: Value,
    second_span: Value,
    total_span: Value,
    order: u8,
    factor: Value,
    reltol: Value,
    current_abstol: Value,
    charge_abstol: Value,
    trtol: Value,
    ample: Option<AmpleStep>,
}

/// What a charge must stay under to allow twice the step taken, which is as
/// far as a step grows: the third divided difference and its bound, both times
/// the product of the spans, so that no charge needs a division or a root to
/// be found harmless.
#[derive(Clone, Copy)]
struct AmpleStep {
    /// The weights of the two second differences.
    latest: Value,
    earlier: Value,
    /// What rounding can make of the difference, for a charge of one.
    rounding: Value,
    /// The bound of the difference, for an error of one in the charge.
    bound: Value,
}

/// The test of the charges of a run's steps, kept from one to the next while
/// their widths stay the same.
#[derive(Default)]
pub(super) struct KeptTruncation {
    /// The step's and those of the two before it, the latest first.
    widths: [Value; 3],
    context: Option<NgspiceChargeTruncationContext>,
}

impl KeptTruncation {
    /// [`NgspiceChargeTruncationContext::of`], where every call is with the
    /// same method, order and tolerances.
    #[inline]
    pub(super) fn of(
        &mut self,
        step: TruncationStep,
        previous: (Value, Value),
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<&NgspiceChargeTruncationContext> {
        let widths = [step.dt, previous.0, previous.1];
        if self.widths != widths {
            self.widths = widths;
            self.context = NgspiceChargeTruncationContext::of(step, previous, tolerances);
        }
        self.context.as_ref()
    }
}

impl AmpleStep {
    /// None where a product of the spans or tolerances could leave the range
    /// of doubles, or the least error of a rate does not allow twice the step
    /// by itself.
    fn new(
        [dt, prev_dt, prev_prev_dt]: [Value; 3],
        [first_span, second_span, total_span]: [Value; 3],
        factor: Value,
        tolerances: &NgspiceTruncationTolerances,
    ) -> Option<Self> {
        let between = |value: Value, least: Value, most: Value| value >= least && value <= most;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = *tolerances;
        let spans = [dt, prev_dt, prev_prev_dt];
        (spans.into_iter().all(|span| between(span, 1.0e-30, 1.0e30))
            && between(reltol, 0.0, 1.0)
            && between(current_abstol, 1.0e-100, 1.0e100)
            && between(charge_abstol, 0.0, 1.0e100)
            && between(trtol, 5.0 * dt * dt, 1.0e50))
        .then(|| {
            let latest = prev_prev_dt * second_span;
            let earlier = dt * first_span;
            let product = prev_dt * prev_prev_dt * first_span * second_span * total_span;
            Self {
                latest,
                earlier,
                rounding: 2.0e-14 * (first_span * latest + second_span * earlier),
                bound: (1.0 - 1.0e-9) * trtol * product / (4.0 * dt * dt * factor),
            }
        })
    }
}

impl NgspiceChargeTruncationContext {
    /// The test of the charges of `step`, which came after two others of
    /// `previous` widths, the latest first.
    #[inline]
    pub(super) fn of(
        step: TruncationStep,
        (prev_dt, prev_prev_dt): (Value, Value),
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Self> {
        Self::new(
            step.dt,
            prev_dt,
            prev_prev_dt,
            step.method,
            step.trap_order,
            tolerances,
        )
    }

    /// The width of the step.
    pub(super) fn dt(&self) -> Value {
        self.dt
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn new(
        dt: Value,
        prev_dt: Value,
        prev_prev_dt: Value,
        method: IntegrationMethod,
        trap_order: u8,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Self> {
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        if !dt.is_finite()
            || dt <= 0.0
            || !prev_dt.is_finite()
            || prev_dt <= 0.0
            || !trtol.is_finite()
            || trtol <= 0.0
        {
            return None;
        }

        let mut order = trap_order.clamp(1, 2);
        if order >= 2 && (!prev_prev_dt.is_finite() || prev_prev_dt <= 0.0) {
            order = 1;
        }
        let first_span = dt + prev_dt;
        if !first_span.is_finite() || first_span <= 0.0 {
            return None;
        }
        let (second_span, total_span) = if order >= 2 {
            let second_span = prev_dt + prev_prev_dt;
            let total_span = dt + second_span;
            if !second_span.is_finite()
                || second_span <= 0.0
                || !total_span.is_finite()
                || total_span <= 0.0
            {
                return None;
            }
            (second_span, total_span)
        } else {
            (0.0, first_span)
        };
        let factor = Engine::ngspice_vbic_truncation_factor(method, order);
        let ample = (order >= 2)
            .then(|| {
                AmpleStep::new(
                    [dt, prev_dt, prev_prev_dt],
                    [first_span, second_span, total_span],
                    factor,
                    &tolerances,
                )
            })
            .flatten();

        Some(Self {
            dt,
            prev_dt,
            prev_prev_dt,
            first_span,
            second_span,
            total_span,
            order,
            factor,
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
            ample,
        })
    }

    /// A large floating plate can lose the whole voltage increment in
    /// the subtraction of its terminal voltages. Comparing that candidate
    /// with the resolved history looks like a sharp turn at every step.
    /// When the charge walk actually limits growth, hold the same samples
    /// that acceptance will use to the original truncation test.
    pub(super) fn resolved_capacitor_limit(
        &self,
        initial: Option<Value>,
        circuit: &crate::circuit::CircuitData,
        candidate: &[Value],
        interpolation: Option<(Value, Value)>,
        states: &mut [CapacitorAcceptedState],
        load: Option<&NetworkLoad>,
    ) -> Option<Value> {
        let caps = &circuit.capacitors;
        let Some(load) = load else { return initial };
        if initial? >= 2.0 * self.dt || states.len() != caps.stamps.len() {
            return initial;
        }
        let corrections = load.capacitor_corrections(circuit, candidate, Some(states));
        if corrections.is_empty() {
            return initial;
        }
        for (index, state) in corrections {
            states[index] = state;
        }
        let mut least = self.least();
        for (i, state) in states.iter().enumerate() {
            let c = caps.capacitances[i];
            if c != 0.0 {
                least.note_storage(
                    interpolation,
                    c,
                    ChargeSamples {
                        q_curr: c * state.voltage,
                        q_prev: c * caps.v_prev[i],
                        q_prev_prev: c * caps.v_prev_prev[i],
                        q_prev_prev_prev: c * caps.v_prev_prev_prev[i],
                        cq_curr: state.current,
                        cq_prev: caps.i_prev[i],
                    },
                );
            }
        }
        least.step()
    }

    /// The tolerance of a charge of the size `charge` and the rate `rate`, as an
    /// error of its rate.
    #[inline]
    fn tolerance(&self, charge: Value, rate: Value) -> Value {
        let volttol = self.current_abstol + self.reltol * rate;
        let chargetol = self.reltol * charge.max(self.charge_abstol) / self.dt;
        volttol.max(chargetol)
    }

    /// Whether a charge allows twice this step for certain:
    /// [`Self::allowance`]'s arithmetic gives no less then.
    #[inline(always)]
    fn allows_twice_the_step(&self, ample: &AmpleStep, samples: &ChargeSamples) -> bool {
        let charge = samples.q_curr.abs().max(samples.q_prev.abs());
        let rate = samples.cq_curr.abs().max(samples.cq_prev.abs());
        let latest = samples.q_curr - samples.q_prev;
        let middle = samples.q_prev - samples.q_prev_prev;
        let earliest = samples.q_prev_prev - samples.q_prev_prev_prev;
        let difference = (latest * self.prev_dt - middle * self.dt) * ample.latest
            - (middle * self.prev_prev_dt - earliest * self.prev_dt) * ample.earlier;
        let largest = charge
            .max(samples.q_prev_prev.abs())
            .max(samples.q_prev_prev_prev.abs());
        let error = (self.dt * (self.current_abstol + self.reltol * rate))
            .max(self.reltol * charge.max(self.charge_abstol));
        (largest.max(rate) < 1.0e100)
            & (difference.abs() + ample.rounding * largest <= ample.bound * error)
    }

    /// The step a charge allows at order one, and the square of that step at
    /// order two: infinite where the charge does not limit it. It has no
    /// branches, so that a run of charges is worked out several at a time.
    #[inline(always)]
    fn allowance(&self, samples: ChargeSamples) -> Value {
        let ChargeSamples {
            q_curr,
            q_prev,
            q_prev_prev,
            q_prev_prev_prev,
            cq_curr,
            cq_prev,
        } = samples;
        let tol = self.tolerance(
            q_curr.abs().max(q_prev.abs()),
            cq_curr.abs().max(cq_prev.abs()),
        );

        // This is the scalar expansion of ngspice's in-place divided-
        // difference triangle. Preserve its operation order so the optimized
        // family path remains bit-identical to the reference helper.
        let d01 = (q_curr - q_prev) / self.dt;
        let d12 = (q_prev - q_prev_prev) / self.prev_dt;
        let diff = if self.order >= 2 {
            let d23 = (q_prev_prev - q_prev_prev_prev) / self.prev_prev_dt;
            let dd01 = (d01 - d12) / self.first_span;
            let dd12 = (d12 - d23) / self.second_span;
            (dd01 - dd12) / self.total_span
        } else {
            (d01 - d12) / self.first_span
        };
        let denom = self.current_abstol.max(self.factor * diff.abs());
        let allowance = self.trtol * tol / denom;
        let limits = |value: Value| value.is_finite() & (value > 0.0);
        if limits(tol) & limits(denom) & limits(allowance) {
            allowance
        } else {
            Value::INFINITY
        }
    }

    /// The step an [`Self::allowance`] stands for.
    #[inline]
    fn step_of(&self, allowance: Value) -> Option<Value> {
        let limit = if self.order >= 2 {
            allowance.sqrt()
        } else {
            allowance
        };
        limit.is_finite().then_some(limit)
    }

    /// The step a charge allows, or twice this one where it allows more: a
    /// step grows no further.
    #[inline]
    fn limit(&self, samples: ChargeSamples) -> Option<Value> {
        if let Some(ample) = &self.ample
            && self.allows_twice_the_step(ample, &samples)
        {
            return Some(2.0 * self.dt);
        }
        self.step_of(self.allowance(samples))
    }

    /// What twice this step stands for as an [`Self::allowance`] of order two.
    #[inline(always)]
    fn ample_allowance(&self) -> Value {
        4.0 * self.dt * self.dt
    }

    /// The least step the charges of a walk allow.
    pub(super) fn least(&self) -> LeastStep<'_> {
        LeastStep {
            context: self,
            allowance: Value::INFINITY,
            width: 2.0 * self.dt,
        }
    }

    /// The least [`Self::allowance`] of a run of charges, from their samples
    /// at the candidate and the columns of their accepted history, or that of
    /// twice this step where they all allow more.
    #[inline]
    pub(super) fn least_allowance(
        &self,
        q_curr: &[Value],
        cq_curr: &[Value],
        [q_prev, q_prev_prev, q_prev_prev_prev, cq_prev]: [&[Value]; 4],
        scratch: &mut [Value],
    ) -> Value {
        let count = q_curr.len();
        let allowances = &mut scratch[..count];
        let cq_curr = &cq_curr[..count];
        let (q_prev, q_prev_prev) = (&q_prev[..count], &q_prev_prev[..count]);
        let (q_prev_prev_prev, cq_prev) = (&q_prev_prev_prev[..count], &cq_prev[..count]);
        let samples = |index: usize| ChargeSamples {
            q_curr: q_curr[index],
            q_prev: q_prev[index],
            q_prev_prev: q_prev_prev[index],
            q_prev_prev_prev: q_prev_prev_prev[index],
            cq_curr: cq_curr[index],
            cq_prev: cq_prev[index],
        };
        if let Some(ample) = &self.ample {
            let mut all = true;
            for index in 0..count {
                all &= self.allows_twice_the_step(ample, &samples(index));
            }
            if all {
                return self.ample_allowance();
            }
        }
        for (index, allowance) in allowances.iter_mut().enumerate() {
            *allowance = self.allowance(samples(index));
        }
        let least = |least: Value, allowance: Value| {
            if allowance < least { allowance } else { least }
        };
        let (fours, rest) = allowances.as_chunks::<4>();
        let mut lanes = [Value::INFINITY; 4];
        for four in fours {
            for (lane, &allowance) in lanes.iter_mut().zip(four) {
                *lane = least(*lane, allowance);
            }
        }
        lanes
            .into_iter()
            .chain(rest.iter().copied())
            .fold(Value::INFINITY, least)
    }

    /// What a gate allows that holds no charge.
    pub(super) fn uncharged_gate_allowance(&self) -> Value {
        self.allowance(ChargeSamples {
            q_curr: 0.0,
            q_prev: 0.0,
            q_prev_prev: 0.0,
            q_prev_prev_prev: 0.0,
            cq_curr: 0.0,
            cq_prev: 0.0,
        })
    }

    /// The step the least `allowance` of the gates stands for, at most twice
    /// this one.
    pub(super) fn gate_limit(&self, allowance: Value) -> Option<Value> {
        let limit = self.step_of(allowance)?;
        Some(limit.min(2.0 * self.dt))
    }

    /// Charge LTE bounds the local error at the next accepted endpoint.
    /// Between endpoints a linear trace has a different leading error,
    /// h^2 |q''| / 8 at its midpoint. Use the two companion derivatives to
    /// estimate that error on smooth native trapezoidal intervals. The
    /// relative budget scales like LTE^(2/3), since LTE is cubic in h here.
    ///
    /// The trapezoid can also leave a companion derivative alternating about
    /// its true value, by an amount no shorter step makes smaller: read as
    /// curvature, it would shorten every step after it. It cancels between
    /// two successive charge differences, so the curvature is no more than
    /// theirs.
    ///
    /// Returns the step this allows, infinite where it does not hold it back.
    #[inline]
    fn interpolation_limit(
        &self,
        interpolation: Option<(Value, Value)>,
        coefficient: Value,
        samples: &ChargeSamples,
    ) -> Value {
        if let Some((rel, abs)) = interpolation {
            let budget = 8.
                * (rel * samples.q_curr.abs().max(samples.q_prev.abs()) + abs * coefficient.abs());
            let change = (samples.cq_curr - samples.cq_prev).abs();
            if change * self.dt <= 0.25 * budget {
                return Value::INFINITY;
            }
            let earlier = (samples.q_prev - samples.q_prev_prev) / self.prev_dt;
            let latest = (samples.q_curr - samples.q_prev) / self.dt;
            let between = 2. * self.dt * (latest - earlier).abs() / (self.dt + self.prev_dt);
            let change = change.min(between);
            // A step grows at most twofold. Also limit the proposed next
            // interval, avoiding a rejection on every smooth growth step.
            if change * self.dt > 0.25 * budget && budget > 0. {
                let mut width = (self.dt * budget / change).sqrt();
                // On an accelerating ramp away from zero, the next interval
                // ends at a larger charge. Freezing its relative scale at
                // this interval's tiny endpoint makes a forced landing near
                // zero hold back the next several steps. Once the trial fits
                // its own budget, use the same curvature to predict
                // |q| + h|q'| + h²|q''|/2 for growth only. Solve the resulting
                // quadratic (1-4rel) h² <= width² + 2kh. The next trial still
                // has to meet the budget at its actual endpoint.
                if width >= self.dt
                    && samples.q_curr.abs() > samples.q_prev.abs()
                    && samples.cq_curr.abs() > samples.cq_prev.abs()
                    && samples.q_curr.signum() == samples.cq_curr.signum()
                {
                    let remaining = 1. - 4. * rel;
                    if remaining <= 0. {
                        return Value::INFINITY;
                    }
                    let k = 4. * rel * samples.cq_curr.abs() * self.dt / change;
                    width = (k + (k * k + remaining * width * width).sqrt()) / remaining;
                }
                return width;
            }
        }
        Value::INFINITY
    }

    /// The step a charge that is read between the points allows: the lesser
    /// of [`Self::limit`] and [`Self::interpolation_limit`].
    #[inline]
    fn storage_limit(
        &self,
        interpolation: Option<(Value, Value)>,
        coefficient: Value,
        samples: ChargeSamples,
    ) -> Option<Value> {
        let limit = self.limit(samples)?;
        Some(limit.min(self.interpolation_limit(interpolation, coefficient, &samples)))
    }
}

/// The least step that the charges of a walk allow, for all of which one
/// square root is taken: at most twice the step they were found at.
pub(super) struct LeastStep<'a> {
    context: &'a NgspiceChargeTruncationContext,
    /// The least [`NgspiceChargeTruncationContext::allowance`].
    allowance: Value,
    /// The least of the steps found otherwise.
    width: Value,
}

impl LeastStep<'_> {
    /// Hold the step to what a charge allows. Returns whether it allows
    /// any.
    #[inline(always)]
    pub(super) fn note(&mut self, samples: ChargeSamples) -> bool {
        let context = self.context;
        let allowance = match &context.ample {
            Some(ample) if context.allows_twice_the_step(ample, &samples) => {
                context.ample_allowance()
            }
            _ => context.allowance(samples),
        };
        if allowance < self.allowance {
            self.allowance = allowance;
        }
        allowance < Value::INFINITY
    }

    /// [`Self::note`] of a charge that is read between the points.
    #[inline(always)]
    fn note_storage(
        &mut self,
        interpolation: Option<(Value, Value)>,
        coefficient: Value,
        samples: ChargeSamples,
    ) {
        if self.note(samples) {
            let width = (self.context).interpolation_limit(interpolation, coefficient, &samples);
            self.width = self.width.min(width);
        }
    }

    /// The step, or none where no charge allowed any.
    #[inline]
    pub(super) fn step(self) -> Option<Value> {
        Some(self.context.step_of(self.allowance)?.min(self.width))
    }
}

impl Engine {
    /// Whether ngspice's device-local CKTterr charge walks own transient
    /// timestep control for this integration front.
    ///
    /// Xyce accepted-solution LTE is deliberately exclusive: OneStep/Gear12
    /// returns only the weighted solution-correction norm, not a second
    /// compact-device charge norm.
    #[inline]
    pub(super) fn uses_ngspice_charge_truncation(lte_estimator: &LteEstimator) -> bool {
        !lte_estimator.uses_accepted_solution_reference()
    }

    #[inline]
    pub(super) fn ngspice_vbic_truncation_factor(method: IntegrationMethod, order: u8) -> Value {
        match order.max(1) {
            1 => 0.5,
            2 => match method {
                IntegrationMethod::Gear2 => 0.222_222_222_2,
                _ => 0.083_333_333_33,
            },
            _ => 0.083_333_333_33,
        }
    }

    #[inline]
    #[cfg(test)]
    pub(super) fn ngspice_charge_truncation_limit(
        samples: ChargeSamples,
        dt: Value,
        prev_dt: Value,
        prev_prev_dt: Value,
        method: IntegrationMethod,
        trap_order: u8,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let ChargeSamples {
            q_curr,
            q_prev,
            q_prev_prev,
            q_prev_prev_prev,
            cq_curr,
            cq_prev,
        } = samples;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        NgspiceChargeTruncationContext::new(
            dt,
            prev_dt,
            prev_prev_dt,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?
        .limit(ChargeSamples {
            q_curr,
            q_prev,
            q_prev_prev,
            q_prev_prev_prev,
            cq_curr,
            cq_prev,
        })
    }

    #[inline]
    pub(super) fn capacitor_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        interpolation: Option<(Value, Value)>,
        step: TruncationStep,
        previous: (Value, Value),
        tolerances: NgspiceTruncationTolerances,
        accepted_states_out: Option<&mut Vec<CapacitorAcceptedState>>,
    ) -> Option<Value> {
        Self::capacitor_charge_truncation_limit(
            circuit,
            candidate_solution,
            interpolation,
            &step.coeff,
            NgspiceChargeTruncationContext::of(step, previous, tolerances).as_ref(),
            accepted_states_out,
        )
    }

    /// [`Self::capacitor_ngspice_truncation_limit`] by the test `truncation`.
    #[inline]
    pub(super) fn capacitor_charge_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        interpolation: Option<(Value, Value)>,
        coeff: &CompanionCoefficients,
        truncation: Option<&NgspiceChargeTruncationContext>,
        mut accepted_states_out: Option<&mut Vec<CapacitorAcceptedState>>,
    ) -> Option<Value> {
        if let Some(states) = accepted_states_out.as_deref_mut() {
            states.clear();
            states.reserve(circuit.capacitors.stamps.len());
        }
        let truncation = truncation?;
        let dt = truncation.dt;
        let mut least = truncation.least();
        let mut accepted_states_complete = true;

        for (idx, cap) in circuit.capacitors.stamps.iter().enumerate() {
            if circuit
                .capacitors
                .value_expressions
                .get(idx)
                .and_then(Option::as_ref)
                .is_some()
            {
                // Solution-dependent capacitors own a charge history that is
                // integrated from C(V) between accepted points. The legacy
                // static C*V truncation walk is not valid for that law; the
                // generic accepted-solution LTE estimator remains active.
                accepted_states_complete = false;
                continue;
            }
            // captrunc.c walks every capacitor's charge; CKTterr's
            // tolerances take magnitudes, so a negative C is walked too.
            let capacitance = circuit.capacitors.capacitances[idx];
            if !capacitance.is_finite() {
                accepted_states_complete = false;
                continue;
            }

            let voltage = Self::differential_voltage(candidate_solution, cap.pp.row, cap.nn.row);
            let q_curr = capacitance * voltage;
            let q_prev = capacitance * circuit.capacitors.v_prev[idx];
            let q_prev_prev = capacitance * circuit.capacitors.v_prev_prev[idx];
            let q_prev_prev_prev = capacitance * circuit.capacitors.v_prev_prev_prev[idx];
            let cq_curr = coeff.capacitor_current(
                capacitance,
                dt,
                voltage,
                circuit.capacitors.v_prev[idx],
                circuit.capacitors.v_prev_prev[idx],
                circuit.capacitors.i_prev[idx],
            ) + circuit.capacitors.prescribed_current(idx, dt, coeff);
            let cq_prev = circuit.capacitors.i_prev[idx];
            if let Some(states) = accepted_states_out.as_deref_mut() {
                let accepted_current =
                    if let Some(branch_ordinal) = circuit.capacitors.ic_branch_indices[idx] {
                        candidate_solution[circuit.num_nodes() + branch_ordinal - 1]
                    } else {
                        cq_curr
                    };
                states.push(CapacitorAcceptedState {
                    voltage,
                    current: accepted_current,
                });
            }
            // One of zero farads has a state like any other, but no charge
            // to hold the step to.
            if capacitance == 0.0 {
                continue;
            }

            least.note_storage(
                interpolation,
                capacitance,
                ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                },
            );
        }

        if !accepted_states_complete && let Some(states) = accepted_states_out {
            states.clear();
        }

        least.step()
    }

    /// Index the stamped K overlays once. A singular inductance matrix
    /// leaves algebraic current modes that a flux walk cannot control.
    pub(super) fn mutual_flux_terms(
        circuit: &crate::circuit::CircuitData,
    ) -> Option<Vec<Vec<(usize, Value)>>> {
        let l = &circuit.inductors;
        if circuit.coupled_inductor_pairs.is_empty()
            || !circuit.multi_winding_transformers.is_empty()
            || !circuit.jiles_atherton_inductors.is_empty()
            || !circuit.xyce_core_groups.is_empty()
        {
            return None;
        }
        let mut winding = vec![None; circuit.num_branches() + 1];
        for (index, &branch) in l.branch_indices.iter().enumerate() {
            if branch == 0 || winding.get_mut(branch)?.replace(index).is_some() {
                return None;
            }
        }
        let mut rows = vec![Vec::new(); l.len()];
        for pair in &circuit.coupled_inductor_pairs {
            let a = (*winding.get(pair.branch1_ordinal)?)?;
            let b = (*winding.get(pair.branch2_ordinal)?)?;
            let m = pair.device.m;
            if !m.is_finite()
                || a == b
                || l.inductances[a] != pair.device.l1
                || l.inductances[b] != pair.device.l2
            {
                return None;
            }
            rows[a].push((b, m));
            rows[b].push((a, m));
        }
        circuit
            .has_positive_definite_mutual_inductance()
            .then_some(rows)
    }

    /// ngspice `INDtrunc`: `CKTterr` on the flux `phi = L*i` with the
    /// inductor voltage as its derivative state, the exact dual of
    /// [`Self::capacitor_ngspice_truncation_limit`] (q = C*v, i = dq/dt).
    /// `CKTterr` measures the derivative-state term against `CKTabstol` and
    /// the state term against `CKTchgtol` whatever their units, so the flux
    /// walk takes the same `current_abstol`/`charge_abstol` the charge walk
    /// does.
    ///
    /// Coupled pairs fold `M*i_other` into each winding's total flux.
    /// Nonlinear magnetic cores and transformers with their own winding
    /// states keep the generic accepted-solution estimator.
    ///
    /// Without this walk every inductor deck fell to the node-voltage
    /// estimator, whose predictor error at a 0 V node hit by a wavefront
    /// (`slope*dt` against vntol) demanded femtosecond steps that ngspice's
    /// charge/flux control never asks for.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn inductor_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        interpolation: Option<(Value, Value)>,
        step: TruncationStep,
        previous: (Value, Value),
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        Self::inductor_flux_truncation_limit(
            circuit,
            candidate_solution,
            interpolation,
            &step.coeff,
            NgspiceChargeTruncationContext::of(step, previous, tolerances).as_ref(),
        )
    }

    /// [`Self::inductor_ngspice_truncation_limit`] by the test `truncation`.
    #[inline]
    pub(super) fn inductor_flux_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        interpolation: Option<(Value, Value)>,
        coeff: &CompanionCoefficients,
        truncation: Option<&NgspiceChargeTruncationContext>,
    ) -> Option<Value> {
        let truncation = truncation?;
        if (!circuit.coupled_inductor_pairs.is_empty()
            && circuit.inductors.mutual_flux_terms.is_empty())
            || !circuit.multi_winding_transformers.is_empty()
            || !circuit.jiles_atherton_inductors.is_empty()
            || !circuit.xyce_core_groups.is_empty()
        {
            return None;
        }
        let dt = truncation.dt;
        let num_nodes = circuit.num_nodes();
        let inductors = &circuit.inductors;
        let mut least = truncation.least();

        for idx in 0..inductors.names.len() {
            // indtrunc.c walks every inductor's flux, negative L included.
            let inductance = inductors.inductances[idx];
            if !inductance.is_finite() || inductance == 0.0 {
                continue;
            }
            let branch = inductors.branch_indices[idx];
            if branch == 0 {
                continue;
            }
            let Some(&i_curr) = candidate_solution.get(num_nodes + branch - 1) else {
                continue;
            };
            let i_prev = inductors.i_prev[idx];
            let i_prev_prev = inductors.i_prev_prev[idx];
            let v_prev = inductors.v_prev[idx];

            let mut q_curr = inductance * i_curr;
            let mut q_prev = inductance * i_prev;
            let mut q_prev_prev = inductance * i_prev_prev;
            let mut q_prev_prev_prev = inductance * inductors.i_prev_prev_prev[idx];
            // Candidate inductor voltage from the companion the step was
            // solved with: v = R_eq*i - V_eq (BE (L/dt)(i-i_n); Trap
            // (2L/dt)(i-i_n)-v_n; BDF2 (L/dt)(1.5i-2i_n+0.5i_{n-1})).
            let req = coeff.inductor_req(inductance, dt);
            let veq = coeff.inductor_veq(inductance, dt, i_prev, i_prev_prev, v_prev);
            let mut cq_curr = req * i_curr - veq;
            let cq_prev = v_prev;
            if let Some(terms) = inductors.mutual_flux_terms.get(idx)
                && !terms.is_empty()
            {
                for &(other, m) in terms {
                    let col = num_nodes + inductors.branch_indices[other] - 1;
                    q_curr += m * candidate_solution.get(col)?;
                    q_prev += m * inductors.i_prev[other];
                    q_prev_prev += m * inductors.i_prev_prev[other];
                    q_prev_prev_prev += m * inductors.i_prev_prev_prev[other];
                }
                // The previous winding voltage already contains every
                // mutual term. Apply it once to the full flux derivative.
                cq_curr = coeff.inductor_req(1.0, dt) * q_curr
                    - coeff.inductor_veq(1.0, dt, q_prev, q_prev_prev, v_prev);
                if ![
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                ]
                .iter()
                .all(|v| v.is_finite())
                {
                    return None;
                }
            }

            least.note_storage(
                interpolation,
                inductance,
                ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                },
            );
        }

        least.step()
    }

    /// Whether the capacitors are enough to share, and every one a fixed
    /// charge law. Mixed or malformed storage stays with
    /// [`Self::capacitor_ngspice_truncation_limit`].
    pub(super) fn shares_capacitor_truncation(circuit: &crate::circuit::CircuitData) -> bool {
        let capacitors = &circuit.capacitors;
        let count = capacitors.stamps.len();
        count > CAPACITORS_PER_BATCH
            && count == capacitors.capacitances.len()
            && count == capacitors.value_expressions.len()
            && count == capacitors.ic_branch_indices.len()
            && capacitors.value_expressions.iter().all(Option::is_none)
            && (capacitors.capacitances.iter()).all(|capacitance| capacitance.is_finite())
    }

    /// [`Self::capacitor_ngspice_truncation_limit`] shared among `team`, for a
    /// circuit that [`Self::shares_capacitor_truncation`]. Every branch runs
    /// the serial walk's arithmetic and the least of finite limits does not
    /// depend on their order, so the result is the same bits.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn shared_capacitor_ngspice_truncation_limit(
        team: &rspice_matrix::SharedTeam,
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        interpolation: Option<(Value, Value)>,
        step: TruncationStep,
        (prev_dt, prev_prev_dt): (Value, Value),
        tolerances: NgspiceTruncationTolerances,
        accepted_states_out: &mut Vec<CapacitorAcceptedState>,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        accepted_states_out.clear();
        if !prev_dt.is_finite() || prev_dt <= 0.0 {
            return None;
        }
        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            prev_dt,
            prev_prev_dt,
            method,
            trap_order,
            tolerances,
        )?;
        accepted_states_out.resize(
            circuit.capacitors.stamps.len(),
            CapacitorAcceptedState::default(),
        );
        let num_nodes = circuit.num_nodes();
        // The circuit also owns devices that no two threads may see; the
        // capacitors' own arrays are all this walk needs of it.
        let capacitors = &circuit.capacitors;
        let stamps = capacitors.stamps.as_slice();
        let capacitances = capacitors.capacitances.as_slice();
        let v_prev = capacitors.v_prev.as_slice();
        let v_prev_prev = capacitors.v_prev_prev.as_slice();
        let v_prev_prev_prev = capacitors.v_prev_prev_prev.as_slice();
        let i_prev = capacitors.i_prev.as_slice();
        let ic_branch_indices = capacitors.ic_branch_indices.as_slice();
        let prescribed = capacitors.prescribed.as_deref();

        let mut batches: Vec<_> = accepted_states_out
            .chunks_mut(CAPACITORS_PER_BATCH)
            .map(|states| (states, None))
            .collect();
        team.lock()
            .for_each_mut(&mut batches, |batch, (states, limit)| {
                let first = batch * CAPACITORS_PER_BATCH;
                for (offset, state) in states.iter_mut().enumerate() {
                    let idx = first + offset;
                    let cap = stamps[idx];
                    let capacitance = capacitances[idx];
                    let voltage =
                        Self::differential_voltage(candidate_solution, cap.pp.row, cap.nn.row);
                    let cq_curr = coeff.capacitor_current(
                        capacitance,
                        dt,
                        voltage,
                        v_prev[idx],
                        v_prev_prev[idx],
                        i_prev[idx],
                    ) + prescribed.map_or(0.0, |prescribed| {
                        prescribed.current(idx, capacitance, dt, &coeff)
                    });
                    *state = CapacitorAcceptedState {
                        voltage,
                        current: ic_branch_indices[idx].map_or(cq_curr, |branch_ordinal| {
                            candidate_solution[num_nodes + branch_ordinal - 1]
                        }),
                    };
                    if capacitance == 0.0 {
                        continue;
                    }
                    let samples = ChargeSamples {
                        q_curr: capacitance * voltage,
                        q_prev: capacitance * v_prev[idx],
                        q_prev_prev: capacitance * v_prev_prev[idx],
                        q_prev_prev_prev: capacitance * v_prev_prev_prev[idx],
                        cq_curr,
                        cq_prev: i_prev[idx],
                    };
                    let branch = truncation.storage_limit(interpolation, capacitance, samples);
                    *limit = Self::min_truncation_limit(*limit, branch);
                }
            });
        (batches.into_iter())
            .fold(None, |limit, batch| {
                Self::min_truncation_limit(limit, batch.1)
            })
            .map(|limit| limit.min(2.0 * dt))
    }

    #[inline]
    pub(super) fn vbic_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        step: TruncationStep,
        history: &BjtTransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        let lte_debug = lte_debug_enabled();
        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        for (idx, bjt) in circuit.bjts.devices.iter().enumerate() {
            if !bjt.uses_vbic_dynamic_charges() || !bjt.mna_promoted() {
                continue;
            }

            // Promoted VBIC: the candidate solution carries the internal node
            // voltages, so the charges evaluate directly at the candidate
            // bias (ngspice VBICtrunc CKTterr over the charge states).
            let (branches, _, _) = bjt.mna_charge_state_at_solution(candidate_solution);

            for (branch_idx, branch) in branches
                .iter()
                .enumerate()
                .take(BJT_VBIC_TRUNCATION_BRANCH_COUNT)
            {
                let q_curr = branch.charge;
                let q_prev = history.charge_q_prev[idx][branch_idx];
                let q_prev_prev = history.charge_q_prev_prev[idx][branch_idx];
                let q_prev_prev_prev = history.charge_q_prev_prev_prev[idx][branch_idx];
                let cq_prev = history.charge_cq_prev[idx][branch_idx];
                let cq_curr = Self::jfet_companion_ccap(
                    &coeff,
                    dt,
                    q_curr,
                    BranchChargeHistory {
                        q_prev,
                        q_prev_prev,
                        cq_prev,
                    },
                );

                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                if branch_limit < dt && lte_debug {
                    log::warn!(
                        "BJT LTE bind: dev={idx} branch={branch_idx} q=[{q_curr:.6e},{q_prev:.6e},{q_prev_prev:.6e},{q_prev_prev_prev:.6e}] cq=[{cq_curr:.4e},{cq_prev:.4e}] dts=[{:.4e},{:.4e},{:.4e}] limit={branch_limit:.4e}",
                        dt,
                        history.accepted_dt_prev,
                        history.accepted_dt_prev_prev,
                    );
                }
                found_branch = true;
                limit = limit.min(branch_limit);
            }
        }

        found_branch.then_some(limit)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn legacy_bjt_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        time: Value,
        step: TruncationStep,
        history: &BjtTransientHistory,
        vbic_snapshot_cache: &[Option<BjtChargeSnapshot>],
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        let lte_debug = lte_debug_enabled();
        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        for (idx, bjt) in circuit.bjts.devices.iter().enumerate() {
            if bjt.uses_vbic_dynamic_charges() {
                continue;
            }

            let charges = if bjt.mna_promoted() {
                let (branches, _, _) = bjt.mna_charge_state_at_solution(candidate_solution);
                [
                    branches[BJT_QBE_BRANCH_INDEX].charge,
                    branches[BJT_QBC_BRANCH_INDEX].charge,
                    branches[BJT_QBCP_BRANCH_INDEX].charge,
                ]
            } else {
                let vc = Self::node_voltage(candidate_solution, bjt.node_collector);
                let vb = Self::node_voltage(candidate_solution, bjt.node_base);
                let ve = Self::node_voltage(candidate_solution, bjt.node_emitter);
                let vs = Self::node_voltage(candidate_solution, bjt.node_substrate);
                let candidate_external = [vc, vb, ve, vs];
                // A failed snapshot resolution is not a benign absence of charge:
                // the charge state genuinely cannot be formed at this bias, so
                // falling back to the generic estimator is the correct answer.
                let snapshot = Self::resolve_legacy_bjt_transient_snapshot(
                    bjt,
                    candidate_external,
                    BjtChargeStep {
                        phase: history.trial(idx, time),
                        coeff: &coeff,
                        dt,
                        q_prev: &history.charge_q_prev[idx],
                        q_prev_prev: &history.charge_q_prev_prev[idx],
                        cq_prev: &history.charge_cq_prev[idx],
                    },
                    BjtPredictorHistory {
                        internal_prev: history.dynamic_internal_prev.get(idx),
                        linear_prev: history.dynamic_linear_prev.get(idx),
                        linear_prev_prev: history.dynamic_linear_prev_prev.get(idx),
                        previous_dt: history.accepted_dt_prev,
                    },
                    vbic_snapshot_cache.get(idx).copied().flatten(),
                )?;

                // Take the charge from the model, not from the snapshot's branch
                // topology. A legacy charge branch is only given terminals once its
                // capacitance is positive, so reading `branch.charge` would skip a
                // chargeless instance entirely; the accepted step commits the model
                // charge for these branches whatever their topology, and BJTtrunc
                // runs CKTterr on every one of them without inspecting the
                // capacitance. Deriving them here exactly as the commit path does
                // keeps the walk on the stream the commit wrote.
                let (legacy_vbe, legacy_vbc, legacy_vbx, legacy_vcs) =
                    Self::legacy_bjt_charge_branch_voltages_with_vbx(&snapshot);
                let legacy_charges = bjt.legacy_transient_charge_state_with_vbx(
                    legacy_vbe, legacy_vbc, legacy_vbx, legacy_vcs,
                );

                [legacy_charges.qbe, legacy_charges.qbc, legacy_charges.qcs]
            };

            // Match ngspice's legacy BJT CKTterr coverage: qbe, qbc, qsub,
            // and true qbcx only when an internal collector-resistance branch
            // exists. Branch 3 is the XCJC external split charge in the
            // legacy backend, so it is integrated but not used as a separate
            // truncation limiter.
            for (branch_idx, q_curr) in [
                (BJT_QBE_BRANCH_INDEX, charges[0]),
                (BJT_QBC_BRANCH_INDEX, charges[1]),
                (BJT_QBCP_BRANCH_INDEX, charges[2]),
            ] {
                if !q_curr.is_finite() {
                    continue;
                }
                let q_prev = history.charge_q_prev[idx][branch_idx];
                let q_prev_prev = history.charge_q_prev_prev[idx][branch_idx];
                let q_prev_prev_prev = history.charge_q_prev_prev_prev[idx][branch_idx];
                let cq_prev = history.charge_cq_prev[idx][branch_idx];
                let cq_curr = Self::jfet_companion_ccap(
                    &coeff,
                    dt,
                    q_curr,
                    BranchChargeHistory {
                        q_prev,
                        q_prev_prev,
                        cq_prev,
                    },
                );

                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                if branch_limit < dt && lte_debug {
                    log::warn!(
                        "legacy BJT LTE bind: dev={idx} branch={branch_idx} q=[{q_curr:.6e},{q_prev:.6e},{q_prev_prev:.6e},{q_prev_prev_prev:.6e}] cq=[{cq_curr:.4e},{cq_prev:.4e}] dts=[{:.4e},{:.4e},{:.4e}] limit={branch_limit:.4e}",
                        dt,
                        history.accepted_dt_prev,
                        history.accepted_dt_prev_prev,
                    );
                }
                found_branch = true;
                limit = limit.min(branch_limit);
            }
        }

        found_branch.then_some(limit)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn bjt_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        time: Value,
        step: TruncationStep,
        history: &BjtTransientHistory,
        vbic_snapshot_cache: &[Option<BjtChargeSnapshot>],
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let dt = step.dt;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        if let Some(vbic_limit) = Self::vbic_ngspice_truncation_limit(
            circuit,
            candidate_solution,
            step,
            history,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        ) {
            limit = limit.min(vbic_limit);
            found_branch = true;
        }

        if let Some(legacy_limit) = Self::legacy_bjt_ngspice_truncation_limit(
            circuit,
            candidate_solution,
            time,
            step,
            history,
            vbic_snapshot_cache,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        ) {
            limit = limit.min(legacy_limit);
            found_branch = true;
        }

        found_branch.then_some(limit)
    }

    #[inline]
    pub(super) fn jfet_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        step: TruncationStep,
        history: &JfetTransientHistory,
        suppress_gate_charge: bool,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        if history.accepted_dt_prev <= 0.0 || !history.accepted_dt_prev.is_finite() {
            return None;
        }

        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        for (idx, jfet) in circuit.jfets.iter().enumerate() {
            let (vgs_eval, vgd_eval) = Self::jfet_branch_voltages(jfet, candidate_solution);
            let (vgs_charge, vgd_charge) =
                Self::jfet_charge_branch_voltages(jfet, candidate_solution);
            let jfet2_charge = jfet.analytic_gate_charge_state(
                vgs_eval,
                vgd_eval,
                jfet.analysis_temperature(),
                Some((
                    history.vgs_prev[idx],
                    history.vgd_prev[idx],
                    history.qgs_prev[idx],
                    history.qgd_prev[idx],
                )),
            );
            let (cgs, cgd) = jfet2_charge
                .map(|charge| (charge.cgs, charge.cgd))
                .unwrap_or_else(|| {
                    jfet.transient_capacitances(vgs_eval, vgd_eval, jfet.analysis_temperature())
                });
            let cds = jfet.transient_drain_source_capacitance();

            for (
                is_gate_charge,
                capacitance,
                voltage,
                voltage_prev,
                q_curr_exact,
                q_prev,
                q_prev_prev,
                q_prev_prev_prev,
                cq_prev,
            ) in [
                (
                    true,
                    cgs,
                    vgs_charge,
                    history.vgs_prev[idx],
                    jfet2_charge.map(|charge| charge.qgs),
                    history.qgs_prev[idx],
                    history.qgs_prev_prev[idx],
                    history.qgs_prev_prev_prev[idx],
                    history.cqgs_prev[idx],
                ),
                (
                    true,
                    cgd,
                    vgd_charge,
                    history.vgd_prev[idx],
                    jfet2_charge.map(|charge| charge.qgd),
                    history.qgd_prev[idx],
                    history.qgd_prev_prev[idx],
                    history.qgd_prev_prev_prev[idx],
                    history.cqgd_prev[idx],
                ),
                (
                    false,
                    cds,
                    vgs_charge - vgd_charge,
                    history.vds_prev[idx],
                    None,
                    history.qds_prev[idx],
                    history.qds_prev_prev[idx],
                    history.qds_prev_prev_prev[idx],
                    history.cqds_prev[idx],
                ),
            ] {
                // Gate-charge suppression is a separate contract: it removes the
                // gate branches from the companion stamp, so their CKTterr
                // stream does not exist to be walked. A suppressed JFET whose
                // CDS is zero therefore still reports nothing and the deck keeps
                // the generic estimator — the same treatment MOSFETs get, since
                // `mosfet_truncation_limit` is not computed at all under
                // suppression.
                if suppress_gate_charge && is_gate_charge {
                    continue;
                }

                if !capacitance.is_finite() || capacitance < 0.0 {
                    continue;
                }
                // JFETtrunc/JFET2trunc run CKTterr on qgs/qgd without inspecting
                // the capacitance, and at zero capacitance the companion helpers
                // reproduce the charge the accepted step commits for that branch.
                // A chargeless branch therefore walks its own history and
                // reports an unconstraining limit; only a negative or
                // non-finite capacitance stays skipped.

                let (_geq, _ieq, q_curr, cq_curr) = if let Some(q_exact) = q_curr_exact {
                    nonlinear_charge_companion_terms(
                        &coeff,
                        dt,
                        capacitance,
                        voltage,
                        q_exact,
                        BranchChargeHistory {
                            q_prev,
                            q_prev_prev,
                            cq_prev,
                        },
                    )
                } else {
                    Self::jfet_companion_terms(
                        &coeff,
                        dt,
                        capacitance,
                        voltage,
                        voltage_prev,
                        BranchChargeHistory {
                            q_prev,
                            q_prev_prev,
                            cq_prev,
                        },
                    )
                };
                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                found_branch = true;
                limit = limit.min(branch_limit);
            }
        }

        found_branch.then_some(limit)
    }

    /// ngspice `DIOtrunc` (CKTterr on the `DIOcapCharge` state): the diode
    /// junction depletion+diffusion charge drives the timestep through the
    /// same divided-difference truncation law as the other junction devices.
    #[inline]
    pub(super) fn diode_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        step: TruncationStep,
        history: &DiodeTransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let charges = circuit
            .diodes
            .devices
            .iter()
            .enumerate()
            .map(|(idx, diode)| {
                let vd = Self::differential_voltage(
                    candidate_solution,
                    diode.node_anode,
                    diode.node_cathode,
                );
                let (charge, _) = diode.junction_charge_and_capacitance(vd);
                let current =
                    integrated_charge_current(&step.coeff, step.dt, charge, history.branch(idx));
                (charge, current)
            });
        let widths = (history.accepted_dt_prev, history.accepted_dt_prev_prev);
        let truncation = NgspiceChargeTruncationContext::of(step, widths, tolerances)?;
        Self::diode_charge_truncation_limit(charges, history, &truncation)
    }

    /// [`Self::diode_ngspice_truncation_limit`] of the diodes' charges at the
    /// candidate and their rates over the step.
    #[inline]
    pub(super) fn diode_charge_truncation_limit(
        charges: impl Iterator<Item = (Value, Value)>,
        history: &DiodeTransientHistory,
        truncation: &NgspiceChargeTruncationContext,
    ) -> Option<Value> {
        let mut least = truncation.least();

        // A zero-charge diode (CJO=0, TT=0) is not skipped: DIOtrunc runs
        // CKTterr on its (identically zero) charge state, which yields an
        // unconstraining limit. That is what lets a deck of chargeless
        // diodes plus capacitors/inductors be stepped by its charge and
        // flux walks alone, as ngspice steps it, instead of falling to the
        // node-voltage estimator because the diodes "reported nothing".
        for (idx, (q_curr, cq_curr)) in charges.enumerate() {
            least.note(ChargeSamples {
                q_curr,
                q_prev: history.qd_prev[idx],
                q_prev_prev: history.qd_prev_prev[idx],
                q_prev_prev_prev: history.qd_prev_prev_prev[idx],
                cq_curr,
                cq_prev: history.cqd_prev[idx],
            });
        }

        least.step()
    }

    #[inline]
    pub(super) fn mosfet_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        step: TruncationStep,
        history: &MosfetTransientHistory,
        tolerances: NgspiceTruncationTolerances,
        mut caps: Option<&mut Vec<MeyerCapacitanceTriple>>,
    ) -> Option<Value> {
        // The accepted history takes the capacitances of this walk.
        if let Some(caps) = caps.as_deref_mut() {
            caps.clear();
            caps.reserve(circuit.mosfets.devices.len());
        }
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        if history.accepted_dt_prev <= 0.0 || !history.accepted_dt_prev.is_finite() {
            return None;
        }
        let lte_debug = lte_debug_enabled();

        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        for (idx, mos) in circuit.mosfets.devices.iter().enumerate() {
            if mos.uses_legacy_bsim() {
                let (vgs_eval, vds_eval, vbs_eval) =
                    mos.eval_branch_voltages_at(candidate_solution);
                let charge = mos
                    .legacy_gate_charge_at(vgs_eval, vds_eval, vbs_eval)
                    .expect("legacy BSIM charge");
                if let Some(caps) = caps.as_deref_mut() {
                    caps.push((0.0, 0.0, 0.0));
                }
                let (qbs, _) = mos.body_source_junction_charge_and_capacitance_at(vbs_eval);
                let (qbd, _) =
                    mos.body_drain_junction_charge_and_capacitance_at(vds_eval, vbs_eval);
                let q = [
                    charge.charges[0],
                    charge.charges[1],
                    charge.charges[2],
                    qbs,
                    qbd,
                ];
                let q_prev = [
                    history.qgs_prev[idx],
                    history.qgd_prev[idx],
                    history.qgb_prev[idx],
                    history.qbs_prev[idx],
                    history.qbd_prev[idx],
                ];
                let q_prev_prev = [
                    history.qgs_prev_prev[idx],
                    history.qgd_prev_prev[idx],
                    history.qgb_prev_prev[idx],
                    history.qbs_prev_prev[idx],
                    history.qbd_prev_prev[idx],
                ];
                let q_prev_prev_prev = [
                    history.qgs_prev_prev_prev[idx],
                    history.qgd_prev_prev_prev[idx],
                    history.qgb_prev_prev_prev[idx],
                    history.qbs_prev_prev_prev[idx],
                    history.qbd_prev_prev_prev[idx],
                ];
                let cq_prev = [
                    history.cqgs_prev[idx],
                    history.cqgd_prev[idx],
                    history.cqgb_prev[idx],
                    history.cqbs_prev[idx],
                    history.cqbd_prev[idx],
                ];
                let cq = std::array::from_fn(|branch| {
                    Self::jfet_companion_ccap(
                        &coeff,
                        dt,
                        q[branch],
                        BranchChargeHistory {
                            q_prev: q_prev[branch],
                            q_prev_prev: q_prev_prev[branch],
                            cq_prev: cq_prev[branch],
                        },
                    )
                });
                // Gate flows are physical, whereas body junction histories use
                // polarity-normalized diode charge. Include all four terminals
                // so neither charge partition nor a tied bulk hides an error.
                let terminals = |[qgs, qgd, qgb, qbs, qbd]: [Value; 5]| {
                    let p = mos.polarity();
                    [
                        qgs + qgd + qgb,
                        -qgd - p * qbd,
                        -qgs - p * qbs,
                        -qgb + p * (qbs + qbd),
                    ]
                };
                let [q, qp, qpp, qppp, cq, cqp] =
                    [q, q_prev, q_prev_prev, q_prev_prev_prev, cq, cq_prev].map(terminals);
                for terminal in 0..4 {
                    if let Some(terminal_limit) = truncation.limit(ChargeSamples {
                        q_curr: q[terminal],
                        q_prev: qp[terminal],
                        q_prev_prev: qpp[terminal],
                        q_prev_prev_prev: qppp[terminal],
                        cq_curr: cq[terminal],
                        cq_prev: cqp[terminal],
                    }) {
                        found_branch = true;
                        limit = limit.min(terminal_limit);
                    }
                }
                continue;
            }
            let (vgs_eval, vds_eval, vbs_eval) = mos.eval_branch_voltages_at(candidate_solution);
            let (cgs_half, cgd_half, cgb_half) =
                mos.transient_capacitance_halves_at(vgs_eval, vds_eval, vbs_eval);
            if let Some(caps) = caps.as_deref_mut() {
                caps.push((cgs_half, cgd_half, cgb_half));
            }
            let (vgs, vgd, vgb) = mos.gate_charge_branch_voltages_at(candidate_solution);
            let (cgs_ov, cgd_ov, cgb_ov) = mos.overlap_capacitances();

            for (
                _branch,
                capacitance,
                voltage,
                voltage_prev,
                q_prev,
                q_prev_prev,
                q_prev_prev_prev,
                cq_prev,
            ) in [
                (
                    "qgs",
                    cgs_half + history.capgs_prev_half[idx] + cgs_ov,
                    vgs,
                    history.vgs_prev[idx],
                    history.qgs_prev[idx],
                    history.qgs_prev_prev[idx],
                    history.qgs_prev_prev_prev[idx],
                    history.cqgs_prev[idx],
                ),
                (
                    "qgd",
                    cgd_half + history.capgd_prev_half[idx] + cgd_ov,
                    vgd,
                    history.vgd_prev[idx],
                    history.qgd_prev[idx],
                    history.qgd_prev_prev[idx],
                    history.qgd_prev_prev_prev[idx],
                    history.cqgd_prev[idx],
                ),
                (
                    "qgb",
                    cgb_half + history.capgb_prev_half[idx] + cgb_ov,
                    vgb,
                    history.vgb_prev[idx],
                    history.qgb_prev[idx],
                    history.qgb_prev_prev[idx],
                    history.qgb_prev_prev_prev[idx],
                    history.cqgb_prev[idx],
                ),
            ] {
                if !capacitance.is_finite() || capacitance < 0.0 {
                    continue;
                }
                // A zero-capacitance gate branch is still walked. The rule is
                // family-wide, not per level: every classic-MOS `DEVtrunc` entry
                // point hands qgs/qgd/qgb to CKTterr without inspecting the
                // branch capacitance, so a level that leaves its oxide and
                // overlap terms at zero still owns a charge stream to reduce. At
                // zero capacitance `jfet_companion_terms` returns the same
                // `(0, 0, q_prev, 0)` the accepted step commits for that branch,
                // so the walk reads exactly the stream the commit wrote and
                // reports an unconstraining limit. A negative or non-finite
                // capacitance is a malformed model rather than a zero state, and
                // stays skipped.

                let (_geq, _ieq, q_curr, cq_curr) = Self::jfet_companion_terms(
                    &coeff,
                    dt,
                    capacitance,
                    voltage,
                    voltage_prev,
                    BranchChargeHistory {
                        q_prev,
                        q_prev_prev,
                        cq_prev,
                    },
                );
                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                if branch_limit < dt && lte_debug {
                    log::warn!(
                        "MOS LTE bind: dev={idx} branch={_branch} cap={capacitance:.4e} v=[{voltage:.4e},{voltage_prev:.4e}] q=[{q_curr:.6e},{q_prev:.6e},{q_prev_prev:.6e},{q_prev_prev_prev:.6e}] cq=[{cq_curr:.4e},{cq_prev:.4e}] dts=[{:.4e},{:.4e},{:.4e}] limit={branch_limit:.4e}",
                        dt,
                        history.accepted_dt_prev,
                        history.accepted_dt_prev_prev,
                    );
                }
                found_branch = true;
                limit = limit.min(branch_limit);
            }
        }

        found_branch.then_some(limit)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn vdmos_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        step: TruncationStep,
        history: &VdmosTransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        if history.accepted_dt_prev <= 0.0 || !history.accepted_dt_prev.is_finite() {
            return None;
        }

        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        for (idx, vdmos) in circuit.vdmoses.devices.iter().enumerate() {
            let (vgs, vgd, vgb, vds) =
                vdmos.transient_charge_branch_voltages_at(candidate_solution);
            let vd1 = vdmos.d1_charge_branch_voltage_at(candidate_solution);
            let (vbs, vbd) = vdmos.body_charge_branch_voltages_at(candidate_solution);
            let (cgs, cgd, cgb, cds) =
                Self::vdmos_step_capacitances(vdmos, history, idx, [vgs, vgd, vbs, vds]);
            let (qbs, cbs) = vdmos.body_source_transient_charge_and_capacitance_at(vbs);
            let (qbd, cbd) = vdmos.body_drain_transient_charge_and_capacitance_at(vbd);
            let (qd1, cd1) = vdmos.d1_charge_and_capacitance_at(vd1);

            for (
                (capacitance, charge),
                voltage,
                voltage_prev,
                q_prev,
                q_prev_prev,
                q_prev_prev_prev,
                cq_prev,
            ) in [
                (
                    (cgs, None),
                    vgs,
                    history.vgs_prev[idx],
                    history.qgs_prev[idx],
                    history.qgs_prev_prev[idx],
                    history.qgs_prev_prev_prev[idx],
                    history.cqgs_prev[idx],
                ),
                (
                    (cgd, vdmos.gate_drain_charge_at(vgd)),
                    vgd,
                    history.vgd_prev[idx],
                    history.qgd_prev[idx],
                    history.qgd_prev_prev[idx],
                    history.qgd_prev_prev_prev[idx],
                    history.cqgd_prev[idx],
                ),
                (
                    (cgb, None),
                    vgb,
                    history.vgb_prev[idx],
                    history.qgb_prev[idx],
                    history.qgb_prev_prev[idx],
                    history.qgb_prev_prev_prev[idx],
                    history.cqgb_prev[idx],
                ),
                (
                    (cds, None),
                    vds,
                    history.vds_prev[idx],
                    history.qds_prev[idx],
                    history.qds_prev_prev[idx],
                    history.qds_prev_prev_prev[idx],
                    history.cqds_prev[idx],
                ),
            ] {
                if !capacitance.is_finite() || capacitance < 0.0 {
                    continue;
                }
                // VDMOStrunc runs CKTterr on every gate branch and on the body
                // diode charge whatever their capacitance, and the accepted step
                // advances every VDMOS branch unconditionally. At zero
                // capacitance `jfet_companion_terms` reproduces the committed
                // `q_prev`, so a chargeless branch walks its own history and
                // reports an unconstraining limit instead of reporting nothing.
                // The gate-drain branch walks the exact charge the step commits.

                let (_geq, _ieq, q_curr, cq_curr) = Self::charge_or_capacitance_companion_terms(
                    &coeff,
                    dt,
                    capacitance,
                    (voltage, voltage_prev),
                    charge,
                    BranchChargeHistory {
                        q_prev,
                        q_prev_prev,
                        cq_prev,
                    },
                );
                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                found_branch = true;
                limit = limit.min(branch_limit);
            }

            for (
                capacitance,
                voltage,
                q_curr_exact,
                q_prev,
                q_prev_prev,
                q_prev_prev_prev,
                cq_prev,
            ) in [
                (
                    cbs,
                    vbs,
                    qbs,
                    history.qbs_prev[idx],
                    history.qbs_prev_prev[idx],
                    history.qbs_prev_prev_prev[idx],
                    history.cqbs_prev[idx],
                ),
                (
                    cbd,
                    vbd,
                    qbd,
                    history.qbd_prev[idx],
                    history.qbd_prev_prev[idx],
                    history.qbd_prev_prev_prev[idx],
                    history.cqbd_prev[idx],
                ),
                (
                    cd1,
                    vd1,
                    qd1,
                    history.qd1_prev[idx],
                    history.qd1_prev_prev[idx],
                    history.qd1_prev_prev_prev[idx],
                    history.cqd1_prev[idx],
                ),
            ] {
                if !capacitance.is_finite() || capacitance < 0.0 {
                    continue;
                }
                // Same rule for the junction branches; at zero capacitance
                // `nonlinear_charge_companion_terms` returns the exact
                // `q_curr_exact` the commit path stores.

                let (_geq, _ieq, q_curr, cq_curr) = nonlinear_charge_companion_terms(
                    &coeff,
                    dt,
                    capacitance,
                    voltage,
                    q_curr_exact,
                    BranchChargeHistory {
                        q_prev,
                        q_prev_prev,
                        cq_prev,
                    },
                );
                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                found_branch = true;
                limit = limit.min(branch_limit);
            }
        }

        found_branch.then_some(limit)
    }

    /// LTE truncation limit for the BSIMSOI (level 56) charge states.
    ///
    /// Mirrors [`Self::mosfet_ngspice_truncation_limit`] but over the three
    /// B3SOI states that ngspice's `B3SOIDDtrunc` feeds to `CKTterr`: `qb`,
    /// `qg`, and `qd`. `qe` and DD's thermal `qth` are still integrated by the
    /// transient companion/history path, but they do not independently reduce
    /// the accepted timestep. Returns the tightest per-charge step bound, or
    /// `None` when no SOI charge is active.
    pub(super) fn b3soi_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        step: TruncationStep,
        history: &B3SoiTransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        if history.accepted_dt_prev <= 0.0 || !history.accepted_dt_prev.is_finite() {
            return None;
        }
        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        // The history is indexed DD devices first, then FD, then PD,
        // matching the companion stamp/commit walks.
        let mut device_charges: Vec<Option<(Value, Value, Value)>> = Vec::with_capacity(
            circuit.b3soi.devices.len()
                + circuit.b3soi_fd.devices.len()
                + circuit.b3soi_pd.devices.len(),
        );
        for dev in &circuit.b3soi.devices {
            if dev.charges_suppressed() {
                device_charges.push(None);
                continue;
            }
            let c = dev.charge_at(candidate_solution);
            device_charges.push(Some((c.qg, c.qb, c.qd)));
        }
        for dev in &circuit.b3soi_fd.devices {
            if dev.charges_suppressed() {
                device_charges.push(None);
                continue;
            }
            let c = dev.charge_at(candidate_solution);
            device_charges.push(Some((c.qg, c.qb, c.qd)));
        }
        for dev in &circuit.b3soi_pd.devices {
            if dev.charges_suppressed() {
                device_charges.push(None);
                continue;
            }
            let c = dev.charge_at(candidate_solution);
            device_charges.push(Some((c.qg, c.qb, c.qd)));
        }

        for (idx, charges) in device_charges.into_iter().enumerate() {
            let Some((qg, qb, qd)) = charges else {
                continue;
            };
            for (q_curr, q_prev, q_prev_prev, q_prev_prev_prev, cq_prev) in [
                (
                    qb,
                    history.qb_prev[idx],
                    history.qb_prev_prev[idx],
                    history.qb_prev_prev_prev[idx],
                    history.cqb_prev[idx],
                ),
                (
                    qg,
                    history.qg_prev[idx],
                    history.qg_prev_prev[idx],
                    history.qg_prev_prev_prev[idx],
                    history.cqg_prev[idx],
                ),
                (
                    qd,
                    history.qd_prev[idx],
                    history.qd_prev_prev[idx],
                    history.qd_prev_prev_prev[idx],
                    history.cqd_prev[idx],
                ),
            ] {
                // Integrated charge current at the candidate point.
                let cq_curr = Self::jfet_companion_ccap(
                    &coeff,
                    dt,
                    q_curr,
                    BranchChargeHistory {
                        q_prev,
                        q_prev_prev,
                        cq_prev,
                    },
                );
                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                found_branch = true;
                limit = limit.min(branch_limit);
            }
        }

        found_branch.then_some(limit)
    }

    /// LTE truncation limit for the BSIM3v3.3 (level 8/49) charge states.
    ///
    /// Mirrors [`Self::b3soi_ngspice_truncation_limit`] over the three
    /// composite BSIM3 node charges (`qg`/`qb`/`qd`, junction depletion
    /// charges folded in) — exactly the states `b3trunc.c` feeds `CKTterr`.
    /// Returns the tightest per-charge step bound, or `None` when no charge
    /// is active.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn bsim3_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        step: TruncationStep,
        history: &Bsim3TransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        if history.accepted_dt_prev <= 0.0 || !history.accepted_dt_prev.is_finite() {
            return None;
        }
        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        for (idx, dev) in circuit.bsim3v3.devices.iter().enumerate() {
            let (c, _mode) = dev.charge_at(candidate_solution);
            for (q_curr, q_prev, q_prev_prev, q_prev_prev_prev, cq_prev) in [
                (
                    c.qg_state(),
                    history.qg_prev[idx],
                    history.qg_prev_prev[idx],
                    history.qg_prev_prev_prev[idx],
                    history.cqg_prev[idx],
                ),
                (
                    c.qb_state(),
                    history.qb_prev[idx],
                    history.qb_prev_prev[idx],
                    history.qb_prev_prev_prev[idx],
                    history.cqb_prev[idx],
                ),
                (
                    c.qd_state(),
                    history.qd_prev[idx],
                    history.qd_prev_prev[idx],
                    history.qd_prev_prev_prev[idx],
                    history.cqd_prev[idx],
                ),
            ] {
                // Integrated charge current at the candidate point.
                let cq_curr = Self::jfet_companion_ccap(
                    &coeff,
                    dt,
                    q_curr,
                    BranchChargeHistory {
                        q_prev,
                        q_prev_prev,
                        cq_prev,
                    },
                );
                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                found_branch = true;
                limit = limit.min(branch_limit);
            }
        }

        found_branch.then_some(limit)
    }

    /// LTE truncation limit for the BSIM4 v4.8 (level 14/54) charge states.
    ///
    /// Mirrors [`Self::bsim3_ngspice_truncation_limit`] over BSIM4
    /// `qg`/`qb`/`qd`; when `rbodyMod > 0`, `qb` is the intrinsic bulk charge
    /// and ngspice also runs `CKTterr` for separate `qbs`/`qbd` junction
    /// states (b4trunc.c). Returns the tightest per-charge step bound, or
    /// `None` when no charge is active.
    ///
    /// The charges are those of `load` where its last evaluation was of the
    /// candidate.
    pub(super) fn bsim4_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        load: Option<&mut Bsim4TransientLoad>,
        candidate_solution: &[Value],
        step: TruncationStep,
        history: &Bsim4TransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let truncation = Self::bsim4_truncation_context(step, history, tolerances)?;
        if let Some(load) = load
            && let Some(limit) =
                load.truncation_limit(candidate_solution, step, history, &truncation)
        {
            return limit;
        }
        (circuit.bsim4v8.devices.iter().enumerate())
            .filter_map(|(idx, dev)| {
                let (c, _mode) = dev.charge_at(candidate_solution);
                let (qg, _qgmid, qb, qd, _qbs, _qbd) = if dev.uses_trnqs() {
                    dev.trnqs_state_charges(&c, candidate_solution)
                } else {
                    (
                        c.qg_state(),
                        c.qgmid_state(),
                        c.qb_state_for_rbody(dev.rbody_enabled()),
                        c.qd_state(),
                        c.qbs,
                        c.qbd,
                    )
                };
                let qcdump = if dev.uses_trnqs() {
                    dev.trnqs_qcdump_state(candidate_solution)
                } else {
                    0.0
                };
                let charges = [qg, c.qgmid_state(), qb, qd, c.qbs, c.qbd, c.qchqs, qcdump];
                let tested = Self::bsim4_tested_charges(dev);
                Self::bsim4_charge_limit(tested, idx, &charges, step, history, &truncation)
            })
            .min_by(Value::total_cmp)
            .map(|limit| limit.min(2.0 * step.dt))
    }

    /// The timestep and tolerance geometry every BSIM4 charge is judged with.
    /// None before the history holds an accepted step.
    pub(super) fn bsim4_truncation_context(
        step: TruncationStep,
        history: &Bsim4TransientHistory,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<NgspiceChargeTruncationContext> {
        if history.accepted_dt_prev <= 0.0 || !history.accepted_dt_prev.is_finite() {
            return None;
        }
        NgspiceChargeTruncationContext::new(
            step.dt,
            history.accepted_dt_prev,
            history.accepted_dt_prev_prev,
            step.method,
            step.trap_order,
            tolerances,
        )
    }

    /// Which of a BSIM4 device's charge states, in [`Bsim4ChargeState`]
    /// order, ngspice's `CKTterr` tests (b4trunc.c).
    pub(super) fn bsim4_tested_charges(dev: &crate::device::Bsim4v8Device) -> [bool; 8] {
        let middle_gate = dev.core.model.rgate_mod == 3;
        let rbody = dev.rbody_enabled();
        [
            true,
            middle_gate,
            true,
            true,
            rbody,
            rbody,
            false,
            dev.uses_trnqs(),
        ]
    }

    /// The tightest step bound over the `tested` charge states of one BSIM4
    /// device, whose charges at the candidate are `charges`.
    pub(super) fn bsim4_charge_limit(
        tested: [bool; 8],
        idx: usize,
        charges: &[Value; 8],
        step: TruncationStep,
        history: &Bsim4TransientHistory,
        truncation: &NgspiceChargeTruncationContext,
    ) -> Option<Value> {
        let mut limit: Option<Value> = None;
        for ((&q_curr, [prev, prev_prev, oldest, current]), tested) in
            charges.iter().zip(history.states()).zip(tested)
        {
            if !tested {
                continue;
            }
            let (q_prev, q_prev_prev, cq_prev) = (prev[idx], prev_prev[idx], current[idx]);
            // Integrated charge current at the candidate point.
            let cq_curr = Self::jfet_companion_ccap(
                &step.coeff,
                step.dt,
                q_curr,
                BranchChargeHistory {
                    q_prev,
                    q_prev_prev,
                    cq_prev,
                },
            );
            let branch_limit = truncation.limit(ChargeSamples {
                q_curr,
                q_prev,
                q_prev_prev,
                q_prev_prev_prev: oldest[idx],
                cq_curr,
                cq_prev,
            });
            if let Some(branch_limit) = branch_limit {
                limit = Some(limit.map_or(branch_limit, |limit| limit.min(branch_limit)));
            }
        }
        limit
    }

    /// Hold the step to the local truncation error of every generated
    /// Verilog-A instance's own dynamic charge.
    ///
    /// A generated model's `ddt` operands are its charges and fluxes, whatever
    /// the model calls them, so this is the same divided-difference walk the
    /// native families run — over the operands the compiled module declares
    /// rather than over a fixed per-family charge vector. That is what keeps it
    /// one implementation for all 43 models: nothing here knows which model it
    /// is looking at, only that the module reserved a `ddt` slot, which is the
    /// module's own statement that the quantity is a state.
    ///
    /// Which implementation serves a card is a build decision. A build carrying
    /// the generated catalog routes cards the native evaluators would otherwise
    /// take, and without this those instances' charges would sit outside
    /// timestep control entirely — the same deck accepting steps its own
    /// accuracy does not support on one build and not the other.
    #[cfg(feature = "veriloga-builtins-base")]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn generated_veriloga_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        step: TruncationStep,
        accepted_dt_prev: Value,
        accepted_dt_prev_prev: Value,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        if accepted_dt_prev <= 0.0 || !accepted_dt_prev.is_finite() {
            return None;
        }
        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            accepted_dt_prev,
            accepted_dt_prev_prev,
            method,
            trap_order,
            NgspiceTruncationTolerances {
                reltol,
                current_abstol,
                charge_abstol,
                trtol,
            },
        )?;
        let num_nodes = circuit.num_nodes();
        let simparams = circuit.generated_simulation_parameters;
        let mut limit = 2.0 * dt;
        let mut found_branch = false;

        for device in circuit.generated_veriloga_devices().iter() {
            let Some(charges) = device.dynamic_charges_at(candidate_solution, num_nodes, simparams)
            else {
                continue;
            };
            for row in 0..charges.current.len() {
                let q_curr = charges.current[row];
                let q_prev = charges.previous[row];
                let q_prev_prev = charges.older[row];
                let q_prev_prev_prev = charges.third_back[row];
                let cq_prev = charges.companion_previous[row];
                // The accepted companion current the model stamped belongs to
                // the step it was accepted on. This candidate step may be a
                // different length, so its own current is rebuilt from the
                // candidate's coefficients exactly as the native families do,
                // rather than read back off the model's staged coefficients.
                let cq_curr = Self::jfet_companion_ccap(
                    &coeff,
                    dt,
                    q_curr,
                    BranchChargeHistory {
                        q_prev,
                        q_prev_prev,
                        cq_prev,
                    },
                );
                let Some(branch_limit) = truncation.limit(ChargeSamples {
                    q_curr,
                    q_prev,
                    q_prev_prev,
                    q_prev_prev_prev,
                    cq_curr,
                    cq_prev,
                }) else {
                    continue;
                };
                found_branch = true;
                limit = limit.min(branch_limit);
            }
        }

        found_branch.then_some(limit)
    }

    /// Hold the step to the truncation error of every Verilog-A charge in the
    /// deck, whichever implementation carries it.
    ///
    /// A `ddt` operand is the same state whether the module was compiled ahead
    /// of time into the generated catalog, is being interpreted or JIT-compiled
    /// by the runtime, or belongs to the continuous half of a mixed
    /// Verilog-AMS instance. Which of the three serves a card is a build and
    /// deck decision, not a statement about the physics, so one entry point
    /// answers for all of them and the callers below never learn which route a
    /// limit came from.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(super) fn veriloga_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        #[cfg(feature = "veriloga")] runtime: RuntimeChargeWalk<'_>,
        step: TruncationStep,
        accepted_dt_prev: Value,
        accepted_dt_prev_prev: Value,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        #[cfg(feature = "veriloga-builtins-base")]
        let generated = if circuit.has_generated_veriloga_devices() {
            match Self::generated_veriloga_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                step,
                accepted_dt_prev,
                accepted_dt_prev_prev,
                tolerances,
            )
            .filter(|limit| limit.is_finite() && *limit > 0.0)
            {
                Some(limit) => VerilogaRouteBound::Bounded(limit),
                None => VerilogaRouteBound::Unformed,
            }
        } else {
            VerilogaRouteBound::Absent
        };
        // A route that is not compiled in carries no instance, which is the
        // same thing as a deck that instantiates none of its models.
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let generated = VerilogaRouteBound::Absent;
        // Only the generated route reads the candidate solution; the runtime
        // route walks the accepted state it already holds.
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let _ = candidate_solution;
        #[cfg(feature = "veriloga")]
        let runtime =
            if circuit.veriloga_devices().is_empty() && circuit.mixed_signal_hosts.is_empty() {
                VerilogaRouteBound::Absent
            } else {
                match Self::runtime_veriloga_ngspice_truncation_limit(
                    circuit,
                    runtime,
                    step,
                    accepted_dt_prev,
                    accepted_dt_prev_prev,
                    tolerances,
                )
                .filter(|limit| limit.is_finite() && *limit > 0.0)
                {
                    Some(limit) => VerilogaRouteBound::Bounded(limit),
                    None => VerilogaRouteBound::Unformed,
                }
            };
        #[cfg(not(feature = "veriloga"))]
        let runtime = VerilogaRouteBound::Absent;
        Self::merge_veriloga_route_bounds(step.dt, generated, runtime)
    }

    /// Reduce the routes' answers to one bound, per route rather than per
    /// value.
    ///
    /// A route that has instances and could not bound them refuses for the
    /// whole deck: its charges are as unestimated as a native family whose
    /// charge state could not be formed, and the deck must fall to voltage
    /// LTE. A route with no instances withholds nothing and must not be able
    /// to answer on another route's behalf. Only when neither route carries an
    /// instance is the deck genuinely chargeless, and then the bound is
    /// unconstraining rather than missing.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(super) fn merge_veriloga_route_bounds(
        dt: Value,
        generated: VerilogaRouteBound,
        runtime: VerilogaRouteBound,
    ) -> Option<Value> {
        match (generated, runtime) {
            (VerilogaRouteBound::Unformed, _) | (_, VerilogaRouteBound::Unformed) => None,
            (VerilogaRouteBound::Absent, VerilogaRouteBound::Absent) => Some(2.0 * dt),
            (VerilogaRouteBound::Bounded(a), VerilogaRouteBound::Bounded(b)) => Some(a.min(b)),
            (VerilogaRouteBound::Bounded(a), VerilogaRouteBound::Absent)
            | (VerilogaRouteBound::Absent, VerilogaRouteBound::Bounded(a)) => Some(a),
        }
    }

    /// The same walk over the instances the Verilog-A runtime executes: plain
    /// `.va` cards, and the continuous half of every mixed Verilog-AMS module.
    ///
    /// A mixed module's analog half is one runtime instance whose discrete
    /// half is also executed. Its charges integrate through the same operators
    /// and bind the analog step for the same reason, so it is walked here
    /// rather than left to the event machinery, which controls when the step
    /// lands and not how large accuracy allows it to be.
    #[cfg(feature = "veriloga")]
    pub(super) fn runtime_veriloga_ngspice_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        RuntimeChargeWalk {
            interpolation,
            mut carried,
        }: RuntimeChargeWalk<'_>,
        step: TruncationStep,
        accepted_dt_prev: Value,
        accepted_dt_prev_prev: Value,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let TruncationStep {
            method,
            trap_order,
            dt,
            coeff,
        } = step;
        if !accepted_dt_prev.is_finite() || accepted_dt_prev <= 0.0 {
            return None;
        }
        // A deck with no runtime instance has no runtime charge to bound, which
        // is an unconstraining answer rather than a missing one. The difference
        // decides whether the caller keeps charge-truncation coverage, so it is
        // never expressed as `None`.
        if circuit.veriloga_devices().is_empty() && circuit.mixed_signal_hosts.is_empty() {
            return Some(2.0 * dt);
        }
        let truncation = NgspiceChargeTruncationContext::new(
            dt,
            accepted_dt_prev,
            accepted_dt_prev_prev,
            method,
            trap_order,
            tolerances,
        )?;
        // The estimate of a charge that integrates by Gear's rule while the
        // circuit takes the trapezoid.
        let on_gear = NgspiceChargeTruncationContext::new(
            dt,
            accepted_dt_prev,
            accepted_dt_prev_prev,
            IntegrationMethod::Gear2,
            trap_order,
            tolerances,
        )?;
        if let Some(carried) = carried.as_deref_mut() {
            carried.begin(&step, [accepted_dt_prev, accepted_dt_prev_prev]);
        }
        // Start unconstraining and tighten. A module that declares no `ddt`
        // operand — a filter, a detector, a pure conductance — has no charge
        // for a step to be held to, and must report that as an unconstraining
        // bound rather than as a missing one. This is the same rule the native
        // families follow for a chargeless instance, and it is load-bearing:
        // `None` here means "this deck's charges could not be formed", which
        // strips it of charge-truncation coverage and drops it onto voltage
        // LTE. Reporting a chargeless module that way cost nine Verilog-A
        // transient decks their convergence.
        let mut limit = 2.0 * dt;

        let mut first_charge = 0;
        let mut walk = |device: &VerilogADevice, solved: Option<&SolvedStep>| {
            // Most conductances have no charge. Compute the port swing once,
            // on the first actual charge, then share it across the rows.
            let mut voltage_scale = None;
            device.visit_dynamic_charges(solved, &mut |charge| {
                let RuntimeDynamicCharge {
                    current: q_curr,
                    previous: q_prev,
                    older: q_prev_prev,
                    third_back: q_prev_prev_prev,
                    companion_previous: cq_prev,
                    ..
                } = charge;
                // The accepted companion current belongs to the step it was
                // accepted on. This candidate step may be a different length,
                // so its own current is rebuilt from the candidate's
                // coefficients exactly as the native families do. A charge
                // with a rule of its own took its current by that rule.
                let (cq_curr, truncation) = if charge.on_gear {
                    (charge.companion, &on_gear)
                } else {
                    let cq_curr = Self::jfet_companion_ccap(
                        &coeff,
                        dt,
                        q_curr,
                        BranchChargeHistory {
                            q_prev,
                            q_prev_prev,
                            cq_prev,
                        },
                    );
                    (cq_curr, &truncation)
                };
                // With no resolved port swing, use the same absolute charge
                // floor as the endpoint LTE estimate.
                let budget = interpolation.map(|budget| {
                    let absolute = voltage_scale
                        .get_or_insert_with(|| budget.voltage_scale(device))
                        .map(|scale| scale * (q_curr - q_prev).abs())
                        .filter(|charge| charge.is_finite() && *charge > 0.)
                        .unwrap_or(tolerances.reltol * tolerances.charge_abstol);
                    (budget.relative, absolute)
                });
                let Some(branch_limit) = truncation.storage_limit(
                    budget,
                    1.0,
                    ChargeSamples {
                        q_curr,
                        q_prev,
                        q_prev_prev,
                        q_prev_prev_prev,
                        cq_curr,
                        cq_prev,
                    },
                ) else {
                    return;
                };
                let branch_limit = match carried.as_deref_mut() {
                    Some(carried) => {
                        let size = q_curr.abs().max(q_prev.abs());
                        carried.note(
                            first_charge + charge.index,
                            &charge,
                            branch_limit,
                            |rate| truncation.trtol * truncation.tolerance(size, rate),
                            || device.charge_rounding(charge.index),
                        )
                    }
                    None => branch_limit,
                };
                limit = limit.min(branch_limit);
            });
            first_charge += device.dynamic_charge_count();
        };

        for device in circuit.veriloga_devices().iter() {
            walk(device, None);
        }
        // A mixed module's trial is put back before this walk, and its charges
        // with it. The host kept those of the solved step; without them the
        // error of the step cannot be formed.
        for host in &circuit.mixed_signal_hosts {
            walk(host.analog_device(), Some(host.solved_step()?));
        }

        Some(match carried {
            Some(carried) => limit.min(carried.nested_limit()),
            None => limit,
        })
    }

    /// The tightest step ngspice's switch truncation (`sw/swtrunc.c`,
    /// `csw/cswtrunc.c`) allows over every ideal switch after the step `dt`
    /// from `accepted_solution` to `candidate_solution`, each switch in the
    /// state the candidate left it. `None` when no control is closing on the
    /// threshold that would change its switch.
    ///
    /// The limit reads a control's change across the step as a rate, so it
    /// never counts a discontinuity of the control at a breakpoint. Where the
    /// accepted point stepped a D/A drive with no transition time, the sample
    /// there is the drive's left limit, and a control that follows the drive
    /// jumps at the first instant after it: the change across every step out
    /// of that point carries the jump whole, however short the step, so the
    /// limit would ask the same fraction of each retry until the step
    /// collapsed. The reference is the control just after the jump, the
    /// right limit, which no sample holds until the step out of the point
    /// ends; that step is left to the other limits, and the switch limit
    /// takes up again from its end. The accepted point's record cannot tell
    /// an edge with a transition time from one without, so a ramp's first
    /// step is left to the other limits too; the ramp's completion
    /// breakpoint ends that step at the latest, and the limit holds for the
    /// rest of the ramp.
    pub(super) fn switch_threshold_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        accepted_solution: &[Value],
        candidate_solution: &[Value],
        dt: Value,
    ) -> Option<Value> {
        #[cfg(feature = "veriloga")]
        if circuit.accepted_point_stepped_a_mixed_drive() {
            return None;
        }
        let voltage_limits = circuit.vswitches.iter().filter_map(|switch| {
            switch.threshold_approach_step_limit(accepted_solution, candidate_solution, dt)
        });
        let current_limits = circuit.iswitches.iter().filter_map(|switch| {
            switch.threshold_approach_step_limit(accepted_solution, candidate_solution, dt)
        });
        voltage_limits.chain(current_limits).reduce(Value::min)
    }

    #[inline]
    pub(super) fn min_truncation_limit(
        first: Option<Value>,
        second: Option<Value>,
    ) -> Option<Value> {
        match (first, second) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    #[inline]
    pub(super) fn ltra_candidate_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        candidate_time: Value,
    ) -> Option<Value> {
        let mut limit = Value::INFINITY;
        let mut found_line = false;

        for tl in &circuit.tlines {
            let Some((br1, br2)) = tl.ltra_branch_matrix_indices() else {
                continue;
            };

            let v1 = Self::differential_voltage(candidate_solution, tl.node1_pos, tl.node1_neg);
            let v2 = Self::differential_voltage(candidate_solution, tl.node2_pos, tl.node2_neg);
            let i1 = candidate_solution.get(br1 - 1).copied().unwrap_or(0.0);
            let i2 = candidate_solution.get(br2 - 1).copied().unwrap_or(0.0);
            let Some(line_limit) = tl
                .ltra_candidate_truncation_limit(candidate_time, v1, i1, v2, i2)
                .filter(|line_limit| line_limit.is_finite() && *line_limit > 0.0)
            else {
                continue;
            };

            limit = limit.min(line_limit);
            found_line = true;
        }

        found_line.then_some(limit)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ngspice_device_truncation_limit(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        time: Value,
        step: TruncationStep,
        bjt_history: &BjtTransientHistory,
        vbic_snapshot_cache: &[Option<BjtChargeSnapshot>],
        jfet_history: &JfetTransientHistory,
        diode_history: &DiodeTransientHistory,
        mosfet_history: &MosfetTransientHistory,
        vdmos_history: &VdmosTransientHistory,
        suppress_gate_charge: bool,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        let capacitor_limit = if !circuit.capacitors.is_empty() {
            Self::capacitor_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                None,
                step,
                (
                    mosfet_history.accepted_dt_prev,
                    mosfet_history.accepted_dt_prev_prev,
                ),
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
                None,
            )
            .filter(|limit| limit.is_finite() && *limit > 0.0)
        } else {
            None
        };
        let inductor_limit = if !circuit.inductors.is_empty() {
            Self::inductor_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                None,
                step,
                (
                    mosfet_history.accepted_dt_prev,
                    mosfet_history.accepted_dt_prev_prev,
                ),
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
            )
            .filter(|limit| limit.is_finite() && *limit > 0.0)
        } else {
            None
        };
        let bjt_limit = if !circuit.bjts.devices.is_empty() {
            Self::bjt_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                time,
                step,
                bjt_history,
                vbic_snapshot_cache,
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
            )
            .filter(|limit| limit.is_finite() && *limit > 0.0)
        } else {
            None
        };
        let jfet_limit = if !circuit.jfets.is_empty() {
            Self::jfet_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                step,
                jfet_history,
                suppress_gate_charge,
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
            )
            .filter(|limit| limit.is_finite() && *limit > 0.0)
        } else {
            None
        };
        let diode_limit = if !circuit.diodes.is_empty() {
            Self::diode_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                step,
                diode_history,
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
            )
            .filter(|limit| limit.is_finite() && *limit > 0.0)
        } else {
            None
        };
        let mosfet_limit = if !suppress_gate_charge && !circuit.mosfets.is_empty() {
            Self::mosfet_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                step,
                mosfet_history,
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
                None,
            )
            .filter(|limit| limit.is_finite() && *limit > 0.0)
        } else {
            None
        };
        let vdmos_limit = if !circuit.vdmoses.is_empty() {
            Self::vdmos_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                step,
                vdmos_history,
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
            )
            .filter(|limit| limit.is_finite() && *limit > 0.0)
        } else {
            None
        };
        // Verilog-A instances take their previous accepted spans from the same
        // place the capacitor and inductor walks above take theirs: the step
        // geometry is the circuit's, not any one family's.
        //
        // The walk is asked exactly when the per-step limit asks it: on either
        // route, and only for a deck that carries a Verilog-A instance. Which
        // models a build compiles in must not reach a deck's answer. Gated on
        // the generated catalog alone, a runtime or mixed instance's charges
        // dropped out of the order-two trial whenever the build carried no
        // generated model, so the deck stayed at first order; asked for a deck
        // with no instance at all, the walk's chargeless bound sent the trial
        // down the charge path instead of the voltage estimate, but only in a
        // build that compiled the walk in.
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        let veriloga_limit = if circuit.has_any_veriloga_devices() {
            Self::veriloga_ngspice_truncation_limit(
                circuit,
                candidate_solution,
                #[cfg(feature = "veriloga")]
                RuntimeChargeWalk::default(),
                step,
                mosfet_history.accepted_dt_prev,
                mosfet_history.accepted_dt_prev_prev,
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
            )
        } else {
            None
        };
        #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
        let veriloga_limit: Option<Value> = None;
        Self::min_truncation_limit(
            Self::min_truncation_limit(
                Self::min_truncation_limit(
                    Self::min_truncation_limit(
                        Self::min_truncation_limit(
                            Self::min_truncation_limit(capacitor_limit, inductor_limit),
                            bjt_limit,
                        ),
                        jfet_limit,
                    ),
                    diode_limit,
                ),
                mosfet_limit,
            ),
            Self::min_truncation_limit(vdmos_limit, veriloga_limit),
        )
    }

    #[inline]
    pub(super) fn should_retry_ngspice_charge_truncation(limit: Value, dt: Value) -> bool {
        limit.is_finite() && dt.is_finite() && dt > 0.0 && limit <= 0.9 * dt
    }

    #[inline]
    pub(super) fn should_promote_ngspice_charge_truncation(limit: Value, dt: Value) -> bool {
        limit.is_finite() && dt.is_finite() && dt > 0.0 && limit > 1.05 * dt
    }

    #[inline]
    pub(super) fn next_trapezoidal_order_after_accepted_step(
        current_order: u8,
        hit_breakpoint: bool,
        should_promote: bool,
    ) -> u8 {
        if hit_breakpoint {
            1
        } else if current_order >= 2 || should_promote {
            2
        } else {
            1
        }
    }

    #[inline]
    pub(super) fn trapezoidal_order_after_timestep_control_reject(current_order: u8) -> u8 {
        current_order.max(1)
    }

    #[inline]
    pub(super) fn bjt_charge_truncation_covers_transient_lte(
        circuit: &crate::circuit::CircuitData,
        bjt_truncation_limit: Option<Value>,
    ) -> bool {
        bjt_truncation_limit.is_some()
            && !circuit.bjts.devices.is_empty()
            && circuit.capacitors.is_empty()
            && circuit.inductors.is_empty()
            && circuit.diodes.is_empty()
            && circuit.mosfets.is_empty()
            && circuit.jfets.is_empty()
            && circuit.vdmoses.is_empty()
            && circuit.tlines.is_empty()
            && circuit.coupled_tlines.is_empty()
            && circuit.coupled_inductor_pairs.is_empty()
            && circuit.multi_winding_transformers.is_empty()
            && circuit.jiles_atherton_inductors.is_empty()
            && circuit.xyce_core_groups.is_empty()
            && !circuit.has_xspice_devices()
            && !circuit.has_any_veriloga_devices()
    }

    #[inline]
    pub(super) fn jfet_charge_truncation_covers_transient_lte(
        circuit: &crate::circuit::CircuitData,
        jfet_truncation_limit: Option<Value>,
    ) -> bool {
        jfet_truncation_limit.is_some()
            && !circuit.jfets.is_empty()
            && circuit.capacitors.is_empty()
            && circuit.inductors.is_empty()
            && circuit.diodes.is_empty()
            && circuit.bjts.devices.is_empty()
            && circuit.mosfets.is_empty()
            && circuit.vdmoses.is_empty()
            && circuit.tlines.is_empty()
            && circuit.coupled_tlines.is_empty()
            && circuit.coupled_inductor_pairs.is_empty()
            && circuit.multi_winding_transformers.is_empty()
            && circuit.jiles_atherton_inductors.is_empty()
            && circuit.xyce_core_groups.is_empty()
            && !circuit.has_xspice_devices()
            && !circuit.has_any_veriloga_devices()
    }

    #[inline]
    pub(super) fn mosfet_charge_truncation_covers_transient_lte(
        circuit: &crate::circuit::CircuitData,
        mosfet_truncation_limit: Option<Value>,
    ) -> bool {
        mosfet_truncation_limit.is_some()
            && !circuit.mosfets.is_empty()
            && circuit.capacitors.is_empty()
            && circuit.inductors.is_empty()
            && circuit.diodes.is_empty()
            && circuit.bjts.devices.is_empty()
            && circuit.jfets.is_empty()
            && circuit.vdmoses.is_empty()
            && circuit.tlines.is_empty()
            && circuit.coupled_tlines.is_empty()
            && circuit.coupled_inductor_pairs.is_empty()
            && circuit.multi_winding_transformers.is_empty()
            && circuit.jiles_atherton_inductors.is_empty()
            && circuit.xyce_core_groups.is_empty()
            && !circuit.has_xspice_devices()
            && !circuit.has_any_veriloga_devices()
    }

    /// Whether some code model instance reads the analog solution and drives
    /// it, so that state the model integrates itself could sit between the
    /// two where no device truncation sees it.
    ///
    /// ngspice bounds a code model's own integration in `MIFtrunc`, which
    /// walks the states `cm_analog_integrate` registered; every model that
    /// integrates (`int`, `s_xfer`, `d_dt`, `delay`, the inductor, capacitor,
    /// `lcouple` and memristor) reads an analog input and drives an analog
    /// output. The built-in models integrate in their own state vectors
    /// instead, which no truncation walk reads, so a deck that has one is
    /// held to the generic node-voltage estimator. A model on only one side
    /// of the analog solution has no such path: a D/A bridge or a file
    /// source drives an analog node from event values and time, with a
    /// breakpoint at every corner of its output, and an A/D bridge or an
    /// oscillator reads one into event state. Holding a deck to the generic
    /// estimator for those cost a `dac_bridge` driving 1 kOhm and 1 pF four
    /// times the steps of the same ramp from a PULSE source, where ngspice
    /// takes 1.17 times.
    pub(super) fn xspice_state_escapes_device_truncation(
        circuit: &crate::circuit::CircuitData,
    ) -> bool {
        use crate::xspice::PortDirection;
        circuit.xspice_instances.iter().any(|instance| {
            let mut reads = false;
            let mut drives = false;
            for (index, port) in instance.ports().iter().enumerate() {
                if instance
                    .connection_at(index)
                    .is_none_or(|connection| connection.is_event_or_null_connection())
                {
                    continue;
                }
                match port.direction {
                    PortDirection::In => reads = true,
                    PortDirection::Out => drives = true,
                    PortDirection::InOut => {
                        reads = true;
                        drives = true;
                    }
                }
            }
            reads && drives
        })
    }

    /// Whether a mixed module keeps a deck with code models on the generic
    /// node-voltage estimator.
    ///
    /// Any code model held its deck there before one-sided models were left
    /// to the device truncation, and a deck that also has a mixed module stays
    /// there: the module's A/D crossings are dated by a root chase on the
    /// voltage of the node it reads, which the device truncation does not
    /// bound. C4's comparator drives that node as `vdd/2 * (1 + tanh(50 *
    /// V(o1)))` of an integrating node, so nothing bounded a step across the
    /// threshold. Left to the device truncation, C4's chase took 65 roots
    /// converging on its crossing from one side and ran out of refinements,
    /// and C6's PWM edges moved its output 5.13 mV from the ngspice run of the
    /// same switching circuit, past the 5 mV the corpus allows. A code model
    /// dates no crossing: it samples the analog solution at accepted points,
    /// as in ngspice. A mixed module without code models is untouched.
    ///
    /// A module that meets the analog solution nowhere is left to the device
    /// truncation as well: one whose ports are event nets it reads, or event
    /// nets it drives that reach no node another device uses, moves no node
    /// voltage another device sees. A code model toggling a `dac_bridge`
    /// beside a Verilog observer of its output took 232,985 points over 2 ms
    /// where the same deck without the observer took 84,009. A module that reads a node voltage without dating a crossing
    /// stays: C6's vams controller samples V(fb) on a timer, and left to the
    /// device truncation its output again moved 5.13 mV from the ngspice run.
    /// So does one whose output drives a node another device reads through
    /// the D/A converter elaboration puts on it
    /// (`CircuitData::mixed_module_drives_analog_load`): C11's two-phase clock
    /// drives its switch controls that way, and left to the device truncation
    /// the value its switched capacitor holds moved from 1.08e-5 V to
    /// 4.30e-5 V off the analytic recursion, of the 5e-5 V the corpus allows.
    ///
    /// The answer depends on the topology alone, so the transient loop asks
    /// once per run.
    pub(super) fn mixed_crossings_hold_node_voltage_estimator(
        circuit: &crate::circuit::CircuitData,
    ) -> bool {
        #[cfg(feature = "veriloga")]
        {
            circuit.has_xspice_devices()
                && (circuit.mixed_module_drives_analog_load
                    || circuit
                        .mixed_signal_hosts
                        .iter()
                        .any(crate::xspice::verilog::MixedSignalHost::meets_analog_solution))
        }
        #[cfg(not(feature = "veriloga"))]
        {
            let _ = circuit;
            false
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ngspice_device_truncation_covers_transient_lte(
        circuit: &crate::circuit::CircuitData,
        capacitor_truncation_limit: Option<Value>,
        inductor_truncation_limit: Option<Value>,
        bjt_truncation_limit: Option<Value>,
        jfet_truncation_limit: Option<Value>,
        diode_truncation_limit: Option<Value>,
        mosfet_truncation_limit: Option<Value>,
        vdmos_truncation_limit: Option<Value>,
        veriloga_truncation_limit: Option<Value>,
    ) -> bool {
        // Singular coupling and nonlinear inductors have no complete flux walk
        // (see `inductor_ngspice_truncation_limit`), so those decks stay on
        // the generic estimator. So does a code model that can carry the
        // analog solution through state of its own (see
        // `xspice_state_escapes_device_truncation`). A mixed module that
        // meets the analog solution keeps them there too; the transient loop
        // asks that once per run (see
        // `mixed_crossings_hold_node_voltage_estimator`).
        if Self::xspice_state_escapes_device_truncation(circuit)
            || (!circuit.coupled_inductor_pairs.is_empty()
                && circuit.inductors.mutual_flux_terms.is_empty())
            || !circuit.multi_winding_transformers.is_empty()
            || !circuit.jiles_atherton_inductors.is_empty()
            || !circuit.xyce_core_groups.is_empty()
        {
            return false;
        }
        // A Verilog-A charge is a state of the deck like any other, and the
        // native walks cannot see it: they enumerate fixed per-family charge
        // vectors, and an authored `ddt` operand is in none of them. Letting
        // the native families claim coverage without one would hand the whole
        // deck's accuracy to charges nobody estimated, which is why an authored
        // 1 pF capacitor accepted the same 120 points at reltol 1e-2 and 1e-5
        // while the native one moved 135 to 598. It is held to its own charge
        // walk on exactly the terms the native families are, so a `None` here
        // means the operands' charge state could not be formed at all.
        let veriloga_controlled =
            !circuit.has_any_veriloga_devices() || veriloga_truncation_limit.is_some();

        let capacitor_controlled =
            circuit.capacitors.is_empty() || capacitor_truncation_limit.is_some();
        let inductor_controlled =
            circuit.inductors.is_empty() || inductor_truncation_limit.is_some();
        // Every family walk runs CKTterr on its charge states whatever their
        // capacitance, exactly as the ngspice `DEVtrunc` entry points do, so a
        // chargeless instance reports an unconstraining limit rather than
        // nothing and never decides the LTE authority for the reactive elements
        // around it. A `None` here therefore means the family's charge state
        // could not be formed at all, which is a real reason to fall back.
        let bjt_controlled = circuit.bjts.devices.is_empty() || bjt_truncation_limit.is_some();
        let jfet_controlled = circuit.jfets.is_empty() || jfet_truncation_limit.is_some();
        let diode_controlled = circuit.diodes.is_empty() || diode_truncation_limit.is_some();
        let mosfet_controlled = circuit.mosfets.is_empty() || mosfet_truncation_limit.is_some();
        let vdmos_controlled = circuit.vdmoses.is_empty() || vdmos_truncation_limit.is_some();

        capacitor_controlled
            && inductor_controlled
            && bjt_controlled
            && jfet_controlled
            && diode_controlled
            && mosfet_controlled
            && vdmos_controlled
            && veriloga_controlled
    }

    /// A discrete drive is read at its left limit at t, and at its new
    /// level on (t,t+h]. The first Xyce predictor is the solution at t.
    /// Its error includes a finite algebraic jump which no smaller h removes.
    ///
    /// Measure the discrete RHS change at the accepted time, holding
    /// all other inputs fixed. Solve for that excitation with state increments
    /// fixed at zero. The remaining correction still includes the full
    /// capacitor voltages and inductor currents, their response elsewhere
    /// and every independent source ramp. Keep the ordinary rejection when
    /// we cannot establish this split, including impulsive constraints.
    #[cfg(feature = "veriloga")]
    pub(super) fn discrete_edge_predictor(
        &self,
        circuit: &crate::CircuitData,
        matrix: &crate::solver::StaticMatrix,
        accepted: &[Value],
        candidate: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let size = candidate.len();
        let limits = &self.config.resource_limits;
        if !circuit.has_mixed_signal_hosts()
            || !charge_event::circuit::PreparedEventCircuit::linear_except_mixed_and_diodes(circuit)
            || size > limits.max_matrix_unknowns
            || size.saturating_mul(64) > limits.max_result_values
        {
            return Ok(None);
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let mut rhs = vec![0.0; size];
        let mut tails = crate::circuit::StampRemainders::default();
        for host in &circuit.mixed_signal_hosts {
            if host
                .add_discrete_read_step(
                    accepted,
                    |row, value| tails.add(row, &mut rhs[row], value),
                    circuit.diodes.is_empty(),
                )
                .is_none()
            {
                return Ok(None);
            }
        }
        tails.finish(&mut rhs);
        if rhs.iter().all(|&v| v == 0.0) {
            return Ok(None);
        }
        let drive: Vec<_> = rhs.iter().map(|&v| v != 0.0).collect();
        let mut held = vec![false; size];
        for stamp in &circuit.capacitors.stamps {
            for node in [stamp.pp.row, stamp.nn.row] {
                if node > 0 {
                    held[node - 1] = true;
                }
            }
        }
        for &branch in &circuit.inductors.branch_indices {
            held[circuit.num_nodes() + branch - 1] = true;
        }

        // A junction with charge also owns its terminal difference. A
        // series-resistance junction may have a separate internal node.
        for diode in &circuit.diodes.devices {
            if diode.rs != 0.0 {
                return Ok(None);
            }
            if diode.has_charge_storage() {
                for node in [diode.node_anode, diode.node_cathode] {
                    if node > 0 {
                        held[node - 1] = true;
                    }
                }
            }
        }
        let stateless = !held.iter().any(|&h| h);
        charge_event::circuit::PreparedEventCircuit::isolate_driven_rows(
            matrix, &mut held, &drive, abort,
        )?;
        let mut nonlinear = drive;
        nonlinear.fill(false);
        if !circuit.diodes.is_empty() {
            let constant = stateless
                && circuit
                    .current_sources
                    .source_specs
                    .iter()
                    .chain(&circuit.voltage_sources.source_specs)
                    .flatten()
                    .all(|source| source.is_constant_in_transient());
            for diode in &circuit.diodes.devices {
                for node in [diode.node_anode, diode.node_cathode] {
                    if node > 0 && !held[node - 1] {
                        // With no storage or changing sources, the converged
                        // point is exactly the new DC solution. Supply the
                        // complete finite displacement on each nonlinear row.
                        if !constant {
                            return Ok(None);
                        }
                        nonlinear[node - 1] = true;
                        rhs[node - 1] = 0.0;
                    }
                }
            }
        }

        // The probe uses the existing sparse pattern. Budget its separate
        // numeric storage and vectors before cloning the workspace.
        let storage = matrix.stored_positions().count().saturating_mul(12);
        if storage.saturating_add(size.saturating_mul(64)) > limits.max_result_values {
            return Ok(None);
        }
        let mut endpoint = matrix.clone_structure();
        for (index, (row, col, value)) in matrix.stored_entries().enumerate() {
            if index % 2048 == 0 && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if !held[row] {
                if nonlinear[row] {
                    rhs[row] += value * (candidate[col] - accepted[col]);
                }
                if !held[col] {
                    endpoint.add(row, col, value);
                }
            }
        }
        for (i, &fixed) in held.iter().enumerate() {
            if fixed {
                rhs[i] = 0.0;
                if endpoint.try_add(i, i, 1.0).is_err() {
                    return Ok(None);
                }
            }
        }
        if rhs.iter().any(|v| !v.is_finite()) || rhs.iter().all(|&v| v == 0.0) {
            return Ok(None);
        }
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let Ok(mut predictor) = endpoint.solve(&rhs) else {
            return Ok(None);
        };
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        for (i, value) in predictor.iter_mut().enumerate() {
            *value = if held[i] {
                accepted[i]
            } else {
                accepted[i] + *value
            };
            if !value.is_finite() {
                return Ok(None);
            }
        }
        Ok(Some(predictor))
    }

    #[inline]
    pub(super) fn estimate_transient_lte(
        circuit: &crate::circuit::CircuitData,
        candidate_solution: &[Value],
        predicted_solution: Option<&[Value]>,
        step: TruncationStep,
        is_strictly_linear_transient: bool,
        voltage_lte: VoltageLteConfig<'_>,
    ) -> (Value, bool) {
        let VoltageLteConfig {
            estimator: voltage_lte_estimator,
            excluded_nodes: voltage_lte_excluded_nodes,
            xyce_excluded_indices: xyce_lte_excluded_indices,
        } = voltage_lte;
        let TruncationStep {
            method,
            trap_order,
            dt,
            ..
        } = step;
        if is_strictly_linear_transient && !voltage_lte_estimator.uses_accepted_solution_reference()
        {
            return (0.0, true);
        }

        let uses_xyce_solution_domain = voltage_lte_estimator.uses_accepted_solution_reference();
        if !uses_xyce_solution_domain {
            return voltage_lte_estimator.estimate_prefix_excluding(
                candidate_solution,
                LtePrefixWindow {
                    prefix_len: circuit.num_nodes(),
                    dt,
                    excluded_indices: voltage_lte_excluded_nodes,
                },
            );
        }
        let error_domain_len = candidate_solution.len();
        let excluded = xyce_lte_excluded_indices;
        match predicted_solution {
            Some(predicted) => voltage_lte_estimator
                .estimate_correction_prefix_excluding_for_integration(
                    candidate_solution,
                    predicted,
                    LtePrefixWindow {
                        prefix_len: error_domain_len,
                        dt,
                        excluded_indices: excluded,
                    },
                    method,
                    trap_order,
                ),
            None => voltage_lte_estimator.estimate_prefix_excluding_for_integration(
                candidate_solution,
                LtePrefixWindow {
                    prefix_len: error_domain_len,
                    dt,
                    excluded_indices: excluded,
                },
                method,
                trap_order,
            ),
        }
    }

    /// ngspice's order-two trial after an order-one step (dctran.c: set
    /// `CKTorder = 2`, run `CKTtrunc`, promote unless the suggested step is
    /// within 5% of the current one).
    ///
    /// The trial has to see every charge-integrating device the accepted-step
    /// truncation walk sees. Leaving a family out is not a conservative
    /// omission: a circuit made only of that family gets no charge limit at
    /// all, falls to the voltage-LTE fallback below, and that fallback rarely
    /// promotes while nodes are moving — so the run stays on backward Euler
    /// from the first breakpoint on. Measured on a BSIM3 NAND chain: order
    /// one for two full nanoseconds of switching, and a stage delay that
    /// drifted 15 ps between 5 ps and 50 ps steps where ngspice's moved 0.2.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn trapezoidal_order_trial_timestep_limit(
        circuit: &crate::circuit::CircuitData,
        bsim4_load: Option<&mut Bsim4TransientLoad>,
        accepted_solution: &[Value],
        time: Value,
        order_two: TruncationStep,
        is_strictly_linear_transient: bool,
        history: &BjtTransientHistory,
        jfet_history: &JfetTransientHistory,
        diode_history: &DiodeTransientHistory,
        mosfet_history: &MosfetTransientHistory,
        vdmos_history: &VdmosTransientHistory,
        b3soi_history: &B3SoiTransientHistory,
        bsim3_history: &Bsim3TransientHistory,
        bsim4_history: &Bsim4TransientHistory,
        voltage_lte: VoltageLteConfig<'_>,
        vbic_snapshot_cache: &[Option<BjtChargeSnapshot>],
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<TrapezoidalOrderTrial> {
        let VoltageLteConfig {
            estimator: voltage_lte_estimator,
            excluded_nodes: voltage_lte_excluded_nodes,
            xyce_excluded_indices: xyce_lte_excluded_indices,
        } = voltage_lte;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        let TruncationStep { method, dt, .. } = order_two;
        if !matches!(
            method,
            IntegrationMethod::Trapezoidal | IntegrationMethod::TrapGear
        ) {
            return None;
        }
        if !(dt.is_finite() && dt > 0.0) {
            return None;
        }
        // Match ngspice startup behavior: keep order-1 through the first accepted
        // transient step, then run the order-2 trial truncation check. The trial
        // limit still caps the next step when it is not large enough to promote.
        if !(history.accepted_dt_prev.is_finite() && history.accepted_dt_prev > 0.0) {
            return None;
        }

        if !voltage_lte_estimator.uses_accepted_solution_reference() {
            let base_limit = Self::ngspice_device_truncation_limit(
                circuit,
                accepted_solution,
                time,
                order_two,
                history,
                vbic_snapshot_cache,
                jfet_history,
                diode_history,
                mosfet_history,
                vdmos_history,
                false,
                NgspiceTruncationTolerances {
                    reltol,
                    current_abstol,
                    charge_abstol,
                    trtol,
                },
            );
            let b3soi_limit = circuit
                .has_b3soi_devices()
                .then(|| {
                    Self::b3soi_ngspice_truncation_limit(
                        circuit,
                        accepted_solution,
                        order_two,
                        b3soi_history,
                        NgspiceTruncationTolerances {
                            reltol,
                            current_abstol,
                            charge_abstol,
                            trtol,
                        },
                    )
                })
                .flatten()
                .filter(|limit| limit.is_finite() && *limit > 0.0);
            let bsim3_limit = circuit
                .has_bsim3v3_devices()
                .then(|| {
                    Self::bsim3_ngspice_truncation_limit(
                        circuit,
                        accepted_solution,
                        order_two,
                        bsim3_history,
                        NgspiceTruncationTolerances {
                            reltol,
                            current_abstol,
                            charge_abstol,
                            trtol,
                        },
                    )
                })
                .flatten()
                .filter(|limit| limit.is_finite() && *limit > 0.0);
            let bsim4_limit = circuit
                .has_bsim4v8_devices()
                .then(|| {
                    Self::bsim4_ngspice_truncation_limit(
                        circuit,
                        bsim4_load,
                        accepted_solution,
                        order_two,
                        bsim4_history,
                        NgspiceTruncationTolerances {
                            reltol,
                            current_abstol,
                            charge_abstol,
                            trtol,
                        },
                    )
                })
                .flatten()
                .filter(|limit| limit.is_finite() && *limit > 0.0);
            if let Some(limit) = Self::min_truncation_limit(
                Self::min_truncation_limit(base_limit, b3soi_limit),
                Self::min_truncation_limit(bsim3_limit, bsim4_limit),
            ) {
                return Some(TrapezoidalOrderTrial {
                    limit,
                    promote: Self::should_promote_ngspice_charge_truncation(limit, dt),
                });
            }
        }

        let (candidate_lte, accept) = Self::estimate_transient_lte(
            circuit,
            accepted_solution,
            None,
            order_two,
            is_strictly_linear_transient,
            VoltageLteConfig {
                estimator: voltage_lte_estimator,
                excluded_nodes: voltage_lte_excluded_nodes,
                xyce_excluded_indices: xyce_lte_excluded_indices,
            },
        );
        if !accept {
            return None;
        }

        let candidate_scale = if is_strictly_linear_transient
            && !voltage_lte_estimator.uses_accepted_solution_reference()
        {
            1.0
        } else if voltage_lte_estimator.uses_accepted_solution_reference() {
            voltage_lte_estimator.recommend_scale_for_integration(candidate_lte, method, 2)
        } else {
            voltage_lte_estimator.recommend_scale(candidate_lte)
        };
        if candidate_scale >= 0.95 {
            Some(TrapezoidalOrderTrial {
                limit: Value::INFINITY,
                promote: true,
            })
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Netlist;
    use crate::numerics::integration::TransientLteReference;

    #[allow(clippy::too_many_arguments)]
    fn reference_charge_truncation_limit(
        samples: ChargeSamples,
        dt: Value,
        prev_dt: Value,
        prev_prev_dt: Value,
        method: IntegrationMethod,
        trap_order: u8,
        tolerances: NgspiceTruncationTolerances,
    ) -> Option<Value> {
        let ChargeSamples {
            q_curr,
            q_prev,
            q_prev_prev,
            q_prev_prev_prev,
            cq_curr,
            cq_prev,
        } = samples;
        let NgspiceTruncationTolerances {
            reltol,
            current_abstol,
            charge_abstol,
            trtol,
        } = tolerances;
        if !dt.is_finite() || dt <= 0.0 {
            return None;
        }
        let mut order = trap_order.clamp(1, 2);
        if !prev_dt.is_finite() || prev_dt <= 0.0 {
            return None;
        }
        if order >= 2 && (!prev_prev_dt.is_finite() || prev_prev_dt <= 0.0) {
            order = 1;
        }

        let volttol = current_abstol + reltol * cq_curr.abs().max(cq_prev.abs());
        let chargetol = reltol * q_curr.abs().max(q_prev.abs()).max(charge_abstol) / dt;
        let tol = volttol.max(chargetol);
        if !tol.is_finite() || tol <= 0.0 {
            return None;
        }

        let mut diff = [q_curr, q_prev, q_prev_prev, q_prev_prev_prev];
        let delta_old = [dt, prev_dt, prev_prev_dt];
        let mut deltmp = delta_old;
        let mut j = usize::from(order);
        loop {
            for i in 0..=j {
                let denom = deltmp[i];
                if !denom.is_finite() || denom <= 0.0 {
                    return None;
                }
                diff[i] = (diff[i] - diff[i + 1]) / denom;
            }
            if j == 0 {
                break;
            }
            j -= 1;
            for i in 0..=j {
                deltmp[i] = deltmp[i + 1] + delta_old[i];
            }
        }

        let factor = Engine::ngspice_vbic_truncation_factor(method, order);
        let denom = current_abstol.max(factor * diff[0].abs());
        if !denom.is_finite() || denom <= 0.0 || !trtol.is_finite() || trtol <= 0.0 {
            return None;
        }
        let mut limit = trtol * tol / denom;
        if order >= 2 {
            limit = limit.sqrt();
        }
        (limit.is_finite() && limit > 0.0).then_some(limit)
    }

    #[test]
    fn precomputed_charge_truncation_matches_reference_bit_exactly() {
        let methods = [
            IntegrationMethod::BackwardEuler,
            IntegrationMethod::Trapezoidal,
            IntegrationMethod::Gear2,
            IntegrationMethod::TrapGear,
        ];
        let timesteps = [
            (1.0e-9, 0.8e-9, 1.2e-9),
            (1.0e-30, 2.0e-30, 3.0e-30),
            (1.0e9, 2.0e9, 3.0e9),
            (1.0e-9, 2.0e-9, Value::NAN),
        ];
        let states = [
            (2.1e-15, 1.8e-15, 1.1e-15, 0.4e-15, 2.2e-6, 1.7e-6),
            (-3.0e-12, -2.7e-12, -2.0e-12, -1.2e-12, -4.0e-3, -3.5e-3),
            (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
        ];

        for method in methods {
            for trap_order in 0..=3 {
                for (dt, prev_dt, prev_prev_dt) in timesteps {
                    for (q0, q1, q2, q3, cq0, cq1) in states {
                        let expected = reference_charge_truncation_limit(
                            ChargeSamples {
                                q_curr: q0,
                                q_prev: q1,
                                q_prev_prev: q2,
                                q_prev_prev_prev: q3,
                                cq_curr: cq0,
                                cq_prev: cq1,
                            },
                            dt,
                            prev_dt,
                            prev_prev_dt,
                            method,
                            trap_order,
                            NgspiceTruncationTolerances {
                                reltol: 1.0e-3,
                                current_abstol: 1.0e-12,
                                charge_abstol: 1.0e-14,
                                trtol: 7.0,
                            },
                        );
                        let actual = Engine::ngspice_charge_truncation_limit(
                            ChargeSamples {
                                q_curr: q0,
                                q_prev: q1,
                                q_prev_prev: q2,
                                q_prev_prev_prev: q3,
                                cq_curr: cq0,
                                cq_prev: cq1,
                            },
                            dt,
                            prev_dt,
                            prev_prev_dt,
                            method,
                            trap_order,
                            NgspiceTruncationTolerances {
                                reltol: 1.0e-3,
                                current_abstol: 1.0e-12,
                                charge_abstol: 1.0e-14,
                                trtol: 7.0,
                            },
                        );
                        // A step grows at most twofold.
                        assert_eq!(
                            actual.map(|limit| limit.min(2.0 * dt).to_bits()),
                            expected.map(|limit| limit.min(2.0 * dt).to_bits()),
                            "method={method:?} order={trap_order} dts=({dt},{prev_dt},{prev_prev_dt}) state=({q0},{q1},{q2},{q3},{cq0},{cq1})",
                        );
                    }
                }
            }
        }
    }

    /// The test without divisions never lets a charge pass that the divided
    /// differences hold back, however close to twice the step they come, and
    /// spares the most of those that allow it.
    #[test]
    fn a_charge_found_harmless_allows_twice_the_step() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as Value / (1_u64 << 53) as Value
        };
        let (mut allowed, mut found, mut close) = (0, 0, 0);
        for round in 0..200_000 {
            let dt = 10.0_f64.powf(-15.0 + 12.0 * random());
            let prev_dt = dt * 10.0_f64.powf(2.0 * random() - 1.0);
            let prev_prev_dt = prev_dt * 10.0_f64.powf(2.0 * random() - 1.0);
            let tolerances = NgspiceTruncationTolerances {
                reltol: [1.0e-3, 1.0e-6, 0.0][round % 3],
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            };
            // A parabola through the times of the four charges, and a third
            // difference about as large as twice the step allows.
            let size = 10.0_f64.powf(-18.0 + 12.0 * random());
            let (slope, bend) = (2.0 * random() - 1.0, 2.0 * random() - 1.0);
            let span = dt + prev_dt + prev_prev_dt;
            let rate = size * slope / span;
            let error = (tolerances.current_abstol + tolerances.reltol * rate.abs())
                .max(tolerances.reltol * size.max(tolerances.charge_abstol) / dt);
            let third = 7.0 * error / (4.0 * dt * dt * 0.083) * (0.5 + random());
            let at = |time: Value| {
                size * (0.5 + slope * time / span + bend * (time / span).powi(2))
                    + third * time * (time + dt) * (time + dt + prev_dt)
            };
            let samples = ChargeSamples {
                q_curr: at(0.0),
                q_prev: at(-dt),
                q_prev_prev: at(-dt - prev_dt),
                q_prev_prev_prev: at(-span),
                cq_curr: rate,
                cq_prev: 0.9 * rate,
            };
            for method in [IntegrationMethod::Trapezoidal, IntegrationMethod::Gear2] {
                let expected = reference_charge_truncation_limit(
                    samples,
                    dt,
                    prev_dt,
                    prev_prev_dt,
                    method,
                    2,
                    tolerances,
                )
                .expect("finite charges have a limit");
                let context = NgspiceChargeTruncationContext::new(
                    dt,
                    prev_dt,
                    prev_prev_dt,
                    method,
                    2,
                    tolerances,
                )
                .expect("positive steps");
                let actual = context.limit(samples).expect("finite charges have a limit");
                assert_eq!(
                    actual.min(2.0 * dt).to_bits(),
                    expected.min(2.0 * dt).to_bits(),
                    "{method:?} {dt} {prev_dt} {prev_prev_dt}"
                );
                allowed += usize::from(expected >= 2.0 * dt);
                found += usize::from(expected >= 2.0 * dt && actual == 2.0 * dt);
                close += usize::from((expected / dt - 2.0).abs() < 0.05);
            }
        }
        assert!(close > 1_000, "{close} charges near the bound");
        assert!(10 * found > 9 * allowed, "{found} of {allowed} found");
    }

    #[test]
    fn accepted_solution_lte_excludes_ngspice_device_charge_truncation() {
        let xyce = LteEstimator::with_tolerances_and_reference(
            1.0e-3,
            1.0e-6,
            TransientLteReference::PointGlobal,
        );
        let native = LteEstimator::with_tolerances_and_reference(
            1.0e-3,
            1.0e-6,
            TransientLteReference::PredictorLocal,
        );

        assert!(!Engine::uses_ngspice_charge_truncation(&xyce));
        assert!(Engine::uses_ngspice_charge_truncation(&native));
    }

    #[test]
    fn capacitor_truncation_exports_canonical_accepted_state_and_fails_closed() {
        let mut circuit = build_truncation_circuit(
            "Capacitor accepted-state handoff\n\
V1 n 0 0\n\
C1 n 0 2p\n\
.TRAN 1n 10n\n\
.END\n",
        );
        circuit.capacitors.v_prev[0] = 0.25;
        circuit.capacitors.v_prev_prev[0] = -0.1;
        circuit.capacitors.v_prev_prev_prev[0] = -0.2;
        circuit.capacitors.i_prev[0] = 3.0e-6;
        let mut candidate = vec![0.0; circuit.matrix_size()];
        let node = circuit.get_node_by_name("n").expect("node exists");
        candidate[node - 1] = 0.8;
        let dt = 0.7e-9;
        let prev_dt = 0.9e-9;
        let prev_prev_dt = 1.1e-9;
        let method = IntegrationMethod::Trapezoidal;
        let trap_order = 2;
        let mut states = vec![CapacitorAcceptedState {
            voltage: Value::NAN,
            current: Value::NAN,
        }];

        let _ = Engine::capacitor_ngspice_truncation_limit(
            &circuit,
            &candidate,
            None,
            TruncationStep::by_method(method, trap_order, dt, prev_dt),
            (prev_dt, prev_prev_dt),
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
            Some(&mut states),
        );

        let coeff = CompanionCoefficients::for_method_with_previous_step(method, dt, prev_dt);
        let capacitance = circuit.capacitors.capacitances[0];
        let voltage = Engine::differential_voltage(
            &candidate,
            circuit.capacitors.stamps[0].pp.row,
            circuit.capacitors.stamps[0].nn.row,
        );
        let current = coeff.capacitor_current(
            capacitance,
            dt,
            voltage,
            circuit.capacitors.v_prev[0],
            circuit.capacitors.v_prev_prev[0],
            circuit.capacitors.i_prev[0],
        );
        assert_eq!(
            states
                .iter()
                .map(|state| (state.voltage.to_bits(), state.current.to_bits()))
                .collect::<Vec<_>>(),
            vec![(voltage.to_bits(), current.to_bits())],
        );

        circuit.capacitors.capacitances[0] = Value::INFINITY;
        states.push(CapacitorAcceptedState {
            voltage: 1.0,
            current: 2.0,
        });
        let _ = Engine::capacitor_ngspice_truncation_limit(
            &circuit,
            &candidate,
            None,
            TruncationStep::by_method(method, trap_order, dt, prev_dt),
            (prev_dt, prev_prev_dt),
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
            Some(&mut states),
        );
        assert!(states.is_empty(), "an incomplete handoff must fail closed");
    }

    #[test]
    fn inductor_truncation_walks_the_flux_history_like_capacitor_charge() {
        let mut circuit = build_truncation_circuit(
            "Inductor flux truncation\n\
V1 n 0 0\n\
L1 n 0 2.5u\n\
.TRAN 1n 10n\n\
.END\n",
        );
        assert_eq!(circuit.inductors.len(), 1);
        circuit.inductors.i_prev[0] = 3.0e-3;
        circuit.inductors.i_prev_prev[0] = 2.2e-3;
        circuit.inductors.i_prev_prev_prev[0] = 1.1e-3;
        circuit.inductors.v_prev[0] = 0.4;
        let branch = circuit.num_nodes() + circuit.inductors.branch_indices[0] - 1;
        let mut candidate = vec![0.0; circuit.matrix_size()];
        candidate[branch] = 4.1e-3;
        let dt = 0.7e-9;
        let prev_dt = 0.9e-9;
        let prev_prev_dt = 1.1e-9;
        let inductance = circuit.inductors.inductances[0];

        for method in [
            IntegrationMethod::BackwardEuler,
            IntegrationMethod::Trapezoidal,
            IntegrationMethod::Gear2,
        ] {
            for trap_order in 1..=2 {
                let actual = Engine::inductor_ngspice_truncation_limit(
                    &circuit,
                    &candidate,
                    None,
                    TruncationStep::by_method(method, trap_order, dt, prev_dt),
                    (prev_dt, prev_prev_dt),
                    NgspiceTruncationTolerances {
                        reltol: 1.0e-3,
                        current_abstol: 1.0e-12,
                        charge_abstol: 1.0e-14,
                        trtol: 7.0,
                    },
                )
                .expect("a finite positive inductance yields a flux limit");

                let effective = Engine::effective_companion_method(method, trap_order);
                let coeff =
                    CompanionCoefficients::for_method_with_previous_step(effective, dt, prev_dt);
                let req = coeff.inductor_req(inductance, dt);
                let veq = coeff.inductor_veq(
                    inductance,
                    dt,
                    circuit.inductors.i_prev[0],
                    circuit.inductors.i_prev_prev[0],
                    circuit.inductors.v_prev[0],
                );
                let expected = Engine::ngspice_charge_truncation_limit(
                    ChargeSamples {
                        q_curr: inductance * candidate[branch],
                        q_prev: inductance * circuit.inductors.i_prev[0],
                        q_prev_prev: inductance * circuit.inductors.i_prev_prev[0],
                        q_prev_prev_prev: inductance * circuit.inductors.i_prev_prev_prev[0],
                        cq_curr: req * candidate[branch] - veq,
                        cq_prev: circuit.inductors.v_prev[0],
                    },
                    dt,
                    prev_dt,
                    prev_prev_dt,
                    effective,
                    trap_order,
                    NgspiceTruncationTolerances {
                        reltol: 1.0e-3,
                        current_abstol: 1.0e-12,
                        charge_abstol: 1.0e-14,
                        trtol: 7.0,
                    },
                )
                .expect("reference flux limit")
                .min(2.0 * dt);
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "method={method:?} order={trap_order}"
                );
            }
        }

        // The walk is the accepted-solution LTE authority for the deck once
        // it reports, and only then.
        assert!(Engine::ngspice_device_truncation_covers_transient_lte(
            &circuit,
            None,
            Some(1.0e-9),
            None,
            None,
            None,
            None,
            None,
            None,
        ));
        assert!(!Engine::ngspice_device_truncation_covers_transient_lte(
            &circuit, None, None, None, None, None, None, None, None,
        ));
    }

    #[test]
    fn inductor_truncation_includes_each_signed_mutual_flux_at_every_history_depth() {
        let deck = "Three windings\nV1 a 0 0\nL1 a 0 1u\nL2 b 0 4u\nL3 c 0 9u\n";
        let mut coupled = build_truncation_circuit(&format!(
            "{deck}K12 L1 L2 -0.5\nK13 L1 L3 0.25\n.tran 1n 10n\n.end\n"
        ));
        coupled.inductors.mutual_flux_terms = Engine::mutual_flux_terms(&coupled).unwrap();
        let mut independent = build_truncation_circuit(&format!("{deck}.tran 1n 10n\n.end\n"));
        // Give each independent winding the current that produces the same
        // total flux. M12 = -1 uH and M13 = 0.75 uH, in both directions.
        let equivalent = |[a, b, c]: [f64; 3]| [a - b + 0.75 * c, b - a / 4., c + a / 12.];
        let currents = [
            [0.004, 0.002, -0.003],
            [0.003, 0.001, 0.004],
            [0.002, -0.001, 0.005],
            [0.001, 0.002, 0.004],
        ];
        let prepare = |circuit: &mut crate::circuit::CircuitData,
                       [now, prev, older, oldest]: [[f64; 3]; 4]| {
            let mut candidate = vec![0.0; circuit.matrix_size()];
            for (i, &branch) in circuit.inductors.branch_indices.iter().enumerate() {
                candidate[circuit.num_nodes() + branch - 1] = now[i];
            }
            circuit.inductors.i_prev.copy_from_slice(&prev);
            circuit.inductors.i_prev_prev.copy_from_slice(&older);
            circuit.inductors.i_prev_prev_prev.copy_from_slice(&oldest);
            circuit.inductors.v_prev.copy_from_slice(&[0.4, -1.2, 0.3]);
            candidate
        };
        let trial = prepare(&mut coupled, currents);
        let reference = prepare(&mut independent, currents.map(equivalent));
        for method in [
            IntegrationMethod::BackwardEuler,
            IntegrationMethod::Trapezoidal,
            IntegrationMethod::Gear2,
        ] {
            let limit = |circuit: &crate::circuit::CircuitData, candidate: &[f64]| {
                Engine::inductor_ngspice_truncation_limit(
                    circuit,
                    candidate,
                    None,
                    TruncationStep::by_method(method, 2, 0.7e-9, 0.9e-9),
                    (0.9e-9, 1.1e-9),
                    NgspiceTruncationTolerances {
                        reltol: 1e-4,
                        current_abstol: 1e-12,
                        charge_abstol: 1e-14,
                        trtol: 7.0,
                    },
                )
                .unwrap()
            };
            let actual = limit(&coupled, &trial);
            let expected = limit(&independent, &reference);
            assert!(expected < 1.4e-9);
            assert!(
                (actual / expected - 1.0).abs() < 1e-11,
                "{method:?}: {actual} vs {expected}"
            );
        }
    }

    #[test]
    fn inductor_truncation_leaves_unprepared_or_singular_flux_to_the_generic_estimator() {
        let circuit = build_truncation_circuit(
            "Unprepared coupling keeps the generic estimator\n\
V1 a 0 0\n\
L1 a 0 1u\n\
L2 b 0 1u\n\
R2 b 0 50\n\
K12 L1 L2 0.9\n\
.TRAN 1n 10n\n\
.END\n",
        );
        assert_eq!(circuit.inductors.len(), 2);
        assert!(!circuit.coupled_inductor_pairs.is_empty());
        let perfect = build_truncation_circuit(
            "Singular flux\nL1 a 0 1u\nL2 b 0 1u\nK12 L1 L2 1\n.tran 1n 10n\n.end\n",
        );
        assert!(Engine::mutual_flux_terms(&perfect).is_none());
        let candidate = vec![1.0e-3; circuit.matrix_size()];
        assert!(
            Engine::inductor_ngspice_truncation_limit(
                &circuit,
                &candidate,
                None,
                TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, 1.0e-9, 1.0e-9),
                (1.0e-9, 1.0e-9),
                NgspiceTruncationTolerances {
                    reltol: 1.0e-3,
                    current_abstol: 1.0e-12,
                    charge_abstol: 1.0e-14,
                    trtol: 7.0
                }
            )
            .is_none(),
            "M*i_other is part of the coupled flux; the self-inductance walk must not claim it"
        );
        assert!(!Engine::ngspice_device_truncation_covers_transient_lte(
            &circuit,
            None,
            Some(1.0e-9),
            None,
            None,
            None,
            None,
            None,
            None,
        ));
    }

    #[test]
    fn zero_charge_diodes_report_an_unconstraining_limit_instead_of_vetoing_coverage() {
        let deck = "\
Chargeless diode clamp on an LC ladder
V1 in 0 0
L1 in n 10n
C1 n 0 1p
D1 n 0 dmod
.model dmod d
.TRAN 0.1n 5n
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let dt = 1.0e-10;
        let mut history =
            Engine::initialize_diode_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        history.accepted_dt_prev = dt;
        history.accepted_dt_prev_prev = dt;
        let node = circuit.get_node_by_name("n").expect("clamp node");
        let mut candidate = base.clone();
        candidate[node - 1] += 0.3;

        let limit = Engine::diode_ngspice_truncation_limit(
            &circuit,
            &candidate,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &history,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        )
        .expect("DIOtrunc walks CKTterr on a zero charge state too");
        assert!(
            limit >= 2.0 * dt,
            "a zero charge state cannot ask for a smaller step (limit={limit:e}, dt={dt:e})"
        );
        assert!(Engine::ngspice_device_truncation_covers_transient_lte(
            &circuit,
            Some(1.0e-9),
            Some(1.0e-9),
            None,
            None,
            Some(limit),
            None,
            None,
            None,
        ));
    }

    /// Walking the charge branches from the model instead of from the
    /// snapshot's branch topology must not weaken a charged legacy BJT: its
    /// junction charges still have to bind the step below the requested `dt`.
    #[test]
    fn charged_legacy_bjts_still_bind_the_transient_step() {
        let deck = "\
Charged BJT clamp on an LC ladder
V1 in 0 0
L1 in n 10n
C1 n 0 1p
Q1 n n 0 0 qmod
.model qmod npn cje=1p cjc=0.5p cjs=0.3p xcjc=0.5 tf=1n tr=10n
.TRAN 0.1n 5n
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let dt = 1.0e-10;
        let mut history =
            Engine::initialize_bjt_history(&circuit, &base, ReactiveHistorySeed::SolvedBias)
                .unwrap();
        history.accepted_dt_prev = dt;
        history.accepted_dt_prev_prev = dt;
        let node = circuit.get_node_by_name("n").expect("base node");
        for delta in [0.05, 0.3, 0.7] {
            let mut candidate = base.clone();
            candidate[node - 1] += delta;
            let limit = Engine::legacy_bjt_ngspice_truncation_limit(
                &circuit,
                &candidate,
                0.0,
                TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
                &history,
                &[],
                NgspiceTruncationTolerances {
                    reltol: 1.0e-3,
                    current_abstol: 1.0e-12,
                    charge_abstol: 1.0e-14,
                    trtol: 7.0,
                },
            )
            .expect("charged legacy BJT branches report a limit");
            assert!(
                limit < dt,
                "a charged junction slewing {delta} V in {dt:e} s must ask for a smaller step \
                 (limit={limit:e})"
            );
        }
    }

    #[test]
    fn zero_charge_bjts_report_an_unconstraining_limit_instead_of_vetoing_coverage() {
        let deck = "\
Chargeless BJT clamp on an LC ladder
V1 in 0 0
L1 in n 10n
C1 n 0 1p
Q1 n n 0 0 qmod
.model qmod npn
.TRAN 0.1n 5n
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let dt = 1.0e-10;
        let mut history =
            Engine::initialize_bjt_history(&circuit, &base, ReactiveHistorySeed::SolvedBias)
                .unwrap();
        history.accepted_dt_prev = dt;
        history.accepted_dt_prev_prev = dt;
        let node = circuit.get_node_by_name("n").expect("clamp node");
        let mut candidate = base.clone();
        candidate[node - 1] += 0.3;

        let limit = Engine::bjt_ngspice_truncation_limit(
            &circuit,
            &candidate,
            0.0,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &history,
            &[],
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        )
        .expect("BJTtrunc walks CKTterr on a zero charge state too");
        assert!(
            limit >= 2.0 * dt,
            "a zero charge state cannot ask for a smaller step (limit={limit:e}, dt={dt:e})"
        );
        assert!(Engine::ngspice_device_truncation_covers_transient_lte(
            &circuit,
            Some(1.0e-9),
            Some(1.0e-9),
            Some(limit),
            None,
            None,
            None,
            None,
            None,
        ));
    }

    #[test]
    fn zero_charge_jfets_report_an_unconstraining_limit_instead_of_vetoing_coverage() {
        let deck = "\
Chargeless JFET clamp on an LC ladder
V1 in 0 0
L1 in n 10n
C1 n 0 1p
J1 n n 0 jmod
.model jmod njf
.TRAN 0.1n 5n
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let dt = 1.0e-10;
        let mut history =
            Engine::initialize_jfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        history.accepted_dt_prev = dt;
        history.accepted_dt_prev_prev = dt;
        let node = circuit.get_node_by_name("n").expect("clamp node");
        let mut candidate = base.clone();
        candidate[node - 1] += 0.3;

        let limit = Engine::jfet_ngspice_truncation_limit(
            &circuit,
            &candidate,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &history,
            false,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        )
        .expect("JFETtrunc walks CKTterr on a zero charge state too");
        assert!(
            limit >= 2.0 * dt,
            "a zero charge state cannot ask for a smaller step (limit={limit:e}, dt={dt:e})"
        );
        assert!(Engine::ngspice_device_truncation_covers_transient_lte(
            &circuit,
            Some(1.0e-9),
            Some(1.0e-9),
            None,
            Some(limit),
            None,
            None,
            None,
            None,
        ));
    }

    #[test]
    fn zero_charge_mosfets_report_an_unconstraining_limit_instead_of_vetoing_coverage() {
        // MOS6 has no TOX-derived oxide capacitance (mos6temp.c zeroes
        // MOS6oxideCapFactor unless TOX is given) and no overlap capacitance
        // defaults, so every Meyer half and overlap term here is exactly zero
        // while MOS6trunc still walks qgs/qgd/qgb.
        let deck = "\
Chargeless MOSFET clamp on an LC ladder
V1 in 0 0
L1 in n 10n
C1 n 0 1p
M1 n n 0 0 mmod W=10u L=1u
.model mmod nmos level=6
.TRAN 0.1n 5n
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let dt = 1.0e-10;
        let mut history =
            Engine::initialize_mosfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        history.accepted_dt_prev = dt;
        history.accepted_dt_prev_prev = dt;
        let node = circuit.get_node_by_name("n").expect("clamp node");
        let mut candidate = base.clone();
        candidate[node - 1] += 0.3;

        let limit = Engine::mosfet_ngspice_truncation_limit(
            &circuit,
            &candidate,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &history,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
            None,
        )
        .expect("MOS6trunc walks CKTterr on a zero charge state too");
        assert!(
            limit >= 2.0 * dt,
            "a zero charge state cannot ask for a smaller step (limit={limit:e}, dt={dt:e})"
        );
        assert!(Engine::ngspice_device_truncation_covers_transient_lte(
            &circuit,
            Some(1.0e-9),
            Some(1.0e-9),
            None,
            None,
            None,
            Some(limit),
            None,
            None,
        ));
    }

    #[test]
    fn zero_charge_vdmoses_report_an_unconstraining_limit_instead_of_vetoing_coverage() {
        // All seven walked VDMOS branches are already identically zero on the
        // LEVEL=18 defaults, so the card carries no parameters: LEVEL=18 zeroes
        // CGS0/CGD0/CDS and routes the gate charge through the Meyer model,
        // whose deep-cutoff branch returns zero Cgs/Cgd because a grounded gate
        // sits far below the default threshold, and the overlap, body-junction
        // and body-diode capacitances all default to zero with no AS/AD/PS/PD on
        // the instance. Any parameter added here would be decoration.
        let deck = "\
Chargeless VDMOS clamp on an LC ladder
V1 in 0 0
VG g 0 0
L1 in n 10n
C1 n 0 1p
M1 n g 0 0 vtrunc W=1 L=1u
.MODEL vtrunc NMOS LEVEL=18
.TRAN 0.1n 5n
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");
        let dt = 1.0e-10;
        let mut history = Engine::initialize_vdmos_history(&circuit, &base);
        history.accepted_dt_prev = dt;
        history.accepted_dt_prev_prev = dt;
        let node = circuit.get_node_by_name("n").expect("clamp node");
        let mut candidate = base.clone();
        candidate[node - 1] += 0.3;

        let limit = Engine::vdmos_ngspice_truncation_limit(
            &circuit,
            &candidate,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &history,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        )
        .expect("VDMOStrunc walks CKTterr on a zero charge state too");
        assert!(
            limit >= 2.0 * dt,
            "a zero charge state cannot ask for a smaller step (limit={limit:e}, dt={dt:e})"
        );
        assert!(Engine::ngspice_device_truncation_covers_transient_lte(
            &circuit,
            Some(1.0e-9),
            Some(1.0e-9),
            None,
            None,
            None,
            None,
            Some(limit),
            None,
        ));
    }

    #[test]
    fn shared_capacitor_truncation_is_bit_identical_and_state_ordered() {
        let mut deck = String::from("Shared capacitor truncation\nV1 n 0 0\n");
        for index in 0..1500 {
            deck.push_str(&format!(
                "C{} n 0 {:.17e}\n",
                index + 1,
                (index + 1) as Value * 1.0e-12
            ));
        }
        deck.push_str(".TRAN 1n 10n\n.END\n");
        let mut circuit = build_truncation_circuit(&deck);
        for index in 0..circuit.capacitors.len() {
            let scale = (index + 1) as Value;
            circuit.capacitors.v_prev[index] = 0.25 + scale * 1.0e-4;
            circuit.capacitors.v_prev_prev[index] = -0.1 + scale * 2.0e-4;
            circuit.capacitors.v_prev_prev_prev[index] = -0.2 - scale * 1.0e-4;
            circuit.capacitors.i_prev[index] = scale * 3.0e-9;
        }
        let mut candidate = vec![0.0; circuit.matrix_size()];
        let node = circuit.get_node_by_name("n").expect("node exists");
        candidate[node - 1] = 0.8;
        let dt = 0.7e-9;
        let prev_dt = 0.9e-9;
        let prev_prev_dt = 1.1e-9;
        let method = IntegrationMethod::Trapezoidal;
        let trap_order = 2;
        let interpolation = Some((0.01, 1e-6));
        let step = TruncationStep::by_method(method, trap_order, dt, prev_dt);
        let tolerances = NgspiceTruncationTolerances {
            reltol: 1.0e-3,
            current_abstol: 1.0e-12,
            charge_abstol: 1.0e-14,
            trtol: 7.0,
        };
        let run = |circuit: &crate::circuit::CircuitData| {
            assert!(Engine::shares_capacitor_truncation(circuit));
            let (mut serial, mut shared) = (Vec::new(), Vec::new());
            let serial_limit = Engine::capacitor_ngspice_truncation_limit(
                circuit,
                &candidate,
                interpolation,
                step,
                (prev_dt, prev_prev_dt),
                tolerances,
                Some(&mut serial),
            );
            let shared_limit = Engine::shared_capacitor_ngspice_truncation_limit(
                &rspice_matrix::SharedTeam::new(3),
                circuit,
                &candidate,
                interpolation,
                step,
                (prev_dt, prev_prev_dt),
                tolerances,
                &mut shared,
            );
            assert_eq!(
                shared_limit.map(Value::to_bits),
                serial_limit.map(Value::to_bits)
            );
            let bits = |states: Vec<CapacitorAcceptedState>| -> Vec<_> {
                let bits = |state: CapacitorAcceptedState| {
                    (state.voltage.to_bits(), state.current.to_bits())
                };
                states.into_iter().map(bits).collect()
            };
            (bits(serial), bits(shared))
        };

        let (serial, shared) = run(&circuit);
        assert_eq!(shared, serial);

        // A capacitor of zero farads sets no limit and carries no current,
        // but has a state like any other.
        let without = 700;
        circuit.capacitors.capacitances[without] = 0.0;
        circuit.capacitors.i_prev[without] = 0.0;
        let (serial_without, mut shared) = run(&circuit);
        assert_eq!(shared, serial_without);
        let (voltage, current) = shared[without];
        assert_eq!(voltage, 0.8_f64.to_bits());
        assert_eq!(Value::from_bits(current), 0.0);
        shared[without] = serial[without];
        assert_eq!(shared, serial);
    }

    #[test]
    fn legacy_bsim_truncation_controls_body_junction_charge() {
        for level in [4, 5] {
            for (kind, p) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                for cbs in [0.0, 1e-9] {
                    // Negligible oxide charge isolates the body junction. The
                    // old gate-only LTE walk returned 2*dt for both circuits.
                    let circuit = build_truncation_circuit(&format!(
                        "BSIM junction LTE\nRD d 0 1k\nRG g 0 1k\nRS s 0 1k\nRB b 0 1k\nM1 d g s b mm W=1u L=1u\n.model mm {kind}(LEVEL={level} TOX=1e12 VBB=-5 VFB=-.7 PHI=.6 K1=0 CBS={cbs} PB=1 MJ=.5)\n.options rspice_dialect=ngspice\n.end\n"
                    ));
                    let initial = vec![0.0; circuit.matrix_size()];
                    let mut history = Engine::initialize_mosfet_history(
                        &circuit,
                        &initial,
                        crate::engine::transient::state::ReactiveHistorySeed::SolvedBias,
                    );
                    history.accepted_dt_prev = 1e-6;
                    history.accepted_dt_prev_prev = 1e-6;
                    let mut candidate = initial;
                    candidate[circuit.get_node_by_name("b").unwrap() - 1] = p * -0.5;
                    let limit = Engine::mosfet_ngspice_truncation_limit(
                        &circuit,
                        &candidate,
                        TruncationStep::by_method(IntegrationMethod::Gear2, 2, 1e-6, 1e-6),
                        &history,
                        NgspiceTruncationTolerances {
                            reltol: 1e-6,
                            current_abstol: 1e-15,
                            charge_abstol: 1e-18,
                            trtol: 1.0,
                        },
                        None,
                    )
                    .unwrap();
                    if cbs == 0.0 {
                        assert_eq!(limit, 2e-6);
                    } else {
                        assert!(limit < 0.5e-6, "body charge escaped LTE: {limit}");
                    }
                }
            }
        }
    }

    fn build_truncation_circuit(deck: &str) -> crate::circuit::CircuitData {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        engine.build_circuit(&netlist).expect("circuit builds")
    }

    #[test]
    fn family_charge_truncation_lte_shortcuts_do_not_cover_mixed_vdmos_decks() {
        let bjt_and_vdmos = "\
Mixed BJT and VDMOS LTE coverage
VC c 0 0
VB b 0 0
VD d 0 0
VG g 0 0
VS s 0 0
Q1 c b 0 QB
M1 d g s 0 VM W=1 L=1u
.MODEL QB NPN IS=1e-15 BF=100 CJE=1p
.MODEL VM NMOS LEVEL=18 VTO=100 CGDO=1e-12 CGSO=0 CGBO=0 CBD=0 CBS=0
.OP
.END
";
        let circuit = build_truncation_circuit(bjt_and_vdmos);
        assert!(
            !Engine::bjt_charge_truncation_covers_transient_lte(&circuit, Some(1.0e-9)),
            "BJT-family LTE shortcut must not hide generic LTE when a VDMOS is also present"
        );

        let jfet_and_vdmos = "\
Mixed JFET and VDMOS LTE coverage
VD d 0 0
VG g 0 0
VS s 0 0
VJD jd 0 0
VJG jg 0 0
VJS js 0 0
J1 jd jg js JM
M1 d g s 0 VM W=1 L=1u
.MODEL JM NJF LEVEL=2 BETA=1e-12 VT0=-2 LAMBDA=0 VBI=1
.MODEL VM NMOS LEVEL=18 VTO=100 CGDO=1e-12 CGSO=0 CGBO=0 CBD=0 CBS=0
.OP
.END
";
        let circuit = build_truncation_circuit(jfet_and_vdmos);
        assert!(
            !Engine::jfet_charge_truncation_covers_transient_lte(&circuit, Some(1.0e-9)),
            "JFET-family LTE shortcut must not hide generic LTE when a VDMOS is also present"
        );

        let mosfet_and_vdmos = "\
Mixed MOSFET and VDMOS LTE coverage
VD d 0 0
VG g 0 0
VS s 0 0
VMD md 0 0
VMG mg 0 0
VMS ms 0 0
M0 md mg ms 0 MM W=1u L=1u
M1 d g s 0 VM W=1 L=1u
.MODEL MM NMOS LEVEL=1 VTO=1 KP=1e-3
.MODEL VM NMOS LEVEL=18 VTO=100 CGDO=1e-12 CGSO=0 CGBO=0 CBD=0 CBS=0
.OP
.END
";
        let circuit = build_truncation_circuit(mosfet_and_vdmos);
        assert!(
            !Engine::mosfet_charge_truncation_covers_transient_lte(&circuit, Some(1.0e-9)),
            "MOSFET-family LTE shortcut must not hide generic LTE when a VDMOS is also present"
        );
    }

    /// The native walks enumerate fixed per-family charge vectors, and an
    /// authored `ddt` operand is in none of them. A deck that carries one is
    /// therefore not covered however complete the native limits are.
    #[test]
    #[cfg(feature = "veriloga-model-diode-cmc")]
    fn a_veriloga_charge_denies_the_native_families_lte_coverage() {
        let native_only = "\
Native capacitor alone
V1 a 0 1
R1 a b 1k
C1 b 0 1p
.OP
.END
";
        let circuit = build_truncation_circuit(native_only);
        assert!(
            Engine::ngspice_device_truncation_covers_transient_lte(
                &circuit,
                Some(1.0e-9),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ),
            "a native-only deck keeps the charge-truncation shortcut"
        );

        let with_authored_charge = "\
Native capacitor beside a generated Verilog-A charge
V1 a 0 1
R1 a b 1k
C1 b 0 1p
XD1 b 0 diode_cmc
.OP
.END
";
        let circuit = build_truncation_circuit(with_authored_charge);
        assert!(
            circuit.has_any_veriloga_devices(),
            "the deck under test must actually carry a Verilog-A instance"
        );
        assert!(
            !Engine::ngspice_device_truncation_covers_transient_lte(
                &circuit,
                Some(1.0e-9),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ),
            "a Verilog-A charge nobody estimated must not be covered by the native families"
        );
        // The authored charge reporting its own limit is what restores
        // coverage: the deck is controlled again, on the same terms as the
        // native families beside it.
        assert!(
            Engine::ngspice_device_truncation_covers_transient_lte(
                &circuit,
                Some(1.0e-9),
                None,
                None,
                None,
                None,
                None,
                None,
                Some(1.0e-9),
            ),
            "an estimated Verilog-A charge restores the charge-truncation shortcut"
        );
    }

    /// A module with no `ddt` operand has no charge for a step to be held to.
    /// Reporting that as a missing bound rather than an unconstraining one
    /// denies the deck coverage it is entitled to and drops it onto voltage
    /// LTE, which cost nine Verilog-A transient decks their convergence.
    #[test]
    #[cfg(feature = "veriloga")]
    fn a_chargeless_veriloga_deck_reports_an_unconstraining_bound_not_a_missing_one() {
        let chargeless = "\
An authored one-port with no ddt operand
V1 a 0 1
R1 a b 1k
R2 b 0 1k
.OP
.END
";
        let circuit = build_truncation_circuit(chargeless);
        let dt = 1.0e-9;
        let limit = Engine::runtime_veriloga_ngspice_truncation_limit(
            &circuit,
            RuntimeChargeWalk::default(),
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            dt,
            dt,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        );
        assert_eq!(
            limit,
            Some(2.0 * dt),
            "a deck with no runtime charge must bound nothing rather than refuse a bound"
        );
    }

    /// A mixed module's host keeps the charges of the step it solved last.
    /// Where it kept none, the estimate refuses for the deck: an unconstraining
    /// bound would leave the step to nobody. A module with nothing to estimate
    /// has nothing to keep and bounds nothing.
    #[test]
    #[cfg(feature = "veriloga")]
    fn a_mixed_module_without_a_solved_step_has_no_estimate() {
        let dt = 1.0e-9;
        for (body, expected) in [("ddt(1p*V(p))", None), ("1u*V(p)", Some(2.0 * dt))] {
            let mut circuit =
                build_truncation_circuit("one node\nV1 a 0 1\nR1 a 0 1k\n.OP\n.END\n");
            let source = format!(
                "module m(p); inout p; electrical p; reg q; initial q=0; always #7 q=~q;\n\
                 analog I(p)<+{body};\nendmodule\n"
            );
            circuit.mixed_signal_hosts.push(
                crate::xspice::verilog::MixedSignalHost::compile(
                    &source,
                    None,
                    "x1",
                    &[1],
                    crate::xspice::event_scheduler::SchedulerLimits::default(),
                )
                .unwrap(),
            );
            let limit = Engine::runtime_veriloga_ngspice_truncation_limit(
                &circuit,
                RuntimeChargeWalk::default(),
                TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
                dt,
                dt,
                NgspiceTruncationTolerances {
                    reltol: 1.0e-3,
                    current_abstol: 1.0e-12,
                    charge_abstol: 1.0e-14,
                    trtol: 7.0,
                },
            );
            assert_eq!(limit, expected, "{body}");
        }
    }

    /// Coverage is decided per route, not per value. The table is the whole
    /// contract: a route that cannot form its charges refuses for the deck,
    /// and a route with no instances never answers on the other's behalf.
    #[test]
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    fn veriloga_route_bounds_merge_per_route_not_per_value() {
        use VerilogaRouteBound::{Absent, Bounded, Unformed};

        let dt = 1.0e-9;
        for (generated, runtime, expected, why) in [
            (
                Absent,
                Absent,
                Some(2.0 * dt),
                "neither route carries an instance, so nothing is estimated and nothing is refused",
            ),
            (
                Bounded(3.0e-10),
                Absent,
                Some(3.0e-10),
                "the only route with instances decides the bound",
            ),
            (
                Absent,
                Bounded(4.0e-10),
                Some(4.0e-10),
                "the only route with instances decides the bound, either way round",
            ),
            (
                Bounded(3.0e-10),
                Bounded(4.0e-10),
                Some(3.0e-10),
                "two bounded routes take the tighter bound",
            ),
            (
                Unformed,
                Absent,
                None,
                "an absent route must not mask a route that could not form its charges",
            ),
            (
                Unformed,
                Bounded(4.0e-10),
                None,
                "a bounded route must not mask a route that could not form its charges",
            ),
            (
                Absent,
                Unformed,
                None,
                "the refusal counts from either route",
            ),
            (Unformed, Unformed, None, "neither route formed its charges"),
        ] {
            assert_eq!(
                Engine::merge_veriloga_route_bounds(dt, generated, runtime),
                expected,
                "{generated:?} + {runtime:?}: {why}"
            );
        }
    }

    #[test]
    fn b3soi_truncation_ignores_qth_like_ngspice_b3soiddtrunc() {
        let deck = "\
B3SOIDD qth truncation coverage
VD d 0 5
VG g 0 1.2
VS s 0 0
VE e 0 0
M1 d g s e n1 w=4u l=1u
.MODEL n1 NMOS LEVEL=56 SHMOD=1 RTH0=0.1 CTH0=1 CAPMOD=2
.OP
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");

        let mut history = Engine::initialize_b3soi_history(&circuit, &base);
        let dt = 1.0e-9;
        history.accepted_dt_prev = dt;
        history.accepted_dt_prev_prev = dt;

        let temp = circuit
            .get_node_by_name("m1.__temp.internal")
            .expect("self-heating temp node");
        let mut candidate = base.clone();
        candidate[temp - 1] = 100.0;

        let limit = Engine::b3soi_ngspice_truncation_limit(
            &circuit,
            &candidate,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &history,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        )
        .expect("unchanged qg/qb/qd still yields the default 2*dt bound");

        assert!(
            (limit - 2.0 * dt).abs() <= 1.0e-18,
            "B3SOIDDtrunc should ignore qth-only changes; got limit {limit:.9e}"
        );
    }

    #[test]
    fn vdmos_charge_history_participates_in_device_truncation_limit() {
        let deck = "\
VDMOS truncation coverage
VD d 0 0
VG g 0 0
VS s 0 0
M1 d g s 0 VTRUNC W=1 L=1u
.MODEL VTRUNC NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGDO=1e-9
+ CGSO=0
+ CGBO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.OP
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");

        let mut bjt_history =
            Engine::initialize_bjt_history(&circuit, &base, ReactiveHistorySeed::SolvedBias)
                .unwrap();
        let mut jfet_history =
            Engine::initialize_jfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut diode_history =
            Engine::initialize_diode_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut mosfet_history =
            Engine::initialize_mosfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut vdmos_history = Engine::initialize_vdmos_history(&circuit, &base);
        let dt = 1.0e-9;
        bjt_history.accepted_dt_prev = dt;
        bjt_history.accepted_dt_prev_prev = dt;
        jfet_history.accepted_dt_prev = dt;
        jfet_history.accepted_dt_prev_prev = dt;
        diode_history.accepted_dt_prev = dt;
        diode_history.accepted_dt_prev_prev = dt;
        mosfet_history.accepted_dt_prev = dt;
        mosfet_history.accepted_dt_prev_prev = dt;
        vdmos_history.accepted_dt_prev = dt;
        vdmos_history.accepted_dt_prev_prev = dt;

        let gate = circuit.get_node_by_name("g").expect("gate node");
        let mut candidate = base.clone();
        candidate[gate - 1] = 1.0;

        let limit = Engine::ngspice_device_truncation_limit(
            &circuit,
            &candidate,
            0.0,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &bjt_history,
            &[],
            &jfet_history,
            &diode_history,
            &mosfet_history,
            &vdmos_history,
            false,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        );

        assert!(
            limit.is_some_and(|limit| limit.is_finite() && limit > 0.0),
            "VDMOS-only charge deck must contribute a truncation limit, got {limit:?}"
        );
    }

    /// LEVEL=260 runs on the generated ekv_va. The deck's only charge is this
    /// transistor's, and the step has to be held to it: a device whose charges
    /// sit outside timestep control lets the same deck accept steps its own
    /// accuracy does not support.
    #[cfg(feature = "veriloga-model-ekv-va")]
    #[test]
    fn ekv26_charge_history_participates_in_device_truncation_limit() {
        let deck = "\
EKV26 truncation coverage
.OPTIONS TEMP=27
.MODEL n NMOS LEVEL=260 TNOM=27 COX=4.379e-3 XJ=22.53n VTO=570.6m TCV=1.194m \
        GAMMA=670.7m PHI=450m KP=232.1u BEX=-1.828 E0=42.216MEG UCRIT=3.146E6 \
        LAMBDA=228.3m DL=-60.86n DW=-209.7n WETA=2.001 LETA=264.6m AVTO=0
M1 d g s b n W=10u L=1u AS=0 AD=0 PS=0 PD=0
VD d 0 1
VG g 0 0.8
VS s 0 0
VB b 0 -1
.OP
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");

        let mut bjt_history =
            Engine::initialize_bjt_history(&circuit, &base, ReactiveHistorySeed::SolvedBias)
                .unwrap();
        let mut jfet_history =
            Engine::initialize_jfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut diode_history =
            Engine::initialize_diode_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut mosfet_history =
            Engine::initialize_mosfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut vdmos_history = Engine::initialize_vdmos_history(&circuit, &base);
        let dt = 1.0e-9;
        bjt_history.accepted_dt_prev = dt;
        bjt_history.accepted_dt_prev_prev = dt;
        jfet_history.accepted_dt_prev = dt;
        jfet_history.accepted_dt_prev_prev = dt;
        diode_history.accepted_dt_prev = dt;
        diode_history.accepted_dt_prev_prev = dt;
        mosfet_history.accepted_dt_prev = dt;
        mosfet_history.accepted_dt_prev_prev = dt;
        vdmos_history.accepted_dt_prev = dt;
        vdmos_history.accepted_dt_prev_prev = dt;

        let gate = circuit.get_node_by_name("g").expect("gate node");
        let mut candidate = base.clone();
        candidate[gate - 1] += 0.1;

        let limit = Engine::ngspice_device_truncation_limit(
            &circuit,
            &candidate,
            0.0,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &bjt_history,
            &[],
            &jfet_history,
            &diode_history,
            &mosfet_history,
            &vdmos_history,
            false,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        );

        assert!(
            limit.is_some_and(|limit| limit.is_finite() && limit > 0.0),
            "EKV26-only charge deck must contribute a truncation limit, got {limit:?}"
        );
    }

    #[test]
    fn jfet2_cds_history_participates_even_when_gate_charge_is_suppressed() {
        let deck = "\
JFET2 CDS truncation coverage
VD d 0 0
VG g 0 0
VS s 0 0
J1 d g s PS area=1
.MODEL PS NJF(level=2 beta=1e-12 vt0=-2 lambda=0 vbi=1 is=1e-18 n=1 \
              cgs=0 cgd=0 cds=1e-9)
.OP
.END
";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let base = engine
            .solve_dc_operating_point(&netlist, &mut circuit, &mut matrix)
            .expect("operating point converges");

        let mut bjt_history =
            Engine::initialize_bjt_history(&circuit, &base, ReactiveHistorySeed::SolvedBias)
                .unwrap();
        let mut jfet_history =
            Engine::initialize_jfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut diode_history =
            Engine::initialize_diode_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut mosfet_history =
            Engine::initialize_mosfet_history(&circuit, &base, ReactiveHistorySeed::SolvedBias);
        let mut vdmos_history = Engine::initialize_vdmos_history(&circuit, &base);
        let dt = 1.0e-9;
        bjt_history.accepted_dt_prev = dt;
        bjt_history.accepted_dt_prev_prev = dt;
        jfet_history.accepted_dt_prev = dt;
        jfet_history.accepted_dt_prev_prev = dt;
        diode_history.accepted_dt_prev = dt;
        diode_history.accepted_dt_prev_prev = dt;
        mosfet_history.accepted_dt_prev = dt;
        mosfet_history.accepted_dt_prev_prev = dt;
        vdmos_history.accepted_dt_prev = dt;
        vdmos_history.accepted_dt_prev_prev = dt;

        let drain = circuit.get_node_by_name("d").expect("drain node");
        let mut candidate = base.clone();
        candidate[drain - 1] = 1.0;

        let limit = Engine::ngspice_device_truncation_limit(
            &circuit,
            &candidate,
            0.0,
            TruncationStep::by_method(IntegrationMethod::Trapezoidal, 1, dt, dt),
            &bjt_history,
            &[],
            &jfet_history,
            &diode_history,
            &mosfet_history,
            &vdmos_history,
            true,
            NgspiceTruncationTolerances {
                reltol: 1.0e-3,
                current_abstol: 1.0e-12,
                charge_abstol: 1.0e-14,
                trtol: 7.0,
            },
        );

        assert!(
            limit.is_some_and(|limit| limit.is_finite() && limit > 0.0),
            "JFET2 CDS charge must contribute a truncation limit independently of gate-charge suppression, got {limit:?}"
        );
    }
}
