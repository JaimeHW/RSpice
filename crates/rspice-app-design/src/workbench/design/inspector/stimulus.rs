//! The settings of the stimulus the browser is on, and what is said about it.
//!
//! The page shows a stimulus's waveform and the line it writes; this dock
//! holds what sets them. The fields its line carries come first
//! ([`instrument::settings`]), then what is not in the stimulus: which
//! sources in the project follow it and which tests choose it, the variables
//! of the active test its fields read and the values they take there, and the
//! note its author keeps with it.
//!
//! Nothing here derives a fact. The users are [`Model::stimulus_users`],
//! every source in every schematic of the project, and
//! [`Model::tests_choosing`]; the variables are the active test's, resolved
//! as its run resolves them; and the note is committed as a waveform field
//! is: as typed, one step of the project's Undo when it is let go, and never
//! in a project opened read-only.
//!
//! [`Model::stimulus_users`]: crate::workbench::app_state::Model::stimulus_users
//! [`Model::tests_choosing`]: crate::workbench::app_state::Model::tests_choosing

use std::sync::Arc;

use egui::{Sense, Ui};
use rspice_ui_kit::arranged::Noted as _;

use crate::state::stimulus_library::definition::StimulusDefinition;
use crate::state::{CellViewRef, InstancePath};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::Button;
use crate::workbench::MessageId;
use crate::workbench::app::actions::stimulus as stimulus_actions;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::StimulusUser;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::ShowOnSchematic;
use crate::workbench::state::PURPOSE_FIELD;
use crate::workbench::surfaces::stimulus as instrument;

use super::super::super::design_system::{panel_bleed, property_row};
use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::panels::{panel_inset, section_header};

/// The line that names one user, and the air an entry keeps either side of
/// the rule that separates it from the next.
const NAME_ROW_HEIGHT: f32 = 20.0;
const ENTRY_FOOT: f32 = 7.0;
/// The verb row under a user's name: the air between two verbs, and the air
/// above the row.
const ACTION_GAP: f32 = 4.0;
const ACTION_GAP_Y: f32 = 4.0;

/// One thing the reader asked the inspector to do, collected while painting so
/// no section mutates the design under the sections after it.
enum Verb {
    /// Show one user on the drawing it is in.
    Reveal(usize),
    /// Open Component Properties on one user.
    Properties(usize),
    /// Give one user the stimulus's values as its own.
    MakeLocalCopy(usize),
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
    let Some(subject) = instrument::settings_subject(cx) else {
        muted_inspector_copy(
            ui,
            &cx.wb.messages().text(MessageId::StimulusNothingSelected),
        );
        return;
    };

    let mut settings = Vec::new();
    instrument::settings::show(ui, cx, &subject, &mut settings);
    // The library's own record, shared rather than copied, and the users
    // read once per change of the project.
    let definition = Arc::clone(&subject.held);
    let uses = cx.model.stimulus_use_index();
    let users = uses.followers(definition.id());
    let chosen = stimulus_actions::tests_choosing(cx.model, definition.id());
    let mut verbs = Vec::new();
    users_section(ui, cx, users, &chosen, &mut verbs);
    variables_section(ui, cx, &definition);
    notes_section(ui, cx, &definition, &mut verbs);
    for verb in verbs {
        apply(cx, &definition, users, verb);
    }
    for action in settings {
        instrument::apply(cx, definition.id(), action);
    }
}

/// Which sources in the project follow this stimulus, wherever they are
/// drawn, with the verbs on each of them, and which tests drive sources with
/// it by their own choice, `chosen`, each with Show.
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
    let on_screen = cx.model.workspace.content.active_schematic_reference();
    for (index, user) in users.iter().enumerate() {
        if index > 0 {
            user_rule(ui);
        }
        user_entry(ui, cx, user, user.cell_view == on_screen, index, verbs);
    }
    for (index, (test, sentence)) in chosen.iter().enumerate() {
        if index > 0 || !users.is_empty() {
            user_rule(ui);
        }
        muted_inspector_copy(ui, sentence);
        ui.add_space(ACTION_GAP_Y);
        ui.push_id(("chosen by test", index), |ui| {
            if verb_row(ui, &[(messages.text(MessageId::StimulusShowTest), None)]).is_some() {
                verbs.push(Verb::ShowTest(*test, sentence.clone()));
            }
        });
    }
}

