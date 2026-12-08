//! What the inspector says about the stimulus the browser is on.
//!
//! The stage states what a stimulus *is* — its shape, its quantity, the
//! fields its line carries. This dock states everything about it that is not
//! in the stimulus: which sources in the design follow it, which analyses read
//! them, and the record's own bookkeeping. That is the split every other
//! workspace's inspector keeps between the object and the world it sits in.
//!
//! Nothing here derives a fact. The users are
//! [`crate::workbench::app::actions::stimulus::design_users`], the consumers
//! are the ones the plan resolved onto those users, the cards come from the
//! netlister through the same walk the Studio's Excitations ledger lists, the
//! engine contract is `source_contract` asked about an empty card of this
//! family, and the purpose is committed as a waveform field is: one step of
//! the project's Undo.

use egui::{Sense, Ui};

use crate::simulation::placed_sources::SourceConsumer;
use crate::state::stimulus_library::definition::StimulusDefinition;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::MessageId;
use crate::workbench::app::actions::stimulus::{self as stimulus_actions, StimulusUser};
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::PURPOSE_FIELD;

use super::super::super::design_system::{
    card_well, panel_bleed, property_row, property_row_input_with_hint, property_row_wrapped,
};
use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::panels::section_header;

/// The line that names one user, and the air an entry keeps either side of
/// the rule that separates it from the next.
const NAME_ROW_HEIGHT: f32 = 20.0;
const ENTRY_FOOT: f32 = 7.0;
/// Air between the name line and the card under it.
const CARD_GAP: f32 = 3.0;
/// The verb row under a user's card: how tall one verb is, the air between
/// two of them, and the air above the row.
///
/// egui gives the row the theme's interact height rather than its content's,
/// so the region is four points taller than the verbs in it and the air under
/// the row measures four more than [`ENTRY_FOOT`] says. Measured at the dock's
/// 312 pt width: name line 67..87, card 90..108, verbs 116..136, rule at 147,
/// next entry at 155.
const ACTION_HEIGHT: f32 = 20.0;
const ACTION_GAP: f32 = 4.0;
const ACTION_GAP_Y: f32 = 4.0;
/// How far a verb's hover fill reaches past its words, which is what the kit's
/// own header actions keep.
const ACTION_PAD: f32 = 6.0;

/// One thing the reader asked the inspector to do, collected while painting so
/// no section mutates the design under the sections after it.
enum Verb {
    /// Show one user on the drawing it is in.
    Reveal(usize),
    /// Open Component Properties on one user.
    Properties(usize),
    /// Give one user the stimulus's values as its own.
    MakeLocalCopy(usize),
    /// Open the plan page that lists which analyses read which excitation.
    OpenPlanReaders,
    /// Open a test that chooses the stimulus on its Stimuli page, saying
    /// what it drives with it.
    ShowTest(crate::product::SimulationPlanId, String),
    /// Keep the purpose a reader is typing, without making it an edit yet.
    TypePurpose(String),
    /// Write the purpose into the stimulus, as one undoable step.
    CommitPurpose(String),
    /// Drop the purpose being typed, leaving the one the stimulus holds.
    CancelPurpose,
}

pub fn show(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let library = &cx.model.workspace.content.stimulus_library;
    let Some(definition) = cx
        .state
        .selected_stimulus_definition
        .as_deref()
        .and_then(|name| library.by_name(name))
        .cloned()
    else {
        // Nothing selected is not a subject. A section headed to say so,
        // over a count the browser's own band prints, is a panel of two rows
        // about the absence of one.
        return;
    };

    let users = stimulus_actions::design_users(cx.model, definition.name());
    let chosen = stimulus_actions::tests_choosing(cx.model, definition.id());
    let mut verbs = Vec::new();
    users_section(ui, cx, &users, &chosen, &mut verbs);
    if consumers_section(ui, cx, &users) {
        verbs.push(Verb::OpenPlanReaders);
    }
    definition_section(ui, cx, &definition, &mut verbs);
    for verb in verbs {
        apply(cx, &definition, &users, verb);
    }
}

