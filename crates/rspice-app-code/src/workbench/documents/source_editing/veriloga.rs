//! Governed in-memory Verilog-A compilation for the sources Design edits.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use std::sync::{Arc, mpsc};
use std::time::Duration;

use rspice_veriloga::RuntimeCompileReport;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::{ProjectSourceBundle, ProjectSourceFile, ProjectSourceId, ProjectSourceOwner};
use crate::workbench::MessageId;
use rspice_app_workbench::workbench::state::WorkbenchSession;

use crate::workbench::documents::source_editing::SourceEditingParts;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_app_state::workbench::app_state::model::{
    CompileRecordInputs, compile_record, diagnostic_capacity_failure, receipt_from_report,
    with_interface_outcome,
};
use rspice_simulation::project_veriloga::VerilogASourceOperationToken;

use super::{
    PendingVerilogACompile, SourceEditingState, SourceEditorDiagnostic, SourceEditorSeverity,
    VerilogACompileOutcome,
};
use crate::state::code_diagnostics::SourceDiagnosticCollection;

/// The exact project-owned Verilog-A closure selected by the current editor:
/// the active Verilog-A cell view, the bundle that serves it, which it owns
/// or shares with the views of the file's other modules, and the module that
/// view binds.
#[derive(Debug, Clone)]
pub struct SelectedVerilogASource {
    pub(super) view: crate::state::CellViewRef,
    pub(super) bundle: Arc<ProjectSourceBundle>,
    pub(super) selected_module: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SelectedVerilogAEditorSnapshot {
    selected: SelectedVerilogASource,
    active_path: String,
    selection_was_invalid: bool,
}

impl SelectedVerilogAEditorSnapshot {
    pub fn bundle_id(&self) -> ProjectSourceId {
        self.selected.bundle().id()
    }

    pub fn active_path(&self) -> &str {
        &self.active_path
    }

    pub(crate) const fn selection_was_invalid(&self) -> bool {
        self.selection_was_invalid
    }
}

impl SelectedVerilogASource {
    /// The cell view the source is selected for: its module's view, which
    /// for a shared source need not be the bundle's owner.
    pub fn view(&self) -> &crate::state::CellViewRef {
        &self.view
    }

    pub fn bundle(&self) -> &ProjectSourceBundle {
        &self.bundle
    }

    pub fn document(&self) -> &crate::state::ProjectSourceDocument {
        self.bundle.root()
    }

    pub fn selected_module(&self) -> Option<&str> {
        self.selected_module.as_deref()
    }

    pub fn token(&self, project_id: crate::product::ProjectId) -> VerilogASourceOperationToken {
        VerilogASourceOperationToken::capture(project_id, self.bundle(), self.selected_module())
    }

    /// [`Self::token`], with the digest `compiles` keeps of the text at its
    /// revision: what a frame asks, without hashing the text again.
    pub fn token_in(
        &self,
        project_id: crate::product::ProjectId,
        compiles: &super::VerilogACompiles,
    ) -> VerilogASourceOperationToken {
        VerilogASourceOperationToken {
            project_id,
            bundle_id: self.bundle.id(),
            revision: self.bundle.revision().get(),
            closure_digest: compiles.digest_of(&self.bundle),
            requested_module_digest: self
                .selected_module()
                .map(rspice_simulation::project_veriloga::veriloga_selected_module_digest),
        }
    }

    pub fn matches_token(
        &self,
        project_id: crate::product::ProjectId,
        token: VerilogASourceOperationToken,
    ) -> bool {
        self.token(project_id) == token
    }
}

/// The Verilog-A source of the cell view in front, with the module it
/// selects, read from the model.
pub fn selected_veriloga_source_in(model: &Model) -> Result<SelectedVerilogASource, String> {
    let no_view = || "Open a Verilog-A cell view to work on its source.".to_owned();
    let owner = model.workspace.active_source_owner().ok_or_else(no_view)?;
    let ProjectSourceOwner::CellView { reference } = &owner else {
        return Err(no_view());
    };
    // A view that names no module yet is still its author's to edit: until
    // its source parses, it has no module to name.
    let selected_module = match bound_module_of(model, reference) {
        Ok(module) => Some(module),
        Err(_) if view_names_no_module(model, reference) => None,
        Err(error) => return Err(error),
    };
    let bundle = model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&owner)
        .ok_or_else(|| {
            format!(
                "{} has no project-owned Verilog-A source bundle.",
                reference.display_path()
            )
        })?;
    let bundle = shared_bundle(model, bundle)?;
    Ok(SelectedVerilogASource {
        view: reference.clone(),
        bundle,
        selected_module,
    })
}

/// The module of the Verilog-A view in front, read without taking a copy of
/// its source: what the compile controls ask about every frame.
pub fn front_veriloga_module(model: &Model) -> Option<super::VerilogAModuleKey> {
    let owner = model.workspace.active_source_owner()?;
    let ProjectSourceOwner::CellView { reference } = &owner else {
        return None;
    };
    let bundle_id = model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&owner)?
        .id();
    let module = bound_module_of(model, reference).ok();
    Some(super::VerilogAModuleKey { bundle_id, module })
}

/// What one bundle in the registry is, as far as a copy of it taken earlier
/// can tell without reading its text: the project, the bundle and its
/// revision, where and how long its root's text is, and a digest of what
/// can change in a bundle without its revision.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BundleStanding {
    project: crate::product::ProjectId,
    bundle: ProjectSourceId,
    revision: u64,
    root: (usize, usize),
    rest: u64,
}

impl BundleStanding {
    fn of(model: &Model, bundle: &ProjectSourceBundle) -> Self {
        use std::hash::{Hash, Hasher};

        let root = bundle.root().content();
        // A file's own revision, the views the bundle is shared with, its
        // owner and build profile, whether it is validated and the compile
        // attempts kept with it all change without the bundle's revision.
        let mut rest = std::collections::hash_map::DefaultHasher::new();
        bundle.root().revision().get().hash(&mut rest);
        for file in bundle.files() {
            file.logical_path().hash(&mut rest);
            file.revision().get().hash(&mut rest);
        }
        bundle.shared_with().hash(&mut rest);
        bundle.owner().hash(&mut rest);
        bundle.build_profile_path().hash(&mut rest);
        bundle.validated_identity().is_some().hash(&mut rest);
        bundle.qualifications().len().hash(&mut rest);
        bundle
            .qualifications()
            .last()
            .map(|attempt| attempt.attempt_id)
            .hash(&mut rest);
        Self {
            project: model.workspace.content.project.id(),
            bundle: bundle.id(),
            revision: bundle.revision().get(),
            root: (root.as_ptr() as usize, root.len()),
            rest: rest.finish(),
        }
    }
}

/// The bundle the views in front read, shared while it stands as it did:
/// the editor, its bars and the rails ask for the source in front every
/// frame, and a copy and a validation of a large source each time would
/// cost every frame its length.
fn shared_bundle(
    model: &Model,
    bundle: &ProjectSourceBundle,
) -> Result<Arc<ProjectSourceBundle>, String> {
    thread_local! {
        static SHARED: std::cell::RefCell<Option<(BundleStanding, Arc<ProjectSourceBundle>)>> =
            const { std::cell::RefCell::new(None) };
    }
    let standing = BundleStanding::of(model, bundle);
    SHARED.with(|shared| {
        if let Some((_, held)) = shared
            .borrow()
            .as_ref()
            .filter(|(held, _)| *held == standing)
        {
            return Ok(Arc::clone(held));
        }
        bundle
            .validate()
            .map_err(|error| format!("The selected Verilog-A source bundle is invalid: {error}"))?;
        let copy = Arc::new(bundle.clone());
        *shared.borrow_mut() = Some((standing, Arc::clone(&copy)));
        Ok(copy)
    })
}

