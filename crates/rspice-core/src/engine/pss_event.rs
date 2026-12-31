//! Event shooting: the periodic steady state of a switched analog circuit,
//! solved on the transient engine itself.
//!
//! The period map is a transient segment, not a second integrator. A live
//! image of the circuit is taken at a quiet boundary `t0` in the last
//! stabilization period; the shooting coordinates `z` are written into it;
//! the transient engine runs over a locked mesh for one period, cutting the
//! step where an ideal switch crosses its threshold or a logic input its
//! level, and refining a Verilog-A event as a run does; and the image at
//! `t0 + T` is read back. Hysteretic switches, runtime Verilog-A modules
//! with events, retained variables or integrators, and the logic special
//! functions (gates, Schmitt triggers, flip-flops, counters) take part
//! through the state their own image carries, with no second state-map
//! implementation for any of them.
//!
//! Native shooting keeps every circuit it admits. A circuit it refuses only
//! for a switch's hysteresis state, a runtime Verilog-A module's state or a
//! logic special function's state comes here; a running HDL host, the other
//! code models and every other family keep native shooting's refusal.
//!
//! - [`basis`]: `z`, the continuous coordinates, and `σ`, the discrete state
//!   held fixed by the inner iteration.
//! - [`boundary`]: the quiet boundary and the nominal mesh.
//! - [`newton`]: the period map and the inner Newton iteration on `z`.
//! - [`certify`]: the mesh, linearization and event-margin checks an orbit
//!   passes before it is published.
//! - [`pac`]: PAC, and PXF through it, on the orbit in the time domain.
//! - [`forced`]: the orbit's periodic response to a small-signal input on
//!   the period map's recurrence, which moves each switch's instant with it.
//! - [`pnoise`]: PNOISE on the orbit, by the transposed recurrence.
//! - [`stb`]: `.STB FROM=PSS`, the loop gain at a probe, on the forced
//!   recurrence.
//! - [`monodromy`]: the linearized period's map, reduced once for every
//!   frequency's periodicity solve.
//! - [`variational`]: the period map's exact Jacobian, by the variational
//!   recurrence of the accepted steps with the switches' saltations.

mod basis;
mod boundary;
mod certify;
mod forced;
mod instances;
mod mesh;
mod monodromy;
mod newton;
mod pac;
mod pnoise;
mod samples;
mod stb;
mod variational;

use crate::abort_signal::AbortSignal;
use crate::analysis::pss::{PeriodicWaveform, PssResult};
use crate::analysis::whole_turns::hertz;
use crate::analysis::{FloquetOrbitKind, FloquetSpectrumEvidence, PssConfig};
use crate::circuit::SteadyDrive;
use crate::engine::transient::state_capture::{
    AcceptedPointObserver, AcceptedStep, CapturedTransientState,
};
use crate::engine::{Engine, PssAnalysisResult, SimulationError, UnsupportedCapabilityError};
use crate::identity::AnalysisKind;
use crate::{CircuitData, Netlist, Value};
use basis::ShootingBasis;
use certify::RebuiltPeriod;
use newton::Orbit;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const DISCRETE_STATE_NOT_PERIODIC: &str = "analysis.pss.discrete_state_not_periodic";
const NO_QUIET_BOUNDARY: &str = "analysis.pss.no_quiet_boundary";
const EVENT_GRAZING: &str = "analysis.pss.event_grazing";
const EVENT_ORDER_AMBIGUOUS: &str = "analysis.pss.event_order_ambiguous";
const EVENT_STRUCTURE_UNSTABLE: &str = "analysis.pss.event_structure_unstable";
const OPAQUE_MODEL_STATE: &str = "analysis.pss.opaque_model_state";
const LINEARIZATION_UNCERTIFIED: &str = "analysis.pss.linearization_uncertified";
const MESH_UNCERTIFIED: &str = "analysis.pss.mesh_uncertified";
const EVENT_AUTONOMOUS: &str = "analysis.pss.event_autonomous";
/// A periodic small-signal analysis asked of an orbit event shooting solved.
pub(in crate::engine) const EVENT_CARRIER: &str = "analysis.periodic.event_carrier";
/// Every coordinate name of an event orbit's retained state starts with
/// this, so a retained operating point names the engine that solved it.
pub(in crate::engine) const EVENT_BASIS_PREFIX: &str = "event:";

/// How many instants of the last stabilization period are offered as the
/// boundary.
const BOUNDARY_CANDIDATES: usize = 16;
/// How many periods the outer iteration advances the discrete state before
/// it refuses an orbit whose discrete state does not come back.
const DISCRETE_ITERATIONS: usize = 8;
/// The Newton tolerances of every step of a traversal, relative and as a
/// fraction of the run's absolute tolerances. The period map must be a
/// smooth function of the coordinates for its Newton iteration and its
/// finite-difference columns: a step left at the transient's own tolerance
/// (1e-3 relative, 1 uV) moves by as much as a column's perturbation.
const TRAVERSAL_RELTOL: Value = 1.0e-6;
const TRAVERSAL_ABSTOL_FRACTION: Value = 1.0e-3;

/// A solved and certified event orbit.
#[derive(Debug)]
pub(in crate::engine) struct EventPss {
    pub(in crate::engine) analysis: PssAnalysisResult,
    /// The coordinate names, each led by [`EVENT_BASIS_PREFIX`].
    pub(in crate::engine) basis: Vec<String>,
    /// The converged coordinates at the boundary.
    pub(in crate::engine) state: Vec<Value>,
    pub(in crate::engine) certification: EventCertification,
    /// What the small-signal analyses on this orbit share, where the PSS
    /// formed it as they would.
    pub(in crate::engine) orbit: EventOrbitCache,
}

/// What every small-signal analysis on one event-shooting PSS reads alike:
/// the stabilized boundary its orbit is laid out at, and the period the
/// retained coordinates rebuild from there. The PSS, or else the first
/// analysis, forms each once; every analysis after it takes a copy of its
/// own rather than stabilizing the circuit again from its DC point.
#[derive(Clone, Default)]
pub(in crate::engine) struct EventOrbitCache(Arc<Mutex<Option<SharedOrbit>>>);

#[derive(Clone)]
struct SharedOrbit {
    prepared: Prepared,
    rebuilt: Option<RebuiltPeriod>,
}

impl EventOrbitCache {
    fn holding(prepared: Prepared) -> Self {
        Self(Arc::new(Mutex::new(Some(SharedOrbit {
            prepared,
            rebuilt: None,
        }))))
    }

    fn kept(&self) -> MutexGuard<'_, Option<SharedOrbit>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for EventOrbitCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("EventOrbitCache")
    }
}

/// A copy of what a point's analyses would form again is no part of the
/// point: two points are equal whatever either has kept.
impl PartialEq for EventOrbitCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// The period `operating_point`'s retained coordinates rebuild at
/// `prepared`'s boundary: a copy of the one an earlier analysis on the point
/// rebuilt, else rebuilt here ([`pac::reproduce_boundary`]) and kept.
fn shared_rebuilt(
    operating_point: &crate::engine::PssOperatingPoint,
    orbit: &Orbit<'_>,
    prepared: &Prepared,
    analysis: AnalysisKind,
) -> Result<RebuiltPeriod, SimulationError> {
    let cache = operating_point.event_orbit();
    if let Some(rebuilt) = cache.kept().as_ref().and_then(|kept| kept.rebuilt.clone()) {
        return Ok(rebuilt);
    }
    let rebuilt = pac::reproduce_boundary(
        orbit,
        &prepared.image,
        operating_point.shooting_state(),
        &operating_point.analysis().mesh,
        analysis,
    )?;
    if let Some(kept) = cache.kept().as_mut()
        && kept.rebuilt.is_none()
    {
        kept.rebuilt = Some(rebuilt.clone());
    }
    Ok(rebuilt)
}

/// What certified an event orbit.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::engine) struct EventCertification {
    /// The boundary's phase in the period.
    pub(in crate::engine) boundary_phase: Value,
    /// Periods the outer iteration advanced the discrete state.
    pub(in crate::engine) discrete_iterations: usize,
    /// Times the mesh was bisected.
    pub(in crate::engine) mesh_refinements: usize,
    /// The finest mesh's error, extrapolated by Richardson's rule from its
    /// deviations from its bisections, in transient tolerances.
    pub(in crate::engine) mesh_error: Value,
    /// The worst relative miss of `Φ` along a seeded direction.
    pub(in crate::engine) linearization_miss: Value,
    /// The smallest gap between state-dependent events of different sources.
    pub(in crate::engine) min_event_gap: Option<Value>,
    /// The orbit's events: the quantity and its phase in the period.
    pub(in crate::engine) events: Vec<(String, Value)>,
}

/// The typed refusals event shooting gives.
struct Refusal;

