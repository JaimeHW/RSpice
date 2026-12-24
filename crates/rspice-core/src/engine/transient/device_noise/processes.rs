//! The Verilog-A noise processes of a circuit, collected in one place.
//!
//! A *process* is one noise-function call of one instance — `white_noise`,
//! `flicker_noise`, `noise_table` or `noise_table_log` — identified by the
//! compiler's dense `process_id`. It carries one unit train and as many
//! injections as the call's value reaches circuit equations, each with its
//! own complex gain. Correlation follows the call, as LRM 2.4 §4.6.4.6
//! requires: the injections of one process share their train, and two
//! processes are independent even when the module gives them the same name,
//! because a name only groups the contribution report.
//!
//! Three device families carry such processes, and this collector is the
//! single walk over all of them:
//!
//! * runtime-compiled Verilog-A devices whose artifact routes noise through
//!   grouped processes;
//! * build-time generated devices with grouped processes, whose endpoints are
//!   mapped onto circuit rows the same way `.NOISE` maps them;
//! * the analog half of every mixed Verilog-AMS host, which is the same
//!   runtime device and so carries the same processes. Its discrete inputs
//!   are part of the device's own state, so a clone observes them frozen.
//!
//! Runtime devices whose artifact predates grouped processes, and generated
//! devices without them, report scalar sources through the ordinary noise
//! catalog instead, and are not walked here.
//!
//! Every injection is a current between `(node_pos, node_neg)` under the
//! convention `.NOISE` uses, with a potential contribution injected at its
//! branch row; the process's gains already carry the instance multiplicity
//! and the contribution's sign.

use crate::engine::SimulationError;
use crate::{CircuitData, Complex64, Value};

/// Which device family a process was collected from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(in crate::engine) enum NoiseProcessRoute {
    /// A runtime-compiled Verilog-A device.
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    Runtime,
    /// A build-time generated Verilog-A device.
    #[cfg_attr(not(feature = "veriloga-builtins-base"), allow(dead_code))]
    Generated,
    /// The analog half of a mixed Verilog-AMS host.
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    MixedHost,
}

/// The spectral shape of one process's noise function.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(
    not(any(feature = "veriloga", feature = "veriloga-builtins-base")),
    allow(dead_code)
)]
pub(in crate::engine) enum NoiseProcessSpectrum {
    /// `white_noise(pwr)`: the density is `psd` at every frequency.
    White,
    /// `flicker_noise(pwr, ef)`: the density is `psd / f^ef`.
    Flicker { exponent: Value },
    /// `noise_table` / `noise_table_log`: the density is `psd` times the
    /// table interpolated at the frequency and clamped at its ends.
    Table {
        points: Vec<(Value, Value)>,
        log_interp: bool,
    },
}

impl NoiseProcessSpectrum {
    /// The noise-function family, as the stream-seed key spells it.
    pub(in crate::engine) fn kind_label(&self) -> &'static str {
        match self {
            Self::White => "white",
            Self::Flicker { .. } => "flicker",
            Self::Table { .. } => "table",
        }
    }
}

/// One circuit injection of a process.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(
    not(any(feature = "veriloga", feature = "veriloga-builtins-base")),
    allow(dead_code)
)]
pub(in crate::engine) struct NoiseProcessInjection {
    /// One-based solution row the unit current enters; zero is ground.
    pub(in crate::engine) node_pos: usize,
    /// One-based solution row the unit current leaves; zero is ground.
    pub(in crate::engine) node_neg: usize,
    /// Complex gain from the process's unit current to this injection.
    pub(in crate::engine) gain: Complex64,
}

/// One runtime Verilog-A device's noise at a sample of a periodic orbit, and
/// the one-based row of the analysis's own equation of each operator with
/// state the noise frame stops at, in the frame's order.
#[cfg(feature = "veriloga")]
#[derive(Clone, Debug)]
pub(in crate::engine) struct RuntimeOrbitNoise {
    pub(in crate::engine) noise: rspice_veriloga::small_signal::SmallSignalNoise,
    pub(in crate::engine) operator_rows: std::sync::Arc<[usize]>,
}

