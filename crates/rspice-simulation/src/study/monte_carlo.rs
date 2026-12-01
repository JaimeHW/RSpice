//! What a deck's own Monte Carlo study observes, prepared before its trials run.

use crate::engine_services::ServiceContext;
use crate::error::{SimulationError, ensure_not_aborted};
use rspice_core::analysis::monte_carlo::Distribution;
use rspice_core::engine::{MonteCarloStudyConfig, MonteCarloVariationSource};
use rspice_core::netlist::{AnalysisCommand, MonteCarloDistribution};
use rspice_simulation_contract::analysis_spec::McVariationSource;
use rspice_simulation_contract::worker_protocol::AnalysisExecutionEnvironment;

mod voltages;
pub(crate) use voltages::prepare_voltages_with_context;
pub use voltages::{PreparedVoltages, VoltageBasis};
