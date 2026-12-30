//! Taking a history step, and committing an inspector draft, from the
//! workbench.
//!
//! Undo and Redo take a step in the same five parts whoever takes it: the
//! design feature everywhere the shell lets the key through, and the shell
//! itself on the netlist page, whose own history it steps over the whole
//! application.
//!
//! The model decides whether a step can be taken and applies its record. The
//! workbench brings the document the step restores to the front first, and
//! takes up the schematic the record put back before the model finishes the
//! step, so each happens where it did when the step was one operation. What
//! the record asks of the models and source features, a selected model whose
//! library is gone and a Verilog-A compile of a source no longer there, it
//! raises as requests, answered as the command that took the step returns.

use crate::state::{CellViewRef, Component, SheetId, UndoSequence, ViewType};
use crate::workbench::app::actions::stimulus;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::{HistoryEffects, StagedProjectStep};
use crate::workbench::framework::requests::{ClearSelectedModel, VoidVerilogAEvidence};
use crate::workbench::state::{
    InlineEditAuthority, InlineEditField, InlineEditSession, SharedEdit, StimulusEditorState,
    WorkbenchSession, Workspace,
};
use rspice_app_runs::simulation::SimulationController;
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_design::schematic::document::SchematicDocument;

use super::symbol_document::{
    SymbolUiState, redo_active_symbol_document, take_joined_symbol_steps,
    undo_active_symbol_document,
};
use super::waivers::restate_waived_findings;
use super::{
    SchematicRestoreParts, bump_active_schematic_epoch, rebuild_active_connections_from_symbols,
    restore_active_schematic_from_workspace, sync_active_schematic,
};

/// What an inspector draft is bound to: the project, the document, the
/// occurrence and the epochs `model` is at.
pub fn inline_edit_authority(model: &Model) -> InlineEditAuthority {
    InlineEditAuthority {
        project: model.workspace.content.project.id(),
        document: model.workspace.content.active_schematic_reference(),
        occurrence: model.workspace.content.active_occurrence().cloned(),
        design_epoch: model.design_execution_epoch,
        document_epoch: model.active_schematic_epoch,
    }
}

/// Whether the design changed under the inspector's edit `session`: the edit
/// authority moved, the schematic became read-only, or the part is no longer
/// as it was when the edit began. A source that follows a stimulus is edited
/// as the stimulus drives it, so it is compared as driven.
pub fn inline_edit_is_stale(model: &Model, session: &InlineEditSession) -> bool {
    let library = &model.workspace.content.stimulus_library;
    session.authority != inline_edit_authority(model)
        || model.drawing_in_front_read_only()
        || model.is_held_by_somebody_else(session.expected.id)
        || !model.schematic.document().components.iter().any(|placed| {
            placed.id == session.expected.id && *library.driven(placed) == session.expected
        })
}

