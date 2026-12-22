//! App result adoption: choose labels, supply the host clock and decorate exact data.

use super::*;
#[cfg(test)]
use crate::state::{FloquetSpectrumEvidence, PeriodicNoiseOutputQuantity};
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
impl SimulationController {
    pub(super) fn retain_periodic_noise_result_metadata(&self, result: &mut AnalysisResult) {
        rspice_simulation::result_conversion::retain_periodic_noise_metadata(
            &mut result.data,
            self.current_spec_options
                .as_ref()
                .and_then(|options| options.pnoise.as_ref()),
            self.current_periodic_carrier_hz,
        );
    }

    pub(super) fn convert_to_analysis_result_owned(
        &self,
        sim_result: crate::simulation::SimulationResult,
        config: &AnalysisConfig,
    ) -> AnalysisResult {
        let analysis_type = self.config_to_analysis_type(config);
        let label = self.analysis_name(config).to_string();
        self.convert_to_analysis_result_with_metadata_owned(sim_result, analysis_type, &label)
    }
}

impl SimulationController {
    pub(in crate::simulation) fn convert_to_analysis_result_with_metadata_owned(
        &self,
        sim_result: crate::simulation::SimulationResult,
        analysis_type: AnalysisType,
        label: &str,
    ) -> AnalysisResult {
        analysis_of(sim_result, analysis_type, label)
    }
}

/// `sim_result` as the run's analysis `label`, of `analysis_type`.
pub(super) fn analysis_of(
    sim_result: crate::simulation::SimulationResult,
    analysis_type: AnalysisType,
    label: &str,
) -> AnalysisResult {
    let retained =
        rspice_simulation::result_conversion::convert(sim_result, analysis_type, label, || {
            crate::time_compat::unix_epoch().as_secs_f64()
        });
    AnalysisResult {
        // A trace stores no colour until the reader picks one: the canvas
        // theme's palette colours it by its slot, so a light canvas gets
        // inks that stand off paper and a dark one inks that stand off
        // black, and the logic lanes beside it share the same cycle.
        data: retained.map_waveforms(|data| crate::state::RetainedTrace {
            data,
            color: String::new(),
            visible: true,
        }),
    }
}

#[cfg(test)]
mod operating_point_conversion_tests {
    use super::*;

    #[test]
    fn branch_current_is_wrapped_exactly_once_in_retained_results() {
        let sim_result = crate::simulation::SimulationResult::DcOp(Box::new(
            rspice_simulation::results::DcOpResult {
                configuration: rspice_simulation_contract::config::OpConfig::default(),
                branch_currents: HashMap::from([("V1".to_owned(), -1.0e-3)]),
                ..Default::default()
            },
        ));
        let result = SimulationController::new()
            .convert_to_analysis_result_owned(sim_result, &AnalysisConfig::dc_op());
        let currents = &result.dc_op.as_ref().unwrap().branch_currents;
        assert_eq!(currents.len(), 1);
        assert_eq!(currents[0].name, "I(V1)");
    }
}

#[cfg(test)]
mod floquet_payload_conversion_tests {
    use super::*;
    use crate::simulation::SimulationResult;
    use num_complex::Complex64;

