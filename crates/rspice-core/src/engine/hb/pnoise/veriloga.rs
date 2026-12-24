//! Verilog-A noise processes sampled on the periodic orbit.
//!
//! A `white_noise` or `flicker_noise` call of a runtime or generated instance
//! is one noise process (see `crate::engine::transient::device_noise::processes`):
//! one unit train reaching the circuit through its injections. Periodic noise
//! evaluates every process at each collocation sample of the carrier, as
//! `.noise` evaluates it at the operating point. A white process's power
//! times its squared gain is the intensity `s(t)` of a cyclostationary
//! current; a flicker process's is the power of the amplitude `u(t)` that
//! modulates one stationary `1/f^ef` process, as the native junction flicker
//! laws are sampled.
//!
//! Folding needs a process to keep the rows it reaches, their proportion and
//! its spectral law over the orbit, and to reach them through gains that are
//! real and the same at every frequency, or proportional to `jω`, as one
//! through a `ddt` is. The rows may be any set of the periodic state's: a
//! contribution whose current a flow probe also reads reaches the probe's row
//! as well, one noise function may feed several branch equations (LRM 2.4
//! section 4.6.4.6), and one that enters the input of an operator with state
//! reaches the equation of that input, so the solve itself takes it through
//! the operator. A process that does not (a noise table, rows that move or
//! change proportion) is refused by instance and mechanism before any folding.

use super::bjt::{NativeNoiseWaveform, sampled_noise_sources};
use super::*;
use crate::engine::UnsupportedCapabilityError;
use crate::engine::transient::device_noise::processes::{
    CollectedNoiseProcess, NoiseOrbitSample, NoisePoint, NoiseProcessKey, NoiseProcessSpectrum,
    collect_noise_processes_on_orbit, has_structural_noise_processes,
};
use rspice_veriloga_runtime::GeneratedPeriodicFrame;
use std::collections::BTreeMap;

#[cfg(feature = "veriloga")]
mod runtime;

/// `process` refused by instance, module and mechanism, for `analysis`
/// (`"pnoise"`, `"qpnoise"` or `"qpsp"`), under the token its structural
/// cyclostationary gaps raise.
fn refused(process: &CollectedNoiseProcess, analysis: &str, reason: &str) -> SimulationError {
    let folding = match analysis {
        "qpnoise" => "quasi-periodic noise",
        "qpsp" => "QPSP noise",
        _ => "periodic noise",
    };
    UnsupportedCapabilityError::new(
        colored_noise_token(analysis),
        format!(
            "{folding} cannot fold Verilog-A noise process '{}' of instance '{}' (module '{}'): \
             {reason}",
            process.mechanism, process.instance, process.module
        ),
    )
    .for_instance(process.instance.clone())
    .for_module(process.module.clone())
    .into()
}

/// The rows one sample of one process reaches: the pair of one-based node
/// rows its unit current flows between, and every further one-based row with
/// its weight relative to that current. A process that reaches one pair of
/// node rows has no further rows; one that reaches any other set has the pair
/// `[0, 0]` and every row among the further ones.
#[derive(Clone, Debug, PartialEq)]
struct ProcessRows {
    nodes: [usize; 2],
    further: Vec<PeriodicNoiseRow>,
}

impl ProcessRows {
    /// Whether these are the rows `waveform` reaches, in its proportion up to
    /// rounding.
    fn reach_as(&self, waveform: &NativeNoiseWaveform) -> bool {
        let same =
            |a: Value, b: Value| (a - b).abs() <= 64.0 * Value::EPSILON * a.abs().max(b.abs());
        self.nodes == waveform.nodes
            && self.further.len() == waveform.further_rows.len()
            && self
                .further
                .iter()
                .zip(&waveform.further_rows)
                .all(|(to, other)| {
                    to.row == other.row
                        && same(to.gain, other.gain)
                        && same(to.charge, other.charge)
                })
    }
}