/// Used by document navigation and commands before they read or replace the
/// design. A failed commit retains the complete draft, and a refused draft
/// the reader moved on from refuses as the open one does: the field still
/// shows text the design does not hold. What is typed for several parts goes
/// to those parts, whatever is selected now.
pub fn commit_inline_component_edit(
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> Result<bool, String> {
    let shared = commit_shared_edits(model, wb);
    let committed = commit_inline_session(model, wb)?;
    match wb.inline_edit.refused().first() {
        Some(refused) => Err(refused
            .error
            .clone()
            .unwrap_or_else(|| "Correct the inspector field before applying it.".to_owned())),
        None => shared.map(|shared| shared || committed),
    }
}

/// Write everything typed for several parts to them. Text the parts refuse
/// stays in its field with the reason, and the first refusal is returned.
fn commit_shared_edits(model: &mut Model, wb: &mut WorkbenchSession) -> Result<bool, String> {
    let mut outcome = Ok(false);
    for edit in wb.inline_edit.shared().to_vec() {
        match (commit_shared_edit(model, wb, edit), &mut outcome) {
            (Ok(changed), Ok(committed)) => *committed |= changed,
            (Err(reason), Ok(_)) => outcome = Err(reason),
            (_, Err(_)) => {}
        }
    }
    outcome
}

/// Write `edit` to the parts it was typed for, as one undo step. Text they
/// refuse stays in its field with the reason. Returns whether a part changed.
pub(crate) fn commit_shared_edit(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    edit: SharedEdit,
) -> Result<bool, String> {
    let written = match edit.candidate.clone() {
        Err(reason) => Err(reason),
        Ok(_) if !is_of_the_drawing_in_front(model, &edit.authority) => {
            Err("another drawing is in front now".to_owned())
        }
        Ok(edits) => write_shared_edits(model, wb, edits),
    };
    match written {
        Ok(changed) => {
            wb.inline_edit.end_shared(&edit.parts, &edit.field);
            Ok(changed > 0)
        }
        Err(reason) => {
            wb.inline_edit.set_shared(SharedEdit {
                refusal: Some(reason.clone()),
                ..edit
            });
            Err(reason)
        }
    }
}

/// Whether what `authority` names is the drawing in front, reached the same
/// way through the hierarchy. A value typed for several parts holds each part
/// as it stood, so an edit to the drawing since needs no other check.
pub(crate) fn is_of_the_drawing_in_front(model: &Model, authority: &InlineEditAuthority) -> bool {
    let front = inline_edit_authority(model);
    authority.project == front.project
        && authority.document == front.document
        && authority.occurrence == front.occurrence
}

/// Replace every instance of `edits` by its edited self, as one undo step.
/// Returns how many changed.
pub(crate) fn write_shared_edits(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    edits: Vec<(Component, Component)>,
) -> Result<usize, String> {
    let changed = model.replace_components(edits, "edit selected instances")?;
    if changed > 0 {
        sync_active_schematic(model, wb);
    }
    Ok(changed)
}

/// Finish the field the reader is leaving for another one: commit its text,
/// or, when the text is refused, set it aside outlined in its own field so
/// the next field can be typed into. Holds the reader only when the design
/// changed under the edit; returns whether the next field may open.
pub fn leave_inline_field(model: &mut Model, wb: &mut WorkbenchSession) -> bool {
    // Refused text of several parts stays in its field with the reason.
    let _ = commit_shared_edits(model, wb);
    if commit_inline_session(model, wb).is_ok() {
        return true;
    }
    let current = wb
        .inline_edit
        .session()
        .is_some_and(|session| session.authority == inline_edit_authority(model));
    if current {
        wb.inline_edit.set_aside();
    }
    current
}

/// Commit the open session alone. A failed commit retains the complete draft.
pub fn commit_inline_session(model: &mut Model, wb: &mut WorkbenchSession) -> Result<bool, String> {
    let Some(session) = wb.inline_edit.session().cloned() else {
        return Ok(false);
    };
    if session.candidate.as_ref() == Some(&session.expected) {
        wb.inline_edit.end();
        return Ok(false);
    }
    let result = if inline_edit_is_stale(model, &session) {
        Err(
            "The design changed while this was typed, so it was not applied. Discard it and edit the part as it is now."
                .to_owned(),
        )
    } else if let Some(candidate) = session.candidate {
        model
            .edit_shown_component(&session.expected, candidate, &session.description)
            .map(|(committed, stopped_following)| {
                if let Some(line) = stopped_following {
                    wb.prompt(line);
                }
                committed
            })
    } else {
        Err(session
            .error
            .unwrap_or_else(|| "Correct the inspector field before applying it.".to_owned()))
    };
    match &result {
        Ok(_) => wb.inline_edit.end(),
        Err(error) => wb.inline_edit.set_error(Some(error.clone())),
    }
    result
}

/// A command/navigation boundary reports a refusal once, with the field and
/// the part it is of, and leaves the inspector's draft available for
/// correction or explicit cancellation.
pub fn commit_pending_inspector_edit(model: &mut Model, wb: &mut WorkbenchSession) -> bool {
    match commit_inline_component_edit(model, wb) {
        Ok(_) => true,
        Err(error) => {
            let field = refused_inspector_field(wb).unwrap_or_else(|| "the field".to_owned());
            wb.prompt_refused_field(
                &format!("The value typed for {field} was not taken: {error}"),
                "in the inspector of Design",
            );
            false
        }
    }
}

/// The inspector's field whose text [`commit_inline_component_edit`] refused,
/// and the part it is of: "Resistance of R1".
fn refused_inspector_field(wb: &WorkbenchSession) -> Option<String> {
    let edit = &wb.inline_edit;
    if let Some(session) = edit.session().or_else(|| edit.refused().first()) {
        let field = match &session.field {
            InlineEditField::Instance => "Name",
            InlineEditField::Value => "Value",
            InlineEditField::Parameters => "Parameters",
            InlineEditField::Parameter(key) => key,
        };
        return Some(format!("{field} of {}", session.expected.name));
    }
    let shared = edit.shared().iter().find(|edit| edit.refusal.is_some())?;
    Some(format!("{} of {} parts", shared.label, shared.parts.len()))
}

/// Which way a history step goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryDirection {
    Undo,
    Redo,
}

impl HistoryDirection {
    /// The command's name, as a refusal names the step it did not take.
    fn label(self) -> &'static str {
        match self {
            Self::Undo => "Undo",
            Self::Redo => "Redo",
        }
    }

    /// The title of the notice a step that failed while it was being taken
    /// raises.
    const fn not_taken(self) -> &'static str {
        match self {
            Self::Undo => "Nothing undone",
            Self::Redo => "Nothing redone",
        }
    }

    /// The step under way, as a refusal names it.
    fn gerund(self) -> &'static str {
        match self {
            Self::Undo => "undoing",
            Self::Redo => "redoing",
        }
    }
}