/// One noise-function call of one instance, evaluated at a bias and a
/// frequency.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(
    not(any(feature = "veriloga", feature = "veriloga-builtins-base")),
    allow(dead_code)
)]
pub(in crate::engine) struct CollectedNoiseProcess {
    /// The deck's name for the instance, as elaborated.
    pub(in crate::engine) instance: String,
    /// The module the instance is built from.
    pub(in crate::engine) module: String,
    pub(in crate::engine) route: NoiseProcessRoute,
    /// The compiler's dense identity of the call within its module.
    pub(in crate::engine) process_id: usize,
    /// The call's label, canonicalized as a persisted mechanism name, or
    /// `NOISE<process_id>` when the call has none.
    pub(in crate::engine) mechanism: String,
    pub(in crate::engine) spectrum: NoiseProcessSpectrum,
    /// The noise function's power argument at this bias: the density for
    /// white noise, the density at 1 Hz for flicker, and the table's scale.
    pub(in crate::engine) psd: Value,
    /// Whether every injection gain is `a + jω·b` by construction, so that a
    /// periodic analysis can take it to any sideband.
    pub(in crate::engine) affine_gains: bool,
    pub(in crate::engine) injections: Vec<NoiseProcessInjection>,
}

/// The identity a process keeps across biases and frequencies.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(in crate::engine) struct NoiseProcessKey {
    pub(in crate::engine) route: NoiseProcessRoute,
    pub(in crate::engine) instance: String,
    pub(in crate::engine) process_id: usize,
}

impl CollectedNoiseProcess {
    pub(in crate::engine) fn key(&self) -> NoiseProcessKey {
        NoiseProcessKey {
            route: self.route,
            instance: self.instance.clone(),
            process_id: self.process_id,
        }
    }

    /// Instance and mechanism, as a diagnostic names the process.
    pub(in crate::engine) fn describe(&self) -> String {
        format!("{}:{}", self.instance, self.mechanism)
    }
}

/// Refuse a runtime Verilog-A module whose noise power or gain reads a `ddt`,
/// an `idt` or an `idtmod`.
///
/// The collector measures a module's noise with each of those at its
/// operating-point value, where a `ddt` is zero and an integral has not
/// started, so the noise would never follow it. A `transition`, a `slew`, an
/// `absdelay`, a `laplace_*` or a `zi_*` filter reads the output it has reached
/// at each accepted point ([`NoisePoint::Accepted`]).
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn refuse_noise_that_reads_held_operators(
    circuit: &CircuitData,
) -> Result<(), SimulationError> {
    let runtime = circuit
        .veriloga_devices()
        .iter()
        .map(|device| (device.name.as_str(), device));
    let mixed = circuit
        .mixed_signal_hosts
        .iter()
        .map(|host| (host.instance_name(), host.analog_device()));
    for (instance, device) in runtime.chain(mixed) {
        let Some(site) = device.noise_operators().iter().find(|site| {
            (site.power || site.gain) && matches!(site.operator.as_str(), "ddt" | "idt" | "idtmod")
        }) else {
            continue;
        };
        let (operator, place) = (&site.operator, if site.power { "power" } else { "gain" });
        return Err(crate::engine::UnsupportedCapabilityError::new(
            "analysis.tran.noise.held_operator",
            format!(
                "transient noise cannot render the noise of instance '{instance}' (module \
                 '{module}'): the {place} of a noise source reads `{operator}`, which transient \
                 noise holds at its operating-point value. Contribute the `{operator}` to an \
                 internal node of the module and read that node's voltage in the noise source \
                 instead.",
                module = device.model_name()
            ),
        )
        .for_analysis_kind(crate::identity::AnalysisKind::Tran)
        .for_instance(instance.to_owned())
        .for_module(device.model_name().to_owned())
        .into());
    }
    Ok(())
}

/// Whether a runtime module's noise can change while every node of the circuit
/// stands still.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn noise_moves_at_fixed_bias(circuit: &CircuitData) -> bool {
    let mixed = circuit.mixed_signal_hosts.iter();
    circuit
        .veriloga_devices()
        .iter()
        .chain(mixed.map(|host| host.analog_device()))
        .any(|device| device.noise_moves_at_fixed_bias())
}

/// Whether the circuit holds any device whose noise this collector walks,
/// active at the present bias or not.
///
/// Structural: no PSD is evaluated, so a process whose activation is off at
/// the operating point still counts. A transient-noise run uses it to keep
/// its sample grid when every process is dormant at `t = 0`.
pub(in crate::engine) fn has_structural_noise_processes(circuit: &CircuitData) -> bool {
    #[cfg(feature = "veriloga")]
    {
        if circuit
            .veriloga_devices()
            .iter()
            .any(|device| device.has_grouped_noise_processes())
        {
            return true;
        }
        if circuit
            .mixed_signal_hosts
            .iter()
            .any(|host| host_carries_processes(host.analog_device()))
        {
            return true;
        }
    }
    #[cfg(feature = "veriloga-builtins-base")]
    if circuit
        .generated_veriloga_devices()
        .iter()
        .any(|device| !device.grouped_noise_process_catalog().is_empty())
    {
        return true;
    }
    #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
    let _ = circuit;
    false
}