/// The module the Verilog-A view at `reference` binds, as the hierarchy
/// resolves it, remembered while the view's binding and its source stand
/// as they did: the resolution digests the whole source, and the views in
/// front ask for it every frame.
fn bound_module_of(model: &Model, reference: &crate::state::CellViewRef) -> Result<String, String> {
    type Key = (
        crate::state::CellViewRef,
        Option<BundleStanding>,
        Vec<Option<String>>,
    );
    thread_local! {
        static BOUND: std::cell::RefCell<Option<(Key, Result<String, String>)>> =
            const { std::cell::RefCell::new(None) };
    }
    let found = model
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| Some((cell, cell.get_view(&reference.view)?)));
    let names = found.map_or_else(Vec::new, |(cell, view)| {
        let mut names = vec![Some(format!("{:?}", view.view_type))];
        for metadata in [&view.metadata, &cell.metadata] {
            for key in ["veriloga.module", "netlist.module"] {
                names.push(metadata.get(key).cloned());
            }
        }
        names
    });
    let standing = model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
        .map(|bundle| BundleStanding::of(model, bundle));
    let key = (reference.clone(), standing, names);
    BOUND.with(|bound| {
        if let Some((_, answer)) = bound.borrow().as_ref().filter(|(held, _)| *held == key) {
            return answer.clone();
        }
        let answer = crate::state::workspace::project_veriloga_binding_for_view(
            &model.workspace,
            &model.library_manager,
            reference,
        )
        .map(|binding| binding.selected_module().to_owned());
        *bound.borrow_mut() = Some((key, answer.clone()));
        answer
    })
}

/// Whether the Verilog-A view at `reference` exists and states no module.
fn view_names_no_module(model: &Model, reference: &crate::state::CellViewRef) -> bool {
    model
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| Some((cell, cell.get_view(&reference.view)?)))
        .is_some_and(|(cell, view)| {
            view.view_type.is_hdl_source()
                && crate::state::workspace::metadata_value(
                    [&view.metadata, &cell.metadata],
                    &["veriloga.module", "netlist.module"],
                )
                .is_none()
        })
}

/// The open Verilog-A view's source and the file its editor shows, read
/// from the model and the source editing state alone.
pub fn selected_veriloga_editor_snapshot_in(
    model: &Model,
    code: &SourceEditingState,
) -> Result<SelectedVerilogAEditorSnapshot, String> {
    let selected = selected_veriloga_source_in(model)?;
    let explicit = code.veriloga.selected_file.as_ref();
    let selection_was_invalid = explicit.is_some_and(|selection| {
        selection.bundle_id != selected.bundle().id()
            || !selected.bundle().contains_file(&selection.logical_path)
    });
    let active_path = explicit
        .filter(|selection| {
            selection.bundle_id == selected.bundle().id()
                && selected.bundle().contains_file(&selection.logical_path)
        })
        .map(|selection| selection.logical_path.clone())
        .unwrap_or_else(|| selected.document().logical_path().to_owned());
    Ok(SelectedVerilogAEditorSnapshot {
        selected,
        active_path,
        selection_was_invalid,
    })
}

mod import;

#[cfg(test)]
use import::add_bundle_file;
pub use import::poll_veriloga_import;
pub use import::{
    PickedSource, close_veriloga_import_form, commit_veriloga_source_replacement,
    import_dropped_veriloga_sources, request_veriloga_add_files, request_veriloga_import_locate,
    request_veriloga_source_replacement, writable_libraries,
};
#[cfg(any(test, feature = "test-support"))]
pub use import::{complete_veriloga_file_pick, complete_veriloga_files_pick};

pub fn active_veriloga_file_path(
    code: &SourceEditingState,
    selected: &SelectedVerilogASource,
) -> String {
    code.veriloga
        .selected_file
        .as_ref()
        .filter(|selection| selection.bundle_id == selected.bundle().id())
        .and_then(|selection| {
            selected
                .bundle()
                .contains_file(&selection.logical_path)
                .then(|| selection.logical_path.clone())
        })
        .unwrap_or_else(|| selected.document().logical_path().to_owned())
}

/// The built-in header the editor well shows in place of `active_path` of
/// `bundle_id`, by its canonical identity and exact text, when one is open.
pub fn viewed_veriloga_header(
    state: &super::page::VerilogAWorkbenchState,
    bundle_id: ProjectSourceId,
    active_path: &str,
) -> Option<(&'static str, &'static str)> {
    state
        .viewed_header
        .as_ref()
        .filter(|header| {
            header.bundle_id == bundle_id
                && crate::state::project_source_paths_equal(&header.over, active_path)
        })
        .and_then(|header| super::builtin_header(header.identity))
}

/// Record that `bundle_id` changed: a compile of its old text still running
/// is stopped, the project has unsaved source, and the cell view that owns
/// the bundle — whose document the bundle is part of — says so on its tab.
///
/// A save clears the tab the way it clears a schematic's: the lifecycle
/// registry fingerprints a cell view's bundle as part of that view's document,
/// so publishing the bundle publishes the view and the registry marks it
/// clean.
pub fn invalidate_veriloga_evidence(
    parts: &mut SourceEditingParts<'_>,
    bundle_id: ProjectSourceId,
) {
    invalidate_veriloga_evidence_in(parts.model, parts.code, bundle_id);
}

/// [`invalidate_veriloga_evidence`], over the model and the Verilog-A
/// editor's state.
pub(crate) fn invalidate_veriloga_evidence_in(
    model: &mut Model,
    code: &mut SourceEditingState,
    bundle_id: ProjectSourceId,
) {
    mark_bundle_unsaved(model, bundle_id);
    code.veriloga.source_changed(bundle_id);
}