/// What a history step reads and writes of the design feature's state.
pub struct DesignHistoryParts<'a> {
    /// Whether a schematic edit is under way, which refuses the step.
    pub(crate) schematic_edit_in_progress: bool,
    /// The stimulus selected on the Stimulus workspace, which a step there
    /// moves to the stimulus it changed.
    pub(crate) selected_stimulus_definition: &'a mut Option<String>,
    /// The Stimulus Library's editor, whose field being typed is committed
    /// before any step is taken.
    pub(crate) stimulus_editor: &'a mut StimulusEditorState,
    /// What taking up a restored schematic reads and writes, the symbol
    /// editor's state among it.
    pub(crate) restore: SchematicRestoreParts<'a>,
}

/// What a history step reads and writes, lent afresh for each of its parts
/// so that the step only the shell takes, the netlist page's, can be handed
/// the whole application in between.
pub struct HistoryStepParts<'a> {
    pub design: DesignHistoryParts<'a>,
    pub model: &'a mut Model,
    pub wb: &'a mut WorkbenchSession,
    pub runs: &'a mut RunsState,
    pub run_controller: &'a mut SimulationController,
    /// The model the models feature has selected.
    pub selected_model: Option<&'a str>,
}

/// The netlist page's own history step `direction`, which the shell takes
/// over the whole application; `Ok(None)` when that history holds no step
/// that way.
pub(crate) type NetlistHistoryStep<H> =
    fn(&mut H, HistoryDirection) -> Result<Option<String>, String>;

/// Take a history step `direction`, in the same five parts whoever takes
/// it: refused while a schematic edit is under way, as a step taken then
/// would be folded into that edit's undo record when it lands; the stored
/// waivers read; the step taken; the published findings stated again where
/// it changed the waivers; and a run prepared or checked under the old
/// waivers dropped where a schematic's changed, as a waiver recorded from
/// the Problems page drops it.
pub fn take_history_step<H>(
    host: &mut H,
    lend: fn(&mut H) -> HistoryStepParts<'_>,
    netlist: Option<NetlistHistoryStep<H>>,
    direction: HistoryDirection,
) {
    {
        let parts = lend(host);
        if parts.design.schematic_edit_in_progress {
            parts.wb.prompt_warning(format!(
                "Finish or cancel the edit in progress before {}.",
                direction.gerund()
            ));
            return;
        }
        // A field typed in the Stimulus Library is a step of its own before
        // any step is taken back: Undo then takes back what was typed.
        stimulus::commit_pending_field(
            parts.design.selected_stimulus_definition,
            parts.design.stimulus_editor,
            parts.model,
            parts.wb,
        );
    }
    // A drawing drops its oldest step as it commits; what that takes from
    // the project's history goes before a step is chosen.
    lend(host).model.settle_history_horizon();
    let waivers = lend(host).model.stored_waivers();
    take_step(host, lend, netlist, direction);
    let parts = lend(host);
    let facts = parts.runs.slot_facts();
    if restate_waived_findings(parts.model, facts, &waivers) {
        rspice_app_runs::workbench::preflight::invalidate(
            &mut parts.runs.preflight,
            parts.run_controller,
        );
    }
}

/// The step itself. In the Stimulus Library, the project history's step
/// when it is a change to the stimuli and nothing else: a step there never
/// changes a sheet that is not on screen. Elsewhere the netlist page's, where
/// the shell hands that step; then the history holding the newer step, which
/// in Design weighs the setup's steps, edited on its Setup tab, against the
/// drawing's. With nothing to step the command is silent: the Edit menu
/// already shows it disabled.
fn take_step<H>(
    host: &mut H,
    lend: fn(&mut H) -> HistoryStepParts<'_>,
    netlist: Option<NetlistHistoryStep<H>>,
    direction: HistoryDirection,
) {
    {
        let mut parts = lend(host);
        if parts.wb.workspace == Workspace::Stimulus {
            take_stimulus_step(&mut parts, direction);
            return;
        }
    }
    if let Some(netlist) = netlist {
        match netlist(host, direction) {
            Ok(Some(_)) => return,
            Err(error) => {
                lend(host)
                    .model
                    .report_failure(direction.not_taken(), error);
                return;
            }
            Ok(None) => {}
        }
    }
    let mut parts = lend(host);
    // The Verify views' specification and acceptance edits are plan changes,
    // steps of the setup's history as the Simulate pages' are.
    if matches!(parts.wb.workspace, Workspace::Simulate | Workspace::Verify) {
        if tolerance_step_comes_first(
            parts.model,
            parts.design.restore.symbol,
            parts.wb.workspace,
            direction,
        ) {
            if direction == HistoryDirection::Redo {
                parts.model.retire_replaced_redo_steps();
            }
            take_project_history_step(&mut parts, direction);
        } else {
            take_setup_history_step(&mut parts, direction);
        }
        return;
    }
    if direction == HistoryDirection::Redo {
        // A step committed in either history since an undo replaces what
        // the other can redo, so only the steps no newer edit replaced are
        // left to arbitrate.
        parts.model.retire_replaced_redo_steps();
    }
    if take_joined_steps(&mut parts, direction) {
        return;
    }
    if setup_step_comes_first(
        parts.model,
        parts.design.restore.symbol,
        parts.wb.workspace,
        direction,
    ) {
        take_setup_history_step(&mut parts, direction);
        return;
    }
    let document = document_sequence(parts.model, parts.design.restore.symbol, direction);
    let project_first = project_step_is_newer(project_sequence(parts.model, direction), document);
    if project_first && take_project_history_step(&mut parts, direction) {
        return;
    }
    // An edit of the symbol in front carries the sheets with it as it goes.
    if parts.model.workspace.content.active_view_type() != Some(ViewType::Symbol)
        && let Some(refusal) = document.and_then(|sequence| {
            let symbol = &*parts.design.restore.symbol;
            half_a_step(parts.model, symbol, sequence, direction, false)
        })
    {
        parts.wb.prompt_warning(refusal);
        return;
    }
    if !take_document_history_step(&mut parts, direction) && !project_first {
        take_project_history_step(&mut parts, direction);
    }
}

