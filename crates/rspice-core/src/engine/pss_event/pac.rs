//! Periodic small-signal analysis around an event orbit, in the time domain.
//!
//! An orbit event shooting solved has no harmonic-balance projection to
//! linearize: its switches change inside the period. PAC (and PXF, which
//! reads its conversion matrix) runs on the orbit itself instead.
//!
//! - **The orbit.** The retained coordinates are written into the image the
//!   solve's own stabilization and boundary reproduce, and one period is
//!   traversed; it must close within the transient tolerances the orbit was
//!   certified against.
//! - **The linearized period.** Where the period map's variational
//!   recurrence is its exact derivative ([`super::variational`]), PAC runs on
//!   it ([`super::forced`]): each step is the transient's own companion step,
//!   driven by the input at its end, and a switch whose control the input
//!   reaches changes at an instant that moves with it. Elsewhere (the Xyce
//!   dialect, a device whose state a segment does not take from its start)
//!   the circuit's small-signal operator `Y(jω) = G + jωC` is read at every
//!   accepted point at `ω = 1`, on one scratch circuit that takes the run's
//!   device state at each point, and one step of the period is
//!   `(C_k/h + θG_k)·x_k = (C_{k−1}/h − (1−θ)G_{k−1})·x_{k−1} + b·(θu_k + (1−θ)u_{k−1})`,
//!   with `θ = ½` (trapezoidal), and `θ = 1` on an algebraic row and on the
//!   step a switch changes in, as the transient restarts its integration
//!   there. `G`, `C`, `A` and `B` live on the circuit matrix's stored
//!   positions, and each step's `A` is factored once by the sparse solver the
//!   transient uses. Those steps hold every switch to its instant, so an
//!   input that reaches a switch's control is refused there. A Verilog-A
//!   instance adds the rows it adds to the recurrence, with `θ = 1` on a
//!   `ddt`'s rate, which `θ = ½` would leave alternating from step to step.
//! - **The periodic response.** For `u(t) = e^{jωt}` the response satisfies
//!   `x(t₀ + T) = e^{jωT}·x(t₀)`. A sweep from rest gives `r(ω)`, the
//!   recurrence's monodromy `M` gives `x(t₀) = (e^{jωT}I − M)⁻¹·r(ω)`, and a
//!   second sweep gives `x(t_k)`. `M` is formed once, one block sweep of its
//!   columns, and reduced to Hessenberg form ([`super::monodromy`]), so each
//!   frequency's periodicity solve is O(n²). Sideband `m` is
//!   `Y_m = (1/T)∫x(t)·e^{−j(ω+mω₀)t}dt` over absolute time, by the
//!   trapezoidal rule on the mesh; an input at sideband `m'` is the same
//!   solve at `ω + m'ω₀`.
//! - **Scope.** A Verilog-A instance that does what neither carries
//!   ([`super::instances`]), or a small-signal stamp that is not linear in
//!   frequency, is refused by name.
//! - **Certification.** The sweep's endpoints and its largest response are
//!   recomputed on the halved mesh and must agree within the analysis's
//!   relative tolerance and the run's voltage tolerance; halving goes on
//!   by the orbit's own Richardson rule ([`super::certify::MeshConvergence`]).

use std::cell::RefCell;

use super::basis::CoordinateUnit;
use super::certify::RebuiltPeriod;
use super::forced::{ForcedPeriod, HeldBecause};
use super::instances::{Declined, Obstacle, Stamped};
use super::monodromy::Monodromy;
use super::newton::Orbit;
use super::pnoise::{NoiseCatalog, PointNoise};
use super::variational::Layout;
use super::{DISCRETE_ITERATIONS, EVENT_CARRIER, boundary, hertz};
use crate::abort_signal::AbortSignal;
use crate::analysis::pac::{PacConfig, PacResult};
use crate::circuit::ConductanceReader;
use crate::engine::ac::{SmallSignalAnalysisKind, SmallSignalFrequency};
use crate::engine::transient::state_capture::{
    AcceptedPointObserver, AcceptedStep, CapturedTransientState,
};
use crate::engine::{
    Engine, PacAnalysisResult, PssOperatingPoint, SimulationError, UnsupportedCapabilityError,
};
use crate::identity::AnalysisKind;
use crate::solver::{ComplexMatrix, FactorizationRequest, StaticMatrix};
use crate::{CircuitData, Complex64, Netlist, Value};

pub(super) const SMALL_SIGNAL_MESH_UNCERTIFIED: &str =
    "analysis.periodic.small_signal_mesh_uncertified";

/// A small-signal analysis's refusal on an event orbit, naming the analysis
/// and, where one is in the way, the instance.
pub(super) fn small_signal_refusal(
    analysis: AnalysisKind,
    token: &'static str,
    detail: String,
    instance: Option<&str>,
) -> SimulationError {
    let error = UnsupportedCapabilityError::new(token, detail).for_analysis_kind(analysis);
    match instance {
        Some(instance) => error.for_instance(instance.to_owned()),
        None => error,
    }
    .into()
}

/// The refusal of what a Verilog-A instance does that the linearized period
/// does not carry.
pub(super) fn instance_refusal(analysis: AnalysisKind, obstacle: &Obstacle) -> SimulationError {
    let Obstacle { instance, sentence } = obstacle;
    let detail = match analysis {
        AnalysisKind::Stb => format!(
            "The loop gain cannot be measured around this steady state: {sentence}. Measure it \
             with a small sine in a transient analysis instead."
        ),
        AnalysisKind::PNoise => format!("PNOISE cannot linearize this steady state: {sentence}."),
        _ => format!(
            "{} cannot linearize this steady state: {sentence}. Add a small sine to the input \
             and measure the response with a transient analysis instead.",
            analysis_name(analysis)
        ),
    };
    small_signal_refusal(analysis, EVENT_CARRIER, detail, Some(instance))
}

/// The name a refusal gives `analysis`.
fn analysis_name(analysis: AnalysisKind) -> &'static str {
    match analysis {
        AnalysisKind::PNoise => "PNOISE",
        AnalysisKind::Pxf => "PXF",
        AnalysisKind::Stb => "STB",
        _ => "PAC",
    }
}

/// The small-signal operator at one accepted point of the period.
pub(super) struct Operator {
    time: Value,
    /// `G` on the structure's stored positions.
    pub(super) g: Vec<Value>,
    /// `C` on the structure's stored positions.
    pub(super) c: Vec<Value>,
    /// Every voltage and then current switch's state.
    switches: Vec<u64>,
    /// Every device noise source at this point, when the period collects
    /// them.
    pub(super) noise: Vec<PointNoise>,
    /// Every solution-controlled capacitor at this point, whose law the
    /// period adds once it has the orbit's rates.
    capacitors: Vec<crate::circuit::CapacitanceAtInstant>,
    /// Every code model's state as event shooting carries it, `None` for one
    /// it carries none of. Read only by the held period, which refuses an
    /// input that moves one's change.
    events: Vec<Option<EventSample>>,
    /// The solution here, read only by the held period's refusal.
    solution: Vec<Value>,
    /// What the runtime Verilog-A instances left out of the operators add to
    /// them, which only the held period places.
    instances: Stamped,
}

/// What an accepted point holds of one code model event shooting carries:
/// its discrete words, and each input it changes state on, as the nodes
/// whose difference is the input, its level and the way it must cross.
#[derive(Clone, Debug, PartialEq)]
struct EventSample {
    words: Vec<u64>,
    controls: Vec<((usize, usize), Value, Option<bool>)>,
}

impl EventSample {
    /// Every code model's sample at an accepted point of `circuit`.
    fn of(circuit: &CircuitData) -> Vec<Option<Self>> {
        circuit
            .xspice_instances
            .iter()
            .map(|instance| {
                instance.event_state().map(|state| Self {
                    words: state.words.iter().map(|&(_, word)| word).collect(),
                    controls: instance.event_controls(),
                })
            })
            .collect()
    }
}

