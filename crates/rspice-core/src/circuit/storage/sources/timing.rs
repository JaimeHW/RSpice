//! Native source step limits. A run resolves the rates once, after it knows
//! the source time basis (including the original one on resume). A limit is
//! a pure function of the accepted clock, with no cursor for a retry to undo.

use super::*;
use crate::netlist::SourceSpec;

impl VoltageSources {
    /// The elapsed duration of a bounded sine, distinct from the absolute clock
    /// at which the phase stops. Subtracting a large delay from that clock need
    /// not recover this duration.
    pub(crate) fn sin_burst_duration(cycles: Option<Value>, frequency: Value) -> Option<Value> {
        cycles
            .filter(|cycles| *cycles > 0.0)
            .filter(|_| frequency.is_finite() && frequency > 0.0)
            .map(|cycles| cycles / frequency)
    }
}

/// The chord error, relative to amplitude, at the peaks of a sine. This
/// resolves a 100 kHz source every 0.247 us, independent of TSTEP.
const SINE_CHORD_TOLERANCE: Value = 3e-3;

#[derive(Default)]
pub(crate) struct SourceStepLimits {
    /// The bound from tones that are present throughout the run.
    continuous: Option<Value>,
    delayed: Vec<(Value, Value)>,
}

impl SourceStepLimits {
    pub(crate) fn new(circuit: &crate::circuit::CircuitData) -> Self {
        let mut limits = Self::default();
        let voltage = &circuit.voltage_sources;
        let current = &circuit.current_sources;
        for (specs, context) in [
            (&voltage.source_specs, voltage.transient_context),
            (&current.source_specs, current.transient_context),
        ] {
            for spec in specs.iter().flatten() {
                limits.include(spec, context);
            }
        }
        limits
    }

    fn include(&mut self, spec: &SourceSpec, context: Option<TransientSourceContext>) {
        match spec {
            SourceSpec::Distortion { inner, .. } => self.include(inner, context),
            SourceSpec::RfPort { inner, port } => {
                self.include(inner, context);
                if let Some((amplitude, frequency, _)) = port.drive_tone() {
                    self.tone(amplitude, frequency.abs(), 0.0);
                }
            }
            SourceSpec::DcTransient { transient, .. }
            | SourceSpec::AcTransient { transient, .. }
            | SourceSpec::DcAcTransient { transient, .. } => self.include(transient, context),
            SourceSpec::Sin {
                amplitude,
                frequency,
                delay,
                ..
            } => {
                let frequency = VoltageSources::resolve_sin_frequency(*frequency, context);
                self.tone(*amplitude, frequency, *delay);
            }
            SourceSpec::MultiTone(source) => {
                for tone in source.tones() {
                    self.tone(tone.amplitude, tone.frequency, source.delay);
                }
            }
            SourceSpec::Sffm {
                amplitude,
                carrier_freq,
                modulation_index,
                signal_freq,
                delay,
                ..
            } => {
                let (carrier, signal, index) = VoltageSources::sffm_parameters(
                    *carrier_freq,
                    *modulation_index,
                    *signal_freq,
                    context,
                );
                self.tone(*amplitude, carrier.abs() + (index * signal).abs(), *delay);
            }
            _ => {}
        }
    }

    fn tone(&mut self, amplitude: Value, frequency: Value, delay: Value) {
        if amplitude == 0.0 || !frequency.is_finite() || frequency <= 0.0 {
            return;
        }
        let step = (8.0 * SINE_CHORD_TOLERANCE).sqrt() / (std::f64::consts::TAU * frequency);
        if delay <= 0.0 {
            self.continuous = Some(self.continuous.map_or(step, |old| old.min(step)));
        } else {
            self.delayed.push((delay, step));
        }
    }

    #[inline]
    pub(crate) fn limit(&self, time: Value, maximum: Value) -> Value {
        let start = self.continuous.map_or(maximum, |bound| maximum.min(bound));
        self.delayed.iter().fold(start, |bound, &(delay, step)| {
            if time >= delay {
                bound.min(step)
            } else {
                bound
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SpiceDialect;

    #[test]
    fn source_limits_follow_wrapped_current_and_voltage_on_retries() {
        let mut circuit = crate::circuit::CircuitData::new();
        let excitation = |frequency, delay| SourceExcitation {
            dc_value: 0.0,
            ac_magnitude: 1.0,
            ac_phase: 0.0,
            source_spec: Some(SourceSpec::DcAcTransient {
                dc_value: 0.0,
                ac_magnitude: 1.0,
                ac_phase: 0.0,
                transient: Box::new(SourceSpec::Sin {
                    offset: 0.0,
                    amplitude: 1.0,
                    frequency,
                    delay,
                    damping: 0.0,
                    phase: 0.0,
                    cycles: None,
                }),
            }),
        };
        circuit
            .voltage_sources
            .add_with_ac_and_spec("V1".into(), 1, 0, 1, excitation(1.0, 0.0));
        circuit
            .current_sources
            .add_with_ac_and_spec("I1".into(), 2, 0, excitation(0.0, 0.1));
        // Only the ngspice reading turns the second source's zero into 1/TSTOP.
        for dialect in [SpiceDialect::Ngspice, SpiceDialect::BestAvailable] {
            circuit
                .current_sources
                .set_transient_context_with_dialect(0.01, 0.25, dialect);
            let limits = SourceStepLimits::new(&circuit);
            let step = limits.limit(0.0, 1.0);
            assert!((0.024..0.025).contains(&step));
            assert_eq!(
                limits.limit(0.1, 1.0),
                if dialect == SpiceDialect::Ngspice {
                    step / 4.0
                } else {
                    step
                }
            );
            assert_eq!(limits.limit(0.09, 1.0), step);
            assert_eq!(limits.limit(0.1, 0.001), 0.001);
        }
    }
}