/// The Monte Carlo table writes to the drawings. Expose exactly those
/// project steps in Simulate, in sequence with the setup edits on the page.
pub(crate) fn tolerance_step_comes_first(
    model: &Model,
    symbol: &SymbolUiState,
    workspace: Workspace,
    direction: HistoryDirection,
) -> bool {
    workspace == Workspace::Simulate
        && model.next_project_step_is_tolerances(direction == HistoryDirection::Undo)
        && project_step_comes_first(model, symbol, direction)
        && !setup_step_comes_first(model, symbol, Workspace::Design, direction)
}

/// Whether Undo or Redo `direction` in the Stimulus Library has a step to
/// take: the project history's next step is a change to the stimuli, it is
/// the newest step that way across the project and the drawing in front, and
/// it can be taken. One history orders the stimuli and the drawings, so a
/// drawing step newer than the stimuli's leaves the library nothing to take
/// rather than reaching past it. Nothing changes here.
pub fn stimulus_step_available(
    model: &Model,
    symbol: &SymbolUiState,
    direction: HistoryDirection,
) -> bool {
    let undo = direction == HistoryDirection::Undo;
    // A paste that brought stimuli is taken where it was pasted.
    let pasted_elsewhere = project_sequence(model, direction)
        .is_some_and(|sequence| model.another_sheet_steps_with(sequence, undo));
    model.next_project_step_is_stimulus_library(undo)
        && !pasted_elsewhere
        && project_step_comes_first(model, symbol, direction)
        && if undo {
            model.can_undo_project_design()
        } else {
            model.can_redo_project_design()
        }
}

/// Take the Stimulus Library's step `direction`, and select the stimulus it
/// changed: the one it put back, renamed or edited. A step that took a
/// stimulus away leaves the selection to fall to the first one left.
fn take_stimulus_step(parts: &mut HistoryStepParts<'_>, direction: HistoryDirection) {
    if direction == HistoryDirection::Redo {
        parts.model.retire_replaced_redo_steps();
    }
    if !stimulus_step_available(parts.model, parts.design.restore.symbol, direction) {
        return;
    }
    let before = parts.model.workspace.content.stimulus_library.clone();
    if !take_project_history_step(parts, direction) {
        return;
    }
    let changed = parts
        .model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .find(|held| before.shared(held.id()) != Some(*held))
        .map(|held| held.name().to_owned());
    if let Some(name) = changed {
        *parts.design.selected_stimulus_definition = Some(name);
    }
}

