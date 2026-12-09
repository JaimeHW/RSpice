//! Simulation execution services shared by application and worker hosts.
//!
//! PDK runtime validation compiles exact source closures and executes
//! bounded callbacks before its caller may publish an installation.

pub mod analysis_preparation;
pub mod capture_ledger;
pub mod compilation;
pub(crate) mod data_files;
pub mod deck_family;
pub mod engine_log;
pub mod error;
pub mod execution_artifact;
pub mod execution_identity;
pub mod execution_options;
pub mod live_transient;
pub mod manual_deck;
pub mod measurement_references;
pub mod model_curves;
pub mod model_import;
pub mod model_sources;
pub mod monte_carlo;
pub mod netlist_gen;
pub mod netlist_preparation;
pub mod netlist_sources;
pub mod optimization;
pub mod output_contract;
pub mod pdk;
pub mod periodic;
pub mod preparation;
pub mod prepared_dependency;
pub mod progress;
pub mod project_technology;
pub mod project_veriloga;
pub mod result_conversion;
pub mod results;
#[cfg(not(target_arch = "wasm32"))]
pub mod results_store;
pub mod run_report;
pub mod sealed_source;
pub mod study;
pub mod study_document;
pub mod sweeps;
pub mod transient_checkpoint;
pub mod veriloga;

mod engine_bridge;
mod engine_services;
pub mod execution;
#[cfg(target_arch = "wasm32")]
mod js_error;
mod output_spec;
pub mod point_family;
pub mod runner;
pub mod soa_duration;
pub mod status;
#[cfg(test)]
mod test_memory;
