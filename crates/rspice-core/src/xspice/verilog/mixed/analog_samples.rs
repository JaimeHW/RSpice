//! Normal analog evaluation shared by process reads and matrix assembly.
use super::super::host::{DigitalActiveExchange, DigitalActiveParticipant};
use super::*;
#[cfg(test)]
use rspice_veriloga::canonical_ir::digital::DigitalAnalogProbe;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct PreparedAnalogStamp {
    valid: bool,
    /// Active rounds and records already returned in this open trial.
    /// Mutually exclusive with a reusable matrix candidate.
    preview: Option<(usize, usize)>,
    solution: Vec<(usize, u64)>,
    inputs: Vec<[u64; 2]>,
    matrix: Vec<(usize, usize, f64)>,
    rhs: Vec<(usize, f64)>,
    #[cfg(test)]
    pub(super) evaluations: u64,
}

impl Clone for PreparedAnalogStamp {
    fn clone(&self) -> Self {
        if !self.valid {
            // An accepted or rejected host has no reusable candidate. Its clone
            // need not copy scratch matrix buffers retained for the next trial.
            return Self::default();
        }
        Self {
            valid: true,
            preview: None,
            solution: self.solution.clone(),
            inputs: self.inputs.clone(),
            matrix: self.matrix.clone(),
            rhs: self.rhs.clone(),
            #[cfg(test)]
            evaluations: self.evaluations,
        }
    }
}

impl PreparedAnalogStamp {
    pub(super) fn invalidate(&mut self) {
        self.valid = false;
        self.preview = None;
    }

    fn same_inputs(
        &self,
        analog: &VerilogADevice,
        inputs: &[DiscreteAnalogInput],
        solution: &[f64],
    ) -> bool {
        self.inputs.len() == inputs.len()
            && self
                .solution
                .iter()
                .all(|(node, bits)| node_voltage(solution, *node).to_bits() == *bits)
            && inputs.iter().zip(&self.inputs).all(|(input, bits)| {
                [input.variable, input.validity]
                    .into_iter()
                    .zip(*bits)
                    .all(|(slot, bits)| {
                        analog.discrete_state_value(slot).map(f64::to_bits) == Some(bits)
                    })
            })
    }

    fn remember_inputs(
        &mut self,
        analog: &VerilogADevice,
        inputs: &[DiscreteAnalogInput],
        solution: &[f64],
    ) -> Result<(), MixedSignalError> {
        self.solution.clear();
        self.solution.extend(
            analog_solver_nodes(analog).map(|node| (node, node_voltage(solution, node).to_bits())),
        );
        self.inputs.clear();
        for input in inputs {
            let mut lanes = [0; 2];
            for (slot, bits) in [input.variable, input.validity].into_iter().zip(&mut lanes) {
                *bits = analog
                    .discrete_state_value(slot)
                    .ok_or_else(|| MixedSignalError::InvalidBridge {
                        detail: format!("analog input `{}` lost its state slot", input.name),
                    })?
                    .to_bits();
            }
            self.inputs.push(lanes);
        }
        Ok(())
    }

    pub(super) fn prepare(
        &mut self,
        analog: &mut VerilogADevice,
        inputs: &[DiscreteAnalogInput],
        solution: &[f64],
        classify: AnalogRefusal,
    ) -> Result<(), MixedSignalError> {
        if self.valid && self.same_inputs(analog, inputs, solution) {
            return Ok(());
        }
        self.invalidate();
        self.matrix.clear();
        self.rhs.clear();
        analog
            .try_stamp(
                solution,
                |row, column, value| self.matrix.push((row, column, value)),
                |row, value| self.rhs.push((row, value)),
            )
            .map_err(|error| classify(&error))?;
        self.remember_inputs(analog, inputs, solution)?;
        self.valid = true;
        #[cfg(test)]
        {
            self.evaluations = self.evaluations.saturating_add(1);
        }
        Ok(())
    }

    pub(super) fn stamp(
        &self,
        mut matrix_add: impl FnMut(usize, usize, f64),
        mut rhs_add: impl FnMut(usize, f64),
    ) {
        debug_assert!(self.valid, "only a completed evaluation can be stamped");
        for &(row, column, value) in &self.matrix {
            matrix_add(row, column, value);
        }
        for &(row, value) in &self.rhs {
            rhs_add(row, value);
        }
    }
}