impl Refusal {
    fn refusal(token: &'static str, detail: String) -> SimulationError {
        UnsupportedCapabilityError::new(token, detail)
            .for_analysis_kind(AnalysisKind::Pss)
            .into()
    }

    /// A change of `coordinate` (of the whole start when `None`) that no
    /// step short enough keeps the orbit's events through.
    fn grazing_under_perturbation(coordinate: Option<&str>) -> SimulationError {
        let change = coordinate.map_or_else(
            || "the state the period starts from".to_owned(),
            |coordinate| format!("{} at the start of the period", plain_name(coordinate)),
        );
        Self::refusal(
            EVENT_GRAZING,
            format!(
                "PSS cannot work out how the periodic steady state responds to a change: the \
                 smallest change to {change} alters when or whether a switch changes state, so \
                 some switch only just reaches its threshold. Change the circuit so that every \
                 switch's control crosses its threshold clearly, or run a transient analysis long \
                 enough to settle instead."
            ),
        )
    }

    fn grazing(quantity: &str, time: Value) -> SimulationError {
        Self::refusal(
            EVENT_GRAZING,
            format!(
                "PSS cannot confirm the periodic steady state it found: {quantity} reaches its \
                 threshold at {} without clearly crossing it, so the smallest disturbance \
                 decides whether it changes state. Change the circuit so that it crosses the \
                 threshold clearly, or run a transient analysis long enough to settle instead.",
                instant(time)
            ),
        )
    }

    fn order_ambiguous(
        first: (&str, Value),
        second: (&str, Value),
        guard: Value,
    ) -> SimulationError {
        Self::refusal(
            EVENT_ORDER_AMBIGUOUS,
            format!(
                "PSS cannot confirm the periodic steady state it found: {} at {} and {} at {} \
                 change state within {} of each other, too close to tell which comes first. \
                 Change the circuit so that they change state further apart, or run a transient \
                 analysis long enough to settle instead.",
                first.0,
                instant(first.1),
                second.0,
                instant(second.1),
                instant(guard)
            ),
        )
    }

    /// Newton's corrections keep changing the period's events: `moved` is
    /// the first that changes, and when it changed state before them.
    fn events_moved(moved: Option<(&str, Value)>) -> SimulationError {
        let what = moved.map_or_else(
            || "which switches change state in the period".to_owned(),
            |(quantity, time)| {
                format!(
                    "whether or when {quantity} changes state (at {})",
                    instant(time)
                )
            },
        );
        Self::refusal(
            EVENT_STRUCTURE_UNSTABLE,
            format!(
                "PSS cannot find the periodic steady state: the corrections it tries to the \
                 state the period starts from keep changing {what}, so the search cannot hold \
                 one pattern of switching. Raise the stabilization time (tstab) so that the \
                 search starts nearer the steady state, or run a transient analysis long enough \
                 to settle instead."
            ),
        )
    }

    /// The bisected mesh's orbit changes state `changed` times a period where
    /// the coarser one did `held` times, or in another order.
    fn mesh_events_moved(held: usize, changed: usize) -> SimulationError {
        let change = if held == changed {
            "the order in which the switches change state".to_owned()
        } else {
            format!(
                "how many times the switches change state in a period, from {held} to \
                 {changed}"
            )
        };
        Self::refusal(
            EVENT_STRUCTURE_UNSTABLE,
            format!(
                "PSS cannot confirm the periodic steady state it found: halving the time steps \
                 changes {change}. Raise the number of shooting points (points), or run a \
                 transient analysis long enough to settle instead."
            ),
        )
    }

    fn linearization(coordinate: &str, miss: Value) -> SimulationError {
        Self::refusal(
            LINEARIZATION_UNCERTIFIED,
            format!(
                "PSS cannot confirm the periodic steady state it found: the end of the period \
                 does not respond smoothly to small changes of its start. At {} the response \
                 differs by {}% from what the search predicted. Run a transient analysis long \
                 enough to settle instead.",
                plain_name(coordinate),
                three_figures(100.0 * miss)
            ),
        )
    }

    /// The orbit on the latest mesh still moves with its bisection: `worst`
    /// by `deviation` tolerances after `refinements` bisections.
    fn mesh(
        worst: &str,
        deviation: Value,
        refinements: usize,
        failure: MeshFailure,
    ) -> SimulationError {
        Self::refusal(
            MESH_UNCERTIFIED,
            format!(
                "PSS cannot confirm the periodic steady state it found: with every time step \
                 halved {}, {worst} still moves by {} times its tolerance, {}. {}, or \
                 run a transient analysis long enough to settle instead.",
                halvings(refinements),
                three_figures(deviation),
                failure.why(),
                failure.remedy()
            ),
        )
    }

    /// `busy` says what is changing near every instant the period could
    /// start at, as the middle of a sentence.
    fn no_quiet_boundary(busy: &str) -> SimulationError {
        Self::refusal(
            NO_QUIET_BOUNDARY,
            format!(
                "PSS cannot pick an instant to start the period at: in the last stabilization \
                 period, {busy} near every instant it could start from. Run a transient analysis \
                 long enough to settle instead."
            ),
        )
    }

    fn not_periodic(quantity: &str, repeats: Option<usize>, fundamental: Value) -> SimulationError {
        let detail = match repeats {
            Some(k) if k > 1 => format!(
                "PSS cannot find a steady state that repeats every period: {quantity} returns to \
                 the same state only every {k} periods. Set the fundamental frequency (fund) to \
                 {}, 1/{k} of the one given, so that one period covers the whole cycle.",
                spice_number(fundamental / k as Value)
            ),
            _ => format!(
                "PSS cannot find the periodic steady state: {quantity} does not come back to the \
                 same state after one period. Raise the stabilization time (tstab) so that the \
                 search starts nearer the steady state, or run a transient analysis long enough \
                 to settle instead."
            ),
        };
        Self::refusal(DISCRETE_STATE_NOT_PERIODIC, detail)
    }
}

/// Why bisection stopped short of a converged mesh.
#[derive(Clone, Copy, Debug)]
enum MeshFailure {
    /// Halving the steps no longer shrinks the deviation.
    Stalled,
    /// At the observed order the steps would fall below the guard.
    TooFine,
}

impl MeshFailure {
    /// Why, as the end of a sentence.
    fn why(self) -> &'static str {
        match self {
            Self::Stalled => "and halving the steps again did not reduce it",
            Self::TooFine => {
                "and at the rate it falls the steps would have to be shorter than a millionth \
                 of the period"
            }
        }
    }

    /// What to do, as the start of a sentence.
    fn remedy(self) -> &'static str {
        match self {
            Self::Stalled => "Raise the number of shooting points (points)",
            Self::TooFine => "Loosen the relative tolerance (reltol)",
        }
    }
}

/// How many times a step was halved, in words.
fn halvings(count: usize) -> String {
    match count {
        1 => "once".to_owned(),
        2 => "twice".to_owned(),
        count => format!("{count} times"),
    }
}

/// A time in seconds as a sentence gives it, to seven significant figures
/// with an SI prefix: `5.999996 ms`, `10 ps`.
fn instant(value: Value) -> String {
    const UNITS: [(Value, &str); 5] = [
        (1.0, "s"),
        (1e-3, "ms"),
        (1e-6, "us"),
        (1e-9, "ns"),
        (1e-12, "ps"),
    ];
    if !value.is_finite() || value == 0.0 {
        return format!("{value} s");
    }
    let (scale, unit) = UNITS
        .into_iter()
        .find(|&(scale, _)| value.abs() >= scale * (1.0 - 1e-9))
        .unwrap_or(UNITS[UNITS.len() - 1]);
    format!("{} {unit}", significant(value / scale, 7))
}

/// A frequency as a SPICE card writes it: `50k`, `1.5meg`.
fn spice_number(value: Value) -> String {
    const SUFFIXES: [(Value, &str); 4] = [(1e9, "g"), (1e6, "meg"), (1e3, "k"), (1.0, "")];
    let (scale, suffix) = SUFFIXES
        .into_iter()
        .find(|&(scale, _)| value.abs() >= scale * (1.0 - 1e-9))
        .unwrap_or((1.0, ""));
    format!("{}{suffix}", significant(value / scale, 7))
}

/// `value` to `figures` significant figures, without trailing zeros.
fn significant(value: Value, figures: i64) -> String {
    if !value.is_finite() || value == 0.0 {
        return format!("{value}");
    }
    let decimals = usize::try_from(figures - 1 - value.abs().log10().floor() as i64).unwrap_or(0);
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// `value` to three significant figures, as a sentence quotes a measure.
fn three_figures(value: Value) -> String {
    if !value.is_finite() || value == 0.0 {
        return format!("{value}");
    }
    let decimals = usize::try_from(2 - value.abs().log10().floor() as i64).unwrap_or(0);
    format!("{value:.decimals$}")
}

/// `name` as a sentence gives it: a device's internal node is named by the
/// device it is inside, never by the node the builder made.
fn plain_name(name: &str) -> String {
    match name
        .strip_prefix("V(")
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|node| node.rsplit_once(".__"))
    {
        Some((device, _)) => format!("the voltage inside {device}"),
        None => name.to_owned(),
    }
}

