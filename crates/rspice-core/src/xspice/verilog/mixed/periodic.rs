//! The mixed participant's part of a periodic boundary. The linked
//! scheduler owns the exact continuation state once for the entire circuit.
//! Per-instance probes only track changes along the accepted trajectory.

use super::*;
use crate::device::veriloga::VerilogADeviceCheckpoint;
use rspice_veriloga::canonical_ir::cfg::CfgValueKind;

impl MixedSignalHost {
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
