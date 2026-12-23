//! Runtime Verilog-A noise measured at each sample of a periodic orbit.
//!
//! A noise power or a gain may read the output of an operator with state. At
//! an operating point that output is a constant (zero for a `ddt`, the
//! initial condition for an `idt`), and over an orbit it is a waveform the
//! measurement has to be handed. The solver holds the outputs it carries as
//! unknowns of its own. A `ddt` that only contributes its charge is not one
//! of them, so its waveform is found here: its input is recorded at every
//! sample and differentiated in the solver's own basis. The solver carries
//! every `ddt` another operator with state reads, so the input of one found
//! here never depends on another found here, and one recording serves.
//!
//! What a process adds to the input of an operator the solver carries drives
//! the equation of that input, and the gains hold the operator's output still.
//! A `ddt` the solver does not carry only contributes its charge, so what a
//! process adds to its input reaches the module's equations through `jω`.

use super::*;
use crate::analysis::harmonic_balance::RuntimeOrbitOutput;
use crate::device::veriloga::VerilogADevice;
use crate::engine::transient::device_noise::processes::{
    RuntimeOrbitNoise, measure_prepared_runtime_device, prepared_runtime_probe,
};
use rspice_veriloga::small_signal::SmallSignalNoise;
use rspice_veriloga::vm::{PeriodicOperatorKind, PeriodicOperatorSite};

/// One `ddt` the noise reads and the solver does not carry, over the orbit.
#[derive(Default)]
struct Derivative {
    /// Its input at each sample, `None` where the module did not evaluate it.
    inputs: Vec<Option<Value>>,
    /// Its output at each sample, empty until every input is recorded.
    outputs: Vec<Value>,
}

/// One noisy runtime instance.
struct Instance {
    name: String,
    module: String,
    /// A copy set up to measure noise, evaluating under a frame of the
    /// carried sites and then the derivatives when there are any.
    probe: VerilogADevice,
    carried: Vec<RuntimeOrbitOutput>,
    /// The one-based row of each carried operator's input.
    operator_rows: std::sync::Arc<[usize]>,
    derivatives: Vec<Derivative>,
}

impl Instance {
    /// Each framed site's output at sample `time` of `count`.
    fn outputs(&self, period: Value, time: usize, count: usize, solution: &[Value]) -> Vec<Value> {
        let instant = time as Value / count as Value * period;
        let carried = self
            .carried
            .iter()
            .map(|site| site.turn_rate.mul_add(instant, solution[site.row]));
        let derivatives = self
            .derivatives
            .iter()
            .map(|derivative| derivative.outputs.get(time).copied().unwrap_or(0.0));
        carried.chain(derivatives).collect()
    }

    /// The instance's noise at one sample, and the input of each derivative
    /// the measurement evaluated.
    fn measure(
        &self,
        period: Value,
        (time, count): (usize, usize),
        solution: &[Value],
        frequency: Value,
    ) -> (
        Result<SmallSignalNoise, SimulationError>,
        Vec<Option<Value>>,
    ) {
        let mut probe = self.probe.clone();
        probe.set_periodic_operator_outputs(&self.outputs(period, time, count, solution), None);
        let noise = measure_prepared_runtime_device(&mut probe, &self.name, solution, frequency);
        let inputs = probe
            .periodic_operator_record()
            .and_then(|record| record.inputs.get(self.carried.len()..))
            .map_or_else(Vec::new, <[_]>::to_vec);
        (noise, inputs)
    }

    /// Why the noise cannot be handed the derivative it reads.
    fn refused(&self, reason: &str) -> SimulationError {
        SimulationError::Circuit(format!(
            "the noise of Verilog-A instance '{}' (module '{}') reads a `ddt` over the periodic \
             orbit, but {reason}",
            self.name, self.module
        ))
    }
}

/// The noisy runtime instances of a circuit, sampled over an orbit.
pub(super) struct RuntimeNoiseSamples {
    period: Value,
    /// In the circuit's order, `None` for an instance without noise.
    instances: Vec<Option<Instance>>,
    /// Each instance's noise at the sample last measured.
    measured: Vec<Option<RuntimeOrbitNoise>>,
    /// Whether every derivative's output is known.
    resolved: bool,
}

impl RuntimeNoiseSamples {
    pub(super) fn new(circuit: &CircuitData, solver: &HbSolver) -> Result<Self, SimulationError> {
        let instances = circuit
            .veriloga_devices()
            .iter()
            .map(|device| {
                device
                    .has_grouped_noise_processes()
                    .then(|| Self::instance(device, solver))
                    .transpose()
            })
            .collect::<Result<Vec<_>, _>>()?;
        let resolved = instances
            .iter()
            .flatten()
            .all(|instance| instance.derivatives.is_empty());
        Ok(Self {
            period: 1.0 / solver.fundamental_freq(),
            instances,
            measured: Vec::new(),
            resolved,
        })
    }