/// One step of the linearized period.
pub(super) struct Step {
    /// `A`, factored once by the sparse solver and reused by every solve.
    a: RefCell<StaticMatrix>,
    /// `B` on the period's stored positions.
    b: Vec<Value>,
    /// Each row's `θ`: the weight of the input at the step's end.
    pub(super) theta: Vec<Value>,
    /// The switches that change in this step.
    pub(super) changes: Vec<usize>,
    /// The code models that change state in this step, each with the nodes
    /// of the inputs it changes state on that crossed their levels in it.
    pub(super) logic: Vec<(usize, Vec<(usize, usize)>)>,
}

/// The linearized period of an event orbit.
pub(super) struct LinearPeriod {
    /// The analysis that reads it, which its refusals name.
    analysis: AnalysisKind,
    pub(super) n: usize,
    pub(super) period: Value,
    /// Every accepted point's absolute time from the start of the period
    /// that holds the boundary.
    pub(super) phases: Vec<Value>,
    /// The row and column of every stored position.
    positions: Vec<(usize, usize)>,
    pub(super) steps: Vec<Step>,
    pub(super) monodromy: Monodromy,
    pub(super) excitation: Vec<Value>,
    /// Every accepted point's device noise sources, when collected.
    pub(super) noise: Vec<Vec<PointNoise>>,
}

/// One input frequency's periodic response.
struct Response {
    /// `x(t_k)` at every accepted point.
    trajectory: Vec<Vec<Complex64>>,
}

/// Inputs swept together: their right-hand sides share each step's factored
/// solve, and their sweeps hold `n` values apiece.
pub(super) const RESPONSES_PER_BLOCK: usize = 16;

/// What one input's response is read for.
#[derive(Clone, Copy)]
pub(super) struct Reading {
    /// The input's angular frequency `ω`.
    pub(super) omega: Value,
    /// The first sideband `m` read, at `ω + m·ω₀`.
    pub(super) first: i32,
    /// How many consecutive sidebands are read.
    pub(super) count: usize,
    /// Every unknown when `None`; else an output and its reference, read as
    /// their difference.
    pub(super) entries: Option<(usize, Option<usize>)>,
}

/// The sidebands a period's response is read at, one entry of `sidebands`
/// per reading, and the size of each waveform they are read from.
pub(super) struct Spectra {
    /// Each reading's sidebands, each of every entry it reads.
    pub(super) sidebands: Vec<Vec<Vec<Complex64>>>,
    /// Each reading's entries' sizes `(1/T)∫|x(t)|dt`, over absolute time at
    /// the reading's frequency: no sideband of the waveform is larger.
    pub(super) sizes: Vec<Vec<Value>>,
}

/// The linearized period a PAC reads.
enum SmallSignalPeriod {
    /// The period map's recurrence, which moves each switch's instant with
    /// the input.
    Timed(Box<ForcedPeriod>),
    /// Theta steps, which hold each switch to the instant the orbit changes
    /// it.
    Held(Box<LinearPeriod>, HeldBecause),
}

impl SmallSignalPeriod {
    /// Whether the period answers a steady `excitation` as the map does. Theta
    /// steps move no edge and have none to get wrong.
    fn confirmed(
        &self,
        orbit: &Orbit<'_>,
        from: (&CapturedTransientState, &[Value]),
        excitation: &[Value],
    ) -> Result<bool, SimulationError> {
        match self {
            Self::Timed(period) => period.confirmed(orbit, from, excitation),
            Self::Held(..) => Ok(true),
        }
    }

