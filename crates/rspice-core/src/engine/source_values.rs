//! Source value extraction helpers shared by engine builders and analyses.

use crate::Value;
use crate::netlist::SourceSpec;
/// Extract DC value from a SourceSpec enum
pub fn extract_dc_value(spec: &SourceSpec) -> Value {
    extract_dc_value_with_limits(
        spec,
        crate::config::SpiceDialect::BestAvailable,
        crate::resource::ResourceLimits::default(),
    )
}

pub fn extract_dc_value_with_limits(
    spec: &SourceSpec,
    dialect: crate::config::SpiceDialect,
    resource_limits: crate::resource::ResourceLimits,
) -> Value {
    match spec {
        SourceSpec::Distortion { inner, .. }
        | SourceSpec::AcTransient {
            transient: inner, ..
        } => extract_dc_value_with_limits(inner, dialect, resource_limits),
        // Same rule as SIN below: ngspice's TRANOP takes the `time = 0`
        // waveform value rather than the bare DC (MODEDC covers MODETRANOP, so
        // vsrcload.c reaches `case PORT`). Without it the transient would open
        // at the DC bias and step to the full port amplitude on its first
        // accepted point.
        SourceSpec::RfPort { inner, port } => {
            extract_dc_value_with_limits(inner, dialect, resource_limits)
                + port.drive_at(0.0).unwrap_or(0.0)
        }
        SourceSpec::Dc(v) => *v,
        SourceSpec::DcAc { dc_value, .. } => *dc_value,
        SourceSpec::DcTransient { dc_value, .. } => *dc_value,
        SourceSpec::DcAcTransient { dc_value, .. } => *dc_value,
        // An advanced source in an explicit LTspice or QSPICE profile
        // has already evolved at the operating point. Its own card rules
        // survive a library scope with a different enclosing dialect.
        _ if spec.uses_advanced_dc_bias() => {
            crate::circuit::VoltageSources::value_at_transient_start(
                spec,
                crate::config::SpiceDialect::BestAvailable,
                resource_limits,
            )
        }
        SourceSpec::Pulse { v1, .. } => *v1, // Use initial value
        // ngspice's TRANOP evaluates the waveform at t=0, where SIN holds
        // VO + VA*sin(PHASE) (vsrcload.c); phase is stored in radians.
        SourceSpec::Sin {
            offset,
            amplitude,
            phase,
            ..
        } => offset + amplitude * phase.sin(),
        // The same rule for every tone: VO plus each tone's VA*sin(PHASE).
        SourceSpec::MultiTone(source) => source.initial_value(),
        // The operating point is the table at t = 0 under the dialect, read by
        // the transient's own evaluator: QSPICE and ngspice hold the first
        // value before TD, Xyce reads 0 there. A file that cannot be read
        // falls back to its offset, as the transient does (and warns).
        SourceSpec::Pwl { .. } | SourceSpec::PwlFile { .. } => {
            crate::circuit::VoltageSources::value_at_transient_start(spec, dialect, resource_limits)
        }
        SourceSpec::Pat {
            vhi,
            vlo,
            delay,
            rise,
            fall,
            sample,
            data,
            repeat_count,
        } => crate::circuit::VoltageSources::evaluate_pat_source(
            *vhi,
            *vlo,
            *delay,
            *rise,
            *fall,
            *sample,
            data,
            *repeat_count,
            0.0,
        ),
        SourceSpec::Exp { v1, .. } => *v1,
        SourceSpec::ExpTrain(train) => train.v1,
        SourceSpec::Prbs(prbs) => prbs.value_and_slope(0.0, false).0,
        SourceSpec::Ac { .. } => 0.0, // AC sources have no DC component
        // QSPICE and LTspice hold SFFM at VO in the operating point. ngspice
        // evaluates SFFM and AM to exactly 0 at t <= TD (vsrcload.c), and
        // Xyce's operating point reads SFFM as 0 too. TRNOISE is zero-mean,
        // so the operating point sees 0 as well.
        SourceSpec::Sffm { offset, .. }
            if dialect == crate::config::SpiceDialect::BestAvailable =>
        {
            *offset
        }
        SourceSpec::Sffm { .. } | SourceSpec::Am { .. } | SourceSpec::TrNoise { .. } => 0.0,
        SourceSpec::TrRandom { parameter2, .. } => *parameter2,
    }
}

