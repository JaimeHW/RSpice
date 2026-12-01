//! The analysis half of the worker contract.
//!
//! Every analysis configuration and specification that crosses the worker
//! boundary, as a `Worker*` mirror of the domain type plus the conversion in
//! each direction.
//!
//! The mirror is deliberate rather than redundant. The wire format has to
//! stay stable across a build, so it must not silently follow a domain type
//! that someone refactors — a field added to `PnoiseRunConfig` should fail to
//! compile here, not cross the boundary as a default.
//!
//! That is also why the conversions are written out exhaustively. A `..` rest
//! pattern would turn the same mistake into a wrong answer instead of a build
//! error.

use super::*;

impl TryFrom<&SimulationRequest> for WorkerSimulationRequest {
    type Error = SimulationError;

    fn try_from(value: &SimulationRequest) -> Result<Self, Self::Error> {
        match value {
            SimulationRequest::Config(config) => Ok(Self::Config(Box::new(
                WorkerAnalysisConfig::from(config.as_ref()),
            ))),
            SimulationRequest::Spec { spec, options } => Ok(Self::Spec {
                spec: Box::new(WorkerAnalysisSpec::from(spec.as_ref())),
                options: Box::new(WorkerSpecExecutionOptions::from(options.as_ref())),
            }),
        }
    }
}

impl From<WorkerSimulationRequest> for SimulationRequest {
    fn from(value: WorkerSimulationRequest) -> Self {
        match value {
            WorkerSimulationRequest::Config(config) => {
                SimulationRequest::Config(Box::new(AnalysisConfig::from(*config)))
            }
            WorkerSimulationRequest::Spec { spec, options } => SimulationRequest::Spec {
                spec: Box::new(AnalysisSpec::from(*spec)),
                options: Box::new(SpecExecutionOptions::from(*options)),
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct WorkerSpecExecutionOptions {
    #[serde(default)]
    pub tran_checkpoint: Option<crate::transient_checkpoint::TransientCheckpointRequest>,
    #[serde(default)]
    pub mc_histogram_bins: Option<usize>,
    pub temp: Option<WorkerTempRunConfig>,
    pub parametric_base: Option<WorkerCornerBaseMode>,
    pub pac: Option<WorkerPacRunConfig>,
    pub pxf: Option<WorkerPxfRunConfig>,
    pub pnoise: Option<WorkerPnoiseRunConfig>,
    pub pstb: Option<WorkerPstbRunConfig>,
    #[serde(default)]
    pub member: Option<crate::execution_options::FamilyMember>,
    #[serde(default)]
    pub resume_at: Option<f64>,
    #[serde(default)]
    pub soa_checks: Option<Box<WorkerSoaChecks>>,
    #[serde(default)]
    pub compression: Option<crate::execution_options::WaveformCompression>,
}

/// The plan's SOA limits a transient checks on its own solve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkerSoaChecks {
    pub import_model_voltage_ratings: bool,
    pub observation: rspice_simulation_contract::soa_observation::SoaObservationConfig,
    pub rules: Vec<rspice_simulation_contract::soa_rule::SoaRuleConfig>,
    pub stop_time: f64,
    pub step_time: f64,
    pub check_vgs_max: bool,
    pub max_vgs: f64,
    pub check_vds_max: bool,
    pub max_vds: f64,
    pub check_vbe_max: bool,
    pub max_vbe: f64,
    pub check_vce_max: bool,
    pub max_vce: f64,
}

impl From<&rspice_simulation_contract::soa_draft::SoaConfig> for WorkerSoaChecks {
    fn from(value: &rspice_simulation_contract::soa_draft::SoaConfig) -> Self {
        let rspice_simulation_contract::soa_draft::SoaConfig {
            import_model_voltage_ratings,
            observation,
            rules,
            stop_time,
            step_time,
            check_vgs_max,
            max_vgs,
            check_vds_max,
            max_vds,
            check_vbe_max,
            max_vbe,
            check_vce_max,
            max_vce,
        } = value.clone();
        Self {
            import_model_voltage_ratings,
            observation,
            rules,
            stop_time,
            step_time,
            check_vgs_max,
            max_vgs,
            check_vds_max,
            max_vds,
            check_vbe_max,
            max_vbe,
            check_vce_max,
            max_vce,
        }
    }
}

impl From<WorkerSoaChecks> for rspice_simulation_contract::soa_draft::SoaConfig {
    fn from(value: WorkerSoaChecks) -> Self {
        let WorkerSoaChecks {
            import_model_voltage_ratings,
            observation,
            rules,
            stop_time,
            step_time,
            check_vgs_max,
            max_vgs,
            check_vds_max,
            max_vds,
            check_vbe_max,
            max_vbe,
            check_vce_max,
            max_vce,
        } = value;
        Self {
            import_model_voltage_ratings,
            observation,
            rules,
            stop_time,
            step_time,
            check_vgs_max,
            max_vgs,
            check_vds_max,
            max_vds,
            check_vbe_max,
            max_vbe,
            check_vce_max,
            max_vce,
        }
    }
}

impl From<&SpecExecutionOptions> for WorkerSpecExecutionOptions {
    fn from(value: &SpecExecutionOptions) -> Self {
        Self {
            mc_histogram_bins: value.mc_histogram_bins,
            tran_checkpoint: value.tran_checkpoint.clone(),
            temp: value.temp.as_ref().map(WorkerTempRunConfig::from),
            parametric_base: value
                .parametric_base
                .as_ref()
                .map(WorkerCornerBaseMode::from),
            pac: value.pac.as_ref().map(WorkerPacRunConfig::from),
            pxf: value.pxf.as_ref().map(WorkerPxfRunConfig::from),
            pnoise: value.pnoise.as_ref().map(WorkerPnoiseRunConfig::from),
            pstb: value.pstb.as_ref().map(WorkerPstbRunConfig::from),
            member: value.member,
            resume_at: value.resume_at,
            soa_checks: value
                .soa_checks
                .as_deref()
                .map(|checks| Box::new(WorkerSoaChecks::from(checks))),
            compression: value.compression,
        }
    }
}

impl From<WorkerSpecExecutionOptions> for SpecExecutionOptions {
    fn from(value: WorkerSpecExecutionOptions) -> Self {
        Self {
            mc_histogram_bins: value.mc_histogram_bins,
            tran_checkpoint: value.tran_checkpoint,
            temp: value.temp.map(crate::sweeps::TempRunConfig::from),
            parametric_base: value
                .parametric_base
                .map(crate::sweeps::CornerBaseMode::from),
            pac: value.pac.map(crate::periodic::PacRunConfig::from),
            pxf: value.pxf.map(crate::periodic::PxfRunConfig::from),
            pnoise: value.pnoise.map(crate::periodic::PnoiseRunConfig::from),
            pstb: value.pstb.map(crate::periodic::PstbRunConfig::from),
            member: value.member,
            resume_at: value.resume_at,
            soa_checks: value.soa_checks.map(|checks| Box::new((*checks).into())),
            compression: value.compression,
        }
    }
}
