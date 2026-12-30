//! Periodic noise around an event orbit, in the time domain.
//!
//! PNOISE reads the linearized period PAC builds through its transpose: the
//! period map's recurrence ([`super::forced`]) where PAC runs on it, else
//! PAC's theta steps ([`super::pac`]).
//!
//! - **The adjoint.** An output `y` of the periodic response to an input
//!   whose period-to-period factor is `e^{jωT}` is a linear functional of
//!   the response, and the transposed periodic response gives `g_k = ∂y/∂f_k`,
//!   how much of `y` a current injected at accepted point `k` makes.
//!   On the recurrence ([`super::forced::ForcedPeriod::transpose`]) that
//!   includes the switches' timing: noise that reaches a switch's control
//!   moves its instant, `δτ = −∇c·δx/(∇c·w)`, which is how a comparator's
//!   noise becomes the converter's timing jitter. On the theta steps the
//!   recurrence `λₖ = Aₖ⁻ᵀ·(Bₖ₊₁ᵀ·λₖ₊₁ + cₖ₊₁)` gives `∂y/∂sₖ = λₖ` for a
//!   current injected over step `k`, closed by `(e^{jωT}I − Mᵀ)·ν = B₀ᵀ·λ₀`;
//!   those steps hold every switch to its instant, so a switch whose control
//!   carries noise where it changes is refused there.
//! - **The sources.** Every device noise source is read at every accepted
//!   point at the orbit's own bias, so a switch's thermal noise follows its
//!   state through the period. A source's share of the output is
//!   `T·∫S(t)·|G(t)|² dt` over the period, `G(t)` how much of `y` a charge
//!   the source moves between its terminals at `t` makes. On the theta
//!   steps, over step `k` a source injects its average current, the step's
//!   input, of gradient `λₖ`: `G = λₖ/hₖ`. On the recurrence a row that
//!   holds a charge takes the step's average current `s` as the charge
//!   `h·s` its balance receives: a current `h·s/c_k` added to the balance
//!   and not carried on by the charges' rate, where `c_k` is the charge a
//!   unit of it carries into the period
//!   ([`super::variational::Recurrence::step_charges`]; `h/2` on the
//!   trapezoid, `h` on a backward difference), so `G = (g_k − r_k)/c_k`,
//!   the source's gradient less the rate's. An algebraic row balances its
//!   currents at the points alone, and point `j`'s value stands for the time
//!   either side of it that the steps give it, the end of the step before
//!   and the start (`i₁`) of the step after: `G = g_j/w_j` over that time,
//!   `w_j = c_{j−1} + i₁·c_j`. Each step splits where its start's share of
//!   its balance ends (a half on the trapezoid, none on a backward
//!   difference and where a switch changes), the density read at the point
//!   each part belongs to. Point `0`'s time is the period's end a period
//!   later, `g_0 = e^{jωT}·g_N`. By Parseval over the sidebands this is the
//!   noise every sideband `ω + mω₀` folds onto `ω`, all of them and not a
//!   window of them.
//! - **The output.** Sampled at a phase, `y` reads the output at the sample
//!   (interpolated between the points around it), and the result is the
//!   one-sided spectrum of the sample sequence on `[0, f₀/2]`. Sampled at a
//!   crossing (edge sampling), `y` is the crossing's time: `−δv/slew` where
//!   the output crosses the threshold between two points, and the switch
//!   change's own `δτ` where the output jumps across it at a change (a
//!   switch node, a branch current); a delay is the output crossing's time
//!   less the reference crossing's, `periods` periods earlier, so its
//!   timing reads `e^{jωT}` per period between them. The result is the
//!   one-sided spectrum of the crossing times on `[0, f₀/2]`, in s²/Hz.
//!   Otherwise `y` is PAC's read of `(1/T)∫x(t)·e^{−j(ω+kω₀)t}dt` for the
//!   output sideband `k`, its edge term included, and the result is the
//!   time-averaged spectrum at `ω + kω₀`.
//! - **Scope.** Thermal, shot and white sources, whose density does not
//!   depend on frequency. A source whose density does, a correlated pair,
//!   and a source on a device's private noise nodes are refused by name, and
//!   so is edge or delay sampling on the theta steps.
//! - **Certification.** The sweep's endpoints and middle are recomputed on
//!   each halving of the mesh, and how far two meshes' noise amplitudes
//!   differ, in the run's relative voltage tolerance, is judged by the
//!   orbit's own Richardson rule ([`super::certify::MeshConvergence`]), as
//!   PAC's response is.

use super::forced::{ForcedPeriod, Functional, HeldBecause, Reached};
use super::instances::Instances;
use super::pac::{
    LinearPeriod, RESPONSES_PER_BLOCK, SMALL_SIGNAL_MESH_UNCERTIFIED, input_excitation,
    output_selection, probe_frequencies, seconds, small_signal_refusal,
};
use super::{EVENT_CARRIER, halvings, hertz, significant, three_figures};
use crate::abort_signal::AbortSignal;
use crate::analysis::noise::{NoiseInputQuantity, NoiseSourceType};
use crate::analysis::pnoise::{PeriodicNoiseEdge, PeriodicNoiseEdgeDirection};
use crate::config::MosNoiseModel;
#[cfg(feature = "veriloga-builtins-base")]
use crate::engine::transient::device_noise::processes::generated_noise_processes;
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
use crate::engine::transient::device_noise::processes::{
    CollectedNoiseProcess, NoiseProcessSpectrum,
};
use crate::engine::{
    Engine, PeriodicNoiseRequest, PeriodicNoiseSamplePoint, PeriodicNoiseSampling,
    PeriodicNoiseSamplingEvidence, PnoiseAnalysisResult, PssOperatingPoint, SimulationError,
};
use crate::identity::AnalysisKind;
use crate::{CircuitData, Complex64, Netlist, Value};
use std::f64::consts::TAU;

/// On the theta steps, which hold every switch to its instant, a switch's
/// control is taken to carry no noise when its noise power at the change is
/// below this fraction of the output's.
const HELD_CONTROL: Value = 1.0e-12;

fn refusal(token: &'static str, detail: String, instance: Option<&str>) -> SimulationError {
    small_signal_refusal(AnalysisKind::PNoise, token, detail, instance)
}

/// `a`, `a and b`, `a, b and c`.
fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Refuse noise that reaches a change's instant, or a filter's samples,
/// through nodes that hold no charge ([`ForcedPeriod::unbounded_jitter`]), in
/// one sentence for each it reaches, naming the noise's devices and the nodes.
fn refuse_unbounded_jitter(
    period: &ForcedPeriod,
    circuit: &CircuitData,
    catalog: &NoiseCatalog,
) -> Result<(), SimulationError> {
    let found = period.unbounded_jitter();
    if found.is_empty() {
        return Ok(());
    }
    let labels = catalog.labels();
    let names = circuit.node_names_sorted();
    // Each threshold, the devices whose noise reaches it and the nodes, and
    // the same of each filter that samples.
    let mut causes: Vec<(String, Vec<String>, Vec<String>)> = Vec::new();
    let mut samplers: Vec<String> = Vec::new();
    for jitter in found {
        let threshold = match jitter.reached {
            Reached::Change(gradient) => threshold_name(circuit, gradient, &names),
            Reached::Samples(filter) => {
                if !samplers.iter().any(|known| known == filter) {
                    samplers.push(filter.to_owned());
                }
                filter.to_owned()
            }
        };
        let at = match causes.iter().position(|(name, ..)| *name == threshold) {
            Some(at) => at,
            None => {
                causes.push((threshold, Vec::new(), Vec::new()));
                causes.len() - 1
            }
        };
        let (_, devices, nodes) = &mut causes[at];
        for source in jitter.sources {
            let Some(label) = labels.get(source) else {
                continue;
            };
            let device = label.split(':').next().unwrap_or(label);
            if !devices.iter().any(|known| known == device) {
                devices.push(device.to_owned());
            }
        }
        // A device's own internal node takes no capacitance a deck adds.
        for name in jitter.rows.iter().filter_map(|&row| names.get(row)) {
            if !name.contains("__") && !nodes.contains(name) {
                nodes.push(name.clone());
            }
        }
    }
    // One entry per cause: thresholds the same noise reaches through the
    // same nodes share it.
    let same = |a: &[String], b: &[String]| {
        let (mut a, mut b) = (a.to_vec(), b.to_vec());
        a.sort();
        b.sort();
        a == b
    };
    let mut entries: Vec<(Vec<String>, Vec<String>, Vec<String>)> = Vec::new();
    let samples = |name: &String| samplers.contains(name);
    for (threshold, devices, nodes) in causes {
        match entries.iter_mut().find(|(named, known, through)| {
            same(known, &devices)
                && same(through, &nodes)
                && named.first().is_some_and(samples) == samples(&threshold)
        }) {
            Some((thresholds, ..)) => thresholds.push(threshold),
            None => entries.push((vec![threshold], devices, nodes)),
        }
    }
    let sentences: Vec<String> = entries
        .iter()
        .map(|(thresholds, devices, nodes)| {
            let (through, those) = match nodes.as_slice() {
                [] => ("nodes that hold no charge".to_owned(), "them"),
                [node] => (format!("node {node}, which holds no charge"), "that node"),
                _ => (
                    format!("nodes {}, which hold no charge", listed(nodes)),
                    "those nodes",
                ),
            };
            let named = listed(thresholds);
            if thresholds.first().is_some_and(samples) {
                let (each, input) = if thresholds.len() == 1 {
                    ("each of its samples holds", "its input")
                } else {
                    ("each of their samples holds", "their inputs")
                };
                return format!(
                    "Noise from {} reaches {named} through {through}, so {each} white noise, \
                     which has no finite value. Add capacitance at {those}, or filter {input}, \
                     to run this PNOISE.",
                    listed(devices)
                );
            }
            let (reach, change, jitter, compare) = if thresholds.len() == 1 {
                (
                    format!("the threshold of {named}"),
                    format!("the instant {named} changes state moves"),
                    "its timing jitter has",
                    format!("the signal {named} compares"),
                )
            } else {
                (
                    format!("the thresholds of {named}"),
                    format!("the instants {named} change state move"),
                    "their timing jitter has",
                    format!("the signals {named} compare"),
                )
            };
            format!(
                "Noise from {} reaches {reach} through {through}, so {change} with white noise \
                 and {jitter} no finite value. Add capacitance at {those}, or filter {compare}, \
                 to run this PNOISE.",
                listed(devices)
            )
        })
        .collect();
    let thresholds: Vec<String> = entries
        .iter()
        .flat_map(|(thresholds, ..)| thresholds.iter().cloned())
        .collect();
    Err(refusal(
        EVENT_CARRIER,
        format!(
            "PNOISE cannot follow {}. {}",
            listed(&thresholds),
            sentences.join(" ")
        ),
        thresholds
            .first()
            .filter(|name| !samples(name))
            .map(String::as_str),
    ))
}

