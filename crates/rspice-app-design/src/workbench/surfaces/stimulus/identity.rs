//! What this definition is, and the verbs that change it.
//!
//! One row: the family's own mark, the name, the two things that decide which
//! card the netlister writes, whether the deck would refuse it, who follows
//! it, and Undo and Redo. It is the band a reader looks at to
//! answer "which stimulus am I editing", so nothing that cannot be read at a
//! glance belongs in it.
//!
//! There is nothing to apply: a field changes the stimulus in the project as
//! it is committed, and Undo here takes that change back. A project open
//! read-only draws the name, the type and the quantity as the facts they are.

use egui::{Pos2, Rect, Sense, Ui, Vec2};

use crate::state::stimulus_library::definition::{StimulusFamily, StimulusKind};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::MenuRowReason as _;
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::NAME_FIELD;

use super::super::super::design_system::{
    PANEL_INSET, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, WorkbenchIcon, icon_button,
    paint_problem_mark,
};
use super::{Stage, StageAction};

/// Width of the editable name field. Wide enough for the longest name the
/// library's own generator produces plus a descriptive suffix, at the field
/// size, and fixed so that the verbs on the right do not move when a name is
/// typed.
const NAME_WIDTH: f32 = 182.0;
/// Wide enough for the longest plain type name, "Exponential", and the arrow.
const COMBO_WIDTH: f32 = 116.0;
/// Wide enough for "Voltage" and "Current" and the arrow.
const KIND_WIDTH: f32 = 84.0;
const BUTTON: Vec2 = Vec2::new(28.0, 26.0);
/// The air after the lifecycle chip's problem mark. Not the kit's `PROBLEM_MARK_GAP`: a chip sets its mark
/// inside its own padding, and 5 pt is what keeps the mark off the chip edge
/// without the words drifting out of the chip.
const CHIP_MARK_GAP: f32 = 5.0;
/// Room Undo and Redo keep at the right of the identity row. Place,
/// Duplicate and Delete are the toolbar's, the row menu's and their keys'.
const VERB_WIDTH: f32 = 72.0;

pub(super) fn show(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let tokens = Tokens::get(ui.ctx());
    let band = ui.available_rect_before_wrap();
    let mut trailing = Vec::new();
    let mut name_rect = None;
    super::split_row(
        ui,
        super::IDENTITY_HEIGHT,
        VERB_WIDTH,
        |ui| {
            ui.add_space(8.0);
            let (mark, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
            // Which waveform family this is, drawn as its own shape. Accent
            // would read as a selection the glyph does not carry.
            paint_family_mark(
                ui.painter(),
                mark,
                stage.working.family(),
                tokens.color.text_dim,
            );
            ui.add_space(6.0);

            // The name, the Type and the Quantity stand one control gap
            // apart: no select touches its neighbour.
            name_rect = name_field(ui, cx, stage, actions);
            ui.add_space(tokens::SP_3);
            family_combo(ui, cx, stage, actions);
            ui.add_space(tokens::SP_3);
            kind_combo(ui, cx, stage, actions);

            ui.add_space(8.0);
            if error_chip(ui, cx, stage) {
                ui.add_space(8.0);
            }
            user_summary(ui, cx, stage);
        },
        |ui| {
            ui.add_space(8.0);
            if verb_button(
                ui,
                WorkbenchIcon::Redo,
                &messages.text(MessageId::StimulusRedo),
                stage.can_redo,
            ) {
                trailing.push(StageAction::Redo);
            }
            if verb_button(
                ui,
                WorkbenchIcon::Undo,
                &messages.text(MessageId::StimulusUndo),
                stage.can_undo,
            ) {
                trailing.push(StageAction::Undo);
            }
        },
    );
    actions.append(&mut trailing);
    // Why the typed name cannot be the stimulus's, under the name, where the
    // reader is looking while they type it.
    if let (Some(reason), Some(name)) = (name_reason(stage), name_rect) {
        paint_reason(
            ui,
            &reason,
            egui::pos2(name.left(), band.top() + super::IDENTITY_HEIGHT),
            band.width(),
        );
    }
}

/// Where the name field starts in the band: the family mark and the air
/// around it.
const NAME_LEFT: f32 = 40.0;
/// Air under the name's reason, so it does not sit on the seam.
const REASON_FOOT: f32 = 6.0;

/// How tall the band is: one row, and under it why the typed name cannot be
/// the stimulus's, when it cannot.
pub(super) fn height(ui: &Ui, stage: &Stage, width: f32) -> f32 {
    super::IDENTITY_HEIGHT
        + name_reason(stage).map_or(0.0, |reason| {
            reason_galley(ui, &reason, width).size().y + REASON_FOOT
        })
}

/// The name's reason laid out for a band `width` wide: from the name to the
/// band's end, less the air every field keeps there. Measured from where the
/// name starts rather than from the field's drawn rectangle, so [`height`]
/// and [`show`] wrap the words alike.
fn reason_galley(ui: &Ui, reason: &str, width: f32) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout(
        reason.to_owned(),
        theme::sans(tokens::FS_0, FontWeight::Regular),
        Tokens::get(ui.ctx()).color.text_dim,
        (width - NAME_LEFT - PANEL_INSET - PROBLEM_MARK_ADVANCE).max(40.0),
    )
}

