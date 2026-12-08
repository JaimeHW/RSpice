//! The Stimulus Library instrument.
//!
//! One fused instrument rather than four panels: a stimulus is a single
//! object, and the four bands are four things to know about that one object —
//! what it is, what it does, what it is made of, and what comes out of it.
//! They share a frame and are separated by a rule, because a card per band
//! would put three scroll bars and three margins between facts that have to be
//! read together.
//!
//! Nothing here interprets a waveform, a parameter name or a lifecycle word.
//! The curve and its readouts come from `simulation::stimulus_realize`, which
//! is the engine's own evaluator and resolvers; the parameter rows come from
//! the `PropertySheet` the registry already holds for the component type; the
//! findings come from `state::source_contract`; the card comes from the
//! netlister; who follows the stimulus comes from the project. This module
//! owns exactly one thing: where those facts land on screen, and which
//! keystroke changes which of them.
//!
//! The instrument never scrolls as a whole. It is laid out into the stage it
//! is given, and the two bands whose content is unbounded — the parameter
//! program and the findings under the card — scroll inside their own band. A
//! stage that scrolled would put the footer below the fold, which is the one
//! place a reader must never have to go looking for.

mod footer;
mod identity;
pub mod program;
mod proof;
mod pwl;

#[cfg(any(test, feature = "test-support"))]
pub mod tests;

use egui::{Rect, Sense, Ui, UiBuilder, Vec2};

use crate::simulation::stimulus_realize::{PreviewTiming, StimulusRealization};
use crate::state::ContractStrength;
use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusFamily, StimulusKind,
};
use crate::ui::tokens::Tokens;
use crate::workbench::MessageId;
use crate::workbench::app::actions::stimulus::StimulusUser;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::{NAME_FIELD, PreviewSpan};

use super::super::design_system::{WorkbenchIcon, empty_state_with_actions, labeled_icon_button};

/// One thing the reader asked the instrument to do.
///
/// Collected while painting and applied afterwards, because a band that
/// mutated the library mid-frame would leave the bands after it describing a
/// definition the ones before it did not.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum StageAction {
    /// Rename the working record.
    Rename(String),
    /// Switch the waveform shape, which resets the shape parameters.
    SetFamily(StimulusFamily),
    /// Switch the driven quantity, which keeps the card.
    SetKind(StimulusKind),
    /// Keep the text a reader is typing, without making it an edit yet.
    TypeField {
        /// The property name the sheet uses.
        field: String,
        /// The text as it currently stands.
        value: String,
    },
    /// Write one waveform field, in the instance's own spelling.
    CommitField {
        /// The property name the sheet uses.
        field: String,
        /// Authored text, empty meaning "leave it to the engine".
        value: String,
    },
    /// Replace the authored PWL table.
    SetPoints(String),
    /// Select one PWL row, from the table or from its marker.
    SelectPoint(Option<usize>),
    /// Look through a different span.
    SetSpan(PreviewSpan),
    /// Write the draft to the library.
    Apply,
    /// Discard the draft, as one undoable step.
    Revert,
    /// Copy the definition into an editable copy.
    Duplicate,
    /// Remove the stimulus, when nothing follows it.
    Delete,
    /// Import a data file and retain its bytes in the definition.
    ImportDataFile,
    /// Copy text to the clipboard.
    Copy(String),
    /// Arm the placement cursor with a source that follows the stimulus.
    ///
    /// Making a placed follower a local copy, and opening Component
    /// Properties on one, are the inspector's — it is where the users are
    /// listed, and it addresses an instance by a component id that means
    /// something only inside the buffer on screen.
    Place,
}

/// One thing the engine contract says about this record.
///
/// A finding is shown at the field it is about, not in a list of its own: the
/// reader who can act on "TD2 precedes TD1" is the one looking at TD2, and a
/// strip that restated it somewhere else would be a second place to keep in
/// step with the first.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    /// The sheet field this is about, which is where it is shown.
    ///
    /// `None` for the generator's own refusals, which are about the whole
    /// specification rather than any one field, and which the footer states in
    /// the specification's place.
    pub field: Option<&'static str>,
    /// Whether it blocks Apply.
    pub blocking: bool,
    /// What it says.
    pub message: String,
}