    fn read(
        &self,
        excitation: &[Value],
        readings: &[Reading],
        fundamental: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<Vec<Complex64>>>, SimulationError> {
        match self {
            Self::Timed(period) => period.read(excitation, readings, fundamental, abort),
            Self::Held(period, _) => period.read(readings, fundamental, abort),
        }
    }

    fn read_sized(
        &self,
        excitation: &[Value],
        readings: &[Reading],
        fundamental: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Spectra, SimulationError> {
        match self {
            Self::Timed(period) => period.read_sized(excitation, readings, fundamental, abort),
            Self::Held(period, _) => period.read_sized(readings, fundamental, abort),
        }
    }
}

/// The refusal of a frequency whose rotation over the period is a
/// multiplier of the orbit: an undamped natural response at that frequency.
pub(super) fn singular_refusal(analysis: AnalysisKind, omega: Value) -> SimulationError {
    let frequency = hertz(omega / std::f64::consts::TAU);
    let detail = format!(
        "{} cannot solve at {frequency}: in its periodic steady state the circuit has an \
         undamped natural response at this frequency, so the small-signal response there is \
         unbounded. Sweep frequencies that avoid {frequency}, or add the loss the real circuit \
         has.",
        analysis_name(analysis)
    );
    small_signal_refusal(analysis, EVENT_CARRIER, detail, None)
}

/// A time in seconds to four significant digits: `5.505 us`.
pub(super) fn seconds(value: Value) -> String {
    const PREFIXES: [(Value, &str); 5] = [
        (1.0, "s"),
        (1e-3, "ms"),
        (1e-6, "us"),
        (1e-9, "ns"),
        (1e-12, "ps"),
    ];
    let (scale, unit) = PREFIXES
        .into_iter()
        .find(|&(scale, _)| value.abs() >= scale)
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

impl Engine {
    /// PAC around an orbit event shooting solved, for `analysis`, which a
    /// refusal names: PAC itself, or a PXF that reads one of its transfers.
    pub(in crate::engine) fn run_event_pac(
        &self,
        netlist: &Netlist,
        mut config: PacConfig,
        operating_point: &PssOperatingPoint,
        analysis: AnalysisKind,
        abort: &dyn AbortSignal,
    ) -> Result<PacAnalysisResult, SimulationError> {
        let name = analysis_name(analysis);
        operating_point.authenticate_event_orbit_for_reuse(
            netlist,
            &self.config,
            operating_point.config(),
        )?;
        let orbit_netlist = super::orbit_netlist(netlist);
        let netlist = orbit_netlist.as_ref();
        let input_name = config
            .input_source
            .clone()
            .ok_or_else(|| SimulationError::Circuit(format!("{name} requires an input source")))?;
        config.fundamental_freq = operating_point.analysis().result.frequency;
        config
            .validate()
            .map_err(|e| SimulationError::Circuit(format!("Invalid {name} config: {e}")))?;
        let swept = config
            .try_frequency_points_with_abort(abort)
            .map_err(|error| {
                error.into_simulation_error(&format!("Invalid {name} frequency sweep"))
            })?;
        let frequencies: Vec<Value> = swept
            .iter()
            .map(|&value| config.input_frequency(value))
            .collect();
        if frequencies.is_empty() {
            return Err(SimulationError::Circuit(format!(
                "{name} frequency sweep produced no points"
            )));
        }
        let pss_config = operating_point.config();
        let prepared = self.shared_prepared(netlist, operating_point, abort)?;
        if prepared.basis.names() != operating_point.shooting_state_basis() {
            return Err(small_signal_refusal(
                analysis,
                EVENT_CARRIER,
                format!(
                    "{name} cannot use the PSS result: the circuit rebuilt for this {name} has \
                     different state variables from the circuit the PSS solved. Run the PSS \
                     again, then this {name}."
                ),
                None,
            ));
        }
        let circuit = &prepared.image.circuit;
        #[cfg(feature = "veriloga")]
        if circuit.has_mixed_signal_hosts() {
            Self::ensure_analysis_capability(circuit, crate::engine::CapabilityAnalysis::Pac)?;
        }
        let excitation = input_excitation(circuit, &input_name, name)?;
        let node_names = circuit.node_names_sorted();
        let branch_names = circuit.branch_names_sorted();
        let num_nodes = circuit.num_nodes();
        let output = output_selection(
            config.output_node.as_deref(),
            config.output_ref.as_deref(),
            netlist,
            &node_names,
            name,
        )?;
        let structure = self.build_matrix(circuit)?;
        let orbit = prepared.orbit(netlist, pss_config, abort);
        let z = operating_point.shooting_state();
        let rebuilt = super::shared_rebuilt(operating_point, &orbit, &prepared, analysis)?;
        let start = &rebuilt.start;
        let reltol = config.reltol;
        let abstol = prepared.mesh_tolerance.1;
        let fundamental = std::f64::consts::TAU * config.fundamental_freq;
        let count = (config.sideband_min..=config.sideband_max).count();
        let every_unknown = |frequency: Value| Reading {
            omega: std::f64::consts::TAU * frequency,
            first: config.sideband_min,
            count,
            entries: None,
        };
        let probes: Vec<Reading> = probe_frequencies(&frequencies)
            .into_iter()
            .map(every_unknown)
            .collect();
        let retained = Some(operating_point.analysis());
        // The period on `mesh`: the theta steps when it is `held`; else the
        // map's recurrence, which carries the switches' timing, where it is
        // the map's derivative there.
        let period_on = |mesh: &[Value],
                         held: Option<HeldBecause>|
         -> Result<Option<SmallSignalPeriod>, SimulationError> {
            let Some(held) = held else {
                return Ok(orbit
                    .forced_period(analysis, start, z, mesh, retained)?
                    .map(|period| SmallSignalPeriod::Timed(Box::new(period))));
            };
            orbit
                .linear_period(analysis, (start, z), mesh, &structure, &excitation, None)
                .map(|period| Some(SmallSignalPeriod::Held(Box::new(period), held)))
        };
        // The response on the orbit's mesh halved until two agree.
        let highest = frequencies
            .iter()
            .fold(0.0, |most: Value, frequency| most.max(frequency.abs()))
            + Value::from(config.sideband_min.abs().max(config.sideband_max.abs()))
                * config.fundamental_freq;
        let certified = |held: Option<HeldBecause>| {
            orbit.settle(
                &rebuilt,
                (highest, reltol),
                |mesh| {
                    let Some(period) = period_on(mesh, held)? else {
                        return Ok(None);
                    };
                    let spectra = period.read_sized(&excitation, &probes, fundamental, abort)?;
                    Ok(Some((period, spectra)))
                },
                |coarse: &Spectra, fine: &Spectra| {
                    coarse
                        .sidebands
                        .iter()
                        .zip(&fine.sidebands)
                        .zip(coarse.sizes.iter().zip(&fine.sizes))
                        .map(|((a, b), sizes)| deviation(a, b, sizes, num_nodes, reltol, abstol))
                        .fold((0.0, 0), |worst, (value, node)| {
                            if value > worst.0 {
                                (value, node)
                            } else {
                                worst
                            }
                        })
                },
                |unsettled| {
                    let node = node_names.get(unsettled.worst).map_or("?", String::as_str);
                    small_signal_refusal(
                        analysis,
                        SMALL_SIGNAL_MESH_UNCERTIFIED,
                        format!(
                            "{name}'s answer did not settle: with every time step halved {}, the \
                             response at {} still changed by {} times its tolerance, {}. {}, then \
                             run the PSS and this {name} again.",
                            super::halvings(unsettled.refinements),
                            super::plain_name(&format!("V({node})")),
                            super::three_figures(unsettled.deviation),
                            unsettled.failure.why(),
                            unsettled.failure.remedy()
                        ),
                        None,
                    )
                },
            )
        };
        // The PSS confirmed how the period answers its start. How the edges
        // answer this input is the PAC's to confirm, or the theta steps', which
        // refuse an input that moves one.
        let fine = match certified(None)? {
            Some((period, _)) if period.confirmed(&orbit, (start, z), &excitation)? => period,
            _ => {
                let held = orbit.held(analysis, start, z, &rebuilt.mesh)?;
                certified(Some(held))?
                    .expect("the theta steps form on every mesh")
                    .0
            }
        };
        // Theta steps hold every switch to its instant: an input that moves
        // one is refused there.
        if let SmallSignalPeriod::Held(period, held) = &fine {
            period.refuse_moving_crossings(circuit, &frequencies, *held)?;
        }
        // The unknowns the result shows, each with its name: all but those
        // that hold the integral of an `idt()`.
        let shown = |names: &[String], first: usize| -> (Vec<usize>, Vec<String>) {
            (first..)
                .zip(names)
                .filter(|(_, name)| !circuit.holds_integral(name))
                .map(|(unknown, name)| (unknown, name.clone()))
                .unzip()
        };
        let (nodes, shown_nodes) = shown(&node_names, 0);
        let (branches, shown_branches) = shown(&branch_names, num_nodes);
        let mut result = if output.is_some() {
            PacResult::new(
                config.fundamental_freq,
                frequencies.clone(),
                config.sideband_min,
                config.sideband_max,
                shown_nodes,
                shown_branches,
            )
        } else {
            PacResult::new_without_conversion_matrix(
                config.fundamental_freq,
                frequencies.clone(),
                config.sideband_min,
                config.sideband_max,
                shown_nodes,
                shown_branches,
            )
        }
        .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        result.set_input_source(&input_name);
        if let Some(name) = &config.output_node {
            result.set_output_node(name);
        }
        result.pac_magnitude = config.pac_magnitude;
        result.include_dc = config.include_dc;
        if let Some(harmonic) = config.relative_harmonic {
            result
                .set_relative_sweep(harmonic, swept)
                .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        }
        // Each frequency's own response is read at every unknown; with an
        // output, each other input sideband's response is read there alone.
        let inputs: Vec<i32> = (config.sideband_min..=config.sideband_max)
            .filter(|&input| input != 0)
            .collect();
        let readings: Vec<Reading> = frequencies
            .iter()
            .flat_map(|&frequency| {
                let own = every_unknown(frequency);
                let inputs = &inputs;
                let shifted = output.into_iter().flat_map(move |selection| {
                    inputs.iter().map(move |&input| Reading {
                        omega: own.omega + Value::from(input) * fundamental,
                        first: config.sideband_min - input,
                        count,
                        entries: Some(selection),
                    })
                });
                std::iter::once(own).chain(shifted)
            })
            .collect();
        let mut read = fine
            .read(&excitation, &readings, fundamental, abort)?
            .into_iter();
        for index in 0..frequencies.len() {
            let spectra = read.next().expect("every frequency is read");
            for (k, values) in (config.sideband_min..=config.sideband_max).zip(&spectra) {
                let data = result.get_sideband_data_mut(index, k).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "PAC result is missing frequency {index}, sideband {k}"
                    ))
                })?;
                for (node, &unknown) in nodes.iter().enumerate() {
                    data.set_voltage(node, values[unknown])
                        .map_err(|error| SimulationError::Circuit(error.to_string()))?;
                }
                for (branch, &unknown) in branches.iter().enumerate() {
                    data.set_current(branch, values[unknown])
                        .map_err(|error| SimulationError::Circuit(error.to_string()))?;
                }
            }
            let Some((out, reference)) = output else {
                continue;
            };
            let at = |values: &[Complex64]| {
                values[out] - reference.map_or(Complex64::new(0.0, 0.0), |r| values[r])
            };
            let shifted: Vec<_> = inputs
                .iter()
                .map(|_| read.next().expect("every input sideband is read"))
                .collect();
            let mut shifted = shifted.iter();
            for input in config.sideband_min..=config.sideband_max {
                let response = if input == 0 { None } else { shifted.next() };
                for output_sideband in config.sideband_min..=config.sideband_max {
                    let offset = (output_sideband - config.sideband_min) as usize;
                    let value = match response {
                        None => at(&spectra[offset]),
                        Some(response) => response[offset][0],
                    };
                    result
                        .conversion_matrix
                        .set(index, output_sideband, input, value)
                        .map_err(|error| SimulationError::Circuit(error.to_string()))?;
                }
            }
        }
        result.set_convergence_info(
            operating_point.analysis().iterations.max(1),
            operating_point.analysis().final_residual,
        );
        Ok(PacAnalysisResult {
            result,
            fundamental_freq: config.fundamental_freq,
            converged: true,
        })
    }
}