/// `reason` at `at`, as the kit states a problem on its own line: the mark in
/// the problem's colour, then the words in the secondary tone.
fn paint_reason(ui: &Ui, reason: &str, at: Pos2, width: f32) {
    let galley = reason_galley(ui, reason, width);
    let first_line = galley
        .rows
        .first()
        .map_or(galley.size().y * 0.5, |row| row.rect().center().y);
    let response = ui.interact(
        Rect::from_min_size(at, galley.size() + Vec2::new(PROBLEM_MARK_ADVANCE, 0.0)),
        ui.id().with("workbench.stimulus.name.problem"),
        Sense::hover(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            true,
            Problem::Failure.announce(reason),
        )
    });
    paint_problem_mark(
        ui.painter(),
        Rect::from_center_size(
            egui::pos2(at.x + PROBLEM_MARK_SIDE * 0.5, at.y + first_line),
            Vec2::splat(PROBLEM_MARK_SIDE),
        ),
        Problem::Failure,
    );
    ui.painter().galley(
        egui::pos2(at.x + PROBLEM_MARK_ADVANCE, at.y),
        galley,
        Tokens::get(ui.ctx()).color.text_dim,
    );
}

/// Every reason the typed name is refused, one to a line.
fn name_reason(stage: &Stage) -> Option<String> {
    if stage.read_only {
        return None;
    }
    let reasons = stage
        .field_findings(NAME_FIELD)
        .filter(|finding| finding.blocking())
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>();
    (!reasons.is_empty()).then(|| reasons.join("\n"))
}

/// A verb of the band, drawn off while it has nothing it may do: Undo or Redo
/// with no step to take that way, Delete and Duplicate in a project open
/// read-only. Whether it was pressed.
fn verb_button(ui: &mut Ui, icon: WorkbenchIcon, label: &str, available: bool) -> bool {
    ui.add_enabled_ui(available, |ui| icon_button(ui, icon, label, false, BUTTON))
        .inner
        .clicked()
}

/// The name, as an editable identifier. Where the field was drawn.
///
/// Renaming is an edit like any other: committed when the field is left, as
/// one step Undo takes back. Every source that follows the stimulus follows
/// its id, so it follows the new name. A name the library already holds, or
/// one that is not an identifier, is not taken: it stays in the field,
/// outlined, with the reason under it, until it is corrected or Escape drops
/// it.
fn name_field(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) -> Option<Rect> {
    let messages = cx.wb.messages();
    let label = messages.text(MessageId::StimulusFieldName);
    if stage.read_only {
        fact(ui, &label, stage.held.name(), NAME_WIDTH);
        return None;
    }
    let editing = stage.editing_field.as_deref() == Some(NAME_FIELD);
    let mut text = if editing {
        cx.state
            .stimulus_editor
            .field_text(stage.held.id(), NAME_FIELD)
            .unwrap_or_default()
            .to_owned()
    } else {
        stage.working.name().to_owned()
    };
    // The field the rule named, not a sentence that happens to quote the name:
    // a stimulus called `td` would otherwise take every warning about TD.
    let refused = name_reason(stage).is_some();
    let response = ui.add(
        egui::TextEdit::singleline(&mut text)
            .font(theme::field_mono())
            .desired_width(NAME_WIDTH)
            .margin(egui::Margin::symmetric(6, 3)),
    );
    let rect = response.rect;
    // Escape is the field's: it drops what was typed, and is no shortcut.
    crate::workbench::app_state::report_escape_owner(&response);
    // A refused field outlines, exactly as every other field on the stage
    // does. The typed name stays in the ordinary ink: what the reader entered
    // is not itself the error.
    if refused {
        let tokens = Tokens::get(ui.ctx());
        ui.painter().rect_stroke(
            response.rect,
            tokens.radius,
            egui::Stroke::new(1.0, tokens.color.err),
            egui::StrokeKind::Inside,
        );
    }
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label.as_str());
    });
    if stage.focus_field.is_some() {
        response.request_focus();
    }
    if response.lost_focus() {
        actions.push(if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            StageAction::CancelField
        } else {
            StageAction::CommitField {
                field: NAME_FIELD.to_owned(),
                value: text,
            }
        });
    } else if response.changed() || response.gained_focus() {
        actions.push(StageAction::TypeField {
            field: NAME_FIELD.to_owned(),
            value: text,
        });
    }
    Some(rect)
}