/// The hairline between two users.
///
/// A rule across the panel, not a box around each instance: the section is one
/// list of one kind of thing, so one edge between two entries says what four
/// edges around each of them said, in the register the panel's own section
/// headers are ruled in.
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

/// One user: which source it is, the schematic it is drawn in, and what can
/// be done to it from here.
fn user_entry(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    user: &StimulusUser,
    on_screen: bool,
    index: usize,
    verbs: &mut Vec<Verb>,
) {
    let messages = cx.wb.messages();
    let palette = Tokens::get(ui.ctx()).color;
    let place = user.cell_view.display_path();
    // The source and where it is drawn share one line: two registers of one
    // fact, and a reader comparing two entries reads down one column for
    // each of them.
    let (row, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), NAME_ROW_HEIGHT),
        Sense::hover(),
    );
    let spoken = format!("{} \u{b7} {place}", user.reference);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &spoken));
    let reference = ui.painter().layout_no_wrap(
        user.reference.clone(),
        theme::mono(tokens::FS_1, FontWeight::Medium),
        palette.text,
    );
    let reference_width = reference.size().x;
    ui.painter().galley(
        egui::pos2(row.left(), row.center().y - reference.size().y * 0.5),
        reference,
        palette.text,
    );
    let mut job = egui::text::LayoutJob::simple_singleline(
        place,
        theme::mono(tokens::FS_MICRO, FontWeight::Regular),
        palette.text_faint,
    );
    job.wrap.max_width = (row.width() - reference_width - 8.0).max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('\u{2026}');
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    ui.painter().galley(
        egui::pos2(
            row.left() + reference_width + 8.0,
            row.center().y - galley.size().y * 0.5,
        ),
        galley,
        palette.text_faint,
    );
    // A user drawn in another schematic carries one of its three verbs and
    // says why on the line's hover.
    if !on_screen {
        response.on_hover_text(messages.text(MessageId::StimulusUserElsewhere));
    }
    user_verbs(ui, cx, on_screen, index, verbs);
}

/// The verbs on one user, under the line they act on.
///
/// Every verb but the first addresses the source by a component id, which
/// means something only inside the schematic on screen. A user drawn in
/// another schematic is therefore offered the one verb that reaches it.
fn user_verbs(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    on_screen: bool,
    index: usize,
    verbs: &mut Vec<Verb>,
) {
    let messages = cx.wb.messages();
    let mut labels = vec![(messages.text(MessageId::StimulusShowInSchematic), None)];
    if on_screen {
        labels.push((messages.text(MessageId::StimulusOpenPropertiesShort), None));
        // Greyed with why while the sheet takes no source edit.
        labels.push((
            messages.text(MessageId::StimulusMakeLocalCopy),
            cx.model.source_edit_refusal(),
        ));
    }
    ui.add_space(ACTION_GAP_Y);
    match verb_row(ui, &labels) {
        Some(0) => verbs.push(Verb::Reveal(index)),
        Some(1) => verbs.push(Verb::Properties(index)),
        Some(2) => verbs.push(Verb::MakeLocalCopy(index)),
        _ => {}
    }
}

