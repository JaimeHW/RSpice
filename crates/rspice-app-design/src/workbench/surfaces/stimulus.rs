//! The Stimulus Library instrument.
//!
//! One fused instrument rather than three panels: a stimulus is a single
//! object, and the three bands are what it is, what it does and what comes
//! out of it. They share a frame and are separated by a rule, because a card
//! per band would put two margins between facts that have to be read
//! together. What the stimulus is made of, its settings, stands in the right
//! panel beside them ([`settings`]), so the waveform has the page and a value
//! typed is seen in it.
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
//! The instrument never scrolls. It is laid out into the stage it is given:
//! a stage that scrolled would put the footer below the fold, which is the one
//! place a reader must never have to go looking for.

mod data_file;
mod footer;
mod identity;
pub(crate) mod new_menu;
pub(crate) mod problems;
mod proof;
mod pwl;
mod readings;
pub(crate) mod settings;
mod tones;

#[cfg(any(test, feature = "test-support"))]
pub mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Rect, Sense, Ui, UiBuilder, Vec2};

use crate::simulation::stimulus_realize::{PreviewTiming, StimulusRealization};
use crate::state::ContractStrength;
use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusFamily, StimulusId, StimulusKind,
};
use crate::ui::tokens::Tokens;
use crate::workbench::MessageId;
use crate::workbench::app_state::design_history::TestFollower;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::localization::MessageCatalog;
use crate::workbench::state::stimulus_editor::{LiveReading, read_field_from, stated_in_editor};
use crate::workbench::state::{NAME_FIELD, POINTS_FIELD, PreviewSpan};

use super::super::design_system::{WorkbenchIcon, empty_state_with_actions};

pub use problems::refresh as refresh_problems;
pub use readings::{StimulusReadings, StoredReading};

/// One thing the reader asked the instrument to do.
///
/// Collected while painting and applied afterwards, because a band that
/// mutated the library mid-frame would leave the bands after it describing a
/// definition the ones before it did not.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StageAction {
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
    /// Write one field, in the instance's own spelling: the name, a waveform
    /// field or one cell of a PWL table.
    CommitField {
        /// The property name the sheet uses.
        field: String,
        /// Authored text, empty meaning "leave it to the engine".
        value: String,
    },
    /// Drop the text being typed, leaving the field as the stimulus holds it.
    CancelField,
    /// Replace the authored PWL table.
    SetPoints(String),
    /// Select one PWL row, from the table or from its marker.
    SelectPoint(Option<usize>),
    /// Look through a different span.
    SetSpan(PreviewSpan),
    /// Place the next measurement cursor at this time.
    PlaceCursor(f64),
    /// Move one measurement cursor to this time.
    MoveCursor(rspice_ui_kit::plot::CursorId, f64),
    /// Take both measurement cursors off the plot.
    ClearCursors,
    /// Take back the last change to the project's stimuli.
    Undo,
    /// Put back the change Undo took back.
    Redo,
    /// The reader picked a file to import.
    Imported {
        /// What the file is read into.
        into: data_file::ImportInto,
        /// The file, read beside the window.
        file: rspice_app_services::io::file_exchange::PickedBinary,
    },
    /// Tell the reader why what they asked for was not done: a notice
    /// titled `title`, with `reason` under it, and the Console line.
    Refused {
        /// What was not done, such as `File not imported`.
        title: &'static str,
        /// Why.
        reason: String,
    },
    /// Answer a key whose command is greyed on screen with the reason it
    /// gives on hover, on the status line.
    Said(String),
    /// Copy text to the clipboard.
    Copy(String),
}

/// How firmly a finding speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// The stimulus cannot run as it stands: the deck would refuse it, the
    /// editor cannot read the text, or the name cannot be the stimulus's.
    /// Red, under the field.
    Error,
    /// It runs, but the engine puts another value in the field's place, or
    /// the value is very likely a mistake. Amber, under the field.
    Warning,
    /// It runs as written; this says what the field does that its label does
    /// not. Behind an information mark beside the field.
    Note,
}

/// One thing the engine contract says about this record.
///
/// A finding is shown at the field it is about, not in a list of its own: the
/// reader who can act on "TD2 is earlier than TD1" is the one looking at TD2,
/// and a strip that restated it somewhere else would be a second place to
/// keep in step with the first.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    /// The sheet field this is about, which is where it is shown.
    ///
    /// `None` for the generator's own refusals, which are about the whole
    /// specification rather than any one field, and which the footer states in
    /// the specification's place.
    pub field: Option<String>,
    pub severity: Severity,
    /// What it says.
    pub message: String,
}