/// Whether a source states a DC value of its own (`DC 1`, or a bare value
/// before its transient function), rather than only a transient function.
pub(crate) fn has_dc_value(spec: &SourceSpec) -> bool {
    match spec {
        SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => {
            has_dc_value(inner)
        }
        SourceSpec::Dc(_)
        | SourceSpec::DcAc { .. }
        | SourceSpec::DcTransient { .. }
        | SourceSpec::DcAcTransient { .. } => true,
        SourceSpec::Ac { .. }
        | SourceSpec::AcTransient { .. }
        | SourceSpec::Pulse { .. }
        | SourceSpec::Sin { .. }
        | SourceSpec::MultiTone(_)
        | SourceSpec::Pwl { .. }
        | SourceSpec::PwlFile { .. }
        | SourceSpec::Pat { .. }
        | SourceSpec::Exp { .. }
        | SourceSpec::ExpTrain(_)
        | SourceSpec::Prbs(_)
        | SourceSpec::Sffm { .. }
        | SourceSpec::Am { .. }
        | SourceSpec::TrNoise { .. }
        | SourceSpec::TrRandom { .. } => false,
    }
}

/// Extract AC value (magnitude, phase in radians) from a SourceSpec enum
///
/// Only an explicit AC keyword contributes: like ngspice, a transient
/// waveform such as SIN never excites small-signal AC analysis on its
/// own (vsrcacld.c stamps VSRCacGiven values exclusively). Harmonic
/// balance, which does interpret SIN drives, falls back to the waveform
/// specification separately through its periodic-source spectrum builder.
pub fn extract_ac_value(spec: &SourceSpec) -> (Value, Value) {
    match spec {
        SourceSpec::Distortion { inner, .. } => extract_ac_value(inner),
        SourceSpec::RfPort { inner, .. } => extract_ac_value(inner),
        SourceSpec::Ac { magnitude, phase } => (*magnitude, *phase),
        SourceSpec::DcAc {
            ac_magnitude,
            ac_phase,
            ..
        } => (*ac_magnitude, *ac_phase),
        SourceSpec::AcTransient {
            ac_magnitude,
            ac_phase,
            ..
        }
        | SourceSpec::DcAcTransient {
            ac_magnitude,
            ac_phase,
            ..
        } => (*ac_magnitude, *ac_phase),
        SourceSpec::DcTransient { transient, .. } => extract_ac_value(transient),
        _ => (0.0, 0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sin_waveforms_do_not_excite_small_signal_ac() {
        // ngspice-46 oracle: .ac on a deck whose only stimulus is
        // SIN(0 1 1k) reports exactly zero at every frequency.
        let spec = SourceSpec::Sin {
            offset: 0.0,
            amplitude: 1.0,
            frequency: 1.0e3,
            delay: 0.0,
            damping: 0.0,
            phase: 0.0,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        assert_eq!(extract_ac_value(&spec), (0.0, 0.0));

        let wrapped = SourceSpec::DcTransient {
            dc_value: 0.5,
            transient: Box::new(spec),
        };
        assert_eq!(extract_ac_value(&wrapped), (0.0, 0.0));
    }

    #[test]
    fn explicit_ac_keyword_still_drives_small_signal_ac() {
        let spec = SourceSpec::DcAc {
            dc_value: 0.0,
            ac_magnitude: 2.0,
            ac_phase: 0.25,
        };
        assert_eq!(extract_ac_value(&spec), (2.0, 0.25));
    }

    #[test]
    fn sin_operating_point_value_includes_phase() {
        // TRANOP evaluates the waveform at t=0: VO + VA*sin(PHASE).
        let spec = SourceSpec::Sin {
            offset: 1.0,
            amplitude: 2.0,
            frequency: 1.0e3,
            delay: 0.0,
            damping: 0.0,
            phase: std::f64::consts::FRAC_PI_2,
            cycles: None,
            timing_rule: crate::netlist::SinTimingRule::Dialect,
        };
        assert_eq!(extract_dc_value(&spec), 3.0);
    }
}