/// Where a runtime Verilog-A device's noise is measured, which decides what an
/// operator with history reads there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::engine) enum NoisePoint {
    /// An operating point, where every such operator has settled.
    #[default]
    Settled,
    /// The point a transient last accepted, where each reads the output it has
    /// reached.
    Accepted,
}

/// What a periodic orbit's sampler holds of the circuit's Verilog-A devices,
/// each slice in the circuit's order (empty, or `None` at a device, where it
/// holds nothing of it).
///
/// `runtime` gives the noise of every runtime device, measured at the sample
/// with the orbit's value of each operator with state it reads, a process that
/// enters the input of one injected at that operator's own equation; without
/// it a runtime device is measured at the solution alone. `instances` gives the
/// instance the sampler evaluates, whose analysis's
/// initial step it evaluated and accepted when it was built: a variable the
/// generator proved set only there (VBIC 1.3 keeps its model constants in an
/// `@(initial_step)` block) holds in it the value every sample reads, where
/// the circuit's own instance, which no analysis has stepped, holds none.
/// `frames` gives the frame that supplies the device's carried operator
/// sites' outputs at the sample, for a device that carries any. `point` is
/// where a runtime device is measured when `runtime` does not give its noise.
#[derive(Clone, Copy, Default)]
#[cfg_attr(not(feature = "veriloga-builtins-base"), allow(dead_code))]
pub(in crate::engine) struct NoiseOrbitSample<'a> {
    #[cfg(feature = "veriloga")]
    pub(in crate::engine) runtime: Option<&'a [Option<RuntimeOrbitNoise>]>,
    #[cfg(feature = "veriloga-builtins-base")]
    pub(in crate::engine) instances:
        &'a [Option<crate::device::veriloga_builtins::BuiltinVerilogAInstance>],
    pub(in crate::engine) frames: &'a [Option<rspice_veriloga_runtime::GeneratedPeriodicFrame>],
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    pub(in crate::engine) point: NoisePoint,
}

/// Every active noise process of the circuit at `solution`, with its gains
/// evaluated at `frequency`.
///
/// The order is the circuit's own device order — runtime devices, generated
/// devices, then mixed hosts — and each device lists its processes by
/// `process_id`. Inactive processes, and processes whose power is zero at
/// this bias, are absent; a consumer that tracks a process over time treats
/// an absent process as one that injects nothing.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
pub(in crate::engine) fn collect_noise_processes(
    circuit: &CircuitData,
    solution: &[Value],
    frequency: Value,
) -> Result<Vec<CollectedNoiseProcess>, SimulationError> {
    collect_noise_processes_at(circuit, solution, frequency, NoisePoint::Settled)
}

/// [`collect_noise_processes`] with every runtime device measured at `point`.
pub(in crate::engine) fn collect_noise_processes_at(
    circuit: &CircuitData,
    solution: &[Value],
    frequency: Value,
    point: NoisePoint,
) -> Result<Vec<CollectedNoiseProcess>, SimulationError> {
    let sample = NoiseOrbitSample {
        point,
        ..NoiseOrbitSample::default()
    };
    collect_noise_processes_on_orbit(circuit, solution, frequency, sample)
}