impl Finding {
    /// Whether the stimulus cannot run while this stands.
    #[must_use]
    pub fn blocking(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// The stimulus on screen and what is said about it: all its settings read.
pub struct Subject {
    /// The definition as the project holds it.
    pub held: Arc<StimulusDefinition>,
    /// The definition with the field being typed laid over it.
    pub working: Arc<StimulusDefinition>,
    /// The working definition's parameters, read out of their text once per
    /// change: [`Subject::field`] looks a field up here.
    fields: Arc<HashMap<String, String>>,
    /// Whether the project is open read-only, which draws every field as
    /// the fact it is.
    pub read_only: bool,
    /// Which PWL row is selected.
    pub selected_point: Option<usize>,
    /// Everything the contract says about this record, errors first.
    pub findings: Vec<Finding>,
    /// The field the reader is typing into, if any.
    pub editing_field: Option<String>,
    /// The field that takes the keyboard this frame: the one a finding
    /// followed from the Problems page is about, or a new stimulus's name.
    pub focus_field: Option<String>,
}

/// Everything the bands read, resolved once per frame: the stimulus, and what
/// the page shows of it beside its settings.
pub struct Stage {
    /// The stimulus on screen.
    subject: Subject,
    /// Whether Undo here would take back a change to the stimuli.
    pub can_undo: bool,
    /// Whether Redo here would put one back.
    pub can_redo: bool,
    /// The engine's reading, over the chosen span, of the record a run
    /// reads: text typed into a field that refuses it is not part of it.
    pub realization: Arc<StimulusRealization>,
    /// The transient the preview resolved omitted fields against.
    pub timing: PreviewTiming,
    /// Which span the surface is looking through.
    pub span: PreviewSpan,
    /// Where the plot's measurement cursors stand.
    pub cursors: rspice_ui_kit::plot::CursorPair,
    /// The specification a run of this definition writes, in the project's
    /// own words, or the generator's refusals: text typed into a field that
    /// refuses it is not part of it, and a data file is named as the
    /// stimulus names it, never by the copy a run may read in its place.
    pub spec: Arc<Result<String, Vec<String>>>,
    /// Every placed source the active test's design reaches that follows
    /// this stimulus.
    pub users: Arc<[TestFollower]>,
    /// The sources the active test drives with it by its own choice, by name.
    pub chosen: Vec<String>,
    /// How many uses it has in the whole project: the placed sources that
    /// follow it, in every cell view whether the test reaches it or not, and
    /// the sources every test drives with it.
    pub project_users: usize,
}

impl std::ops::Deref for Stage {
    type Target = Subject;

    fn deref(&self) -> &Subject {
        &self.subject
    }
}

impl Subject {
    /// What the working definition says for one field, as
    /// [`read_field`](crate::workbench::state::read_field) reads it.
    #[must_use]
    pub fn field(&self, field: &str) -> String {
        read_field_from(&self.working, &self.fields, field)
    }

    /// How many findings the deck would refuse.
    pub fn errors(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.blocking())
            .count()
    }

    /// What the contract says about one field, in the order it said it.
    ///
    /// Matched on the field the rule named rather than on whether its sentence
    /// happens to contain the field's label: `Before TD the output holds V1.`
    /// names two fields and is about one of them, and a label spelled `Delay`
    /// would have matched neither.
    pub fn field_findings<'s>(&'s self, field: &'s str) -> impl Iterator<Item = &'s Finding> {
        self.findings
            .iter()
            .filter(move |finding| finding.field.as_deref() == Some(field))
    }
}

/// Band heights, in the order the instrument stacks them.
///
/// The footer is fixed and the identity band is one row tall, and a line more
/// while it states why a typed name cannot be taken. The plot takes what is
/// left: it is the band that gains from room.
///
/// Nothing here is measured from what the contract says. The footer used to
/// grow a line per finding, which it took out of the plot: typing a value the
/// engine objects to shrank the waveform that was there to show you what the
/// value did.
pub const IDENTITY_HEIGHT: f32 = 36.0;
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
    let stimulus = stage.held.id();
    for action in actions {
        apply(cx, stimulus, action);
    }
}