/// The persisted bundle changed: the project has unsaved source, and so does
/// each cell view the bundle serves, whose tab says so.
fn mark_bundle_unsaved(model: &mut Model, bundle_id: ProjectSourceId) {
    let content = &mut model.workspace.content;
    content.project_sources_dirty = true;
    let views = content
        .project_sources
        .get_bundle(bundle_id)
        .map(|bundle| bundle.cell_views().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    for open in content
        .open_views
        .iter_mut()
        .filter(|open| views.contains(&open.reference))
    {
        open.dirty = true;
    }
}

/// Replace one file's exact UTF-8 bytes only when the same bundle identity is
/// still active. The registry performs the edit transaction on a clone,
/// increments the bundle revision, invalidates validation evidence, and
/// commits only after the complete closure remains valid.
pub fn replace_selected_veriloga_file(
    parts: &mut SourceEditingParts<'_>,
    expected: &SelectedVerilogASource,
    logical_path: &str,
    contents: String,
) -> Result<bool, String> {
    replace_selected_veriloga_file_in(parts.model, parts.code, expected, logical_path, contents)
}

/// [`replace_selected_veriloga_file`], over the model and the Code
/// workspace's runtime state alone.
pub(crate) fn replace_selected_veriloga_file_in(
    model: &mut Model,
    code: &mut SourceEditingState,
    expected: &SelectedVerilogASource,
    logical_path: &str,
    contents: String,
) -> Result<bool, String> {
    let current = selected_veriloga_source_in(model)?;
    let project_id = model.workspace.content.project.id();
    if !current.matches_token(project_id, expected.token(project_id)) {
        return Err(
            "The active Verilog-A source changed before this edit could be committed.".to_owned(),
        );
    }
    let changed = model
        .workspace
        .content
        .project_sources
        .replace_bundle_file_content(current.bundle().id(), logical_path, contents)
        .map_err(|error| error.to_string())?;
    if changed {
        invalidate_veriloga_evidence_in(model, code, current.bundle().id());
    }
    Ok(changed)
}

/// Ask for a compile of the module in front of the reader.
///
/// Compile asks nothing and is never refused because another compile runs:
/// the module waits its turn, and is compiled from its text as it stands
/// when its turn comes. A source on the compiler's built-in defaults stays
/// on them: a build profile document is written when its settings are
/// changed, never by compiling.
pub fn request_veriloga_compile(parts: &mut SourceEditingParts<'_>) -> Result<(), String> {
    let selected = selected_veriloga_source_in(parts.model)?;
    let resolved = super::veriloga_profile::resolve_veriloga_build_profile(selected.bundle())?;
    let entry_modules = &resolved.profile.entry_modules;
    if let Some(module) = selected.selected_module()
        && !entry_modules.is_empty()
        && !entry_modules.iter().any(|entry| entry == module)
    {
        return Err(format!(
            "Selected module '{module}' is not declared by the Verilog-A build profile."
        ));
    }
    let key = super::VerilogAModuleKey::of(&selected);
    parts.code.veriloga.compiles.ask(selected.view, key);
    Ok(())
}

/// Write `profile` as the build profile of the bundle `expected` names, while
/// that bundle is still exactly what it was: over the profile document it
/// holds, as any edit of a source file is made, or as a new profile document
/// when it holds none yet. Returns whether anything changed.
pub fn write_veriloga_build_profile(
    model: &mut Model,
    code: &mut SourceEditingState,
    expected: &SelectedVerilogASource,
    profile: &super::veriloga_profile::VerilogABuildProfile,
) -> Result<bool, String> {
    let current = super::veriloga_profile::resolve_veriloga_build_profile(expected.bundle())?;
    match current.logical_path {
        Some(path) => {
            replace_selected_veriloga_file_in(model, code, expected, &path, profile.to_toml()?)
        }
        None => {
            let project_id = model.workspace.content.project.id();
            if !selected_veriloga_source_in(model)?
                .matches_token(project_id, expected.token(project_id))
            {
                return Err(
                    "The active Verilog-A source changed before its build profile could be written."
                        .to_owned(),
                );
            }
            add_build_profile_document(model, code, expected, profile).map(|_| true)
        }
    }
}

/// Add `profile` to `selected`'s bundle as its build-profile document, at the
/// first free path under `.rspice/`. Returns the path it was written at.
fn add_build_profile_document(
    model: &mut Model,
    code: &mut SourceEditingState,
    selected: &SelectedVerilogASource,
    profile: &super::veriloga_profile::VerilogABuildProfile,
) -> Result<String, String> {
    let base = ".rspice/veriloga-build";
    let path = (1_u32..=10_000)
        .map(|index| {
            if index == 1 {
                format!("{base}.toml")
            } else {
                format!("{base}-{index}.toml")
            }
        })
        .find(|path| !selected.bundle().contains_file(path))
        .ok_or_else(|| "Could not allocate a portable Verilog-A build-profile path.".to_owned())?;
    let file =
        ProjectSourceFile::try_new(&path, profile.to_toml()?).map_err(|error| error.to_string())?;
    model
        .workspace
        .content
        .add_project_source_bundle_build_profile_file(
            selected.bundle().id(),
            selected.bundle().root().logical_path(),
            file,
        )
        .map_err(|error| error.to_string())?;
    invalidate_veriloga_evidence_in(model, code, selected.bundle().id());
    Ok(path)
}

/// Compile `selected`, the closure a Compile request took at its click.
/// Native builds use an operating-system thread; browser builds dispatch the
/// same sealed bundle to a dedicated module worker so compilation never stalls
/// egui's event/rendering thread.
fn start_veriloga_compile(
    model: &Model,
    code: &mut SourceEditingState,
    deck: Option<rspice_app_runs::simulation::ManualDeck<'_>>,
    selected: SelectedVerilogASource,
    repaint: &egui::Context,
) {
    if code.veriloga.compiles.running.is_some() {
        return;
    }
    let key = super::VerilogAModuleKey::of(&selected);
    let token = selected.token(model.workspace.content.project.id());
    // A design may instantiate the SPICE cells of the netlist its project's
    // run would build, and keeps the min:typ:max values it selects: a manual
    // deck's as its run expands it, else the configured design's. While that
    // netlist cannot be built the design is compiled against no cells and
    // under the typical values, and a run compiles it again against and under
    // its own. A name nothing in the project defines stays undefined.
    let deck = {
        use crate::simulation::controller::{SimulationController, prepared_run};
        match model.simulation.execution.run_intent {
            crate::state::SimulationRunIntent::ManualDeck => {
                prepared_run::manual_source_inputs_in(model, deck)
                    .and_then(|manual| {
                        rspice_simulation::execution::preparation::manual_deck_hdl(
                            &prepared_run::run_preparation_inputs_in(
                                model,
                                code.veriloga
                                    .compiles
                                    .latest_receipt()
                                    .map(|receipt| &receipt.compilation),
                            ),
                            manual,
                        )
                    })
                    .ok()
            }
            crate::state::SimulationRunIntent::SimulateRunSet => {
                SimulationController::prepare_design_netlist_for_inspection(model)
                    .ok()
                    .map(|netlist| {
                        // Read under the limits its run reads it under.
                        use rspice_simulation::execution::run_memory::{
                            deck_limits, machine_memory,
                        };
                        rspice_simulation::project_veriloga::preparation::deck_hdl(
                            &netlist,
                            deck_limits(machine_memory()),
                        )
                    })
            }
        }
    };
    let delay_select = deck
        .as_ref()
        .map_or_else(Default::default, |(_, delay_select)| *delay_select);
    let cells = deck.map(|(cells, _)| Arc::<[_]>::from(cells));
    let (sender, receiver) = mpsc::channel();
    let pending = PendingVerilogACompile::new(key, token, receiver, cells.clone(), delay_select);
    let cancellation = pending.cancellation.clone();
    code.veriloga.compiles.running = Some(pending);

    let wake = repaint.clone();
    if let Err(error) = rspice_simulation::project_veriloga::compile_service::start_compile(
        Arc::unwrap_or_clone(selected.bundle),
        selected.selected_module,
        cells,
        delay_select,
        cancellation,
        sender.clone(),
        move || wake.request_repaint(),
    ) {
        let _ = sender.send(
            rspice_simulation::project_veriloga::compile_service::transport_failure_outcome(error),
        );
        repaint.request_repaint();
    }
}

/// Stop the compile of the module in front of the reader, running or
/// waiting, or else the one running. The module keeps the standing it had:
/// what its last finished compile proved is still proved.
pub fn cancel_veriloga_compile(
    model: &Model,
    code: &mut SourceEditingState,
    wb: &mut WorkbenchSession,
) {
    let compiles = &mut code.veriloga.compiles;
    let in_front = selected_veriloga_source_in(model)
        .ok()
        .map(|selected| super::VerilogAModuleKey::of(&selected))
        .filter(|key| compiles.compiling(key));
    let Some(key) = in_front.or_else(|| compiles.running().map(|running| running.key.clone()))
    else {
        return;
    };
    if compiles.cancel(&key) {
        let cancelled = wb
            .messages()
            .text(MessageId::VerilogACompileCancelledAnnouncement);
        wb.prompt(cancelled);
    }
}

/// A running compile's time as its status counts it: whole seconds, then
/// minutes and seconds.
pub(crate) fn compile_time_text(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds >= 60 {
        format!("{} min {:02} s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds} s")
    }
}

/// Start the next compile waiting, once none runs.
///
/// The frame loop starts it here, before any surface draws, with the context
/// the worker wakes when it answers. It compiles the module's text as it
/// stands now, and its result lands on that module wherever the reader is by
/// then.
pub fn consume_veriloga_compile_request(
    model: &Model,
    code: &mut SourceEditingState,
    deck: Option<rspice_app_runs::simulation::ManualDeck<'_>>,
    repaint: &egui::Context,
) {
    if code.veriloga.compiles.running.is_some() {
        return;
    }
    while let Some(waiting) = code.veriloga.compiles.waiting.pop_front() {
        // A source deleted, or broken past reading, while its compile waited
        // has nothing left to compile.
        let Some(selected) = waiting_source(model, &waiting) else {
            continue;
        };
        start_veriloga_compile(model, code, deck, selected, repaint);
        return;
    }
}

/// The source a waiting compile compiles: the module's text as it stands.
fn waiting_source(
    model: &Model,
    waiting: &super::WaitingVerilogACompile,
) -> Option<SelectedVerilogASource> {
    let bundle = model
        .workspace
        .content
        .project_sources
        .get_bundle(waiting.key.bundle_id)?;
    let bundle = shared_bundle(model, bundle).ok()?;
    Some(SelectedVerilogASource {
        view: waiting.view.clone(),
        bundle,
        selected_module: waiting.key.module.clone(),
    })
}

/// Take a finished compile in and keep it with its module.
///
/// The frame loop runs this every frame, so a result lands on its module
/// whatever is in front of the reader then. It is thrown away only when the
/// module's text changed while it ran, and the reader is told so.
pub fn poll_veriloga_compile(
    model: &mut Model,
    code: &mut SourceEditingState,
    wb: &mut WorkbenchSession,
) {
    code.veriloga
        .compiles
        .sync(&model.workspace.content.project_sources);
    model.refresh_veriloga_compile_log();
    if let Some(module) = code.veriloga.compiles.discarded_unannounced.take() {
        let discarded = wb.messages().format(
            MessageId::VerilogACompileDiscardedAnnouncement,
            &[("module", &module)],
        );
        wb.prompt(discarded);
    }
    let Some(pending) = code.veriloga.compiles.running.clone() else {
        return;
    };
    let received = pending
        .receiver
        .lock()
        .ok()
        .and_then(|receiver| match receiver.try_recv() {
            Ok(outcome) => Some(Ok(outcome)),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
            Err(mpsc::TryRecvError::Empty) => None,
        });
    let Some(received) = received else {
        return;
    };
    let duration = pending.started.elapsed();
    code.veriloga.compiles.running = None;

    // The module's text as it stands is what the result must be of. A
    // source deleted since has no module to keep it.
    let Some(bundle) = model
        .workspace
        .content
        .project_sources
        .get_bundle(pending.token.bundle_id)
        .filter(|_| pending.token.project_id == model.workspace.content.project.id())
        .cloned()
    else {
        return;
    };
    if bundle.closure_digest() != pending.token.closure_digest {
        code.veriloga.compiles.discarded_unannounced = Some(pending.module_name());
        return;
    }
    let landed = Landed {
        key: pending.key.clone(),
        token: pending.token,
        duration,
    };

    match received {
        Ok(VerilogACompileOutcome::Success(report)) => {
            let receipt = match receipt_from_report(
                pending.token,
                &report,
                Some(&bundle),
                pending.cells.as_deref(),
                pending.delay_select,
            ) {
                Ok(receipt) => receipt,
                Err(error) => {
                    let diagnostic = diagnostic_capacity_failure(pending.token, error);
                    let failure = Arc::new(
                        SourceDiagnosticCollection::try_new(vec![diagnostic]).unwrap_or_default(),
                    );
                    land_failure(model, code, wb, &bundle, landed, failure);
                    return;
                }
            };
            if let Err(error) = record_veriloga_qualification(
                model,
                &bundle,
                &landed,
                Some(&report),
                receipt.diagnostics.as_slice(),
            ) {
                model.record(
                    LogSeverity::Error,
                    LogSource::Studio,
                    format!("The compile succeeded, but its record could not be saved: {error}"),
                );
            }
            if let Err(error) = model
                .workspace
                .content
                .project_sources
                .mark_bundle_validated(pending.token.bundle_id)
            {
                model.record(
                    LogSeverity::Error,
                    LogSource::Studio,
                    format!(
                        "The compiler succeeded, but the source could not be marked validated: {error}"
                    ),
                );
                return;
            }
            // The ports become the interface of the view that selects the
            // module: for a shared source, that module's cell.
            let selecting = super::veriloga_interface::view_selecting_module(
                &model.library_manager,
                &bundle,
                report.abi.module_name.as_ref(),
            )
            .cloned();
            let receipt = match &selecting {
                Some(reference) => {
                    // Placed instances draw the module as it now stands,
                    // their wires on the pins they kept, in the same undo
                    // step as the cell.
                    let outcome = model.publish_compiled_interface(reference, &report, false);
                    if let crate::state::VerilogAInterfaceOutcome::Refused(reason) = &outcome {
                        model.record(
                            LogSeverity::Warning,
                            LogSource::Studio,
                            format!(
                                "The module compiled, but its ports did not become the cell's interface: {reason}."
                            ),
                        );
                    }
                    let place = crate::workbench::app_state::model::ModulePlace::of(
                        &bundle,
                        report.abi.module_name.as_ref(),
                    );
                    with_interface_outcome(receipt, reference, outcome, place)
                }
                None => receipt,
            };
            let compiled_findings = super::veriloga_inspector::counted_compile_findings(
                &receipt.diagnostics,
                wb.messages(),
            );
            code.veriloga.compiles.land(
                landed.key,
                super::VerilogAModuleCompile {
                    token: landed.token,
                    duration: Some(landed.duration),
                    outcome: super::VerilogAModuleOutcome::Compiled(Box::new(receipt)),
                },
            );
            model.record(
                LogSeverity::Info,
                LogSource::Studio,
                format!(
                    "Compiled {} in {}.",
                    report.abi.module_name,
                    rspice_app_state::workbench::app_state::model::compile_duration_text(
                        u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
                    ),
                ),
            );
            announce_compiled(wb, &report.abi, compiled_findings);
        }
        Ok(VerilogACompileOutcome::Failure(diagnostics)) => {
            let diagnostics = diagnostics
                .into_iter()
                .map(|diagnostic| {
                    let document_id = diagnostic
                        .source_path
                        .clone()
                        .unwrap_or_else(|| pending.token.bundle_id.to_string().into());
                    diagnostic.bind_validation(
                        document_id,
                        pending.token.revision,
                        pending.token.closure_digest.to_string(),
                    )
                })
                .collect();
            let failure = Arc::new(
                SourceDiagnosticCollection::try_new(diagnostics).unwrap_or_else(|error| {
                    SourceDiagnosticCollection::try_new(vec![diagnostic_capacity_failure(
                        pending.token,
                        error,
                    )])
                    .unwrap_or_default()
                }),
            );
            land_failure(model, code, wb, &bundle, landed, failure);
        }
        Err(()) => {
            let failure = Arc::new(
                SourceDiagnosticCollection::try_new(vec![
                    SourceEditorDiagnostic::current(
                        "rspice.veriloga.compiler-worker",
                        "VA-WORKER-STOPPED",
                        SourceEditorSeverity::Error,
                        "Compiler worker stopped unexpectedly",
                        "No compiler report was published; the source was not validated.",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                    .bind_validation(
                        pending.token.bundle_id.to_string(),
                        pending.token.revision,
                        pending.token.closure_digest.to_string(),
                    ),
                ])
                .unwrap_or_default(),
            );
            land_failure(model, code, wb, &bundle, landed, failure);
        }
    }
}

/// Which module a finished compile is of, of which text, and how long it
/// took.
struct Landed {
    key: super::VerilogAModuleKey,
    token: VerilogASourceOperationToken,
    duration: Duration,
}

/// Keep a refused compile with its module, in the session and in the
/// source's compile history, and say so on the status bar.
fn land_failure(
    model: &mut Model,
    code: &mut SourceEditingState,
    wb: &mut WorkbenchSession,
    bundle: &ProjectSourceBundle,
    landed: Landed,
    failure: Arc<SourceDiagnosticCollection>,
) {
    if let Err(error) =
        record_veriloga_qualification(model, bundle, &landed, None, failure.as_slice())
    {
        model.record(
            LogSeverity::Error,
            LogSource::Studio,
            format!(
                "The failed Verilog-A compile could not be added to the compile record: {error}"
            ),
        );
    }
    let errors = failure.summary().errors.max(1);
    model.record(
        LogSeverity::Error,
        LogSource::Studio,
        format!(
            "Compile of {} failed: {errors} {}, listed on the Console's Compile channel.",
            landed
                .key
                .module
                .as_deref()
                .unwrap_or_else(|| bundle.root().logical_path()),
            if errors == 1 { "error" } else { "errors" },
        ),
    );
    announce_compile_failed(wb, &failure);
    code.veriloga.compiles.land(
        landed.key,
        super::VerilogAModuleCompile {
            token: landed.token,
            duration: Some(landed.duration),
            outcome: super::VerilogAModuleOutcome::Failed(failure),
        },
    );
}

/// Say on the status bar what a passing compile made, where a screen reader
/// hears it too: "Compiled opamp_bhv: 5 ports, 5 parameters".
fn announce_compiled(
    workbench: &mut WorkbenchSession,
    abi: &rspice_veriloga::RuntimeAbiSummary,
    findings: Option<String>,
) {
    let messages = workbench.messages();
    let counted = |count: usize, one: MessageId, many: MessageId| {
        messages.format(
            if count == 1 { one } else { many },
            &[("count", &count.to_string())],
        )
    };
    let ports = counted(
        abi.formal_ports.len(),
        MessageId::VerilogAPortCountSingular,
        MessageId::VerilogAPortCount,
    );
    let parameters = counted(
        abi.parameters.len(),
        MessageId::VerilogAParameterCountSingular,
        MessageId::VerilogAParameterCount,
    );
    let mut arguments = vec![
        ("module", abi.module_name.to_string()),
        ("ports", ports),
        ("parameters", parameters),
    ];
    let template = match findings {
        None => MessageId::VerilogACompiledAnnouncement,
        Some(findings) => {
            arguments.push(("findings", findings));
            MessageId::VerilogACompiledWithFindingsAnnouncement
        }
    };
    let arguments = arguments
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect::<Vec<_>>();
    let announcement = messages.format(template, &arguments);
    workbench.prompt(announcement);
}

/// Say on the status bar that the compile was refused, and how many errors
/// refused it: "Compile failed: 2 errors".
fn announce_compile_failed(workbench: &mut WorkbenchSession, failure: &SourceDiagnosticCollection) {
    let messages = workbench.messages();
    let errors = failure.summary().errors.max(1);
    let errors = messages.format(
        if errors == 1 {
            MessageId::VerilogAErrorSingular
        } else {
            MessageId::VerilogAErrors
        },
        &[("count", &errors.to_string())],
    );
    let announcement = messages.format(
        MessageId::VerilogACompileFailedAnnouncement,
        &[("errors", &errors)],
    );
    workbench.prompt(announcement);
}

/// Keep a finished compile in its source's compile history, which is saved
/// with the project.
fn record_veriloga_qualification(
    model: &mut Model,
    bundle: &ProjectSourceBundle,
    landed: &Landed,
    report: Option<&RuntimeCompileReport>,
    diagnostics: &[SourceEditorDiagnostic],
) -> Result<u64, String> {
    let attempt = compile_record(
        bundle,
        CompileRecordInputs {
            report,
            diagnostics,
            selected_module: landed.key.module.as_deref(),
            duration: Some(landed.duration),
            trigger: crate::state::ProjectSourceCompileTrigger::Compile,
            passed: report.is_some(),
        },
    )?;
    model
        .workspace
        .content
        .append_project_source_qualification(bundle.id(), attempt)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
fn compile_selected_source(selected: &SelectedVerilogASource) -> VerilogACompileOutcome {
    rspice_simulation::project_veriloga::compile_service::compile_source(
        selected.bundle(),
        selected.selected_module(),
        None,
        Default::default(),
    )
}

/// The files a compile of `selected_module` of `bundle` reads and the
/// includes that reach them, for a generated netlist's provenance. Read by
/// the preprocessor alone, on the editor's thread, so no module is compiled
/// and no constant function runs.
pub fn project_bundle_closure_for_provenance(
    bundle: &ProjectSourceBundle,
    selected_module: &str,
) -> Result<rspice_veriloga::VirtualSourceClosure, String> {
    rspice_simulation::project_veriloga::project_bundle_source_closure(bundle, selected_module)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ViewType;
    use crate::state::{Cell, CellViewRef, Library, ProjectSourceDocument, View};
    use crate::workbench::code::{
        SourceFeature,
        tests::{SourceHarness, harness},
    };
    use rspice_app_state::workbench::app_state::model::compile_project_bundle_receipt;

    use super::super::veriloga_receipt;

    /// A `behavioral/<cell>/veriloga` view binding `module`, owning a
    /// one-file bundle at `root` that holds `source`.
    fn add_module_view(
        harness: &mut SourceHarness,
        cell_name: &str,
        root: &str,
        module: &str,
        source: &str,
    ) -> CellViewRef {
        if harness
            .model
            .library_manager
            .get_library("behavioral")
            .is_none()
        {
            harness
                .model
                .library_manager
                .add_library(Library::new("behavioral"));
        }
        let reference = CellViewRef::new("behavioral", cell_name, "veriloga");
        let mut view = View::new("veriloga", ViewType::VerilogA);
        view.metadata
            .insert("veriloga.module".to_owned(), module.to_owned());
        view.metadata
            .insert("veriloga.ports".to_owned(), r#"["p","n"]"#.to_owned());
        let library = harness
            .model
            .library_manager
            .get_library_mut("behavioral")
            .unwrap();
        let mut cell = Cell::new(cell_name);
        cell.add_view(view);
        library.add_cell(cell);
        let bundle = ProjectSourceBundle::try_new(
            ProjectSourceOwner::cell_view(reference.clone()),
            root,
            source,
            [],
            [],
        )
        .unwrap();
        harness
            .model
            .workspace
            .content
            .project_sources
            .insert_bundle(bundle)
            .unwrap();
        reference
    }

    /// A test app whose open Verilog-A view binds `module` over exactly
    /// `source`.
    fn module_source_with(module: &str, source: &str) -> SourceHarness {
        let mut harness = harness();
        harness.open_project_session();
        let reference = add_module_view(&mut harness, "legacy", "legacy.va", module, source);
        harness
            .model
            .workspace
            .open_view(reference, ViewType::VerilogA);
        harness
    }

    fn portless_module() -> SourceHarness {
        module_source_with("legacy", "module legacy; endmodule\n")
    }

    /// A compile of a source still on the compiler's built-in defaults writes
    /// them into the bundle as its build profile, and compiles the closure
    /// holding it: the request is taken after the write, not before.
    #[test]
    fn a_compile_request_leaves_a_source_on_its_defaults_without_a_build_profile() {
        let mut harness = portless_module();
        let before = selected_veriloga_source_in(&harness.model)
            .unwrap()
            .bundle()
            .revision();

        request_veriloga_compile(&mut SourceFeature::workspace_parts(&mut harness.cx())).unwrap();

        let asked = harness
            .state
            .source_editing
            .veriloga
            .compiles
            .waiting
            .front()
            .expect("the click asked for a compile")
            .key
            .clone();
        let bundle = harness
            .model
            .workspace
            .content
            .project_sources
            .get_bundle(asked.bundle_id)
            .unwrap();
        assert_eq!(bundle.revision(), before);
        assert!(bundle.build_profile_path().is_none());
    }

    /// A build profile written over the one a bundle holds is an ordinary
    /// edit of that document: the revision moves, the compile evidence goes,
    /// and the profile reads back as written.
    #[test]
    fn a_build_profile_is_written_over_the_document_the_bundle_holds() {
        let mut harness = portless_module();
        request_veriloga_compile(&mut SourceFeature::workspace_parts(&mut harness.cx())).unwrap();
        harness
            .state
            .source_editing
            .veriloga
            .compiles
            .waiting
            .clear();
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let revision = selected.bundle().revision();
        let mut profile =
            super::super::veriloga_profile::resolve_veriloga_build_profile(selected.bundle())
                .unwrap()
                .profile;
        profile.targets.generated_rust = true;

        assert!(
            write_veriloga_build_profile(
                &mut harness.model,
                &mut harness.state.source_editing,
                &selected,
                &profile,
            )
            .unwrap()
        );

        let after = selected_veriloga_source_in(&harness.model).unwrap();
        assert!(after.bundle().revision() > revision);
        assert!(
            after.bundle().build_profile_path().is_some(),
            "written over, not beside"
        );
        let resolved =
            super::super::veriloga_profile::resolve_veriloga_build_profile(after.bundle()).unwrap();
        assert_eq!(resolved.profile, profile);
        let stale = write_veriloga_build_profile(
            &mut harness.model,
            &mut harness.state.source_editing,
            &selected,
            &profile,
        )
        .expect_err("a write is bound to the closure it was made against");
        assert!(stale.contains("changed"), "{stale}");
    }

    #[test]
    fn qualification_history_is_append_only_without_changing_source_identity() {
        let mut harness = portless_module();
        request_veriloga_compile(&mut SourceFeature::workspace_parts(&mut harness.cx())).unwrap();
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let token = selected.token(harness.model.workspace.content.project.id());
        let revision = selected.bundle().revision();
        let closure_digest = selected.bundle().closure_digest();
        let VerilogACompileOutcome::Success(report) = compile_selected_source(&selected) else {
            panic!("legacy source must compile")
        };
        let receipt = receipt_from_report(
            token,
            &report,
            Some(selected.bundle()),
            None,
            Default::default(),
        )
        .unwrap();

        let landed = Landed {
            key: super::super::VerilogAModuleKey::of(&selected),
            token,
            duration: Duration::from_millis(40),
        };
        let first = record_veriloga_qualification(
            &mut harness.model,
            selected.bundle(),
            &landed,
            Some(&report),
            receipt.diagnostics.as_slice(),
        )
        .unwrap();
        let second = record_veriloga_qualification(
            &mut harness.model,
            selected.bundle(),
            &landed,
            Some(&report),
            receipt.diagnostics.as_slice(),
        )
        .unwrap();

        let bundle = harness
            .model
            .workspace
            .content
            .project_sources
            .get_bundle(token.bundle_id)
            .unwrap();
        assert_eq!((first, second), (1, 2));
        assert_eq!(bundle.qualifications().len(), 2);
        let kept = &bundle.qualifications()[1];
        assert_eq!(
            kept.duration_ms,
            Some(40),
            "the history keeps how long it took"
        );
        assert_eq!(kept.findings.len(), receipt.diagnostics.len());
        assert_eq!(bundle.revision(), revision);
        assert_eq!(bundle.closure_digest(), closure_digest);
        bundle.validate().unwrap();
    }

    fn add_cell_bundle(harness: &mut SourceHarness, cell_name: &str) -> CellViewRef {
        add_module_view(
            harness,
            cell_name,
            "shared.va",
            "shared_model",
            "module shared_model(p, n); inout p, n; electrical p, n; endmodule\n",
        )
    }

    /// Every Verilog-A source is a cell view's. A project-wide bundle still in
    /// a registry is never the source in front of the reader: with no
    /// Verilog-A view open there is none, and with one open it is that view's.
    #[test]
    fn only_the_open_veriloga_view_selects_a_source() {
        let mut harness = harness();
        harness
            .model
            .workspace
            .content
            .project_sources
            .insert(
                ProjectSourceDocument::try_new("legacy.va", "module legacy; endmodule\n").unwrap(),
            )
            .unwrap();

        let error = selected_veriloga_source_in(&harness.model)
            .expect_err("a project-wide bundle is not a selection");
        assert!(error.contains("Open a Verilog-A cell view"), "{error}");

        let reference = add_cell_bundle(&mut harness, "owned");
        harness
            .model
            .workspace
            .open_view(reference.clone(), ViewType::VerilogA);
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        assert_eq!(
            selected.bundle().owner(),
            &ProjectSourceOwner::cell_view(reference)
        );
        assert_eq!(selected.selected_module(), Some("shared_model"));
    }

    /// A file dropped while a Verilog-A view is open is a file to import: it
    /// goes to the import form and the open view's source is left as it was.
    #[test]
    fn a_dropped_source_goes_to_the_import_form_and_never_replaces_the_open_view() {
        let mut harness = portless_module();
        let sources_before = harness.model.workspace.content.project_sources.clone();
        let source = "module dropped(p, n); inout p, n; electrical p, n; endmodule\n";

        import_dropped_veriloga_sources(
            &harness.model,
            &mut harness.state.source_editing.veriloga,
            vec![PickedSource {
                name: "dropped.va".to_owned(),
                contents: source.to_owned(),
                folder: None,
            }],
        )
        .expect("drop import");

        assert_eq!(
            harness.model.workspace.content.project_sources,
            sources_before
        );
        let form = harness
            .state
            .source_editing
            .veriloga
            .import_form
            .as_ref()
            .expect("the drop opened the import form");
        assert_eq!(form.file_name, "dropped.va");
        assert!(
            harness
                .state
                .source_editing
                .veriloga
                .replace_review
                .is_none()
        );
    }

    /// "Replace source from file…" replaces nothing when the file arrives: it
    /// opens the review, and only committing that review rewrites the file,
    /// as one step Undo takes back.
    #[test]
    fn a_source_replacement_waits_for_its_confirmation() {
        let mut harness = portless_module();
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let bundle_id = selected.bundle().id();
        let root = selected.document().logical_path().to_owned();
        let original = selected.document().content().to_owned();
        let replacement = "module legacy(p, n); inout p, n; electrical p, n; endmodule\n";

        request_veriloga_source_replacement(
            &mut SourceFeature::workspace_parts(&mut harness.cx()),
            &root,
        )
        .unwrap();
        assert!(harness.state.source_editing.veriloga.import_requested);
        complete_veriloga_file_pick(
            &mut SourceFeature::workspace_parts(&mut harness.cx()),
            "next.va",
            replacement,
        );

        let review = harness
            .state
            .source_editing
            .veriloga
            .replace_review
            .clone()
            .expect("the picked file waits for confirmation");
        assert_eq!(review.target.logical_path, root);
        let content = |harness: &SourceHarness| {
            harness
                .model
                .workspace
                .content
                .project_sources
                .get_bundle(bundle_id)
                .unwrap()
                .root()
                .content()
                .to_owned()
        };
        assert_eq!(
            content(&harness),
            original,
            "nothing is replaced before confirming"
        );
        assert!(harness.state.source_editing.veriloga.import_form.is_none());

        commit_veriloga_source_replacement(&mut SourceFeature::workspace_parts(&mut harness.cx()))
            .unwrap();

        assert_eq!(content(&harness), replacement);

        let workbench = &mut harness;
        assert!(
            workbench
                .state
                .source_editing
                .source_edit_history
                .step(
                    &mut workbench.model.workspace.content,
                    bundle_id,
                    crate::workbench::framework::requests::StandardCommand::Undo,
                    crate::workbench::MessageCatalog::new(
                        crate::workbench::UiTextLocale::EnglishUnitedStates,
                    ),
                )
                .unwrap()
        );
        assert_eq!(content(&harness), original, "the replacement is one undo");
    }

    /// With no Verilog-A view in front, an imported file is read into the
    /// import form, which names its modules; nothing is created until the form
    /// is committed, and there is no project-wide bundle to fill any more.
    #[test]
    fn a_root_import_with_no_veriloga_view_reads_the_file_into_the_import_form() {
        let mut harness = harness();
        let sources_before = harness.model.workspace.content.project_sources.clone();
        let source = "module actual_model(p, n); inout p, n; electrical p, n; endmodule\n";

        harness.state.source_editing.veriloga.import_requested = true;
        complete_veriloga_file_pick(
            &mut SourceFeature::workspace_parts(&mut harness.cx()),
            "behavioral/presentation_name.va",
            source,
        );

        let form = harness
            .state
            .source_editing
            .veriloga
            .import_form
            .as_ref()
            .expect("the file is read into the import form");
        assert_eq!(form.file_name, "behavioral/presentation_name.va");
        assert_eq!(
            form.closure.modules,
            Ok(vec![crate::state::workspace::DeclaredModule {
                name: "actual_model".to_owned(),
                ports: vec!["p".to_owned(), "n".to_owned()],
            }])
        );
        assert_eq!(
            harness.model.workspace.content.project_sources,
            sources_before
        );
        assert!(!harness.state.source_editing.veriloga.import_requested);
    }

    #[test]
    fn a_source_replacement_rejects_a_bundle_changed_while_the_picker_is_open() {
        let mut harness = portless_module();
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let bundle_id = selected.bundle().id();
        let root = selected.document().logical_path().to_owned();

        request_veriloga_source_replacement(
            &mut SourceFeature::workspace_parts(&mut harness.cx()),
            &root,
        )
        .unwrap();
        harness
            .model
            .workspace
            .content
            .replace_project_source_bundle_file(
                bundle_id,
                &root,
                "module retained_after_picker_open; endmodule\n".to_owned(),
            )
            .unwrap();
        complete_veriloga_file_pick(
            &mut SourceFeature::workspace_parts(&mut harness.cx()),
            "stale_picker_result.va",
            "module stale_picker_result; endmodule\n",
        );

        let bundle = harness
            .model
            .workspace
            .content
            .project_sources
            .get_bundle(bundle_id)
            .unwrap();
        assert_eq!(
            bundle.root().content(),
            "module retained_after_picker_open; endmodule\n"
        );
        assert!(
            harness
                .state
                .source_editing
                .veriloga
                .replace_target
                .is_none()
        );
        assert!(
            harness
                .state
                .source_editing
                .veriloga
                .replace_review
                .is_none(),
            "a stale replacement is discarded, not offered"
        );
    }

    #[test]
    fn root_edit_invalidates_bundle_validation_and_compile_evidence() {
        let mut harness = harness();
        let reference = add_cell_bundle(&mut harness, "editable");
        harness
            .model
            .workspace
            .open_view(reference, ViewType::VerilogA);
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        harness
            .model
            .workspace
            .content
            .project_sources
            .mark_bundle_validated(selected.bundle().id())
            .unwrap();
        let receipt = compile_project_bundle_receipt(
            harness.model.workspace.content.project.id(),
            selected.bundle(),
            selected.selected_module(),
        )
        .unwrap();
        harness
            .state
            .source_editing
            .veriloga
            .compiles
            .keep_receipt(receipt);
        assert!(veriloga_receipt(&harness.state.source_editing.veriloga, &selected).is_some());
        let before = selected.token(harness.model.workspace.content.project.id());

        assert!(
            replace_selected_veriloga_file(
                &mut SourceFeature::workspace_parts(&mut harness.cx()),
                &selected,
                "shared.va",
                "module shared_model(p, n); inout p, n; electrical p, n; real changed; endmodule\n"
                    .to_owned(),
            )
            .unwrap()
        );

        let edited = selected_veriloga_source_in(&harness.model).unwrap();
        let after = edited.token(harness.model.workspace.content.project.id());
        assert_eq!(after.bundle_id, before.bundle_id);
        assert!(after.revision > before.revision);
        assert_ne!(after.closure_digest, before.closure_digest);
        assert!(!edited.bundle().validation_is_current());
        // The compile stays with the module, of the text it compiled, which
        // the source no longer holds.
        let veriloga = &harness.state.source_editing.veriloga;
        assert!(veriloga_receipt(veriloga, &edited).is_none());
        assert_eq!(
            super::super::veriloga_standing(veriloga, &edited),
            super::super::VerilogAModuleStanding::Edited
        );
        assert!(harness.model.workspace.content.project_sources_dirty);
    }

    #[test]
    fn a_multifile_bundle_compiles_with_its_views_module() {
        let mut harness = module_source_with(
            "legacy",
            "module legacy(p, n); inout p, n; electrical p, n; analog I(p,n) <+ V(p,n); endmodule\n",
        );
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let bundle_id = selected.bundle().id();
        let root_path = selected.document().logical_path().to_owned();
        add_bundle_file(
            &mut harness.model,
            &mut harness.state.source_editing,
            bundle_id,
            &root_path,
            "support/constants.vams".to_owned(),
            "`define SCALE 1\n".to_owned(),
        )
        .unwrap();

        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        assert_eq!(selected.selected_module(), Some("legacy"));
        match compile_selected_source(&selected) {
            VerilogACompileOutcome::Success(_) => {}
            VerilogACompileOutcome::Failure(diagnostics) => {
                panic!("multi-file compile failed: {diagnostics:#?}")
            }
        }
    }

    #[test]
    fn a_compile_carrying_warnings_publishes_its_receipt_and_never_reads_as_failed() {
        let mut harness = module_source_with(
            "legacy",
            "module legacy(p, n);\n  inout p, n; electrical p, n; real g;\n  analog begin\n    I(p, n) <+ g * V(p, n);\n  end\nendmodule\n",
        );

        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let token = selected.token(harness.model.workspace.content.project.id());
        let VerilogACompileOutcome::Success(report) = compile_selected_source(&selected) else {
            panic!("a warning must not fail the compile")
        };
        assert_eq!(report.diagnostics.len(), 1);

        let receipt = receipt_from_report(
            token,
            &report,
            Some(selected.bundle()),
            None,
            Default::default(),
        )
        .unwrap();
        let warning = receipt
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code() == "VA-SEM-NEVER-ASSIGNED")
            .expect("the compiler's own warning reaches the editor with its code");
        assert_eq!(warning.severity, SourceEditorSeverity::Warning);
        assert!(warning.message.contains("'g'"));
        let summary = receipt.diagnostics.summary();
        assert_eq!(summary.errors, 0);
        assert!(summary.warnings >= 1);

        let (sender, receiver) = mpsc::channel();
        sender
            .send(VerilogACompileOutcome::Success(Box::new(
                (**receipt.compilation.report()).clone(),
            )))
            .unwrap();
        start_running(&mut harness, &selected, receiver, Default::default());

        poll_veriloga_compile(
            &mut harness.model,
            &mut harness.state.source_editing,
            &mut harness.wb,
        );

        let veriloga = &harness.state.source_editing.veriloga;
        let published = veriloga_receipt(veriloga, &selected)
            .expect("a pass carrying advisories still publishes a receipt");
        assert_eq!(published.diagnostics.summary().errors, 0);
        assert!(
            published
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code() == "VA-SEM-NEVER-ASSIGNED")
        );
        assert!(matches!(
            super::super::veriloga_standing(veriloga, &selected),
            super::super::VerilogAModuleStanding::Compiled { warnings: 1, .. }
        ));
    }

    #[test]
    fn an_unsupported_generate_region_reaches_the_editor_with_its_compiler_code() {
        // `generate` and `genvar` are elaborated (IEEE 1364-2005 section 12.4),
        // so what still carries this code is an `endgenerate` with no region
        // open. What the test is about is unchanged: a parse refusal reaches
        // the editor with its compiler code, severity, and line.
        let harness = module_source_with(
            "legacy",
            "module legacy(p, n);\n  inout p, n; electrical p, n;\n  endgenerate\n  analog I(p, n) <+ V(p, n);\nendmodule\n",
        );

        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let VerilogACompileOutcome::Failure(diagnostics) = compile_selected_source(&selected)
        else {
            panic!("a region terminator with nothing to terminate")
        };

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code(), "VA-PARSE-UNSUPPORTED-GENERATE");
        assert_eq!(diagnostics[0].severity, SourceEditorSeverity::Error);
        assert!(diagnostics[0].message.contains("no open generate region"));
        assert_eq!(diagnostics[0].line, Some(3));
    }

    /// A variable read before it is assigned keeps its value from the last
    /// accepted time point. The compile succeeds, and Problems lists one
    /// warning for the module naming the variable and the line of that first
    /// read.
    #[test]
    fn a_retained_variable_reaches_problems_as_a_warning_naming_its_first_read() {
        let mut harness = module_source_with(
            "counter",
            "module counter(p, n);\n  inout p, n; electrical p, n;\n  real count;\n  analog begin\n    count = count + 1;\n    I(p, n) <+ count * V(p, n);\n  end\nendmodule\n",
        );

        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let token = selected.token(harness.model.workspace.content.project.id());
        let VerilogACompileOutcome::Success(report) = compile_selected_source(&selected) else {
            panic!("a retained variable is legal Verilog-A and must not fail the compile")
        };
        let receipt = receipt_from_report(
            token,
            &report,
            Some(selected.bundle()),
            None,
            Default::default(),
        )
        .unwrap();
        let retained: Vec<_> = receipt
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code() == "VA-SEM-RETAINED-VARIABLE")
            .collect();
        assert_eq!(retained.len(), 1, "one warning per module");
        assert_eq!(retained[0].severity, SourceEditorSeverity::Warning);
        assert_eq!(
            &*retained[0].message,
            "Module `counter` has 1 variable read before it is assigned, so it keeps its value \
             from the last accepted time point: `count` (line 5)"
        );

        let (sender, receiver) = mpsc::channel();
        sender
            .send(VerilogACompileOutcome::Success(Box::new(
                (**receipt.compilation.report()).clone(),
            )))
            .unwrap();
        start_running(&mut harness, &selected, receiver, Default::default());
        poll_veriloga_compile(
            &mut harness.model,
            &mut harness.state.source_editing,
            &mut harness.wb,
        );

        // Problems lists every diagnostic of the published receipt.
        let published = veriloga_receipt(&harness.state.source_editing.veriloga, &selected)
            .expect("a pass carrying a warning still publishes a receipt");
        let warning = published
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code() == "VA-SEM-RETAINED-VARIABLE")
            .expect("the published receipt carries the retained variable");
        assert!(
            warning.message.contains("`count` (line 5)"),
            "{}",
            warning.message
        );
    }

    /// Start `selected`'s compile as if Compile had been pressed, its result
    /// to come from `receiver`.
    fn start_running(
        harness: &mut SourceHarness,
        selected: &SelectedVerilogASource,
        receiver: mpsc::Receiver<VerilogACompileOutcome>,
        delay_select: rspice_veriloga::canonical_ir::digital::DigitalDelaySelect,
    ) {
        harness.state.source_editing.veriloga.compiles.running = Some(PendingVerilogACompile::new(
            super::super::VerilogAModuleKey::of(selected),
            selected.token(harness.model.workspace.content.project.id()),
            receiver,
            None,
            delay_select,
        ));
    }

    /// A compile lands on the module it compiled whatever is in front when
    /// it finishes: the reader who moved on to another view finds the first
    /// one compiled on coming back to it.
    #[test]
    fn a_compile_lands_on_its_own_module_whatever_view_is_in_front() {
        let mut harness = harness();
        let first = add_cell_bundle(&mut harness, "first");
        let second = add_cell_bundle(&mut harness, "second");
        harness
            .model
            .workspace
            .open_view(first.clone(), ViewType::VerilogA);
        let first_selected = selected_veriloga_source_in(&harness.model).unwrap();
        let receipt = compile_project_bundle_receipt(
            harness.model.workspace.content.project.id(),
            first_selected.bundle(),
            first_selected.selected_module(),
        )
        .unwrap();
        let (sender, receiver) = mpsc::channel();
        sender
            .send(VerilogACompileOutcome::Success(Box::new(
                (**receipt.compilation.report()).clone(),
            )))
            .unwrap();
        start_running(&mut harness, &first_selected, receiver, Default::default());
        harness
            .model
            .workspace
            .open_view(second, ViewType::VerilogA);

        poll_veriloga_compile(
            &mut harness.model,
            &mut harness.state.source_editing,
            &mut harness.wb,
        );

        let veriloga = &harness.state.source_editing.veriloga;
        assert!(veriloga.compiles.running().is_none());
        let second_selected = selected_veriloga_source_in(&harness.model).unwrap();
        assert!(veriloga_receipt(veriloga, &second_selected).is_none());
        assert_eq!(
            super::super::veriloga_standing(veriloga, &second_selected),
            super::super::VerilogAModuleStanding::NotCompiled
        );
        harness.model.workspace.open_view(first, ViewType::VerilogA);
        let first_selected = selected_veriloga_source_in(&harness.model).unwrap();
        let veriloga = &harness.state.source_editing.veriloga;
        assert!(veriloga_receipt(veriloga, &first_selected).is_some());
        assert!(matches!(
            super::super::veriloga_standing(veriloga, &first_selected),
            super::super::VerilogAModuleStanding::Compiled { .. }
        ));
        assert_eq!(
            first_selected.bundle().qualifications().len(),
            1,
            "the compile is kept in its own source's history"
        );
    }

    /// A compile whose view named another module while it ran is still a
    /// compile of the module it compiled: it lands on that module, and the
    /// view, which now names another, is not compiled by it.
    #[test]
    fn a_compile_lands_on_the_module_it_compiled_after_the_view_names_another() {
        let mut harness = harness();
        let reference = add_cell_bundle(&mut harness, "module_change");
        harness
            .model
            .workspace
            .open_view(reference.clone(), ViewType::VerilogA);
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let receipt = compile_project_bundle_receipt(
            harness.model.workspace.content.project.id(),
            selected.bundle(),
            selected.selected_module(),
        )
        .unwrap();
        let (sender, receiver) = mpsc::channel();
        sender
            .send(VerilogACompileOutcome::Success(Box::new(
                (**receipt.compilation.report()).clone(),
            )))
            .unwrap();
        start_running(&mut harness, &selected, receiver, Default::default());
        harness
            .model
            .library_manager
            .get_library_mut(&reference.library)
            .and_then(|library| library.get_cell_mut(&reference.cell))
            .and_then(|cell| cell.get_view_mut(&reference.view))
            .unwrap()
            .metadata
            .insert("veriloga.module".to_owned(), "different_model".to_owned());

        poll_veriloga_compile(
            &mut harness.model,
            &mut harness.state.source_editing,
            &mut harness.wb,
        );

        let veriloga = &harness.state.source_editing.veriloga;
        assert!(veriloga.compiles.running().is_none());
        assert!(
            veriloga
                .compiles
                .receipt(&super::super::VerilogAModuleKey::of(&selected))
                .is_some()
        );
        let changed = selected_veriloga_source_in(&harness.model).unwrap();
        assert!(veriloga_receipt(veriloga, &changed).is_none());
        assert_eq!(
            super::super::veriloga_standing(veriloga, &changed),
            super::super::VerilogAModuleStanding::NotCompiled
        );
    }

    /// A compile whose source's text changed while it ran is of text that
    /// is gone: it is thrown away, and the reader is told which module's.
    #[test]
    fn a_compile_of_text_edited_while_it_ran_is_thrown_away_and_said_so() {
        let mut harness = harness();
        let reference = add_cell_bundle(&mut harness, "moving");
        harness
            .model
            .workspace
            .open_view(reference, ViewType::VerilogA);
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let receipt = compile_project_bundle_receipt(
            harness.model.workspace.content.project.id(),
            selected.bundle(),
            selected.selected_module(),
        )
        .unwrap();
        let (sender, receiver) = mpsc::channel();
        sender
            .send(VerilogACompileOutcome::Success(Box::new(
                (**receipt.compilation.report()).clone(),
            )))
            .unwrap();
        start_running(&mut harness, &selected, receiver, Default::default());
        assert!(
            replace_selected_veriloga_file(
                &mut SourceFeature::workspace_parts(&mut harness.cx()),
                &selected,
                "shared.va",
                "module shared_model(p, n); inout p, n; electrical p, n; real moved; endmodule\n"
                    .to_owned(),
            )
            .unwrap()
        );

        poll_veriloga_compile(
            &mut harness.model,
            &mut harness.state.source_editing,
            &mut harness.wb,
        );

        let veriloga = &harness.state.source_editing.veriloga;
        assert!(veriloga.compiles.running().is_none());
        let edited = selected_veriloga_source_in(&harness.model).unwrap();
        assert_eq!(
            super::super::veriloga_standing(veriloga, &edited),
            super::super::VerilogAModuleStanding::NotCompiled
        );
        assert!(edited.bundle().qualifications().is_empty());
    }

    /// Compile pressed on one module while another compiles is never
    /// refused: it waits its turn, and both land, each on its own module.
    #[test]
    fn a_compile_asked_while_another_runs_waits_and_both_land() {
        let mut harness = harness();
        let first = add_cell_bundle(&mut harness, "first");
        let second = add_cell_bundle(&mut harness, "second");
        harness
            .model
            .workspace
            .open_view(first.clone(), ViewType::VerilogA);
        request_veriloga_compile(&mut SourceFeature::workspace_parts(&mut harness.cx())).unwrap();
        harness
            .model
            .workspace
            .open_view(second.clone(), ViewType::VerilogA);
        request_veriloga_compile(&mut SourceFeature::workspace_parts(&mut harness.cx()))
            .expect("a second compile waits rather than being refused");
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let deck = None;
            consume_veriloga_compile_request(
                &harness.model,
                &mut harness.state.source_editing,
                deck,
                &ctx,
            );
            assert!(
                harness
                    .state
                    .source_editing
                    .veriloga
                    .compiles
                    .running()
                    .is_some()
            );
            let started = std::time::Instant::now();
            while harness
                .state
                .source_editing
                .veriloga
                .compiles
                .running()
                .is_some()
            {
                assert!(started.elapsed() < Duration::from_secs(120), "compile hung");
                std::thread::sleep(Duration::from_millis(10));
                poll_veriloga_compile(
                    &mut harness.model,
                    &mut harness.state.source_editing,
                    &mut harness.wb,
                );
            }
        }
        for reference in [first, second] {
            harness
                .model
                .workspace
                .open_view(reference, ViewType::VerilogA);
            let selected = selected_veriloga_source_in(&harness.model).unwrap();
            assert!(
                veriloga_receipt(&harness.state.source_editing.veriloga, &selected).is_some(),
                "{} compiled",
                selected.view().display_path()
            );
        }
    }

    /// The published receipt names the min:typ:max selection its compile
    /// kept, as it names the cells: a receipt compiled under min serves a
    /// deck selecting min, and is stale for one keeping the typical values.
    #[test]
    fn the_published_receipt_names_the_selection_it_was_compiled_under() {
        use rspice_veriloga::canonical_ir::digital::DigitalDelaySelect;
        let mut harness = module_source_with(
            "held",
            "module held(p, n);\n  inout p, n; electrical p, n;\n  parameter real g = 1.0e-3:2.0e-3:3.0e-3;\n  analog I(p, n) <+ g * V(p, n);\nendmodule\n",
        );
        let selected = selected_veriloga_source_in(&harness.model).unwrap();
        let outcome = rspice_simulation::project_veriloga::compile_service::compile_source(
            selected.bundle(),
            selected.selected_module(),
            None,
            DigitalDelaySelect::Min,
        );
        assert!(matches!(outcome, VerilogACompileOutcome::Success(_)));
        let (sender, receiver) = mpsc::channel();
        sender.send(outcome).unwrap();
        start_running(&mut harness, &selected, receiver, DigitalDelaySelect::Min);

        poll_veriloga_compile(
            &mut harness.model,
            &mut harness.state.source_editing,
            &mut harness.wb,
        );

        let published = &veriloga_receipt(&harness.state.source_editing.veriloga, &selected)
            .expect("the compile is published")
            .compilation;
        assert_eq!(published.delay_select(), DigitalDelaySelect::Min);
    }
}