/// The type, by its plain name; the menu sets each name's SPICE keyword
/// beside it, so a reader who knows the card finds the type by either.
fn family_combo(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let label = messages.text(MessageId::StimulusFieldFamily);
    let current = stage.working.family();
    if stage.read_only {
        fact(ui, &label, current.plain_name(), COMBO_WIDTH);
        return;
    }
    let periodic = messages.text(periodic_reading(current));
    // The list shows every type and the note under them, with no scroll bar,
    // wherever the window has room below the box; the theme's list height
    // stops short of thirteen types.
    let room = ui.ctx().content_rect().bottom()
        - ui.cursor().top()
        - ui.spacing().interact_size.y
        - TYPE_LIST_MARGIN;
    let list_height = ui.spacing().combo_height;
    ui.spacing_mut().combo_height = room.max(list_height);
    // egui sizes a popup on its first frame within the style's default area
    // height, 400 points, and keeps that size while it stays open; fourteen
    // types and the note are taller, so the list's first frame is given the
    // same room.
    let area = ui.ctx().global_style().spacing.default_area_size;
    ui.ctx()
        .global_style_mut(|style| style.spacing.default_area_size.y = room.max(area.y));
    let response = crate::ui::widgets::Combo::from_id_salt("workbench.stimulus.identity.family")
        .width(COMBO_WIDTH)
        .selected_text(current.plain_name())
        .show_ui(ui, |ui| {
            for family in StimulusFamily::ALL {
                if ui
                    .selectable_label(family == current, type_entry(ui, family))
                    .on_hover_text(messages.text(periodic_reading(family)))
                    .clicked()
                    && family != current
                {
                    actions.push(StageAction::SetFamily(family));
                }
            }
            // The note wraps at the list's width rather than widening it,
            // ragged right: the list's justified layout would space its
            // words out to the edge.
            let list_width = ui.min_rect().width();
            ui.separator();
            ui.set_max_width(list_width);
            ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(periodic.as_str())
                            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                            .color(Tokens::get(ui.ctx()).color.text_dim),
                    )
                    .wrap(),
                );
            });
        });
    ui.spacing_mut().combo_height = list_height;
    ui.ctx()
        .global_style_mut(|style| style.spacing.default_area_size = area);
    ui.ctx()
        .accesskit_node_builder(response.response.id, |node| {
            node.set_label(label.as_str());
        });
    response.response.on_hover_text(periodic);
}

/// The room the type list keeps from the window's bottom edge: its own frame
/// and a gap.
const TYPE_LIST_MARGIN: f32 = 16.0;

/// What the periodic analyses do with a stimulus of `family`, as the engine
/// does it: harmonic balance reads a type's harmonics, QPSS projects it onto
/// its tones, and PSS reads its transient shape over one period. Every one of
/// them refuses a changing bit sequence.
fn periodic_reading(family: StimulusFamily) -> MessageId {
    match family {
        StimulusFamily::Dc | StimulusFamily::Pulse | StimulusFamily::Sin => {
            MessageId::StimulusPeriodicReadsAll
        }
        StimulusFamily::MultiTone => MessageId::StimulusPeriodicReadsKeptTones,
        StimulusFamily::Pwl => MessageId::StimulusPeriodicReadsRepeatingPwl,
        StimulusFamily::Sffm | StimulusFamily::Am => MessageId::StimulusPeriodicReadsModulated,
        StimulusFamily::PwlFile
        | StimulusFamily::WaveFile
        | StimulusFamily::Pat
        | StimulusFamily::Exp
        | StimulusFamily::Trnoise
        | StimulusFamily::Trrandom => MessageId::StimulusPeriodicReadsPssOnly,
        StimulusFamily::Prbs => MessageId::StimulusPeriodicRefusesBits,
    }
}

