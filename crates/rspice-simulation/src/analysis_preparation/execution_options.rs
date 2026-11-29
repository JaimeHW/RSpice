//! Complete execution options lowered from the frozen authored draft.
use crate::execution_options::SpecExecutionOptions;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::setup_state::SimulationSetup;

pub fn analysis_spec_execution_options(
    sim_setup: &SimulationSetup,
    draft: &rspice_simulation_contract::analysis_draft::AnalysisDraft,
    periodic_producer: Option<&rspice_simulation_contract::analysis_draft::AnalysisDraft>,
    spec: &AnalysisSpec,
) -> Result<SpecExecutionOptions, String> {
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;

    match spec {
        AnalysisSpec::Transient { stop_time, .. } => {
            let AnalysisDraft::Transient(draft) = draft else {
                return Err("Transient specification requires its authored draft".into());
            };
            Ok(SpecExecutionOptions {
                tran_checkpoint: crate::transient_checkpoint::preparation::request_from_draft(
                    draft.checkpoint.as_ref(),
                    *stop_time,
                )?,
                ..Default::default()
            })
        }
        AnalysisSpec::MonteCarlo { .. } => {
            let AnalysisDraft::MonteCarlo(draft) = draft else {
                return Err("Monte Carlo specification requires its authored draft".into());
            };
            let mut draft = draft.clone();
            draft.ensure_initialized();
            let config = draft.to_config()?;
            Ok(SpecExecutionOptions {
                mc_checkpoint: request_from_config(config.checkpoint.as_ref()),
                mc_histogram_bins: config
                    .base_analysis
                    .is_none()
                    .then_some(config.histogram_bins),
                mc_statistics: config.statistics,
                ..Default::default()
            })
        }
        AnalysisSpec::Pac => {
            let AnalysisDraft::Pac(draft) = draft else {
                return Err("PAC specification requires its authored draft".into());
            };
            Ok(SpecExecutionOptions {
                pac: Some(crate::analysis_preparation::pac_run_config_from_dialog(
                    sim_setup,
                    draft,
                    periodic_producer,
                )?),
                ..Default::default()
            })
        }
        AnalysisSpec::Pxf => {
            let AnalysisDraft::Pxf(draft) = draft else {
                return Err("PXF specification requires its authored draft".into());
            };
            Ok(SpecExecutionOptions {
                pxf: Some(crate::analysis_preparation::pxf_run_config_from_dialog(
                    sim_setup,
                    draft,
                    periodic_producer,
                )?),
                ..Default::default()
            })
        }
        AnalysisSpec::Tf { .. } => Ok(SpecExecutionOptions::default()),
        AnalysisSpec::Pnoise => {
            let AnalysisDraft::Pnoise(draft) = draft else {
                return Err("PNOISE specification requires its authored draft".into());
            };
            Ok(SpecExecutionOptions {
                pnoise: Some(crate::analysis_preparation::pnoise_run_config_from_dialog(
                    sim_setup,
                    draft,
                    periodic_producer,
                )?),
                ..Default::default()
            })
        }
        AnalysisSpec::Pstb => {
            let AnalysisDraft::Pstb(draft) = draft else {
                return Err("PSTB specification requires its authored draft".into());
            };
            Ok(SpecExecutionOptions {
                pstb: Some(crate::analysis_preparation::pstb_run_config_from_dialog(
                    sim_setup,
                    draft,
                    periodic_producer,
                )?),
                ..Default::default()
            })
        }
        AnalysisSpec::Psp { .. } => Ok(SpecExecutionOptions::default()),
        _ => Ok(SpecExecutionOptions {
            mc_histogram_bins: None,
            mc_statistics: None,
            mc_checkpoint: None,
            tran_checkpoint: None,
            study_base: None,
            temp: None,
            parametric_base: None,
            pac: None,
            pxf: None,
            pnoise: None,
            pstb: None,
            member: None,
            resume_at: None,
            soa_checks: None,
        }),
    }
}

/// Capture cadence is shared across points; selected trial data is routed after
/// the Run Set has materialized each point's source and numerical environment.
fn request_from_config(
    config: Option<&rspice_simulation_contract::mc_checkpoint::McCheckpointConfig>,
) -> Option<crate::monte_carlo_checkpoint::MonteCarloCheckpointRequest> {
    config.map(
        |config| crate::monte_carlo_checkpoint::MonteCarloCheckpointRequest {
            publish_every: config.publish_every,
            trial_range: None,
            resume: None,
        },
    )
}
