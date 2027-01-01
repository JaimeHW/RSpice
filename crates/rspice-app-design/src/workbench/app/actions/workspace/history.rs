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

use crate::state::{CellViewRef, Component, SheetId, ViewType};
use crate::workbench::app::actions::stimulus;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::{HistoryEffects, StagedProjectStep};
use crate::workbench::framework::requests::{
    ClearSelectedModel, FollowDeckFiles, VoidVerilogAEvidence,
};
use crate::workbench::state::{
    InlineEditAuthority, InlineEditField, InlineEditSession, SharedEdit, StimulusEditorState,
    WorkbenchSession, Workspace,
};
use rspice_app_runs::simulation::SimulationController;
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_design::schematic::document::SchematicDocument;

use super::next_step::{
    NextStep, document_changed_sentence, document_sequence, next_history_step, project_sequence,
    setup_sequence,
};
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

    /// What the command did, as the notice of a step taken begins.
    const fn taken(self) -> &'static str {
        match self {
            Self::Undo => "Undo took back",
            Self::Redo => "Redo put back",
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

/// The step itself: the netlist page's own, where the shell hands that step,
/// and otherwise the one [`next_history_step`] answers. With nothing to step
/// the command is silent: the Edit menu already shows it disabled. A step of
/// the project or the setup taken where the page it edited may be off screen
/// says what it took back.
fn take_step<H>(
    host: &mut H,
    lend: fn(&mut H) -> HistoryStepParts<'_>,
    netlist: Option<NetlistHistoryStep<H>>,
    direction: HistoryDirection,
) {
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
    let workspace = parts.wb.workspace;
    let step = next_history_step(
        parts.model,
        parts.design.restore.symbol,
        workspace,
        direction,
    );
    if direction == HistoryDirection::Redo && step.is_taken() && step != NextStep::Setup {
        // A step committed in either history since an undo replaces what
        // the other can redo.
        parts.model.retire_replaced_redo_steps();
    }
    match step {
        NextStep::None => {}
        NextStep::Refused(refusal) => parts.wb.prompt_warning(refusal),
        NextStep::Setup => {
            let page = match direction {
                HistoryDirection::Undo => parts.model.simulation_setup_undo_description(),
                HistoryDirection::Redo => parts.model.simulation_setup_redo_description(),
            }
            .map(str::to_owned);
            if take_setup_history_step(&mut parts, direction)
                && workspace == Workspace::Design
                && let Some(page) = page
            {
                let taken = direction.taken();
                parts.wb.prompt(format!("{taken} the {page} edit."));
            }
        }
        NextStep::Project if workspace == Workspace::Stimulus => {
            take_stimulus_step(&mut parts, direction);
        }
        NextStep::Project if workspace == Workspace::Simulate => {
            take_project_history_step(&mut parts, direction);
        }
        NextStep::Project => take_project_step_and_say_so(&mut parts, direction),
        NextStep::Document => {
            take_document_history_step(&mut parts, direction);
        }
        NextStep::Joined => take_joined_steps(&mut parts, direction),
    }
}

/// Take the project history's step `direction` and say what it took back,
/// unless it brought another document or sheet forward, which says it too.
fn take_project_step_and_say_so(parts: &mut HistoryStepParts<'_>, direction: HistoryDirection) {
    parts.wb.prompt = None;
    let step = parts
        .model
        .project_step_description(direction == HistoryDirection::Undo)
        .map(str::to_owned);
    if take_project_history_step(parts, direction)
        && parts.wb.prompt.is_none()
        && let Some(step) = step
    {
        let taken = direction.taken();
        parts.wb.prompt(format!("{taken} \u{201c}{step}\u{201d}."));
    }
}

/// Take the Stimulus Library's step `direction`, and select the stimulus it
/// changed: the one it put back, renamed or edited. A step that took a
/// stimulus away leaves the selection to fall to the first one left.
fn take_stimulus_step(parts: &mut HistoryStepParts<'_>, direction: HistoryDirection) {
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
/// are taken back, or put back, together and keep sharing one.
fn take_joined_steps(parts: &mut HistoryStepParts<'_>, direction: HistoryDirection) {
    let setup = |model: &Model| setup_sequence(model, direction);
    let drawing = |parts: &HistoryStepParts<'_>| {
        document_sequence(parts.model, parts.design.restore.symbol, direction)
    };
    let gesture = drawing(parts);
    if gesture.is_none() {
        return;
    }
    let with_project = project_sequence(parts.model, direction) == gesture;
    crate::state::one_undo_step(|| {
        while setup(parts.model) == gesture && take_setup_history_step(parts, direction) {}
        // The project's step brought what the drawing's places: Redo puts it
        // back first, and Undo takes it back once nothing placed uses it.
        if with_project && direction == HistoryDirection::Redo {
            take_project_history_step(parts, direction);
        }
        while drawing(parts) == gesture && take_document_history_step(parts, direction) {}
        if with_project && direction == HistoryDirection::Undo {
            take_project_history_step(parts, direction);
        }
    });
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
/// on the drawings not in front, or say why it cannot be taken. Whether it
/// was.
fn take_project_history_step(
    parts: &mut HistoryStepParts<'_>,
    direction: HistoryDirection,
) -> bool {
    let Some(sequence) = project_sequence(parts.model, direction) else {
        return false;
    };
    let undo = direction == HistoryDirection::Undo;
    if parts.model.another_sheet_in_step(sequence, undo).is_none() {
        return step_the_project(parts, direction);
    }
    // The drawings go back before the cell they place and come again after
    // it. Whether the project's part can be taken is asked first, so nothing
    // is left half taken.
    if undo && !matches!(parts.model.stage_project_undo(), Ok(Some(_))) {
        return step_the_project(parts, direction);
    }
    let taken = crate::state::one_undo_step(|| {
        if undo {
            parts.model.take_joined_sheet_steps(sequence, true);
            step_the_project(parts, direction)
        } else {
            let taken = step_the_project(parts, direction);
            if taken {
                parts.model.take_joined_sheet_steps(sequence, false);
            }
            taken
        }
    });
    parts.model.sheets_in_step.clear();
    taken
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
    let undo = HistoryDirection::Undo;
    take_project_step(design, model, wb, runs, selected_model, staged, undo).map(Some)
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
    let redo = HistoryDirection::Redo;
    take_project_step(design, model, wb, runs, selected_model, staged, redo).map(Some)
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
    direction: HistoryDirection,
) -> Result<String, String> {
    let step = model.project_step_description(direction == HistoryDirection::Undo);
    let operation = &format!(
        "{} of \u{201c}{}\u{201d}",
        direction.label(),
        step.unwrap_or_default()
    );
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
        moved_decks,
        restore_active_schematic,
    } = effects;
    if clear_selected_model {
        wb.outbox.push(ClearSelectedModel);
    }
    if void_veriloga_evidence {
        wb.outbox.push(VoidVerilogAEvidence);
    }
    if moved_decks {
        wb.outbox.push(FollowDeckFiles);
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