/// The question deleting stimuli that sources follow or tests choose, or
/// several at once, asks, whichever route asked for the delete.
///
/// It names every source that follows them, because each of them is about to
/// be given the values it drives as its own, and every test that chooses
/// them, because each will drive those sources as drawn. One stimulus nothing
/// uses never reaches here.
fn ask_before_deleting(ui: &Ui, cx: &mut Cx<'_, DesignFeature>) {
    use crate::ui::widgets::{Dialog, DialogChoice, DialogSize};
    use crate::workbench::app::actions::stimulus;

    let ids = cx.state.stimulus_editor.pending_delete().to_vec();
    if ids.is_empty() {
        return;
    }
    let Some(question) = stimulus::delete_question(cx.model, cx.wb.messages(), &ids) else {
        // Nothing is left to ask about: what used them has gone.
        cx.state.stimulus_editor.take_pending_delete();
        stimulus::delete_definitions(&ids, cx.state.stimulus_parts(), cx.model, cx.wb);
        return;
    };
    let choice = Dialog::new(question.title.clone(), question.answer.clone())
        .description(question.lines.join(" "))
        .size(DialogSize::Confirmation)
        .ghost("Cancel")
        .show(ui.ctx(), |ui| {
            for line in &question.lines {
                ui.label(line.as_str());
            }
        });
    match choice {
        DialogChoice::Primary => {
            cx.state.stimulus_editor.take_pending_delete();
            stimulus::delete_definitions(&ids, cx.state.stimulus_parts(), cx.model, cx.wb);
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            cx.state.stimulus_editor.take_pending_delete();
        }
        DialogChoice::Secondary | DialogChoice::None => {}
    }
}

/// The empty state, which offers the one verb that resolves it: New ▸, the
/// same type menu the toolbar's New opens.
fn show_empty(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let messages = cx.wb.messages();
    let title = messages.text(MessageId::StimulusLibraryEmpty);
    let detail = messages.text(MessageId::StimulusLibraryEmptyDetail);
    let writable = cx.model.stimuli_refusal().is_none();
    let mut chosen = None;
    empty_state_with_actions(ui, WorkbenchIcon::StimulusLibrary, &title, &detail, |ui| {
        chosen = new_menu::empty_state_button(ui, messages, writable);
    });
    if let Some((family, kind)) = chosen {
        crate::workbench::app::actions::stimulus::new_definition(
            family,
            kind,
            cx.state.stimulus_parts(),
            cx.model,
            cx.wb,
        );
    }
}

/// What the panel's settings read: the stimulus the browser is on, or the
/// library's first while it is on none. `None` for an empty library.
///
/// A field asked to take the keyboard is the panel's to give it to, unless it
/// is the name, which stands on the page.
pub(crate) fn settings_subject(cx: &mut Cx<'_, DesignFeature>) -> Option<Subject> {
    select_first_if_unresolved(cx);
    let timing = crate::workbench::app::actions::property_edit::stimulus_preview_timing(cx.model);
    let reading = read(cx, timing.rules)?;
    Some(subject(cx, &reading, |field| field != NAME_FIELD))
}

/// Read the definition the browser is on, by `rules`: the rules the active
/// test's run reads its card by.
///
/// A field typed into another stimulus is committed to it first: whatever
/// moved the selection on, what was typed belongs to the stimulus it was
/// typed into.
fn read(
    cx: &mut Cx<'_, DesignFeature>,
    rules: rspice_core::netlist::SourceRules,
) -> Option<LiveReading> {
    use crate::workbench::app::actions::stimulus;

    let name = cx.state.selected_stimulus_definition.clone()?;
    let selected = cx
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(&name)
        .map(StimulusDefinition::id);
    cx.state.stimulus_editor.numbers = (
        cx.model.preferences.quantity_presentation_policy(),
        cx.wb.number_locale,
    );
    if cx
        .state
        .stimulus_editor
        .pending_field()
        .is_some_and(|edit| Some(edit.stimulus) != selected)
    {
        stimulus::commit_pending_field(
            &mut cx.state.selected_stimulus_definition,
            &mut cx.state.stimulus_editor,
            cx.model,
            cx.wb,
        );
    }
    let name = cx.state.selected_stimulus_definition.clone()?;
    let held = cx
        .model
        .workspace
        .content
        .stimulus_library
        .shared_by_name(&name)?;
    let registry = &cx.state.property_registry;
    let readings = &mut cx.state.stimulus_readings;
    // The rules key the reading too.
    Some(
        cx.state
            .stimulus_editor
            .live_reading(held, rules, |record, run| {
                // Nothing typed: the record is the one the project holds, and
                // the list has read it already.
                if Arc::ptr_eq(record, held) && Arc::ptr_eq(run, held) {
                    let stored = readings.of(registry, held, rules);
                    return (
                        Arc::clone(&stored.spec),
                        Arc::clone(&stored.contract),
                        Arc::clone(&stored.engine_refusal),
                    );
                }
                let spec = StimulusRealization::spec(run).map_err(|errors| {
                    errors
                        .iter()
                        .map(|error| stated_in_editor(run.name(), error))
                        .collect()
                });
                (
                    Arc::new(spec),
                    Arc::new(stimulus::contract_findings_under(registry, record, rules)),
                    Arc::new(parser_refusal(run)),
                )
            }),
    )
}

