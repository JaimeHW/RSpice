//! Transient device noise: every device's own noise spectral density injected
//! as a seeded current in the time domain.
//!
//! `.TRAN … NOISEFMAX=f` runs an ordinary transient with one extra current
//! between the terminals of every noise mechanism the device models export —
//! the same mechanisms `.NOISE` sums, collected by the same code
//! ([`Engine::try_collect_noise_sources`] for native devices and
//! [`processes::collect_noise_processes`] for Verilog-A), so nothing here
//! invents a density. This is Spectre's `tran noisefmax=…`.
//!
//! # What is injected
//!
//! For mechanism `k`,
//!
//! ```text
//! i_k(t) = NOISESCALE · a_k(bias(t)) · xi_k(t)
//! ```
//!
//! where `xi_k` is a unit-density sample-and-hold process on the `k·NT` grid
//! (see [`crate::circuit::device_noise`] for its spectrum and why it holds
//! rather than interpolates) and `a_k` is re-derived from the accepted
//! solution at every accepted step, which is what makes the injected noise
//! track the instantaneous bias instead of the `t = 0` operating point.
//!
//! A Verilog-A noise function is one *process* (LRM 2.4 §4.6.4.6): one call
//! of `white_noise`, `flicker_noise`, `noise_table` or `noise_table_log` in
//! one instance. Its value may reach several circuit equations, so it is
//! injected at each of them with that injection's own gain, all from one
//! train: the contributions of one call are coherent, and two calls are
//! independent even when they share a name.
//!
//! Three shapes of density cover every mechanism that can be rendered:
//!
//! * **Frequency-flat** — thermal (`4kT/R`), shot (`2qI`), an explicit
//!   Verilog-A `white_noise(pwr)`, and a `1/f^ef` law with `ef = 0`. A flat
//!   one-sided density `S` is a held standard normal with
//!   `a_k = sqrt(S·fmax)`, which makes both the in-band density `S` and the
//!   total mean square `S·fmax` exact.
//!
//! * **`A/f^ef`** — every flicker mechanism, including the BSIM3 and BSIM4
//!   physical channel-flicker models and Verilog-A `flicker_noise`, whose
//!   densities are exactly proportional to `f^-ef`. The unit process is the
//!   Kasdin fractional-integration sequence already used by `TRNOISE`
//!   ([`super::noise::kasdin_one_over_f`], ngspice's `f_alpha` construction in
//!   `src/frontend/trannoise/1-f-code.c:44-53`, whose `Q_d` is the standard
//!   deviation of the white input), driven by white noise of variance
//!
//!   ```text
//!   q = (2·pi·NT)^ef / (2·NT)
//!   ```
//!
//!   which is the normalization that makes the held sequence's one-sided
//!   density exactly `1/f^ef` A²/Hz: the filter `H(z) = (1 - z^-1)^(-ef/2)`
//!   has `|H|² = |2 sin(w/2)|^-ef -> (2·pi·f·NT)^-ef` at low frequency, and a
//!   held sequence of discrete density `P(w)` has continuous one-sided density
//!   `2·NT·P(2·pi·f·NT)·sinc²(f·NT)`. Then `a_k = sqrt(A)` with `A` the
//!   mechanism's own density at 1 Hz. At `ef = 0` the formula degenerates to
//!   `q = fmax`, agreeing with the flat case.
//!
//!   Ngspice's `NA`/`NAMP` carry no spectral claim — `isrcload.c:347-352`
//!   interpolates raw amplitudes — so there is no ngspice normalization to
//!   agree with; only the generator is shared.
//!
//! * **Tabulated** — Verilog-A `noise_table`/`noise_table_log`. Unit white
//!   noise is shaped by a zero-phase filter whose magnitude follows the table
//!   on a grid of `fmax/fmin` bins ([`table`]), and `a_k = sqrt(scale)` with
//!   the table's own scale.
//!
//! A train is drawn once from the run seed and a key naming the mechanism,
//! so its samples depend only on that key and the sample index. The spectral
//! operands a train was drawn for — a flicker exponent, a table — are frozen
//! for the run, and a bias that moves them refuses the run by name rather
//! than rendering a spectrum the model no longer states.
//!
//! A Verilog-A process whose injection gain depends on frequency is noise the
//! module shapes itself through `ddt`, `idt` or `laplace_*`. Its scaled train
//! is the input of the process's exact finite-state realization, discretized
//! on the sample grid ([`shaped`]), and each injection carries one of the
//! filter's outputs. Paths through a fixed `absdelay` or `zi_*` keep physical-time
//! histories. Each accepted interval has separate endpoint limits, so
//! interpolation of continuous signals preserves held noise jumps. Sampled
//! filters use the authored period, first transition and ramp width. A
//! stationary `idtmod` branch adds the wrapped displacement from its DC phase.
//!
//! # What is refused
//!
//! A mechanism whose density cannot be rendered from what the model states is
//! refused by name rather than approximated, because guessing the missing
//! degree of freedom would be inventing physics:
//!
//! * moving phases or multiple filtered drives of one `idtmod` site, as
//!   `analysis.tran.noise.non_rational_shaping`; and one whose filter
//!   dynamics move with the bias, as
//!   `analysis.tran.noise.bias_dependent_shaping`;
//! * a noise power or gain that reads a `ddt`, an `idt` or an `idtmod` of a
//!   runtime module, which the measurement holds at its operating-point
//!   value, as `analysis.tran.noise.held_operator`;
//! * burst/popcorn noise, a Lorentzian plateau `P0` with corner `fb`: a
//!   random-telegraph process reproduces it exactly, but `(P0, fb)` fixes only
//!   two of its three parameters, and choosing the third is an assumption the
//!   model card did not make;
//! * BSIM4 correlated channel/gate thermal noise (`tnoiMod=2`), whose pair is
//!   defined by a cross-spectrum rather than two independent currents;
//! * a mechanism injected at a noise-only private row — BJT distributed base
//!   noise adds rows beyond the MNA system, which the transient does not
//!   solve for.
//!
//! A device with no noise model contributes nothing, silently, exactly as in
//! `.NOISE`.

pub(in crate::engine) mod processes;
mod shaped;
mod table;

use std::collections::HashMap;
use std::sync::Arc;

use super::noise::{
    DEFAULT_NOISE_SEED, SplitMix64, check_noise_abort, checked_noise_sample_count,
    kasdin_one_over_f,
};
use crate::abort_signal::AbortSignal;
use crate::analysis::noise::{NoiseSource, NoiseSourceIdentity, NoiseSourceType};
use crate::circuit::ConductanceReader;
use crate::circuit::device_noise::{
    InjectedNoiseSource, NoiseInjection, NoiseShaping, NoiseTrain, ShapedNoise,
    TransientDeviceNoise,
};
use crate::config::SpiceDialect;
use crate::engine::noise::CollectedNoiseSources;
use crate::engine::{Engine, SimulationError, UnsupportedCapabilityError};
use crate::identity::AnalysisKind;
use crate::netlist::TransientNoiseConfig;
use crate::numerics::fnv1a;
use crate::{CircuitData, Value};
use processes::{
    CollectedNoiseProcess, NoisePoint, NoiseProcessKey, NoiseProcessRoute, NoiseProcessSpectrum,
    collect_noise_processes_at, has_structural_noise_processes,
};
use shaped::{ShapedRealization, ShapingRefusal};
use table::{TableShape, tabulated_unit_train};

/// The largest `1/f^ef` exponent the fractional integrator represents.
///
/// `ef = 2` is already a random walk; above it the filter's low-frequency
/// power grows faster than any finite record can represent and the "lowest
/// represented frequency" stops meaning anything.
const MAX_FLICKER_EXPONENT: Value = 2.0;

/// How one mechanism's amplitude is derived from its spectral density.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AmplitudeLaw {
    /// Frequency-flat: `sqrt(S · fmax)`.
    Flat,
    /// `A/f^ef`: `sqrt(A)`, with `A` the density at 1 Hz.
    PowerLaw,
    /// A table times its scale: `sqrt(scale)`.
    Tabulated,
}