/// Everything the five bands read, resolved once per frame.
pub struct Stage {
    /// The definition as the library holds it.
    pub saved: StimulusDefinition,
    /// The definition as it is being edited, including the field in progress.
    pub working: StimulusDefinition,
    /// Whether the working record says anything the saved one does not.
    pub dirty: bool,
    /// Whether a step back is available.
    pub can_undo: bool,
    /// The engine's reading of the working record over the chosen span.
    pub realization: StimulusRealization,
    /// The transient the preview resolved omitted fields against.
    pub timing: PreviewTiming,
    /// Which span the surface is looking through.
    pub span: PreviewSpan,
    /// Which PWL row is selected.
    pub selected_point: Option<usize>,
    /// The specification this definition emits, or the generator's refusals.
    pub spec: Result<String, Vec<String>>,
    /// Every placed source the active test's design reaches that follows
    /// this stimulus.
    pub users: Vec<StimulusUser>,
    /// How many placed sources in the whole project follow it, in every cell
    /// view whether the test reaches it or not.
    pub project_users: usize,
    /// Everything the contract says about this record, errors first.
    pub findings: Vec<Finding>,
    /// The field the reader is typing into, if any.
    pub editing_field: Option<String>,
    /// Whether this frame should put the caret in the name field.
    pub focus_name: bool,
}

impl Stage {
    /// How many findings block Apply.
    pub fn errors(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.blocking)
            .count()
    }

    /// What the contract says about one field, in the order it said it.
    ///
    /// Matched on the field the rule named rather than on whether its sentence
    /// happens to contain the field's label: `Before TD the output holds V1,
    /// not 0` names two fields and is about one of them, and a label spelled
    /// `Delay` would have matched neither.
    pub fn field_findings<'s>(&'s self, field: &'s str) -> impl Iterator<Item = &'s Finding> {
        self.findings
            .iter()
            .filter(move |finding| finding.field.is_some_and(|named| named == field))
    }

    /// Why Apply is unavailable, or `None` when it is available.
    pub fn apply_block(&self) -> Option<String> {
        if let Some(error) = self.findings.iter().find(|finding| finding.blocking) {
            return Some(format!("Blocked · {}", error.message));
        }
        (!self.dirty).then(|| "No draft to apply".to_owned())
    }
}

/// Band heights, in the order the instrument stacks them.
///
/// The identity row and the footer are fixed, and the program band is as tall
/// as the sheet it holds and says so before it is painted
/// (`program::content_height`): a grid of fields does not become more legible
/// with more room, and it becomes unusable with less — a fixed slot for the
/// program showed three and a half of a pulse's seven fields and one of a
/// PWL's points whatever the screen. The plot does gain from room, so it takes
/// what is left, which is also what makes the instrument fit rather than
/// scroll.
///
/// Nothing here is measured from what the contract says. The footer used to
/// grow a line per finding, which it took out of the plot: typing a value the
/// engine objects to shrank the waveform that was there to show you what the
/// value did.
pub const IDENTITY_HEIGHT: f32 = 36.0;
/// Below this the plot is a line rather than a waveform, so the program band
/// yields — and scrolls — instead: a squashed curve proves nothing.
const PROOF_MINIMUM_HEIGHT: f32 = 120.0;
const SEAM: f32 = 1.0;

pub fn show(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    if cx.model.workspace.content.stimulus_library.is_empty() {
        show_empty(ui, cx);
        return;
    }
    select_first_if_unresolved(cx);
    let Some(stage) = resolve(cx) else {
        show_empty(ui, cx);
        return;
    };
    let mut actions = Vec::new();
    paint(ui, cx, &stage, &mut actions);
    ask_before_deleting(ui, cx);
    for action in actions {
        apply(cx, &stage, action);
    }
}

/// The second question a delete asks when it would cost something.
///
/// A stimulus with no unapplied draft is removed on the press (or refused,
/// naming its users, while anything follows it); one with an unapplied draft
/// says what deleting it costs first, because that is work the press throws
/// away.
fn ask_before_deleting(ui: &Ui, cx: &mut Cx<'_, DesignFeature>) {
    use crate::ui::widgets::{Dialog, DialogChoice, DialogSize};

    let Some(name) = cx.state.stimulus_editor.pending_delete().map(str::to_owned) else {
        return;
    };
    let consequence = crate::workbench::app::actions::stimulus::delete_needs_confirmation(
        cx.state.selected_stimulus_definition.as_deref(),
        &cx.state.stimulus_editor,
        cx.model,
    )
    .unwrap_or_default();
    let choice = Dialog::new(format!("Delete \u{201c}{name}\u{201d}?"), "Delete")
        .description(consequence.clone())
        .size(DialogSize::Confirmation)
        .ghost("Cancel")
        .show(ui.ctx(), |ui| {
            ui.label(consequence.as_str());
        });
    match choice {
        DialogChoice::Primary => {
            cx.state.stimulus_editor.take_pending_delete();
            crate::workbench::app::actions::stimulus::delete_definition(
                &mut cx.state.selected_stimulus_definition,
                &mut cx.state.stimulus_editor,
                cx.model,
                cx.wb,
            );
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            cx.state.stimulus_editor.take_pending_delete();
        }
        DialogChoice::Secondary | DialogChoice::None => {}
    }
}