/// The unit small-signal excitation of the named independent source: one
/// volt on a voltage source's branch equation, one ampere from a current
/// source's positive terminal to its negative.
pub(super) fn input_excitation(
    circuit: &CircuitData,
    name: &str,
    analysis: &str,
) -> Result<Vec<Value>, SimulationError> {
    let name = name.trim();
    let mut excitation = vec![0.0; circuit.matrix_size()];
    if let Some(index) = circuit
        .voltage_sources
        .names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
    {
        let row = circuit
            .get_branch_matrix_index(circuit.voltage_sources.branch_indices[index])
            .checked_sub(1)
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "{analysis} input voltage source '{name}' has no equation row"
                ))
            })?;
        excitation[row] = 1.0;
        return Ok(excitation);
    }
    if let Some(index) = circuit
        .current_sources
        .names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
    {
        let (positive, negative) = (
            circuit.current_sources.node_pos[index],
            circuit.current_sources.node_neg[index],
        );
        if positive > 0 {
            excitation[positive - 1] -= 1.0;
        }
        if negative > 0 {
            excitation[negative - 1] += 1.0;
        }
        return Ok(excitation);
    }
    Err(SimulationError::Circuit(format!(
        "{analysis} input source '{name}' not found among independent sources"
    )))
}

/// The output node and its reference, as unknown indices.
pub(super) fn output_selection(
    output: Option<&str>,
    reference: Option<&str>,
    netlist: &Netlist,
    node_names: &[String],
    analysis: &str,
) -> Result<Option<(usize, Option<usize>)>, SimulationError> {
    let Some(name) = output.map(str::trim) else {
        return Ok(None);
    };
    let find = |name: &str| {
        node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "{analysis} output node '{name}' not found in circuit nodes"
                ))
            })
    };
    if netlist.ground_policy().is_ground(name) {
        return Err(SimulationError::Circuit(format!(
            "{analysis} output node cannot be ground"
        )));
    }
    let output = find(name)?;
    let reference = match reference.map(str::trim) {
        Some(reference)
            if !reference.is_empty() && !netlist.ground_policy().is_ground(reference) =>
        {
            Some(find(reference)?)
        }
        _ => None,
    };
    if reference == Some(output) {
        return Err(SimulationError::Circuit(format!(
            "{analysis} output node and reference node must be different"
        )));
    }
    Ok(Some((output, reference)))
}

/// The sweep's endpoints and its geometric middle, where the halved mesh
/// is compared.
pub(super) fn probe_frequencies(frequencies: &[Value]) -> Vec<Value> {
    let mut probes = vec![frequencies[0]];
    if frequencies.len() > 2 {
        probes.push(frequencies[frequencies.len() / 2]);
    }
    if frequencies.len() > 1 {
        probes.push(frequencies[frequencies.len() - 1]);
    }
    probes
}

/// The largest disagreement of two spectra's node voltages, and the node it
/// is at, in units of `reltol·S + abstol`, `S` the larger of the two meshes'
/// sizes of the node's waveform, `(1/T)∫|x(t)|dt`.
///
/// A sideband `Y = (1/T)∫x(t)·e^{−jΩt}dt` is the sum of each step's share of
/// the waveform. The mesh resolves the waveform at each point to the
/// tolerance of its size there, so it resolves the sum to `reltol·S`: what
/// it cancels is not resolved closer than the shares that cancel. `S` lies
/// between `|Y|`, which it is for a waveform that holds its phase over the
/// period (V(out) of a converter), and the waveform's peak, the size the PSS
/// judges each state by. Where a pulse's two moving edges nearly cancel, as
/// a comparator's output's do, `S` is the edges' size, not their difference.
fn deviation(
    coarse: &[Vec<Complex64>],
    fine: &[Vec<Complex64>],
    (coarse_sizes, fine_sizes): (&Vec<Value>, &Vec<Value>),
    num_nodes: usize,
    reltol: Value,
    abstol: Value,
) -> (Value, usize) {
    let mut worst = (0.0, 0);
    for (a, b) in coarse.iter().zip(fine) {
        for (node, (a, b)) in a.iter().zip(b).take(num_nodes).enumerate() {
            let size = coarse_sizes[node].max(fine_sizes[node]);
            let tolerance = reltol * size + abstol;
            let value = (a - b).norm() / tolerance;
            if value > worst.0 {
                worst = (value, node);
            }
        }
    }
    worst
}

/// The period the retained coordinates and `mesh`, given from the boundary,
/// describe, after checking that it closes; the discrete state is carried a
/// period on while it does not come back.
pub(super) fn reproduce_boundary(
    orbit: &Orbit<'_>,
    image: &CapturedTransientState,
    z: &[Value],
    mesh: &[Value],
    analysis: AnalysisKind,
) -> Result<RebuiltPeriod, SimulationError> {
    let name = analysis_name(analysis);
    let mut image = image.clone();
    let mut mesh = boundary::shifted(mesh, image.time);
    let period = orbit.config.period();
    let (reltol, abstol, _) = orbit.mesh_tolerance;
    for _ in 0..=DISCRETE_ITERATIONS {
        let traversal = orbit.traverse(&image, z, &mesh)?;
        if orbit.discrete_state(&image)? == orbit.discrete_state(&traversal.end)? {
            let mut worst = (0.0, 0);
            for (index, (start, end)) in z.iter().zip(&traversal.z_end).enumerate() {
                if orbit.basis.unit(index) != CoordinateUnit::Volt {
                    continue;
                }
                let tolerance = reltol * start.abs().max(end.abs()) + abstol;
                let value = (end - start).abs() / tolerance;
                if value > worst.0 {
                    worst = (value, index);
                }
            }
            if worst.0 > 1.0 {
                return Err(small_signal_refusal(
                    analysis,
                    EVENT_CARRIER,
                    format!(
                        "{name} cannot rebuild the periodic steady state the PSS found: started \
                         from the PSS result, {} does not come back to its starting value after \
                         one period, missing it by {:.1} times the tolerance. Run the PSS \
                         again, then this {name}.",
                        orbit.basis.name(worst.1),
                        worst.0
                    ),
                    None,
                ));
            }
            return Ok(RebuiltPeriod {
                start: orbit.basis.write(&image, z)?,
                landings: super::mesh::landings(&traversal, &mesh),
                mesh,
            });
        }
        image = traversal.end;
        mesh = boundary::shifted(&mesh, period);
    }
    Err(small_signal_refusal(
        analysis,
        EVENT_CARRIER,
        format!(
            "{name} cannot rebuild the periodic steady state the PSS found: started from the PSS \
             result, the circuit's switches are not in the same states after one period. Run \
             the PSS again, then this {name}."
        ),
        None,
    ))
}

/// Reads `Y(jω) = G + jωC` at accepted points on one scratch circuit, linked
/// to the structure once: at every point the run's evolving device state is
/// copied into it, and one matrix takes every fill.
pub(super) struct Linearizer<'a> {
    circuit: CircuitData,
    matrix: ComplexMatrix,
    stored: usize,
    /// Each stored `(row, column)`'s index in `G` and `C`.
    positions: std::collections::HashMap<(usize, usize), usize>,
    noise: Option<&'a NoiseCatalog>,
    /// Whether the runtime Verilog-A instances are read elsewhere, and so
    /// left out of the operators.
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    leaves_instances: bool,
}

impl<'a> Linearizer<'a> {
    pub(super) fn new(
        engine: &Engine,
        circuit: &CircuitData,
        structure: &StaticMatrix,
        noise: Option<&'a NoiseCatalog>,
    ) -> Result<Self, SimulationError> {
        let mut circuit = circuit.clone();
        circuit.link_indices(structure);
        engine.prepare_conductances(&mut circuit, ConductanceReader::SmallSignal)?;
        if noise.is_some() {
            engine.prepare_conductances(&mut circuit, ConductanceReader::Noise)?;
        }
        Ok(Self {
            circuit,
            matrix: ComplexMatrix::from_real_structure(structure),
            stored: structure.stored_positions().count(),
            positions: structure
                .stored_positions()
                .enumerate()
                .map(|(index, position)| (position, index))
                .collect(),
            noise,
            leaves_instances: false,
        })
    }