/// Which law renders one mechanism, or why none does.
///
/// `Ok(None)` is a mechanism that carries no density of its own — the BSIM4
/// correlated placeholder, whose content lives in the pair this run has
/// already refused — and injects nothing.
fn rendering_law(source: &NoiseSource) -> Result<Option<AmplitudeLaw>, String> {
    let named = describe(&source.identity);
    match source.noise_type {
        NoiseSourceType::Thermal | NoiseSourceType::Shot | NoiseSourceType::White => {
            Ok(Some(AmplitudeLaw::Flat))
        }
        NoiseSourceType::Flicker
        | NoiseSourceType::Bsim3Flicker
        | NoiseSourceType::Bsim4Flicker => flicker_law(source.ef, &named).map(Some),
        NoiseSourceType::Table => match &source.table {
            Some(_) => Ok(Some(AmplitudeLaw::Tabulated)),
            None => Err(format!(
                "transient noise cannot render '{named}': its tabulated density carries no table"
            )),
        },
        NoiseSourceType::Burst => Err(format!(
            "transient noise cannot render '{named}': its Lorentzian plateau and corner \
             frequency fix two of the three parameters of the random-telegraph process that \
             would reproduce it, and choosing the third is an assumption the model card did not \
             make. Use .NOISE for this device."
        )),
        NoiseSourceType::Bsim4CorrelatedThermal => Ok(None),
        NoiseSourceType::Spectral => Err(format!(
            "transient noise cannot render '{named}': its density is an expression of \
             frequency. Use .NOISE for this device."
        )),
    }
}

/// The law a `1/f^ef` density renders with, or why it cannot.
fn flicker_law(ef: Value, named: &str) -> Result<AmplitudeLaw, String> {
    if !ef.is_finite() || !(0.0..=MAX_FLICKER_EXPONENT).contains(&ef) {
        return Err(format!(
            "transient noise cannot render '{named}' with a 1/f exponent of {ef}; the \
             fractional integrator represents 0 to {MAX_FLICKER_EXPONENT}"
        ));
    }
    Ok(if ef == 0.0 {
        AmplitudeLaw::Flat
    } else {
        AmplitudeLaw::PowerLaw
    })
}

/// The law one Verilog-A process renders with.
fn process_law(process: &CollectedNoiseProcess) -> Result<AmplitudeLaw, SimulationError> {
    match &process.spectrum {
        NoiseProcessSpectrum::White => Ok(AmplitudeLaw::Flat),
        NoiseProcessSpectrum::Flicker { exponent } => {
            flicker_law(*exponent, &process.describe()).map_err(SimulationError::Circuit)
        }
        NoiseProcessSpectrum::Table { .. } => Ok(AmplitudeLaw::Tabulated),
    }
}

/// The spectral operands a train was drawn for.
///
/// A train is materialized once, so the exponent or table it realizes has to
/// stay what it was for the whole run. A refresh that finds it moved refuses
/// rather than injecting a spectrum the model no longer states.
#[derive(Clone, Debug, PartialEq)]
enum FrozenOperands {
    /// Nothing about the shape can move: a flat density.
    None,
    /// A `1/f^ef` exponent, including `ef = 0`.
    Exponent(Value),
    /// A tabulated shape.
    Table {
        points: Vec<(Value, Value)>,
        log_interp: bool,
    },
}

impl FrozenOperands {
    fn of_source(source: &NoiseSource) -> Self {
        match source.noise_type {
            NoiseSourceType::Flicker
            | NoiseSourceType::Bsim3Flicker
            | NoiseSourceType::Bsim4Flicker => Self::Exponent(source.ef),
            NoiseSourceType::Table => match &source.table {
                Some(table) => Self::Table {
                    points: table.0.clone(),
                    log_interp: table.1,
                },
                None => Self::None,
            },
            _ => Self::None,
        }
    }

    fn of_process(spectrum: &NoiseProcessSpectrum) -> Self {
        match spectrum {
            NoiseProcessSpectrum::White => Self::None,
            NoiseProcessSpectrum::Flicker { exponent } => Self::Exponent(*exponent),
            NoiseProcessSpectrum::Table { points, log_interp } => Self::Table {
                points: points.clone(),
                log_interp: *log_interp,
            },
        }
    }

    /// Whether `now` differs from the frozen operands by more than `reltol`.
    fn moved(&self, now: &Self, reltol: Value) -> bool {
        let apart = |before: Value, after: Value| {
            (after - before).abs() > reltol * after.abs().max(before.abs())
        };
        match (self, now) {
            (Self::None, Self::None) => false,
            (Self::Exponent(before), Self::Exponent(after)) => apart(*before, *after),
            (
                Self::Table {
                    points: before,
                    log_interp: before_log,
                },
                Self::Table {
                    points: after,
                    log_interp: after_log,
                },
            ) => {
                before_log != after_log
                    || before.len() != after.len()
                    || before
                        .iter()
                        .zip(after)
                        .any(|(left, right)| apart(left.0, right.0) || apart(left.1, right.1))
            }
            _ => true,
        }
    }
}

/// What the accepted-step refresh needs to re-derive one native amplitude.
struct AmplitudeEntry {
    identity: NoiseSourceIdentity,
    noise_type: NoiseSourceType,
    node_pos: usize,
    node_neg: usize,
    law: AmplitudeLaw,
    /// Absolute temperature the model reports for this mechanism, when it
    /// reports one; otherwise the analysis temperature is used.
    absolute_temperature: Option<Value>,
    frozen: FrozenOperands,
}

impl AmplitudeEntry {
    /// The structural key a fallback match uses when the collected catalog's
    /// shape has changed under a bias-dependent guard.
    fn key(&self) -> (&str, Option<&str>, NoiseSourceType, usize, usize) {
        (
            self.identity.device.as_str(),
            self.identity.mechanism.as_deref(),
            self.noise_type,
            self.node_pos,
            self.node_neg,
        )
    }
}

/// What the accepted-step refresh needs to re-derive one Verilog-A process.
struct ProcessEntry {
    key: NoiseProcessKey,
    mechanism: String,
    law: AmplitudeLaw,
    frozen: FrozenOperands,
    /// The injection endpoints whose gains were proven frequency-flat, or,
    /// for a shaped process, the endpoints its filter outputs drive.
    classified: Vec<(usize, usize)>,
    /// A shaped process's descriptor as installed, whose state rows the
    /// rendered filter integrates; `None` for a frequency-flat process.
    shaping: Option<ShapedRealization>,
    /// Where the process's injected source sits in the installed plan.
    slot: usize,
}

impl ProcessEntry {
    /// Whether this evaluation is the structure classification proved flat.
    fn covers(&self, process: &CollectedNoiseProcess) -> bool {
        self.shaping.is_none()
            && process.injections.len() == self.classified.len()
            && process.injections.iter().zip(&self.classified).all(
                |(injection, &(node_pos, node_neg))| {
                    injection.node_pos == node_pos
                        && injection.node_neg == node_neg
                        && injection.gain.im == 0.0
                },
            )
    }
}

/// The sample grid and band one transient-noise run renders on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::engine) struct NoiseGrid {
    /// Highest represented frequency, `NOISEFMAX`.
    pub(in crate::engine) fmax: Value,
    /// Lowest represented frequency: `NOISEFMIN`, else `1/tstop`.
    pub(in crate::engine) fmin: Value,
    /// Sample interval, `1/(2·fmax)`.
    pub(in crate::engine) nt: Value,
    /// Held samples covering the run.
    pub(in crate::engine) sample_count: usize,
}

impl NoiseGrid {
    /// Resolve a transient card's noise request against its stop time.
    pub(in crate::engine) fn resolve(
        config: &TransientNoiseConfig,
        tstop: Value,
    ) -> Result<Self, SimulationError> {
        config.validate().map_err(SimulationError::Circuit)?;
        if !(tstop.is_finite() && tstop > 0.0) {
            return Err(SimulationError::Circuit(format!(
                "transient noise requires a finite positive stop time, found {tstop}"
            )));
        }
        let nt = 1.0 / (2.0 * config.fmax);
        if !(nt.is_finite() && nt > 0.0) {
            return Err(SimulationError::Circuit(format!(
                "NOISEFMAX={} does not give a representable sample interval",
                config.fmax
            )));
        }
        let sample_count = checked_noise_sample_count(
            "transient noise",
            "the .TRAN card",
            tstop / nt,
            1,
            "tstop·2·NOISEFMAX",
            "Lower NOISEFMAX or shorten the transient.",
        )
        .map_err(SimulationError::Circuit)?;
        Ok(Self {
            fmax: config.fmax,
            fmin: config.fmin.unwrap_or(1.0 / tstop),
            nt,
            sample_count,
        })
    }