/// [`collect_noise_processes`] at one sample of a periodic orbit, each
/// Verilog-A device evaluated as `orbit` holds it, so a process that depends
/// on a carried operator site, or on a value set at the analysis's initial
/// step, is evaluated at the orbit's value there.
pub(in crate::engine) fn collect_noise_processes_on_orbit(
    circuit: &CircuitData,
    solution: &[Value],
    frequency: Value,
    orbit: NoiseOrbitSample<'_>,
) -> Result<Vec<CollectedNoiseProcess>, SimulationError> {
    let mut processes = Vec::new();
    #[cfg(feature = "veriloga")]
    match orbit.runtime {
        Some(measured) => {
            collect_runtime_orbit_noise(circuit, measured, frequency, &mut processes)?
        }
        None => {
            let devices = circuit.veriloga_devices();
            let measured = devices.noise_models(solution, |device| {
                if !device.has_grouped_noise_processes() {
                    return Ok(None);
                }
                let instance = device.name.as_str();
                measure_runtime_device(device, instance, solution, frequency, orbit.point).map(Some)
            })?;
            for (device, noise) in devices.iter().zip(measured.iter()) {
                let Some(noise) = noise else { continue };
                let (instance, route) = (device.name.as_str(), NoiseProcessRoute::Runtime);
                let noise = (noise, [].as_slice());
                collect_runtime_device(device, instance, route, noise, frequency, &mut processes)?;
            }
        }
    }
    #[cfg(feature = "veriloga-builtins-base")]
    for (index, device) in circuit.generated_veriloga_devices().iter().enumerate() {
        if device.has_grouped_noise_processes() {
            let sampled = orbit
                .instances
                .get(index)
                .and_then(Option::as_ref)
                .unwrap_or(device);
            let frame = orbit.frames.get(index).and_then(Option::as_ref);
            collect_generated_device(circuit, sampled, solution, frequency, frame, &mut processes)?;
        }
    }
    #[cfg(feature = "veriloga")]
    for host in &circuit.mixed_signal_hosts {
        let measured = host.noise_model(solution, |device| {
            if !host_carries_processes(device) {
                return Ok(None);
            }
            let instance = host.instance_name();
            measure_runtime_device(device, instance, solution, frequency, orbit.point).map(Some)
        })?;
        if let Some(Some(noise)) = measured.first() {
            collect_runtime_device(
                host.analog_device(),
                host.instance_name(),
                NoiseProcessRoute::MixedHost,
                (noise, &[]),
                frequency,
                &mut processes,
            )?;
        }
    }
    #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
    let _ = (circuit, solution, frequency, &mut processes);
    #[cfg(not(any(feature = "veriloga", feature = "veriloga-builtins-base")))]
    let _ = orbit;
    Ok(processes)
}

/// Append the noise processes of the circuit's runtime Verilog-A devices, in
/// the circuit's order, as `measured` gives them at one point of a periodic
/// orbit.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn collect_runtime_orbit_noise(
    circuit: &CircuitData,
    measured: &[Option<RuntimeOrbitNoise>],
    frequency: Value,
    processes: &mut Vec<CollectedNoiseProcess>,
) -> Result<(), SimulationError> {
    for (device, noise) in circuit.veriloga_devices().iter().zip(measured) {
        let Some(RuntimeOrbitNoise {
            noise,
            operator_rows,
        }) = noise
        else {
            continue;
        };
        let (instance, route) = (device.name.as_str(), NoiseProcessRoute::Runtime);
        let noise = (noise, &**operator_rows);
        collect_runtime_device(device, instance, route, noise, frequency, processes)?;
    }
    Ok(())
}

/// The noise processes of one built-in Verilog-A model at an accepted point of
/// an orbit whose every state is a charge, at 1 Hz. A model whose noise reads
/// the output of a `ddt` or an `idt` that point does not hold is refused by
/// `refused`.
#[cfg(feature = "veriloga-builtins-base")]
pub(in crate::engine) fn generated_noise_processes(
    circuit: &CircuitData,
    device: &crate::device::veriloga_builtins::BuiltinVerilogAInstance,
    solution: &[Value],
    refused: impl FnOnce(&str) -> SimulationError,
) -> Result<Vec<CollectedNoiseProcess>, SimulationError> {
    let mut processes = Vec::new();
    if !device.has_grouped_noise_processes() {
        return Ok(processes);
    }
    let sites = device.harmonic_balance_periodic_sites().len();
    collect_generated_device(circuit, device, solution, 1.0, None, &mut processes)?;
    if sites > 0 {
        let mut frame = rspice_veriloga_runtime::GeneratedPeriodicFrame::new(sites);
        frame.prepare(&vec![1.0; sites], &[]);
        let mut moved = Vec::new();
        collect_generated_device(circuit, device, solution, 1.0, Some(&frame), &mut moved)?;
        let same = processes.len() == moved.len()
            && processes.iter().zip(&moved).all(|(process, moved)| {
                process.key() == moved.key()
                    && process.psd == moved.psd
                    && process.spectrum == moved.spectrum
                    && process.injections == moved.injections
            });
        if !same {
            return Err(refused(device.instance_name.as_str()));
        }
    }
    Ok(processes)
}

/// A row or column of a [`ShapingDescriptor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::engine) enum ShapingIndex {
    /// The gain row of injection `i`, in the process's injection order.
    Output(usize),
    /// An explicit operator state.
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    State(usize),
    /// The process's unit noise input.
    Input,
}

/// One coefficient `g + s·c` of a shaping descriptor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::engine) struct ShapingEntry {
    pub(in crate::engine) row: ShapingIndex,
    pub(in crate::engine) col: ShapingIndex,
    pub(in crate::engine) g: Value,
    pub(in crate::engine) c: Value,
}