/// The stimulus `reading` is of, and what is said about it. A field asked to
/// take the keyboard is taken here when `draws` says the caller draws it, and
/// left for the other part of the page when it does not.
fn subject(
    cx: &mut Cx<'_, DesignFeature>,
    reading: &LiveReading,
    draws: impl FnOnce(&str) -> bool,
) -> Subject {
    let id = reading.held.id();
    let editor = &mut cx.state.stimulus_editor;
    let selected_point = editor.selected_point(id);
    let editing_field = editor.editing_field(id).map(str::to_owned);
    let focus_field = editor.take_focus_field(draws);
    let typed_name = (editing_field.as_deref() == Some(NAME_FIELD))
        .then(|| editor.field_text(id, NAME_FIELD).map(str::to_owned))
        .flatten();
    let name_problem = {
        let library = &cx.model.workspace.content.stimulus_library;
        let messages = cx.wb.messages();
        let selected = cx.state.selected_stimulus_definition.as_deref();
        let name = typed_name.as_deref().unwrap_or(reading.record.name());
        cx.state
            .stimulus_editor
            .name_problem(library.stamp(), name, selected, messages, || {
                name_problem(library, messages, selected, name)
            })
    };
    Subject {
        held: Arc::clone(&reading.held),
        working: Arc::clone(&reading.record),
        fields: Arc::clone(&reading.params),
        read_only: cx.model.safe_mode.project_read_only(),
        selected_point,
        findings: findings(cx, reading, name_problem),
        editing_field,
        focus_field,
    }
}