    fn instance(device: &VerilogADevice, solver: &HbSolver) -> Result<Instance, SimulationError> {
        let mut probe = prepared_runtime_probe(device, &device.name)?;
        let read = device.noise_operators();
        let mut carried = Vec::new();
        let mut derivatives = Vec::new();
        if read.iter().any(|site| site.periodic_site().is_some()) {
            carried = solver.runtime_orbit_outputs(&device.name).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "periodic noise found no periodic sampler for Verilog-A instance '{}'",
                    device.name
                ))
            })?;
            derivatives = read
                .iter()
                .filter(|site| site.power || site.gain)
                .filter_map(rspice_veriloga::codegen::NoiseOperatorSite::periodic_site)
                .filter(|site| {
                    site.kind == PeriodicOperatorKind::Derivative
                        && carried.iter().all(|output| output.site != *site)
                })
                .collect::<Vec<PeriodicOperatorSite>>();
            let solved: Vec<_> = carried.iter().map(|output| output.site).collect();
            probe
                .try_install_periodic_noise_frame(&solved, &derivatives)
                .map_err(|error| {
                    SimulationError::Circuit(format!(
                        "Verilog-A device '{}' noise analysis setup failed: {error}",
                        device.name
                    ))
                })?;
        }
        Ok(Instance {
            name: device.name.to_string(),
            module: device.model_name().to_string(),
            probe,
            operator_rows: carried.iter().map(|output| output.input_row + 1).collect(),
            carried,
            derivatives: derivatives.iter().map(|_| Derivative::default()).collect(),
        })
    }

    /// Whether [`Self::measure`] can be asked for a sample: every output the
    /// noise reads is known.
    pub(super) fn resolved(&self) -> bool {
        self.resolved
    }

    /// Record the input of every derivative at one sample.
    ///
    /// The noise is measured for the inputs it evaluates on the way, with every
    /// derivative at zero, and its own value is discarded. A measurement that
    /// fails on those zeros still counts when it reached every input.
    pub(super) fn record(
        &mut self,
        time: usize,
        count: usize,
        solution: &[Value],
        frequency: Value,
    ) -> Result<(), SimulationError> {
        for instance in self.instances.iter_mut().flatten() {
            if instance.derivatives.is_empty() {
                continue;
            }
            let (noise, inputs) = instance.measure(self.period, (time, count), solution, frequency);
            if let Err(error) = noise
                && inputs.iter().any(Option::is_none)
            {
                return Err(error);
            }
            for (derivative, input) in instance.derivatives.iter_mut().zip(inputs) {
                derivative.inputs.resize(count, None);
                derivative.inputs[time] = input;
            }
        }
        Ok(())
    }

    /// Differentiate the inputs [`Self::record`] left at every sample.
    pub(super) fn differentiate(
        &mut self,
        mut derivative_of: impl FnMut(&[Value]) -> Result<Vec<Value>, SimulationError>,
    ) -> Result<(), SimulationError> {
        for instance in self.instances.iter_mut().flatten() {
            for index in 0..instance.derivatives.len() {
                let inputs = &instance.derivatives[index].inputs;
                if inputs.iter().all(Option::is_none) {
                    // Never evaluated, so never read.
                    continue;
                }
                let Some(samples) = inputs.iter().copied().collect::<Option<Vec<_>>>() else {
                    return Err(
                        instance.refused("the module evaluates it at only part of the period")
                    );
                };
                if samples.iter().any(|sample| !sample.is_finite()) {
                    return Err(instance.refused("its input is not finite"));
                }
                instance.derivatives[index].outputs = derivative_of(&samples)?;
            }
        }
        self.resolved = true;
        Ok(())
    }

    /// Measure every instance's noise at one sample. Refuses a derivative
    /// whose input is no longer the one that was differentiated.
    pub(super) fn measure(
        &mut self,
        time: usize,
        count: usize,
        solution: &[Value],
        frequency: Value,
    ) -> Result<&[Option<RuntimeOrbitNoise>], SimulationError> {
        self.measured =
            self.instances
                .iter()
                .map(|instance| {
                    instance
                        .as_ref()
                        .map(|instance| {
                            let (noise, inputs) =
                                instance.measure(self.period, (time, count), solution, frequency);
                            let noise = noise?;
                            if instance.derivatives.iter().zip(&inputs).any(
                                |(derivative, input)| derivative.inputs.get(time) != Some(input),
                            ) {
                                return Err(instance.refused("its input reads another such `ddt`"));
                            }
                            Ok(RuntimeOrbitNoise {
                                noise,
                                operator_rows: instance.operator_rows.clone(),
                            })
                        })
                        .transpose()
                })
                .collect::<Result<_, _>>()?;
        Ok(&self.measured)
    }
}
