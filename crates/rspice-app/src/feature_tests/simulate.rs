//! The simulate feature observed through a whole application: the cases
//! that drive a frame or the shell, or that read what another part of the
//! application carries out for a simulate command (the toasts draining
//! what a plan command announced), or that read the whole
//! application's state (a project snapshot, a session round trip).

mod accessibility;
mod added_outputs;
mod analysis_kinds;
mod clicks;
mod commit_rule;
#[cfg(not(target_arch = "wasm32"))]
mod enabled_tests;
mod engine_saves;
mod excitations;
mod field_editing;
mod field_refusals;
mod frame_cost;
mod full_screen;
mod geometry;
#[cfg(not(target_arch = "wasm32"))]
mod gf180_corners;
mod greyed_press;
mod harmonic_balance_loop_gain;
mod inspector;
#[cfg(not(target_arch = "wasm32"))]
mod kit_transistors;
#[cfg(not(target_arch = "wasm32"))]
mod library_modules;
#[cfg(not(target_arch = "wasm32"))]
pub(super) mod model_file;
mod navigator;
mod open_field;
mod options_page;
mod page_contracts;
mod page_models;
mod page_navigation;
mod page_runset_parity;
mod pages;
mod participation;
#[cfg(not(target_arch = "wasm32"))]
mod placed_subcircuits;
mod plan_create;
mod plan_removal;
mod press_sweep;
mod qpsp_port_noise;
mod receipt_log;
mod refusals;
mod run_config_chip;
mod run_host;
mod run_set;
mod runs_tab;
mod s_parameter_ports;
pub(super) mod saved_outputs;
#[cfg(not(target_arch = "wasm32"))]
mod saved_plan;
mod setup_tab;
mod shared_variables;
#[cfg(not(target_arch = "wasm32"))]
mod simulated_cell;
mod stage;
mod statement;
mod studio;
mod tests_rail;
#[cfg(not(target_arch = "wasm32"))]
mod touchstone_block;
mod transient_checkpoint_exchange;
mod variable_import;
mod variables_page;
mod variables_resolve;
mod verify;
mod verify_fixtures;
mod verify_yield;
mod workflow_dialogs;
mod workload_coherence;