/// Everything the page shows of the definition the browser is on.
///
/// A selection the library no longer holds resolves to nothing rather than to
/// an empty definition, and the caller falls back to the empty stage — which
/// cannot happen after [`select_first_if_unresolved`] except in the single
/// frame a delete lands on.
pub fn resolve(cx: &mut Cx<'_, DesignFeature>) -> Option<Stage> {
    use crate::workbench::app::actions::stimulus;
    use crate::workbench::app::actions::workspace::{HistoryDirection, next_history_step};

    let timing = crate::workbench::app::actions::property_edit::stimulus_preview_timing(cx.model);
    let variables =
        crate::workbench::app::actions::property_edit::stimulus_preview_variables(cx.model);
    let reading = read(cx, timing.rules)?;
    let subject = subject(cx, &reading, |field| field == NAME_FIELD);
    let can_step = |direction| {
        let symbol = &cx.state.symbol;
        !subject.read_only
            && next_history_step(cx.model, symbol, cx.wb.workspace, direction).is_taken()
    };
    let can_undo = can_step(HistoryDirection::Undo);
    let can_redo = can_step(HistoryDirection::Redo);
    let editor = &mut cx.state.stimulus_editor;
    if editor.opens(reading.held.id()) {
        cx.model.start_looking_at_table_files();
    }
    let span = editor.span_for(reading.held.id());
    let cursors = editor.cursors;
    let users = cx.model.test_followers().of(reading.held.id());
    let chosen = stimulus::chosen_in_this_test(cx.model, reading.held.id());
    let project_users = cx.model.stimulus_use_index().count(reading.held.id());
    let data_root = cx
        .model
        .workspace
        .content
        .project
        .data_root()
        .map(std::path::Path::to_path_buf);
    let realization = cx.state.stimulus_editor.realization(
        &reading.run,
        span,
        timing,
        &variables,
        data_root.as_deref(),
    );
    Some(Stage {
        subject,
        can_undo,
        can_redo,
        realization,
        timing,
        span,
        cursors,
        spec: reading.spec,
        users,
        chosen,
        project_users,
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
/// Errors are what stop a definition from becoming a card the reader meant:
/// the generator refusing to write one, a name the library cannot hold, text
/// in a field that is not a number, a value outside its sheet's range, and a
/// card the engine's own parser refuses. The rest is `source_contract`, at the
/// strength that module assigns: a refusal is an error because the deck would
/// refuse it, an advisory a warning, and a note a note.
///
/// Each one carries the field it is about, which `source_contract` has always
/// stated and this surface used to drop. Dropping it left the two bands that
/// show a finding to recover the field by looking for its label inside the
/// sentence, which attached one rule's advisory to every field it mentioned.
fn findings(
    cx: &Cx<'_, DesignFeature>,
    reading: &LiveReading,
    name_problem: Option<String>,
) -> Vec<Finding> {
    let record = &*reading.record;
    let mut findings = Vec::new();
    if let Some(message) = name_problem {
        findings.push(Finding {
            field: Some(NAME_FIELD.to_owned()),
            severity: Severity::Error,
            message,
        });
    }
    let stored = cx
        .state
        .stimulus_readings
        .get(&reading.held)
        .filter(|_| Arc::ptr_eq(&reading.record, &reading.held));
    match stored {
        // Nothing typed: what the list and the Problems page read off the
        // record the project holds.
        Some(stored) => findings.extend(stored.findings.iter().cloned()),
        None => findings.extend(record_findings(
            &cx.state.property_registry,
            RecordReading {
                record,
                params: &reading.params,
                spec: &reading.spec,
                contract: &reading.contract,
                engine_refusal: reading.engine_refusal.as_deref(),
            },
        )),
    }
    findings.sort_by_key(|finding| finding.severity);
    findings
}

/// What [`record_findings`] reads off one record.
struct RecordReading<'a> {
    record: &'a StimulusDefinition,
    params: &'a HashMap<String, String>,
    spec: &'a Result<String, Vec<String>>,
    contract: &'a [crate::state::SourceContractFinding],
    engine_refusal: Option<&'a str>,
}

/// What [`stored_findings`] reads off a record, and the findings it makes.
pub(crate) struct StoredFindings {
    /// The specification the generator writes, or its refusals.
    pub spec: Result<String, Vec<String>>,
    /// What the source contract says.
    pub contract: Vec<crate::state::SourceContractFinding>,
    /// What the engine's parser says when it refuses the card.
    pub engine_refusal: Option<String>,
    /// Every finding, errors first.
    pub findings: Vec<Finding>,
}

/// Everything wrong or worth saying about a stimulus as the project holds
/// it, read by `rules`, errors first: what the Problems page lists and the
/// library's rows mark. The instrument reads the same findings off the
/// record with the field being typed laid over it.
pub(crate) fn stored_findings(
    registry: &crate::properties::PropertyEditorSchema,
    record: &StimulusDefinition,
    rules: rspice_core::netlist::SourceRules,
) -> StoredFindings {
    let params = crate::state::parse_params_string(&record.params);
    let spec = StimulusRealization::spec(record).map_err(|errors| {
        errors
            .iter()
            .map(|error| stated_in_editor(record.name(), error))
            .collect()
    });
    let contract =
        crate::workbench::app::actions::stimulus::contract_findings_under(registry, record, rules);
    let engine_refusal = parser_refusal(record);
    let mut findings = record_findings(
        registry,
        RecordReading {
            record,
            params: &params,
            spec: &spec,
            contract: &contract,
            engine_refusal: engine_refusal.as_deref(),
        },
    );
    findings.sort_by_key(|finding| finding.severity);
    StoredFindings {
        spec,
        contract,
        engine_refusal,
        findings,
    }
}

/// What the field sheet, the contract, the generator and the engine's
/// parser say about one record, in that order. The generator and the parser
/// read the whole card, and are heard only when no field is at fault: what
/// they refuse then is that field again, in other words.
fn record_findings(
    registry: &crate::properties::PropertyEditorSchema,
    reading: RecordReading<'_>,
) -> Vec<Finding> {
    let record = reading.record;
    let spec = reading.spec;
    let mut findings = Vec::new();
    if let Some(sheet) = registry.get(record.component_type()) {
        for definition in settings::editable_fields(sheet, record) {
            let text = read_field_from(record, reading.params, &definition.name);
            if let Some(message) =
                crate::state::property_types::field_text_problem(&definition, &text)
            {
                findings.push(Finding {
                    field: Some(definition.name.clone()),
                    severity: Severity::Error,
                    message,
                });
            }
        }
    }
    for finding in reading.contract {
        findings.push(Finding {
            field: Some(finding.field.to_owned()),
            severity: match finding.strength {
                ContractStrength::Refusal => Severity::Error,
                ContractStrength::Advisory => Severity::Warning,
                ContractStrength::Note => Severity::Note,
            },
            message: finding.message.clone(),
        });
    }
    if let Err(errors) = spec
        && !findings.iter().any(Finding::blocking)
    {
        findings.extend(errors.iter().map(|message| Finding {
            field: None,
            severity: Severity::Error,
            message: message.clone(),
        }));
    }
    // The engine's own parser has the last word on a card. What it refuses
    // that nothing above already said is stated at the field its sentence
    // names; a field the editor could not read is said once, by the editor.
    if spec.is_ok()
        && !findings.iter().any(Finding::blocking)
        && let Some(finding) = engine_refusal(registry, record, reading.engine_refusal)
    {
        findings.push(finding);
    }
    findings
}

/// The engine parser's refusal of `record`'s card, read once per change.
///
/// A file stimulus is left to its preview, which reads the file; a field
/// holding a name the card cannot resolve is the test variables' to state,
/// so the card is read with none.
fn parser_refusal(record: &StimulusDefinition) -> Option<String> {
    if matches!(
        record.family(),
        StimulusFamily::PwlFile | StimulusFamily::WaveFile
    ) {
        return None;
    }
    crate::simulation::stimulus_realize::definition_spec(
        record,
        None,
        &crate::simulation::stimulus_realize::PreviewVariables::none(),
    )
    .err()
}

/// What the engine's parser says of this stimulus's card, when it refuses
/// it, at the field its sentence names.
fn engine_refusal(
    registry: &crate::properties::PropertyEditorSchema,
    record: &StimulusDefinition,
    reason: Option<&str>,
) -> Option<Finding> {
    // The preview's reading has already put the parser's words plainly; a
    // name the active test leaves without a value is the test's to fix, and
    // the preview says so.
    let reason = reason?;
    if crate::simulation::stimulus_realize::PreviewVariables::is_refusal(reason) {
        return None;
    }
    let reason = reason.trim().trim_end_matches('.');
    if reason.contains("expected numeric value") {
        return None;
    }
    let sheet = registry.get(record.component_type())?;
    Some(Finding {
        field: settings::field_named_in(sheet, reason),
        severity: Severity::Error,
        message: format!("The engine refuses this stimulus: {reason}."),
    })
}

/// Why `name` cannot be the name of the definition selected as `selected` in
/// `library`, if it cannot.
fn name_problem(
    library: &crate::state::StimulusLibrary,
    messages: MessageCatalog,
    selected: Option<&str>,
    name: &str,
) -> Option<String> {
    use crate::state::stimulus_library::definition::is_spice_identifier;

    let name = name.trim();
    if !is_spice_identifier(name) {
        return Some(messages.format(
            if name.is_empty() {
                MessageId::StimulusNameEmpty
            } else {
                MessageId::StimulusNameNotIdentifier
            },
            &[("name", name)],
        ));
    }
    let collides = library.definitions().iter().any(|other| {
        other.name().eq_ignore_ascii_case(name)
            && !selected.is_some_and(|current| other.name().eq_ignore_ascii_case(current))
    });
    collides.then(|| messages.format(MessageId::StimulusNameTaken, &[("name", name)]))
}

/// Lay the three bands into the stage and paint them.
fn paint(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, stage: &Stage, actions: &mut Vec<StageAction>) {
    let frame = ui.available_rect_before_wrap();
    let (rect, _) = ui.allocate_exact_size(frame.size(), Sense::hover());
    let seam_color = Tokens::get(ui.ctx()).color.border_strong;
    let identity = identity::height(ui, stage, rect.width());
    let proof = (rect.height() - identity - footer::HEIGHT - 2.0 * SEAM).max(0.0);

    let mut top = rect.top();
    let mut band = |height: f32| {
        let band = Rect::from_min_max(
            egui::pos2(rect.left(), top),
            egui::pos2(rect.right(), top + height),
        );
        top += height + SEAM;
        band
    };
    let identity_rect = band(identity);
    let proof_rect = band(proof);
    let footer_rect = band(footer::HEIGHT);

    for seam in [identity_rect, proof_rect] {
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
    in_band(ui, footer_rect, |ui| {
        footer::show(ui, cx, stage, actions);
    });
    data_file::collect_import(ui, cx, stage, actions);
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

/// Carry out one thing the reader asked for, on the page or in the panel's
/// settings, of the stimulus drawn there.
///
/// A field is committed to the stimulus it was typed into before anything
/// else is done: a press on another verb is the reader leaving the field, and
/// a verb that ran first would act on a stimulus that did not yet say what
/// the reader had typed.
pub(crate) fn apply(cx: &mut Cx<'_, DesignFeature>, stimulus_id: StimulusId, action: StageAction) {
    use crate::workbench::app::actions::stimulus;
    use crate::workbench::framework::command_registry::ids;

    let leaves_the_field = !matches!(
        action,
        StageAction::TypeField { .. }
            | StageAction::CommitField { .. }
            | StageAction::CancelField
            | StageAction::SelectPoint(_)
            | StageAction::SetSpan(_)
            | StageAction::PlaceCursor(_)
            | StageAction::MoveCursor(..)
            | StageAction::ClearCursors
            | StageAction::Copy(_)
            | StageAction::Refused { .. }
            | StageAction::Said(_)
    );
    if leaves_the_field {
        stimulus::commit_pending_field(
            &mut cx.state.selected_stimulus_definition,
            &mut cx.state.stimulus_editor,
            cx.model,
            cx.wb,
        );
    }
    match action {
        StageAction::SetFamily(family) => stimulus::edit_family(
            cx.state.selected_stimulus_definition.as_deref(),
            cx.model,
            cx.wb,
            family,
        ),
        StageAction::SetKind(kind) => stimulus::edit_kind(
            cx.state.selected_stimulus_definition.as_deref(),
            cx.model,
            cx.wb,
            kind,
        ),
        StageAction::TypeField { field, value } => {
            // Typing into a second field leaves the first: it is committed
            // before the second takes the slot.
            let elsewhere = cx
                .state
                .stimulus_editor
                .pending_field()
                .is_some_and(|edit| edit.stimulus != stimulus_id || edit.field != field);
            if elsewhere {
                stimulus::commit_pending_field(
                    &mut cx.state.selected_stimulus_definition,
                    &mut cx.state.stimulus_editor,
                    cx.model,
                    cx.wb,
                );
            }
            cx.state
                .stimulus_editor
                .set_field_text(stimulus_id, &field, value);
        }
        StageAction::CommitField { field, value } => stimulus::commit_field(
            stimulus_id,
            &mut cx.state.selected_stimulus_definition,
            &mut cx.state.stimulus_editor,
            cx.model,
            cx.wb,
            (&field, &value),
        ),
        StageAction::CancelField => cx.state.stimulus_editor.clear_field(),
        StageAction::SetPoints(points) => {
            stimulus::edit_field(stimulus_id, cx.model, cx.wb, POINTS_FIELD, &points);
        }
        StageAction::SelectPoint(index) => {
            cx.state.stimulus_editor.select_point(stimulus_id, index);
        }
        StageAction::SetSpan(span) => cx.state.stimulus_editor.span = span,
        StageAction::PlaceCursor(time) => {
            cx.state.stimulus_editor.cursors.place(time);
        }
        StageAction::MoveCursor(cursor, time) => {
            cx.state.stimulus_editor.cursors.set(cursor, time);
        }
        StageAction::ClearCursors => cx.state.stimulus_editor.cursors.clear(),
        StageAction::Undo => cx.execute(ids::UNDO),
        StageAction::Redo => cx.execute(ids::REDO),
        StageAction::Imported { into, file } => stimulus::start_import(
            &mut cx.state.stimulus_imports,
            cx.model,
            stimulus_id,
            into,
            file,
        ),
        StageAction::Refused { title, reason } => cx.model.report_failure(title, reason),
        StageAction::Said(text) => cx.wb.prompt(text),
        StageAction::Copy(text) => cx
            .wb
            .outbox
            .push(crate::workbench::framework::requests::ClipboardText(text)),
    }
}