/// Which sources the active test's design reaches follow this stimulus, with
/// the verbs on each of them, and which tests drive sources with it by their
/// own choice, `chosen`, each with Show.
fn users_section(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    users: &[StimulusUser],
    chosen: &[(crate::product::SimulationPlanId, String)],
    verbs: &mut Vec<Verb>,
) {
    let messages = cx.wb.messages();
    section_header(
        ui,
        &messages.text(MessageId::StimulusUsersSection),
        Some(&(users.len() + chosen.len()).to_string()),
    );
    if users.is_empty() && chosen.is_empty() {
        muted_inspector_copy(ui, &messages.text(MessageId::StimulusUsersNone));
        return;
    }
    for (index, user) in users.iter().enumerate() {
        if index > 0 {
            user_rule(ui);
        }
        user_entry(ui, cx, user, index, verbs);
    }
    for (index, (test, sentence)) in chosen.iter().enumerate() {
        if index > 0 || !users.is_empty() {
            user_rule(ui);
        }
        muted_inspector_copy(ui, sentence);
        ui.add_space(ACTION_GAP_Y);
        ui.push_id(("chosen by test", index), |ui| {
            if action(ui, "Show") {
                verbs.push(Verb::ShowTest(*test, sentence.clone()));
            }
        });
    }
}

/// The hairline between two users.
///
/// A rule across the panel, not a box around each instance: the section is one
/// list of one kind of thing, so one edge between two entries says what four
/// edges around each of them said — and says it in the register the panel's
/// own section headers are ruled in, rather than in a second one.
fn user_rule(ui: &mut Ui) {
    let palette = Tokens::get(ui.ctx()).color;
    ui.add_space(ENTRY_FOOT);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(
        panel_bleed(ui, rect).x_range(),
        rect.center().y,
        egui::Stroke::new(1.0, palette.border),
    );
    ui.add_space(ENTRY_FOOT);
}

/// One user: which instance it is, where the run reaches it, the line it
/// really writes, and what can be done to it from here.
///
/// Three lines on the panel's own inset, with no container. A box around each
/// instance drew four edges to say what the rule between two of them says, and
/// charged every entry two insets, a corner radius and a second surface tone
/// for it — which is what made a list of two instances read as a feed of two
/// cards rather than as a section of the inspector.
fn user_entry(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    user: &StimulusUser,
    index: usize,
    verbs: &mut Vec<Verb>,
) {
    let messages = cx.wb.messages();
    let palette = Tokens::get(ui.ctx()).color;
    // The occurrence is where the run reaches this instance; at the design
    // root "/" is not a place the reader has to be told about.
    let occurrence = (user.occurrence != "/").then_some(user.occurrence.as_str());
    // The instance and where the run reaches it share one line: two
    // registers of one fact, and a reader comparing two entries reads down
    // one column for each of them.
    let (row, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), NAME_ROW_HEIGHT),
        Sense::hover(),
    );
    let spoken = std::iter::once(user.source.reference.as_str())
        .chain(occurrence)
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &spoken));
    let reference = ui.painter().layout_no_wrap(
        user.source.reference.clone(),
        theme::mono(tokens::FS_1, FontWeight::Medium),
        palette.text,
    );
    let reference_width = reference.size().x;
    ui.painter().galley(
        egui::pos2(row.left(), row.center().y - reference.size().y * 0.5),
        reference,
        palette.text,
    );
    let micro = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    if let Some(occurrence) = occurrence {
        let galley =
            ui.painter()
                .layout_no_wrap(occurrence.to_owned(), micro.clone(), palette.text_faint);
        ui.painter().galley(
            egui::pos2(
                row.left() + reference_width + 8.0,
                row.center().y - galley.size().y * 0.5,
            ),
            galley,
            palette.text_faint,
        );
    }
    // A user drawn in another occurrence carries one of its three verbs and
    // says why on the line's hover, rather than spending two wrapped lines of
    // the panel on it for every such instance.
    if !user.on_this_sheet {
        response.on_hover_text(messages.text(MessageId::StimulusUserElsewhere));
    }

    ui.add_space(CARD_GAP);
    card_well(ui, user.source.card.as_deref().map_err(String::as_str), 0.0);
    user_verbs(ui, cx, user, index, verbs);
}