/// What put a circuit on the event carrier, named as a refusal says it.
enum EventCause {
    #[cfg(feature = "veriloga")]
    Mixed(String),
    /// A voltage- or current-controlled switch, which changes state inside
    /// the period.
    Switch(String),
    /// A runtime Verilog-A instance whose state native shooting does not
    /// carry.
    VerilogA(String),
    /// A code model whose state event shooting carries: a logic gate,
    /// Schmitt trigger, flip-flop, counter, phase detector or
    /// sample-and-hold.
    Logic(String),
}

impl EventCause {
    /// The cause in `netlist`: its first switch, or the first runtime
    /// Verilog-A instance native shooting refuses. Read only to name a
    /// refusal.
    fn of(netlist: &Netlist, config: &crate::engine::SimulationConfig) -> Option<Self> {
        let circuit = Engine::new(config.clone())
            .build_circuit_with_abort(netlist, &crate::abort_signal::NoAbort)
            .ok()?;
        Self::in_circuit(&circuit)
    }

    /// [`Self::of`] for a circuit already built.
    fn in_circuit(circuit: &CircuitData) -> Option<Self> {
        let switch = circuit
            .vswitches
            .first()
            .map(|switch| switch.name.clone())
            .or_else(|| circuit.iswitches.first().map(|switch| switch.name.clone()));
        #[cfg(feature = "veriloga")]
        if let Some(host) = circuit.mixed_signal_hosts.first() {
            return Some(Self::Mixed(host.instance_name().to_owned()));
        }
        switch
            .map(Self::Switch)
            .or_else(|| {
                crate::engine::analysis_capability::native_shooting_refused_veriloga(circuit)
                    .map(Self::VerilogA)
            })
            .or_else(|| {
                circuit
                    .xspice_instances
                    .iter()
                    .find(|instance| instance.event_state().is_some())
                    .map(|instance| Self::Logic(instance.name.to_string()))
            })
    }

    fn instance(&self) -> &str {
        match self {
            Self::Switch(name) | Self::VerilogA(name) | Self::Logic(name) => name,
            #[cfg(feature = "veriloga")]
            Self::Mixed(name) => name,
        }
    }

    /// Why `cause` puts the steady state beyond native shooting, as a
    /// clause.
    fn why(cause: Option<&Self>) -> String {
        match cause {
            Some(Self::Switch(name)) => format!("switch {name} changes state inside the period"),
            #[cfg(feature = "veriloga")]
            Some(Self::Mixed(name)) => format!(
                "mixed Verilog-AMS instance '{name}' advances its discrete state inside the period"
            ),
            Some(Self::VerilogA(name)) => {
                format!("Verilog-A instance '{name}' keeps a state of its own between time points")
            }
            Some(Self::Logic(name)) => {
                format!("device '{name}' changes the state it stores inside the period")
            }
            None => "the circuit changes state inside the period".to_owned(),
        }
    }
}

/// The refusal of `analysis`, which linearizes only a steady state native
/// shooting solved, around the one event shooting solved for `netlist`: what
/// cannot run, which instance changes state inside the period, and what runs
/// instead.
pub(in crate::engine) fn native_carrier_refusal(
    netlist: &Netlist,
    config: &crate::engine::SimulationConfig,
    analysis: AnalysisKind,
) -> SimulationError {
    let cause = EventCause::of(netlist, config);
    let why = EventCause::why(cause.as_ref());
    let needs = match &cause {
        #[cfg(feature = "veriloga")]
        Some(EventCause::Mixed(_)) => "a steady state without a running HDL scheduler",
        Some(EventCause::Switch(_)) => "a steady state in which no switch changes state",
        Some(EventCause::VerilogA(_)) => "a steady state in which no device keeps such a state",
        Some(EventCause::Logic(_)) => "a steady state in which no device changes its stored state",
        None => "a steady state in which nothing changes state",
    };
    const RUNS: &str = " PAC, PXF from one input, PNOISE, STB and PSTB do run around it.";
    let (refused, linearizer, instead) = match analysis {
        AnalysisKind::Psp => ("PSP cannot run", "PSP", RUNS),
        AnalysisKind::Hbxf => (
            "PXF cannot take every source at once (SOURCES=)",
            "a PXF from every source",
            " Run one PXF per source instead, naming the source with INPUT= in place of \
             SOURCES=.",
        ),
        AnalysisKind::PNoise => ("Oscillator PNOISE cannot run", "oscillator PNOISE", ""),
        AnalysisKind::Pxf => ("PXF cannot run", "PXF", ""),
        AnalysisKind::Stb => ("STB cannot run", "STB", ""),
        _ => ("PAC cannot run", "PAC", ""),
    };
    #[cfg(feature = "veriloga")]
    let instead = if matches!(cause, Some(EventCause::Mixed(_))) {
        ""
    } else {
        instead
    };
    let refusal = UnsupportedCapabilityError::new(
        EVENT_CARRIER,
        format!(
            "{refused} around this steady state: {why}, and {linearizer} can only linearize \
             {needs}.{instead}"
        ),
    )
    .for_analysis_kind(analysis);
    match &cause {
        Some(cause) => refusal.for_instance(cause.instance()),
        None => refusal,
    }
    .into()
}

/// Whether native shooting refuses this circuit only for state event
/// shooting carries: a hysteretic switch, a runtime Verilog-A module's
/// events, retained variables or integrators, or a logic code model's
/// levels and output ramps.
pub(in crate::engine) fn takes_event_shooting(circuit: &CircuitData) -> bool {
    #[cfg(feature = "veriloga")]
    if circuit.has_mixed_signal_hosts() {
        return true;
    }
    !circuit.vswitches.is_empty()
        || !circuit.iswitches.is_empty()
        || crate::engine::analysis_capability::native_shooting_refuses_runtime_veriloga(circuit)
        || circuit
            .xspice_instances
            .iter()
            .any(|instance| instance.event_state().is_some())
}

/// The event-shooting preflight for a circuit [`takes_event_shooting`]
/// answered: native shooting's refusal for every family event shooting does
/// not take, and by name each piece of state no coordinate carries.
pub(in crate::engine) fn admission_refusal(
    circuit: &CircuitData,
    config: &PssConfig,
) -> Option<SimulationError> {
    if let Some(refusal) =
        super::analysis_capability::simprobe_refusal(circuit, super::CapabilityAnalysis::Pss)
    {
        return Some(refusal.into());
    }
    #[cfg(feature = "veriloga")]
    if let Some(refusal) = super::analysis_capability::mixed_periodic_refusal(
        circuit,
        super::CapabilityAnalysis::Pss,
        config.period(),
    ) {
        return Some(refusal.into());
    }
    if let Some(refusal) =
        crate::engine::analysis_capability::event_shooting_capability_refusal(circuit)
    {
        return Some(refusal.into());
    }
    use crate::engine::periodic_capability::{
        PeriodicDeviceFamily as F, event_shooting_delay_gaps, event_shooting_state_gaps,
    };
    // A delay line's travelling waves are state too, which only native
    // shooting carries from one period to the next: without them event
    // shooting would neither close the orbit on them nor judge its
    // stability.
    if let Some(gap) = event_shooting_state_gaps(circuit)
        .into_iter()
        .find(|gap| {
            !matches!(
                gap.family,
                F::VoltageSwitch | F::CurrentSwitch | F::MixedSignalHost
            )
        })
        .or_else(|| event_shooting_delay_gaps(circuit).into_iter().next())
    {
        return Some(Refusal::refusal(
            OPAQUE_MODEL_STATE,
            format!(
                "PSS cannot find this steady state: {}, and around such a steady state PSS does \
                 not yet carry the state of {} from one period to the next ({}). Run a transient \
                 analysis long enough to settle instead.",
                EventCause::why(EventCause::in_circuit(circuit).as_ref()),
                gap.family.label(),
                gap.detail
            ),
        ));
    }
    if config.is_autonomous() {
        return Some(Refusal::refusal(
            EVENT_AUTONOMOUS,
            format!(
                "PSS cannot find this oscillator's steady state: {}, and PSS follows a circuit \
                 like that through the period only when a source drives it at the fundamental \
                 frequency (fund). Run a transient analysis long enough to settle instead.",
                EventCause::why(EventCause::in_circuit(circuit).as_ref())
            ),
        ));
    }
    unrepeated_source(circuit, config)
        .or_else(|| jumping_winding_current(circuit))
        .or_else(|| unresolved_source(circuit, config))
        .or_else(|| opaque_veriloga_refusal(circuit, config))
}