/// The device whose threshold a crossing with `gradient` reads: a voltage
/// switch's control or a code model's input across the same nodes, or a
/// current switch's controlling branch; else the voltage across them.
fn threshold_name(circuit: &CircuitData, gradient: &[(usize, Value)], names: &[String]) -> String {
    let node = |sign: Value| {
        gradient
            .iter()
            .find(|&&(_, weight)| weight * sign > 0.0)
            .map_or(0, |&(row, _)| row + 1)
    };
    let nodes = (node(1.0), node(-1.0));
    if let Some(switch) = circuit
        .vswitches
        .iter()
        .find(|switch| (switch.ctrl_pos, switch.ctrl_neg) == nodes)
    {
        return switch.name.clone();
    }
    if let Some(switch) = circuit
        .iswitches
        .iter()
        .find(|switch| nodes.1 == 0 && switch.ctrl_branch == Some(nodes.0))
    {
        return switch.name.clone();
    }
    if let Some(instance) = circuit.xspice_instances.iter().find(|instance| {
        instance
            .event_controls()
            .iter()
            .any(|&(pair, ..)| pair == nodes)
    }) {
        return instance.name.clone();
    }
    let name = |node: usize| {
        node.checked_sub(1)
            .and_then(|row| names.get(row))
            .map_or("0", String::as_str)
    };
    super::plain_name(&format!("V({},{})", name(nodes.0), name(nodes.1)))
}

/// A slew in volts per second with an SI prefix, to four significant
/// figures as the minimum slew is given: `2.5 kV/s`, `1 MV/s`.
fn volts_per_second(value: Value) -> String {
    const PREFIXES: [(Value, &str); 9] = [
        (1e12, "T"),
        (1e9, "G"),
        (1e6, "M"),
        (1e3, "k"),
        (1.0, ""),
        (1e-3, "m"),
        (1e-6, "u"),
        (1e-9, "n"),
        (1e-12, "p"),
    ];
    let (scale, prefix) = PREFIXES
        .into_iter()
        .find(|&(scale, _)| value.abs() >= scale * (1.0 - 1e-9))
        .unwrap_or(PREFIXES[PREFIXES.len() - 1]);
    format!("{} {prefix}V/s", significant(value / scale, 4))
}

/// What a noise kind is called in a sentence.
fn noise_kind(kind: NoiseSourceType) -> &'static str {
    match kind {
        NoiseSourceType::Thermal | NoiseSourceType::Bsim4CorrelatedThermal => "thermal",
        NoiseSourceType::Shot => "shot",
        NoiseSourceType::Flicker
        | NoiseSourceType::Bsim4Flicker
        | NoiseSourceType::Bsim3Flicker => "flicker",
        NoiseSourceType::Burst => "burst",
        NoiseSourceType::White => "white",
        NoiseSourceType::Table => "tabulated",
        NoiseSourceType::Spectral => "frequency-dependent",
    }
}

/// The refusal of an offset whose rotation over the period is a multiplier
/// of the orbit: an undamped natural response at that offset.
fn singular_refusal(omega: Value) -> SimulationError {
    let offset = hertz(omega / TAU);
    refusal(
        EVENT_CARRIER,
        format!(
            "PNOISE cannot solve at an offset of {offset}: in its periodic steady state the \
             circuit has an undamped natural response at this offset, so the noise there is \
             unbounded. Sweep offsets that avoid {offset}, or add the loss the real circuit has."
        ),
        None,
    )
}

/// One device noise source at one accepted point: the one-based unknowns its
/// current enters and leaves (zero is ground) and its one-sided density.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PointNoise {
    pub(super) pos: usize,
    pub(super) neg: usize,
    pub(super) density: Value,
    /// For a Verilog-A noise process, which may reach any rows at once, every
    /// one-based row it enters and its gain into it; `pos` and `neg` are then
    /// ground. The row of an operator with state is that of the equation its
    /// output solves, which the process enters through the operator's input.
    pub(super) rows: Vec<(usize, Value)>,
}

impl PointNoise {
    /// What a unit of the source makes of `response`, the response to a unit
    /// in each one-based row, zero for ground.
    pub(super) fn reach<T>(&self, response: impl Fn(usize) -> T) -> T
    where
        T: std::ops::Sub<Output = T> + std::ops::Mul<Value, Output = T> + std::ops::AddAssign,
    {
        let mut reach = response(self.pos) - response(self.neg);
        for &(row, gain) in &self.rows {
            reach += response(row) * gain;
        }
        reach
    }

    /// The largest of its gains, one for a source between two nodes.
    pub(super) fn largest_gain(&self) -> Value {
        let gains = self.rows.iter().map(|(_, gain)| gain.abs());
        gains.reduce(Value::max).unwrap_or(1.0)
    }

    /// Every row it enters.
    pub(super) fn entered(&self) -> impl Iterator<Item = usize> + '_ {
        [self.pos, self.neg]
            .into_iter()
            .chain(self.rows.iter().map(|&(row, _)| row))
            .filter(|&row| row > 0)
    }
}

/// One source the catalog has met: its label, its terminals, and how many
/// sources with that label and those terminals a point reads before it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CatalogSource {
    label: String,
    pos: usize,
    neg: usize,
    repeat: usize,
}

impl CatalogSource {
    /// It at a point that does not read it.
    fn silent(&self) -> PointNoise {
        PointNoise {
            pos: self.pos,
            neg: self.neg,
            ..PointNoise::default()
        }
    }
}

/// What reads the device noise sources at every accepted point, and every
/// source the points have read, in the order they first read them. A device
/// leaves out a source that is exactly zero at its bias, as a MOSFET in cutoff
/// does its channel noise, so a point may read fewer: it reads the others as
/// zero.
pub(super) struct NoiseCatalog {
    mos_noise_model: MosNoiseModel,
    temperature: Value,
    sources: std::cell::RefCell<Vec<CatalogSource>>,
    slots: std::cell::RefCell<std::collections::HashMap<CatalogSource, usize>>,
}

impl NoiseCatalog {
    pub(super) fn new(mos_noise_model: MosNoiseModel, temperature: Value) -> Self {
        Self {
            mos_noise_model,
            temperature,
            sources: std::cell::RefCell::new(Vec::new()),
            slots: std::cell::RefCell::new(std::collections::HashMap::new()),
        }
    }

    fn labels(&self) -> Vec<String> {
        self.sources
            .borrow()
            .iter()
            .map(|source| source.label.clone())
            .collect()
    }