/// How one process's unit input reaches its injections, as a `G + sC`
/// descriptor: `states` explicit operator states, each with its own
/// equation row, and one gain row per injection.
///
/// Reducing the states out gives, at `s = jω`, the injection gains the
/// per-frequency evaluation reports:
///
/// ```text
/// gain_i(s) = M_iu − M_iS · M_SS⁻¹ · M_Su,   M = G + sC
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::engine) struct ShapingDescriptor {
    pub(in crate::engine) states: usize,
    pub(in crate::engine) entries: Vec<ShapingEntry>,
}

/// Why a shaped process has no finite-state realization.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::engine) enum RealizationFailure {
    /// The shaping passes through an unsupported operator.
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    NonRational(&'static str),
    /// The realization could not be evaluated.
    Failed(String),
}

/// The shaping of one process of a runtime instance or mixed host.
#[derive(Clone, Debug)]
pub(in crate::engine) struct ProcessRealization {
    pub(in crate::engine) process_id: usize,
    pub(super) descriptor: super::shaped::ShapedRealization,
    /// `(node_pos, node_neg)` of each injection, in evaluation order.
    pub(in crate::engine) injections: Vec<(usize, usize)>,
}

/// The shaping descriptor of every noise process of one runtime instance or
/// mixed host at `solution`, keyed by `process_id`, with each process's
/// injection endpoints.
///
/// The processes and their injections are those
/// [`collect_noise_processes_at`] reports for the same instance, bias and
/// `point`, in the same order. Generated devices have no descriptor evaluator: their
/// gains are `real + jω·reactive` by construction, which the caller
/// realizes from the gains themselves.
pub(in crate::engine) fn runtime_noise_realizations(
    circuit: &CircuitData,
    solution: &[Value],
    route: NoiseProcessRoute,
    instance: &str,
    point: NoisePoint,
) -> Result<Vec<ProcessRealization>, RealizationFailure> {
    #[cfg(feature = "veriloga")]
    {
        let device = match route {
            NoiseProcessRoute::Runtime => circuit
                .veriloga_devices()
                .iter()
                .find(|device| device.name == instance),
            NoiseProcessRoute::MixedHost => circuit
                .mixed_signal_hosts
                .iter()
                .find(|host| host.instance_name() == instance)
                .map(|host| host.analog_device()),
            NoiseProcessRoute::Generated => None,
        };
        let Some(device) = device else {
            return Err(RealizationFailure::Failed(format!(
                "no runtime Verilog-A instance '{instance}' carries its noise processes"
            )));
        };
        realize_runtime_device(device, instance, solution, point)
    }
    #[cfg(not(feature = "veriloga"))]
    {
        let _ = (circuit, solution, route, point);
        Err(RealizationFailure::Failed(format!(
            "instance '{instance}' needs the Verilog-A runtime to realize its noise shaping"
        )))
    }
}

#[cfg(feature = "veriloga")]
fn realize_runtime_device(
    device: &rspice_veriloga::device::VerilogADevice,
    instance: &str,
    solution: &[Value],
    point: NoisePoint,
) -> Result<Vec<ProcessRealization>, RealizationFailure> {
    use super::shaped::ShapedRealization;
    use rspice_veriloga::vm::{DescriptorIndex, TransientNoiseTransfer, VmError};

    let mut probe = runtime_probe(device, instance, point).map_err(RealizationFailure::Failed)?;
    crate::device::veriloga::record_small_signal();
    let realizations = probe
        .try_transient_noise_process_realizations(solution)
        .map_err(|err| match err {
            VmError::NonRationalOperator(name) => RealizationFailure::NonRational(name),
            other => RealizationFailure::Failed(format!(
                "Verilog-A device '{instance}' noise shaping realization failed: {other}"
            )),
        })?;
    let index = |position: DescriptorIndex| match position {
        DescriptorIndex::Circuit(injection) => ShapingIndex::Output(injection),
        DescriptorIndex::State(state) => ShapingIndex::State(state),
        DescriptorIndex::NoiseInput => ShapingIndex::Input,
    };
    Ok(realizations
        .into_iter()
        .map(|realization| {
            let descriptor = match realization.descriptor {
                TransientNoiseTransfer::History(history) => {
                    ShapedRealization::History(Box::new(history))
                }
                TransientNoiseTransfer::Rational(realization) => {
                    ShapedRealization::Rational(ShapingDescriptor {
                        states: realization.states.len(),
                        entries: realization
                            .entries
                            .iter()
                            .map(|entry| ShapingEntry {
                                row: index(entry.row),
                                col: index(entry.col),
                                g: entry.g,
                                c: entry.c,
                            })
                            .collect(),
                    })
                }
            };
            ProcessRealization {
                process_id: realization.process_id,
                descriptor,
                injections: realization.injections,
            }
        })
        .collect())
}

