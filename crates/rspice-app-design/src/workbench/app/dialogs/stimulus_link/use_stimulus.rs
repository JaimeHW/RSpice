//! Making placed sources follow a stimulus: one source, or every source of a
//! selection, as one undo step.
//!
//! The left pane is the library's stimuli of the sources' quantity, grouped by
//! what using each one would *do* to the shown source rather than by what it
//! is: follow it as the type it is, or follow it and change type. That
//! grouping is the reason the list is worth reading — a name and a type alone
//! leave the reader to work the consequence out twenty-four times. A stimulus
//! of the other quantity can never drive these sources, so it is not listed.
//!
//! The right pane answers the one question the left cannot: what the deck line
//! becomes. It stacks the shown source's current waveform over the waveform
//! it would carry, on one shared time axis and each on its own y range, then
//! lists in words what changes and what each source keeps. Overlaid, a 5 V
//! pulse flattens a 3 mV sine into the axis.

use egui::{Key, Modifiers, Rect, Sense, Ui, vec2};

use crate::properties::source_preview;
use crate::simulation::placed_sources;
use crate::simulation::stimulus_realize::{self, WaveformTrace};
use crate::state::Component;
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusFamily};
use crate::ui::input::focus_filter_on_typing;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize};
use crate::workbench::app_state::Model;
use crate::workbench::localization::{MessageCatalog, MessageId};
use crate::workbench::state::WorkbenchSession;
use rspice_simulation::netlist_gen::NetlistSourceData;

use super::shell::{self, MiniCache, MiniKey};
use super::{
    StimulusLinkDialogState, UseChanges, consequence, realized, undefined_variable_warning,
    undefined_variables, use_changes,
};

/// The stimulus list's pane, and the width it falls back to when the dialog
/// itself has been narrowed to the viewport.
const LIST_WIDTH: f32 = 300.0;
const NARROW_LIST_WIDTH: f32 = 260.0;
/// Below this body width the list gives up its forty points first: a strip
/// loses more by narrowing than a column of names does.
const NARROW_BODY: f32 = 840.0;

/// One stimulus row, and the group label above a run of them.
const ROW_HEIGHT: f32 = 36.0;
const GROUP_LABEL_HEIGHT: f32 = 24.0;

/// The body's own bounds. Below the minimum a two-pane dialog reads as a strip
/// of controls; above the maximum the list has outgrown a modal and belongs in
/// the Stimulus Library workspace.
const MIN_BODY: f32 = 300.0;
const MAX_BODY: f32 = 460.0;

/// One stimulus as the list states it.
pub struct UseRow<'a> {
    pub name: String,
    /// What the mini shows if this stimulus has no curve.
    pub(super) gap: source_preview::MiniGap,
    /// The dim line under the name, in the order a narrow row should give them
    /// up: the family when its group does not already say it, the key figure,
    /// then the levels. Held apart rather than joined so a row too narrow for
    /// all three drops the last one whole instead of eliding a number.
    pub(super) meta: Vec<String>,
    /// The saved waveform, held by the session rather than evaluated here.
    curve: &'a Result<WaveformTrace, String>,
}

/// One run of rows under one label.
pub struct UseGroup<'a> {
    pub label: String,
    pub rows: Vec<UseRow<'a>>,
}