/// One entry of the type menu: the plain name, and the keyword after it in
/// the secondary tone. New ▸ lists the types by the same words.
pub(super) fn type_entry(ui: &Ui, family: StimulusFamily) -> egui::text::LayoutJob {
    let tokens = Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let mut job = egui::text::LayoutJob::default();
    job.append(
        family.plain_name(),
        0.0,
        egui::TextFormat::simple(font.clone(), tokens.color.text),
    );
    if let Some(keyword) = family.keyword() {
        job.append(
            keyword,
            8.0,
            egui::TextFormat::simple(font, tokens.color.text_dim),
        );
    }
    job
}

/// Voltage or current, in words.
fn kind_combo(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let label = messages.text(MessageId::StimulusFieldQuantity);
    let word = |kind: StimulusKind| {
        messages.text(match kind {
            StimulusKind::Voltage => MessageId::StimulusQuantityVoltage,
            StimulusKind::Current => MessageId::StimulusQuantityCurrent,
        })
    };
    let current = stage.working.kind();
    if stage.read_only {
        fact(ui, &label, &word(current), KIND_WIDTH);
        return;
    }
    // A stimulus sources follow or tests choose keeps its quantity: the
    // other one is greyed, saying why.
    let refusal = crate::workbench::app::actions::stimulus::kind_refusal(cx.model, stage.held.id());
    let response = crate::ui::widgets::Combo::from_id_salt("workbench.stimulus.identity.kind")
        .width(KIND_WIDTH)
        .selected_text(word(current))
        .show_ui(ui, |ui| {
            for kind in [StimulusKind::Voltage, StimulusKind::Current] {
                let refused = refusal.as_deref().filter(|_| kind != current);
                let row = ui.add_enabled(
                    refused.is_none(),
                    egui::Button::selectable(kind == current, word(kind)),
                );
                if let Some(reason) = refused {
                    row.menu_row_reason(reason);
                } else if row.clicked() && kind != current {
                    actions.push(StageAction::SetKind(kind));
                }
            }
        });
    ui.ctx()
        .accesskit_node_builder(response.response.id, |node| node.set_label(label));
}

/// How many findings the deck would refuse, when there are any.
///
/// A committed field is in the project at once, so the one state worth a
/// mark in this row is a stimulus the deck would refuse; the fields carry
/// each finding where it is, and the footer states the card. Whether a chip
/// was drawn.
fn error_chip(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, stage: &Stage) -> bool {
    let errors = stage.errors();
    if errors == 0 {
        return false;
    }
    let messages = cx.wb.messages();
    let spelling = messages.format(
        if errors == 1 {
            MessageId::StimulusErrorSingular
        } else {
            MessageId::StimulusErrors
        },
        &[("count", &errors.to_string())],
    );
    let Some(response) = chip(ui, std::slice::from_ref(&spelling), Some(Problem::Failure)) else {
        return false;
    };
    let reasons = stage
        .findings
        .iter()
        .filter(|finding| finding.blocking())
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    response.on_hover_text(reasons);
    true
}

/// One value of the row drawn as the fact it is, `width` wide, for a project
/// open read-only: the text in the field's own face, no field around it.
fn fact(ui: &mut Ui, label: &str, value: &str, width: f32) {
    let tokens = Tokens::get(ui.ctx());
    let font = theme::field_mono();
    let galley = ui
        .painter()
        .layout_no_wrap(value.to_owned(), font, tokens.color.text);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 26.0), Sense::hover());
    ui.painter().with_clip_rect(rect).galley(
        Pos2::new(rect.left() + 6.0, rect.center().y - galley.size().y * 0.5),
        galley,
        tokens.color.text,
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, format!("{label}: {value}"))
    });
}

