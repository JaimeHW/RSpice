//! The mixed participant's part of a periodic boundary. The linked
//! scheduler owns the exact continuation state once for the entire circuit.
//! Per-instance probes only track changes along the accepted trajectory.

use super::*;
use crate::device::veriloga::VerilogADeviceCheckpoint;
use rspice_veriloga::canonical_ir::cfg::CfgValueKind;

impl MixedSignalHost {
    /// Harmonic balance replays independent schedules, not feedback into the
    /// digital half. The accepted transient supplies no analog state to HB.
    pub(crate) fn hb_blocker(&self) -> Option<&'static str> {
        if !self.state.bridges.adc.is_empty()
            || !self.analog_drivers.is_empty()
            || !self.analog_probes.is_empty()
            || self.discrete_inputs.iter().any(|input| input.analog_sample)
        {
            return Some("its digital drive depends on the analog solution");
        }
        let device = self.analog_device();
        if self
            .discrete_inputs
            .iter()
            .any(|input| input.edge.is_some() || input.event_read)
            || device.variables().enumerate().any(|(slot, (name, _))| {
                !name.starts_with('$')
                    && device.discrete_state_value(slot).is_some()
                    && !self
                        .discrete_inputs
                        .iter()
                        .any(|input| slot == input.variable || slot == input.validity)
            })
            || !device.retained_variables().is_empty()
        {
            return Some("its analog event or retained state needs the event-shooting map");
        }
        let operators = device.analog_operator_inventory();
        if operators.iter().any(|operator| *operator != "ddt")
            || (operators.contains(&"ddt")
                && (device.periodic_derivative_slots().is_none()
                    || !device.periodic_operator_sites().is_empty()))
        {
            return Some(
                "the mixed analog equations must be sampled directly as currents and charges",
            );
        }
        None
    }

    /// Read the settled value and validity lanes, including X and Z. At
    /// time t this is the drive on the interval immediately *after* t.
    pub(crate) fn settled_digital_inputs(&self) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.discrete_inputs.iter().flat_map(|input| {
            let lanes = DiscreteAnalogInput::lanes(read_discrete_value(&self.state.digital, input));
            [(input.variable, lanes[0]), (input.validity, lanes[1])]
        })
    }

    pub(crate) fn periodic_blocker(&self) -> Option<&'static str> {
        let plan = self.digital_plan();
        let device = self.analog_device();
        if !plan.absdelta.is_empty() {
            return Some("absdelta requires an observation history");
        }
        if !plan.delays.paths.is_empty() || !plan.delays.checks.is_empty() {
            return Some("specify timing needs a path or timing-check history");
        }
        if !plan.system_calls.is_empty()
            || device.has_analog_files()
            || device.has_accepted_analog_tasks()
            || device.has_point_analog_tasks()
        {
            return Some("system tasks or file operations cannot be replayed on private orbits");
        }
        // Event and override expressions own separate CFGs. A wait on a
        // time predicate can be silent over both observed periods and then
        // wake on a later one. Inspect every root and nested expression.
        let mut pending: Vec<_> = plan
            .processes
            .iter()
            .map(|process| &process.function)
            .collect();
        pending.extend(plan.routines.iter().map(|routine| &routine.function));
        pending.extend(
            plan.delays
                .expressions
                .iter()
                .map(|expr| &expr.evaluator.function),
        );
        pending.extend(
            plan.overrides
                .iter()
                .filter_map(|site| site.value.as_ref().map(|value| &value.evaluator.function)),
        );
        pending.extend(
            plan.analog_event_expressions
                .iter()
                .map(|event| &event.value.evaluator.function),
        );
        for resolver in &plan.real_resolvers {
            pending.push(&resolver.function);
            pending.extend(resolver.routines.iter().map(|routine| &routine.function));
        }
        while let Some(function) = pending.pop() {
            for value in &function.values {
                match &value.kind {
                    CfgValueKind::DigitalTime { .. } => {
                        return Some(
                            "an absolute time read can distinguish otherwise identical periods",
                        );
                    }
                    CfgValueKind::DigitalExpression { function, .. } => pending.push(function),
                    _ => {}
                }
            }
        }
        if device.analog_operator_inventory().contains(&"$abstime") {
            return Some("an absolute time read can distinguish otherwise identical periods");
        }
        None
    }

    pub(crate) fn periodic_signal_words(&self, mut emit: impl FnMut(&str, u64)) {
        let digital = &self.state.digital;
        for signal in &digital.plan().signals {
            if signal.kind.is_real() {
                if let Some(value) = digital.read_real(signal.id) {
                    emit(&signal.name, value.to_bits());
                }
            } else if let Some(value) = digital.read(signal.id) {
                for (&a, &b) in value.aval().iter().zip(value.bval()) {
                    emit(&signal.name, (u64::from(b) << 32) | u64::from(a));
                }
            }
        }
        for &decision in &self.state.accepted_adc_decisions {
            emit(
                "ADC decision",
                decision.map_or(4, |bit| u64::from(state_code(bit))),
            );
        }
    }

    /// Change continuous coordinates without disturbing the digital image.
    pub(crate) fn apply_periodic_state(
        &mut self,
        state: &VerilogADeviceCheckpoint,
    ) -> Result<(), String> {
        self.require_idle("restore a periodic boundary")
            .map_err(|error| error.to_string())?;
        self.prepared_analog.invalidate();
        let device = self.analog.make_mut();
        device
            .validate_checkpoint_state(state)
            .map_err(|error| error.to_string())?;
        device.apply_validated_checkpoint_state(state);
        Ok(())
    }
}