    /// Gives each point every source the catalog has met, in its order: a
    /// source first met after a point was read is zero there. Without a
    /// catalog, the points read no noise and keep none.
    pub(super) fn complete<'p>(
        catalog: Option<&Self>,
        points: impl Iterator<Item = &'p mut Vec<PointNoise>>,
    ) {
        let Some(catalog) = catalog else {
            return;
        };
        let sources = catalog.sources.borrow();
        for point in points {
            point.extend(sources[point.len()..].iter().map(CatalogSource::silent));
        }
    }

    /// Every source of `circuit`, prepared for small signal at `solution`,
    /// in the catalog's order, a source the catalog has met that is not read
    /// here as zero.
    pub(super) fn collect(
        &self,
        circuit: &CircuitData,
        solution: &[Value],
    ) -> Result<Vec<PointNoise>, SimulationError> {
        let collected = Engine::try_collect_noise_sources(circuit, solution, self.mos_noise_model)?;
        if let Some(pair) = collected.correlated.first() {
            let device = &pair.identity.device;
            return Err(refusal(
                EVENT_CARRIER,
                format!(
                    "PNOISE cannot include the noise of '{device}' in a steady state in which \
                     switches change: two of its noise sources are correlated, and PNOISE adds \
                     only independent noise sources there. Use a model of '{device}' without \
                     correlated noise to run this PNOISE."
                ),
                Some(device),
            ));
        }
        let unknowns = circuit.matrix_size();
        let mut read = Vec::with_capacity(collected.elementary.len());
        for (source, &absolute) in collected
            .elementary
            .iter()
            .zip(&collected.elementary_absolute_temperatures)
        {
            let device = source.identity.device.as_str();
            if source.node_pos > unknowns || source.node_neg > unknowns {
                return Err(refusal(
                    EVENT_CARRIER,
                    format!(
                        "PNOISE cannot include the noise of '{device}' in a steady state in which \
                         switches change: the device adds its noise at internal nodes of its \
                         own, which PNOISE does not reach there. Use a model of '{device}' \
                         without internal noise nodes to run this PNOISE."
                    ),
                    Some(device),
                ));
            }
            let temperature = Engine::elementary_noise_temperature(self.temperature, absolute);
            let density = Engine::evaluated_noise_density(source, 1.0, temperature)?;
            let white = matches!(
                source.noise_type,
                NoiseSourceType::Thermal | NoiseSourceType::Shot | NoiseSourceType::White
            );
            if !white
                && (density != 0.0
                    || Engine::evaluated_noise_density(source, 1.0e6, temperature)? != 0.0)
            {
                return Err(coloured_refusal(noise_kind(source.noise_type), device));
            }
            read.push((
                Engine::noise_source_label(&source.identity),
                PointNoise {
                    pos: source.node_pos,
                    neg: source.node_neg,
                    density: if white { density } else { 0.0 },
                    rows: Vec::new(),
                },
            ));
        }
        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices().iter() {
            let unread = |instance: &str| {
                refusal(
                    EVENT_CARRIER,
                    format!(
                        "PNOISE cannot include the noise of '{instance}' in a steady state in \
                         which switches change: the model sets that noise from the rate of one \
                         of its charges, which PNOISE does not read there. Use another model for \
                         '{instance}' to run this PNOISE."
                    ),
                    Some(instance),
                )
            };
            for process in generated_noise_processes(circuit, device, solution, unread)? {
                read.push(process_noise(&process, &[])?);
            }
        }
        let mut points = Vec::new();
        self.place(read, &mut points);
        Ok(points)
    }

    /// Add to `points`, what [`Self::collect`] read at an accepted point, the
    /// noise of every runtime Verilog-A instance there, `instances` having
    /// been stamped at it last.
    pub(super) fn collect_instances(
        &self,
        points: &mut Vec<PointNoise>,
        instances: &Instances,
        circuit: &CircuitData,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "veriloga")]
        if !instances.is_empty() {
            let rates = instances.rates();
            let read = instances
                .noise(circuit, solution)?
                .iter()
                .map(|process| process_noise(process, &rates))
                .collect::<Result<Vec<_>, _>>()?;
            self.place(read, points);
        }
        #[cfg(not(feature = "veriloga"))]
        let _ = (points, instances, circuit, solution);
        Ok(())
    }

    /// Put each labelled source of `read` in its place in `points`, which
    /// gains every source the catalog has met.
    fn place(&self, read: Vec<(String, PointNoise)>, points: &mut Vec<PointNoise>) {
        let mut sources = self.sources.borrow_mut();
        let mut slots = self.slots.borrow_mut();
        let mut repeats = std::collections::HashMap::<(&str, usize, usize), usize>::new();
        let mut placed = Vec::with_capacity(read.len());
        for (label, point) in &read {
            let repeat = repeats
                .entry((label.as_str(), point.pos, point.neg))
                .or_default();
            let key = CatalogSource {
                label: label.clone(),
                pos: point.pos,
                neg: point.neg,
                repeat: *repeat,
            };
            *repeat += 1;
            let slot = *slots.entry(key).or_insert_with_key(|key| {
                sources.push(key.clone());
                sources.len() - 1
            });
            placed.push(slot);
        }
        points.extend(sources[points.len()..].iter().map(CatalogSource::silent));
        for (slot, (_, point)) in placed.into_iter().zip(read) {
            points[slot] = point;
        }
    }
}

/// A Verilog-A noise process as a source of the period, with its label.
/// `rates` lists the zero-based unknowns that are the output of a `ddt`.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
fn process_noise(
    process: &CollectedNoiseProcess,
    rates: &[usize],
) -> Result<(String, PointNoise), SimulationError> {
    let (instance, module) = (process.instance.as_str(), process.module.as_str());
    let mut rows: Vec<(usize, Value)> = Vec::with_capacity(2 * process.injections.len());
    let mut differentiated = false;
    for injection in &process.injections {
        let gain = injection.gain.re;
        differentiated |= injection.gain.im != 0.0
            || (gain != 0.0 && rates.iter().any(|rate| rate + 1 == injection.node_pos));
        for (row, gain) in [(injection.node_pos, gain), (injection.node_neg, -gain)] {
            if row == 0 {
                continue;
            }
            match rows.iter_mut().find(|(entered, _)| *entered == row) {
                Some((_, total)) => *total += gain,
                None => rows.push((row, gain)),
            }
        }
    }
    rows.retain(|&(_, gain)| gain != 0.0);
    let silent = process.psd == 0.0 || (rows.is_empty() && !differentiated);
    let kind = match process.spectrum {
        NoiseProcessSpectrum::White => None,
        NoiseProcessSpectrum::Flicker { .. } => Some(NoiseSourceType::Flicker),
        NoiseProcessSpectrum::Table { .. } => Some(NoiseSourceType::Table),
    };
    if let (Some(kind), false) = (kind, silent) {
        return Err(coloured_refusal(noise_kind(kind), instance));
    }
    if differentiated && !silent {
        return Err(refusal(
            EVENT_CARRIER,
            format!(
                "PNOISE cannot include the noise '{}' of '{instance}' in a steady state in which \
                 switches change: Verilog-A module '{module}' puts this white noise inside a \
                 ddt(), and the power of what comes out grows with the square of the frequency, \
                 so the noise folded from every multiple of the switching frequency has no \
                 bound. Filter the noise at a node with capacitance before the ddt(), or add it \
                 outside the ddt(), to run this PNOISE.",
                process.mechanism
            ),
            Some(instance),
        ));
    }
    Ok((
        process.describe(),
        PointNoise {
            density: if silent { 0.0 } else { process.psd },
            rows,
            ..PointNoise::default()
        },
    ))
}

/// The refusal of a device's noise whose density depends on frequency.
fn coloured_refusal(kind: &str, device: &str) -> SimulationError {
    refusal(
        EVENT_CARRIER,
        format!(
            "PNOISE cannot include the {kind} noise of '{device}' in a steady state in which \
             switches change: PNOISE adds only white noise there, whose density is the same at \
             every frequency, and this noise changes with frequency. Set this noise to zero in \
             the model of '{device}' to run this PNOISE."
        ),
        Some(device),
    )
}

/// The analysis's output.
#[derive(Clone, Debug)]
pub(super) enum Observation {
    /// The output at this absolute time, seconds into the period.
    Sample(Value),
    /// The output's sideband `k` of the time-averaged spectrum.
    Sideband(i32),
    /// The time of the output's crossing.
    Timing(Timing),
}

/// A crossing's time: the output's, less a reference crossing's for a delay.
#[derive(Clone, Debug)]
pub(super) struct Timing {
    pub(super) edge: PeriodicNoiseEdge,
    pub(super) reference: Option<TimingReference>,
}

/// The reference crossing of a delay: its unknowns, its edge, and how many
/// periods before the output crossing it is taken.
#[derive(Clone, Debug)]
pub(super) struct TimingReference {
    pub(super) nodes: Probe,
    pub(super) edge: PeriodicNoiseEdge,
    pub(super) periods: u32,
}

/// A voltage probe: a node over a reference, either of which may be ground.
pub(super) type Probe = (Option<usize>, Option<usize>);

/// A crossing resolved on a linearized period.
#[derive(Clone, Copy, Debug)]
struct Crossing {
    /// The step it is in.
    step: usize,
    /// How far into the step, `0..=1`.
    share: Value,
    /// Its absolute time from the start of the period that holds the
    /// boundary.
    time: Value,
    /// The waveform's slope through it.
    slew: Value,
    /// The output jumps across the threshold at the step's switch change.
    jump: bool,
}

/// One backward sweep's forcing at every accepted point, and the output and
/// reference it enters at.
type BackwardSweep<'a> = (&'a [Complex64], (usize, Option<usize>));

/// One noise reading: the offset, what is observed, and the output it is
/// observed at with its reference.
#[derive(Clone)]
pub(super) struct NoiseProbe {
    pub(super) omega: Value,
    pub(super) observation: Observation,
    pub(super) output: (usize, Option<usize>),
}

/// One offset's noise at the output.
pub(super) struct OffsetNoise {
    /// Each source's share, in catalog order.
    pub(super) shares: Vec<Value>,
    /// The output's response to a unit input at the input sideband, when one
    /// is named.
    pub(super) gain: Option<Complex64>,
}