/// Every stimulus of the source's quantity the library holds, grouped by what
/// using it would do and narrowed by the filter.
///
/// An empty group is absent rather than headed by nothing: a library of
/// pulses only should not be told it has no other type.
pub fn use_groups<'a>(
    messages: MessageCatalog,
    model: &Model,
    component: &Component,
    filter: &str,
    cache: &'a MiniCache,
) -> Vec<UseGroup<'a>> {
    let unit = placed_sources::source_unit(component);
    let needle = filter.trim().to_ascii_lowercase();
    let mut ordered: Vec<&StimulusDefinition> = model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .map(|held| &**held)
        .filter(|definition| definition.refusal_for(component).is_none())
        .filter(|definition| matches(definition, &needle))
        .collect();
    ordered.sort_by_key(|definition| {
        (
            StimulusFamily::ALL
                .iter()
                .position(|family| *family == definition.family())
                .unwrap_or(StimulusFamily::ALL.len()),
            definition.name().to_ascii_lowercase(),
        )
    });

    let mut same = Vec::new();
    let mut retype = Vec::new();
    for definition in ordered {
        let same_type = definition.component_type() == component.kind;
        let curve = cache.get(&MiniKey::of(definition));
        let row = UseRow {
            name: definition.name().to_owned(),
            gap: source_preview::MiniGap::of(definition),
            meta: meta_line(definition, same_type, unit, curve),
            curve: curve.unwrap_or(&source_preview::NO_MINI),
        };
        if same_type {
            same.push(row);
        } else {
            retype.push(row);
        }
    }

    let family = StimulusFamily::of(component.kind).map_or_else(
        || messages.text(MessageId::StimulusUseThisType),
        |family| family.plain_name().to_owned(),
    );
    [
        (
            messages.format(MessageId::StimulusUseSameType, &[("type", &family)]),
            same,
        ),
        (messages.text(MessageId::StimulusUseOtherTypes), retype),
    ]
    .into_iter()
    .filter(|(_, rows)| !rows.is_empty())
    .map(|(label, rows)| UseGroup { label, rows })
    .collect()
}

/// Whether one stimulus answers the filter: its name, its type by name or
/// by the keyword its line carries, or the purpose it was saved with.
fn matches(definition: &StimulusDefinition, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    definition.name().to_ascii_lowercase().contains(needle)
        || definition.family().answers(needle)
        || definition.purpose.to_ascii_lowercase().contains(needle)
}

/// The dim line under a row's name.
///
/// The key figure is [`placed_sources::source_key_figure`]'s, the levels are
/// read off the mini's own trace through [`WaveformTrace::readouts`], and the family
/// is only said when the group above the row does not already say it. Nothing
/// here parses a parameter string: a row that did would disagree with the mini
/// beside it the first time the engine substituted an omitted field.
fn meta_line(
    definition: &StimulusDefinition,
    in_family_group: bool,
    unit: &str,
    curve: Option<&Result<WaveformTrace, String>>,
) -> Vec<String> {
    let mut parts = Vec::new();
    if !in_family_group {
        parts.push(definition.family().plain_name().to_owned());
    }
    let figure = placed_sources::source_key_figure_spelled(
        &definition.transient_component(),
        shell::display_spelling,
    );
    if !figure.is_empty() {
        parts.push(figure);
    }
    // A flat curve's two rails are the one level the key figure already states,
    // so saying it again would spend the row's narrowest column on nothing.
    if let Some(readouts) = curve
        .and_then(|curve| curve.as_ref().ok())
        .and_then(WaveformTrace::readouts)
        .filter(|readouts| readouts.span() > 0.0)
    {
        parts.push(source_preview::level_span_label(readouts, unit));
    }
    parts
}