/// `netlist` as event shooting integrates it: without the transient noise a
/// `.TRAN` card asks for, nor the times `.OPTIONS OUTPUT` reports a transient
/// at, which belong to that transient alone. Native shooting integrates
/// without them too, and a PSS reports at those times only once its orbit
/// is found. A PSS is deterministic, as Spectre's `pss` takes none of its
/// `tran`'s noise parameters.
pub(in crate::engine) fn orbit_netlist(netlist: &Netlist) -> std::borrow::Cow<'_, Netlist> {
    let options = &netlist.options;
    if options.transient_noise.is_none()
        && options.output_interval_schedule.is_none()
        && options.output_time_points.is_empty()
    {
        return std::borrow::Cow::Borrowed(netlist);
    }
    let mut orbit = netlist.clone();
    orbit.options.transient_noise = None;
    orbit.options.output_interval_schedule = None;
    orbit.options.output_time_points = Vec::new();
    std::borrow::Cow::Owned(orbit)
}

/// The first source that does not repeat with the period from the earliest
/// instant the orbit can start at, one period before the stabilization ends.
/// A startup that ends before then, as a soft-start ramp or a delay, is
/// history the orbit never sees.
pub(in crate::engine) fn unrepeated_source(
    circuit: &CircuitData,
    config: &PssConfig,
) -> Option<SimulationError> {
    let period = config.period();
    let end = config.effective_tstab().max(2.0 * period);
    let start = end - period;
    if let Some((name, drive)) = circuit
        .independent_sources_unrepeated_from(period, start)
        .next()
    {
        return Some(source_refusal(
            name,
            unrepeated_drive_sentence(name, &drive, period, end),
        ));
    }
    unrepeated_behavioural_source(circuit, period)
}

/// Why the source `name`, whose drive is `drive`, drives no orbit of
/// `period` that ends with the stabilization at `end`, and what to change:
/// the instant it last changes or starts repeating and the tstab that
/// clears it, or the period it repeats with instead.
fn unrepeated_drive_sentence(name: &str, drive: &SteadyDrive, period: Value, end: Value) -> String {
    let every = instant(period);
    // Where `time` falls: in the orbit's last period, or past its end.
    let relative = |time: Value| {
        if time > end {
            format!(
                "after the stabilization time (tstab) ends at {}",
                instant(end)
            )
        } else {
            format!(
                "inside the last period before the stabilization time (tstab) ends at {}",
                instant(end)
            )
        }
    };
    let own = match drive {
        SteadyDrive::Periodic { periods, .. } => periods
            .iter()
            .copied()
            .find(|&own| !crate::numerics::is_integral_cycle_count(period / own)),
        _ => None,
    };
    match (drive, own) {
        (SteadyDrive::Periodic { .. }, Some(own)) => format!(
            "PSS cannot find a steady state: source '{name}' repeats every {}, and the PSS \
             period of {every} is not a whole number of those. Set the fundamental frequency \
             (fund) to {} or to that divided by a whole number, or make the source repeat every \
             {every}.",
            instant(own),
            spice_number(1.0 / own)
        ),
        (SteadyDrive::Periodic { from, .. }, None) => format!(
            "PSS cannot find a steady state: source '{name}' repeats every {every} only from {} \
             on, {}. Raise tstab to at least {}.",
            instant(*from),
            relative(*from),
            instant(from + period)
        ),
        (SteadyDrive::Settles { at }, _) => format!(
            "PSS cannot find a steady state: source '{name}' last changes at {}, {}. Raise tstab \
             to at least {}, or make the source repeat every {every}.",
            instant(*at),
            relative(*at),
            instant(at + period)
        ),
        (SteadyDrive::Decays { .. }, _) => format!(
            "PSS cannot find a steady state: source '{name}' only approaches its final value, as \
             an EXP or a damped SIN does, so it never repeats every {every}. Make it settle by \
             {}, as a PWL does, or repeat every {every}.",
            instant(end - period)
        ),
        (SteadyDrive::Aperiodic | SteadyDrive::Constant, _) => format!(
            "PSS cannot find a steady state: source '{name}' never repeats, so nothing it drives \
             settles into one. Make the source repeat every {every}."
        ),
    }
}

/// The first behavioural source whose expression reads the time and does
/// not repeat with `period`. Nothing tells when such an expression settles,
/// so the orbit takes only one that repeats with the period throughout.
fn unrepeated_behavioural_source(circuit: &CircuitData, period: Value) -> Option<SimulationError> {
    let sources = &circuit.behavioral_sources;
    let name = sources
        .voltage_sources
        .iter()
        .filter(|source| !source.has_periodic_time_dependence(period, false))
        .map(|source| source.name.as_str())
        .chain(
            sources
                .current_sources
                .iter()
                .filter(|source| !source.has_periodic_time_dependence(period, false))
                .map(|source| source.name.as_str()),
        )
        .next()?;
    Some(source_refusal(
        name,
        format!(
            "PSS cannot find a steady state: behavioural source '{name}' reads the time, and its \
             expression is not one that repeats every {period}. Make its time dependence repeat \
             every {period}, or take that part from an independent source.",
            period = instant(period)
        ),
    ))
}

/// The refusal of a current source a winding carries whose current jumps
/// where it repeats: the winding's voltage would be infinite at the jump,
/// and a steady state built round the jump would leave that voltage out.
fn jumping_winding_current(circuit: &CircuitData) -> Option<SimulationError> {
    let sources = &circuit.current_sources;
    let index = super::pss::winding_current_sources(circuit)
        .into_iter()
        .find(|&index| sources.jumps_as_it_repeats(index))?;
    let name = &sources.names[index];
    Some(source_refusal(
        name,
        format!(
            "PSS cannot find a steady state: the current of source '{name}' jumps once a \
             period, and an inductor carries that current, which would take an infinite \
             voltage at the jump. Give '{name}' rise and fall times that fit in its period, \
             and end its waveform at the value it starts from."
        ),
    ))
}

/// The refusal of a source whose pulse comes and goes faster than the time
/// steps over the period can land apart: the transient that finds the
/// orbit would step over the pulse, and the orbit would leave it out.
fn unresolved_source(circuit: &CircuitData, config: &PssConfig) -> Option<SimulationError> {
    let period = config.period();
    let floor =
        Engine::ngspice_breakpoint_tolerance(period / config.points_per_period.max(2) as Value);
    let (name, span) = circuit
        .shortest_source_pulse()
        .filter(|&(_, span)| span < floor)?;
    Some(source_refusal(
        name,
        format!(
            "PSS cannot find a steady state: the pulse of source '{name}' comes and goes \
             within {}, and over a period of {} the time steps cannot land closer together \
             than {}. Lengthen the pulse's rise, width and fall to add up to at least {}.",
            instant(span),
            instant(period),
            instant(floor),
            instant(floor)
        ),
    ))
}

/// A PSS refusal of the source `name`, which drives no steady state.
fn source_refusal(name: &str, detail: String) -> SimulationError {
    UnsupportedCapabilityError::new("analysis.pss.driven_source_waveform", detail)
        .for_analysis_kind(AnalysisKind::Pss)
        .for_instance(name)
        .into()
}

/// A runtime Verilog-A instance whose operator state is a history no
/// shooting coordinate carries.
#[cfg(feature = "veriloga")]
fn opaque_veriloga_refusal(circuit: &CircuitData, config: &PssConfig) -> Option<SimulationError> {
    if let Some(refusal) =
        crate::engine::analysis_capability::event_shooting_operator_refusal(circuit)
    {
        return Some(refusal.into());
    }
    let states = circuit.runtime_veriloga_checkpoint_states().ok()?;
    for (checkpoint, device) in states.iter().zip(circuit.veriloga_devices().iter()) {
        let accepted = &checkpoint.accepted;
        let operator = if !accepted.delay_buffers.is_empty() {
            "absdelay"
        } else {
            continue;
        };
        return Some(
            UnsupportedCapabilityError::new(
                OPAQUE_MODEL_STATE,
                format!(
                    "PSS cannot yet find a steady state with Verilog-A instance '{}' (module \
                     '{}') in the circuit: it uses {operator}, whose history PSS does not carry \
                     from one period to the next. Run a transient analysis long enough to \
                     settle instead.",
                    device.name,
                    device.model_name()
                ),
            )
            .for_analysis_kind(AnalysisKind::Pss)
            .for_instance(device.name.to_string())
            .for_module(device.model_name().to_owned())
            .into(),
        );
    }
    unfixed_idtmod_refusal(circuit).or_else(|| unrepeated_samples_refusal(circuit, config.period()))
}

