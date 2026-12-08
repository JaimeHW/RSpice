//! Saving one placed source's waveform as a stimulus it then follows.
//!
//! The left pane is the only part of this transaction a reader authors: a name
//! the netlist reader will accept, and a sentence saying what the stimulus is
//! for. Everything under it is what saving will record, stated before it
//! happens rather than reported after.
//!
//! The right pane is the stimulus itself. A stimulus is a shape, not a run,
//! so the strip here is captioned with the window it was actually drawn over
//! and the facts beside it are read off those same samples — never off the
//! parameter string, which is how a readout and the curve above it come to
//! disagree about a source the engine has already substituted a field into.

use egui::{Sense, Ui, vec2};

use crate::properties::source_preview::{self, SourceCurves};
use crate::simulation::placed_sources;
use crate::simulation::stimulus_realize::WaveformTrace;
use crate::state::Component;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize};
use crate::workbench::app::dialogs::review_primitives::{input_field, text_edit_field};
use crate::workbench::app_state::Model;
use crate::workbench::localization::{MessageCatalog, MessageId};
use crate::workbench::state::WorkbenchSession;

use super::shell::{self, Fact};
use super::{StimulusLinkDialogState, extract_refusal, family_line};

/// The authoring pane. Narrower than the use list, because it holds two
/// fields and three facts rather than a library.
const FORM_WIDTH: f32 = 280.0;
/// The one strip. Taller than either use strip: there is nothing to compare
/// it against, so the whole pane is this shape.
const STRIP_HEIGHT: f32 = 84.0;
/// Below this the two panes stop being panes.
const MIN_BODY: f32 = 268.0;

/// Render the save transaction.
pub(super) fn render(
    ctx: &egui::Context,
    link: &mut StimulusLinkDialogState,
    selected_definition: &mut Option<String>,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    session: &StimulusLinkDialogState,
    component: &Component,
) {
    let messages = workbench.messages();
    let refusal = extract_refusal(model, component, &session.name);
    let reference = [("reference", session.reference.as_str())];
    let title = messages.format(MessageId::StimulusSaveTitle, &reference);
    // What the source writes, which for a follower is its stimulus's drive:
    // that is what the new stimulus saves, so it is what the pane shows.
    let driven = model
        .workspace
        .content
        .stimulus_library
        .driven(component)
        .into_owned();
    let curves = source_preview::source_curve(
        &driven,
        session.timing,
        model.source_data(),
        &session.variables,
    );
    // The refusal of the last attempt stays in the dialog, where the reader
    // can change what it names, rather than in a log they are not reading.
    let (hint, tone) = match &session.error {
        Some(error) => (error.clone(), DialogHintTone::Error),
        None => (
            messages.format(MessageId::StimulusSaveHint, &reference),
            DialogHintTone::Neutral,
        ),
    };
    // What the modal is for, for a reader who arrives through the
    // accessibility tree rather than through the schematic.
    let dialog = Dialog::new(title.clone(), messages.text(MessageId::StimulusSavePrimary))
        .description(messages.text(MessageId::StimulusSavePurpose))
        .size(DialogSize::Transaction)
        .without_header()
        .flush_body()
        .manual_body_scroll()
        .ghost(messages.text(MessageId::CommonCancel))
        .primary_enabled(refusal.is_none())
        .hint(hint)
        .hint_tone(tone)
        .initial_focus(DialogInitialFocus::BodyControl);

    let mut name = session.name.clone();
    let mut purpose = session.purpose.clone();
    let mut closed = false;
    let select_name = session.select_name;
    let choice = dialog.show_with_initial_body_focus(ctx, |ui| {
        closed = shell::header(
            ui,
            &shell::Identity {
                title: &title,
                card: &session.card,
                chip: &session.chip,
                missing: session.missing,
            },
        );
        let body_height = body_height(ui);
        let mut focus = None;
        shell::panes(
            ui,
            FORM_WIDTH,
            body_height,
            |ui| {
                focus = Some(form_pane(
                    ui,
                    messages,
                    session,
                    &driven,
                    &mut name,
                    &mut purpose,
                    refusal.as_deref(),
                    select_name,
                ));
            },
            |ui| definition_pane(ui, messages, session, &driven, &curves),
        );
        focus
    });

    if name != session.name || purpose != session.purpose {
        link.error = None;
    }
    link.name = name;
    link.purpose = purpose;
    link.select_name = false;
    if closed {
        link.close();
        return;
    }
    match choice {
        DialogChoice::Primary => {
            match super::commit_save(link, selected_definition, model, session.component_id) {
                Ok(line) => {
                    crate::workbench::app::actions::stimulus::report(model, workbench, line);
                    link.close();
                }
                Err(refusal) => link.error = Some(refusal),
            }
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => link.close(),
        DialogChoice::None | DialogChoice::Secondary => {}
    }
}

/// How tall the body is: what the right pane needs, never less than the form.
fn body_height(ui: &Ui) -> f32 {
    let form = 14.0
        + 2.0 * (16.0 + 5.0 + ui.spacing().interact_size.y)
        + 4.0
        + 18.0
        + 14.0
        + 16.0
        + 3.0 * shell::FACT_PITCH
        + 16.0;
    let pane = 16.0
        + source_preview::instrument_height(1, STRIP_HEIGHT)
        + 12.0
        + shell::card_block_height(1)
        + 12.0
        + 2.0 * shell::FACT_PITCH
        + 16.0;
    form.max(pane).max(MIN_BODY)
}

/// The left pane: the two authored fields, then what saving records.
fn form_pane(
    ui: &mut Ui,
    messages: MessageCatalog,
    session: &StimulusLinkDialogState,
    component: &Component,
    name: &mut String,
    purpose: &mut String,
    refusal: Option<&str>,
    select_name: bool,
) -> egui::Id {
    let width = ui.available_width();
    let name_id = ui.id().with("stimulus-save-name");
    egui::Frame::NONE
        .inner_margin(egui::Margin {
            left: shell::PANE_INSET,
            right: shell::PANE_INSET,
            top: 14,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_width(width - 2.0 * f32::from(shell::PANE_INSET));
            ui.spacing_mut().item_spacing.y = 0.0;
            text_edit_field(
                ui,
                &messages.text(MessageId::StimulusFieldName),
                egui::TextEdit::singleline(name).id(name_id),
                refusal,
                &messages.text(MessageId::StimulusSaveNameHelp),
            );
            if select_name {
                select_whole_name(ui, name_id, name);
            }
            ui.add_space(4.0);
            validation_line(ui, refusal);
            ui.add_space(14.0);
            input_field(
                ui,
                &messages.text(MessageId::StimulusFieldPurpose),
                purpose,
                &messages.text(MessageId::StimulusSavePurposeExample),
                None,
                &messages.text(MessageId::StimulusSavePurposeHelp),
            );
            ui.add_space(16.0);
            let becomes = messages.format(
                MessageId::StimulusSaveBecomes,
                &[("reference", session.reference.as_str())],
            );
            let follows = messages.format(MessageId::StimulusSaveFollows, &[("name", name.trim())]);
            let type_word = messages.text(MessageId::StimulusFieldFamily);
            let stored_in_word = messages.text(MessageId::StimulusFactStoredIn);
            let stored_in = messages.text(MessageId::StimulusFactProjectDocument);
            shell::facts(
                ui,
                84.0,
                &[
                    (type_word.as_str(), Fact::Plain(&family_line(component))),
                    (stored_in_word.as_str(), Fact::Plain(&stored_in)),
                    // Where the instance stands now is in the header, two lines
                    // above this row; saying it again here only costs the
                    // narrowest column in the dialog the words it needs for
                    // where the instance ends up.
                    (becomes.as_str(), Fact::Plain(&follows)),
                ],
            );
        });
    name_id
}

/// Put the whole generated name under the first keystroke.
///
/// The name is a suggestion assembled from the instance and its family, and a
/// reader who has one of their own should be able to type it without first
/// clearing eight characters they did not write.
fn select_whole_name(ui: &Ui, id: egui::Id, name: &str) {
    let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
    let end = egui::text::CCursor::new(name.chars().count());
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            end,
        )));
    state.store(ui.ctx(), id);
}