/// The empty state, which offers the one verb that resolves it.
fn show_empty(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let messages = cx.wb.messages();
    let title = messages.text(MessageId::StimulusLibraryEmpty);
    let detail = messages.text(MessageId::StimulusLibraryEmptyDetail);
    let label = messages.text(MessageId::StimulusNewDefinition);
    let mut create = false;
    empty_state_with_actions(ui, WorkbenchIcon::Source, &title, &detail, |ui| {
        create |= labeled_icon_button(ui, WorkbenchIcon::Add, &label, false, 150.0).clicked();
    });
    if create {
        crate::workbench::app::actions::stimulus::new_definition(
            &mut cx.state.selected_stimulus_definition,
            &mut cx.state.stimulus_editor,
            cx.model,
            cx.wb,
        );
    }
}

/// Read the definition the browser is on, opening its draft if this is the
/// first frame that asked for it.
///
/// A selection the library no longer holds resolves to nothing rather than to
/// an empty definition, and the caller falls back to the empty stage — which
/// cannot happen after [`select_first_if_unresolved`] except in the single
/// frame a delete lands on.
pub fn resolve(cx: &mut Cx<'_, DesignFeature>) -> Option<Stage> {
    let name = cx.state.selected_stimulus_definition.clone()?;
    let saved = cx
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(&name)?
        .clone();
    let timing = crate::workbench::app::actions::property_edit::stimulus_preview_timing(cx.model);
    let editor = &mut cx.state.stimulus_editor;
    let draft = editor.draft_for(&saved);
    let working = draft.working().clone();
    let dirty = draft.is_dirty();
    let can_undo = draft.can_undo();
    let span = editor.span;
    let selected_point = editor.selected_point(saved.name());
    let editing_field = editor.editing_field(saved.name()).map(str::to_owned);
    let focus_name = editor.take_focus_name();
    let live = editor.live_record(saved.name(), &working);
    let spec = StimulusRealization::spec(&live);
    let users = crate::workbench::app::actions::stimulus::design_users(cx.model, &name);
    let project_users = cx.model.stimulus_users(saved.id()).len();
    let findings = findings(cx, &live, &spec);
    let data_root = cx
        .model
        .workspace
        .content
        .project
        .data_root()
        .map(std::path::Path::to_path_buf);
    let realization = cx
        .state
        .stimulus_editor
        .realization(&live, span, timing, data_root.as_deref())
        .clone();
    Some(Stage {
        saved,
        working: live,
        dirty,
        can_undo,
        realization,
        timing,
        span,
        selected_point,
        spec,
        users,
        project_users,
        findings,
        editing_field,
        focus_name,
    })
}

/// Select the first definition when the browser is on none, or on one the
/// library no longer holds.
///
/// The mockup does this rather than showing a "nothing selected" stage over a
/// list of definitions: the instrument's subject is a definition, and a
/// library that holds one always has a first.
fn select_first_if_unresolved(cx: &mut Cx<'_, DesignFeature>) {
    let resolved = cx
        .state
        .selected_stimulus_definition
        .as_deref()
        .is_some_and(|name| {
            cx.model
                .workspace
                .content
                .stimulus_library
                .by_name(name)
                .is_some()
        });
    if resolved {
        return;
    }
    cx.state.selected_stimulus_definition = cx
        .model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .first()
        .map(|definition| definition.name().to_owned());
}

/// Everything known to be wrong or worth saying about this record.
///
/// Errors are the two things that stop a definition from becoming a card: the
/// generator refusing to write one, and a name the library cannot hold. The
/// rest is `source_contract`, at the strength that module assigns — a refusal
/// blocks Apply because the deck would refuse it, and an advisory does not
/// because the card runs.
///
/// Each one carries the field it is about, which `source_contract` has always
/// stated and this surface used to drop. Dropping it left the two bands that
/// show a finding to recover the field by looking for its label inside the
/// sentence, which attached one rule's advisory to every field it mentioned.
fn findings(
    cx: &Cx<'_, DesignFeature>,
    record: &StimulusDefinition,
    spec: &Result<String, Vec<String>>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    for message in name_findings(cx, record) {
        findings.push(Finding {
            field: Some(NAME_FIELD),
            blocking: true,
            message,
        });
    }
    if let Err(errors) = spec {
        for message in errors {
            findings.push(Finding {
                field: None,
                blocking: true,
                message: message.clone(),
            });
        }
    }
    for finding in crate::workbench::app::actions::stimulus::contract_findings(
        &cx.state.property_registry,
        record,
    ) {
        findings.push(Finding {
            field: Some(finding.field),
            blocking: finding.strength == ContractStrength::Refusal,
            message: finding.message,
        });
    }
    findings.sort_by_key(|finding| !finding.blocking);
    findings
}