/// Render the use transaction.
pub(super) fn render(
    ctx: &egui::Context,
    link: &mut StimulusLinkDialogState,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    session: &StimulusLinkDialogState,
    component: &Component,
    cache: &mut MiniCache,
) {
    source_preview::ensure_minis(
        cache,
        &model.workspace.content.stimulus_library,
        model.workspace.content.project.data_root(),
        session.timing,
        &session.variables,
    );
    let messages = workbench.messages();
    let digits = usize::from(
        model
            .preferences
            .result_presentation_policy()
            .displayed_significant_digits()
            .get(),
    );
    let groups = use_groups(messages, model, component, &session.filter, cache);
    let library = &model.workspace.content.stimulus_library;
    let picked = session.pick.as_ref().and_then(|name| {
        library
            .by_name(name)
            .filter(|definition| definition.refusal_for(component).is_none())
            .cloned()
    });
    let retypes = picked
        .as_ref()
        .is_some_and(|definition| definition.component_type() != component.kind);
    let after = picked
        .as_ref()
        .and_then(|definition| realized(component, definition));
    let after_card = after.as_ref().map(|candidate| {
        stimulus_realize::stated_card_text(
            candidate,
            [session.nets[0].as_str(), session.nets[1].as_str()],
            library,
        )
        .unwrap_or_else(|errors| errors.join("; "))
    });
    let changes = picked
        .as_ref()
        .map(|definition| use_changes(model, session, definition));
    // A stimulus that reads a design variable the test leaves undefined is
    // usable, and the run refuses it until the test defines it: said here,
    // before the reader commits, rather than at the run.
    let undefined = picked
        .as_ref()
        .map(|definition| (definition, undefined_variables(model, definition)))
        .filter(|(_, names)| !names.is_empty());
    let (note, tone) = match (&session.error, &undefined, &picked) {
        (Some(error), _, _) => (error.clone(), DialogHintTone::Error),
        (None, Some((definition, names)), _) => (
            undefined_variable_warning(definition, names),
            DialogHintTone::Warn,
        ),
        (None, None, Some(definition)) => (
            consequence(session, component, definition),
            if retypes {
                DialogHintTone::Warn
            } else {
                DialogHintTone::Neutral
            },
        ),
        (None, None, None) => (
            messages.format(
                MessageId::StimulusUsePick,
                &[("sources", &session.named_sources())],
            ),
            DialogHintTone::Neutral,
        ),
    };
    let title = match session.sources().len() {
        1 => messages.format(
            MessageId::StimulusUseTitleOne,
            &[("reference", &session.reference)],
        ),
        count => messages.format(
            MessageId::StimulusUseTitleSeveral,
            &[("count", &count.to_string())],
        ),
    };
    let body_height = body_height(changes.as_ref(), after_card.as_deref(), &session.card);

    // What the modal is for, for a reader who arrives at it through the
    // accessibility tree rather than through the schematic.
    let dialog = Dialog::new(title.clone(), messages.text(MessageId::StimulusUsePrimary))
        .description(messages.text(MessageId::StimulusUsePurpose))
        .size(DialogSize::StimulusLink)
        .without_header()
        .flush_body()
        .manual_body_scroll()
        .ghost(messages.text(MessageId::CommonCancel))
        .primary_enabled(picked.is_some())
        .hint(note)
        .hint_tone(tone)
        .initial_focus(DialogInitialFocus::BodyControl);

    // One source is told by the line it writes; several by their names, as
    // the line shown is only the first one's.
    let subtitle = match session.sources().len() {
        1 => session.card.clone(),
        _ => session.named_sources(),
    };
    let mut pick = session.pick.clone();
    let mut filter = session.filter.clone();
    let mut closed = false;
    let choice = dialog.show_with_initial_body_focus(ctx, |ui| {
        closed = shell::header(
            ui,
            &shell::Identity {
                title: &title,
                card: &subtitle,
                chip: &session.chip,
                missing: session.missing,
            },
        );
        let list_width = if ui.available_width() < NARROW_BODY {
            NARROW_LIST_WIDTH
        } else {
            LIST_WIDTH
        };
        let mut focus = None;
        shell::panes(
            ui,
            list_width,
            body_height,
            |ui| focus = Some(list_pane(ui, messages, &groups, &mut filter, &mut pick)),
            |ui| {
                preview_pane(
                    ui,
                    messages,
                    session,
                    component,
                    model.source_data(),
                    digits,
                    Picked {
                        definition: picked.as_ref(),
                        after: after.as_ref(),
                        after_card: after_card.as_deref(),
                        changes: changes.as_ref(),
                    },
                );
            },
        );
        focus
    });

    if pick != session.pick {
        link.error = None;
    }
    link.pick = pick;
    link.filter = filter;
    if closed {
        link.close();
        return;
    }
    match choice {
        DialogChoice::Primary => {
            let Some(definition) = picked else { return };
            match super::commit_use(model, &session.sources(), &definition) {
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

/// How tall the body is: exactly what the preview pane needs, held between the
/// two bounds a modal list stays readable in.
fn body_height(changes: Option<&UseChanges>, after_card: Option<&str>, card: &str) -> f32 {
    let picked = changes.is_some();
    let identical = after_card == Some(card);
    // The instrument, then everything the pane hangs under it. Written as the
    // same sum the pane paints, in the same order, so a band added to one is
    // visibly missing from the other.
    let mut height = 16.0;
    height +=
        source_preview::instrument_height(if picked { 2 } else { 1 }, source_preview::STRIP_ROW);
    if !picked {
        height += 6.0 + shell::CAPTION_HEIGHT;
    }
    height += 12.0;
    height += shell::card_block_height(usize::from(after_card.is_some() && !identical) + 1);
    if identical {
        height += 4.0 + 16.0;
    }
    if let Some(changes) = changes {
        height += 12.0 + (changes.changes.len() + changes.keeps.len()) as f32 * shell::FACT_PITCH;
    }
    height += 16.0;
    height.clamp(MIN_BODY, MAX_BODY)
}

/// The left pane: the filter, then the groups. Returns the filter field's id,
/// which is where the dialog opens its focus.
fn list_pane(
    ui: &mut Ui,
    messages: MessageCatalog,
    groups: &[UseGroup<'_>],
    filter: &mut String,
    pick: &mut Option<String>,
) -> egui::Id {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width();
    let filter_id = ui.id().with("stimulus-use-filter");
    egui::Frame::NONE
        .inner_margin(egui::Margin {
            left: shell::PANE_INSET,
            right: shell::PANE_INSET,
            top: 14,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_width(width - 2.0 * f32::from(shell::PANE_INSET));
            let filter_word = messages.text(MessageId::StimulusUseFilter);
            let response = ui.add_sized(
                [ui.available_width(), t.metrics.ctl_h],
                egui::TextEdit::singleline(filter)
                    .id(filter_id)
                    .hint_text(filter_word.as_str())
                    .font(theme::field_mono())
                    .margin(egui::Margin::symmetric(8, 4)),
            );
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_label(filter_word.as_str());
                node.set_description(messages.text(MessageId::StimulusUseFilterHelp));
            });
            // Escape belongs to the filter while the filter holds something and
            // to the dialog otherwise. Consumed here, before the kit reads it,
            // so clearing a search does not also abandon the transaction.
            if response.has_focus()
                && !filter.is_empty()
                && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
            {
                filter.clear();
            }
            step_selection(ui, groups, pick);
            focus_filter_on_typing(ui, filter_id);
            ui.add_space(10.0);
            egui::ScrollArea::vertical()
                .id_salt("stimulus-use-stimuli")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (index, group) in groups.iter().enumerate() {
                        if index > 0 {
                            ui.add_space(6.0);
                        }
                        group_label(ui, &group.label);
                        for row in &group.rows {
                            let selected = pick.as_deref() == Some(row.name.as_str());
                            if definition_row(ui, row, selected).clicked() {
                                *pick = Some(row.name.clone());
                            }
                        }
                    }
                    if groups.is_empty() {
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(messages.text(MessageId::StimulusBrowserNoMatch))
                                .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                                .color(t.color.text_faint),
                        );
                    }
                });
        });
    filter_id
}

