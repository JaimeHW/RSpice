//! Canonical state and behavior for the Netlist workspace's source documents
//! and the Verilog-A sources Design edits.
//!
//! The visual surface composes these contracts; it does not own source text,
//! provenance, validation identity, or document transitions. Keeping those
//! concerns here makes native and browser behavior identical and prevents an
//! asynchronous file or validation response from being applied to newer text.

#[cfg(not(target_arch = "wasm32"))]
pub mod disk_changes;
mod editor;
mod find_in_files;
mod language_services;
mod page;
mod source_edit_history;
mod source_files;
mod source_navigation;
mod veriloga;
mod veriloga_assist;
mod veriloga_catalog;
mod veriloga_compiles;
mod veriloga_format;
mod veriloga_inspector;
mod veriloga_interface;
mod veriloga_live_check;
mod veriloga_reading;
use rspice_simulation::project_veriloga::build_profile as veriloga_profile;

pub use editor::{
    EditorFindings, SourceEditorDiagnostic, SourceEditorLanguage, SourceEditorSeverity,
    show_code_document_interaction_versioned,
};
pub use editor::{
    FoundIn, IncludedFinding, ProblemStep, VerilogASourceContext, problem_at_caret_announcement,
    problem_step_announcement, problem_step_index, queue_problem_step, release_closed_code_editors,
    reveal_source_location, severity_title, show_veriloga_document_versioned, take_problem_step,
};
pub use find_in_files::list_matches_in_bundle;
pub use language_services::{
    LanguageServiceIndex, SourceLanguageToolsState, commit_language_rename, extent_words,
    format_language_document, open_language_tools_in_bundle,
};
pub(crate) use page::VerilogAHeaderView;
pub use page::{
    PendingVerilogACompile, SourceEditingState, SourceFileDialogState, VerilogACompileOutcome,
    VerilogAFileSelection, VerilogAImportFormState, VerilogAWorkbenchState,
};
pub use source_files::{beside_root, from_root_folder};
pub use source_files::{
    commit_source_file_dialog, open_source_file_dialog, open_source_file_dialog_in_bundle,
    read_only_reason, source_bundle_contains_document, source_bundle_document_is_editable_in,
    source_bundle_takes_typing, source_document_is_editable, source_file_mutation_block_reason,
    source_file_mutation_block_reason_in, standing_block_reason, veriloga_include_hosts,
};
pub(crate) use source_navigation::{
    SourceIndexCache, SourceNavigation, SourceOutlineGroup, builtin_header, document_navigation,
};
pub use veriloga::{
    PickedSource, SelectedVerilogASource, active_veriloga_file_path, cancel_veriloga_compile,
    close_veriloga_import_form, front_veriloga_module, import_dropped_veriloga_sources,
    invalidate_veriloga_evidence, project_bundle_closure_for_provenance,
    replace_selected_veriloga_file, request_veriloga_compile, request_veriloga_import_locate,
    selected_veriloga_editor_snapshot_in, selected_veriloga_source_in, viewed_veriloga_header,
    writable_libraries, write_veriloga_build_profile,
};
#[cfg(any(test, feature = "test-support"))]
pub use veriloga::{complete_veriloga_file_pick, complete_veriloga_files_pick};
pub use veriloga::{consume_veriloga_compile_request, poll_veriloga_compile, poll_veriloga_import};
pub use veriloga::{read_veriloga_files, read_veriloga_files_when_due};
pub use veriloga_compiles::{
    VerilogACompiles, VerilogAModuleCompile, VerilogAModuleFindings, VerilogAModuleKey,
    VerilogAModuleOutcome, VerilogAModuleRecord, VerilogAModuleStanding, WaitingVerilogACompile,
};
#[cfg(any(test, feature = "test-support"))]
pub use veriloga_inspector::veriloga_diagnostics;
pub use veriloga_inspector::{
    show_veriloga_inspector, veriloga_compile_status, veriloga_current_diagnostics,
    veriloga_receipt, veriloga_standing,
};
#[cfg(any(test, feature = "test-support"))]
pub use veriloga_interface::VerilogASymbolDrift;
pub use veriloga_interface::{
    VerilogACellSymbol, VerilogAInterfaceFinding, interface_change_text, interface_check_finding,
    interface_finding, interface_held_text, reconciled_symbol, refresh_symbol_standing,
    refresh_undeclared_module, sentence_names, symbol_drift_text, symbol_standing,
};
pub(crate) use veriloga_live_check::drive_veriloga_live_check;
pub(crate) use veriloga_reading::{
    elsewhere_findings_for, file_reading_for, step_to_problem_in_next_file,
};

/// What the source feature holds beside its state: the project its state
/// was built for, so a project replaced under it is noticed.
#[derive(Debug, Default)]
pub struct SourceHandles {
    pub project_id: crate::product::ProjectId,
}