impl OffsetNoise {
    pub(super) fn total(&self) -> Value {
        self.shares.iter().sum()
    }
}

/// The linearized period PNOISE reads.
pub(super) enum NoisePeriod {
    /// The period map's recurrence, which moves each switch's instant with
    /// the noise.
    Timed(Box<ForcedPeriod>),
    /// Theta steps, which hold each switch to the instant the orbit changes
    /// it.
    Held(Box<LinearPeriod>, HeldBecause),
}

impl NoisePeriod {
    pub(super) fn noise(
        &self,
        probes: &[NoiseProbe],
        fundamental: Value,
        input: Option<(i32, &[Value])>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<OffsetNoise>, SimulationError> {
        match self {
            Self::Timed(period) => period.noise(probes, fundamental, input, abort),
            Self::Held(_, held)
                if probes
                    .iter()
                    .any(|probe| matches!(probe.observation, Observation::Timing(_))) =>
            {
                Err(refusal(
                    EVENT_CARRIER,
                    match held {
                        HeldBecause::Unstated => {
                            "PNOISE cannot time a crossing (edge or delay sampling) in this \
                             circuit: in a steady state in which switches change, PNOISE times \
                             crossings only in the native SPICE dialect, with devices that keep \
                             all their state in node voltages and branch currents. Run this \
                             circuit in the native dialect, or sample the output at a phase."
                        }
                        HeldBecause::Unconfirmed => {
                            "PNOISE cannot time a crossing (edge or delay sampling) in this \
                             steady state: it could not confirm how far noise moves the instants \
                             at which the switches change state. Sample the output at a phase, \
                             or measure the timing with a transient analysis that has transient \
                             noise turned on."
                        }
                    }
                    .to_string(),
                    None,
                ))
            }
            Self::Held(period, _) => {
                period.noise(probes, fundamental, input.map(|(m, _)| m), abort)
            }
        }
    }
}

impl ForcedPeriod {
    /// What `observation` reads of `output`, as a functional of the response
    /// to an input whose period-to-period factor is `e^{jωT}`.
    fn observed(
        &self,
        omega: Value,
        fundamental: Value,
        observation: &Observation,
        output: (usize, Option<usize>),
    ) -> Result<Functional, SimulationError> {
        Ok(match observation {
            Observation::Sideband(k) => {
                self.sideband(omega + Value::from(*k) * fundamental, output)
            }
            Observation::Timing(timing) => {
                let mut functional = Functional::empty(self);
                let output = (Some(output.0), output.1);
                let crossing = self.crossing(output, &timing.edge)?;
                // The period that holds the boundary may hold the crossing
                // in its next period, one rotation on.
                let rotation = Complex64::from_polar(1.0, omega * self.period());
                let lap = |crossing: &Crossing| {
                    if crossing.time >= self.period() {
                        rotation.inv()
                    } else {
                        Complex64::new(1.0, 0.0)
                    }
                };
                let mut scale = lap(&crossing);
                if let Some(reference) = &timing.reference {
                    let earlier = self.crossing(reference.nodes, &reference.edge)?;
                    let laps = rotation.powu(reference.periods);
                    scale *= laps;
                    self.time_crossing(&earlier, reference.nodes, -lap(&earlier), &mut functional);
                }
                self.time_crossing(&crossing, output, scale, &mut functional);
                functional
            }
            Observation::Sample(time) => {
                let phases = self.phases();
                let points = phases.len();
                let start = phases[0];
                let time = start + (time - start).rem_euclid(self.period());
                let index = phases
                    .partition_point(|phase| *phase <= time)
                    .clamp(1, points - 1);
                let (t0, t1) = (phases[index - 1], phases[index]);
                // The step that leaves a switch's landing holds its end's
                // value, as the read takes it.
                let share = if t1 > t0 && !self.leaves_landing(index - 1) {
                    ((time - t0) / (t1 - t0)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let mut functional = Functional::empty(self);
                functional.add_point(index - 1, output, Complex64::new(1.0 - share, 0.0));
                functional.add_point(index, output, Complex64::new(share, 0.0));
                functional
            }
        })
    }

    /// `probe`'s voltage at every accepted point.
    fn waveform(&self, (positive, negative): Probe) -> Vec<Value> {
        let at = |x: &[Value], node: Option<usize>| node.map_or(0.0, |node| x[node]);
        self.solutions()
            .iter()
            .map(|x| at(x, positive) - at(x, negative))
            .collect()
    }

    /// The `edge`'s crossing of `nodes`' waveform: in the edge's direction,
    /// its occurrence counted from phase zero.
    fn crossing(
        &self,
        nodes: Probe,
        edge: &PeriodicNoiseEdge,
    ) -> Result<Crossing, SimulationError> {
        let waveform = self.waveform(nodes);
        let phases = self.phases();
        let period = self.period();
        let threshold = edge.threshold_volts;
        let mut found = Vec::new();
        for (step, pair) in waveform.windows(2).enumerate() {
            let (before, after) = (pair[0] - threshold, pair[1] - threshold);
            let rising = before < 0.0 && after >= 0.0;
            let falling = before > 0.0 && after <= 0.0;
            let wanted = match edge.direction {
                PeriodicNoiseEdgeDirection::Rising => rising,
                PeriodicNoiseEdgeDirection::Falling => falling,
                PeriodicNoiseEdgeDirection::Either => rising || falling,
            };
            if !wanted {
                continue;
            }
            let (t0, t1) = (phases[step], phases[step + 1]);
            let jump = self.leaves_landing(step);
            // At a switch change the waveform jumps at the instant, which
            // the step's start holds.
            let share = if jump { 0.0 } else { before / (before - after) };
            found.push(Crossing {
                step,
                share,
                time: t0 + share * (t1 - t0),
                slew: (pair[1] - pair[0]) / (t1 - t0),
                jump,
            });
        }
        found.sort_by(|a, b| {
            a.time
                .rem_euclid(period)
                .total_cmp(&b.time.rem_euclid(period))
        });
        let way = match edge.direction {
            PeriodicNoiseEdgeDirection::Rising => "rising",
            PeriodicNoiseEdgeDirection::Falling => "falling",
            PeriodicNoiseEdgeDirection::Either => "in either direction",
        };
        let crossing = found.get(edge.occurrence - 1).copied().ok_or_else(|| {
            SimulationError::Circuit(match found.len() {
                0 => format!(
                    "PNOISE cannot time a crossing of {threshold} V {way}: in the PSS result the \
                     waveform does not cross that level {way}. Choose a threshold the waveform \
                     crosses."
                ),
                1 => format!(
                    "PNOISE cannot time crossing {} of {threshold} V {way}: in the PSS result the \
                     waveform crosses that level {way} once a period. Choose occurrence 1.",
                    edge.occurrence
                ),
                count => format!(
                    "PNOISE cannot time crossing {} of {threshold} V {way}: in the PSS result the \
                     waveform crosses that level {way} {count} times a period. Choose an \
                     occurrence from 1 to {count}.",
                    edge.occurrence
                ),
            })
        })?;
        let slew = crossing.slew.abs();
        if !slew.is_finite() || slew == 0.0 || slew < edge.minimum_slew_volts_per_second {
            let at = seconds(crossing.time.rem_euclid(period));
            return Err(SimulationError::Circuit(
                if slew.is_finite() && slew > 0.0 {
                    format!(
                        "PNOISE cannot time the crossing of {threshold} V at {at} into the \
                         period: the waveform crosses it at {}, slower than the minimum slew \
                         of {}. Choose a threshold the waveform crosses faster, or lower the \
                         minimum slew.",
                        volts_per_second(slew),
                        volts_per_second(edge.minimum_slew_volts_per_second)
                    )
                } else {
                    format!(
                        "PNOISE cannot time the crossing of {threshold} V at {at} into the \
                         period: the waveform is flat there, so the crossing has no definite \
                         time. Choose a threshold the waveform crosses with a slope."
                    )
                },
            ));
        }
        Ok(crossing)
    }

    /// Add `scale` times the crossing's time to `functional`: the switch
    /// change's `δτ` where the waveform jumps across the threshold (the mean
    /// of the step's changes, which share the instant), else `−δv/slew` at
    /// the crossing.
    fn time_crossing(
        &self,
        crossing: &Crossing,
        (positive, negative): Probe,
        scale: Complex64,
        functional: &mut Functional,
    ) {
        if crossing.jump {
            functional.delays[crossing.step] += scale;
        } else {
            let weight = -scale / crossing.slew;
            for (point, share) in [
                (crossing.step, 1.0 - crossing.share),
                (crossing.step + 1, crossing.share),
            ] {
                let entries = &mut functional.points[point];
                entries.extend(positive.map(|node| (node, weight * share)));
                entries.extend(negative.map(|node| (node, -weight * share)));
            }
        }
    }

    /// The crossing a timing observation reads on this period, as the
    /// result reports it.
    fn timing_evidence(
        &self,
        request: &PeriodicNoiseSampling,
        timing: &Timing,
        output: (usize, Option<usize>),
        node_names: &[String],
        carrier_frequency_hz: Value,
    ) -> Result<PeriodicNoiseSamplingEvidence, SimulationError> {
        let name = |node: Option<usize>| {
            node.map_or_else(|| "0".to_string(), |node| node_names[node].clone())
        };
        let point = |nodes: Probe,
                     edge: &PeriodicNoiseEdge|
         -> Result<PeriodicNoiseSamplePoint, SimulationError> {
            let crossing = self.crossing(nodes, edge)?;
            let phase = (crossing.time / self.period() * 360.0).rem_euclid(360.0);
            Ok(PeriodicNoiseSamplePoint {
                node: name(nodes.0),
                reference: nodes.1.map(|reference| node_names[reference].clone()),
                phase_degrees: if phase >= 360.0 { 0.0 } else { phase },
                voltage: edge.threshold_volts,
                slew_volts_per_second: crossing.slew,
            })
        };
        let output_point = point((Some(output.0), output.1), &timing.edge)?;
        let (reference, nominal_delay_seconds) = match &timing.reference {
            Some(reference) => {
                let earlier = point(reference.nodes, &reference.edge)?;
                let delay = (Value::from(reference.periods)
                    + (output_point.phase_degrees - earlier.phase_degrees) / 360.0)
                    / carrier_frequency_hz;
                if delay < 0.0 || !delay.is_finite() {
                    return Err(SimulationError::Circuit(
                        "PNOISE cannot measure the delay: the output's crossing comes before the \
                         reference's crossing. Increase the number of periods the delay spans."
                            .to_string(),
                    ));
                }
                (Some(earlier), Some(delay))
            }
            None => (None, None),
        };
        let evidence = PeriodicNoiseSamplingEvidence {
            carrier_frequency_hz,
            request: request.clone(),
            output: output_point,
            reference,
            nominal_delay_seconds,
        };
        evidence.validate().map_err(SimulationError::Circuit)?;
        Ok(evidence)
    }

    /// The noise each probe sees, a block of probes at a time, and the input's
    /// gain into it when `input` names the input sideband and the input's
    /// excitation.
    fn noise(
        &self,
        probes: &[NoiseProbe],
        fundamental: Value,
        input: Option<(i32, &[Value])>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<OffsetNoise>, SimulationError> {
        let sources = (0..self.phases().len())
            .map(|point| self.point_noise(point).len())
            .max()
            .unwrap_or(0);
        let mut noises = Vec::with_capacity(probes.len());
        for block in probes.chunks(RESPONSES_PER_BLOCK) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let functionals = block
                .iter()
                .map(|probe| {
                    self.observed(probe.omega, fundamental, &probe.observation, probe.output)
                })
                .collect::<Result<Vec<Functional>, SimulationError>>()?;
            let mut shares = vec![vec![0.0; sources]; block.len()];
            let mut gains = vec![Complex64::new(0.0, 0.0); block.len()];
            self.fold(
                block,
                &functionals,
                fundamental,
                input,
                &mut shares,
                &mut gains,
            )?;
            noises.extend(
                shares
                    .into_iter()
                    .zip(gains)
                    .map(|(shares, gain)| OffsetNoise {
                        shares,
                        gain: input.map(|_| gain),
                    }),
            );
        }
        Ok(noises)
    }

    /// Every source's share of each probe in `block`, whose functionals are
    /// `functionals`, added to `shares`, and the input's gain into it to
    /// `gains` when `input` names the input sideband and its excitation.
    fn fold(
        &self,
        block: &[NoiseProbe],
        functionals: &[Functional],
        fundamental: Value,
        input: Option<(i32, &[Value])>,
        shares: &mut [Vec<Value>],
        gains: &mut [Complex64],
    ) -> Result<(), SimulationError> {
        let omegas: Vec<Value> = block.iter().map(|probe| probe.omega).collect();
        let n = self.dimension();
        let phases = self.phases();
        let period = self.period();
        let charges = self.step_charges();
        let steps = charges.len();
        let dynamic: Vec<Vec<bool>> = (0..steps).map(|k| self.dynamic_rows(k)).collect();
        let zero = Complex64::new(0.0, 0.0);
        // `w_j`, the charge point `j`'s value carries at an algebraic row: as
        // the end of the step before it and the start of the step after.
        let weight = |j: usize, row: usize| -> Value {
            let before = (j + steps - 1) % steps;
            let after = j % steps;
            let mut w = 0.0;
            if !dynamic[before][row] {
                w += charges[before];
            }
            if !dynamic[after][row] {
                w += self.carried_rate(after) * charges[after];
            }
            w
        };
        // Step `k`'s part next to point `point`, `time` long: `G` is the
        // step's `d = (g − r)/c` at a row that holds a charge, the point's
        // `a/w` at an algebraic row.
        let add_part = |shares: &mut [Vec<Value>],
                        k: usize,
                        point: usize,
                        time: Value,
                        d: &[Complex64],
                        a: &[Complex64]| {
            if time <= 0.0 {
                return;
            }
            for (request, shares) in shares.iter_mut().enumerate() {
                let range = request * n..(request + 1) * n;
                let (d, a) = (&d[range.clone()], &a[range]);
                let at = |node: usize| {
                    node.checked_sub(1).map_or(zero, |row| {
                        if dynamic[k][row] {
                            d[row]
                        } else {
                            let w = weight(point, row);
                            if w > 0.0 { a[row] / w } else { zero }
                        }
                    })
                };
                for (share, source) in shares.iter_mut().zip(self.point_noise(point)) {
                    if source.density != 0.0 {
                        *share += period * time * source.density * source.reach(at).norm_sqr();
                    }
                }
            }
        };
        // The sweep visits steps from the period's end; step `k`'s start
        // waits for point `k`'s gradient, which the next visit brings.
        let mut later: Option<(usize, Vec<Complex64>)> = None;
        let mut last: Option<Vec<Complex64>> = None;
        let visit = |k: usize, gradients: &[Complex64], rates: &[Complex64]| {
            let h = phases[k + 1] - phases[k];
            let start = self.start_share(k);
            let c = charges[k];
            let d: Vec<Complex64> = gradients
                .iter()
                .zip(rates)
                .map(|(g, r)| if c > 0.0 { (g - r) / c } else { zero })
                .collect();
            add_part(shares, k, k + 1, (1.0 - start) * h, &d, gradients);
            match later.take() {
                Some((next, d_next)) => {
                    let h_next = phases[next + 1] - phases[next];
                    let start_next = self.start_share(next);
                    add_part(shares, next, next, start_next * h_next, &d_next, gradients);
                }
                None => last = Some(gradients.to_vec()),
            }
            later = Some((k, d));
            if let Some((m, excitation)) = input {
                for (request, probe) in block.iter().enumerate() {
                    let gradient = &gradients[request * n..(request + 1) * n];
                    let frequency = probe.omega + Value::from(m) * fundamental;
                    let u = Complex64::from_polar(1.0, frequency * phases[k + 1]);
                    for (&entry, &value) in excitation.iter().zip(gradient) {
                        if entry != 0.0 {
                            gains[request] += value * entry * u;
                        }
                    }
                }
            }
        };
        self.transpose(&omegas, functionals, singular_refusal, visit)?;
        // Point 0 is the period's end a period earlier: `g_0 = e^{jωT}·g_N`.
        if let (Some((first, d)), Some(end)) = (later, last) {
            let mut a = end;
            for (request, omega) in omegas.iter().enumerate() {
                let rotation = Complex64::from_polar(1.0, omega * period);
                for value in &mut a[request * n..(request + 1) * n] {
                    *value *= rotation;
                }
            }
            let h = phases[first + 1] - phases[first];
            let start = self.start_share(first);
            add_part(shares, first, 0, start * h, &d, &a);
        }
        Ok(())
    }
}

impl LinearPeriod {
    /// The weight `y` puts on every accepted point's output, with the period's
    /// first point folded onto its last as the next period's.
    fn forcing(
        &self,
        omega: Value,
        fundamental: Value,
        observation: &Observation,
    ) -> Vec<Complex64> {
        let points = self.phases.len();
        let rotation = Complex64::from_polar(1.0, omega * self.period);
        let mut weights = vec![Complex64::new(0.0, 0.0); points];
        match observation {
            Observation::Sample(time) => {
                let start = self.phases[0];
                let time = start + (time - start).rem_euclid(self.period);
                let index = self
                    .phases
                    .partition_point(|phase| *phase <= time)
                    .clamp(1, points - 1);
                let (t0, t1) = (self.phases[index - 1], self.phases[index]);
                let share = if t1 > t0 {
                    ((time - t0) / (t1 - t0)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                weights[index - 1] += Complex64::new(1.0 - share, 0.0);
                weights[index] += Complex64::new(share, 0.0);
            }
            // Refused before the theta steps are read.
            Observation::Timing(_) => {}
            Observation::Sideband(k) => {
                let frequency = omega + Value::from(*k) * fundamental;
                for index in 1..points {
                    let (t0, t1) = (self.phases[index - 1], self.phases[index]);
                    let half = 0.5 * (t1 - t0) / self.period;
                    weights[index - 1] += Complex64::from_polar(half, -frequency * t0);
                    weights[index] += Complex64::from_polar(half, -frequency * t1);
                }
            }
        }
        let first = std::mem::replace(&mut weights[0], Complex64::new(0.0, 0.0));
        weights[points - 1] += first / rotation;
        weights
    }

    /// One backward sweep of the transposed recurrence for a block of
    /// requests, each under its own forcing into its own output, from
    /// `closure` (each request's next-period term into the last step, `n`
    /// values apiece, request-major), offering every step's `λₖ` block to
    /// `visit`. Returns each request's `B₀ᵀ·λ₀`. Every request's arithmetic is
    /// the one a sweep of it alone performs, and the block's right-hand
    /// sides share each step's factored solve.
    fn sweep_back(
        &self,
        requests: &[BackwardSweep<'_>],
        closure: Option<Vec<Complex64>>,
        mut visit: impl FnMut(usize, &[Complex64]),
    ) -> Result<Vec<Complex64>, SimulationError> {
        let n = self.n;
        let count = requests.len();
        let zero = Complex64::new(0.0, 0.0);
        let mut next = closure.unwrap_or_else(|| vec![zero; n * count]);
        let mut rhs = vec![0.0; 2 * n * count];
        let mut solved = Vec::with_capacity(2 * n * count);
        let mut lambda = vec![zero; n * count];
        for k in (0..self.steps.len()).rev() {
            for (request, &(forcing, output)) in requests.iter().enumerate() {
                let next = &mut next[request * n..(request + 1) * n];
                let weight = forcing[k + 1];
                next[output.0] += weight;
                if let Some(reference) = output.1 {
                    next[reference] -= weight;
                }
                let (re, im) = rhs[2 * request * n..2 * (request + 1) * n].split_at_mut(n);
                for (row, value) in next.iter().enumerate() {
                    re[row] = value.re;
                    im[row] = value.im;
                }
            }
            self.solve_step(k, &rhs, 2 * count, true, &mut solved)?;
            for (request, values) in lambda.chunks_exact_mut(n).enumerate() {
                let (re, im) = solved[2 * request * n..2 * (request + 1) * n].split_at(n);
                for (value, (re, im)) in values.iter_mut().zip(re.iter().zip(im)) {
                    *value = Complex64::new(*re, *im);
                }
            }
            visit(k, &lambda);
            next.fill(zero);
            self.multiply_block(k, &lambda, &mut next, true);
        }
        Ok(next)
    }

    /// The noise each probe sees, a block of probes at a time, and the input's
    /// gain into it when `input` names the input sideband.
    fn noise(
        &self,
        probes: &[NoiseProbe],
        fundamental: Value,
        input: Option<i32>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<OffsetNoise>, SimulationError> {
        let n = self.n;
        let sources = self.noise.first().map_or(0, Vec::len);
        let mut noises = Vec::with_capacity(probes.len());
        for block in probes.chunks(RESPONSES_PER_BLOCK) {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let forcings: Vec<Vec<Complex64>> = block
                .iter()
                .map(|probe| self.forcing(probe.omega, fundamental, &probe.observation))
                .collect();
            let requests: Vec<BackwardSweep<'_>> = forcings
                .iter()
                .zip(block)
                .map(|(forcing, probe)| (forcing.as_slice(), probe.output))
                .collect();
            let first = self.sweep_back(&requests, None, |_, _| {})?;
            let mut closure = Vec::with_capacity(first.len());
            for (probe, first) in block.iter().zip(first.chunks_exact(n)) {
                let rotation = Complex64::from_polar(1.0, probe.omega * self.period);
                let solved = self
                    .monodromy
                    .solve(rotation, first.to_vec(), true)
                    .ok_or_else(|| singular_refusal(probe.omega))?;
                closure.extend(solved);
            }
            let mut shares = vec![vec![0.0; sources]; block.len()];
            let mut gains = vec![Complex64::new(0.0, 0.0); block.len()];
            self.sweep_back(&requests, Some(closure), |k, lambdas| {
                let h = self.phases[k + 1] - self.phases[k];
                let end = if self.steps[k].changes.is_empty() {
                    0.5
                } else {
                    1.0
                };
                for (request, probe) in block.iter().enumerate() {
                    let lambda = &lambdas[request * n..(request + 1) * n];
                    let at = |node: usize| {
                        if node == 0 {
                            Complex64::new(0.0, 0.0)
                        } else {
                            lambda[node - 1]
                        }
                    };
                    for (share, (before, after)) in shares[request]
                        .iter_mut()
                        .zip(self.noise[k].iter().zip(&self.noise[k + 1]))
                    {
                        // A source between two nodes keeps them; a Verilog-A
                        // process's gains may change over the step.
                        if before.rows == after.rows {
                            let density = (1.0 - end) * before.density + end * after.density;
                            if density != 0.0 {
                                *share += self.period * after.reach(at).norm_sqr() * density / h;
                            }
                        } else {
                            let power =
                                |source: &PointNoise| source.density * source.reach(at).norm_sqr();
                            *share += self.period
                                * ((1.0 - end) * power(before) + end * power(after))
                                / h;
                        }
                    }
                    if let Some(m) = input {
                        let frequency = probe.omega + Value::from(m) * fundamental;
                        let u0 = Complex64::from_polar(1.0, frequency * self.phases[k]);
                        let u1 = Complex64::from_polar(1.0, frequency * self.phases[k + 1]);
                        let step = &self.steps[k];
                        for (row, &entry) in self.excitation.iter().enumerate() {
                            if entry != 0.0 {
                                let theta = step.theta[row];
                                gains[request] +=
                                    lambda[row] * entry * (u1 * theta + u0 * (1.0 - theta));
                            }
                        }
                    }
                }
            })?;
            noises.extend(
                shares
                    .into_iter()
                    .zip(gains)
                    .map(|(shares, gain)| OffsetNoise {
                        shares,
                        gain: input.map(|_| gain),
                    }),
            );
        }
        Ok(noises)
    }

    /// Refuse an orbit with a switch whose control carries noise where it
    /// changes: its crossing moves with that noise, which the theta steps do
    /// not follow. `held` is why these steps answer.
    fn refuse_moving_switches(
        &self,
        (circuit, held): (&CircuitData, HeldBecause),
        omega: Value,
        fundamental: Value,
        output_noise: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        // Switches on one control that change at one point cross together.
        let mut checked = Vec::new();
        let mut crossings = Vec::new();
        for (index, step) in self.steps.iter().enumerate() {
            for &switch in &step.changes {
                let (name, positive, negative) =
                    if let Some(voltage) = circuit.vswitches.get(switch) {
                        (
                            voltage.name.as_str(),
                            voltage.ctrl_pos,
                            Some(voltage.ctrl_neg),
                        )
                    } else {
                        let current = &circuit.iswitches[switch - circuit.vswitches.len()];
                        let Some(branch) = current.ctrl_branch.filter(|branch| *branch > 0) else {
                            continue;
                        };
                        (current.name.as_str(), branch, None)
                    };
                let control = match (positive, negative) {
                    (0, Some(0) | None) => continue,
                    (0, Some(negative)) => (negative - 1, None),
                    (positive, Some(negative)) if negative > 0 => {
                        (positive - 1, Some(negative - 1))
                    }
                    (positive, _) => (positive - 1, None),
                };
                if checked.contains(&(index, control)) {
                    continue;
                }
                checked.push((index, control));
                crossings.push((name, self.phases[index + 1], control, true));
            }
            for (instance, inputs) in &step.logic {
                let name = circuit
                    .xspice_instances
                    .get(*instance)
                    .map_or("", |instance| instance.name.as_str());
                for &(positive, negative) in inputs {
                    let control = match (positive, negative) {
                        (0, 0) => continue,
                        (0, negative) => (negative - 1, None),
                        (positive, 0) => (positive - 1, None),
                        (positive, negative) => (positive - 1, Some(negative - 1)),
                    };
                    if checked.contains(&(index, control)) {
                        continue;
                    }
                    checked.push((index, control));
                    crossings.push((name, self.phases[index + 1], control, false));
                }
            }
        }
        let probes: Vec<NoiseProbe> = crossings
            .iter()
            .map(|&(_, time, control, _)| NoiseProbe {
                omega,
                observation: Observation::Sample(time),
                output: control,
            })
            .collect();
        let noises = self.noise(&probes, fundamental, None, abort)?;
        for (&(name, time, _, switch), noise) in crossings.iter().zip(&noises) {
            if noise.total() > HELD_CONTROL * output_noise && !switch {
                return Err(refusal(
                    EVENT_CARRIER,
                    format!(
                        "PNOISE cannot follow {name}: noise reaches an input it changes state \
                         on, so the noise moves the instant {name} changes state ({} into the \
                         period){}",
                        seconds(time.rem_euclid(self.period)),
                        match held {
                            HeldBecause::Unstated =>
                                ". PNOISE cannot yet move that instant in this circuit. Measure \
                                 the noise with a transient analysis instead, with transient \
                                 noise turned on.",
                            HeldBecause::Unconfirmed =>
                                ", and PNOISE could not confirm how far it moves. Measure the \
                                 noise with a transient analysis instead, with transient noise \
                                 turned on.",
                        }
                    ),
                    Some(name),
                ));
            }
            if noise.total() > HELD_CONTROL * output_noise {
                return Err(refusal(
                    EVENT_CARRIER,
                    format!(
                        "PNOISE cannot follow switch {name}: noise reaches its control, so the \
                         noise moves the instant the switch changes state ({} into the period){}",
                        seconds(time.rem_euclid(self.period)),
                        match held {
                            HeldBecause::Unstated =>
                                ". PNOISE moves a switch's instants only in the native SPICE \
                                 dialect, with devices that keep all their state in node voltages \
                                 and branch currents. Run this circuit in the native dialect, or \
                                 keep noise away from the switch's control.",
                            HeldBecause::Unconfirmed =>
                                ", and PNOISE could not confirm how far it moves. Measure the \
                                 noise with a transient analysis instead, with transient noise \
                                 turned on.",
                        }
                    ),
                    Some(name),
                ));
            }
        }
        Ok(())
    }
}

impl Engine {
    /// PNOISE around an orbit event shooting solved.
    pub(in crate::engine) fn run_event_pnoise(
        &self,
        netlist: &Netlist,
        request: &PeriodicNoiseRequest<'_>,
        operating_point: &PssOperatingPoint,
        abort: &dyn AbortSignal,
    ) -> Result<PnoiseAnalysisResult, SimulationError> {
        let pss_config = operating_point.config();
        operating_point.authenticate_event_orbit_for_reuse(netlist, &self.config, pss_config)?;
        let orbit_netlist = super::orbit_netlist(netlist);
        let netlist = orbit_netlist.as_ref();
        let PeriodicNoiseRequest {
            sampling,
            offsets,
            output_node,
            output_ref,
            input_source,
            max_sideband: _,
            sidebands,
        } = *request;
        let fundamental_freq = operating_point.analysis().result.frequency;
        let fundamental = TAU * fundamental_freq;
        if offsets.is_empty() {
            return Err(SimulationError::Circuit(
                "pnoise frequency sweep is empty".to_string(),
            ));
        }
        if let Some((index, offset)) = offsets
            .iter()
            .copied()
            .enumerate()
            .find(|(_, offset)| !offset.is_finite() || *offset < 0.0)
        {
            return Err(SimulationError::Circuit(format!(
                "pnoise offset frequencies must be finite and non-negative, got offsets[{index}]={offset}"
            )));
        }
        if let Some(request) = sampling {
            request.validate().map_err(SimulationError::Circuit)?;
            if sidebands.output != 0 {
                return Err(SimulationError::Circuit(format!(
                    "PNOISE cannot sample its output at output sideband {}: a sampled output is \
                     read once a period, which has sideband 0 only. Set the output sideband to \
                     0, or read the output's noise without sampling.",
                    sidebands.output
                )));
            }
            let highest = offsets.iter().copied().fold(0.0, Value::max);
            if crate::analysis::pnoise::offset_exceeds_sampled_band(highest, fundamental_freq) {
                let half = hertz(fundamental_freq * 0.5);
                return Err(SimulationError::Circuit(format!(
                    "PNOISE cannot sample its output at an offset of {}: samples taken once a \
                     period carry offsets up to half the PSS fundamental, {half}. Keep the \
                     offsets at or below {half}.",
                    hertz(highest)
                )));
            }
        }
        let prepared = self.shared_prepared(netlist, operating_point, abort)?;
        if prepared.basis.names() != operating_point.shooting_state_basis() {
            return Err(refusal(
                EVENT_CARRIER,
                "PNOISE cannot use the PSS result: the circuit rebuilt for this PNOISE has \
                 different state variables from the circuit the PSS solved. Run the PSS again, \
                 then this PNOISE."
                    .to_string(),
                None,
            ));
        }
        let circuit = &prepared.image.circuit;
        if let Some(port) = circuit
            .nports
            .iter()
            .find(|port| !matches!(port.noise, crate::device::nport::NPortNoise::Off))
        {
            let name = &port.name;
            let mut reason = format!(
                "PNOISE cannot include the noise of N-port '{name}' in a steady state in which \
                 switches change: the block's noise depends on frequency and is correlated \
                 across its ports, and PNOISE adds only white, independent noise sources there."
            );
            if matches!(port.network, crate::device::nport::Network::Data(_)) {
                reason.push_str(&format!(
                    " Set isnoisy=no on '{name}' to run this PNOISE without the block's noise."
                ));
            }
            return Err(refusal(EVENT_CARRIER, reason, Some(name)));
        }
        #[cfg(feature = "veriloga")]
        if circuit.has_mixed_signal_hosts() {
            Self::ensure_analysis_capability(circuit, crate::engine::CapabilityAnalysis::Pnoise)?;
        }
        let node_names = circuit.node_names_sorted();
        let output = output_selection(
            Some(output_node),
            output_ref,
            netlist,
            &node_names,
            "PNOISE",
        )?
        .ok_or_else(|| SimulationError::Circuit("PNOISE requires an output node".into()))?;
        let observation = match sampling {
            None => Observation::Sideband(sidebands.output),
            Some(PeriodicNoiseSampling::Phase { phase_degrees }) => {
                Observation::Sample(phase_degrees.rem_euclid(360.0) / 360.0 * pss_config.period())
            }
            Some(PeriodicNoiseSampling::Edge { edge }) => Observation::Timing(Timing {
                edge: edge.clone(),
                reference: None,
            }),
            Some(PeriodicNoiseSampling::Delay {
                edge,
                reference_node,
                reference_ref,
                reference_edge,
                periods,
            }) => {
                let resolve = |name: &str| -> Result<Option<usize>, SimulationError> {
                    if netlist.ground_policy().is_ground(name) {
                        return Ok(None);
                    }
                    node_names
                        .iter()
                        .position(|node| node.eq_ignore_ascii_case(name.trim()))
                        .map(Some)
                        .ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "PNOISE cannot find the delay's reference node {}: the circuit \
                                 has no node of that name. Name a node of the circuit as the \
                                 reference.",
                                name.trim()
                            ))
                        })
                };
                let nodes = (
                    resolve(reference_node)?,
                    reference_ref.as_deref().map(resolve).transpose()?.flatten(),
                );
                Observation::Timing(Timing {
                    edge: edge.clone(),
                    reference: Some(TimingReference {
                        nodes,
                        edge: reference_edge.clone(),
                        periods: *periods,
                    }),
                })
            }
        };
        let excitation = match input_source {
            Some(name) => input_excitation(circuit, name, "PNOISE")?,
            None => vec![0.0; circuit.matrix_size()],
        };
        let input_quantity = input_source.map(|name| {
            if circuit
                .voltage_sources
                .names
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(name.trim()))
            {
                NoiseInputQuantity::Voltage
            } else {
                NoiseInputQuantity::Current
            }
        });
        let input = input_source.map(|_| sidebands.input);
        let structure = self.build_matrix(circuit)?;
        let orbit = prepared.orbit(netlist, pss_config, abort);
        let z = operating_point.shooting_state();
        let rebuilt =
            super::shared_rebuilt(operating_point, &orbit, &prepared, AnalysisKind::PNoise)?;
        let start = &rebuilt.start;
        let reltol = prepared.mesh_tolerance.0;
        let catalog = NoiseCatalog::new(self.config.mos_noise_model, self.config.temperature);
        let retained = Some(operating_point.analysis());
        let totals =
            |period: &NoisePeriod, offsets: &[Value]| -> Result<Vec<Value>, SimulationError> {
                let probes: Vec<NoiseProbe> = offsets
                    .iter()
                    .map(|&offset| NoiseProbe {
                        omega: TAU * offset,
                        observation: observation.clone(),
                        output,
                    })
                    .collect();
                Ok(period
                    .noise(&probes, fundamental, None, abort)?
                    .iter()
                    .map(OffsetNoise::total)
                    .collect())
            };
        // The period on `mesh`: the theta steps when it is `held`; else the
        // map's recurrence, which carries the switches' timing, where it is
        // the map's derivative there.
        let period_on = |mesh: &[Value],
                         held: Option<HeldBecause>|
         -> Result<Option<NoisePeriod>, SimulationError> {
            let Some(held) = held else {
                let Some(period) = orbit.forced_period_with_noise(
                    AnalysisKind::PNoise,
                    start,
                    z,
                    mesh,
                    retained,
                    Some(&catalog),
                )?
                else {
                    return Ok(None);
                };
                refuse_unbounded_jitter(&period, &start.circuit, &catalog)?;
                return Ok(Some(NoisePeriod::Timed(Box::new(period))));
            };
            orbit
                .linear_period(
                    AnalysisKind::PNoise,
                    (start, z),
                    mesh,
                    &structure,
                    &excitation,
                    Some(&catalog),
                )
                .map(|period| Some(NoisePeriod::Held(Box::new(period), held)))
        };
        let probes = probe_frequencies(offsets);
        // The noise on the orbit's mesh halved until two agree.
        let highest = offsets.iter().copied().fold(0.0, Value::max)
            + Value::from(sidebands.input.abs().max(sidebands.output.abs())) * fundamental_freq;
        let certified = |held: Option<HeldBecause>| {
            orbit.settle(
                &rebuilt,
                (highest, reltol),
                |mesh| {
                    let Some(period) = period_on(mesh, held)? else {
                        return Ok(None);
                    };
                    let totals = totals(&period, &probes)?;
                    Ok(Some((period, totals)))
                },
                |coarse: &Vec<Value>, fine| {
                    let mut worst = (0.0, probes[0]);
                    for ((&offset, a), b) in probes.iter().zip(coarse).zip(fine) {
                        let (a, b) = (a.sqrt(), b.sqrt());
                        let value = (a - b).abs() / (reltol * b).max(Value::MIN_POSITIVE);
                        if value > worst.0 {
                            worst = (value, offset);
                        }
                    }
                    worst
                },
                |unsettled| {
                    refusal(
                        SMALL_SIGNAL_MESH_UNCERTIFIED,
                        format!(
                            "PNOISE's answer did not settle: with every time step halved {}, the \
                             noise at an offset of {} still changed by {} times its tolerance, \
                             {}. {}, then run the PSS and this PNOISE again.",
                            halvings(unsettled.refinements),
                            hertz(unsettled.worst),
                            three_figures(unsettled.deviation),
                            unsettled.failure.why(),
                            unsettled.failure.remedy()
                        ),
                        None,
                    )
                },
            )
        };
        // The PSS confirmed how the period answers its start. How the edges
        // answer the noise, and the input it is referred to, is the PNOISE's
        // to confirm, or the theta steps', which refuse noise that moves one.
        let confirmed = |period: &NoisePeriod| -> Result<bool, SimulationError> {
            let NoisePeriod::Timed(period) = period else {
                return Ok(true);
            };
            let confirms = |excitation: &[Value]| period.confirmed(&orbit, (start, z), excitation);
            let sources = every_source(period, circuit.matrix_size());
            Ok(confirms(&sources)? && (input.is_none() || confirms(&excitation)?))
        };
        let (fine, fine_totals) = match certified(None)? {
            Some((period, totals)) if confirmed(&period)? => (period, totals),
            _ => {
                let held = orbit.held(AnalysisKind::PNoise, start, z, &rebuilt.mesh)?;
                certified(Some(held))?.expect("the theta steps form on every mesh")
            }
        };
        let first_total = fine_totals[0];
        // Theta steps hold every switch to its instant: noise that moves one
        // is refused there. The first probe is the first offset.
        if let NoisePeriod::Held(period, held) = &fine {
            period.refuse_moving_switches(
                (circuit, *held),
                TAU * offsets[0],
                fundamental,
                first_total,
                abort,
            )?;
        }
        let labels = catalog.labels();
        let mut contributors: Vec<(String, Vec<Value>)> = Vec::new();
        let mut slot_of = Vec::with_capacity(labels.len());
        for label in &labels {
            let slot = match contributors.iter().position(|(name, _)| name == label) {
                Some(slot) => slot,
                None => {
                    contributors.push((label.clone(), Vec::with_capacity(offsets.len())));
                    contributors.len() - 1
                }
            };
            slot_of.push(slot);
        }
        let mut output_noise = Vec::with_capacity(offsets.len());
        let mut input_noise = input.map(|_| Vec::with_capacity(offsets.len()));
        let probes: Vec<NoiseProbe> = offsets
            .iter()
            .map(|&offset| NoiseProbe {
                omega: TAU * offset,
                observation: observation.clone(),
                output,
            })
            .collect();
        let noises = fine.noise(
            &probes,
            fundamental,
            input.map(|m| (m, excitation.as_slice())),
            abort,
        )?;
        for (&offset, noise) in offsets.iter().zip(noises) {
            let total = noise.total();
            if !total.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "PNOISE cannot report the noise at an offset of {}: it came out infinite or \
                     undefined. Check the circuit for a node with no DC path to ground, or a gain \
                     with no bound at that offset.",
                    hertz(offset)
                )));
            }
            let mut merged = vec![0.0; contributors.len()];
            for (&slot, share) in slot_of.iter().zip(&noise.shares) {
                merged[slot] += share;
            }
            for ((_, values), value) in contributors.iter_mut().zip(merged) {
                values.push(value);
            }
            output_noise.push(total);
            if let (Some(values), Some(gain)) = (input_noise.as_mut(), noise.gain) {
                let referred = total / gain.norm_sqr();
                if !referred.is_finite() {
                    return Err(SimulationError::Circuit(format!(
                        "PNOISE cannot refer the noise to the input at an offset of {}: the \
                         input source does not reach the output there. Choose an input source \
                         that drives the output, or leave the input out.",
                        hertz(offset)
                    )));
                }
                values.push(referred);
            }
        }
        let sampling = match (sampling, &observation, &fine) {
            (Some(request), Observation::Sample(time), _) => Some(sample_evidence(
                request,
                operating_point,
                &node_names,
                output,
                *time,
            )?),
            (Some(request), Observation::Timing(timing), NoisePeriod::Timed(period)) => Some(
                period.timing_evidence(request, timing, output, &node_names, fundamental_freq)?,
            ),
            _ => None,
        };
        Ok(PnoiseAnalysisResult {
            sampling,
            input_quantity,
            sidebands,
            frequencies: offsets.to_vec(),
            output_noise,
            contributors,
            input_noise,
            fundamental_freq,
            converged: true,
            integrated_output_noise: None,
            integrated_input_noise: None,
        })
    }
}

