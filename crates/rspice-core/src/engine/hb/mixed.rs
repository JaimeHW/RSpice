//! Periodic independent digital forcing. Run the linked scheduler on one
//! accepted trajectory and keep its changes, not the transient's voltages.
//! Two exact boundary images certify the repeating digital state before
//! any sample can enter the harmonic-balance equations.

use super::*;
use crate::analysis::harmonic_balance::HbForcingStep;
use crate::engine::transient::state_capture::AcceptedStep;
use crate::xspice::verilog::MixedSignalHost;
use std::cell::RefCell;

fn refuse(host: &MixedSignalHost, reason: &str) -> SimulationError {
    let instance = host.instance_name();
    let module = host.analog_device().model_name();
    crate::engine::UnsupportedCapabilityError::new(
        "analysis.mixed_signal.discrete_state",
        format!("Harmonic-balance analysis cannot replay mixed Verilog-AMS instance '{instance}' (module '{module}') because {reason}. Run transient analysis instead."),
    ).for_analysis_kind(crate::identity::AnalysisKind::HarmonicBalance)
        .for_instance(instance).for_module(module).into()
}

#[derive(Default)]
struct Forcing {
    conductance: Vec<(usize, usize, Value)>,
    steps: Vec<HbForcingStep>,
}

impl Forcing {
    fn observe(
        &mut self,
        host: &MixedSignalHost,
        phase: f64,
        circuit: Option<&CircuitData>,
    ) -> Result<(), SimulationError> {
        let mut g = Vec::new();
        let mut rhs = Vec::new();
        // Auto-inserted converters belong to the circuit. Sample them
        // once, with the first participant. A private DC probe on their
        // settled inputs yields the right limit even at a digital edge.
        if let Some(circuit) = circuit {
            use crate::xspice::{AnalysisType, EvaluationPhase, XspiceInstance};
            for instance in &circuit.xspice_instances {
                if crate::engine::analysis_capability::mixed_instant_dac(circuit, instance) {
                    let mut held = XspiceInstance::clone(instance);
                    held.evaluate(
                        0.0,
                        0.0,
                        AnalysisType::DcOp,
                        EvaluationPhase::DirectEvaluation,
                    )
                    .map_err(|error| refuse(host, &error.to_string()))?;
                    for (port, connection) in held.connections().iter().enumerate() {
                        if !held.has_analog_vector_contributions(port) {
                            continue;
                        }
                        let crate::xspice::PortConnection::AnalogVector(nodes) = connection else {
                            return Err(refuse(
                                host,
                                "a converter does not drive scalar node voltages",
                            ));
                        };
                        for (lane, &node) in nodes.iter().enumerate() {
                            let Some(row) = node.checked_sub(1) else {
                                continue;
                            };
                            let (conductance, current) =
                                held.analog_vector_contribution_at(port, lane);
                            g.push((row, row, conductance));
                            rhs.push((row, -current, 0.0));
                        }
                    }
                }
            }
        }
        if self.steps.is_empty() {
            self.conductance = g;
        } else if self.conductance != g {
            return Err(refuse(
                host,
                "a high-impedance transition changes the D/A conductance during the period",
            ));
        }
        // A signed-zero change can move atan2 across its branch cut.
        let bits = |(slot, value): (usize, f64)| (slot, value.to_bits());
        if self.steps.last().is_none_or(|step| {
            step.rhs != rhs
                || !step
                    .controls
                    .iter()
                    .copied()
                    .map(bits)
                    .eq(host.settled_digital_inputs().map(bits))
        }) {
            self.steps.push(HbForcingStep {
                phase,
                controls: host.settled_digital_inputs().collect(),
                rhs,
            });
        }
        Ok(())
    }
}

impl Engine {
    pub(super) fn hb_stamp_mixed(
        &self,
        (netlist, circuit): (&Netlist, &CircuitData),
        config: &HbConfig,
        dc_seed: Option<&crate::engine::PeriodicDcOperatingPointSeed>,
        solver: &mut HbSolver,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        let Some(first) = circuit.mixed_signal_hosts.first() else {
            return Ok(());
        };
        let period = config.fundamental_freq.recip();
        if let Some(error) = crate::engine::analysis_capability::mixed_periodic_refusal(
            circuit,
            crate::engine::CapabilityAnalysis::Hb,
            period,
        ) {
            return Err(error.into());
        }
        if config.is_multi_tone() || netlist.options.transient_noise.is_some() {
            return Err(refuse(
                first,
                "the HDL schedule needs one deterministic fundamental",
            ));
        }
        let traces = RefCell::new(
            (0..circuit.mixed_signal_hosts.len())
                .map(|_| Forcing::default())
                .collect::<Vec<_>>(),
        );
        let observer =
            |time: Value, accepted: &CircuitData, _: &[Value], _: Option<AcceptedStep>| {
                if time >= period && time < 2.0 * period {
                    let phase = (time - period) / period;
                    for (index, (trace, host)) in traces
                        .borrow_mut()
                        .iter_mut()
                        .zip(&accepted.mixed_signal_hosts)
                        .enumerate()
                    {
                        trace.observe(host, phase, (index == 0).then_some(accepted))?;
                    }
                }
                Ok(())
            };
        let stop = 2.0 * period;
        let built = self.transient_circuit_from(netlist, circuit.clone(), stop, abort)?;
        let (_, boundaries) = self.run_tran_observed(
            (netlist, Some(Box::new(built))),
            (stop, period / 64.0, None),
            dc_seed,
            &[period, stop],
            &observer,
            abort,
        )?;
        let [start, end] = boundaries.as_slice() else {
            return Err(refuse(
                first,
                "the digital phase boundaries could not be captured",
            ));
        };
        let state = |image: &crate::engine::transient::state_capture::CapturedTransientState| {
            image
                .circuit
                .mixed_periodic_state(image.time)
                .map_err(|reason| refuse(first, &reason))
        };
        if state(start)? != state(end)? {
            return Err(refuse(
                first,
                "the linked scheduler, processes and drivers do not repeat after one period",
            ));
        }
        for (host, trace) in circuit.mixed_signal_hosts.iter().zip(traces.into_inner()) {
            if trace.steps.first().is_none_or(|step| step.phase != 0.0) {
                return Err(refuse(host, "the settled digital boundary is missing"));
            }
            for (i, j, g) in trace.conductance {
                solver.add_conductance(i, j, g);
            }
            solver
                .try_add_forced_veriloga_device(host.analog_device().clone(), trace.steps)
                .map_err(super::hb_kernel_error)?;
        }
        Ok(())
    }
}