    /// Leave the runtime Verilog-A instances out of the operators.
    pub(super) fn without_instances(self) -> Self {
        Self {
            leaves_instances: true,
            ..self
        }
    }

    /// The operator at `time` of the run whose circuit and solution there are
    /// `run` and `solution`, read at `omega` and split into `G` and `C`; the
    /// device noise sources are read when `with_noise` and the period
    /// collects them.
    pub(super) fn operator(
        &mut self,
        time: Value,
        run: &CircuitData,
        solution: &[Value],
        omega: Value,
        with_noise: bool,
    ) -> Result<Operator, SimulationError> {
        let circuit = &mut self.circuit;
        circuit.restore_nonlinear_state(run.transient_trial_state_snapshot());
        #[cfg(feature = "veriloga")]
        if self.leaves_instances {
            *circuit.veriloga_devices_mut() = Default::default();
        }
        Engine::prepare_small_signal_state(circuit, solution)?;
        // A code model that probes on its live instance keeps no copy in the
        // run's trial state, so the restore above leaves this copy as it was
        // last evaluated: at the boundary, or at the point before this one.
        // One whose every move event shooting's recurrence states is read as
        // the run holds it here, its inputs at this point: its output
        // partials follow the state it keeps.
        for (instance, live) in circuit
            .xspice_instances
            .iter_mut()
            .zip(&run.xspice_instances)
        {
            if live.event_sources_are_complete() {
                *instance = live.clone();
                instance.make_mut().read_inputs(solution);
            }
        }
        // One whose partials are its outputs' exact derivatives is evaluated
        // here at this point's solution, which its stamp then linearizes.
        for instance in &mut circuit.xspice_instances {
            if instance.is_differentiable_memoryless() {
                instance
                    .make_mut()
                    .evaluate_memoryless_at(solution, time)
                    .map_err(|error| {
                        SimulationError::Circuit(format!("{}: {error}", instance.name))
                    })?;
            }
        }
        // A behavioural expression of `time` is read at this point of the
        // orbit, not at the t = 0 an AC analysis reads it at: a mixer's
        // gain is the one it has here.
        let capacitors = circuit
            .prepare_behavioral_small_signal_at_instant(
                solution,
                time,
                omega / std::f64::consts::TAU,
            )
            .map_err(SimulationError::Circuit)?;
        Engine::try_fill_small_signal_matrix_with_vbic_delay_mode(
            circuit,
            &mut self.matrix,
            solution,
            SmallSignalFrequency::from_omega(omega),
            SmallSignalAnalysisKind::Ac,
            true,
            true,
        )?;
        let mut g = Vec::with_capacity(self.stored);
        let mut c = Vec::with_capacity(self.stored);
        self.matrix.for_each_stored(|_, _, value| {
            g.push(value.re);
            c.push(value.im);
        });
        if omega != 1.0 {
            c.iter_mut().for_each(|entry| *entry /= omega);
        }
        let switches = circuit
            .vswitches
            .iter()
            .map(|switch| switch.state() as u64)
            .chain(circuit.iswitches.iter().map(|switch| switch.state() as u64))
            .collect();
        let noise = match self.noise {
            Some(catalog) if with_noise => catalog.collect(circuit, solution)?,
            _ => Vec::new(),
        };
        Ok(Operator {
            time,
            g,
            c,
            switches,
            noise,
            capacitors,
            events: Vec::new(),
            solution: Vec::new(),
            instances: Stamped::default(),
        })
    }

    /// Add every solution-controlled capacitor's `i = C(x)·dv/dt` to the
    /// operators of one period. Its charge carries `±C` on its terminals,
    /// differenced as a charge, `d(C·δv)/dt`; what the law adds to that is
    /// the conductance `±(dC/dx)·dv/dt` on every input of `C` less `Ċ` on
    /// `δv`. The rates are read through the samples either side of each
    /// point, the period's end wrapping to its start.
    pub(super) fn add_capacitor_laws(
        &self,
        operators: &mut [Operator],
        period: Value,
    ) -> Result<(), SimulationError> {
        let n = operators.len();
        let laws = operators.first().map_or(0, |first| first.capacitors.len());
        if laws == 0 || n < 3 {
            return Ok(());
        }
        let sample = |index: usize, law: usize, shift: Value| {
            let point = &operators[index];
            let capacitor = &point.capacitors[law];
            (point.time + shift, capacitor.voltage, capacitor.capacitance)
        };
        let mut conductances: Vec<Vec<(usize, Value)>> = vec![Vec::new(); n];
        for law in 0..laws {
            for (k, added) in conductances.iter_mut().enumerate() {
                let before = if k == 0 {
                    sample(n - 2, law, -period)
                } else {
                    sample(k - 1, law, 0.0)
                };
                let after = if k == n - 1 {
                    sample(1, law, period)
                } else {
                    sample(k + 1, law, 0.0)
                };
                let here = sample(k, law, 0.0);
                let rate = |value: fn(&(Value, Value, Value)) -> Value| {
                    let (h1, h2) = (here.0 - before.0, after.0 - here.0);
                    -h2 / (h1 * (h1 + h2)) * value(&before)
                        + (h2 - h1) / (h1 * h2) * value(&here)
                        + h1 / (h2 * (h1 + h2)) * value(&after)
                };
                let slew = rate(|sample| sample.1);
                let drift = rate(|sample| sample.2);
                let capacitor = &operators[k].capacitors[law];
                for (row, sign) in capacitor.terminals.into_iter().zip([1.0, -1.0]) {
                    let Some(row) = row else { continue };
                    for &(column, dcdx) in &capacitor.partials {
                        added.push((self.position(row, column)?, sign * dcdx * slew));
                    }
                    for (column, polarity) in capacitor.terminals.into_iter().zip([1.0, -1.0]) {
                        if let Some(column) = column {
                            added.push((self.position(row, column)?, -sign * polarity * drift));
                        }
                    }
                }
            }
        }
        for (operator, added) in operators.iter_mut().zip(conductances) {
            for (position, value) in added {
                operator.g[position] += value;
            }
        }
        Ok(())
    }

    fn position(&self, row: usize, column: usize) -> Result<usize, SimulationError> {
        self.positions.get(&(row, column)).copied().ok_or_else(|| {
            SimulationError::Circuit(format!(
                "a solution-controlled capacitor's law reaches row {row}, column {column}, \
                 which the circuit's matrix does not store"
            ))
        })
    }
}

