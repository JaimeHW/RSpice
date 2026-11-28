//! App-facing names for the safe-operating-area limits a plan checks.

#[cfg(test)]
pub use rspice_simulation_contract::soa_draft::{SoaConfig, SoaTiming};
pub use rspice_simulation_contract::soa_draft::{SoaDialogState, SoaEnvelopeDraft, SoaRuleDraft};
#[cfg(test)]
use rspice_simulation_contract::soa_observation::SoaObservationConfig;
#[cfg(test)]
use rspice_simulation_contract::soa_rule::SoaRuleConfig;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soa_disabled_limits_do_not_block_another_enabled_rule() {
        let timing = SoaTiming::of(&SoaConfig::default());
        let mut draft = SoaDialogState::from_config(&SoaConfig::default());
        draft.check_vgs_max = false;
        draft.max_vgs = "unfinished edit".into();
        assert!(draft.to_config(&timing).is_ok());
        draft.check_vgs_max = true;
        assert!(draft.to_config(&timing).is_err());
    }

    #[test]
    fn a_scoped_rule_switched_off_is_not_evaluated() {
        let timing = SoaTiming::of(&SoaConfig::default());
        let mut draft = SoaDialogState::from_config(&SoaConfig::default());
        draft.rules.push(SoaRuleDraft {
            parameter: 6,
            max_value: "20m".into(),
            devices: "M1".into(),
            ..Default::default()
        });
        let on = draft.to_config(&timing).expect("the rule reads");
        assert_eq!(on.rules.len(), 1, "a rule is evaluated while it is on");
        assert!(on.to_spice().contains("M1"));

        draft.rules[0].enabled = false;
        let off = draft.to_config(&timing).expect("the limits still read");
        assert!(off.rules.is_empty(), "a rule switched off is not evaluated");
        assert!(!off.to_spice().contains("M1"));

        draft.rules[0].max_value = "unfinished edit".into();
        assert!(
            draft.to_config(&timing).is_ok(),
            "a rule switched off need not read"
        );
        draft.rules[0].enabled = true;
        assert!(draft.to_config(&timing).is_err());
    }

    #[test]
    fn soa_authored_observation_settings_survive_restore_and_full_precision_cards() {
        let config = SoaConfig {
            rules: vec![SoaRuleConfig {
                duration_mode: Default::default(),
                minimum_duration_s: None,
                current_envelope: None,
                power_derating: None,
                voltage_basis: Default::default(),
                parameter: crate::results::safety::SoAParameter::Id,
                max_value: 0.0123456789012345,
                devices: vec!["X1:M1".into()],
                models: vec!["NM".into()],
            }],
            stop_time: 1.23456789123e-6,
            observation: SoaObservationConfig {
                thresholds: Default::default(),
                start_time: 1.23456789123e-7,
                max_step: Some(1.23456789123e-10),
                use_initial_conditions: true,
                devices: vec!["X1:M1".into()],
                models: vec!["NM".into()],
            },
            ..Default::default()
        };
        let draft = SoaDialogState::from_config(&config);
        let mut json: SoaDialogState =
            serde_json::from_str(&serde_json::to_string(&draft).unwrap()).unwrap();
        let mut ron: SoaDialogState = ron::from_str(&ron::to_string(&draft).unwrap()).unwrap();
        for restored in [&mut json, &mut ron] {
            restored.ensure_initialized();
            assert_eq!(restored.to_config(&SoaTiming::of(&config)).unwrap(), config);
        }
        let card = config.to_spice();
        for value in [
            config.stop_time,
            config.rules[0].max_value,
            config.observation.start_time,
            config.observation.max_step.unwrap(),
        ] {
            assert!(card.contains(&value.to_string()));
        }
        assert!(card.contains("devices=(X1:M1) models=(NM)"));
    }
}