    /// The frequencies a process's injection gains are compared at to prove
    /// them frequency-flat: the band's two ends and their geometric mean.
    ///
    /// Sampled and delayed paths also have their actual operator graph
    /// inspected, since the clock itself can be invisible in these gains.
    fn classification_frequencies(&self) -> [Value; 3] {
        [self.fmin, (self.fmin * self.fmax).sqrt(), self.fmax]
    }
}

/// What a transient-noise run renders, decided before any train is drawn.
///
/// This is the `TransientNoiseRenderable` capability gate: building it walks
/// every mechanism the run would inject and refuses the first one that
/// cannot be rendered, naming it.
pub(in crate::engine) struct TransientNoiseRenderPlan {
    /// The native catalog, with this run's physical constants applied.
    native: CollectedNoiseSources,
    /// The law each native elementary source renders with, by position;
    /// `None` injects nothing.
    native_laws: Vec<Option<AmplitudeLaw>>,
    /// Every active Verilog-A process with its law, and, for a shaped one,
    /// its realization.
    processes: Vec<(CollectedNoiseProcess, AmplitudeLaw, ProcessShape)>,
    /// Whether the circuit holds Verilog-A processes at all, active or not.
    tracks_processes: bool,
}

/// The run-local half of transient noise: everything needed to refresh the
/// amplitudes the circuit stamps.
pub(super) struct TransientNoiseRuntime {
    dialect: SpiceDialect,
    ambient_temperature: Value,
    scale: Value,
    grid: NoiseGrid,
    /// The seed the whole run was derived from, for the run log.
    seed: u64,
    /// Native mechanisms; their sources lead the installed plan, in order.
    entries: Vec<AmplitudeEntry>,
    /// Verilog-A processes, each owning one source of the installed plan.
    processes: Vec<ProcessEntry>,
    process_index: HashMap<NoiseProcessKey, usize>,
    /// Whether the circuit holds Verilog-A processes, so a refresh has to
    /// look for processes that become active after the operating point.
    tracks_processes: bool,
    /// Whether a Verilog-A process can change while the bias stands still.
    moves_at_fixed_bias: bool,
    /// Newton's own statement of when two solutions are the same bias.
    reltol: Value,
    node_abstol: Value,
    branch_abstol: Value,
    /// Where the node block ends in the solution vector.
    num_nodes: usize,
    /// How many accepted points re-derived the densities, for the run log.
    refreshes: usize,
    #[cfg(feature = "veriloga")]
    clock_budget: usize,
    #[cfg(feature = "veriloga")]
    clock_limit: usize,
}

impl TransientNoiseRuntime {
    /// How many mechanisms are injected.
    pub(super) fn source_count(&self) -> usize {
        self.entries.len() + self.processes.len()
    }

    /// The seed every injected stream was derived from.
    pub(super) fn seed(&self) -> u64 {
        self.seed
    }

    /// How many accepted points re-derived the injected densities.
    pub(super) fn refresh_count(&self) -> usize {
        self.refreshes
    }