/// Every device noise source as one steady current, in the circuit's rows:
/// each at the root of its mean density over the period, so that an edge counts
/// for as much of the answer as it does of the noise, and with a drawn sign, so
/// that no two sources cancel by design. The equation of a Verilog-A operator
/// takes no current from the circuit's sources, so what enters one is left out:
/// how the period answers a change of the operator's output is part of how it
/// answers its start, which the PSS confirmed.
fn every_source(period: &ForcedPeriod, circuit: usize) -> Vec<Value> {
    let phases = period.phases();
    let mut currents = vec![0.0; circuit];
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    for source in 0..period.point_noise(0).len() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let sign = if seed >> 63 == 0 { 1.0 } else { -1.0 };
        let energy: Value = phases
            .windows(2)
            .enumerate()
            .map(|(step, pair)| (pair[1] - pair[0]) * period.point_noise(step + 1)[source].density)
            .sum();
        let current = sign * (energy / period.period()).sqrt();
        let terminals = &period.point_noise(0)[source];
        for (unknown, current) in [(terminals.pos, -current), (terminals.neg, current)] {
            if unknown > 0 {
                currents[unknown - 1] += current;
            }
        }
        // A process's gain into each row, its root mean square with the sign
        // it has on average.
        let mut rows = std::collections::BTreeMap::<usize, (Value, Value)>::new();
        for (step, pair) in phases.windows(2).enumerate() {
            let noise = &period.point_noise(step + 1)[source];
            let energy = (pair[1] - pair[0]) * noise.density;
            for &(row, gain) in noise.rows.iter().filter(|(row, _)| *row <= circuit) {
                let (square, mean) = rows.entry(row).or_default();
                *square += energy * gain * gain;
                *mean += energy * gain;
            }
        }
        for (row, (square, mean)) in rows {
            currents[row - 1] -= sign * (square / period.period()).sqrt().copysign(mean);
        }
    }
    currents
}