/// Move the pick with the arrow keys, across the group boundaries.
fn step_selection(ui: &Ui, groups: &[UseGroup<'_>], pick: &mut Option<String>) {
    let step = ui.input_mut(|input| {
        i32::from(input.consume_key(Modifiers::NONE, Key::ArrowDown))
            - i32::from(input.consume_key(Modifiers::NONE, Key::ArrowUp))
    });
    if step == 0 {
        return;
    }
    if let Some(next) = stepped(groups, pick.as_deref(), step) {
        *pick = Some(next);
    }
}

/// Where `step` rows from `pick` lands, held at the list's two ends.
///
/// Separated from the input read so the rule can be stated without a frame.
pub fn stepped(groups: &[UseGroup<'_>], pick: Option<&str>, step: i32) -> Option<String> {
    let reachable: Vec<&str> = groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .map(|row| row.name.as_str())
        .collect();
    let first = *reachable.first()?;
    let next = match pick.and_then(|name| reachable.iter().position(|row| *row == name)) {
        Some(index) => {
            let moved = index as i32 + step;
            reachable[moved.clamp(0, reachable.len() as i32 - 1) as usize]
        }
        None => first,
    };
    Some(next.to_owned())
}

/// One group's quiet label.
fn group_label(ui: &mut Ui, label: &str) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), GROUP_LABEL_HEIGHT),
        Sense::hover(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
    ui.painter().text(
        egui::pos2(rect.left(), rect.bottom() - 7.0),
        egui::Align2::LEFT_BOTTOM,
        label,
        theme::sans(tokens::FS_0, FontWeight::Medium),
        t.color.text_faint,
    );
}