/// Take every step one gesture recorded across the setup or the project and
/// the drawing, as the one step the reader made: a probe's saved output and
/// its flag, or the stimuli a paste brought and the paste. They share a
/// place in the global order ([`crate::state::one_undo_step`]), and they
/// are taken back, or put back, together and keep sharing one. False when
/// neither the setup's next step nor the project's is one gesture with the
/// drawing's.
fn take_joined_steps(parts: &mut HistoryStepParts<'_>, direction: HistoryDirection) -> bool {
    let setup = |model: &Model| match direction {
        HistoryDirection::Undo => model.simulation_setup_undo_sequence(),
        HistoryDirection::Redo => model.simulation_setup_redo_sequence(),
    };
    let project = |model: &Model| match direction {
        HistoryDirection::Undo => model.project_undo_sequence(),
        HistoryDirection::Redo => model.live_project_redo_sequence(),
    };
    let drawing = |model: &Model| match direction {
        HistoryDirection::Undo => model.schematic.history().undo_sequence(),
        HistoryDirection::Redo => model.live_schematic_redo_sequence(),
    };
    let Some(gesture) = drawing(parts.model) else {
        return false;
    };
    // Only Design weighs the setup's steps against the drawing's.
    let in_design = parts.wb.workspace == Workspace::Design;
    let with_setup = in_design && setup(parts.model) == Some(gesture);
    let with_project = project(parts.model) == Some(gesture);
    // A newer setup step is the one to take, on its own.
    let setup_is_newer = in_design && setup(parts.model) > Some(gesture);
    if !(with_setup || with_project)
        || setup_is_newer
        || parts.model.workspace.content.active_view_type() == Some(ViewType::Symbol)
    {
        return false;
    }
    if let Some(refusal) = half_a_step(
        parts.model,
        parts.design.restore.symbol,
        gesture,
        direction,
        with_project,
    ) {
        parts.wb.prompt_warning(refusal);
        return true;
    }
    crate::state::one_undo_step(|| {
        while setup(parts.model) == Some(gesture) && take_setup_history_step(parts, direction) {}
        // The project's step brought what the drawing's places: Redo puts it
        // back first, and Undo takes it back once nothing placed uses it.
        if with_project && direction == HistoryDirection::Redo {
            take_project_history_step(parts, direction);
        }
        while drawing(parts.model) == Some(gesture) && take_document_history_step(parts, direction)
        {
        }
        if with_project && direction == HistoryDirection::Undo {
            take_project_history_step(parts, direction);
        }
    });
    true
}

/// Where the project history's next step `direction` sits in the global
/// order.
fn project_sequence(model: &Model, direction: HistoryDirection) -> Option<UndoSequence> {
    match direction {
        HistoryDirection::Undo => model.project_undo_sequence(),
        HistoryDirection::Redo => model.project_redo_sequence(),
    }
}

/// Where the active document's next step `direction` sits in the global
/// order: the symbol editor's own history for a symbol, the schematic's for
/// a schematic.
fn document_sequence(
    model: &Model,
    symbol: &SymbolUiState,
    direction: HistoryDirection,
) -> Option<UndoSequence> {
    if model.workspace.content.active_view_type() == Some(ViewType::Symbol) {
        let key = model.workspace.content.active_key();
        return match direction {
            HistoryDirection::Undo => symbol.history.undo_sequence(&key),
            HistoryDirection::Redo => symbol.history.redo_sequence(&key),
        };
    }
    match direction {
        HistoryDirection::Undo => model.schematic.history().undo_sequence(),
        HistoryDirection::Redo => model.schematic.history().redo_sequence(),
    }
}

/// Take the Simulate setup's step `direction`. Its pages' edits are a
/// history of their own: Undo there takes back the last setup edit and
/// never reaches past it into the design, which is undone where it is drawn.
/// Design takes it too when it is the newer step, the setup being edited on
/// Design's Setup tab as well.
fn take_setup_history_step(parts: &mut HistoryStepParts<'_>, direction: HistoryDirection) -> bool {
    let stepped = match direction {
        HistoryDirection::Undo => parts.model.undo_simulation_setup(),
        HistoryDirection::Redo => parts.model.redo_simulation_setup(),
    };
    match stepped {
        Some(Ok(_)) => {
            rspice_app_runs::workbench::preflight::invalidate(
                &mut parts.runs.preflight,
                parts.run_controller,
            );
            true
        }
        Some(Err(error)) => {
            parts.model.report_failure(direction.not_taken(), error);
            false
        }
        None => false,
    }
}

/// Take the project history's step `direction`, with what the same edit did
/// on the drawings not in front; false when it holds none to take.
fn take_project_history_step(
    parts: &mut HistoryStepParts<'_>,
    direction: HistoryDirection,
) -> bool {
    let Some(sequence) = project_sequence(parts.model, direction) else {
        return false;
    };
    if let Some(refusal) = half_a_step(
        parts.model,
        parts.design.restore.symbol,
        sequence,
        direction,
        true,
    ) {
        parts.wb.prompt_warning(refusal);
        return true;
    }
    let undo = direction == HistoryDirection::Undo;
    if !parts.model.another_sheet_steps_with(sequence, undo) {
        step_the_project(parts, direction);
        return true;
    }
    // The drawings go back before the cell they place and come again after
    // it. Whether the project's part can be taken is asked first, so nothing
    // is left half taken.
    if undo && !matches!(parts.model.stage_project_undo(), Ok(Some(_))) {
        step_the_project(parts, direction);
        return true;
    }
    crate::state::one_undo_step(|| {
        if undo {
            parts.model.take_joined_sheet_steps(sequence, true);
            step_the_project(parts, direction);
        } else if step_the_project(parts, direction) {
            parts.model.take_joined_sheet_steps(sequence, false);
        }
    });
    parts.model.sheets_in_step.clear();
    true
}