    /// A late-enabled process starts at this acceptance. Only its future
    /// clocks can be new, so ordinary refreshes never rebuild the schedule.
    pub(super) fn refresh_and_schedule(
        &mut self,
        circuit: &mut CircuitData,
        solution: &[Value],
        time: Value,
        abort: &dyn AbortSignal,
        _breakpoints: &mut crate::numerics::integration::BreakpointManager,
        _tstop: Value,
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "veriloga")]
        let first_new = self.source_count();
        self.refresh(circuit, solution, time, abort)?;
        #[cfg(feature = "veriloga")]
        if self.source_count() > first_new {
            self.group_circular_inputs(installed_plan(circuit)?)?;
            self.schedule_history_clocks(_breakpoints, circuit, first_new, time, _tstop)?;
        }
        Ok(())
    }

    #[cfg(feature = "veriloga")]
    fn group_circular_inputs(
        &self,
        plan: &mut TransientDeviceNoise,
    ) -> Result<(), SimulationError> {
        // Every gradient has a process-local copy of its output graph.
        // Distinguish physical state slots by instance and route. One copy
        // owns the integral. The others still emit their unshared paths.
        let mut groups = std::collections::BTreeMap::new();
        for entry in &self.processes {
            let Some(ShapedRealization::History(history)) = &entry.shaping else {
                continue;
            };
            for (slot, gain) in history.circular_inputs() {
                let key = (entry.key.route, entry.key.instance.as_str(), slot);
                let members = groups.entry(key).or_insert_with(Vec::new);
                if members.last() != Some(&(entry.slot, gain)) {
                    members.push((entry.slot, gain));
                }
            }
        }
        plan.circular_drives.clear();
        for ((_, instance, slot), members) in groups {
            if members.len() < 2 {
                continue;
            }
            if plan.circular_drives.is_empty() {
                plan.circular_drives.push(Vec::new());
            }
            let index = plan.circular_drives.len();
            let mut drive = Vec::with_capacity(members.len());
            for (source, weight) in members {
                let Some(weight) =
                    weight.filter(|_| drive.last().is_none_or(|&(previous, _)| previous != source))
                else {
                    return Err(UnsupportedCapabilityError::new(
                        "analysis.tran.noise.non_rational_shaping",
                        format!("shared idtmod slot {slot} of instance '{instance}' needs a direct gain from each noise process"),
                    ).for_analysis_kind(AnalysisKind::Tran).for_instance(instance.to_owned()).into());
                };
                let Some(NoiseShaping::History(history)) = &mut plan.sources_mut()[source].shaping
                else {
                    return Err(SimulationError::Circuit(
                        "missing circular noise history".into(),
                    ));
                };
                history.share_circular_input(slot, if drive.is_empty() { index } else { 0 });
                drive.push((source, weight));
            }
            plan.circular_drives.push(drive);
        }
        Ok(())
    }

    #[cfg(feature = "veriloga")]
    pub(super) fn schedule_history_clocks(
        &mut self,
        breakpoints: &mut crate::numerics::integration::BreakpointManager,
        circuit: &CircuitData,
        from: usize,
        start: Value,
        tstop: Value,
    ) -> Result<(), SimulationError> {
        let Some(plan) = circuit.transient_device_noise() else {
            return Ok(());
        };
        let limit = self.clock_limit;
        let overflow = || {
            SimulationError::Circuit(format!(
                "transient noise operator clocks exceed the {limit}-point breakpoint budget"
            ))
        };
        for (first, period) in plan
            .history_clocks(from, limit)
            .map_err(SimulationError::Circuit)?
        {
            let mut i = if period > 0.0 && first < start {
                ((start - first) / period).floor() as usize
            } else {
                0
            };
            let mut edge = first + i as Value * period;
            // Only clocks from *different* paths may coincide. An
            // unrepresentably dense clock must fail before iterating it.
            if period > 0.0 && (tstop - edge) / period > limit as Value + 1.0 {
                return Err(overflow());
            }
            while edge <= tstop {
                // Count the merged schedule, including clocks shared across
                // devices, existing breakpoints and the NOISEFMAX grid.
                if edge > start && breakpoints.add(edge) {
                    self.clock_budget = self.clock_budget.checked_sub(1).ok_or_else(overflow)?;
                }
                if period == 0.0 {
                    break;
                }
                i = i.checked_add(1).ok_or_else(overflow)?;
                let next = first + i as Value * period;
                if next <= edge {
                    return Err(overflow());
                }
                edge = next;
            }
        }
        Ok(())
    }

    /// Whether the bias has moved since the amplitudes were last derived.
    ///
    /// The comparison is Newton's own: the solver declares a solution
    /// converged when its remaining update is inside
    /// `reltol·|x| + abstol`, so two accepted solutions that differ by less
    /// than that are the same bias as far as anything in this run can tell,
    /// and the densities re-derived from either would differ by less than the
    /// bias itself is resolved to. Using the deck's authored tolerances rather
    /// than a threshold of this module's own invention is what keeps that a
    /// statement about the deck instead of an approximation smuggled in here.
    fn bias_moved(&self, solution: &[Value], reference: &[Value]) -> bool {
        if reference.len() != solution.len() {
            return true;
        }
        solution
            .iter()
            .zip(reference)
            .enumerate()
            .any(|(row, (now, before))| {
                let floor = if row < self.num_nodes {
                    self.node_abstol
                } else {
                    self.branch_abstol
                };
                (now - before).abs() > self.reltol * now.abs().max(before.abs()) + floor
            })
    }

    /// Re-derive every injected amplitude from an accepted solution.
    ///
    /// Called at accepted points only — the ordinary acceptance and the
    /// force-accepted one alike — so a rejected step restamps exactly the
    /// amplitudes and gains the last accepted point left. The samples
    /// themselves are functions of their index alone, and a shaped filter's
    /// state advances only here: nothing a rejection touches needs restoring.
    ///
    /// Re-collecting the catalog is what makes the density the device model's
    /// own at the present bias rather than a frozen operating-point value.
    /// The catalog's order is a function of the circuit's fixed device arrays,
    /// so the common case matches position for position; the structural check
    /// in [`Self::apply_native`] is what proves that rather than assuming it,
    /// and a mechanism whose bias-dependent guard has flipped falls back to a
    /// keyed match.
    pub(super) fn refresh(
        &mut self,
        circuit: &mut CircuitData,
        solution: &[Value],
        time: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        // A shaped filter absorbs the samples this point has completed at
        // the amplitudes its stamps used, before the bias re-derives them.
        let plan = circuit
            .transient_device_noise_mut()
            .expect("noise plan installed");
        plan.commit_accepted(time)
            .map_err(SimulationError::Circuit)?;
        if (self.entries.is_empty() && !self.tracks_processes)
            || !(self.moves_at_fixed_bias || self.bias_moved(solution, &plan.reference))
        {
            #[cfg(test)]
            tests::record_accepted_refresh(time, circuit);
            return Ok(());
        }
        if !self.entries.is_empty() {
            let mut collected = Engine::try_collect_noise_sources(circuit, solution, self.dialect)?;
            Engine::configure_noise_physical_constants(
                &mut collected.elementary,
                &mut collected.correlated,
                self.dialect,
            );
            self.apply_native(circuit, &collected.elementary, time)?;
        }
        if self.tracks_processes {
            let processes = collect_noise_processes_at(
                circuit,
                solution,
                self.grid.fmax,
                NoisePoint::Accepted,
            )?;
            self.apply_processes(circuit, solution, processes, time, abort)?;
        }
        let plan = circuit
            .transient_device_noise_mut()
            .expect("noise plan installed");
        plan.reference.clear();
        plan.reference.extend_from_slice(solution);
        self.refreshes = self.refreshes.saturating_add(1);
        #[cfg(test)]
        tests::record_accepted_refresh(time, circuit);
        Ok(())
    }

    /// Re-derive the native amplitudes from a catalog the caller has already
    /// collected and given this run's physical constants.
    fn apply_native(
        &self,
        circuit: &mut CircuitData,
        collected: &[NoiseSource],
        time: Value,
    ) -> Result<(), SimulationError> {
        let positional = collected.len() == self.entries.len()
            && collected.iter().zip(&self.entries).all(|(source, entry)| {
                source.noise_type == entry.noise_type
                    && source.node_pos == entry.node_pos
                    && source.node_neg == entry.node_neg
            });
        let fallback = if positional {
            None
        } else {
            let mut index = HashMap::with_capacity(collected.len());
            for (position, source) in collected.iter().enumerate() {
                index
                    .entry((
                        source.identity.device.as_str(),
                        source.identity.mechanism.as_deref(),
                        source.noise_type,
                        source.node_pos,
                        source.node_neg,
                    ))
                    .or_insert(position);
            }
            Some(index)
        };

        let mut amplitudes = Vec::with_capacity(self.entries.len());
        for (position, entry) in self.entries.iter().enumerate() {
            let source = match &fallback {
                None => collected.get(position),
                Some(index) => index.get(&entry.key()).and_then(|&at| collected.get(at)),
            };
            // A mechanism the present bias has switched off injects nothing
            // at this step, which is the density its own model reports.
            let Some(source) = source else {
                amplitudes.push(0.0);
                continue;
            };
            if entry
                .frozen
                .moved(&FrozenOperands::of_source(source), self.reltol)
            {
                return Err(bias_dependent_spectrum_refusal(
                    &entry.identity.device,
                    None,
                    &describe(&entry.identity),
                    time,
                ));
            }
            amplitudes.push(self.amplitude(source, entry)?);
        }

        let plan = installed_plan(circuit)?;
        for (injected, amplitude) in plan.sources_mut().iter_mut().zip(amplitudes) {
            injected.amplitude = amplitude;
        }
        Ok(())
    }

    /// The complete multiplier one native mechanism's unit process is scaled
    /// by.
    fn amplitude(
        &self,
        source: &NoiseSource,
        entry: &AmplitudeEntry,
    ) -> Result<Value, SimulationError> {
        let coefficient = if entry.law == AmplitudeLaw::Tabulated {
            // The train carries the table's shape; what moves with bias is
            // its scale.
            source.parameter
        } else {
            let temperature = Engine::elementary_noise_temperature(
                self.ambient_temperature,
                entry.absolute_temperature,
            );
            // Both remaining laws are evaluated at 1 Hz: a flat density
            // ignores the frequency, and a power law's value there is its
            // coefficient.
            let density = source
                .try_spectral_density(1.0, temperature)
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "transient noise source '{}' is not evaluable: {error}",
                        describe(&entry.identity)
                    ))
                })?;
            match entry.law {
                AmplitudeLaw::Flat => density * self.grid.fmax,
                AmplitudeLaw::PowerLaw | AmplitudeLaw::Tabulated => density,
            }
        };
        self.checked_amplitude(coefficient, &describe(&entry.identity))
    }

    /// `NOISESCALE · sqrt(coefficient)`, refusing a power no density has.
    fn checked_amplitude(&self, coefficient: Value, named: &str) -> Result<Value, SimulationError> {
        if !coefficient.is_finite() || coefficient < 0.0 {
            return Err(SimulationError::Circuit(format!(
                "transient noise source '{named}' produced a {coefficient} noise power"
            )));
        }
        Ok(self.scale * coefficient.sqrt())
    }

    /// The amplitude one process's train carries at a power argument.
    fn process_amplitude(
        &self,
        law: AmplitudeLaw,
        psd: Value,
        named: &str,
    ) -> Result<Value, SimulationError> {
        let coefficient = match law {
            AmplitudeLaw::Flat => psd * self.grid.fmax,
            AmplitudeLaw::PowerLaw | AmplitudeLaw::Tabulated => psd,
        };
        self.checked_amplitude(coefficient, named)
    }

    /// Draw one mechanism's unit train, `lead` samples longer than the run
    /// so a shaping filter can warm up on its leading samples.
    fn draw_train(
        &mut self,
        law: AmplitudeLaw,
        operands: &FrozenOperands,
        seed: u64,
        lead: usize,
        named: &str,
        abort: &dyn AbortSignal,
    ) -> Result<NoiseTrain, SimulationError> {
        let grid = NoiseGrid {
            sample_count: self.grid.sample_count.saturating_add(lead),
            ..self.grid
        };
        Ok(match (law, operands) {
            (AmplitudeLaw::Flat, _) => NoiseTrain::Flat { stream_seed: seed },
            (AmplitudeLaw::PowerLaw, FrozenOperands::Exponent(ef)) => NoiseTrain::Materialized {
                stream_seed: seed,
                fmin: grid.fmin,
                samples: Arc::new(Engine::flicker_unit_train(*ef, grid, seed, named, abort)?),
            },
            (AmplitudeLaw::Tabulated, FrozenOperands::Table { points, log_interp }) => {
                NoiseTrain::Materialized {
                    stream_seed: seed,
                    fmin: grid.fmin,
                    samples: Arc::new(tabulated_unit_train(
                        &TableShape::new(points, *log_interp),
                        grid.nt,
                        grid.sample_count,
                        grid.fmin,
                        seed,
                        named,
                        abort,
                    )?),
                }
            }
            _ => {
                return Err(SimulationError::Circuit(format!(
                    "transient noise source '{named}' has no operands for its rendering law"
                )));
            }
        })
    }

    /// The source one process injects: its train and every injection, with
    /// the amplitude and gains of this evaluation.
    fn process_source(
        &mut self,
        process: &CollectedNoiseProcess,
        law: AmplitudeLaw,
        shape: ProcessShape,
        _start: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(InjectedNoiseSource, ProcessEntry), SimulationError> {
        let named = process.describe();
        let frozen = FrozenOperands::of_process(&process.spectrum);
        let seed = process_stream_seed(self.seed, process);
        let amplitude = self.process_amplitude(law, process.psd, &named)?;
        let (source, shaping) = match shape {
            ProcessShape::Static => {
                let train = self.draw_train(law, &frozen, seed, 0, &named, abort)?;
                let source = InjectedNoiseSource {
                    train,
                    amplitude,
                    injections: process_injections(process),
                    shaping: None,
                };
                (source, None)
            }
            ProcessShape::Shaped(realization) => {
                // An actual transport or sampling history begins at the
                // noise-free operating point. No fictitious pre-run samples.
                let warmup = match &realization {
                    ShapedRealization::Rational(_) => self.shaping_warmup(),
                    #[cfg(feature = "veriloga")]
                    ShapedRealization::History(_) => 0,
                };
                let train = self.draw_train(law, &frozen, seed, warmup, &named, abort)?;
                let nt = self.grid.nt;
                let shaping = match &realization {
                    ShapedRealization::Rational(descriptor) => {
                        let step = shaped::discretized_step(descriptor, nt).map_err(|detail| {
                            SimulationError::Circuit(format!(
                                "transient noise cannot render noise process '{named}': {detail}"
                            ))
                        })?;
                        let outputs =
                            shaped::discretized_outputs(descriptor, process.injections.len(), nt);
                        NoiseShaping::Rational(ShapedNoise::warmed(
                            step, outputs, warmup, &train, amplitude,
                        ))
                    }
                    #[cfg(feature = "veriloga")]
                    ShapedRealization::History(template) => {
                        let mut history = template.clone();
                        history.start_at(_start).map_err(|error| {
                            SimulationError::Circuit(format!(
                                "initialize transient noise '{named}': {error}"
                            ))
                        })?;
                        NoiseShaping::History(history)
                    }
                };
                let source = InjectedNoiseSource {
                    train,
                    amplitude,
                    injections: process
                        .injections
                        .iter()
                        .map(|injection| {
                            NoiseInjection::unit(injection.node_pos, injection.node_neg)
                        })
                        .collect(),
                    shaping: Some(shaping),
                };
                (source, Some(realization))
            }
        };
        let entry = ProcessEntry {
            key: process.key(),
            mechanism: process.mechanism.clone(),
            law,
            frozen,
            classified: process
                .injections
                .iter()
                .map(|injection| (injection.node_pos, injection.node_neg))
                .collect(),
            shaping,
            slot: usize::MAX,
        };
        Ok((source, entry))
    }

    /// How many samples a shaping filter runs before the record opens.
    ///
    /// The lowest frequency the run represents is `fmin`, so a filter that
    /// has run `1/fmin` from rest has settled everything the record can
    /// resolve, exactly as the `1/f` kernel's warm-up does.
    fn shaping_warmup(&self) -> usize {
        let periods = 1.0 / (self.grid.fmin * self.grid.nt);
        if periods.is_finite() && periods >= 1.0 {
            (periods.ceil() as usize).min(self.grid.sample_count)
        } else {
            0
        }
    }

    /// Re-derive every process's amplitude and gains, and start injecting
    /// any process that has become active since the last accepted point.
    fn apply_processes(
        &mut self,
        circuit: &mut CircuitData,
        solution: &[Value],
        collected: Vec<CollectedNoiseProcess>,
        time: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let mut active = vec![false; self.processes.len()];
        let mut known = Vec::with_capacity(collected.len());
        let mut fresh = Vec::new();
        for process in collected {
            match self.process_index.get(&process.key()) {
                Some(&index) => {
                    let entry = &self.processes[index];
                    if entry
                        .frozen
                        .moved(&FrozenOperands::of_process(&process.spectrum), self.reltol)
                    {
                        return Err(bias_dependent_spectrum_refusal(
                            &process.instance,
                            Some(&process.module),
                            &entry.mechanism,
                            time,
                        ));
                    }
                    active[index] = true;
                    known.push((index, process));
                }
                None => fresh.push(process),
            }
        }

        // A flat process whose injection structure is not the one proven
        // flat — an injection switched on by the bias, or one that turned
        // complex — is classified again before it injects anything. It was
        // rendered without a filter, so turning shaped is a refusal.
        let unproven: Vec<&CollectedNoiseProcess> = known
            .iter()
            .filter(|(index, process)| {
                let entry = &self.processes[*index];
                entry.shaping.is_none() && !entry.covers(process)
            })
            .map(|(_, process)| process)
            .collect();
        let point = NoisePoint::Accepted;
        let shapes = classify_processes(circuit, solution, &self.grid, &unproven, time, point)?;
        if let Some((process, _)) = unproven
            .iter()
            .zip(&shapes)
            .find(|(_, shape)| matches!(shape, ProcessShape::Shaped(_)))
        {
            return Err(bias_dependent_shaping_refusal(process, time));
        }

        // A shaped process keeps the dynamics its filter integrates; only
        // its gain rows follow the bias.
        let shaped_known: Vec<(usize, &CollectedNoiseProcess)> = known
            .iter()
            .filter(|(index, _)| self.processes[*index].shaping.is_some())
            .map(|(index, process)| (*index, process))
            .collect();
        let shaped_processes: Vec<&CollectedNoiseProcess> =
            shaped_known.iter().map(|(_, process)| *process).collect();
        let realized = shaped::realize_shaped_processes(
            circuit,
            solution,
            &shaped_processes,
            self.grid.fmax,
            point,
        );
        let mut shaped_outputs = HashMap::with_capacity(shaped_known.len());
        for ((index, process), realization) in shaped_known.iter().zip(realized) {
            let realization =
                realization.map_err(|refusal| shaping_error(process, refusal, time))?;
            let entry = &self.processes[*index];
            if injection_endpoints(process) != entry.classified {
                return Err(bias_dependent_shaping_refusal(process, time));
            }
            let gains = match (&entry.shaping, realization) {
                (
                    Some(ShapedRealization::Rational(installed)),
                    ShapedRealization::Rational(current),
                ) if !shaped::state_rows_moved(installed, &current, self.reltol) => {
                    ProcessGains::Shaped(shaped::discretized_outputs(
                        &current,
                        process.injections.len(),
                        self.grid.nt,
                    ))
                }
                #[cfg(feature = "veriloga")]
                (
                    Some(ShapedRealization::History(installed)),
                    ShapedRealization::History(current),
                ) if installed.same_dynamics(&current, self.reltol) => {
                    ProcessGains::History(current)
                }
                _ => return Err(bias_dependent_shaping_refusal(process, time)),
            };
            shaped_outputs.insert(*index, gains);
        }

        let mut updates = Vec::with_capacity(known.len());
        for (index, process) in &known {
            let entry = &self.processes[*index];
            let amplitude = self.process_amplitude(entry.law, process.psd, &process.describe())?;
            let gains = match shaped_outputs.remove(index) {
                Some(outputs) => outputs,
                None => ProcessGains::Static(process_injections(process)),
            };
            updates.push((entry.slot, amplitude, gains));
        }
        for (index, process) in &known {
            self.processes[*index].classified = injection_endpoints(process);
        }
        let fresh_processes: Vec<&CollectedNoiseProcess> = fresh.iter().collect();
        let fresh_shapes =
            classify_processes(circuit, solution, &self.grid, &fresh_processes, time, point)?;
        let mut added = Vec::with_capacity(fresh.len());
        for (process, shape) in fresh.iter().zip(fresh_shapes) {
            let law = process_law(process)?;
            added.push(self.process_source(process, law, shape, time, abort)?);
        }

        let silent: Vec<usize> = self
            .processes
            .iter()
            .zip(&active)
            .filter(|(_, active)| !**active)
            .map(|(entry, _)| entry.slot)
            .collect();
        let plan = installed_plan(circuit)?;
        let sources = plan.sources_mut();
        for (slot, amplitude, gains) in updates {
            if let Some(source) = sources.get_mut(slot) {
                source.amplitude = amplitude;
                match gains {
                    ProcessGains::Static(injections) => source.injections = injections,
                    ProcessGains::Shaped(outputs) => {
                        if let Some(NoiseShaping::Rational(shaping)) = source.shaping.as_mut() {
                            shaping.set_outputs(outputs);
                        }
                    }
                    #[cfg(feature = "veriloga")]
                    ProcessGains::History(current) => {
                        if let Some(NoiseShaping::History(shaping)) = source.shaping.as_mut() {
                            shaping.refresh_outputs(*current);
                        }
                    }
                }
            }
        }
        // An inactive process injects nothing, which is what its own model
        // reports at this bias.
        for slot in silent {
            if let Some(source) = sources.get_mut(slot) {
                source.amplitude = 0.0;
            }
        }
        for (source, mut entry) in added {
            entry.slot = plan.push_source(source);
            self.process_index
                .insert(entry.key.clone(), self.processes.len());
            self.processes.push(entry);
        }
        Ok(())
    }
}

