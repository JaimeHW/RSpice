//! Operating-point entries for electronic loads.
//!
//! A load runs as a compiled code model, which reports nothing of its own, so
//! its entry is read from its law at the solution: the current it sinks, the
//! voltage across it, the power it takes, its small-signal conductance and
//! what it is doing. A conductance too small to change the current by a
//! tolerance's worth across the load's own voltage is reported as zero: a
//! regulator deep in its current limit keeps a slope of picosiemens that is
//! the tail of its hyperbolic tangent, not a conductance anyone can measure.
use super::*;
use crate::device::electronic_load::LoadRegion;

/// The relative and absolute current tolerances a conductance must move the
/// load's current by to be reported, SPICE's default `RELTOL` and `ABSTOL`.
const CURRENT_RELTOL: Value = 1e-3;
const CURRENT_ABSTOL: Value = 1e-12;

impl CircuitData {
    pub(super) fn add_electronic_load_entries(
        &self,
        report: &mut DeviceOpReport,
        solution: &[Value],
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<(), String> {
        for load in &self.electronic_loads {
            if !wants(&load.name) {
                continue;
            }
            let voltage_at = |node| {
                solution_node_voltage(solution, node).ok_or_else(|| {
                    format!("electronic load '{}': node outside solution", load.name)
                })
            };
            let voltage = voltage_at(load.positive)? - voltage_at(load.negative)?;
            let setpoint = voltage_at(load.setpoint)?;
            let latched = self
                .xspice_instances
                .iter()
                .find(|instance| instance.name == load.name)
                .is_some_and(|instance| instance.state_value(0) >= 0.5);
            let sink = load.law.sink(voltage, setpoint, latched);
            let conductance = if (sink.d_voltage * voltage).abs()
                <= CURRENT_RELTOL * sink.current.abs() + CURRENT_ABSTOL
            {
                0.0
            } else {
                sink.d_voltage
            };
            let region = match load.law.region(voltage, setpoint, latched) {
                LoadRegion::Regulating => OpLabel::REGULATING,
                LoadRegion::BelowKnee => OpLabel::BELOW_KNEE,
                LoadRegion::CurrentLimited => OpLabel::CURRENT_LIMITED,
                LoadRegion::BelowTurnOn => OpLabel::BELOW_TURN_ON,
                LoadRegion::Off => OpLabel::CUTOFF,
            };
            report.entries.push(DeviceOpEntry::new(
                load.name.clone(),
                OpLabel::ELECTRONIC_LOAD,
                Some(region),
                vec![
                    (OpLabel::I, sink.current),
                    (OpLabel::V, voltage),
                    (OpLabel::POWER, sink.current * voltage),
                    (OpLabel::G, conductance),
                ],
            ));
        }
        Ok(())
    }
}