/// Take the project history's step `direction` alone, or say why it cannot
/// be taken. Whether it was.
fn step_the_project(parts: &mut HistoryStepParts<'_>, direction: HistoryDirection) -> bool {
    let stepped = match direction {
        HistoryDirection::Undo => undo_project_design(
            parts.design.restore.reborrow(),
            parts.model,
            parts.wb,
            parts.runs,
            parts.selected_model,
        ),
        HistoryDirection::Redo => redo_project_design(
            parts.design.restore.reborrow(),
            parts.model,
            parts.wb,
            parts.runs,
            parts.selected_model,
        ),
    };
    match stepped {
        Ok(Some(_)) => {
            rspice_app_runs::workbench::preflight::invalidate(
                &mut parts.runs.preflight,
                parts.run_controller,
            );
            return true;
        }
        Ok(None) => parts
            .wb
            .prompt_warning(document_changed_sentence(direction)),
        // Restoring failed, which only taking the step finds.
        Err(error) => parts.model.report_failure(direction.not_taken(), error),
    }
    false
}

/// Why the step carrying `sequence` cannot be taken whole `direction`: a
/// symbol or a drawing it also changed holds a newer step over its part,
/// which is the one to take first. `with_project` says the project holds a
/// part of it. A drawing whose own ports the step changed is followed by the
/// sheets that place its cell whatever they hold, so only a symbol holds
/// that one back.
fn half_a_step(
    model: &Model,
    symbol: &SymbolUiState,
    sequence: UndoSequence,
    direction: HistoryDirection,
    with_project: bool,
) -> Option<String> {
    let undo = direction == HistoryDirection::Undo;
    let follows = with_project || model.schematic.history().next_step_follows_a_cell(undo);
    let (key, step, drawn_as) = symbol
        .history
        .step_over(sequence, undo)
        .map(|(key, step)| (key, step, "symbol"))
        .or_else(|| {
            let (key, step) = follows
                .then(|| model.another_sheets_step_over(sequence, undo))
                .flatten()?;
            Some((key, step, "drawing"))
        })?;
    let cell = CellViewRef::from_key(key).map_or_else(|| key.to_owned(), |view| view.cell);
    let first = match (step.is_empty(), undo) {
        (true, true) => "undo its last edit".to_owned(),
        (true, false) => "redo its next edit".to_owned(),
        (false, true) => format!("undo \u{201c}{step}\u{201d}"),
        (false, false) => format!("redo \u{201c}{step}\u{201d}"),
    };
    Some(match direction {
        HistoryDirection::Undo => format!(
            "This step also changed the {drawn_as} of {cell}, which was edited since. Open that \
             {drawn_as} and {first} first."
        ),
        HistoryDirection::Redo => format!(
            "This step also changes the {drawn_as} of {cell}, where a later step was undone too. \
             Open that {drawn_as} and {first} first."
        ),
    })
}

/// Why Undo or Redo `direction` refuses where the step it would take is
/// the project history's and something that step changed — a drawing, a
/// library, a setting — no longer stands as the step left it: an edit made
/// since, in another drawing or outside the history, changed it again.
fn document_changed_sentence(direction: HistoryDirection) -> String {
    match direction {
        HistoryDirection::Undo => {
            "Undo is unavailable because something the last project-wide edit changed has been \
             changed since."
        }
        HistoryDirection::Redo => {
            "Redo is unavailable because something the undone project-wide edit changed has been \
             changed since it was undone."
        }
    }
    .to_owned()
}

/// Why Undo or Redo `direction` in `workspace` would refuse: the step it
/// would take is the project history's, and that step's document or
/// references changed since it was recorded, so it stays and the command
/// cannot reach past it; or a symbol or a drawing the step also changed was
/// edited since. `None` wherever the command takes a step or has none to
/// take, and where one gesture's steps are taken together. Nothing changes
/// here: the Edit menu, the toolbar and the palette grey the command with
/// it.
pub fn history_step_refusal(
    model: &Model,
    symbol: &SymbolUiState,
    workspace: Workspace,
    direction: HistoryDirection,
) -> Option<String> {
    let steps_the_design = !matches!(
        workspace,
        Workspace::Simulate | Workspace::Verify | Workspace::Stimulus | Workspace::Results
    );
    if !steps_the_design || setup_step_comes_first(model, symbol, workspace, direction) {
        return None;
    }
    let project = project_sequence(model, direction);
    let document = document_sequence(model, symbol, direction);
    let joined = project.is_some() && document == project;
    let project_first = project_step_comes_first(model, symbol, direction);
    if !joined
        && project_first
        && model.project_step_document_changed(direction == HistoryDirection::Undo)
    {
        return Some(document_changed_sentence(direction));
    }
    // An edit of the symbol in front carries the sheets with it as it goes.
    if !project_first && model.workspace.content.active_view_type() == Some(ViewType::Symbol) {
        return None;
    }
    let sequence = if project_first { project } else { document }?;
    half_a_step(model, symbol, sequence, direction, joined || project_first)
}