/// The installed injection plan, which every refresh writes to.
fn installed_plan(circuit: &mut CircuitData) -> Result<&mut TransientDeviceNoise, SimulationError> {
    circuit.transient_device_noise_mut().ok_or_else(|| {
        SimulationError::Circuit(
            "transient noise amplitudes were refreshed without an installed injection plan"
                .to_string(),
        )
    })
}

/// How one process reaches the circuit: through plain gains, or through the
/// filter its realization defines.
enum ProcessShape {
    /// Every injection gain is real and frequency-flat.
    Static,
    /// The gains depend on frequency, realized exactly.
    Shaped(ShapedRealization),
}

/// What a refresh writes into one process's injected source.
enum ProcessGains {
    /// The plain injections of a flat process.
    Static(Vec<NoiseInjection>),
    /// The discretized gain rows of a shaped process.
    Shaped(Vec<crate::circuit::device_noise::ShapedOutput>),
    #[cfg(feature = "veriloga")]
    History(Box<rspice_veriloga::vm::NoiseHistory>),
}

/// The endpoints of every injection of a process, in order.
fn injection_endpoints(process: &CollectedNoiseProcess) -> Vec<(usize, usize)> {
    process
        .injections
        .iter()
        .map(|injection| (injection.node_pos, injection.node_neg))
        .collect()
}