/// Whether a host's analog device has noise this collector must evaluate.
///
/// The ordinary noise catalog never walks hosts, so a host whose artifact
/// predates grouped processes is evaluated here too: the runtime presents
/// its scalar sources as single-injection processes.
#[cfg(feature = "veriloga")]
fn host_carries_processes(device: &rspice_veriloga::device::VerilogADevice) -> bool {
    device.has_grouped_noise_processes() || !device.uses_grouped_noise_processes()
}

/// Measure a runtime device's noise processes at the operating point
/// `solution`, once for every frequency; `frequency` is the one asked for,
/// which a refusal names.
#[cfg(feature = "veriloga")]
fn measure_runtime_device(
    device: &rspice_veriloga::device::VerilogADevice,
    instance: &str,
    solution: &[Value],
    frequency: Value,
    point: NoisePoint,
) -> Result<rspice_veriloga::small_signal::SmallSignalNoise, SimulationError> {
    let mut probe = runtime_probe(device, instance, point).map_err(SimulationError::Circuit)?;
    measure_prepared_runtime_device(&mut probe, instance, solution, frequency)
}

/// A copy of `device` set up to measure its noise at an operating point.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn prepared_runtime_probe(
    device: &rspice_veriloga::device::VerilogADevice,
    instance: &str,
) -> Result<rspice_veriloga::device::VerilogADevice, SimulationError> {
    runtime_probe(device, instance, NoisePoint::Settled).map_err(SimulationError::Circuit)
}

/// A copy of `device` set up to measure its noise at `point`. The measurement
/// reads the device's operators on the copy alone.
#[cfg(feature = "veriloga")]
fn runtime_probe(
    device: &rspice_veriloga::device::VerilogADevice,
    instance: &str,
    point: NoisePoint,
) -> Result<rspice_veriloga::device::VerilogADevice, String> {
    let mut probe = device.clone();
    match point {
        NoisePoint::Settled => probe.try_prepare_transient_noise_probe(),
        NoisePoint::Accepted => probe.try_prepare_accepted_noise_probe(),
    }
    .map_err(|err| format!("Verilog-A device '{instance}' noise analysis setup failed: {err}"))?;
    Ok(probe)
}

/// [`measure_runtime_device`] on a disposable copy
/// [`prepared_runtime_probe`] set up.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn measure_prepared_runtime_device(
    probe: &mut rspice_veriloga::device::VerilogADevice,
    instance: &str,
    solution: &[Value],
    frequency: Value,
) -> Result<rspice_veriloga::small_signal::SmallSignalNoise, SimulationError> {
    crate::device::veriloga::record_small_signal();
    probe
        .try_small_signal_noise(solution)
        .map_err(|err| coherent_noise_failure(instance, frequency, err))
}

#[cfg(feature = "veriloga")]
fn coherent_noise_failure(
    instance: &str,
    frequency: Value,
    err: rspice_veriloga::vm::VmError,
) -> SimulationError {
    // A module whose noise could not be compiled is named by the refusal
    // itself, which holds at every frequency.
    if let rspice_veriloga::vm::VmError::NoiseNotCompiled { .. } = err {
        return SimulationError::Circuit(err.to_string());
    }
    SimulationError::Circuit(format!(
        "Verilog-A device '{instance}' coherent noise evaluation failed at \
         {frequency:e} Hz: {err}"
    ))
}