/// A `zi_*` filter that takes no whole number of samples in the period, so
/// that its samples fall elsewhere in the next one.
#[cfg(feature = "veriloga")]
fn unrepeated_samples_refusal(circuit: &CircuitData, period: Value) -> Option<SimulationError> {
    basis::models(circuit).find_map(|device| {
        let (slot, own, _) = device
            .sampling_clocks(circuit.matrix_size())
            .into_iter()
            .find(|&(_, own, _)| !crate::numerics::is_integral_cycle_count(period / own))?;
        let operator = device
            .analog_operator_origin("zi", slot)
            .map_or("zi_*", |origin| origin.operator.as_str());
        let (own, every) = (instant(own), instant(period));
        Some(
            UnsupportedCapabilityError::new(
                OPAQUE_MODEL_STATE,
                format!(
                    "PSS cannot find a steady state with {operator} in '{}' (module '{}'): it \
                     takes a sample every {own}, and the PSS period of {every} is not a whole \
                     number of those. Set the fundamental frequency (fund) so that a period \
                     holds a whole number of samples, or change the filter's sampling period.",
                    device.name,
                    device.model_name()
                ),
            )
            .for_analysis_kind(AnalysisKind::Pss)
            .for_instance(device.name.to_string())
            .for_module(device.model_name().to_owned())
            .into(),
        )
    })
}

/// The sampling period and the first instant of every `zi_*` filter that
/// `circuit` runs.
fn sampling_clocks(circuit: &CircuitData) -> Vec<(Value, Value)> {
    #[cfg(feature = "veriloga")]
    return basis::models(circuit)
        .flat_map(|device| device.sampling_clocks(circuit.matrix_size()))
        .map(|(_, every, first)| (every, first))
        .collect();
    #[cfg(not(feature = "veriloga"))]
    {
        let _ = circuit;
        Vec::new()
    }
}

/// An `idtmod` whose modulus or offset reads more than constants and
/// parameters: event shooting carries its phase as an angle of a modulus
/// fixed for the whole analysis, whose turns per period it holds.
#[cfg(feature = "veriloga")]
fn unfixed_idtmod_refusal(circuit: &CircuitData) -> Option<SimulationError> {
    let device = circuit
        .veriloga_devices()
        .iter()
        .chain(
            circuit
                .mixed_signal_hosts
                .iter()
                .map(|host| host.analog_device()),
        )
        .filter(|device| device.analog_operator_inventory().contains(&"idtmod"))
        .find(|device| {
            device
                .idtmod_wraps()
                .iter()
                .any(|(_, wrap)| !wrap.is_some_and(|(modulus, _)| modulus > 0.0))
        })?;
    Some(
        UnsupportedCapabilityError::new(
            OPAQUE_MODEL_STATE,
            format!(
                "PSS cannot find a steady state with idtmod in '{}' (module '{}'): its modulus \
                 or offset reads more than constants and parameters, and PSS carries an \
                 idtmod's phase only at a positive modulus and an offset fixed for the whole \
                 analysis. Build both from constants and parameters alone, or run a transient \
                 analysis long enough to settle instead.",
                device.name,
                device.model_name()
            ),
        )
        .for_analysis_kind(AnalysisKind::Pss)
        .for_instance(device.name.to_string())
        .for_module(device.model_name().to_owned())
        .into(),
    )
}

#[cfg(not(feature = "veriloga"))]
fn opaque_veriloga_refusal(_circuit: &CircuitData, _config: &PssConfig) -> Option<SimulationError> {
    None
}

/// A stabilized circuit at its quiet boundary: everything the solve and a
/// small-signal analysis that reproduces a retained orbit share.
#[derive(Clone)]
struct Prepared {
    /// The engine every traversal runs on, with tightened Newton tolerances.
    traversals: Arc<Engine>,
    /// The relative tolerance and the absolute ones of a node voltage and of
    /// a branch current, by the rule native shooting certifies its mesh by.
    mesh_tolerance: (Value, Value, Value),
    /// The run's absolute tolerances of a voltage and of a current (VNTOL and
    /// ABSTOL).
    abstol: (Value, Value),
    period: Value,
    max_step: Value,
    guard: Value,
    basis: ShootingBasis,
    /// The MNA unknowns that hold the orbit's state.
    states: Vec<usize>,
    /// The live image at the boundary.
    image: CapturedTransientState,
    /// The nominal mesh of the period from the boundary.
    mesh: Vec<Value>,
}

impl Prepared {
    fn orbit<'a>(
        &'a self,
        netlist: &'a Netlist,
        config: &'a PssConfig,
        abort: &'a dyn AbortSignal,
    ) -> Orbit<'a> {
        Orbit {
            engine: &self.traversals,
            netlist,
            basis: &self.basis,
            states: &self.states,
            config,
            max_step: self.max_step,
            guard: self.guard,
            mesh_tolerance: self.mesh_tolerance,
            abstol: self.abstol,
            abort,
        }
    }
}