/// Take the active document's step `direction`, the symbol editor's own or
/// the schematic's, a schematic's on the sheet it changes, brought forward
/// first; false when it holds none to take.
fn take_document_history_step(
    parts: &mut HistoryStepParts<'_>,
    direction: HistoryDirection,
) -> bool {
    if parts.model.workspace.content.active_view_type() == Some(ViewType::Symbol) {
        let stepped = match direction {
            HistoryDirection::Undo => {
                undo_active_symbol_document(parts.design.restore.symbol, parts.model)
            }
            HistoryDirection::Redo => {
                redo_active_symbol_document(parts.design.restore.symbol, parts.model)
            }
        };
        return match stepped {
            Ok(stepped) => stepped,
            Err(error) => {
                parts.model.report_failure(direction.not_taken(), error);
                true
            }
        };
    }
    let can_step = match direction {
        HistoryDirection::Undo => parts.model.schematic.can_undo(),
        HistoryDirection::Redo => parts.model.can_redo_active_schematic(),
    };
    if !can_step {
        return false;
    }
    let history = parts.model.schematic.history();
    let drawing = parts.model.schematic.document();
    let (restores, joined) = match direction {
        HistoryDirection::Undo => (history.undo_snapshot(drawing), history.undo_sequence()),
        HistoryDirection::Redo => (history.redo_snapshot(drawing), history.redo_sequence()),
    };
    let sheet = restores.and_then(|drawing| parts.model.sheet_a_step_changes(&drawing));
    show_sheet_of_step(parts.model, parts.wb, sheet, direction.label());
    // A step one gesture also recorded elsewhere (the symbol edit whose
    // wires this sheet carried, the port edit in a cell this sheet places)
    // is taken there with it, so the design never stands half undone.
    let stepped = crate::state::one_undo_step(|| {
        let undo = matches!(direction, HistoryDirection::Undo);
        let stepped = parts.model.schematic.take_step(undo);
        if stepped.is_some()
            && let Some(joined) = joined
        {
            parts.model.take_joined_sheet_steps(joined, undo);
            take_joined_symbol_steps(parts.design.restore.symbol, parts.model, joined, undo);
        }
        stepped
    });
    let Some(step) = stepped else {
        return false;
    };
    *parts.design.restore.snap = parts.model.schematic.session.editor.snap_engine.clone();
    if step.beside_others {
        rebuild_active_connections_from_symbols(parts.model);
    }
    if let Some(says) = says_what_stays(parts.model.schematic.document(), &step.kept) {
        parts.wb.prompt(says);
    }
    sync_active_schematic(parts.model, parts.wb);
    true
}

/// Say which objects a step left as they are, because somebody else changed
/// them since. `None` where it left none.
fn says_what_stays(drawing: &SchematicDocument, kept: &[u64]) -> Option<String> {
    let mut names = kept.iter().filter_map(|id| drawing.object_name(*id));
    let first = names.next()?;
    Some(match names.count() {
        0 => format!("Somebody else changed {first} since, so it stays as it is."),
        1 => format!(
            "Somebody else changed {first} and one more object since, so they stay as they are."
        ),
        more => format!(
            "Somebody else changed {first} and {more} more objects since, so they stay as they are."
        ),
    })
}