/// One sample of one process: the rows it reaches, its frequency exponent,
/// and its power times its squared gain; `None` when its injections cancel
/// and it reaches no row at this sample.
///
/// A process's injection vector is the sum of its injections' gains over
/// the rows each enters, and periodic noise needs only that vector: the
/// output noise of a unit train reaching the circuit through `u` is
/// `|yᴴu|²` per sideband for the adjoint `y`, whatever rows `u` reaches. A
/// process that reaches one pair of node rows keeps that pair; any other is
/// scaled to the weight of its first row, which the power carries.
///
/// `process` was evaluated at `frequency` and `shifted` at another one. Only
/// periodic noise folds a gain through a `ddt`, whose `ω` is each sideband's.
fn sampled(
    process: &CollectedNoiseProcess,
    shifted: &CollectedNoiseProcess,
    frequency: Value,
    num_nodes: usize,
    analysis: &str,
) -> Result<Option<(ProcessRows, Option<Value>, ScaledNonnegative)>, SimulationError> {
    let steady = process.injections.len() == shifted.injections.len()
        && process
            .injections
            .iter()
            .zip(&shifted.injections)
            .all(|(injection, other)| injection.gain.im == 0.0 && other.gain == injection.gain);
    let folded = process.affine_gains && analysis == "pnoise";
    if !(steady || folded) {
        return Err(refused(
            process,
            analysis,
            "it reaches the circuit through a gain that varies with frequency",
        ));
    }
    let exponent = match process.spectrum {
        NoiseProcessSpectrum::White => None,
        NoiseProcessSpectrum::Flicker { exponent } => Some(exponent),
        NoiseProcessSpectrum::Table { .. } => {
            return Err(refused(
                process,
                analysis,
                "a noise table has no cyclostationary form",
            ));
        }
    };
    let name = || format!("periodic noise process '{}'", process.describe());
    if steady
        && let [injection] = process.injections.as_slice()
        && injection.node_pos <= num_nodes
        && injection.node_neg <= num_nodes
    {
        let gain = injection.gain.re.abs();
        let power = checked_scaled_positive_product(&[process.psd, gain, gain], &name())?;
        let rows = ProcessRows {
            nodes: [injection.node_pos, injection.node_neg],
            further: Vec::new(),
        };
        return Ok(Some((rows, exponent, power)));
    }
    // The injection vector over one-based rows, ground dropped.
    let omega = std::f64::consts::TAU * frequency;
    let mut weights: Vec<PeriodicNoiseRow> = Vec::with_capacity(2 * process.injections.len());
    for injection in &process.injections {
        let (gain, charge) = (injection.gain.re, injection.gain.im / omega);
        for (row, gain, charge) in [
            (injection.node_pos, gain, charge),
            (injection.node_neg, -gain, -charge),
        ] {
            if row == 0 {
                continue;
            }
            match weights.iter_mut().find(|existing| existing.row == row) {
                Some(existing) => {
                    existing.gain += gain;
                    existing.charge += charge;
                }
                None => weights.push(PeriodicNoiseRow { row, gain, charge }),
            }
        }
    }
    weights.retain(|to| to.gain != 0.0 || to.charge != 0.0);
    weights.sort_unstable_by_key(|to| to.row);
    let (rows, gain) = match weights.as_slice() {
        [] => return Ok(None),
        &[to] if to.row <= num_nodes && to.charge == 0.0 => (
            ProcessRows {
                nodes: [to.row, 0],
                further: Vec::new(),
            },
            to.gain.abs(),
        ),
        &[first, second]
            if second.row <= num_nodes
                && first.gain == -second.gain
                && first.charge == 0.0
                && second.charge == 0.0 =>
        {
            (
                ProcessRows {
                    nodes: [first.row, second.row],
                    further: Vec::new(),
                },
                first.gain.abs(),
            )
        }
        &[first, ..] => {
            let scale = if first.gain != 0.0 {
                first.gain
            } else {
                first.charge
            };
            (
                ProcessRows {
                    nodes: [0, 0],
                    further: weights
                        .iter()
                        .map(|to| PeriodicNoiseRow {
                            row: to.row,
                            gain: to.gain / scale,
                            charge: to.charge / scale,
                        })
                        .collect(),
                },
                scale.abs(),
            )
        }
    };
    let power = checked_scaled_positive_product(&[process.psd, gain, gain], &name())?;
    Ok(Some((rows, exponent, power)))
}

/// Each generated instance as one sample of the orbit holds it, in the
/// circuit's order: harmonic balance's sampled copy of an instance with noise
/// processes (see [`NoiseOrbitSample`]), the periodic state's row of each
/// carried operator site's output, and the frame that supplies those outputs
/// to the instance's noise evaluation. An instance with no carried site has
/// no rows and no frame.
struct GeneratedNoiseSamples {
    #[cfg(feature = "veriloga-builtins-base")]
    instances: Vec<Option<crate::device::veriloga_builtins::BuiltinVerilogAInstance>>,
    rows: Vec<Vec<usize>>,
    outputs: Vec<Value>,
    frames: Vec<Option<GeneratedPeriodicFrame>>,
}