/// Why this name cannot be the definition's, if it cannot.
fn name_findings(cx: &Cx<'_, DesignFeature>, record: &StimulusDefinition) -> Vec<String> {
    use crate::state::stimulus_library::definition::is_spice_identifier;

    let mut findings = Vec::new();
    let name = record.name();
    if !is_spice_identifier(name) {
        findings.push(format!(
            "'{name}' is not a SPICE identifier, so no placed source could carry it"
        ));
    }
    let selected = cx.state.selected_stimulus_definition.as_deref();
    let collides = cx
        .model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .any(|other| {
            other.name().eq_ignore_ascii_case(name)
                && !selected.is_some_and(|current| other.name().eq_ignore_ascii_case(current))
        });
    if collides {
        findings.push(format!("This project already defines '{name}'"));
    }
    findings
}

/// Lay the four bands into the stage and paint them.
fn paint(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, stage: &Stage, actions: &mut Vec<StageAction>) {
    let frame = ui.available_rect_before_wrap();
    let (rect, _) = ui.allocate_exact_size(frame.size(), Sense::hover());
    let seam_color = Tokens::get(ui.ctx()).color.border_strong;
    let fixed = IDENTITY_HEIGHT + footer::HEIGHT + 3.0 * SEAM;
    let proof_and_program = (rect.height() - fixed).max(PROOF_MINIMUM_HEIGHT);
    let program = program::content_height(ui, cx, stage, rect.width())
        .min((proof_and_program - PROOF_MINIMUM_HEIGHT).max(0.0));
    let proof = proof_and_program - program;

    let mut top = rect.top();
    let mut band = |height: f32| {
        let band = Rect::from_min_max(
            egui::pos2(rect.left(), top),
            egui::pos2(rect.right(), top + height),
        );
        top += height + SEAM;
        band
    };
    let identity_rect = band(IDENTITY_HEIGHT);
    let proof_rect = band(proof);
    let program_rect = band(program);
    let footer_rect = band(footer::HEIGHT);

    for seam in [identity_rect, proof_rect, program_rect] {
        ui.painter().hline(
            rect.x_range(),
            seam.bottom(),
            egui::Stroke::new(SEAM, seam_color),
        );
    }

    in_band(ui, identity_rect, |ui| {
        identity::show(ui, cx, stage, actions);
    });
    in_band(ui, proof_rect, |ui| {
        proof::show(ui, cx, stage, actions);
    });
    in_band(ui, program_rect, |ui| {
        program::show(ui, cx, stage, actions);
    });
    in_band(ui, footer_rect, |ui| {
        footer::show(ui, cx, stage, actions);
    });
}

/// Lay one row out from both ends at once.
///
/// egui rows have a single cursor, so a right-aligned group added after a
/// greedy label is handed whatever is left — which at a narrow stage is a
/// negative width, and egui refuses that outright. Giving each end its own
/// rectangle makes the two halves independent: the trailing verbs keep their
/// room and the leading text is elided into what remains.
pub(super) fn split_row(
    ui: &mut Ui,
    height: f32,
    trailing_width: f32,
    leading: impl FnOnce(&mut Ui),
    trailing: impl FnOnce(&mut Ui),
) {
    let available = ui.available_rect_before_wrap();
    if available.width() <= 1.0 || available.height() <= 1.0 {
        return;
    }
    let height = height.min(available.height());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(available.width(), height), Sense::hover());
    // A trailing group narrower than one icon button is not a group, so the
    // row keeps its leading half whole and drops it rather than handing it a
    // sliver nothing fits in.
    let trailing_width = trailing_width.clamp(0.0, (rect.width() - 48.0).max(0.0));
    let trailing_width = if trailing_width < 24.0 {
        0.0
    } else {
        trailing_width
    };
    let lead = Rect::from_min_max(
        rect.min,
        egui::pos2(rect.right() - trailing_width, rect.bottom()),
    );
    let tail = Rect::from_min_max(egui::pos2(lead.right(), rect.top()), rect.max);
    let clip = ui.clip_rect();
    let mut lead_ui = ui.new_child(UiBuilder::new().max_rect(lead));
    lead_ui.set_clip_rect(clip.intersect(lead));
    lead_ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), leading);
    if tail.width() < 24.0 {
        return;
    }
    let mut tail_ui = ui.new_child(UiBuilder::new().max_rect(tail));
    tail_ui.set_clip_rect(clip.intersect(tail));
    tail_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), trailing);
}