/// One row of verbs spanning the panel's inset edge to edge, as the note's
/// box does, so every row's buttons start and end on the same two lines.
///
/// Each button is as wide as its words and an equal share of the room the row
/// has over, or gives up an equal share of its padding when the row is a
/// little short. A row too narrow even for that stacks the buttons, one a
/// line, each the row's width. A verb with a reason beside its label is
/// greyed, saying it on hover. Returns which was pressed.
fn verb_row(ui: &mut Ui, labels: &[(String, Option<&str>)]) -> Option<usize> {
    if labels.is_empty() {
        return None;
    }
    let width = ui.available_width();
    let count = labels.len() as f32;
    let gaps = ACTION_GAP * (count - 1.0);
    let natural: Vec<f32> = labels
        .iter()
        .map(|(label, _)| verb(label, None).measured_width(ui))
        .collect();
    let share = (width - gaps - natural.iter().sum::<f32>()) / count;
    let widths: Vec<f32> = natural.iter().map(|natural| natural + share).collect();
    let laid = gaps
        + labels
            .iter()
            .zip(&widths)
            .map(|((label, _), &width)| verb(label, None).width(width).measured_width(ui))
            .sum::<f32>();
    let mut pressed = None;
    if laid <= width + 0.5 {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = ACTION_GAP;
            for (index, ((label, refusal), width)) in labels.iter().zip(widths).enumerate() {
                if verb(label, *refusal).width(width).show(ui).clicked() {
                    pressed = Some(index);
                }
            }
        });
    } else {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = ACTION_GAP_Y;
            for (index, (label, refusal)) in labels.iter().enumerate() {
                if verb(label, *refusal).width(width).show(ui).clicked() {
                    pressed = Some(index);
                }
            }
        });
    }
    pressed
}

/// One verb: the kit's bordered button, compact for a row under a line,
/// greyed for `refusal` when there is one.
fn verb<'a>(label: &'a str, refusal: Option<&str>) -> Button<'a> {
    Button::new(label).compact().unavailable(refusal)
}

/// The variables of the active test the stimulus's fields read, each with
/// the value the test gives it: what a field that reads `{freq}` drives in
/// this test. Absent when its fields read none.
fn variables_section(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, definition: &StimulusDefinition) {
    let used = crate::workbench::app::actions::property_edit::stimulus_preview_variables(cx.model)
        .used_by(&definition.transient_component());
    if used.is_empty() {
        return;
    }
    section_header(
        ui,
        &cx.wb.messages().text(MessageId::StimulusVariablesSection),
        Some(&used.len().to_string()),
    );
    for variable in used {
        property_row(
            ui,
            &variable.name,
            &rspice_results::number_format::fmt_reading(variable.value, "", 6),
        );
    }
}

/// The tallest the note grows, in lines of its text, before it scrolls:
/// room for a paragraph without pushing the sections above it off the panel.
const NOTES_MOST_LINES: f32 = 8.0;
/// The fewest lines the note stands, so an empty one reads as room to write.
const NOTES_LEAST_LINES: usize = 2;
/// The air between the note's frame and its words, a prose field's.
const NOTES_MARGIN: egui::Margin = egui::Margin::symmetric(8, 4);

/// The note its author keeps with the stimulus, what it is for: one area
/// showing it whole, line breaks and all, as tall as its text up to
/// [`NOTES_MOST_LINES`] and scrolling past that.
///
/// What is typed is held as typed and written when the area lets go, or
/// when the reader moves to another stimulus, another workspace, Save or
/// Close, as every field of the stimulus is; Escape drops it. A project
/// opened read-only shows the note and takes no typing.
fn notes_section(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    definition: &StimulusDefinition,
    verbs: &mut Vec<Verb>,
) {
    let messages = cx.wb.messages();
    let title = messages.text(MessageId::StimulusNotesSection);
    section_header(ui, &title, None);
    let writable = cx.model.stimuli_refusal().is_none();
    let mut purpose = cx
        .state
        .stimulus_editor
        .field_text(definition.id(), PURPOSE_FIELD)
        .filter(|_| writable)
        .map_or_else(|| definition.purpose.clone(), str::to_owned);
    let response = notes_area(
        ui,
        &title,
        &mut purpose,
        &messages.text(MessageId::StimulusPurposeHint),
        writable,
    );
    if !writable {
        return;
    }
    // Escape is the area's: it drops what was typed, and is no shortcut.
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
}