/// One stimulus row: its waveform, and its name over its facts.
///
/// Every run is painted rather than added as a label: a label inside a click
/// rect swallows the press that was meant for the row.
fn definition_row(ui: &mut Ui, row: &UseRow<'_>, selected: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    let meta = row.meta.join(" \u{00b7} ");
    let announcement = format!("{} {meta}", row.name);
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            selected,
            &announcement,
        )
    });
    if selected {
        ui.painter().rect_filled(rect, 0.0, t.color.accent_dim);
        ui.painter().rect_filled(
            Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 2.0, rect.bottom()),
            ),
            0.0,
            t.color.accent,
        );
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }

    let mini = Rect::from_min_size(
        egui::pos2(
            rect.left() + 10.0,
            rect.center().y - source_preview::MINI_SIZE.y * 0.5,
        ),
        source_preview::MINI_SIZE,
    );
    source_preview::paint_mini(ui.painter(), &t, mini, row.curve, row.gap, true);

    let text_left = mini.right() + 10.0;
    let text_width = (rect.right() - 10.0 - text_left).max(20.0);
    elided(
        ui,
        egui::pos2(text_left, rect.top() + 11.0),
        text_width,
        &row.name,
        theme::mono(tokens::FS_0, FontWeight::Medium),
        t.color.text,
    );
    let meta_font = theme::mono(tokens::FS_MICRO, FontWeight::Regular);
    let fitted = fitted_meta(ui, &row.meta, text_width, meta_font.clone());
    elided(
        ui,
        egui::pos2(text_left, rect.bottom() - 10.0),
        text_width,
        &fitted,
        meta_font,
        t.color.text_faint,
    );
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// As many of a row's meta segments as fit the track it has, longest prefix
/// first.
///
/// A segment is a whole fact — a family, a period, a pair of rails — so a row
/// too narrow for all of them gives up the last one entirely rather than
/// printing half of a number and an ellipsis, which is a figure a reader can
/// misread rather than one they can see is missing.
fn fitted_meta(ui: &mut Ui, parts: &[String], width: f32, font: egui::FontId) -> String {
    let mut kept = parts.len();
    while kept > 1 {
        let line = parts[..kept].join(" \u{00b7} ");
        if shell::measured_width(ui, &line, font.clone()) <= width {
            return line;
        }
        kept -= 1;
    }
    parts.first().cloned().unwrap_or_default()
}

/// One painted run, centred on `anchor` and elided into `width`.
fn elided(
    ui: &mut Ui,
    anchor: egui::Pos2,
    width: f32,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
) {
    let rect = Rect::from_min_max(
        egui::pos2(anchor.x, anchor.y - 8.0),
        egui::pos2(anchor.x + width, anchor.y + 8.0),
    );
    shell::painted_run(ui, rect, false, text, font, color);
}

/// The stimulus picked, the instance and line it would leave, and what it
/// changes and keeps.
struct Picked<'a> {
    definition: Option<&'a StimulusDefinition>,
    after: Option<&'a Component>,
    after_card: Option<&'a str>,
    changes: Option<&'a UseChanges>,
}