/// Paint one band into exactly its rectangle, clipped to it.
///
/// The clip is what makes the band contract real: a band that overflowed would
/// paint over the seam below it and the instrument would read as one long
/// column with rules drawn through it.
fn in_band(ui: &mut Ui, rect: Rect, content: impl FnOnce(&mut Ui)) {
    if rect.height() <= 0.0 {
        return;
    }
    let mut band = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    band.set_clip_rect(ui.clip_rect().intersect(rect));
    band.set_min_size(Vec2::new(rect.width(), 0.0));
    band.set_max_size(rect.size());
    content(&mut band);
}

/// Carry out one thing the reader asked for.
fn apply(cx: &mut Cx<'_, DesignFeature>, stage: &Stage, action: StageAction) {
    use crate::workbench::app::actions::stimulus;

    match action {
        StageAction::Rename(name) => {
            cx.state.stimulus_editor.clear_field();
            stimulus::edit_name(
                cx.state.selected_stimulus_definition.as_deref(),
                &mut cx.state.stimulus_editor,
                cx.model,
                &name,
            );
        }
        StageAction::SetFamily(family) => {
            cx.state.stimulus_editor.clear_field();
            stimulus::edit_family(
                cx.state.selected_stimulus_definition.as_deref(),
                &mut cx.state.stimulus_editor,
                cx.model,
                family,
            );
        }
        StageAction::SetKind(kind) => {
            cx.state.stimulus_editor.clear_field();
            stimulus::edit_kind(
                cx.state.selected_stimulus_definition.as_deref(),
                &mut cx.state.stimulus_editor,
                cx.model,
                kind,
            );
        }
        StageAction::TypeField { field, value } => {
            let name = stage.saved.name().to_owned();
            cx.state
                .stimulus_editor
                .set_field_text(&name, &field, value);
        }
        StageAction::CommitField { field, value } => {
            cx.state.stimulus_editor.clear_field();
            stimulus::edit_field(
                cx.state.selected_stimulus_definition.as_deref(),
                &mut cx.state.stimulus_editor,
                cx.model,
                &field,
                &value,
            );
        }
        StageAction::SetPoints(points) => {
            cx.state.stimulus_editor.clear_field();
            stimulus::edit_field(
                cx.state.selected_stimulus_definition.as_deref(),
                &mut cx.state.stimulus_editor,
                cx.model,
                "pwl_data",
                &points,
            );
        }
        StageAction::SelectPoint(index) => {
            let name = stage.saved.name().to_owned();
            cx.state.stimulus_editor.select_point(&name, index);
        }
        StageAction::SetSpan(span) => cx.state.stimulus_editor.span = span,
        StageAction::Apply => stimulus::apply_draft(
            &mut cx.state.selected_stimulus_definition,
            &mut cx.state.stimulus_editor,
            cx.model,
            cx.wb,
        ),
        StageAction::Revert => stimulus::revert_draft(
            cx.state.selected_stimulus_definition.as_deref(),
            &mut cx.state.stimulus_editor,
            cx.model,
        ),
        StageAction::Duplicate => stimulus::duplicate_definition(
            &mut cx.state.selected_stimulus_definition,
            cx.model,
            cx.wb,
        ),
        StageAction::Delete => {
            if stimulus::delete_needs_confirmation(
                cx.state.selected_stimulus_definition.as_deref(),
                &cx.state.stimulus_editor,
                cx.model,
            )
            .is_some()
            {
                let name = stage.saved.name().to_owned();
                cx.state.stimulus_editor.ask_before_deleting(&name);
            } else {
                stimulus::delete_definition(
                    &mut cx.state.selected_stimulus_definition,
                    &mut cx.state.stimulus_editor,
                    cx.model,
                    cx.wb,
                );
            }
        }
        StageAction::ImportDataFile => stimulus::import_data_file(
            cx.state.selected_stimulus_definition.as_deref(),
            &mut cx.state.stimulus_editor,
            cx.model,
        ),
        StageAction::Copy(text) => cx
            .wb
            .outbox
            .push(crate::workbench::framework::requests::ClipboardText(text)),
        StageAction::Place => stimulus::place_selected_definition(
            cx.state.selected_stimulus_definition.as_deref(),
            &cx.state.stimulus_editor,
            cx.model,
            cx.wb,
        ),
    }
}
