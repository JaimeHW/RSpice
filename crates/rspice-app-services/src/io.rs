//! I/O Module
//!
//! File input/output for SPICE libraries, netlists, waveforms, and sessions.
//!
//! # Submodules
//!
//! - `session_io` - Session state serialization
//! - `file_exchange` - Desktop and browser file pickers, bounded reads, and
//!   destination extensions
//! - `native_window` - Every window opened outside RSpice's own: the
//!   desktop's file dialogs and message boxes, and the file manager
//! - `schematic_io` - Schematic file save/load, and the workflows' I/O port
//! - `generated_bundle` - Portable generated-netlist archive writing
//! - `waveform_io` - Waveform export (CSV, TSV, Touchstone)

#[cfg(not(target_arch = "wasm32"))]
pub use rspice_output::durable_file;
pub mod file_exchange;
pub mod generated_bundle;
pub mod native_window;
mod project_execution;
pub mod project_io;
#[cfg(not(target_arch = "wasm32"))]
pub mod project_pack;
mod project_results;
#[cfg(not(target_arch = "wasm32"))]
pub mod result_segments;
pub mod schematic_io;

pub mod waveform_io;

// Re-exports
pub use generated_bundle::build_generated_bundle;
pub use project_execution::{capture_execution_context, restore_execution_context};
pub use project_io::{ProjectSimulationResults, ProjectSnapshot, load_project_file};
#[cfg(any(test, feature = "test-support"))]
pub use project_results::{WHOLE_RESULT_CAPTURES, simulation_state_from_results};
pub use project_results::{
    capture_run, capture_simulation_result_headers, capture_simulation_results,
    capture_simulation_results_without_runs, restore_project_run, restore_simulation_results,
};
pub use rspice_project::{PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION, ProjectExecutionContext};
// The run's own corner-expansion entry point, so the Corners page's tests can
// assert that the page and the run reach the same verdict rather than that
// they read alike. Nothing outside a test may reach past the context type.
#[cfg(any(test, feature = "test-support"))]
pub use rspice_project::{ProjectModelLibrary, persisted_active_model_section_names};
pub use schematic_io::{FileWorkflowIo, NativeFileWorkflowIo};
pub use schematic_io::{load_schematic, save_schematic, show_save_dialog};
// Native file pickers. The browser reaches its own import path instead.
#[cfg(not(target_arch = "wasm32"))]
pub use project_io::{show_open_project_dialog, show_save_project_dialog};
// Only the native picker's cancellation is told apart from a failure, so only
// native code names the error.
#[cfg(not(target_arch = "wasm32"))]
pub use schematic_io::{SchematicFile, SchematicIoError, show_open_dialog};

pub use waveform_io::{WaveformDataset, WaveformFormat, WaveformWriter};