impl GeneratedNoiseSamples {
    fn new(circuit: &CircuitData, solver: &HbSolver) -> Result<Self, SimulationError> {
        // Without generated models nothing is pushed.
        #[cfg_attr(not(feature = "veriloga-builtins-base"), allow(unused_mut))]
        let mut samples = Self {
            #[cfg(feature = "veriloga-builtins-base")]
            instances: Vec::new(),
            rows: Vec::new(),
            outputs: Vec::new(),
            frames: Vec::new(),
        };
        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices().iter() {
            let unsampled = || {
                SimulationError::Circuit(format!(
                    "periodic noise found no periodic sampler for generated Verilog-A instance \
                     '{}'",
                    device.instance_name
                ))
            };
            if !device.has_grouped_noise_processes() {
                samples.instances.push(None);
                samples.rows.push(Vec::new());
                samples.frames.push(None);
                continue;
            }
            samples.instances.push(Some(
                solver
                    .generated_sampled_instance(&device.instance_name)
                    .ok_or_else(unsampled)?
                    .clone(),
            ));
            let sites = device.harmonic_balance_periodic_sites().len();
            if sites == 0 {
                samples.rows.push(Vec::new());
                samples.frames.push(None);
                continue;
            }
            let rows = solver
                .generated_carried_output_rows(&device.instance_name)
                .filter(|rows| rows.len() == sites)
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "periodic noise found no carried operator rows for generated Verilog-A \
                         instance '{}'",
                        device.instance_name
                    ))
                })?;
            samples
                .outputs
                .resize(samples.outputs.len().max(sites), 0.0);
            samples.rows.push(rows);
            samples
                .frames
                .push(Some(GeneratedPeriodicFrame::new(sites)));
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let _ = (circuit, solver);
        Ok(samples)
    }

    /// Supply each frame its sites' outputs at `solution`, one sample.
    fn prepare(&mut self, solution: &[Value]) {
        for (rows, frame) in self.rows.iter().zip(&mut self.frames) {
            let Some(frame) = frame else {
                continue;
            };
            let outputs = &mut self.outputs[..rows.len()];
            for (output, &row) in outputs.iter_mut().zip(rows) {
                *output = solution[row];
            }
            frame.prepare(outputs, &[]);
        }
    }
}

/// Every runtime and generated Verilog-A noise process, sampled over one
/// orbit sample by sample, each tracked as one waveform. A generated model's
/// noise is evaluated on the orbit sampler's own copy of the instance, and
/// either model's at the orbit's value of every operator with state its noise
/// reads, at each sample, as the sampler of the model is. Periodic noise feeds it
/// harmonic balance's or shooting's collocation samples; quasi-periodic
/// noise the points of its lattice of independent tone phases.
pub(in crate::engine::hb) struct VerilogANoiseSampler<'a> {
    circuit: &'a CircuitData,
    analysis: &'static str,
    num_nodes: usize,
    frequency: Value,
    waveforms: BTreeMap<NoiseProcessKey, NativeNoiseWaveform>,
    generated: GeneratedNoiseSamples,
    #[cfg(feature = "veriloga")]
    runtime: runtime::RuntimeNoiseSamples,
}

impl<'a> VerilogANoiseSampler<'a> {
    /// A sampler of `circuit`'s processes over `solver`'s orbit for
    /// `analysis` (`"pnoise"`, `"qpnoise"` or `"qpsp"`), which its refusals
    /// name, whose gains it checks at `frequency` and at 2.5 times it;
    /// `None` when the circuit holds no noise process.
    pub(in crate::engine::hb) fn new(
        circuit: &'a CircuitData,
        solver: &HbSolver,
        frequency: Value,
        analysis: &'static str,
    ) -> Result<Option<Self>, SimulationError> {
        if !has_structural_noise_processes(circuit) {
            return Ok(None);
        }
        Ok(Some(Self {
            circuit,
            analysis,
            num_nodes: circuit.num_nodes(),
            frequency,
            waveforms: BTreeMap::new(),
            generated: GeneratedNoiseSamples::new(circuit, solver)?,
            #[cfg(feature = "veriloga")]
            runtime: runtime::RuntimeNoiseSamples::new(circuit, solver)?,
        }))
    }

    /// Whether [`Self::sample`] can be called: every operator output the
    /// noise reads is known over the orbit. Until then the caller visits the
    /// orbit's samples with [`Self::record_derivatives`] and then calls
    /// [`Self::differentiate`].
    pub(in crate::engine::hb) fn resolved(&self) -> bool {
        #[cfg(feature = "veriloga")]
        return self.runtime.resolved();
        #[cfg(not(feature = "veriloga"))]
        true
    }