/// Which stack Undo and Redo act on.
///
/// The project history and the active document's history are one timeline as
/// far as the operator is concerned, so the step that moved most recently
/// wins — that is what the global sequence records. A document history with
/// no step that way gives way to a project step, and nothing takes
/// precedence over a document history when the project has no step at all.
fn project_step_is_newer(project: Option<UndoSequence>, document: Option<UndoSequence>) -> bool {
    match (project, document) {
        (Some(project), Some(document)) => project > document,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Whether Undo or Redo `direction` reaches for the project history's step
/// before the active document's, as [`take_step`] arbitrates once the redo
/// steps a newer edit replaced are retired. Nothing changes here: the Edit
/// menu asks it to name the step the command will take.
pub fn project_step_comes_first(
    model: &Model,
    symbol: &SymbolUiState,
    direction: HistoryDirection,
) -> bool {
    let (project, document) = match direction {
        HistoryDirection::Undo => (
            model.project_undo_sequence(),
            document_sequence(model, symbol, direction),
        ),
        HistoryDirection::Redo => (
            model.live_project_redo_sequence(),
            if model.workspace.content.active_view_type() == Some(ViewType::Symbol) {
                document_sequence(model, symbol, direction)
            } else {
                model.live_schematic_redo_sequence()
            },
        ),
    };
    project_step_is_newer(project, document)
}

/// Whether Undo or Redo `direction` in `workspace` reaches for the setup's
/// step before the drawing's. Design's Setup tab edits the setup, so there
/// the newest step across the drawing and the setup is taken: Ctrl+Z right
/// after a setup edit takes it back, and the next reaches the drawing step
/// before it. The two are separate stores, so a step in one never retires
/// what the other can redo: Redo takes the step undone last across both.
/// Nothing changes here: the Edit menu asks it to name the step.
pub fn setup_step_comes_first(
    model: &Model,
    symbol: &SymbolUiState,
    workspace: Workspace,
    direction: HistoryDirection,
) -> bool {
    if workspace != Workspace::Design {
        return false;
    }
    let (setup, drawing) = match direction {
        HistoryDirection::Undo => (
            model.simulation_setup_undo_sequence(),
            project_sequence(model, direction).max(document_sequence(model, symbol, direction)),
        ),
        HistoryDirection::Redo => (
            model.simulation_setup_redo_sequence(),
            model.live_project_redo_sequence().max(
                if model.workspace.content.active_view_type() == Some(ViewType::Symbol) {
                    document_sequence(model, symbol, direction)
                } else {
                    model.live_schematic_redo_sequence()
                },
            ),
        ),
    };
    project_step_is_newer(setup, drawing)
}

/// Undo the newest project design step, if one can be taken; `None` when
/// there is none to take.
// Application half of a model operation; it becomes a request.
pub fn undo_project_design(
    design: SchematicRestoreParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    selected_model: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(staged) = model.stage_project_undo()? else {
        return Ok(None);
    };
    take_project_step(design, model, wb, runs, selected_model, staged, "Undo").map(Some)
}

/// Redo the newest project design step undone, if one can be taken; `None`
/// when there is none to take.
// Application half of a model operation; it becomes a request.
pub fn redo_project_design(
    design: SchematicRestoreParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    selected_model: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(staged) = model.stage_project_redo()? else {
        return Ok(None);
    };
    take_project_step(design, model, wb, runs, selected_model, staged, "Redo").map(Some)
}

/// Take the staged step: its document to the front, its record applied, the
/// schematic it put back taken up and the requests it raises raised, even
/// when applying it failed part way, then the model finishes it and the sheet
/// it changed comes forward.
fn take_project_step(
    design: SchematicRestoreParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    selected_model: Option<&str>,
    staged: StagedProjectStep,
    operation: &str,
) -> Result<String, String> {
    if let Some(destination) = staged.destination().cloned() {
        activate_history_document(&mut *design.symbol, model, wb, &destination, operation);
    }
    let in_view = model.drawing_on_its_sheets().map(|drawing| {
        let key = model.workspace.content.active_schematic_reference().key();
        (key, drawing)
    });
    let mut effects = HistoryEffects::default();
    let applied = model.apply_project_step(staged, selected_model, &mut effects);
    let HistoryEffects {
        clear_selected_model,
        void_veriloga_evidence,
        restore_active_schematic,
    } = effects;
    if clear_selected_model {
        wb.outbox.push(ClearSelectedModel);
    }
    if void_veriloga_evidence {
        wb.outbox.push(VoidVerilogAEvidence);
    }
    if restore_active_schematic {
        restore_active_schematic_from_workspace(design, model, wb, runs);
    }
    let applied = applied?;
    let description = model.finish_project_step(applied)?;
    if let Some((key, drawing)) = in_view
        && model.workspace.content.active_schematic_reference().key() == key
    {
        let sheet = model.sheet_a_step_changes(&drawing);
        show_sheet_of_step(model, wb, sheet, operation);
    }
    Ok(description)
}

/// Bring forward `sheet`, the one a history step `operation` changes out of
/// view, as moving to it does, and say so: an undo never changes what the
/// reader cannot see, as Virtuoso and KiCad keep the reader where the change
/// is. Moving there is navigation, no step of its own.
fn show_sheet_of_step(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    sheet: Option<SheetId>,
    operation: &str,
) {
    let Some(sheet) = sheet else {
        return;
    };
    let name = model.sheet_name(sheet);
    if model.activate_sheet(sheet, |_| {}).is_ok() {
        wb.prompt(format!(
            "{operation} switched to sheet \u{201c}{name}\u{201d} to restore it."
        ));
    }
}

/// Bring the document a history step restores to the front: the editor
/// takes up the drawing the model swapped in, and the console says so.
pub fn activate_history_document(
    symbol: &mut SymbolUiState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    reference: &CellViewRef,
    operation: &str,
) {
    if model.activate_history_document(reference) {
        bump_active_schematic_epoch(symbol, model, wb);
        wb.prompt(format!(
            "{operation} switched to {} to restore it.",
            reference.display_path()
        ));
    }
}
