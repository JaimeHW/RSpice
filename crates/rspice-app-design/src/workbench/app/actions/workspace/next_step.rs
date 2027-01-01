//! Which step Undo or Redo takes where the reader is working.
//!
//! The menus, the toolbar, the palette and the keys offer what
//! [`next_history_step`] answers, and taking a step does what it answers, so
//! what is offered is what is taken. Nothing changes here.
//!
//! The project history and the history of the drawing in front are one
//! timeline as far as the reader is concerned, and a step never reaches past
//! a newer one. In Design, where the drawing is on screen, the newest step is
//! the one taken. Everywhere else only the project's can be, so a newer step
//! of the drawing leaves nothing to take: nothing undoes an edit of a sheet
//! that is not on screen.

use super::history::HistoryDirection;
use super::symbol_document::SymbolUiState;
use crate::state::{CellViewRef, UndoSequence, ViewType};
use crate::workbench::app_state::Model;
use crate::workbench::state::Workspace;

/// What Undo or Redo does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextStep {
    /// There is no step to take.
    None,
    /// The newest step cannot be taken here, for the reason this sentence
    /// gives.
    Refused(String),
    /// The simulation setup's step.
    Setup,
    /// The project's step.
    Project,
    /// The step of the drawing or the symbol in front.
    Document,
    /// The steps that one gesture recorded in the drawing in front and in the
    /// setup or the project, taken as the one step the reader made.
    Joined,
}

impl NextStep {
    /// Whether there is a step to take.
    #[must_use]
    pub const fn is_taken(&self) -> bool {
        !matches!(self, Self::None | Self::Refused(_))
    }
}

/// The step Undo or Redo `direction` takes in `workspace`.
#[must_use]
pub fn next_history_step(
    model: &Model,
    symbol: &SymbolUiState,
    workspace: Workspace,
    direction: HistoryDirection,
) -> NextStep {
    match workspace {
        // Its views step their own edits.
        Workspace::Results => NextStep::None,
        Workspace::Simulate | Workspace::Verify => {
            if tolerance_step_comes_first(model, symbol, workspace, direction) {
                project_step(model, symbol, direction)
            } else {
                setup_step(model, direction)
            }
        }
        // Design's Setup tab edits the setup, so its steps are weighed there
        // too: Undo right after a setup edit takes it back, and the next one
        // reaches the drawing's step before it.
        Workspace::Design if setup_step_is_newest(model, symbol, direction) => {
            setup_step(model, direction)
        }
        Workspace::Design if a_drawing_is_in_front(model) => {
            step_on_the_drawing(model, symbol, direction)
        }
        Workspace::Design
        | Workspace::Project
        | Workspace::Stimulus
        | Workspace::Models
        | Workspace::Netlist => step_away_from_the_drawing(model, symbol, workspace, direction),
    }
}

/// The newest step across the project and the drawing in front, which is on
/// screen.
fn step_on_the_drawing(
    model: &Model,
    symbol: &SymbolUiState,
    direction: HistoryDirection,
) -> NextStep {
    let project = project_sequence(model, direction);
    let document = document_sequence(model, symbol, direction);
    if is_newer(project, document) {
        return project_step(model, symbol, direction);
    }
    let Some(sequence) = document else {
        return NextStep::None;
    };
    // An edit of the symbol in front carries the sheets with it as it goes.
    if model.workspace.content.active_view_type() == Some(ViewType::Symbol) {
        return NextStep::Document;
    }
    let with_project = project == document;
    if let Some(refusal) = half_a_step(model, symbol, sequence, direction, with_project) {
        return NextStep::Refused(refusal);
    }
    if model.drawing_in_front_read_only() {
        return NextStep::Refused("The drawing is read-only.".to_owned());
    }
    if with_project || setup_sequence(model, direction) == document {
        NextStep::Joined
    } else {
        NextStep::Document
    }
}

/// The project's step where no drawing is on screen: only while it is the
/// newest across the project and the drawing in front, and only what is
/// taken without a sheet's own step. The Stimulus Library takes its own
/// changes and no other.
fn step_away_from_the_drawing(
    model: &Model,
    symbol: &SymbolUiState,
    workspace: Workspace,
    direction: HistoryDirection,
) -> NextStep {
    let undo = direction == HistoryDirection::Undo;
    let (newest, verb) = if undo {
        ("The newest change", "undo")
    } else {
        ("The change undone last", "redo")
    };
    let project = project_sequence(model, direction);
    let document = document_sequence(model, symbol, direction);
    let Some(sequence) = project.filter(|_| is_newer(project, document)) else {
        if document.is_none() {
            return NextStep::None;
        }
        let content = &model.workspace.content;
        let drawn_as = match content.active_view_type() {
            Some(ViewType::Symbol) => "symbol",
            _ => "schematic",
        };
        let cell = &content.active_view.cell;
        let verb = if undo { "Undo" } else { "Redo" };
        return NextStep::Refused(format!(
            "{newest} was made to the {drawn_as} of {cell}. {verb} it in Design."
        ));
    };
    // One gesture's step, as a paste that brought stimuli, is taken where it
    // was made.
    if let Some(sheet) = model.another_sheet_in_step(sequence, undo) {
        let cell = cell_of(sheet);
        return NextStep::Refused(format!(
            "{newest} was made to the schematic of {cell}. Open that schematic in Design to \
             {verb} it."
        ));
    }
    if workspace == Workspace::Stimulus && !model.next_project_step_is_stimulus_library(undo) {
        return NextStep::Refused(format!(
            "{newest} was not made to the stimuli. Open the Project page to {verb} it."
        ));
    }
    project_step(model, symbol, direction)
}