/// The circuit injections of one process at this evaluation.
///
/// Classification has proven every gain real, so the real part is the gain.
fn process_injections(process: &CollectedNoiseProcess) -> Vec<NoiseInjection> {
    process
        .injections
        .iter()
        .map(|injection| NoiseInjection {
            node_pos: injection.node_pos,
            node_neg: injection.node_neg,
            gain: injection.gain.re,
        })
        .collect()
}

/// Classify every candidate process as frequency-flat or shaped, realizing
/// each shaped one, or refuse the first shaped one no finite-state filter
/// represents.
///
/// A process is flat when each of its injection gains is real and identical
/// at both ends of the band and at their geometric mean. The candidates were
/// evaluated at `fmax`; the other two frequencies are collected here.
fn classify_processes(
    circuit: &CircuitData,
    solution: &[Value],
    grid: &NoiseGrid,
    candidates: &[&CollectedNoiseProcess],
    time: Value,
    point: NoisePoint,
) -> Result<Vec<ProcessShape>, SimulationError> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let [low, middle, _] = grid.classification_frequencies();
    let at_low = collect_noise_processes_at(circuit, solution, low, point)?;
    let at_middle = collect_noise_processes_at(circuit, solution, middle, point)?;
    let index = |processes: &[CollectedNoiseProcess]| {
        processes
            .iter()
            .enumerate()
            .map(|(position, process)| (process.key(), position))
            .collect::<HashMap<_, _>>()
    };
    let (low_index, middle_index) = (index(&at_low), index(&at_middle));
    let mut shaped = Vec::new();
    let mut flat = Vec::with_capacity(candidates.len());
    // A sampled unity hold is real and flat at *every* probe frequency.
    // Inspect the live transfer paths for these devices even in that case.
    #[cfg(feature = "veriloga")]
    let clocked: std::collections::HashSet<_> = circuit
        .veriloga_devices()
        .iter()
        .filter(|device| device.has_sampled_filters() || device.has_delays())
        .map(|device| (NoiseProcessRoute::Runtime, device.name.as_str()))
        .chain(circuit.mixed_signal_hosts.iter().filter_map(|host| {
            let device = host.analog_device();
            (device.has_sampled_filters() || device.has_delays())
                .then_some((NoiseProcessRoute::MixedHost, host.instance_name()))
        }))
        .collect();
    for candidate in candidates {
        let key = candidate.key();
        let same_everywhere = [(&at_low, &low_index), (&at_middle, &middle_index)]
            .iter()
            .all(|(processes, positions)| {
                positions.get(&key).is_some_and(|&position| {
                    let other = &processes[position];
                    other.injections.len() == candidate.injections.len()
                        && other.injections.iter().zip(&candidate.injections).all(
                            |(left, right)| {
                                left.node_pos == right.node_pos
                                    && left.node_neg == right.node_neg
                                    && left.gain == right.gain
                            },
                        )
                })
            });
        let real = candidate
            .injections
            .iter()
            .all(|injection| injection.gain.im == 0.0);
        let is_flat = same_everywhere && real;
        #[cfg(feature = "veriloga")]
        let is_flat = is_flat && !clocked.contains(&(candidate.route, candidate.instance.as_str()));
        if !is_flat && candidate.route == NoiseProcessRoute::Generated {
            // A generated gain is `real + jω·reactive` by construction; the
            // other two evaluations prove the form before it is relied on.
            let first_order = [
                (&at_low, &low_index, low),
                (&at_middle, &middle_index, middle),
            ]
            .iter()
            .all(|(processes, positions, frequency)| {
                positions.get(&key).is_some_and(|&position| {
                    shaped::is_first_order(candidate, grid.fmax, &processes[position], *frequency)
                })
            });
            if !first_order {
                return Err(SimulationError::Circuit(format!(
                    "generated noise process '{}' of instance '{}' has injection gains that are \
                     not real + jω·reactive across the noise band",
                    candidate.mechanism, candidate.instance
                )));
            }
        }
        if !is_flat {
            shaped.push(*candidate);
        }
        flat.push(is_flat);
    }
    let mut realized =
        shaped::realize_shaped_processes(circuit, solution, &shaped, grid.fmax, point).into_iter();
    let mut shapes = Vec::with_capacity(candidates.len());
    for (candidate, is_flat) in candidates.iter().zip(flat) {
        if is_flat {
            shapes.push(ProcessShape::Static);
            continue;
        }
        let realization = realized.next().unwrap_or_else(|| {
            Err(ShapingRefusal::Failed(
                "the realization batch is shorter than its candidates".to_string(),
            ))
        });
        let realization = realization.map_err(|refusal| shaping_error(candidate, refusal, time))?;
        if matches!(&realization, ShapedRealization::Rational(d)
            if d.states == 0 && d.entries.iter().all(|entry| entry.c == 0.0))
        {
            shapes.push(ProcessShape::Static);
        } else {
            shapes.push(ProcessShape::Shaped(realization));
        }
    }
    Ok(shapes)
}

/// The error a shaped process's failed realization reports.
fn shaping_error(
    process: &CollectedNoiseProcess,
    refusal: ShapingRefusal,
    time: Value,
) -> SimulationError {
    match refusal {
        ShapingRefusal::NonRational(operator) => {
            non_rational_shaping_refusal(process, operator, time)
        }
        ShapingRefusal::Failed(detail) => SimulationError::Circuit(format!(
            "transient noise cannot realize the shaping of noise process '{}' of instance \
             '{}': {detail}",
            process.mechanism, process.instance
        )),
    }
}