/// The same producer implementation serves local and circuit-linked processes.
pub(super) struct AnalogModelParticipant<'a> {
    pub(super) participant: usize,
    pub(super) instance: &'a str,
    pub(super) analog: &'a mut MixedCell<VerilogADevice>,
    pub(super) inputs: &'a [DiscreteAnalogInput],
    pub(super) probes: &'a [AnalogProbeWiring],
    #[cfg(test)]
    pub(super) event_probes: &'a [DigitalAnalogProbe],
    pub(super) origins: &'a [analog_events::AnalogEventTrial],
    pub(super) prepared: &'a mut PreparedAnalogStamp,
    pub(super) solution: &'a [f64],
    pub(super) signals: Option<&'a [DigitalSignalId]>,
    pub(super) probe_ids: Option<&'a [DigitalAnalogProbeId]>,
    /// The instance's discrete half as its open transient trial began, which
    /// a left-limit input reads; `None` outside one.
    pub(super) left: Option<&'a MixedDigital>,
}

impl AnalogModelParticipant<'_> {
    /// Install the live digital bank. Ordinary numerical reads keep the
    /// trial's left limit and guarded reads use the latched Active rounds.
    fn supply_inputs(
        &mut self,
        exchange: &DigitalActiveExchange<'_>,
    ) -> Result<(), MixedSignalError> {
        let analog = self.analog.make_mut();
        if analog.set_digital_event_rounds(exchange.event_rounds(self.participant)) {
            self.prepared.invalidate();
        }
        for input in self.inputs {
            let signal = self
                .signals
                .map_or(input.signal, |map| map[usize::from(input.signal)]);
            let value = if let Some(left) = self.left.filter(|_| input.reads_left_limit()) {
                read_discrete_value(left, input)
            } else if let Some(edge) = input.edge {
                Some(super::digital_edges::flag(
                    exchange.analog_edge(signal),
                    edge,
                ))
            } else if input.real {
                exchange.read_real_signal(signal)
            } else {
                exchange
                    .read_signal(signal)
                    .and_then(|value| input.four_state_value(value))
            }
            .filter(|value| value.is_finite());
            input.sample(analog, value)?;
        }
        Ok(())
    }

    /// Return the new occurrence groups from this prefix only. The full
    /// evaluation after settlement recomputes from the accepted origin and
    /// verifies its journal against the live subscriber counters.
    pub(super) fn explicit_returns(
        &mut self,
        exchange: &DigitalActiveExchange<'_>,
        returns: &mut VecDeque<Vec<(DigitalSignalId, FourStateValue)>>,
    ) -> Result<(), DigitalRunError> {
        if self.origins.is_empty() {
            return Ok(());
        }
        let result = (|| -> Result<(), MixedSignalError> {
            let prefix = self.prepared.preview.take();
            self.supply_inputs(exchange)?;
            self.prepared.invalidate();
            let analog = self.analog.make_mut();
            let rounds = exchange
                .event_rounds(self.participant)
                .map_or(0, |r| r.len());
            // Each latch appends exactly one round. Every other evaluation
            // and every trial boundary invalidates the prefix.
            let start = if let Some((previous, records)) = prefix
                && previous + 1 == rounds
                && self
                    .prepared
                    .same_inputs(analog, self.inputs, self.solution)
                && analog
                    .try_append_explicit_event(self.solution)
                    .map_err(|e| analog_accepted_error(&e))?
            {
                records
            } else {
                analog
                    .try_explicit_events(self.solution)
                    .map_err(|e| analog_accepted_error(&e))?;
                self.prepared
                    .remember_inputs(analog, self.inputs, self.solution)?;
                0
            };
            // Let the latch append in place. Sampling or stamping after this
            // reads the complete current round list back from the host.
            analog.set_digital_event_rounds(None);
            let occurrences = analog
                .analog_assignment_occurrence_slots(start)
                .map_err(|e| analog_accepted_error(&e))?;
            self.prepared.preview = Some((rounds, start + occurrences.len()));
            let mut last = None;
            for (slot, counter, group) in occurrences {
                let index = analog_events::AnalogEventTrial::index(self.origins, slot)?;
                let origin = &self.origins[index];
                let signal = origin.signal;
                let signal = self.signals.map_or(signal, |map| map[usize::from(signal)]);
                let held = exchange
                    .read_signal(signal)
                    .and_then(FourStateValue::to_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(|| MixedSignalError::InvalidBridge {
                        detail: "analog event counter lost its initialized signal".into(),
                    })?;
                if let Some(value) = origin.explicit_target(counter, held) {
                    if last != Some(group) {
                        returns.push_back(Vec::new());
                        last = Some(group);
                    }
                    #[cfg(test)]
                    super::trace::record(exchange.tick(), || {
                        format!(
                            "Active return {} slot={slot} group={group} occurrence={value}",
                            self.instance
                        )
                    });
                    returns
                        .back_mut()
                        .unwrap()
                        .push((signal, FourStateValue::from_u64(32, u64::from(value))));
                }
            }
            Ok(())
        })();
        result.map_err(|error| DigitalRunError::ExternalExecution {
            detail: format!("analog producer `{}`: {error}", self.instance),
        })
    }

    pub(super) fn sample_into(
        &mut self,
        exchange: &DigitalActiveExchange<'_>,
        requested: &[DigitalAnalogProbeId],
        samples: &mut Vec<(DigitalAnalogProbeId, f64)>,
    ) -> Result<(), DigitalRunError> {
        let probe_ids = self.probe_ids;
        let probe_id = |index: usize| {
            probe_ids.map_or_else(|| DigitalAnalogProbeId::from(index), |map| map[index])
        };
        if !self.probes.iter().enumerate().any(|(index, probe)| {
            matches!(probe, AnalogProbeWiring::Variable { .. })
                && requested.contains(&probe_id(index))
        }) {
            return Ok(());
        }

        let evaluate = self.probes.iter().enumerate().any(|(index, probe)| {
            matches!(
                probe,
                AnalogProbeWiring::Variable {
                    retained: false,
                    ..
                }
            ) && requested.contains(&probe_id(index))
        });
        let result = (|| -> Result<(), MixedSignalError> {
            if evaluate {
                self.supply_inputs(exchange)?;
            }
            let analog = self.analog.make_mut();
            if evaluate {
                self.prepared
                    .prepare(analog, self.inputs, self.solution, analog_accepted_error)?;
            } else {
                // Immutable and event-assigned variables hold their last assignment. At
                // startup that includes declaration/analog initialization, but
                // not numerical equations whose digital drivers may still be
                // waiting for this value to initialize themselves.
                analog
                    .try_initialize_analysis()
                    .map_err(|error| analog_accepted_error(&error))?;
            }
            // The retained assignment roots are published by this evaluation.
            // Do not call observe_variables: it may replay the model body.
            for (index, probe) in self.probes.iter().enumerate() {
                if let AnalogProbeWiring::Variable { name, retained } = probe {
                    if !evaluate && !retained {
                        continue;
                    }
                    let value = analog.variable_after_events(name).ok_or_else(|| {
                        MixedSignalError::InvalidBridge {
                            detail: format!(
                                "analog variable `{name}` has no retained evaluation slot"
                            ),
                        }
                    })?;
                    #[cfg(test)]
                    if requested.contains(&probe_id(index)) {
                        super::trace::record(exchange.tick(), || {
                            format!(
                                "Active subscriber {}.{name}={value} probe={index} source={:?}",
                                self.instance, self.event_probes[index].span
                            )
                        });
                    }
                    samples.push((probe_id(index), value));
                }
            }
            Ok(())
        })();
        result.map_err(|error| DigitalRunError::ExternalExecution {
            detail: format!("analog producer `{}`: {error}", self.instance),
        })
    }
}