/// The project history's next step, or why it cannot be taken whole.
fn project_step(model: &Model, symbol: &SymbolUiState, direction: HistoryDirection) -> NextStep {
    let undo = direction == HistoryDirection::Undo;
    let Some(sequence) = project_sequence(model, direction) else {
        return NextStep::None;
    };
    let refusal = if model.project_step_document_changed(undo) {
        Some(document_changed_sentence(direction))
    } else {
        half_a_step(model, symbol, sequence, direction, true)
            .or_else(|| model.project_step_refusal(undo))
    };
    refusal.map_or(NextStep::Project, NextStep::Refused)
}

/// The setup history's next step.
fn setup_step(model: &Model, direction: HistoryDirection) -> NextStep {
    let can_step = match direction {
        HistoryDirection::Undo => model.can_undo_simulation_setup(),
        HistoryDirection::Redo => model.can_redo_simulation_setup(),
    };
    if can_step {
        NextStep::Setup
    } else {
        NextStep::None
    }
}

/// The Monte Carlo table and the rename of a variable write to the drawings.
/// Expose exactly those project steps in Simulate, in sequence with the setup
/// edits on the page.
fn tolerance_step_comes_first(
    model: &Model,
    symbol: &SymbolUiState,
    workspace: Workspace,
    direction: HistoryDirection,
) -> bool {
    workspace == Workspace::Simulate
        && model.next_project_step_is_from_simulate(direction == HistoryDirection::Undo)
        && is_newer(
            project_sequence(model, direction),
            document_sequence(model, symbol, direction),
        )
        && !setup_step_is_newest(model, symbol, direction)
}

/// Whether the setup's step is newer than the project's and the drawing's.
/// They are separate stores, so a step in one never retires what another can
/// redo: Redo takes the step undone last across them.
fn setup_step_is_newest(
    model: &Model,
    symbol: &SymbolUiState,
    direction: HistoryDirection,
) -> bool {
    is_newer(
        setup_sequence(model, direction),
        project_sequence(model, direction).max(document_sequence(model, symbol, direction)),
    )
}

/// Whether the drawing in front is one Design shows as a drawing: a source
/// view is not, nor is the deck of a project that has no schematic yet.
fn a_drawing_is_in_front(model: &Model) -> bool {
    matches!(
        model.workspace.content.active_view_type(),
        Some(ViewType::Symbol | ViewType::Schematic | ViewType::Testbench)
    ) && !model.is_netlist_first_without_schematic()
}

/// Whether the step at `one` is newer than the one at `other`. A history with
/// no step that way gives way to one that has a step.
fn is_newer(one: Option<UndoSequence>, other: Option<UndoSequence>) -> bool {
    one > other
}

/// Where the setup's next step `direction` sits in the global order.
pub(super) fn setup_sequence(model: &Model, direction: HistoryDirection) -> Option<UndoSequence> {
    match direction {
        HistoryDirection::Undo => model.simulation_setup_undo_sequence(),
        HistoryDirection::Redo => model.simulation_setup_redo_sequence(),
    }
}

/// Where the project history's next step `direction` sits in the global
/// order; none to redo once a newer step replaced it.
pub(super) fn project_sequence(model: &Model, direction: HistoryDirection) -> Option<UndoSequence> {
    match direction {
        HistoryDirection::Undo => model.project_undo_sequence(),
        HistoryDirection::Redo => model.live_project_redo_sequence(),
    }
}

/// Where the active document's next step `direction` sits in the global
/// order, the symbol editor's own history for a symbol and the schematic's
/// for a schematic; none to redo once a newer step replaced it.
pub(super) fn document_sequence(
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
        HistoryDirection::Redo => model.live_schematic_redo_sequence(),
    }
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
    let cell = cell_of(key);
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

/// The cell of the view that `key` names.
fn cell_of(key: &str) -> String {
    CellViewRef::from_key(key).map_or_else(|| key.to_owned(), |view| view.cell)
}

/// Why Undo or Redo `direction` refuses where the step it would take is
/// the project history's and something that step changed — a drawing, a
/// library, a setting — no longer stands as the step left it: an edit made
/// since, in another drawing or outside the history, changed it again.
pub(super) fn document_changed_sentence(direction: HistoryDirection) -> String {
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