/// One line under the name field: what the netlist reader makes of it.
///
/// The refusal is the model's sentence unrewritten. An accepted name says
/// nothing: the field takes it, and that is the report.
fn validation_line(ui: &mut Ui, refusal: Option<&str>) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    let Some(message) = refusal else {
        return;
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, message));
    if shell::painted_run(
        ui,
        rect,
        false,
        message,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.err,
    ) {
        response.on_hover_text(message);
    }
}

/// The right pane: the saved shape, its line, and what the samples say about
/// it.
fn definition_pane(
    ui: &mut Ui,
    messages: MessageCatalog,
    session: &StimulusLinkDialogState,
    component: &Component,
    curves: &SourceCurves,
) {
    let width = ui.available_width();
    let unit = placed_sources::source_unit(component);
    let window = session.timing;
    let Some(curve) = curves.curves.first() else {
        return;
    };
    let caption = messages.text(MessageId::StimulusSaveCurveCaption);
    let label = messages.text(MessageId::StimulusSaveCurveLabel);
    let identified_by = messages.text(MessageId::StimulusFactIdentifiedBy);
    let levels_word = messages.text(MessageId::StimulusFactLevels);
    egui::Frame::NONE
        .inner_margin(egui::Margin::same(shell::PANE_INSET))
        .show(ui, |ui| {
            ui.set_width(width - 2.0 * f32::from(shell::PANE_INSET));
            ui.spacing_mut().item_spacing.y = 0.0;
            source_preview::paint_instrument(
                ui,
                &source_preview::Instrument {
                    strips: &[source_preview::Strip {
                        curve,
                        unit,
                        accent: true,
                        caption: &caption,
                        label: &label,
                    }],
                    row_height: STRIP_HEIGHT,
                    span: curves.span,
                    window: Some(window),
                },
            );
            ui.add_space(12.0);
            shell::card_block(ui, &session.card, None);
            ui.add_space(12.0);
            let figure =
                placed_sources::source_key_figure_spelled(component, shell::display_spelling);
            let levels = curve
                .as_ref()
                .ok()
                .and_then(WaveformTrace::readouts)
                .map(|readouts| source_preview::level_span_label(readouts, unit));
            let mut rows: Vec<(&str, Fact<'_>)> = Vec::new();
            if !figure.is_empty() {
                rows.push((identified_by.as_str(), Fact::Plain(&figure)));
            }
            if let Some(levels) = levels.as_deref() {
                rows.push((levels_word.as_str(), Fact::Plain(levels)));
            }
            shell::facts(ui, 84.0, &rows);
        });
}