    /// Record, at one sample, the input of each `ddt` the noise reads and the
    /// solver does not carry.
    pub(in crate::engine::hb) fn record_derivatives(
        &mut self,
        time: usize,
        count: usize,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "veriloga")]
        self.runtime.record(time, count, solution, self.frequency)?;
        #[cfg(not(feature = "veriloga"))]
        let _ = (time, count, solution);
        Ok(())
    }

    /// Take the recorded inputs' derivatives, `derivative_of` a waveform's
    /// samples being its time derivative's.
    pub(in crate::engine::hb) fn differentiate(
        &mut self,
        derivative_of: impl FnMut(&[Value]) -> Result<Vec<Value>, SimulationError>,
    ) -> Result<(), SimulationError> {
        #[cfg(feature = "veriloga")]
        self.runtime.differentiate(derivative_of)?;
        #[cfg(not(feature = "veriloga"))]
        let _ = derivative_of;
        Ok(())
    }

    /// Sample `time` of `count`, at `solution` over the orbit's unknowns:
    /// every node voltage, then every MNA branch current and carried
    /// operator output.
    pub(in crate::engine::hb) fn sample(
        &mut self,
        time: usize,
        count: usize,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        // A gain the same at two unrelated frequencies, and real, has no
        // reactive part.
        let frequency = self.frequency;
        self.generated.prepare(solution);
        let orbit = NoiseOrbitSample {
            #[cfg(feature = "veriloga")]
            runtime: Some(self.runtime.measure(time, count, solution, frequency)?),
            #[cfg(feature = "veriloga-builtins-base")]
            instances: &self.generated.instances,
            frames: &self.generated.frames,
            point: NoisePoint::Settled,
        };
        let processes = collect_noise_processes_on_orbit(self.circuit, solution, frequency, orbit)?;
        let shifted =
            collect_noise_processes_on_orbit(self.circuit, solution, 2.5 * frequency, orbit)?;
        for process in &processes {
            let Some(other) = shifted.iter().find(|other| other.key() == process.key()) else {
                return Err(refused(
                    process,
                    self.analysis,
                    "it is active at one frequency and not another",
                ));
            };
            let Some((rows, exponent, power)) =
                sampled(process, other, frequency, self.num_nodes, self.analysis)?
            else {
                continue;
            };
            let waveform =
                self.waveforms
                    .entry(process.key())
                    .or_insert_with(|| NativeNoiseWaveform {
                        name: process.describe(),
                        nodes: rows.nodes,
                        further_rows: rows.further.clone(),
                        frequency_exponent: exponent,
                        samples: vec![ScaledNonnegative::ZERO; count],
                    });
            if !rows.reach_as(waveform) {
                return Err(refused(
                    process,
                    self.analysis,
                    "it moves between circuit rows, or changes its proportion across them, over \
                     the orbit",
                ));
            }
            if waveform.frequency_exponent != exponent {
                return Err(refused(
                    process,
                    self.analysis,
                    "its spectral law changes over the orbit",
                ));
            }
            waveform.samples[time] = power;
        }
        Ok(())
    }

    /// Every process's waveform over the orbit, in process order, but those
    /// that reach no row.
    pub(in crate::engine::hb) fn finish(self) -> Vec<NativeNoiseWaveform> {
        self.waveforms
            .into_values()
            .filter(|waveform| {
                waveform.nodes[0] != waveform.nodes[1] || !waveform.further_rows.is_empty()
            })
            .collect()
    }
}

impl Engine {
    /// Every runtime and generated Verilog-A noise process, sampled over the
    /// retained orbit by [`VerilogANoiseSampler`].
    pub(in crate::engine::hb) fn veriloga_periodic_noise_sources(
        circuit: &CircuitData,
        solver: &mut HbSolver,
        state: &HbSolverState,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<PeriodicNoiseSource>, SimulationError> {
        let Some(mut sampler) =
            VerilogANoiseSampler::new(circuit, solver, solver.fundamental_freq(), "pnoise")?
        else {
            return Ok(Vec::new());
        };
        if !sampler.resolved() {
            visit_noise_samples(solver, state, abort, |time, count, solution| {
                sampler.record_derivatives(time, count, solution)
            })?;
            sampler.differentiate(|samples| Ok(solver.differentiate_samples(samples)))?;
        }
        visit_noise_samples(solver, state, abort, |time, count, solution| {
            sampler.sample(time, count, solution)
        })?;
        sampled_noise_sources(solver, sampler.finish(), abort)
    }
}

/// Visit each collocation sample of the retained orbit, `visit`'s own error
/// taking precedence.
fn visit_noise_samples(
    solver: &mut HbSolver,
    state: &HbSolverState,
    abort: &dyn AbortSignal,
    mut visit: impl FnMut(usize, usize, &[Value]) -> Result<(), SimulationError>,
) -> Result<(), SimulationError> {
    let mut failure = None;
    let visited = solver.visit_periodic_samples(state, abort, |time, count, solution| {
        visit(time, count, solution).map_err(|error| {
            let message = error.to_string();
            failure = Some(error);
            crate::analysis::HbError::InvalidCircuit(message)
        })
    });
    if let Some(error) = failure {
        return Err(error);
    }
    visited.map_err(|error| match error {
        crate::analysis::HbError::Aborted => SimulationError::Aborted,
        error => {
            SimulationError::Circuit(format!("Verilog-A periodic-noise sampling failed: {error}"))
        }
    })
}