/// The right pane: the two strips, the line the transaction writes, and what
/// it changes and keeps, which a reader checks before committing.
fn preview_pane(
    ui: &mut Ui,
    messages: MessageCatalog,
    session: &StimulusLinkDialogState,
    component: &Component,
    source_data: NetlistSourceData<'_>,
    digits: usize,
    picked: Picked<'_>,
) {
    let Picked {
        definition: picked,
        after,
        after_card,
        changes,
    } = picked;
    let width = ui.available_width();
    let unit = placed_sources::source_unit(component);
    let family = StimulusFamily::of(component.kind).map_or_else(
        || component.kind_name().into_owned(),
        |family| family.plain_name().to_owned(),
    );
    egui::Frame::NONE
        .inner_margin(egui::Margin::same(shell::PANE_INSET))
        .show(ui, |ui| {
            ui.set_width(width - 2.0 * f32::from(shell::PANE_INSET));
            ui.spacing_mut().item_spacing.y = 0.0;
            // The candidate follows the picked stimulus, so both rows are read
            // through the project's source data as the run reads them.
            let mut specs = vec![
                source_preview::preview_spec(component, source_data, &session.variables)
                    .map(|source| source.under(&session.occurrence)),
            ];
            specs.extend(after.map(|candidate| {
                source_preview::preview_spec(candidate, source_data, &session.variables)
                    .map(|source| source.under(&session.occurrence))
            }));
            // Both rows over one window that holds both shapes, so an edge in
            // one stands over the same time in the other, and a stimulus whose
            // first edge comes after the current source's whole shape still
            // shows that edge.
            let curves = source_preview::source_curves(&specs, session.timing);
            let now = &curves.curves[0];
            let next = curves.curves.get(1);
            let after_caption = picked.map(|definition| {
                curves.caption(
                    1,
                    &messages.format(
                        MessageId::StimulusUseFollowingCaption,
                        &[
                            ("name", definition.name()),
                            ("type", definition.family().plain_name()),
                        ],
                    ),
                )
            });
            let now_caption = curves.caption(
                0,
                &messages.format(MessageId::StimulusUseNowCaption, &[("type", &family)]),
            );
            let now_label = messages.text(MessageId::StimulusUseNowLabel);
            let next_label = messages.text(MessageId::StimulusUseNextLabel);
            let mut strips = vec![source_preview::Strip {
                curve: now,
                unit,
                accent: false,
                caption: &now_caption,
                label: &now_label,
            }];
            if let (Some(next), Some(caption)) = (next, after_caption.as_deref()) {
                strips.push(source_preview::Strip {
                    curve: next,
                    unit,
                    accent: true,
                    caption,
                    label: &next_label,
                });
            }
            source_preview::paint_instrument(
                ui,
                &source_preview::Instrument {
                    strips: &strips,
                    row_height: source_preview::STRIP_ROW,
                    span: curves.span,
                    window: Some(session.timing),
                },
            );
            if let Some(values) = source_preview::values_used(&curves.used, digits) {
                ui.add_space(4.0);
                shell::caption_row(
                    ui,
                    &messages.format(MessageId::StimulusUseDrawnWith, &[("values", &values)]),
                    None,
                );
            }
            if picked.is_none() {
                ui.add_space(6.0);
                shell::caption_row(
                    ui,
                    &messages.format(
                        MessageId::StimulusUsePickToSee,
                        &[("reference", &session.reference)],
                    ),
                    None,
                );
            }
            ui.add_space(12.0);
            shell::card_block(ui, &session.card, after_card);
            if after_card == Some(session.card.as_str()) {
                ui.add_space(4.0);
                ui.add(egui::Label::new(
                    egui::RichText::new(messages.format(
                        MessageId::StimulusUseSameLine,
                        &[("reference", &session.reference)],
                    ))
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(Tokens::get(ui.ctx()).color.text_faint),
                ));
            }
            let Some(changes) = changes else {
                return;
            };
            ui.add_space(12.0);
            let changes_word = messages.text(MessageId::StimulusUseChanges);
            let keeps_word = messages.text(MessageId::StimulusUseKeeps);
            shell::notes(
                ui,
                96.0,
                &[
                    (changes_word.as_str(), changes.changes.as_slice()),
                    (keeps_word.as_str(), changes.keeps.as_slice()),
                ],
            );
        });
}