/// The verbs on one user, under the line they act on.
///
/// Each is as wide as its own words and they run from the panel's inset, so
/// the first verb is at one x on every entry. Stretched across the panel in
/// equal thirds — which is what the boxed card did — the same verb was a
/// different width and a different place on every entry, and a two-verb
/// user's buttons came out half as wide again as a three-verb one's.
///
/// Every verb but the first addresses the instance by a component id, which
/// means something only inside the buffer on screen. A user drawn in
/// another occurrence is therefore offered the one verb that reaches it, and
/// carries no control that would edit whichever instance of the open sheet
/// happened to share that id.
fn user_verbs(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    user: &StimulusUser,
    index: usize,
    verbs: &mut Vec<Verb>,
) {
    let messages = cx.wb.messages();
    ui.add_space(ACTION_GAP_Y);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = ACTION_GAP;
        if action(ui, &messages.text(MessageId::StimulusShowInSchematic)) {
            verbs.push(Verb::Reveal(index));
        }
        if !user.on_this_sheet {
            return;
        }
        if action(ui, &messages.text(MessageId::StimulusOpenPropertiesShort)) {
            verbs.push(Verb::Properties(index));
        }
        if action(ui, &messages.text(MessageId::StimulusMakeLocalCopy)) {
            verbs.push(Verb::MakeLocalCopy(index));
        }
    });
}

/// Which analyses read the users, and as what.
///
/// Absent when no user is read at all: a heading over nothing is a section
/// the reader has to rule out, and the section above already states how many
/// placed sources follow the stimulus.
///
/// A row opens the plan page that lists these readings, which is the route the
/// Studio's own Excitations rail takes — this dock states which analyses read a
/// definition, and the plan is where one is changed.
fn consumers_section(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, users: &[StimulusUser]) -> bool {
    let messages = cx.wb.messages();
    let rows: Vec<(&str, &SourceConsumer)> = users
        .iter()
        .flat_map(|user| {
            user.source
                .consumers
                .iter()
                .map(move |consumer| (user.source.reference.as_str(), consumer))
        })
        .collect();
    if rows.is_empty() {
        return false;
    }
    section_header(
        ui,
        &messages.text(MessageId::StimulusConsumersSection),
        Some(&rows.len().to_string()),
    );
    let mut opened = false;
    for (reference, consumer) in rows {
        let text = messages.format(
            if consumer.reads() {
                MessageId::StimulusConsumerRow
            } else {
                MessageId::StimulusConsumerDisabled
            },
            &[
                ("analysis", consumer.analysis.as_str()),
                ("role", consumer.role),
            ],
        );
        let response = property_row_wrapped(ui, reference, &text).interact(Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                format!("{reference}: {text}"),
            )
        });
        theme::paint_focus_ring(ui, &response, response.rect);
        opened |= response.clicked();
    }
    opened
}

/// The record's own bookkeeping, and the one field of it a reader edits here.
fn definition_section(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    definition: &StimulusDefinition,
    verbs: &mut Vec<Verb>,
) {
    let messages = cx.wb.messages();
    let editor = &cx.state.stimulus_editor;
    // No name in the header's metadata: the browser's selected row and the
    // stage's own title both name the stimulus this panel is about.
    section_header(
        ui,
        &messages.text(MessageId::StimulusDefinitionSection),
        None,
    );
    // A record stamped while the clock could not be read, or read from a file
    // that did not say when it was written, holds no time: it shows no
    // Modified row rather than the clock's origin in 1970.
    if definition.modified_unix_ms() > 0 {
        property_row(
            ui,
            &messages.text(MessageId::StimulusFieldModified),
            &crate::time_compat::utc_stamp(definition.modified_unix_ms()),
        );
    }
    if cx.model.safe_mode.project_read_only() {
        property_row(
            ui,
            &messages.text(MessageId::StimulusFieldPurpose),
            &definition.purpose,
        );
        return;
    }
    let mut purpose = editor
        .field_text(definition.id(), PURPOSE_FIELD)
        .map_or_else(|| definition.purpose.clone(), str::to_owned);
    let response = property_row_input_with_hint(
        ui,
        &messages.text(MessageId::StimulusFieldPurpose),
        &mut purpose,
        &messages.text(MessageId::StimulusPurposeHint),
        false,
    );
    // Escape is the field's: it drops what was typed, and is no shortcut.
    crate::workbench::app_state::report_escape_owner(&response);
    if response.lost_focus() {
        verbs.push(if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            Verb::CancelPurpose
        } else {
            Verb::CommitPurpose(purpose)
        });
    } else if response.changed() || response.gained_focus() {
        verbs.push(Verb::TypePurpose(purpose));
    }
    // Owner and Stored were two rows that never varied: every definition is
    // the project's, and every one of them is in the project document.
}

