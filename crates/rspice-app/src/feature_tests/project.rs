//! The project feature's behaviour, observed through a whole application.

mod browser_autosave;
mod builtin_models;
mod cellview_manager;
mod check_and_save;
mod check_and_save_validation;
mod checkpoint_restore;
mod checkpoint_store;
mod configuration_binding;
mod configuration_dialogs;
mod configuration_editing;
mod configuration_inspector;
mod configuration_page;
mod configuration_tables;
mod configuration_transactions;
mod dependencies;
mod dropped;
mod edit_work;
mod examples;
mod file_workflow;
mod frame_work;
mod landing;
mod launcher;
mod library_changes;
mod library_configuration_frames;
mod library_deletion;
mod library_folders;
mod library_inspector;
mod library_keyboard;
mod library_page;
mod library_recovery;
mod library_transfers;
mod library_undo;
mod narrow;
mod new_cell;
mod new_project;
mod new_project_fields;
mod new_view;
mod overview;
mod overview_rows;
mod plan_configuration;
mod project_autosave;
mod project_inspector;
mod project_workflow;
mod properties;
mod publication;
mod read_only_open;
mod readers_words;
mod recovery_comparison;
mod recovery_frames;
#[cfg(not(target_arch = "wasm32"))]
mod renamed_outside;
#[cfg(not(target_arch = "wasm32"))]
mod results_save;
mod revision_history;
#[cfg(not(target_arch = "wasm32"))]
mod run_results;
mod steps;
mod subject_status;
mod surface;
mod technology_dialog;
#[cfg(not(target_arch = "wasm32"))]
mod unsaved_work;

use crate::workbench::app::RSpiceApp;
use crate::workbench::commands::vocabulary::command_registry;
use rspice_app_project::workbench::project::ProjectFeature;
use rspice_app_project::workbench::surfaces::project::library_publication;
use rspice_app_workbench::workbench::framework::feature::{Cx, LowerHandles, Peers};

/// Runs `call` in the project feature's context over `app`, lending it the
/// application's parts as the frame does.
fn with_cx<R>(app: &mut RSpiceApp, call: impl FnOnce(&mut Cx<'_, ProjectFeature>) -> R) -> R {
    let handles = LowerHandles {
        export_io: app.export_workflow_io.as_ref(),
        run_controller: &mut app.simulation_controller,
        symbols: app.symbol_library.as_ref(),
    };
    let state = &mut app.state;
    call(&mut Cx::new(
        &mut *state.project,
        &mut [],
        &mut state.model,
        &mut *state.workbench,
        &mut state.platform,
        &mut state.runs,
        handles,
        Peers::new(
            Some(&mut *state.design),
            Some(&*state.cloud),
            Some(&*state.hardcopy),
            Some(&mut *state.results),
            Some(&*state.code),
            Some(&*state.models),
        ),
        command_registry(),
    ))
}

/// What the status bar, the Console and the drawing show: a catalog change
/// handed to the shell ends showing what the change carried out in place
/// did.
fn shown(app: &crate::workbench::RSpiceApp) -> (Option<String>, Vec<String>, String) {
    (
        app.state.prompt_text().map(str::to_owned),
        app.state
            .model
            .log_buffer
            .entries()
            .map(|entry| entry.message.clone())
            .collect(),
        app.state.model.workspace.content.active_view.display_path(),
    )
}

/// What a catalog change published: the project's library receipts, the
/// catalog's revision and the design's execution epoch.
fn published(
    app: &crate::workbench::RSpiceApp,
) -> (
    Vec<(rspice_app_state::state::ProjectLibraryMutation, u64)>,
    u64,
    u64,
) {
    let model = &app.state.model;
    (
        model
            .workspace
            .content
            .project
            .library_mutation_audit()
            .iter()
            .map(|receipt| {
                (
                    receipt.mutation().clone(),
                    receipt.target_library_revision(),
                )
            })
            .collect(),
        model.library_manager.revision(),
        model.design_execution_epoch,
    )
}

/// Beside what [`shown`] holds, the workspace in front, whether the
/// Verilog-A receipt is kept, and the documents a creation seeded.
fn in_front(
    app: &crate::workbench::RSpiceApp,
) -> (
    rspice_app_state::workbench::workspace::Workspace,
    bool,
    Vec<String>,
) {
    let mut buffers = app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    buffers.sort();
    (
        app.state.workbench.workspace,
        app.state.code.source_editing.veriloga.receipt.is_some(),
        buffers,
    )
}