impl DigitalActiveParticipant for AnalogModelParticipant<'_> {
    /// Its Active wave does nothing, and what it samples is the candidate's
    /// fixed solution read through the host's own state.
    fn holds_hidden_step_state(&self) -> bool {
        false
    }

    fn settle_active(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<bool, DigitalRunError> {
        exchange.require_standalone_execution()?;
        Ok(false)
    }
    fn return_explicit_events(
        &mut self,
        exchange: &DigitalActiveExchange<'_>,
        triggered: &[usize],
        returns: &mut VecDeque<Vec<(DigitalSignalId, FourStateValue)>>,
    ) -> Result<(), DigitalRunError> {
        debug_assert_eq!(triggered, &[0]);
        self.explicit_returns(exchange, returns)
    }
    fn sample_analog(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<(), DigitalRunError> {
        let requested = exchange.analog_sample_requests();
        let mut samples = Vec::new();
        self.sample_into(exchange, &requested, &mut samples)?;
        exchange.publish_analog_variables(&samples)
    }
}

impl MixedSignalHost {
    pub(super) fn advance_digital_at_candidate(
        &mut self,
        solution: &[f64],
        probes: &[Option<f64>],
        tick: u64,
        start: bool,
    ) -> Result<(), MixedSignalError> {
        if !self.state.digital.is_view() {
            self.with_analog_participant(solution, |digital, producer| {
                digital.sample_analog_probes(probes);
                if start {
                    digital.prepare_start()?;
                }
                digital.advance_to_with(tick, producer)
            })?;
        }
        if start {
            self.trial.as_mut().unwrap().start_digital = false;
        }
        Ok(())
    }

    pub(super) fn with_analog_participant<T>(
        &mut self,
        solution: &[f64],
        run: impl FnOnce(
            &mut DigitalHost,
            &mut AnalogModelParticipant<'_>,
        ) -> Result<T, DigitalRunError>,
    ) -> Result<T, MixedSignalError> {
        #[cfg(test)]
        let plan = Arc::clone(self.state.digital.plan());
        let mut producer = AnalogModelParticipant {
            #[cfg(test)]
            event_probes: &plan.analog_probes,
            origins: self
                .trial
                .as_ref()
                .map_or(&[], |trial| &trial.vectors.analog_events),
            participant: 0,
            instance: &self.instance,
            analog: &mut self.analog,
            inputs: &self.discrete_inputs,
            probes: &self.analog_probes,
            prepared: &mut self.prepared_analog,
            solution,
            signals: None,
            probe_ids: None,
            left: left_limit_image(self.trial.as_ref()),
        };
        let MixedDigital::Owned(digital) = self.state.digital.make_mut() else {
            return Err(MixedSignalError::TrialProtocol {
                detail: "circuit-owned processes require the circuit analog participant".into(),
            });
        };
        run(digital, &mut producer).map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begin(host: &mut MixedSignalHost, time: f64) {
        host.begin_trial(
            time,
            time,
            if time == 0.0 {
                IntegrationCoefficients::inactive()
            } else {
                IntegrationCoefficients::backward_euler(time).unwrap()
            },
            time == 0.0,
            false,
        )
        .unwrap();
    }

    fn sample(host: &mut MixedSignalHost, voltage: f64) -> f64 {
        while host.settle_analog_bridges(&[voltage]).unwrap() {}
        let before_stamp = host.prepared_analog.evaluations;
        let mut conductance = 0.0;
        let mut rhs = 0.0;
        host.stamp(
            &[voltage],
            |row, column, value| {
                assert_eq!((row, column), (0, 0));
                conductance += value;
            },
            |row, value| {
                assert_eq!(row, 0);
                rhs += value;
            },
        )
        .unwrap();
        let transient = host.analog_inputs.time_seconds > 0.0;
        let expected_g = if transient { 0.002 } else { 0.001 };
        let expected_rhs = if transient { 0.00225 } else { 0.0 };
        assert!((conductance - expected_g).abs() < 1e-14, "G={conductance}");
        assert!((rhs - expected_rhs).abs() < 1e-14, "RHS={rhs}");
        assert_eq!(
            host.prepared_analog.evaluations, before_stamp,
            "matrix assembly must reuse the normal producer evaluation"
        );
        let captured = host.state.digital.signal("captured").unwrap();
        host.state.digital.read_real(captured).unwrap()
    }

    #[test]
    fn analog_variable_producer_reuses_stamps_and_discards_rejected_candidates() {
        let source = r#"
`timescale 1ns/1ns
module sampled(p); inout p; electrical p;
integer gain; real measured,captured;
analog begin measured=gain*V(p); I(p)<+V(p)/1000+ddt(1e-12*V(p)); end
initial begin gain=2; captured=measured; #1 gain=3; captured=measured; end
endmodule
"#;
        let mut host =
            MixedSignalHost::compile(source, None, "sampler", &[1], SchedulerLimits::default())
                .unwrap();
        begin(&mut host, 0.0);
        assert_eq!(sample(&mut host, 1.5), 3.0);
        assert_eq!(host.prepared_analog.evaluations, 1);
        host.stamp(&[1.5], |_, _, _| {}, |_, _| {}).unwrap();
        assert_eq!(host.prepared_analog.evaluations, 1);
        host.reject_trial().unwrap();
        assert!(!host.prepared_analog.valid);

        begin(&mut host, 0.0);
        assert_eq!(sample(&mut host, 2.25), 4.5);
        assert_eq!(host.prepared_analog.evaluations, 2);
        host.accept_trial().unwrap();
        let accepted = host.checkpoint().unwrap();
        // `gain` steps to 3 at 1 ns, and `captured` reads `measured` in the
        // same tick: the analog evaluation at the step's own timepoint reads
        // the left limit, 2, as the solution there does.
        begin(&mut host, 1e-9);
        assert_eq!(sample(&mut host, 2.25), 4.5);
        host.reject_trial().unwrap();
        assert!(!host.prepared_analog.valid);
        assert_eq!(
            host.analog.checkpoint_state().unwrap(),
            accepted.analog_checkpoint
        );

        begin(&mut host, 1e-9);
        assert_eq!(sample(&mut host, 4.0), 8.0);
        host.accept_trial().unwrap();
        host.restore(&accepted).unwrap();
        begin(&mut host, 1e-9);
        assert_eq!(sample(&mut host, 2.0), 4.0);
        host.accept_trial().unwrap();

        let accepted_transient = host.checkpoint().unwrap();
        for voltage in [8.0, 3.0] {
            // Unchanged companion coefficients must not leave a rejected ddt
            // candidate live merely because solver-input restoration is a no-op.
            host.begin_trial(
                2e-9,
                1e-9,
                IntegrationCoefficients::backward_euler(1e-9).unwrap(),
                false,
                false,
            )
            .unwrap();
            let mut rhs = 0.0;
            host.stamp(&[voltage], |_, _, _| {}, |_, value| rhs += value)
                .unwrap();
            assert!((rhs - 0.002).abs() < 1e-14);
            host.reject_trial().unwrap();
            assert_eq!(
                host.analog.checkpoint_state().unwrap(),
                accepted_transient.analog_checkpoint
            );
        }
    }

    /// A trial is put back with its charges, and the error of the step is
    /// estimated afterwards, from what the host kept of the trial that solved
    /// it. Any other trial, an acceptance and a restored checkpoint leave
    /// nothing to estimate from, so no attempt reads another one's charges.
    #[test]
    fn a_step_estimate_reads_only_the_charges_of_the_step_solved_last() {
        let source = r#"
`timescale 1ns/1ns
module stored(p); inout p; electrical p;
reg clk; initial clk=0; always #7 clk=~clk;
analog I(p)<+ddt(1e-12*V(p));
endmodule
"#;
        let mut host =
            MixedSignalHost::compile(source, None, "store", &[1], SchedulerLimits::default())
                .unwrap();
        let estimated = |host: &MixedSignalHost| {
            host.solved_step().map(|solved| {
                let mut charges = Vec::new();
                host.analog_device()
                    .visit_dynamic_charges(Some(solved), &mut |charge| {
                        charges.push((charge.current, charge.previous));
                    });
                charges
            })
        };
        let attempt = |host: &mut MixedSignalHost, dt: f64, voltage: f64, solved: bool| {
            let rule = IntegrationCoefficients::backward_euler(dt).unwrap();
            host.begin_trial(1e-9 + dt, dt, rule, false, false).unwrap();
            host.stamp(&[voltage], |_, _, _| {}, |_, _| {}).unwrap();
            if solved {
                host.keep_solved_step();
            }
            host.reject_trial().unwrap();
        };
        for (time, voltage) in [(0.0, 1.0), (1e-9, 2.0)] {
            begin(&mut host, time);
            host.settle_analog_bridges(&[voltage]).unwrap();
            host.stamp(&[voltage], |_, _, _| {}, |_, _| {}).unwrap();
            host.accept_trial().unwrap();
        }
        assert_eq!(estimated(&host), None);
        let accepted = host.checkpoint().unwrap();

        attempt(&mut host, 2e-9, 5.0, true);
        assert_eq!(estimated(&host), Some(vec![(5e-12, 2e-12)]));
        // That step is refused. A shorter one starts with a Newton iterate.
        attempt(&mut host, 1e-9, 4.0, false);
        assert_eq!(estimated(&host), None);
        attempt(&mut host, 1e-9, 3.0, true);
        assert_eq!(estimated(&host), Some(vec![(3e-12, 2e-12)]));

        host.restore(&accepted).unwrap();
        assert_eq!(estimated(&host), None);
    }
}