impl Orbit<'_> {
    /// One period from `image` with `z` written over `mesh`, linearized at
    /// every accepted point, with every device noise source read there when
    /// `noise` asks for them.
    pub(super) fn linear_period(
        &self,
        analysis: AnalysisKind,
        (image, z): (&CapturedTransientState, &[Value]),
        mesh: &[Value],
        structure: &StaticMatrix,
        excitation: &[Value],
        noise: Option<&NoiseCatalog>,
    ) -> Result<LinearPeriod, SimulationError> {
        let start = self.basis.write(image, z)?;
        let declined = |Declined(obstacle): Declined| match obstacle {
            Some(obstacle) => instance_refusal(analysis, &obstacle),
            None => SimulationError::Circuit(
                "a Verilog-A instance has no small-signal equations around the periodic steady \
                 state"
                    .to_string(),
            ),
        };
        let mut instances = self.instances(&start, mesh.len()).map_err(declined)?;
        let (layout, template) = Layout::of(structure, start.solution.len(), &instances)?
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "the linearized period's step matrix does not keep the operators' positions"
                        .to_string(),
                )
            })?;
        let mut linearizer = Linearizer::new(self.engine, &start.circuit, structure, noise)?;
        if !instances.is_empty() {
            linearizer = linearizer.without_instances();
        }
        let mut first =
            linearizer.operator(start.time, &start.circuit, &start.solution, 1.0, true)?;
        first.events = EventSample::of(&start.circuit);
        first.solution = start.solution.clone();
        first.instances = instances
            .stamp(start.time, &start.circuit, &start.solution, None)
            .map_err(declined)?;
        if let Some(noise) = noise {
            let solution = &start.solution;
            noise.collect_instances(&mut first.noise, &instances, &start.circuit, solution)?;
        }
        // A stamp that is not `G + jωC` cannot be split at one frequency.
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
            return Err(small_signal_refusal(
                analysis,
                EVENT_CARRIER,
                format!(
                    "{} on a switching circuit needs every device's small-signal response to be \
                     a conductance plus a capacitance, and a device in this circuit responds to \
                     frequency in another way. Replace that device with a lumped model to run \
                     this analysis.",
                    analysis_name(analysis)
                ),
                None,
            ));
        }
        let (rates, constants) = (instances.rates(), instances.constants());
        let linearizer = RefCell::new(linearizer);
        let instances = RefCell::new(instances);
        let operators = RefCell::new(vec![first]);
        let observer = |time: Value,
                        circuit: &CircuitData,
                        solution: &[Value],
                        _step: Option<AcceptedStep>| {
            let mut point = linearizer
                .borrow_mut()
                .operator(time, circuit, solution, 1.0, true)?;
            point.events = EventSample::of(circuit);
            point.solution = solution.to_vec();
            // These steps are the period's own, not the transient's, so what
            // the transient made of its step is not asked.
            let mut instances = instances.borrow_mut();
            point.instances = instances
                .stamp(time, circuit, solution, None)
                .map_err(declined)?;
            if let Some(noise) = noise {
                noise.collect_instances(&mut point.noise, &instances, circuit, solution)?;
            }
            let mut operators = operators.borrow_mut();
            // The segment offers its start, and an instant it accepts twice
            // keeps its later state, which the next step starts from.
            match operators.last_mut() {
                Some(last) if time <= last.time => *last = point,
                _ => operators.push(point),
            }
            Ok(())
        };
        let observer: &AcceptedPointObserver<'_> = &observer;
        self.engine.run_tran_segment_from_image(
            self.netlist,
            &start,
            (mesh, None),
            self.max_step,
            Some(observer),
            self.abort,
        )?;
        let mut operators = operators.into_inner();
        NoiseCatalog::complete(noise, operators.iter_mut().map(|point| &mut point.noise));
        let period = self.config.period();
        let t0 = start.time;
        let end = operators.last().map_or(t0, |point| point.time);
        if (end - t0 - period).abs() > 1.0e-9 * period {
            return Err(SimulationError::Circuit(format!(
                "the linearized period ends at {end:.9e} s, not one period after its \
                 boundary at {t0:.9e} s"
            )));
        }
        linearizer
            .into_inner()
            .add_capacitor_laws(&mut operators, period)?;
        if !instances.borrow().is_empty() {
            for point in &mut operators {
                let circuit = (std::mem::take(&mut point.g), std::mem::take(&mut point.c));
                (point.g, point.c, _) = layout
                    .place(circuit, &point.instances)
                    .ok_or_else(|| declined(Declined::default()))?;
            }
        }
        let mut excitation = excitation.to_vec();
        excitation.resize(layout.unknowns, 0.0);
        LinearPeriod::new(
            analysis,
            operators,
            (layout.positions, template),
            (start.solution.len(), &rates, &constants),
            excitation,
            period,
            t0,
        )
    }
}