/// One verb on a user, at the width of its own words.
///
/// Quiet until it is under the pointer, which is how every other verb the kit
/// hangs off a panel row behaves: three outlined boxes under each entry are
/// three more containers in a section whose whole fault was containers, and a
/// verb that is permanently drawn as a box competes with the card above it for
/// the entry's one piece of emphasis.
fn action(ui: &mut Ui, label: &str) -> bool {
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, t.color.text_dim);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 2.0 * ACTION_PAD, ACTION_HEIGHT),
        Sense::click(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    let hovered = ui.is_enabled() && response.hovered();
    if hovered {
        ui.painter().rect(
            rect,
            t.radius,
            t.color.bg_hover,
            egui::Stroke::new(1.0, t.color.border),
            egui::StrokeKind::Inside,
        );
    }
    let ink = if hovered {
        t.color.text
    } else {
        t.color.text_dim
    };
    ui.painter().galley(
        egui::pos2(
            rect.left() + ACTION_PAD,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        ink,
    );
    theme::paint_focus_ring_outset(ui, &response, rect);
    response.clicked()
}

/// Carry out one thing the reader asked for.
fn apply(
    cx: &mut Cx<'_, DesignFeature>,
    definition: &StimulusDefinition,
    users: &[StimulusUser],
    verb: Verb,
) {
    match verb {
        Verb::Reveal(index) => {
            if let Some(user) = users.get(index) {
                crate::workbench::app::actions::reveal::placed_instance_in(
                    cx.model,
                    cx.wb,
                    user.source.occurrence.as_ref(),
                    user.source.component_id,
                );
            }
        }
        Verb::Properties(index) => {
            if let Some(user) = users.get(index) {
                crate::workbench::app::actions::property_edit::open_property_editor_in(
                    &mut cx.state.property_form_parts(),
                    cx.model,
                    cx.wb,
                    user.source.component_id,
                );
            }
        }
        Verb::MakeLocalCopy(index) => {
            if let Some(user) = users.get(index) {
                stimulus_actions::make_local_copy(cx.model, cx.wb, user.source.component_id);
            }
        }
        // The Excitations page command sets the page and opens the Simulate
        // workspace, once the inspector has drawn.
        Verb::OpenPlanReaders => cx.execute(ids::SIMULATION_EXCITATIONS),
        Verb::ShowTest(test, note) => {
            cx.wb
                .outbox
                .push(crate::workbench::framework::requests::OpenTestAt {
                    test,
                    analysis: None,
                    note,
                });
            cx.execute(ids::SIMULATION_EXCITATIONS);
        }
        Verb::TypePurpose(text) => {
            let elsewhere = cx
                .state
                .stimulus_editor
                .pending_field()
                .is_some_and(|edit| {
                    edit.stimulus != definition.id() || edit.field != PURPOSE_FIELD
                });
            if elsewhere {
                stimulus_actions::commit_pending_field(
                    &mut cx.state.selected_stimulus_definition,
                    &mut cx.state.stimulus_editor,
                    cx.model,
                    cx.wb,
                );
            }
            cx.state
                .stimulus_editor
                .set_field_text(definition.id(), PURPOSE_FIELD, text);
        }
        Verb::CommitPurpose(text) => stimulus_actions::commit_field(
            definition.id(),
            &mut cx.state.selected_stimulus_definition,
            &mut cx.state.stimulus_editor,
            cx.model,
            cx.wb,
            (PURPOSE_FIELD, &text),
        ),
        Verb::CancelPurpose => cx.state.stimulus_editor.clear_field(),
    }
}