/// `" at t=… s"` for a refusal after the operating point, nothing at it.
fn refusal_time(time: Value) -> String {
    if time > 0.0 {
        format!(" at t={time:e} s")
    } else {
        String::new()
    }
}

/// The refusal for a shaped process whose shaping passes through an
/// operator no finite-state filter represents.
fn non_rational_shaping_refusal(
    process: &CollectedNoiseProcess,
    operator: &str,
    time: Value,
) -> SimulationError {
    UnsupportedCapabilityError::new(
        "analysis.tran.noise.non_rational_shaping",
        format!(
            "transient noise cannot render noise process '{}' of instance '{}' (module \
             '{}'){}: the module shapes it through {operator}. Use .NOISE for the \
             corresponding small-signal response.",
            process.mechanism,
            process.instance,
            process.module,
            refusal_time(time)
        ),
    )
    .for_analysis_kind(AnalysisKind::Tran)
    .for_instance(process.instance.clone())
    .for_module(process.module.clone())
    .into()
}

/// The refusal for a shaped process whose filter dynamics moved with the
/// bias, or a flat process the bias made shaped.
fn bias_dependent_shaping_refusal(process: &CollectedNoiseProcess, time: Value) -> SimulationError {
    UnsupportedCapabilityError::new(
        "analysis.tran.noise.bias_dependent_shaping",
        format!(
            "transient noise cannot follow noise process '{}' of instance '{}' (module \
             '{}'){}: the poles or input map of the filter the module shapes it through \
             changed with the bias, and the rendered filter state was integrated under the \
             dynamics it had. Use .NOISE at the operating points of interest.",
            process.mechanism,
            process.instance,
            process.module,
            refusal_time(time)
        ),
    )
    .for_analysis_kind(AnalysisKind::Tran)
    .for_instance(process.instance.clone())
    .for_module(process.module.clone())
    .into()
}

/// The refusal for a mechanism whose exponent or table moved with the bias.
fn bias_dependent_spectrum_refusal(
    instance: &str,
    module: Option<&str>,
    mechanism: &str,
    time: Value,
) -> SimulationError {
    let mut refusal = UnsupportedCapabilityError::new(
        "analysis.tran.noise.bias_dependent_spectrum",
        format!(
            "transient noise cannot follow noise mechanism '{mechanism}' of instance \
             '{instance}' at t={time:e} s: its spectral exponent or table changed with the bias, \
             and a rendered train realizes the shape it was drawn for. Use .NOISE at the \
             operating points of interest."
        ),
    )
    .for_analysis_kind(AnalysisKind::Tran)
    .for_instance(instance);
    if let Some(module) = module {
        refusal = refusal.for_module(module);
    }
    refusal.into()
}

/// A device and mechanism, as a diagnostic names it.
fn describe(identity: &NoiseSourceIdentity) -> String {
    match &identity.mechanism {
        Some(mechanism) => format!("{}:{mechanism}", identity.device),
        None => identity.device.clone(),
    }
}

/// The stream seed of one native mechanism.
///
/// Content-addressed so that reruns are bit-identical and adding an unrelated
/// device cannot reshuffle another device's train: the run seed is mixed with
/// an FNV hash of the mechanism's own identity, its kind, and how many earlier
/// sources shared all three. The ordinal is there because several elementary
/// sources of one device may legitimately share an identity — `.NOISE` sums
/// them — and two of them sharing a train would make independent mechanisms
/// perfectly correlated. Solution rows are deliberately *not* in the key: a
/// deck that gains an unrelated device renumbers rows, and a stream that moved
/// with the numbering would change a device's train for a reason that has
/// nothing to do with that device.
fn stream_seed(
    run_seed: u64,
    identity: &NoiseSourceIdentity,
    noise_type: NoiseSourceType,
    ordinal: usize,
) -> u64 {
    let key = format!(
        "{}|{}|{}|{ordinal}",
        identity.device.to_ascii_uppercase(),
        identity.mechanism.as_deref().unwrap_or(""),
        noise_type.label(),
    );
    run_seed ^ fnv1a(&key)
}

/// The stream seed of one Verilog-A process.
///
/// The same key shape as a native mechanism's: the instance, the mechanism
/// (both case-folded, as names are matched), the noise-function family and
/// the call's own `process_id`, which is what keeps two calls with one name
/// independent. Nothing in it depends on node numbering, thread count or
/// whether the module runs on the interpreter or a compiled route.
fn process_stream_seed(run_seed: u64, process: &CollectedNoiseProcess) -> u64 {
    let key = format!(
        "{}|{}|{}|{}",
        process.instance.to_ascii_uppercase(),
        process.mechanism.to_ascii_uppercase(),
        process.spectrum.kind_label(),
        process.process_id,
    );
    run_seed ^ fnv1a(&key)
}