/// Append the processes of `noise` at `frequency`; what one adds to the input
/// of an operator is injected at that operator's row of `operator_rows`.
#[cfg(feature = "veriloga")]
fn collect_runtime_device(
    device: &rspice_veriloga::device::VerilogADevice,
    instance: &str,
    route: NoiseProcessRoute,
    (noise, operator_rows): (&rspice_veriloga::small_signal::SmallSignalNoise, &[usize]),
    frequency: Value,
    processes: &mut Vec<CollectedNoiseProcess>,
) -> Result<(), SimulationError> {
    let evaluated = noise
        .processes_at(frequency)
        .map_err(|err| coherent_noise_failure(instance, frequency, err))?;
    if evaluated.is_empty() {
        return Ok(());
    }
    let module = device.model_name().to_string();
    let affine_gains = noise.gains_are_affine();
    for process in evaluated {
        let spectrum = match (process.table, process.exponent) {
            (Some((points, log_interp)), _) => NoiseProcessSpectrum::Table { points, log_interp },
            (None, Some(exponent)) => NoiseProcessSpectrum::Flicker { exponent },
            (None, None) => NoiseProcessSpectrum::White,
        };
        processes.push(CollectedNoiseProcess {
            instance: instance.to_string(),
            module: module.clone(),
            route,
            process_id: process.process_id,
            mechanism: veriloga_noise_mechanism(&process.name),
            spectrum,
            psd: process.psd,
            affine_gains,
            injections: process
                .injections
                .into_iter()
                .map(|injection| NoiseProcessInjection {
                    node_pos: injection.node_pos,
                    node_neg: injection.node_neg,
                    gain: Complex64::new(injection.gain.re, injection.gain.im),
                })
                .chain(process.operator_inputs.into_iter().map(|(site, gain)| {
                    NoiseProcessInjection {
                        node_pos: operator_rows[site],
                        node_neg: 0,
                        gain: Complex64::new(gain, 0.0),
                    }
                }))
                .collect(),
        });
    }
    Ok(())
}

#[cfg(feature = "veriloga-builtins-base")]
fn collect_generated_device(
    circuit: &CircuitData,
    device: &crate::device::veriloga_builtins::BuiltinVerilogAInstance,
    solution: &[Value],
    frequency: Value,
    periodic: Option<&rspice_veriloga_runtime::GeneratedPeriodicFrame>,
    processes: &mut Vec<CollectedNoiseProcess>,
) -> Result<(), SimulationError> {
    let instance = device.instance_name.as_str();
    let evaluated = device
        .evaluate_noise_processes_at_frequency(
            solution,
            circuit.num_nodes(),
            frequency,
            circuit.generated_simulation_parameters,
            periodic,
        )
        .map_err(|err| match err {
            crate::device::veriloga_builtins::BuiltinNoiseEvaluationError::Aborted => {
                SimulationError::Aborted
            }
            err => SimulationError::Circuit(format!(
                "Generated Verilog-A device '{instance}' coherent noise evaluation failed at \
                 {frequency:e} Hz: {err}"
            )),
        })?;
    for process in evaluated
        .into_iter()
        .filter(|process| process.active && !process.injections.is_empty())
    {
        if let Some(mut process) = generated_process(circuit, device, process)? {
            // A gain through an operator the analysis carries may multiply
            // its output by a waveform, which no single frequency describes.
            process.affine_gains = periodic.is_none();
            processes.push(process);
        }
    }
    Ok(())
}