/// The note's area across the panel, named `name` to a screen reader: the
/// panel's field frame round a scrolling editor, so the frame stays whole
/// however far the note is scrolled. Read-only, it is the note in a ruled
/// box that takes no typing.
fn notes_area(
    ui: &mut Ui,
    name: &str,
    text: &mut String,
    hint: &str,
    writable: bool,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let id = egui::Id::new("workbench.stimulus.notes");
    let font = theme::field_sans();
    let line = ui.fonts_mut(|fonts| fonts.row_height(&font));
    let visuals = ui.visuals();
    let stroke = if writable && ui.memory(|memory| memory.has_focus(id)) {
        visuals.selection.stroke
    } else {
        visuals.widgets.inactive.bg_stroke
    };
    let fill = if writable {
        visuals.text_edit_bg_color()
    } else {
        egui::Color32::TRANSPARENT
    };
    let inset = panel_inset(ui);
    let response = egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(t.radius)
        .inner_margin(NOTES_MARGIN)
        .outer_margin(egui::Margin::symmetric(inset as i8, 4))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(id.with("scroll"))
                .max_height(NOTES_MOST_LINES * line)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(text)
                            .id(id)
                            .frame(egui::Frame::NONE)
                            .margin(egui::Margin::ZERO)
                            .font(font)
                            .text_color(t.color.text)
                            .hint_text(hint)
                            .desired_width(f32::INFINITY)
                            .desired_rows(NOTES_LEAST_LINES)
                            .interactive(writable),
                    )
                })
                .noted(ui.ctx())
                .inner
        })
        .inner;
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_label(name));
    response
}

/// Show `user` selected in the middle of the view: in the occurrence the
/// active test reaches it through, where it does, else in the schematic it
/// is drawn in, on its sheet.
fn reveal(cx: &mut Cx<'_, DesignFeature>, name: &str, user: &StimulusUser) {
    let reached = stimulus_actions::design_users(cx.model, name)
        .into_iter()
        .find(|reached| {
            reached.source.component_id == user.component_id
                && reached.source.reference == user.reference
                && drawn_in(cx.model, reached.source.occurrence.as_ref()).as_ref()
                    == Some(&user.cell_view)
        });
    if let Some(reached) = reached {
        crate::workbench::app::actions::reveal::placed_instance_in(
            cx.model,
            cx.wb,
            reached.source.occurrence.as_ref(),
            user.component_id,
        );
        return;
    }
    let sheet = cx
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog(&user.cell_view.key())
        .filter(|catalog| catalog.sheets().len() > 1)
        .and_then(|catalog| catalog.sheet_for_object(user.component_id));
    let mut selection = rspice_design::schematic::selection::Selection::default();
    selection.select_component(user.component_id);
    cx.state
        .navigation_parts(cx.model, cx.wb, cx.runs)
        .show_on_schematic(ShowOnSchematic {
            cell_view: user.cell_view.clone(),
            sheet,
            point: user.position,
            selection,
        });
}

/// The cell view drawn at `occurrence` of the design the open test
/// simulates, the drawing in front where the walk named none: an id and a
/// name say which source only inside one cell view, for two cells may each
/// hold a V1 of the same id.
fn drawn_in(model: &Model, occurrence: Option<&InstancePath>) -> Option<CellViewRef> {
    let Some(occurrence) = occurrence else {
        return Some(model.workspace.content.active_schematic_reference());
    };
    let projection = model.plan_execution_projection().ok()?;
    let binding = projection.plan().binding(occurrence)?;
    Some(binding.resolved_reference().clone())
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
                reveal(cx, definition.name(), user);
            }
        }
        Verb::Properties(index) => {
            if let Some(user) = users.get(index) {
                crate::workbench::app::actions::property_edit::open_property_editor_in(
                    &mut cx.state.property_form_parts(),
                    cx.model,
                    cx.wb,
                    user.component_id,
                );
            }
        }
        Verb::MakeLocalCopy(index) => {
            if let Some(user) = users.get(index) {
                stimulus_actions::make_local_copy(cx.model, cx.wb, user.component_id);
            }
        }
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