impl Engine {
    pub(super) fn validate_checkpoint_noise(
        netlist: &crate::Netlist,
        checkpoint: &super::TransientCheckpoint,
    ) -> Result<(), SimulationError> {
        if netlist.options.transient_noise.is_some() == checkpoint.transient_noise_words.is_empty()
        {
            return Err(Self::transient_noise_checkpoint_refusal(
                "the checkpoint's noise state does not match this deck".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn transient_noise_checkpoint_refusal(detail: String) -> SimulationError {
        UnsupportedCapabilityError::new(
            "analysis.tran.checkpoint.transient_noise",
            format!("cannot resume NOISEFMAX device noise: {detail}"),
        )
        .for_analysis_kind(AnalysisKind::Tran)
        .into()
    }

    /// Decide how every mechanism of a transient-noise run is rendered, and
    /// refuse the first that cannot be.
    ///
    /// The native catalog and the Verilog-A processes are both evaluated at
    /// `solution`, a runtime Verilog-A device at `point`; a process is admitted
    /// only once its injection gains are proven frequency-flat across the band.
    pub(in crate::engine) fn transient_noise_render_plan(
        &self,
        circuit: &CircuitData,
        solution: &[Value],
        grid: &NoiseGrid,
        point: NoisePoint,
    ) -> Result<TransientNoiseRenderPlan, SimulationError> {
        Self::ensure_device_noise_implemented(
            circuit,
            crate::engine::CapabilityAnalysis::TranNoise,
        )?;
        let mut native =
            Self::try_collect_noise_sources(circuit, solution, self.config.spice_dialect)?;
        Self::configure_noise_physical_constants(
            &mut native.elementary,
            &mut native.correlated,
            self.config.spice_dialect,
        );
        if !native.correlated.is_empty() {
            let mut named: Vec<String> = native
                .correlated
                .iter()
                .map(|pair| pair.identity.device.clone())
                .collect();
            named.sort_unstable();
            named.dedup();
            return Err(SimulationError::Circuit(format!(
                "transient noise cannot inject correlated channel/gate thermal noise, which is \
                 defined by a cross-spectrum rather than by independent currents: {}. Select \
                 tnoiMod=0 or 1 on those models, or use .NOISE.",
                named.join(", ")
            )));
        }
        let matrix_rows = circuit.matrix_size();
        let mut native_laws = Vec::with_capacity(native.elementary.len());
        for source in &native.elementary {
            if source.node_pos > matrix_rows || source.node_neg > matrix_rows {
                return Err(SimulationError::Circuit(format!(
                    "transient noise cannot inject '{}': its mechanism lives on a noise-only \
                     private row that a transient does not solve for. Use .NOISE for that \
                     device, or remove its distributed base resistance.",
                    describe(&source.identity)
                )));
            }
            native_laws.push(rendering_law(source).map_err(SimulationError::Circuit)?);
        }

        let tracks_processes = has_structural_noise_processes(circuit);
        let mut processes = Vec::new();
        if tracks_processes {
            let collected = collect_noise_processes_at(circuit, solution, grid.fmax, point)?;
            let candidates: Vec<&CollectedNoiseProcess> = collected.iter().collect();
            let shapes = classify_processes(circuit, solution, grid, &candidates, 0.0, point)?;
            for (process, shape) in collected.into_iter().zip(shapes) {
                let law = process_law(&process)?;
                processes.push((process, law, shape));
            }
        }
        Ok(TransientNoiseRenderPlan {
            native,
            native_laws,
            processes,
            tracks_processes,
        })
    }

    /// Build the injection plan for a transient-noise run and install it on
    /// the circuit.
    ///
    /// Returns the run-local half that re-derives the amplitudes. A deck that
    /// asked for transient noise and has no noise mechanism at all runs as an
    /// ordinary deterministic transient, and the run log says it injected zero
    /// sources rather than the request disappearing. `point` is what
    /// `solution` is: the run's operating point, or the accepted point it
    /// resumes from.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn install_transient_device_noise(
        &self,
        circuit: &mut CircuitData,
        solution: &[Value],
        point: NoisePoint,
        config: TransientNoiseConfig,
        tstop: Value,
        options_seed: Option<u64>,
        abort: &dyn AbortSignal,
    ) -> Result<TransientNoiseRuntime, SimulationError> {
        let grid = NoiseGrid::resolve(&config, tstop)?;
        check_noise_abort(abort)?;
        self.prepare_conductances(circuit, ConductanceReader::Noise)?;
        let plan = self.transient_noise_render_plan(circuit, solution, &grid, point)?;

        let convergence = &self.config.convergence_config;
        let node_abstol = if convergence.voltage_abstol > 0.0 {
            convergence.voltage_abstol
        } else {
            self.config.tolerance
        };
        let run_seed = config.seed.or(options_seed).unwrap_or(DEFAULT_NOISE_SEED);
        let mut runtime = TransientNoiseRuntime {
            dialect: self.config.spice_dialect,
            ambient_temperature: self.config.temperature,
            scale: config.scale,
            grid,
            seed: run_seed,
            entries: Vec::new(),
            processes: Vec::new(),
            process_index: HashMap::new(),
            tracks_processes: plan.tracks_processes,
            #[cfg(feature = "veriloga")]
            moves_at_fixed_bias: processes::noise_moves_at_fixed_bias(circuit),
            #[cfg(not(feature = "veriloga"))]
            moves_at_fixed_bias: false,
            reltol: convergence.voltage_reltol,
            node_abstol,
            branch_abstol: convergence.current_abstol,
            num_nodes: circuit.num_nodes(),
            refreshes: 1,
            #[cfg(feature = "veriloga")]
            clock_budget: self
                .config
                .resource_limits
                .max_result_values
                .saturating_sub(grid.sample_count),
            #[cfg(feature = "veriloga")]
            clock_limit: self.config.resource_limits.max_result_values,
        };

        let mut injected = Vec::new();
        let mut ordinals: HashMap<(String, Option<String>, NoiseSourceType), usize> =
            HashMap::new();
        for (position, (source, law)) in plan
            .native
            .elementary
            .iter()
            .zip(&plan.native_laws)
            .enumerate()
        {
            if position.is_multiple_of(64) {
                check_noise_abort(abort)?;
            }
            let Some(law) = *law else {
                continue;
            };
            let identity = &source.identity;
            let absolute_temperature = plan
                .native
                .elementary_absolute_temperatures
                .get(position)
                .copied()
                .flatten();
            let ordinal = ordinals
                .entry((
                    identity.device.to_ascii_uppercase(),
                    identity.mechanism.clone(),
                    source.noise_type,
                ))
                .or_insert(0);
            let seed = stream_seed(run_seed, identity, source.noise_type, *ordinal);
            *ordinal += 1;
            let frozen = FrozenOperands::of_source(source);
            let train = runtime.draw_train(law, &frozen, seed, 0, &describe(identity), abort)?;
            injected.push(InjectedNoiseSource {
                train,
                amplitude: 0.0,
                injections: vec![NoiseInjection::unit(source.node_pos, source.node_neg)],
                shaping: None,
            });
            runtime.entries.push(AmplitudeEntry {
                identity: identity.clone(),
                noise_type: source.noise_type,
                node_pos: source.node_pos,
                node_neg: source.node_neg,
                law,
                absolute_temperature,
                frozen,
            });
        }
        for (process, law, shape) in plan.processes {
            check_noise_abort(abort)?;
            let (source, mut entry) = runtime.process_source(&process, law, shape, 0.0, abort)?;
            entry.slot = injected.len();
            injected.push(source);
            runtime
                .process_index
                .insert(entry.key.clone(), runtime.processes.len());
            runtime.processes.push(entry);
        }

        circuit.install_transient_device_noise(
            TransientDeviceNoise::new(grid.nt, grid.sample_count, injected)
                .with_dormant_sources(plan.tracks_processes),
        );
        #[cfg(feature = "veriloga")]
        runtime.group_circular_inputs(installed_plan(circuit)?)?;
        // The catalog in hand is the one the operating point produced, so the
        // first amplitudes come from it rather than from a second collection.
        runtime.apply_native(circuit, &plan.native.elementary, 0.0)?;
        circuit
            .transient_device_noise_mut()
            .expect("noise plan installed")
            .reference
            .extend_from_slice(solution);
        Ok(runtime)
    }

    /// Make every noise sample boundary a solver stop.
    ///
    /// A sample-and-hold source steps at each boundary, so the integrator has
    /// to land on them rather than integrate across them — the same treatment
    /// an authored `TRNOISE` train gets, where the boundaries arrive as PWL
    /// breakpoints. Clamping `tmax` instead would leave the discontinuity
    /// inside a step.
    pub(super) fn add_transient_noise_breakpoints(
        breakpoints: &mut crate::numerics::integration::BreakpointManager,
        circuit: &CircuitData,
        tstop: Value,
        max_points: usize,
    ) -> Result<(), SimulationError> {
        let Some(plan) = circuit
            .transient_device_noise()
            .filter(|plan| !plan.is_empty())
        else {
            return Ok(());
        };
        let nt = plan.sample_interval();
        let count = plan.sample_count();
        if count > max_points {
            return Err(SimulationError::Circuit(format!(
                "transient noise needs {count} sample breakpoints, past the run's \
                 {max_points}-value retained-result limit. Lower NOISEFMAX or shorten the \
                 transient."
            )));
        }
        for index in 1..=count {
            Self::add_breakpoint_if_in_range(breakpoints, index as Value * nt, tstop);
        }
        Ok(())
    }

    /// One mechanism's unit `1/f^ef` train: one-sided density `1/f^ef` A²/Hz
    /// once held on the sample grid.
    ///
    /// The fractional integrator's impulse response is truncated after the
    /// taps that `fmin` covers, and that many leading samples are generated
    /// and discarded, so the retained record is stationary rather than opening
    /// with the filter's warm-up.
    fn flicker_unit_train(
        ef: Value,
        grid: NoiseGrid,
        seed: u64,
        named: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let NoiseGrid {
            fmin,
            nt,
            sample_count,
            ..
        } = grid;
        let periods = 1.0 / (fmin * nt);
        if !(periods.is_finite() && periods >= 1.0) {
            return Err(SimulationError::Circuit(format!(
                "NOISEFMIN={fmin} is not representable on the {nt} s noise sample grid"
            )));
        }
        let taps = (periods.ceil() as usize).min(sample_count);
        // The warm-up is at most the record itself, so the sum is at most
        // twice a count the grid already proved this platform can name; a
        // record the machine cannot hold is refused by the generator's
        // reservation, with its bytes.
        let total = sample_count.saturating_add(taps);

        let variance = (2.0 * std::f64::consts::PI * nt).powf(ef) / (2.0 * nt);
        if !(variance.is_finite() && variance > 0.0) {
            return Err(SimulationError::Circuit(format!(
                "transient noise source '{named}' has no representable 1/f^{ef} normalization \
                 at a {nt} s sample interval"
            )));
        }
        let mut rng = SplitMix64::new(seed);
        let mut train = kasdin_one_over_f(total, ef, variance.sqrt(), taps, &mut rng, abort)?;
        train.drain(..taps);
        if train.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(format!(
                "transient noise source '{named}' generated a non-finite 1/f sample"
            )));
        }
        Ok(train)
    }
}

#[cfg(test)]
mod tests;