impl LinearPeriod {
    /// The period `analysis` reads, whose operators at its accepted points are `operators`, on
    /// `positions`, which `template` stores. The first `circuit` unknowns are
    /// the circuit's; among the others, `rates` are the rate of a charge of
    /// their row, and nothing moves the `constants`.
    fn new(
        analysis: AnalysisKind,
        mut operators: Vec<Operator>,
        (positions, template): (Vec<(usize, usize)>, StaticMatrix),
        (circuit, rates, constants): (usize, &[usize], &[usize]),
        excitation: Vec<Value>,
        period: Value,
        t0: Value,
    ) -> Result<Self, SimulationError> {
        let n = excitation.len();
        let origin = (t0 / period).floor() * period;
        let phases = operators.iter().map(|point| point.time - origin).collect();
        let mut steps = Vec::with_capacity(operators.len().saturating_sub(1));
        let mut dynamic = vec![false; n];
        for pair in operators.windows(2) {
            let (before, after) = (&pair[0], &pair[1]);
            let h = after.time - before.time;
            if h <= 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "the linearized period has a step of {h:e} s at {:.9e} s",
                    after.time
                )));
            }
            let changes: Vec<usize> = before
                .switches
                .iter()
                .zip(&after.switches)
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(index, _)| index)
                .collect();
            let logic = logic_changes(before, after);
            dynamic.fill(false);
            for (entry, &(row, _)) in positions.iter().enumerate() {
                if before.c[entry] != 0.0 || after.c[entry] != 0.0 {
                    dynamic[row] = true;
                }
            }
            let mut theta: Vec<Value> = dynamic
                .iter()
                .map(|&dynamic| {
                    if !dynamic || !changes.is_empty() {
                        1.0
                    } else {
                        0.5
                    }
                })
                .collect();
            for &rate in rates {
                theta[rate] = 1.0;
            }
            let mut a = template.clone_structure();
            for (entry, (value, &(row, _))) in a.values_mut().iter_mut().zip(&positions).enumerate()
            {
                *value = after.c[entry] / h + theta[row] * after.g[entry];
            }
            let b = positions
                .iter()
                .enumerate()
                .map(|(entry, &(row, _))| {
                    before.c[entry] / h - (1.0 - theta[row]) * before.g[entry]
                })
                .collect();
            steps.push(Step {
                a: RefCell::new(a),
                b,
                theta,
                changes,
                logic,
            });
        }
        let noise = operators
            .iter_mut()
            .map(|point| std::mem::take(&mut point.noise))
            .collect();
        let mut period_map = Self {
            analysis,
            n,
            period,
            phases,
            positions,
            steps,
            monodromy: Monodromy::default(),
            excitation,
            noise,
        };
        let mut monodromy = period_map.monodromy_columns()?;
        // What nothing moves is no undamped response of the circuit.
        for &constant in constants {
            monodromy[constant * n..(constant + 1) * n].fill(0.0);
        }
        period_map.monodromy = if n == circuit {
            Monodromy::reduce(monodromy, n)
        } else {
            Monodromy::balanced(monodromy, n)
        };
        Ok(period_map)
    }

    /// `M`, row-major: column `j` is the period's map of `e_j`. The columns
    /// go through the steps a few at a time, since each step's solver keeps a
    /// workspace as wide as the widest block it has solved. A column the
    /// first step's `B` never reads maps to zero.
    fn monodromy_columns(&self) -> Result<Vec<Value>, SimulationError> {
        const COLUMNS_PER_BLOCK: usize = 8;
        let n = self.n;
        let mut read = vec![false; n];
        if let Some(step) = self.steps.first() {
            for (&(_, col), value) in self.positions.iter().zip(&step.b) {
                read[col] |= *value != 0.0;
            }
        }
        let columns: Vec<usize> = (0..n).filter(|&col| read[col]).collect();
        let mut monodromy = vec![0.0; n * n];
        let mut block = Vec::with_capacity(n * COLUMNS_PER_BLOCK);
        let mut product = Vec::with_capacity(n * COLUMNS_PER_BLOCK);
        let mut solved = Vec::with_capacity(n * COLUMNS_PER_BLOCK);
        for chunk in columns.chunks(COLUMNS_PER_BLOCK) {
            let count = chunk.len();
            block.clear();
            block.resize(n * count, 0.0);
            for (j, &col) in chunk.iter().enumerate() {
                block[j * n + col] = 1.0;
            }
            for index in 0..self.steps.len() {
                product.clear();
                product.resize(n * count, 0.0);
                self.multiply_block(index, &block, &mut product, false);
                self.solve_step(index, &product, count, false, &mut solved)?;
                std::mem::swap(&mut block, &mut solved);
            }
            for (j, &col) in chunk.iter().enumerate() {
                for row in 0..n {
                    monodromy[row * n + col] = block[j * n + row];
                }
            }
        }
        Ok(monodromy)
    }

    /// `out += B·x` for step `index`, or `Bᵀ·x` when `transposed`, on every
    /// vector of a block of `n` values apiece.
    pub(super) fn multiply_block<T>(&self, index: usize, x: &[T], out: &mut [T], transposed: bool)
    where
        T: Copy + std::ops::Mul<Value, Output = T> + std::ops::AddAssign,
    {
        let n = self.n;
        let count = x.len() / n;
        for (&(row, col), &value) in self.positions.iter().zip(&self.steps[index].b) {
            if value != 0.0 {
                let (from, to) = if transposed { (row, col) } else { (col, row) };
                for vector in 0..count {
                    out[vector * n + to] += x[vector * n + from] * value;
                }
            }
        }
    }

    /// Step `index`'s `A⁻¹` (or `A⁻ᵀ` when `transposed`) on `count`
    /// right-hand sides of `n` values each.
    pub(super) fn solve_step(
        &self,
        index: usize,
        rhs: &[Value],
        count: usize,
        transposed: bool,
        out: &mut Vec<Value>,
    ) -> Result<(), SimulationError> {
        let mut a = self.steps[index].a.borrow_mut();
        let request = FactorizationRequest::Automatic;
        if transposed {
            a.solve_many_transpose_into_with_factorization(rhs, count, out, request)
        } else {
            a.solve_many_into_with_factorization(rhs, count, out, request)
        }
        .map_err(|error| {
            SimulationError::Circuit(format!(
                "the linearized step at {:.9e} s does not solve: {error}",
                self.phases[index + 1]
            ))
        })
    }

    /// One sweep of the recurrence for a block of inputs `u(t) = e^{jωt}`,
    /// one per `omegas`, from `start` (`n` values per input, input-major),
    /// offering every step's index and the block before and after it to
    /// `visit`; returns the block at the period's end. Every input's arithmetic
    /// is the one a sweep of that input alone performs, and the block's
    /// right-hand sides share each step's factored solve.
    fn sweep_block(
        &self,
        omegas: &[Value],
        start: Vec<Complex64>,
        mut visit: impl FnMut(usize, &[Complex64], &[Complex64]),
    ) -> Result<Vec<Complex64>, SimulationError> {
        let n = self.n;
        let count = omegas.len();
        let zero = Complex64::new(0.0, 0.0);
        let mut x = start;
        let mut next = vec![zero; n * count];
        let mut product = vec![zero; n * count];
        let mut rhs = vec![0.0; 2 * n * count];
        let mut solved = Vec::with_capacity(2 * n * count);
        for (index, step) in self.steps.iter().enumerate() {
            product.fill(zero);
            self.multiply_block(index, &x, &mut product, false);
            for (input, &omega) in omegas.iter().enumerate() {
                let u0 = Complex64::from_polar(1.0, omega * self.phases[index]);
                let u1 = Complex64::from_polar(1.0, omega * self.phases[index + 1]);
                let sums = &product[input * n..(input + 1) * n];
                let (re, im) = rhs[2 * input * n..2 * (input + 1) * n].split_at_mut(n);
                for (row, &sum) in sums.iter().enumerate() {
                    let theta = step.theta[row];
                    let sum = sum + self.excitation[row] * (u1 * theta + u0 * (1.0 - theta));
                    re[row] = sum.re;
                    im[row] = sum.im;
                }
            }
            self.solve_step(index, &rhs, 2 * count, false, &mut solved)?;
            for (input, values) in next.chunks_exact_mut(n).enumerate() {
                let (re, im) = solved[2 * input * n..2 * (input + 1) * n].split_at(n);
                for (value, (re, im)) in values.iter_mut().zip(re.iter().zip(im)) {
                    *value = Complex64::new(*re, *im);
                }
            }
            visit(index, &x, &next);
            std::mem::swap(&mut x, &mut next);
        }
        Ok(x)
    }

    /// Each input's periodic start `x(t₀) = (e^{jωT}I − M)⁻¹·r(ω)`, from a
    /// sweep of the block from rest.
    fn periodic_starts(&self, omegas: &[Value]) -> Result<Vec<Complex64>, SimulationError> {
        let n = self.n;
        let rest = vec![Complex64::new(0.0, 0.0); n * omegas.len()];
        let ends = self.sweep_block(omegas, rest, |_, _, _| {})?;
        let mut starts = Vec::with_capacity(ends.len());
        for (&omega, r) in omegas.iter().zip(ends.chunks_exact(n)) {
            let rotation = Complex64::from_polar(1.0, omega * self.period);
            let x0 = self
                .monodromy
                .solve(rotation, r.to_vec(), false)
                .ok_or_else(|| singular_refusal(self.analysis, omega))?;
            starts.extend(x0);
        }
        Ok(starts)
    }

    /// The periodic response to `u(t) = e^{jωt}`.
    fn respond(&self, omega: Value) -> Result<Response, SimulationError> {
        let start = self.periodic_starts(&[omega])?;
        let mut trajectory = Vec::with_capacity(self.phases.len());
        trajectory.push(start.clone());
        self.sweep_block(&[omega], start, |_, _, after| {
            trajectory.push(after.to_vec())
        })?;
        Ok(Response { trajectory })
    }

    /// The sidebands every reading asks for, its inputs swept a block at a
    /// time: `Y_m = (1/T)∫x(t)·e^{−j(ω+mω₀)t}dt` over absolute time, by the
    /// trapezoidal rule on the mesh, accumulated as the sweep passes.
    fn read(
        &self,
        readings: &[Reading],
        fundamental: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<Vec<Complex64>>>, SimulationError> {
        Ok(self.read_sized(readings, fundamental, abort)?.sidebands)
    }

    /// [`LinearPeriod::read`], with the size of each waveform a reading's
    /// sidebands are read from ([`Spectra::sizes`]), by the same trapezoidal
    /// rule.
    fn read_sized(
        &self,
        readings: &[Reading],
        fundamental: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Spectra, SimulationError> {
        let n = self.n;
        let mut spectra = Vec::with_capacity(readings.len());
        let mut all_sizes = Vec::with_capacity(readings.len());
        for block in readings.chunks(RESPONSES_PER_BLOCK) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let omegas: Vec<Value> = block.iter().map(|reading| reading.omega).collect();
            let start = self.periodic_starts(&omegas)?;
            let mut sums: Vec<Vec<Vec<Complex64>>> = block
                .iter()
                .map(|reading| {
                    let width = reading.entries.map_or(n, |_| 2);
                    vec![vec![Complex64::new(0.0, 0.0); width]; reading.count]
                })
                .collect();
            let mut sizes: Vec<Vec<Value>> = block
                .iter()
                .map(|reading| vec![0.0; reading.entries.map_or(n, |_| 1)])
                .collect();
            self.sweep_block(&omegas, start, |index, before, after| {
                let (t0, t1) = (self.phases[index], self.phases[index + 1]);
                let half = 0.5 * (t1 - t0);
                for (input, ((reading, sums), size)) in
                    block.iter().zip(&mut sums).zip(&mut sizes).enumerate()
                {
                    let x0 = &before[input * n..(input + 1) * n];
                    let x1 = &after[input * n..(input + 1) * n];
                    match reading.entries {
                        None => {
                            for (size, (a, b)) in size.iter_mut().zip(x0.iter().zip(x1)) {
                                *size += half * (a.norm() + b.norm());
                            }
                        }
                        Some((out, reference)) => {
                            let value = |x: &[Complex64]| {
                                x[out] - reference.map_or(Complex64::new(0.0, 0.0), |row| x[row])
                            };
                            size[0] += half * (value(x0).norm() + value(x1).norm());
                        }
                    }
                    for (m, sum) in (reading.first..).zip(sums.iter_mut()) {
                        let frequency = reading.omega + Value::from(m) * fundamental;
                        let weight = |phase: Value| Complex64::from_polar(1.0, -frequency * phase);
                        let (w0, w1) = (weight(t0) * half, weight(t1) * half);
                        match reading.entries {
                            None => {
                                for (entry, (a, b)) in sum.iter_mut().zip(x0.iter().zip(x1)) {
                                    *entry += a * w0 + b * w1;
                                }
                            }
                            Some((out, reference)) => {
                                sum[0] += x0[out] * w0 + x1[out] * w1;
                                if let Some(reference) = reference {
                                    sum[1] += x0[reference] * w0 + x1[reference] * w1;
                                }
                            }
                        }
                    }
                }
            })?;
            for (reading, mut sums) in block.iter().zip(sums) {
                for sum in &mut sums {
                    sum.iter_mut().for_each(|entry| *entry /= self.period);
                    if let Some((_, reference)) = reading.entries {
                        let referred = reference.map_or(Complex64::new(0.0, 0.0), |_| sum[1]);
                        *sum = vec![sum[0] - referred];
                    }
                }
                spectra.push(sums);
            }
            for mut sizes in sizes {
                sizes.iter_mut().for_each(|size| *size /= self.period);
                all_sizes.push(sizes);
            }
        }
        Ok(Spectra {
            sidebands: spectra,
            sizes: all_sizes,
        })
    }

    /// Refuse an orbit with a switch whose control carries small signal at
    /// its change: its crossing time moves, and the impulse that adds is not
    /// formed. `held` is why these steps answer.
    fn refuse_moving_crossings(
        &self,
        circuit: &CircuitData,
        frequencies: &[Value],
        held: HeldBecause,
    ) -> Result<(), SimulationError> {
        let changes: Vec<(usize, usize)> = self
            .steps
            .iter()
            .enumerate()
            .flat_map(|(index, step)| step.changes.iter().map(move |&switch| (index + 1, switch)))
            .collect();
        let logic: Vec<(usize, usize, (usize, usize))> = self
            .steps
            .iter()
            .enumerate()
            .flat_map(|(index, step)| {
                step.logic.iter().flat_map(move |(instance, inputs)| {
                    inputs
                        .iter()
                        .map(move |&nodes| (index + 1, *instance, nodes))
                })
            })
            .collect();
        if changes.is_empty() && logic.is_empty() {
            return Ok(());
        }
        let analysis = analysis_name(self.analysis);
        let input = |(positive, negative): (usize, usize), x: &[Complex64]| -> Complex64 {
            let node = |node: usize| {
                node.checked_sub(1)
                    .map_or(Complex64::new(0.0, 0.0), |row| x[row])
            };
            node(positive) - node(negative)
        };
        let control = |switch: usize, x: &[Complex64]| -> Complex64 {
            let node = |node: usize| {
                if node == 0 {
                    Complex64::new(0.0, 0.0)
                } else {
                    x[node - 1]
                }
            };
            if let Some(voltage) = circuit.vswitches.get(switch) {
                node(voltage.ctrl_pos) - node(voltage.ctrl_neg)
            } else {
                let current = &circuit.iswitches[switch - circuit.vswitches.len()];
                current
                    .ctrl_branch
                    .filter(|branch| *branch > 0 && *branch <= x.len())
                    .map_or(Complex64::new(0.0, 0.0), |branch| x[branch - 1])
            }
        };
        for &frequency in [frequencies[0], frequencies[frequencies.len() - 1]].iter() {
            let response = self.respond(std::f64::consts::TAU * frequency)?;
            let scale = response
                .trajectory
                .iter()
                .flat_map(|x| &x[..circuit.matrix_size()])
                .fold(0.0, |m: Value, v| m.max(v.norm()));
            for &(point, switch) in &changes {
                let value = control(switch, &response.trajectory[point]).norm();
                if value > 1.0e-9 * scale.max(1.0) {
                    let name = circuit
                        .vswitches
                        .get(switch)
                        .map(|s| s.name.clone())
                        .or_else(|| {
                            circuit
                                .iswitches
                                .get(switch - circuit.vswitches.len())
                                .map(|s| s.name.clone())
                        })
                        .unwrap_or_default();
                    return Err(small_signal_refusal(
                        self.analysis,
                        EVENT_CARRIER,
                        format!(
                            "{analysis} cannot follow switch {name}: the input reaches its control, \
                             so the input moves the instant the switch changes state ({} into \
                             the period){}",
                            seconds(self.phases[point].rem_euclid(self.period)),
                            match held {
                                HeldBecause::Unstated => format!(
                                    ". {analysis} moves a switch's instants only in the native \
                                     SPICE dialect, with devices that keep all their state in \
                                     node voltages and branch currents. Run this circuit in the \
                                     native dialect, or keep the input away from the switch's \
                                     control."
                                ),
                                HeldBecause::Unconfirmed => format!(
                                    ", and {analysis} could not confirm how far it moves. Add a \
                                     small sine to the input and measure the response with a \
                                     transient analysis instead."
                                ),
                            }
                        ),
                        Some(&name),
                    ));
                }
            }
            for &(point, instance, nodes) in &logic {
                let value = input(nodes, &response.trajectory[point]).norm();
                if value > 1.0e-9 * scale.max(1.0) {
                    let name = circuit
                        .xspice_instances
                        .get(instance)
                        .map_or("", |instance| instance.name.as_str());
                    return Err(small_signal_refusal(
                        self.analysis,
                        EVENT_CARRIER,
                        format!(
                            "{analysis} cannot follow {name}: the input reaches an input it changes \
                             state on, so the input moves the instant {name} changes state ({} \
                             into the period){}",
                            seconds(self.phases[point].rem_euclid(self.period)),
                            match held {
                                HeldBecause::Unstated => format!(
                                    ". {analysis} cannot yet move that instant in this circuit. \
                                     Add a small sine to the input and measure the response with \
                                     a transient analysis instead."
                                ),
                                HeldBecause::Unconfirmed => format!(
                                    ", and {analysis} could not confirm how far it moves. Add a \
                                     small sine to the input and measure the response with a \
                                     transient analysis instead."
                                ),
                            }
                        ),
                        Some(name),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// The code models whose state changes from `before` to `after`, each with
/// the nodes of the inputs it changes state on that crossed their levels
/// between the two, in the way each must cross. A change no input crossed
/// for was dated at an instant before the step and is left out.
fn logic_changes(before: &Operator, after: &Operator) -> Vec<(usize, Vec<(usize, usize)>)> {
    let voltage = |solution: &[Value], node: usize| {
        node.checked_sub(1)
            .map_or(0.0, |row| solution.get(row).copied().unwrap_or(0.0))
    };
    before
        .events
        .iter()
        .zip(&after.events)
        .enumerate()
        .filter_map(|(instance, pair)| {
            let (Some(from), Some(to)) = pair else {
                return None;
            };
            if from.words == to.words {
                return None;
            }
            let crossed: Vec<(usize, usize)> = from
                .controls
                .iter()
                .filter(|&&((positive, negative), level, rising)| {
                    let side = |solution: &[Value]| {
                        voltage(solution, positive) - voltage(solution, negative) - level
                    };
                    let (was, is) = (side(&before.solution), side(&after.solution));
                    let (up, down) = (was <= 0.0 && is > 0.0, was >= 0.0 && is < 0.0);
                    match rising {
                        Some(true) => up,
                        Some(false) => down,
                        None => up || down,
                    }
                })
                .map(|&(nodes, _, _)| nodes)
                .collect();
            (!crossed.is_empty()).then_some((instance, crossed))
        })
        .collect()
}