/// What the source editing operations read and change, lent for the one
/// call: the source documents' state, the deck's, the model, the session,
/// the platform's state, and the run tier with its controller and the
/// export IO.
pub struct SourceEditingParts<'a> {
    pub code: &'a mut SourceEditingState,
    pub netlist: &'a mut crate::workbench::documents::netlist_document::NetlistDocumentState,
    pub model: &'a mut rspice_app_state::workbench::app_state::model::Model,
    pub wb: &'a mut rspice_app_workbench::workbench::state::WorkbenchSession,
    pub platform: &'a rspice_app_services::workbench::slots::platform::PlatformState,
    pub runs: &'a mut rspice_app_runs::workbench::slots::runs::RunsState,
    pub run_controller: &'a mut rspice_app_runs::simulation::SimulationController,
    pub export_io:
        &'a dyn rspice_app_services::workbench::workflows::export_workflow::ExportWorkflowIo,
}

/// The cell view whose Verilog-A source a deck's `.veriloga` locator names.
///
/// A deck reaches a module through the key its bundle derives, so the key is
/// read back to the bundle and the bundle to the view that owns it. A key
/// written before the module's bytes changed still names the view: it says
/// whose source the deck meant, which is what opening it needs.
pub(crate) fn veriloga_dependency_view(
    workspace: &crate::state::ProjectWorkspace,
    locator: &str,
) -> Option<crate::state::CellViewRef> {
    match workspace
        .content
        .project_sources
        .veriloga_bundle_for_source_key(workspace.content.project.id(), locator)?
        .owner()
    {
        crate::state::ProjectSourceOwner::CellView { reference } => Some(reference.clone()),
        crate::state::ProjectSourceOwner::ProjectWide => None,
    }
}

/// Whether the Design workspace is showing a Verilog-A cell view, which is
/// where that view's editor lives.
pub(crate) fn design_hosts_veriloga(
    shown: crate::workbench::state::Workspace,
    workspace: &crate::state::ProjectWorkspace,
) -> bool {
    shown == crate::workbench::state::Workspace::Design
        && workspace.content.active_view_is_hdl_source()
}

/// The bundle file a language page is showing.
///
/// Selection is optional state: a page that has never had a file chosen shows
/// the bundle root. The navigator, the document well, and the lifecycle dialog
/// must agree on which file that is, so they all read it here.
///
/// A Verilog-A selection names its bundle, so a file chosen in one cell view
/// is never read as the selection of another that happens to share the path.
pub(crate) fn active_bundle_path(
    workspace: &crate::state::ProjectWorkspace,
    code: &SourceEditingState,
) -> Option<String> {
    let bundle = workspace.active_source_bundle();
    let explicit = code
        .veriloga
        .selected_file
        .as_ref()
        .filter(|selection| {
            bundle.is_some_and(|bundle| {
                selection.bundle_id == bundle.id() && bundle.contains_file(&selection.logical_path)
            })
        })
        .map(|selection| selection.logical_path.clone());
    explicit.or_else(|| bundle.map(|bundle| bundle.root().logical_path().to_owned()))
}

/// The id the document well gives the editor showing this bundle file.
///
/// It has to match what the well constructs, including the bundle identity the
/// Verilog-A well mixes in, or a reveal request lands on an editor that is not
/// on screen and the caller silently does nothing. One owner, so a navigator
/// row and a search result cannot disagree about where they are pointing.
pub fn source_editor_id(bundle_id: crate::state::ProjectSourceId, logical_path: &str) -> egui::Id {
    egui::Id::new(("workbench.veriloga.source", bundle_id, logical_path))
}

/// Choose `logical_path` of the bundle in front of the reader, and report the
/// bundle it belongs to so a caller can address the editor that will show it.
///
/// A built-in header open in the editor well gives way to it: choosing a file
/// is choosing to edit. `None` means this project holds no active bundle for
/// `language`, which is the honest answer when a finding outlived its source.
pub fn select_source_document(
    workspace: &crate::state::ProjectWorkspace,
    code: &mut SourceEditingState,
    logical_path: &str,
) -> Option<crate::state::ProjectSourceId> {
    let bundle_id = workspace
        .active_source_bundle()
        .map(crate::state::ProjectSourceBundle::id)?;
    code.veriloga.viewed_header = None;
    code.veriloga.selected_file = Some(page::VerilogAFileSelection {
        bundle_id,
        logical_path: logical_path.to_owned(),
    });
    Some(bundle_id)
}

#[cfg(test)]
mod tests {
    /// Verilog-A has no source of its own outside a cell view: with no
    /// Verilog-A view active there is no Verilog-A bundle in front of the
    /// reader, and with one active it is that view's.
    #[test]
    fn the_veriloga_source_in_front_is_the_active_cell_views_or_none() {
        let mut workspace = crate::state::ProjectWorkspace::default();
        assert_eq!(workspace.active_source_owner(), None);
        assert!(workspace.active_source_bundle().is_none());

        let reference = crate::state::CellViewRef::new("behavioral", "gain", "veriloga");
        workspace.open_view(reference.clone(), crate::state::ViewType::VerilogA);
        assert_eq!(
            workspace.active_source_owner(),
            Some(crate::state::ProjectSourceOwner::cell_view(reference))
        );
    }
}