/// Translate one generated process onto circuit rows.
///
/// The same validation and endpoint mapping `.NOISE` applies, so a process
/// reaches the transient and the small-signal analyses on identical rows.
///
/// A negative power is the model's own sign, not a fault: the process
/// contributes nothing (`None`), and the instance warns once for it.
#[cfg(feature = "veriloga-builtins-base")]
fn generated_process(
    circuit: &CircuitData,
    device: &crate::device::veriloga_builtins::BuiltinVerilogAInstance,
    process: crate::device::veriloga_builtins::BuiltinEvaluatedNoiseProcess,
) -> Result<Option<CollectedNoiseProcess>, SimulationError> {
    use crate::device::veriloga_builtins::{GeneratedNoiseInjection, GeneratedNoiseKind};

    let instance = device.instance_name.as_str();
    let descriptor = process.descriptor;
    let mechanism = descriptor.mechanism.to_owned();
    let invalid = |detail: String| {
        SimulationError::Circuit(format!(
            "Generated Verilog-A device '{instance}' coherent noise process '{mechanism}' is \
             invalid: {detail}"
        ))
    };
    if !process.psd.is_finite() {
        return Err(invalid(format!("PSD must be finite, got {}", process.psd)));
    }
    if process.psd < 0.0 {
        if device.first_negative_noise_power(descriptor.mechanism) {
            log::warn!(
                "Verilog-A device '{instance}': noise source '{mechanism}' has a negative power \
                 ({:e}) at the operating point and contributes no noise",
                process.psd
            );
        }
        return Ok(None);
    }
    let spectrum = match descriptor.kind {
        GeneratedNoiseKind::White => {
            if descriptor.table_len != 0
                || process.exponent.is_some()
                || !process.table_operands.is_empty()
            {
                return Err(invalid(
                    "white noise carried flicker or table metadata".to_string(),
                ));
            }
            NoiseProcessSpectrum::White
        }
        GeneratedNoiseKind::Flicker => {
            if descriptor.table_len != 0 || !process.table_operands.is_empty() {
                return Err(invalid("flicker noise carried table metadata".to_string()));
            }
            let exponent = process.exponent.ok_or_else(|| {
                invalid("active flicker noise has no frequency exponent".to_string())
            })?;
            NoiseProcessSpectrum::Flicker { exponent }
        }
        GeneratedNoiseKind::Table => {
            if process.exponent.is_some() {
                return Err(invalid(
                    "table noise carried a flicker exponent".to_string(),
                ));
            }
            if descriptor.table_len == 0
                || !descriptor.table_len.is_multiple_of(2)
                || process.table_operands.len() != descriptor.table_len
            {
                return Err(invalid(format!(
                    "table metadata declares {} operands and evaluated {}",
                    descriptor.table_len,
                    process.table_operands.len()
                )));
            }
            let mut points = Vec::with_capacity(descriptor.table_len / 2);
            for pair in process.table_operands.chunks_exact(2) {
                let (frequency, power) = (pair[0], pair[1]);
                let valid = if !frequency.is_finite() || !power.is_finite() {
                    false
                } else if descriptor.table_log_interp {
                    frequency > 0.0 && power > 0.0
                } else {
                    frequency >= 0.0 && power >= 0.0
                };
                if !valid {
                    return Err(invalid(format!(
                        "table point ({frequency}, {power}) violates {} interpolation \
                         requirements",
                        if descriptor.table_log_interp {
                            "positive log-log"
                        } else {
                            "nonnegative linear"
                        }
                    )));
                }
                points.push((frequency, power));
            }
            points.sort_by(|left, right| left.0.total_cmp(&right.0));
            if let Some(duplicate) = points
                .windows(2)
                .find(|adjacent| adjacent[0].0 == adjacent[1].0)
            {
                return Err(invalid(format!(
                    "table frequency points must be unique; duplicate frequency {}",
                    duplicate[0].0
                )));
            }
            NoiseProcessSpectrum::Table {
                points,
                log_interp: descriptor.table_log_interp,
            }
        }
    };
    let mut injections = Vec::with_capacity(process.injections.len());
    for injection in process.injections {
        let (node_pos, node_neg) = match injection.mapped.injection {
            GeneratedNoiseInjection::Current { node_pos, node_neg } => {
                if node_pos > circuit.num_nodes() || node_neg > circuit.num_nodes() {
                    return Err(invalid(format!(
                        "mapped current endpoints ({node_pos}, {node_neg}) exceed the {} \
                         circuit nodes",
                        circuit.num_nodes()
                    )));
                }
                (node_pos, node_neg)
            }
            GeneratedNoiseInjection::Potential { branch } => {
                if branch == 0 || branch > circuit.num_branches() {
                    return Err(invalid(format!(
                        "mapped potential branch {branch} is outside the {} circuit branches",
                        circuit.num_branches()
                    )));
                }
                (circuit.get_branch_matrix_index(branch), 0)
            }
        };
        let gain = Complex64::new(injection.gain.re, injection.gain.im);
        if !gain.re.is_finite() || !gain.im.is_finite() {
            return Err(invalid(format!(
                "injection gain ({}, {}) is non-finite",
                gain.re, gain.im
            )));
        }
        injections.push(NoiseProcessInjection {
            node_pos,
            node_neg,
            gain,
        });
    }
    Ok(Some(CollectedNoiseProcess {
        instance: instance.to_string(),
        module: device.model_name.to_string(),
        route: NoiseProcessRoute::Generated,
        process_id: descriptor.process_id,
        mechanism,
        spectrum,
        psd: process.psd,
        affine_gains: true,
        injections,
    }))
}

/// The mechanism a runtime Verilog-A noise source reports under: the label
/// the module gave it, as written.
///
/// The label is whatever string literal the module passed to the noise
/// function, so it may carry spaces and punctuation no saved result can be
/// written with; every byte outside the persistable shape becomes `_`. A
/// source the module left unlabeled arrives named after its position
/// (`noise2`). Every route that reports a runtime module's noise (the scalar
/// sources, the grouped processes and their catalog) names it here, so the
/// ranked table, `DNO()` and a transient-noise run agree on the name.
#[cfg(feature = "veriloga")]
pub(in crate::engine) fn veriloga_noise_mechanism(label: &str) -> String {
    let mut mechanism = label
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'#') {
                byte as char
            } else {
                '_'
            }
        })
        .collect::<String>();
    mechanism.truncate(crate::analysis::NOISE_MECHANISM_MAX_BYTES);
    if mechanism.is_empty() {
        mechanism.push_str("noise");
    }
    mechanism
}
