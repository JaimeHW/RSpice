//! Current-envelope execution preserves exact limits and retained evidence.
use super::*;
use rspice_results::safety::*;
use rspice_simulation_contract::soa_draft::{SoaConfig, SoaDialogState, SoaTiming};
use rspice_simulation_contract::soa_rule::SoaRuleConfig;

fn current_envelope() -> SoaCurrentEnvelope {
    SoaCurrentEnvelope {
        source: "Synthetic SOA fixture".into(),
        conditions: "Synthetic fixed case temperature; single window".into(),
        voltages_v: vec![0.0, 1.0, 10.0],
        dc_currents_a: Some(vec![0.0, 0.01, 0.001]),
        pulses: vec![
            SoaPulseCurve {
                duration_s: 1e-9,
                currents_a: vec![0.0, 0.04, 0.004],
            },
            SoaPulseCurve {
                duration_s: 100e-9,
                currents_a: vec![0.0, 0.02, 0.002],
            },
        ],
        pulse_width_s: Some(10e-9),
        voltage_interpolation: SoaVoltageInterpolation::Logarithmic,
        pulse_interpolation: SoaPulseInterpolation::Logarithmic,
    }
}

#[test]
fn soa_current_envelope_draft_dispatch_retains_limits_and_retained_configuration() {
    for duration in [None, Some(2e-11)] {
        let curve = current_envelope();
        let config = SoaConfig {
            stop_time: 1e-9,
            step_time: 1e-10,
            check_vgs_max: false,
            check_vds_max: false,
            check_vbe_max: false,
            check_vce_max: false,
            rules: vec![SoaRuleConfig {
                duration_mode: Default::default(),
                minimum_duration_s: duration,
                current_envelope: Some(curve.clone()),
                power_derating: None,
                voltage_basis: Default::default(),
                parameter: SoAParameter::Id,
                max_value: 0.015,
                devices: vec!["X1.M1".into()],
                models: vec![],
            }],
            ..Default::default()
        };
        let draft = SoaDialogState::from_config(&config);
        let encoded = ron::to_string(&draft).unwrap();
        let draft: SoaDialogState = ron::from_str(&encoded).unwrap();
        assert_eq!(draft.to_config(&SoaTiming::of(&config)).unwrap(), config);
        let mut short = draft.clone();
        short.rules[0].current_envelope.pulse_width = "0.5n".into();
        assert!(short.to_config(&SoaTiming::of(&config)).is_err());
        let deck = "Current curve\nVg g 0 1\nVd d 0 PWL(0 .5 1n 12)\nX1 d g cell\n.subckt cell d g\nM1 d g 0 0 nm W=1u L=1u\n.model nm NMOS LEVEL=1 VTO=0 KP=.02\n.ends\n.end\n";

        let retained = &execute(&draft, &SoaTiming::of(&config), deck);
        let evaluations = &retained.checks.soa;
        assert_eq!(evaluations.len(), 1);
        let rule = &evaluations[0];
        assert_eq!(rule.envelope.as_ref().unwrap().curve, curve);
        assert_eq!(rule.envelope.as_ref().unwrap().maximum_current_a, 0.015);
        assert_eq!(rule.duration.is_some(), duration.is_some());
        // The drain ramps past the curve's last point at 10 V, beyond which it
        // allows nothing, while the device conducts its saturated 10 mA: the
        // first such sample is the worst, and it fails.
        assert_eq!(rule.limit_value, 0.0);
        assert!((rule.worst_actual_value - 0.01).abs() < 1e-8, "{rule:?}");
        assert!(rule.worst_time_s > (10.0 - 0.5) / 11.5 * 1e-9, "{rule:?}");
        assert_ne!(
            rule.verdict,
            rspice_results::soa_evidence::SoaRuleVerdictEvidence::Pass
        );
        round_trip_checks(retained);
    }
}