/// The sample the orbit holds at the sampling phase, and its slew.
fn sample_evidence(
    request: &PeriodicNoiseSampling,
    operating_point: &PssOperatingPoint,
    node_names: &[String],
    output: (usize, Option<usize>),
    time: Value,
) -> Result<PeriodicNoiseSamplingEvidence, SimulationError> {
    let result = &operating_point.analysis().result;
    let trace = |unknown: usize| -> Result<&[Value], SimulationError> {
        let name = &node_names[unknown];
        result
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .map(|index| result.waveforms[index].values.as_slice())
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "PNOISE cannot sample node {name}: the PSS result does not hold its \
                     waveform. Run the PSS again, then this PNOISE."
                ))
            })
    };
    let index = result
        .time
        .partition_point(|t| *t <= time)
        .clamp(1, result.time.len().saturating_sub(1).max(1));
    let (t0, t1) = (result.time[index - 1], result.time[index]);
    let read = |values: &[Value]| {
        let (v0, v1) = (values[index - 1], values[index]);
        let slope = if t1 > t0 { (v1 - v0) / (t1 - t0) } else { 0.0 };
        (v0 + slope * (time - t0), slope)
    };
    let (mut voltage, mut slew) = read(trace(output.0)?);
    if let Some(reference) = output.1 {
        let (v, s) = read(trace(reference)?);
        voltage -= v;
        slew -= s;
    }
    let evidence = PeriodicNoiseSamplingEvidence {
        carrier_frequency_hz: result.frequency,
        request: request.clone(),
        output: PeriodicNoiseSamplePoint {
            node: node_names[output.0].clone(),
            reference: output.1.map(|reference| node_names[reference].clone()),
            phase_degrees: match request {
                PeriodicNoiseSampling::Phase { phase_degrees } => phase_degrees.rem_euclid(360.0),
                _ => (time / result.period * 360.0).rem_euclid(360.0),
            },
            voltage,
            slew_volts_per_second: slew,
        },
        reference: None,
        nominal_delay_seconds: None,
    };
    evidence.validate().map_err(SimulationError::Circuit)?;
    Ok(evidence)
}