impl Engine {
    /// Solve a driven periodic steady state by event shooting. `built`, when
    /// given, is the circuit [`Engine::build_circuit_with_abort`] built of
    /// `netlist`, which the stabilization integrates rather than building it
    /// again.
    pub(in crate::engine) fn run_event_pss(
        &self,
        netlist: &Netlist,
        built: Option<Box<CircuitData>>,
        config: &PssConfig,
        dc_seed: Option<&crate::engine::PssDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<EventPss, SimulationError> {
        let orbit_netlist = orbit_netlist(netlist);
        let netlist = orbit_netlist.as_ref();
        let prepared = self.prepare_event_orbit(netlist, built, config, dc_seed, abort)?;
        let orbit = prepared.orbit(netlist, config, abort);
        let (image, adapted, discrete_iterations) = orbit.solve_discrete(
            prepared.image.clone(),
            prepared.mesh.clone(),
            prepared.period,
        )?;
        let certified = orbit.certify(&image, adapted)?;
        let mut event = certified.publish(
            &prepared.basis,
            &image,
            config,
            prepared.period,
            discrete_iterations,
            &self.module_variable_units(),
        )?;
        Self::publish_label_currents(&mut event.analysis.result, &image.circuit, netlist);
        // An analysis on the orbit would stabilize the circuit again just as
        // here, unless a DC point the caller gave started this run.
        if dc_seed.is_none() {
            event.orbit = EventOrbitCache::holding(prepared);
        }
        Ok(event)
    }

    /// The prepared orbit a small-signal analysis on `operating_point`
    /// reads: a copy of the one its PSS or an earlier analysis on it formed,
    /// else formed here and kept for the analyses after this one.
    fn shared_prepared(
        &self,
        netlist: &Netlist,
        operating_point: &crate::engine::PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<Prepared, SimulationError> {
        let cache = operating_point.event_orbit();
        if let Some(kept) = cache.kept().as_ref() {
            return Ok(kept.prepared.clone());
        }
        // Forming the orbit again is the PSS's own work: it spends the limits
        // the PSS ran under, not this analysis's, and the engine it keeps for
        // the analyses after this one holds the PSS's limits too.
        let mut engine = self.resolved_for_event_shooting(netlist);
        if let Some(limits) = operating_point.producer_limits() {
            engine.config.resource_limits = limits;
        }
        let prepared =
            engine.prepare_event_orbit(netlist, None, operating_point.config(), None, abort)?;
        cache.kept().get_or_insert_with(|| SharedOrbit {
            prepared: prepared.clone(),
            rebuilt: None,
        });
        Ok(prepared)
    }

    /// Stabilize the circuit, choose its quiet boundary and lay out the
    /// orbit's coordinates and nominal mesh there. `built`, when given, is
    /// the circuit [`Engine::build_circuit_with_abort`] built of `netlist`.
    fn prepare_event_orbit(
        &self,
        netlist: &Netlist,
        built: Option<Box<CircuitData>>,
        config: &PssConfig,
        dc_seed: Option<&crate::engine::PssDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<Prepared, SimulationError> {
        config
            .validate()
            .map_err(crate::engine::PssError::InvalidConfig)?;
        let resolved = self.resolved_for_event_shooting(netlist);
        let traversals = {
            use crate::numerics::integration::IntegrationMethod;
            let mut traversal = resolved.config.clone();
            let newton = &mut traversal.convergence_config;
            newton.voltage_reltol = newton.voltage_reltol.min(TRAVERSAL_RELTOL);
            newton.voltage_abstol = resolved.voltage_abstol() * TRAVERSAL_ABSTOL_FRACTION;
            newton.current_abstol = resolved.current_abstol() * TRAVERSAL_ABSTOL_FRACTION;
            // The formula the PSS names, as native shooting integrates by
            // it, and else the deck's own. TrapGear takes the trapezoid, as
            // on native shooting's fixed grid: a formula the state switches
            // would make the period map jump where it switches.
            if let Some(method) = config.integration_method {
                traversal.integration_method = match method {
                    IntegrationMethod::TrapGear => IntegrationMethod::Trapezoidal,
                    method => method,
                };
            }
            Arc::new(Engine::new_with_resolved_config(traversal))
        };
        let period = config.period();
        let points = config.points_per_period.max(2);
        let max_step = period / points as Value;
        let tstab = config.effective_tstab().max(2.0 * period);
        // The run goes on one period past the last candidate, so the window
        // from any of them is accepted instants of its own.
        let tstop = tstab + period;
        let built = match built {
            Some(circuit) => resolved.transient_circuit_from(netlist, *circuit, tstop, abort)?,
            None => resolved.build_transient_circuit_with_abort(netlist, tstop, abort)?,
        };
        let candidates: Vec<Value> = (0..BOUNDARY_CANDIDATES)
            .map(|k| tstab - period + (k as Value + 0.5) * period / BOUNDARY_CANDIDATES as Value)
            .collect();
        let clocks = sampling_clocks(&built);
        let candidates = if clocks.is_empty() {
            candidates
        } else {
            boundary::between_samples(candidates, (tstab - period, tstab), &clocks)
        };
        let built = Some(Box::new(built));
        let history_start = tstab - (DISCRETE_ITERATIONS as Value + 2.0) * period;
        let recorded = std::cell::RefCell::new(Vec::new());
        let observer = |time: Value,
                        circuit: &CircuitData,
                        _solution: &[Value],
                        _step: Option<AcceptedStep>| {
            if time >= history_start {
                recorded.borrow_mut().push(basis::probe(time, circuit)?);
            }
            Ok(())
        };
        let observer: &AcceptedPointObserver<'_> = &observer;
        // The sources keep the timing a PSS gives them, as native shooting's
        // do: a default that reads the stop time reads one period.
        let sources = Self::pss_source_basis(config);
        let (stepped, images) = resolved.run_tran_observed(
            (netlist, built),
            (tstop, max_step, Some(sources)),
            dc_seed,
            &candidates,
            observer,
            abort,
        )?;
        let probes = recorded.into_inner();
        let last = images.last().ok_or_else(|| {
            SimulationError::Circuit("PSS stabilization captured no boundary image".to_string())
        })?;
        let physical_limits = (resolved.voltage_abstol(), resolved.current_abstol());
        let provisional = ShootingBasis::of(last, physical_limits)?;
        let history = boundary::events(&provisional, &probes);
        let guard = super::transient::switch_crossing::RESOLVED_SHARE * period;
        let candidate_probes: Vec<(Value, &basis::Probe)> = images
            .iter()
            .filter_map(|image| {
                probes
                    .iter()
                    .rev()
                    .find(|probe| probe.time == image.time)
                    .map(|probe| (image.time, probe))
            })
            .collect();
        let recent: Vec<_> = history
            .iter()
            .filter(|event| event.time >= tstab - 2.0 * period)
            .cloned()
            .collect();
        let choice = boundary::choose(&candidate_probes, &recent, period, guard).map_err(
            |busy| match busy {
                boundary::NoQuietBoundary::Ramping(instance) => Refusal::no_quiet_boundary(
                    &format!("Verilog-A instance '{instance}' is ramping through a transition"),
                ),
                boundary::NoQuietBoundary::Busy(quantity) => Refusal::no_quiet_boundary(&format!(
                    "{} changes state",
                    provisional.discrete_name(quantity)
                )),
            },
        )?;
        let boundary_time = candidate_probes[choice.candidate].0;
        let mut image = images
            .iter()
            .find(|image| image.time == boundary_time)
            .cloned()
            .ok_or_else(|| SimulationError::Circuit("PSS lost its boundary image".to_string()))?;
        // A winding a current source's current runs through takes that
        // current's exact rate, as native shooting's does, and so does a
        // capacitor a voltage source's voltage holds: differenced, either
        // would lose a ripple under a large bias and read a corner's slope
        // from the segment before it.
        image.circuit.inductors.prescribed = crate::circuit::PrescribedParts::starting(
            super::pss::winding_current_source_weights(&image.circuit),
            &image.circuit.current_sources,
            image.time,
        )
        .map(Box::new);
        image.circuit.capacitors.prescribed = crate::circuit::PrescribedParts::starting(
            crate::circuit::capacitor_loop_sources(
                &image.circuit.capacitors,
                &image.circuit.voltage_sources,
                image.circuit.num_nodes(),
            ),
            &image.circuit.voltage_sources,
            image.time,
        )
        .map(Box::new);
        // The preflight refuses this before the stabilization; a caller
        // that reaches the orbit without it is refused here.
        #[cfg(feature = "veriloga")]
        if let Some(refusal) = unfixed_idtmod_refusal(&image.circuit)
            .or_else(|| unrepeated_samples_refusal(&image.circuit, period))
        {
            return Err(refusal);
        }
        let mut basis = ShootingBasis::of(&image, physical_limits)?;
        basis.fix_clocks(&image.circuit, period);
        basis
            .count_turns(
                &probes,
                boundary_time,
                period,
                (config.tolerance, config.abstol),
                &image.circuit,
            )
            .map_err(|unsettled| match unsettled {
                basis::TurnsUnsettled::Changed {
                    instance,
                    earlier,
                    last,
                } => Refusal::refusal(
                    DISCRETE_STATE_NOT_PERIODIC,
                    format!(
                        "PSS cannot find the periodic steady state: idtmod in '{instance}' \
                         turned {earlier} times in the second-last period of the {} fundamental \
                         and {last} times in the last, so its turn count had not settled. Raise \
                         the stabilization time (tstab), or choose a fundamental whose period \
                         holds a whole number of its turns.",
                        hertz(1.0 / period)
                    ),
                ),
                basis::TurnsUnsettled::Unrecorded => SimulationError::Circuit(
                    "PSS stabilization recorded no idtmod phase around its boundary".to_string(),
                ),
            })?;
        let angular = std::f64::consts::TAU / period;
        let floors = instances::Instances::filter_tolerances(
            &image,
            &basis,
            max_step,
            instances::StepTolerances {
                relative: resolved.config.convergence_config.voltage_reltol,
                current: resolved.current_abstol(),
                voltage: resolved.voltage_abstol(),
            },
            &(0..=config.num_harmonics)
                .map(|harmonic| harmonic as Value * angular)
                .collect::<Vec<_>>(),
        );
        let last_period = probes.partition_point(|probe| probe.time < boundary_time - period)
            ..probes.partition_point(|probe| probe.time <= boundary_time);
        basis.size_filters(&probes[last_period], &floors);
        // The stabilization's own history already shows a discrete state
        // that repeats only after several periods.
        let fingerprint_at = |time: Value| {
            probes
                .iter()
                .rev()
                .find(|probe| probe.time <= time + guard)
                .map(|probe| basis.fingerprint(probe))
        };
        if let Some(here) = fingerprint_at(boundary_time) {
            let earlier: Vec<_> = (1..=DISCRETE_ITERATIONS)
                .map_while(|k| {
                    let time = boundary_time - k as Value * period;
                    (time >= history_start)
                        .then(|| fingerprint_at(time))
                        .flatten()
                })
                .collect();
            if let Some(first) = earlier.first()
                && first != &here
                && let Some(repeat) = earlier.iter().position(|fingerprint| fingerprint == &here)
            {
                let quantity = here
                    .first_difference(first)
                    .map_or("the discrete state", |index| basis.discrete_name(index));
                return Err(Refusal::not_periodic(
                    quantity,
                    Some(repeat + 1),
                    1.0 / period,
                ));
            }
        }
        let excluded: Vec<Value> = history
            .iter()
            .filter(|event| event.state_dependent)
            .flat_map(|event| [event.before, event.time])
            .collect();
        let mesh = boundary::nominal_mesh(&stepped, boundary_time, period, &excluded);
        Ok(Prepared {
            mesh_tolerance: {
                let refinement = resolved.periodic_refinement_tolerances();
                (
                    refinement.reltol,
                    refinement.abstol(resolved.voltage_abstol()),
                    refinement.abstol(resolved.current_abstol()),
                )
            },
            abstol: (resolved.voltage_abstol(), resolved.current_abstol()),
            states: certify::reactive_rows(
                &traversals,
                &image,
                &basis,
                period / mesh.len().max(1) as Value,
            )?,
            traversals,
            period,
            max_step,
            guard,
            basis,
            image,
            mesh,
        })
    }
}

/// A certified orbit, ready to publish.
struct Certified {
    solved: newton::Solved,
    mesh: Vec<Value>,
    refinements: usize,
    mesh_error: Value,
    linearization_miss: Value,
    min_event_gap: Option<Value>,
    multipliers: Vec<num_complex::Complex64>,
    evidence: FloquetSpectrumEvidence,
}

/// `2^−halvings`.
fn halved_length(halvings: usize) -> Value {
    (-Value::from(i32::try_from(halvings).unwrap_or(i32::MAX))).exp2()
}

/// A periodic orbit on the mesh its own steps asked for.
struct Adapted {
    solved: newton::Solved,
    mesh: Vec<Value>,
    /// How many times the length of every step that holds its truncation
    /// error to tolerance was halved.
    halvings: usize,
}

impl Orbit<'_> {
    /// The outer iteration: solve with the discrete state held, then ask
    /// whether it came back; if not, continue from the state one period on.
    fn solve_discrete(
        &self,
        image: CapturedTransientState,
        mesh: Vec<Value>,
        period: Value,
    ) -> Result<(CapturedTransientState, Adapted, usize), SimulationError> {
        let mut image = image;
        let mut mesh = mesh;
        let mut reuse = None;
        let mut seen = Vec::new();
        // The published count is the whole search's, each pass's included.
        let mut iterations = 0;
        for pass in 0..=DISCRETE_ITERATIONS {
            let mut adapted = self.solve_adapted(&image, mesh, 0, reuse.take())?;
            iterations += adapted.solved.iterations;
            let solved = &mut adapted.solved;
            let start = self.discrete_state(&image)?;
            let end = self.discrete_state(&solved.traversal.end)?;
            if start == end {
                solved.iterations = iterations;
                return Ok((image, adapted, pass));
            }
            if seen.is_empty() {
                seen.push(start.clone());
            }
            seen.push(end.clone());
            let quantity = start
                .visible
                .first_difference(&end.visible)
                .map_or("the digital scheduler, processes or drivers", |index| {
                    self.basis.discrete_name(index)
                });
            if let Some(repeat) = seen
                .iter()
                .rev()
                .skip(1)
                .position(|fingerprint| fingerprint == &end)
                && repeat > 0
            {
                return Err(Refusal::not_periodic(
                    quantity,
                    Some(repeat + 1),
                    1.0 / period,
                ));
            }
            if pass == DISCRETE_ITERATIONS {
                return Err(Refusal::not_periodic(quantity, None, 1.0 / period));
            }
            reuse = Some((solved.jacobian.clone(), solved.exact));
            mesh = boundary::shifted(&adapted.mesh, period);
            image = adapted.solved.traversal.end;
        }
        unreachable!("the outer iteration returns from its last pass")
    }

    /// Solve from `image` on `mesh` refined until every step of its period
    /// holds its truncation error, the length that holds it to tolerance
    /// halved `halvings` times. A search the mesh is too coarse for, as where
    /// a step spans a diode's whole turn-off, goes on from where it stuck on
    /// the mesh refined there. Once none of it is left to refine every step is
    /// halved, as long as that leaves the search nearer a periodic orbit.
    fn solve_adapted(
        &self,
        image: &CapturedTransientState,
        mesh: Vec<Value>,
        halvings: usize,
        reuse: Option<(Vec<Vec<Value>>, bool)>,
    ) -> Result<Adapted, SimulationError> {
        let mut z = self.basis.read(image)?;
        let mut mesh = mesh;
        let mut halvings = halvings;
        let mut reuse = reuse;
        let mut refused: Option<(Value, SimulationError)> = None;
        let mut nearest = Value::INFINITY;
        let period = self.config.period();
        let phase_zero = boundary::phase_zero_before(image.time + period, period);
        let at_boundary = |time: Value| (time - phase_zero).abs() <= 1.0e-9 * period;
        let mut cleared = false;
        loop {
            let held = mesh.len();
            let scale = halved_length(halvings);
            let traversal = loop {
                let traversal = self.traverse(image, &z, &mesh)?;
                let limits = self.step_limits(&traversal, &mesh, scale);
                let landings = mesh::landings(&traversal, &mesh);
                let refined = mesh::refine(&mesh, &landings, image.time, &limits, self.guard);
                log::debug!(
                    "event PSS: a mesh of {} steps refines to {}",
                    mesh.len(),
                    refined.len()
                );
                if refined.len() != mesh.len() {
                    mesh = refined;
                    continue;
                }
                // Once its steps are short enough a landing is where it will
                // stay. The mesh is cleared there once, and only grows after.
                if std::mem::replace(&mut cleared, true) {
                    break traversal;
                }
                let clear = mesh::clear_of(&mesh, &landings, image.time, at_boundary);
                if clear.len() == mesh.len() {
                    break traversal;
                }
                log::debug!(
                    "event PSS: {} points of the mesh crowd its {} landings",
                    mesh.len() - clear.len(),
                    landings.len()
                );
                mesh = clear;
            };
            if let Some((residual, refusal)) = refused.take()
                && mesh.len() == held
            {
                if residual >= nearest || !self.resolves(self.max_step, halvings + 1) {
                    return Err(refusal);
                }
                nearest = residual;
                halvings += 1;
                mesh = self.next_mesh(&traversal, &mesh, image.time, halvings);
                continue;
            }
            match self.solve(image, (z, traversal), &mesh, reuse.take()) {
                Ok(solved) => {
                    return Ok(Adapted {
                        solved,
                        mesh,
                        halvings,
                    });
                }
                Err(newton::SolveFailure::Refused(refusal)) => return Err(refusal),
                Err(newton::SolveFailure::Stuck {
                    z: at,
                    residual,
                    refusal,
                }) => {
                    log::debug!(
                        "event PSS: the search stuck on {} steps: {refusal}",
                        mesh.len()
                    );
                    z = at;
                    refused = Some((residual, refusal));
                }
            }
        }
    }

    /// The mesh of the same step control at half the length, on the steps
    /// `traversal` took over `mesh`: `halvings` is the finer one's.
    fn next_mesh(
        &self,
        traversal: &newton::Traversal,
        mesh: &[Value],
        t0: Value,
        halvings: usize,
    ) -> Vec<Value> {
        let limits = self.step_limits(traversal, mesh, halved_length(halvings));
        let landings = mesh::landings(traversal, mesh);
        let halved = mesh::halved(mesh, &landings, t0);
        mesh::refine(&halved, &landings, t0, &limits, self.guard)
    }

    /// Mesh refinement, linearization and event margins.
    fn certify(
        &self,
        image: &CapturedTransientState,
        adapted: Adapted,
    ) -> Result<Certified, SimulationError> {
        let t0 = image.time;
        let mut iterations = adapted.solved.iterations;
        let mut coarse = adapted.solved;
        let mut coarse_mesh = adapted.mesh;
        let mut halvings = adapted.halvings;
        let mut refinements = 0;
        let mut convergence = certify::MeshConvergence::default();
        let (fine, fine_mesh, mesh_error) = loop {
            refinements += 1;
            let fine_mesh = self.next_mesh(&coarse.traversal, &coarse_mesh, t0, halvings + 1);
            let refined = self.basis.write(image, &coarse.z)?;
            let finer = self.solve_adapted(
                &refined,
                fine_mesh,
                halvings + 1,
                Some((coarse.jacobian.clone(), coarse.exact)),
            )?;
            let (fine, fine_mesh) = (finer.solved, finer.mesh);
            halvings = finer.halvings;
            iterations += fine.iterations;
            if newton::signature(&fine.traversal.events)
                != newton::signature(&coarse.traversal.events)
            {
                // An orbit that grazes a threshold gains or loses its events
                // with the mesh: that is the refusal's name.
                self.certify_margins(&coarse.traversal)?;
                self.certify_margins(&fine.traversal)?;
                return Err(Refusal::mesh_events_moved(
                    coarse.traversal.events.len(),
                    fine.traversal.events.len(),
                ));
            }
            let deviation = self.mesh_deviation(&coarse.traversal, &fine.traversal);
            log::debug!(
                "event PSS: {} steps and {} differ by {} tolerances, at {}",
                coarse_mesh.len(),
                fine_mesh.len(),
                deviation.deviation,
                deviation.worst
            );
            let failure = match convergence.judge(deviation.deviation) {
                certify::MeshVerdict::Converged { error } => break (fine, fine_mesh, error),
                certify::MeshVerdict::Refine { needed } => {
                    if self.resolves(self.max_step, halvings + needed.unwrap_or(1)) {
                        None
                    } else {
                        Some(MeshFailure::TooFine)
                    }
                }
                certify::MeshVerdict::Stalled { .. } => Some(MeshFailure::Stalled),
            };
            if let Some(failure) = failure {
                return Err(Refusal::mesh(
                    &deviation.worst,
                    deviation.deviation,
                    refinements,
                    failure,
                ));
            }
            coarse = fine;
            coarse_mesh = fine_mesh;
        };
        let start = self.basis.write(image, &fine.z)?;
        let mut fine = fine;
        // Forward differences carry the map's curvature over their step: a
        // Jacobian the recurrence did not give is certified as central
        // differences.
        if !fine.exact {
            fine.jacobian =
                self.central_difference_jacobian(image, &fine.z, &fine.traversal, &fine_mesh)?;
        }
        let mut settled = false;
        let linearization_miss = loop {
            let refusal = match self.certify_linearization(
                &start,
                &fine.z,
                &fine.traversal,
                &fine_mesh,
                &fine.jacobian,
            ) {
                Ok(miss) => break miss,
                Err(refusal) => refusal,
            };
            if fine.exact {
                // A recurrence the seeded directions do not confirm gives way
                // to central differences, which must pass the same check. One
                // they confirm is never replaced.
                log::debug!("event PSS: the recurrence gives way to differences: {refusal}");
                fine.jacobian =
                    self.central_difference_jacobian(image, &fine.z, &fine.traversal, &fine_mesh)?;
                fine.exact = false;
            } else if !std::mem::replace(&mut settled, true) {
                // Differences whose step carries a landing across a mesh
                // point read the map on both sides of it. Their columns are
                // taken again on shorter steps, until two lengths agree, and
                // must pass the same check.
                log::debug!("event PSS: the differences are taken on shorter steps: {refusal}");
                fine.jacobian = self.settled_central_difference_jacobian(
                    image,
                    &fine.z,
                    &fine.traversal,
                    &fine_mesh,
                    self.response_tolerance(),
                )?;
            } else {
                return Err(refusal);
            }
        };
        let phi = fine.jacobian.clone();
        let (min_event_gap, _) = self.certify_margins(&fine.traversal)?;
        let (multipliers, evidence) = if phi.is_empty() {
            (Vec::new(), FloquetSpectrumEvidence::NoDynamicModes)
        } else {
            crate::analysis::pss::ShootingNewtonSolver::new(self.config.tolerance)
                .compute_floquet_spectrum_with_abort(&phi, self.abort)
                .map_err(|error| match error {
                    crate::analysis::pss::FloquetSpectrumError::Aborted => SimulationError::Aborted,
                    crate::analysis::pss::FloquetSpectrumError::Numerical(message) => {
                        SimulationError::Circuit(format!(
                            "PSS Floquet spectrum qualification failed: {message}"
                        ))
                    }
                })?
        };
        fine.iterations = iterations;
        Ok(Certified {
            solved: fine,
            mesh: fine_mesh,
            refinements,
            mesh_error,
            linearization_miss,
            min_event_gap,
            multipliers,
            evidence,
        })
    }
}

impl Certified {
    /// The published orbit: its waveform on `[0, T]` in absolute time modulo
    /// the period, and its certification.
    fn publish(
        self,
        basis: &ShootingBasis,
        image: &CapturedTransientState,
        config: &PssConfig,
        period: Value,
        discrete_iterations: usize,
        modules: &crate::circuit::module_variable_units::ModuleVariableUnits,
    ) -> Result<EventPss, SimulationError> {
        let solved = self.solved;
        let waveform = &solved.traversal.result;
        let t0 = image.time;
        let end = t0 + period;
        let phase_zero = boundary::phase_zero_before(end, period);
        let phase_zero = if phase_zero > t0 && phase_zero <= end {
            phase_zero
        } else {
            t0
        };
        // Samples from the period boundary to the window's end come first,
        // then those from the window's start back round to the boundary.
        let mut order: Vec<(Value, usize)> = Vec::with_capacity(waveform.time.len() + 1);
        for (index, &time) in waveform.time.iter().enumerate() {
            if time >= phase_zero {
                order.push((time - phase_zero, index));
            }
        }
        for (index, &time) in waveform.time.iter().enumerate() {
            if time > t0 && time <= phase_zero {
                order.push((time - phase_zero + period, index));
            }
        }
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        order.dedup_by(|later, earlier| later.0 - earlier.0 <= period * 1.0e-12);
        if let Some(first) = order.first_mut() {
            first.0 = 0.0;
        }
        match order.last_mut() {
            Some(last) if (last.0 - period).abs() <= period * 1.0e-9 => last.0 = period,
            _ => {
                if let Some(&(_, index)) = order.first() {
                    order.push((period, index));
                }
            }
        }
        let mut result = PssResult::new(period, 0, order.len());
        result.time = order.iter().map(|(time, _)| *time).collect();
        result.iterations = solved.iterations;
        result.residual_norm = solved.residual * config.tolerance;
        let sampled = |trace: &Vec<Value>| {
            PeriodicWaveform::from_values(order.iter().map(|&(_, index)| trace[index]).collect())
        };
        // Pure digital and real nets have no voltage column in a transient.
        // Keep each surviving column's original MNA kind, including branch
        // unknowns after an omitted digital port. A bridged output has an
        // analog trace and stays visible.
        let kinds = image.circuit.instance_unknown_kinds();
        for (index, (name, trace)) in waveform
            .node_names
            .iter()
            .zip(&waveform.voltages)
            .enumerate()
        {
            if image.circuit.holds_integral(name)
                || (trace.is_empty() && image.circuit.event_only_net_kind(index + 1).is_some())
            {
                continue;
            }
            if trace.len() != waveform.time.len() {
                return Err(SimulationError::Circuit(format!(
                    "PSS has an incomplete voltage trace for '{name}'"
                )));
            }
            result.node_names.push(name.clone());
            result.waveforms.push(sampled(trace));
            result
                .instance_unknowns
                .push(kinds.get(index + 1).copied().flatten());
        }
        if result.instance_unknowns.iter().all(Option::is_none) {
            result.instance_unknowns.clear();
        }
        // A current the traversal names but keeps no samples of (a terminal
        // meter's label the deck does not read as a current) is not a branch
        // of the orbit.
        let (branch_names, branch_waveforms) = waveform
            .branch_names
            .iter()
            .zip(&waveform.branch_currents)
            .filter(|(name, trace)| !trace.is_empty() && !image.circuit.holds_integral(name))
            .map(|(name, trace)| (name.clone(), sampled(trace)))
            .unzip();
        result.branch_names = branch_names;
        result.branch_waveforms = branch_waveforms;
        // What the deck reads inside a Verilog-A instance, sampled with the
        // orbit, as native shooting publishes it: a module variable (`X1:g`),
        // a terminal current's label (`X1:ip`) and an instance's power. The
        // traversal records every device's values; the orbit keeps these.
        let read = Engine::veriloga_terminal_meter_observables(&image.circuit, &image.solution)?;
        let mut device_traces: Vec<crate::analysis::PssDeviceTrace> = Vec::new();
        for (device, parameter, _) in read {
            if device_traces.iter().any(|trace| {
                trace.device.eq_ignore_ascii_case(&device) && trace.parameter == parameter
            }) {
                continue;
            }
            let traces = &waveform.device_op_traces;
            let Some(trace) = traces
                .iter()
                .find(|trace| {
                    trace.device_name.eq_ignore_ascii_case(&device) && trace.parameter == parameter
                })
                .or_else(|| {
                    traces.iter().find(|trace| {
                        trace.device_name.eq_ignore_ascii_case(&device)
                            && trace.parameter.eq_ignore_ascii_case(&parameter)
                    })
                })
            else {
                continue;
            };
            let values = order
                .iter()
                .map(|&(_, index)| trace.values.get(index).copied().unwrap_or(Value::NAN))
                .collect();
            let units = modules.units_of(&device, &parameter).map(str::to_owned);
            device_traces.push(crate::analysis::PssDeviceTrace::over_period(
                device, parameter, units, values,
            ));
        }
        result.device_traces = device_traces;
        result.set_floquet_spectrum(
            self.multipliers.clone(),
            self.evidence,
            FloquetOrbitKind::Driven,
        );
        let is_stable = result.is_stable();
        let events = solved
            .traversal
            .events
            .iter()
            .map(|event| {
                (
                    basis.discrete_name(event.quantity).to_owned(),
                    event.time.rem_euclid(period),
                )
            })
            .collect();
        let certification = EventCertification {
            boundary_phase: t0.rem_euclid(period),
            discrete_iterations,
            mesh_refinements: self.refinements,
            mesh_error: self.mesh_error,
            linearization_miss: self.linearization_miss,
            min_event_gap: self.min_event_gap,
            events,
        };
        let analysis = PssAnalysisResult {
            result,
            iterations: solved.iterations,
            final_residual: solved.residual * config.tolerance,
            period,
            monodromy: solved.jacobian,
            mesh: self.mesh.iter().map(|time| time - t0).collect(),
            recurrence_confirmed: solved.exact,
            floquet_multipliers: self.multipliers,
            is_stable,
        };
        Ok(EventPss {
            analysis,
            basis: basis.names().to_vec(),
            state: solved.z,
            certification,
            orbit: EventOrbitCache::default(),
        })
    }
}

#[cfg(test)]
mod tests;