/// Which sources use this stimulus: those the active test's design reaches
/// that follow it and those the test drives with it by its own choice, by
/// name, and how many uses it has across the whole project.
///
/// Two answers, because they are two questions: what this test's run reads,
/// and what an edit of the stimulus reaches, which is every cell view of the
/// project whether the test reaches it or not.
///
/// Spellings longest first, and the first that fits whole is the one
/// painted: every instance by name, then the two counts, then nothing. A fact
/// cut off mid-word (`not u…`) is worse than the fact missing, and it is never
/// missing from the instrument — the inspector heads its list with the count.
fn user_summary(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, stage: &Stage) {
    let messages = cx.wb.messages();
    let tokens = Tokens::get(ui.ctx());
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let in_project = messages.format(
        MessageId::StimulusUsedInProject,
        &[("count", &stage.project_users.to_string())],
    );
    let mut spellings = Vec::new();
    if stage.project_users == 0 {
        spellings.push(messages.text(MessageId::StimulusNotUsed));
    } else {
        let names = stage
            .users
            .iter()
            .map(|user| user.reference.as_str())
            .chain(stage.chosen.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" \u{b7} ");
        spellings.push(if names.is_empty() {
            format!(
                "{} \u{b7} {in_project}",
                messages.text(MessageId::StimulusNotInThisTest)
            )
        } else {
            format!("{names} \u{b7} {in_project}")
        });
        spellings.push(messages.format(
            MessageId::StimulusUseCounts,
            &[
                (
                    "test",
                    &(stage.users.len() + stage.chosen.len()).to_string(),
                ),
                ("project", &stage.project_users.to_string()),
            ],
        ));
    }
    let room = ui.available_width() - 8.0;
    let Some(galley) = spellings
        .into_iter()
        .map(|text| {
            ui.painter()
                .layout_no_wrap(text, font.clone(), tokens.color.text_dim)
        })
        .find(|galley| galley.size().x <= room)
    else {
        return;
    };
    let text = galley.job.text.clone();
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, tokens.color.text_dim);
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &text));
    if !stage.users.is_empty() {
        // Spelled only while the pointer is on it: a design of thousands of
        // followers is a line each.
        response.on_hover_ui(|ui| {
            ui.set_max_width(ui.spacing().tooltip_width);
            ui.add(egui::Label::new(
                stage
                    .users
                    .iter()
                    .map(|user| format!("{} \u{b7} {}", user.reference, user.occurrence))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
        });
    }
}

/// One status chip, painted rather than labelled so a press anywhere in the
/// band reaches the control under it.
///
/// `spellings` are the same fact at decreasing length, longest first, and the
/// first that fits its own frame whole is the one painted — the rule
/// [`user_summary`] follows, for the same reason: this band ends where the
/// verbs begin, and a count elided into them (`2 erro`) is a state a reader
/// has to guess at. Whatever is painted, the whole spelling is what
/// the chip announces and what it says under the pointer.
///
/// `None` when not even the shortest fits, which is the one case where a band
/// this narrow has nothing to give.
fn chip(ui: &mut Ui, spellings: &[String], problem: Option<Problem>) -> Option<egui::Response> {
    let tokens = Tokens::get(ui.ctx());
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let mark_column = if problem.is_some() {
        PROBLEM_MARK_SIDE + CHIP_MARK_GAP
    } else {
        0.0
    };
    let room = ui.available_width() - mark_column;
    let galley = spellings
        .iter()
        .map(|text| {
            ui.painter()
                .layout_no_wrap(text.clone(), font.clone(), tokens.color.text_dim)
        })
        .find(|galley| galley.size().x + 14.0 <= room)?;
    let text = spellings.first()?.as_str();
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(mark_column + galley.size().x + 14.0, 19.0),
        Sense::hover(),
    );
    if let Some(problem) = problem {
        paint_problem_mark(
            ui.painter(),
            egui::Rect::from_center_size(
                Pos2::new(rect.left() + 7.0 + PROBLEM_MARK_SIDE / 2.0, rect.center().y),
                Vec2::splat(PROBLEM_MARK_SIDE),
            ),
            problem,
        );
    }
    ui.painter().galley(
        Pos2::new(
            rect.left() + 7.0 + mark_column,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        tokens.color.text_dim,
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
    Some(response)
}

/// The family's mark, from the one painter of it.
///
/// It moved beside the mini painter when the library browser's group headings
/// needed the same twelve shapes: a second set drawn one layer up would be the
/// same twelve waveforms at a second weight, and a reader would have to learn
/// which of the two they were looking at.
pub(super) use crate::properties::source_preview::paint_family_mark;