    fn pss_operating_point(multipliers: Vec<Complex64>) -> rspice_core::engine::PssOperatingPoint {
        let config = rspice_core::analysis::PssConfig::new(1.0)
            .with_harmonics(4)
            .with_points_per_period(16);
        let time = (0..=16)
            .map(|index| index as f64 / 16.0)
            .collect::<Vec<_>>();
        let waveform = time
            .iter()
            .map(|time| (2.0 * std::f64::consts::PI * time).sin())
            .collect();
        let order = multipliers.len();
        let floquet_evidence = if order == 0 {
            rspice_core::analysis::FloquetSpectrumEvidence::NoDynamicModes
        } else {
            let certificate = rspice_core::analysis::FloquetSpectrumCertificate::new(
                order,
                0.0,
                rspice_core::analysis::FloquetSpectrumCertificate::canonical_qualification_tolerance(
                    order,
                ),
            )
            .unwrap();
            rspice_core::analysis::FloquetSpectrumEvidence::Qualified { certificate }
        };
        let monodromy = multipliers
            .iter()
            .enumerate()
            .map(|(row, _)| {
                multipliers
                    .iter()
                    .enumerate()
                    .map(
                        |(column, multiplier)| {
                            if row == column { multiplier.re } else { 0.0 }
                        },
                    )
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let result = rspice_core::analysis::pss::PssResult {
            period: 1.0,
            frequency: 1.0,
            iterations: 2,
            residual_norm: 1.0e-10,
            time,
            waveforms: vec![rspice_core::analysis::pss::PeriodicWaveform::from_values(
                waveform,
            )],
            node_names: vec!["out".to_owned()],
            instance_unknowns: Vec::new(),
            branch_names: Vec::new(),
            branch_waveforms: Vec::new(),
            period_detected: false,
            floquet_multipliers: multipliers.clone(),
            floquet_evidence,
            floquet_orbit_kind: rspice_core::analysis::FloquetOrbitKind::Driven,
            trivial_floquet_multiplier_index: None,
            device_traces: Vec::new(),
        };
        rspice_core::engine::PssOperatingPoint::try_from_parts(
            config,
            rspice_core::engine::PssAnalysisResult {
                is_stable: result.is_stable(),
                result,
                iterations: 2,
                final_residual: 1.0e-10,
                period: 1.0,
                monodromy,
                mesh: Vec::new(),
                recurrence_confirmed: false,
                floquet_multipliers: multipliers,
            },
            vec![0.0; order],
        )
        .unwrap()
    }

    fn pss_result(multipliers: Vec<Complex64>) -> SimulationResult {
        let display = rspice_simulation::results::SampledWaveform::new_time_domain(
            "V(out)",
            vec![0.0, 1.0],
            vec![0.0, 0.0],
        );
        SimulationResult::Transient {
            spectra: Vec::new(),
            hdl_output: Vec::new(),
            module_variables: Vec::new(),
            checks: Default::default(),
            time: vec![0.0, 1.0].into(),
            waveforms: HashMap::from([("V(out)".to_owned(), display)]),
            measurements: Vec::new(),
            periodic_state: Some(Arc::new(pss_operating_point(multipliers))),
            convergence: Default::default(),
            events: Default::default(),
            store: None,
        }
    }

    #[test]
    fn pss_retains_three_authenticated_modes_beside_one_display_curve_only() {
        let result = SimulationController::new().convert_to_analysis_result_with_metadata_owned(
            pss_result(vec![
                Complex64::new(0.75, 0.0),
                Complex64::new(0.5, 0.0),
                Complex64::new(0.25, 0.0),
            ]),
            AnalysisType::Pss,
            "PSS",
        );

        assert!(result.success, "{:?}", result.error_message);
        assert_eq!(
            result.scalar_evidence("pss.period")[0]
                .value_in_unit("ms")
                .unwrap(),
            Some(1000.0)
        );
        assert_eq!(
            result.scalar_evidence("pss_mode_count")[0]
                .value_in_unit("count")
                .unwrap(),
            Some(3.0)
        );
        assert!(
            result.scalar_evidence("pss_mode_count")[0]
                .value_in_unit("V")
                .is_err()
        );

        assert_eq!(result.waveforms.len(), 1);
        let Some(AnalysisResultPayload::PssFloquet {
            multipliers,
            floquet_evidence,
            ..
        }) = &result.result_payload
        else {
            panic!("missing PSS Floquet payload");
        };
        assert_eq!(multipliers.len(), 3);
        assert!(matches!(
            floquet_evidence,
            FloquetSpectrumEvidence::Qualified { certificate }
                if certificate.problem_order == 3
        ));
        let json = serde_json::to_string(result.result_payload.as_ref().unwrap()).unwrap();
        assert!(!json.contains("monodromy"));
        assert!(!json.contains("shooting"));
        assert!(!json.contains("config"));
    }

    #[test]
    fn pss_zero_dynamic_modes_remains_a_viewable_authenticated_result() {
        let result = SimulationController::new().convert_to_analysis_result_with_metadata_owned(
            pss_result(Vec::new()),
            AnalysisType::Pss,
            "PSS",
        );

        assert!(result.success, "{:?}", result.error_message);
        assert!(result.has_data());
        assert!(matches!(
            result.result_payload,
            Some(AnalysisResultPayload::PssFloquet {
                ref multipliers,
                floquet_evidence: FloquetSpectrumEvidence::NoDynamicModes,
                ..
            }) if multipliers.is_empty()
        ));
    }
}

#[cfg(test)]
mod noise_conversion_tests;
