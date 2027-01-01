//! The Save panel: what a run keeps, opened from the bar's Save button.
//!
//! A size strip says what a run of the test keeps and where that stands
//! against the per-run limit; below it, what the engine keeps (Signals),
//! which blocks it keeps whole or skips (Blocks), what it keeps of the
//! waveforms (Waveforms) and what the project keeps of its runs (Storage);
//! a footer restores the defaults. Each change applies as it is made, one
//! step of Undo for the plan's choices, and the panel stays open.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::{Align2, Color32, FontId, Rect, Response, Sense, Stroke, Ui, pos2, vec2};
use rspice_simulation::output_contract::selection::{OccurrenceNets, occurrences_inside_range};
use rspice_simulation_contract::output_policy::{
    HdlSignals, KeptPoints, OutputSelectionMode, SavedCurrents, SavedPrecision,
    SimulationSavePolicy,
};
use rspice_simulation_contract::run_set::format_bytes;
use rspice_simulation_contract::save_blocks::{
    BlockAt, SaveBlockKeep, SaveBlockRule, SaveBlockTarget, rule_for, rule_in_force,
};
use rspice_ui_kit::arranged::Noted as _;
use rspice_vocabulary::quantity::engineering::{
    EngineeringPrecision, format_engineering_display_with, parse_typed_value,
};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    ActionPlace, AnchoredPanel, Button, CheckState, SWITCH_WIDTH, SegmentedWidth, SizeEdit,
    SizeField, bar_button, name_control, paint_check_box, paint_switch, search_field, segmented,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

use super::edit::SaveChoice;
use super::save_estimate::{OverLimit, Room, SaveEstimate, room, save_estimate};
use super::{TABLE_ID, save_hover};

/// The panel's width, as the mockup draws it.
const PANEL_WIDTH: f32 = 610.0;
/// Where a row's name starts, and where its control does.
const LABEL_X: f32 = 22.0;
const CONTROL_X: f32 = 142.0;
/// A settings row, a section band, the size strip and a table row.
const ROW_HEIGHT: f32 = 28.0;
const BAND_HEIGHT: f32 = 22.0;
const STRIP_HEIGHT: f32 = 34.0;
const TABLE_ROW_HEIGHT: f32 = 24.0;
/// The clear gap a row's control keeps to the rules above and below it,
/// and so the height of a control in a row: the row less its rule and the
/// two gaps. A control as tall as the row stood on both rules.
const CONTROL_GAP: f32 = 4.0;
const CONTROL_HEIGHT: f32 = ROW_HEIGHT - 1.0 - 2.0 * CONTROL_GAP;
/// The Blocks table's columns: where Cell starts, where Signals ends, and
/// the centres of Every level and Skip.
const CELL_X: f32 = 258.0;
const SIGNALS_RIGHT: f32 = 432.0;
/// The Cells view's Placed count, a number, right-aligned as Signals is.
const PLACED_RIGHT: f32 = 352.0;
const EVERY_LEVEL_X: f32 = 492.0;
const SKIP_X: f32 = 562.0;
/// The step a tree level indents its block's name by.
const TREE_INDENT: f32 = 14.0;
/// The size strip's meter.
const METER_WIDTH: f32 = 96.0;
/// The widest the Blocks table grows before it scrolls inside the panel.
const BLOCK_ROWS_SHOWN: f32 = 7.0;

/// The panel, opened from the button or from its row in the More menu.
const PANEL: AnchoredPanel<'static> = AnchoredPanel::new("simulate.outputs.save", PANEL_WIDTH);

/// The bar's Save button and what it and its panel read this frame.
pub(super) struct SaveMenu {
    policy: SimulationSavePolicy,
    rules: Vec<SaveBlockRule>,
    estimate: Option<Arc<SaveEstimate>>,
    room: Room,
    over: OverLimit,
}

impl SaveMenu {
    pub(super) fn of(ui: &Ui, cx: &Cx<'_, SimulateFeature>) -> Self {
        let estimate = save_estimate(cx.model, cx.handles.run_controller);
        let room = room(cx.model, results_drive(ui, cx.model));
        let over = estimate
            .as_deref()
            .map_or(OverLimit::No, |estimate| estimate.against(&room));
        Self {
            policy: cx.model.sim_setup.save_policy,
            rules: super::check::plan_payload(cx.model)
                .map(|payload| payload.save_blocks.clone())
                .unwrap_or_default(),
            estimate,
            room,
            over,
        }
    }

    fn label(&self) -> &'static str {
        save_label(&self.policy, &self.rules, self.over)
    }

    /// Draw the button where the bar places it: as a button, or as a row of
    /// the bar's More menu, which opens the panel in the menu's place.
    /// Returns what the panel opens under, where the button is on the bar.
    pub(super) fn button(&self, ui: &mut Ui, place: ActionPlace) -> Option<Response> {
        let label = self.label();
        match place {
            ActionPlace::Bar => Some(
                Button::new(label)
                    .menu()
                    .warn(self.over != OverLimit::No)
                    .show(ui)
                    .on_hover_text(save_hover(&self.policy)),
            ),
            ActionPlace::Menu => {
                if bar_button(ui, place, label, None).clicked() {
                    PANEL.open(ui.ctx());
                }
                None
            }
        }
    }

    /// Draw the panel under `anchor` while it is open. Returns the choice
    /// made in it this frame.
    pub(super) fn panel(
        self,
        ui: &Ui,
        anchor: &Response,
        cx: &Cx<'_, SimulateFeature>,
    ) -> Option<SaveChoice> {
        let Self {
            policy,
            rules,
            estimate,
            room,
            ..
        } = self;
        let shown = PANEL.show(
            ui,
            anchor,
            |ui| size_strip(ui, estimate.as_deref(), &room),
            |ui| {
                let mut choice = None;
                signals(ui, &policy, &rules, estimate.as_deref(), &mut choice);
                if cx.model.design_holds_hdl() {
                    digital_signals(ui, &policy, &mut choice);
                }
                if let Some(estimate) = estimate.as_deref() {
                    blocks(ui, &policy, &rules, estimate, &mut choice);
                }
                waveforms(ui, &policy, &mut choice);
                storage(ui, cx.model, &mut choice);
                choice
            },
            |ui| {
                let mut choice = None;
                footer(ui, &mut choice);
                choice
            },
        );
        if let Some(((), body, footer)) = &shown
            && matches!(
                body.as_ref().or(footer.as_ref()),
                Some(SaveChoice::RestoreDefaults | SaveChoice::KeptPoints(_))
            )
        {
            forget_refusals(ui.ctx());
        }
        shown.and_then(|((), body, footer)| body.or(footer))
    }
}

/// How long a reading of the results drive's free space stands: the panel
/// and the button's label read it every frame the page shows.
const DRIVE_READ_SECONDS: f32 = 1.0;

/// The results drive's free space, read at most once a second.
fn results_drive(
    ui: &Ui,
    model: &crate::workbench::app_state::Model,
) -> Option<rspice_simulation::execution::run_disk::ResultsDrive> {
    use rspice_app_state::time_compat::Instant;
    use rspice_simulation::execution::run_disk::ResultsDrive;
    let id = egui::Id::new("simulate.outputs.save.drive");
    let held = ui
        .ctx()
        .data(|data| data.get_temp::<(Instant, Option<ResultsDrive>)>(id))
        .filter(|(at, _)| at.elapsed().as_secs_f32() < DRIVE_READ_SECONDS);
    if let Some((_, drive)) = held {
        return drive;
    }
    model.use_results_folder();
    let drive = rspice_simulation::execution::run_disk::results_drive();
    ui.ctx()
        .data_mut(|data| data.insert_temp(id, (Instant::now(), drive.clone())));
    drive
}

/// The Save button's label: the mode, and whether a choice beside it or a
/// block rule differs from its default; "over the limit" when a run of
/// this size would be refused or stopped at its cap, and "over free space"
/// when it may bring its drive down to the reserve.
#[must_use]
pub fn save_label(
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    over: OverLimit,
) -> &'static str {
    let custom = policy.is_custom() || !rules.is_empty();
    match (over, policy.output_selection_mode, custom) {
        (OverLimit::Refused | OverLimit::LikelyStopped | OverLimit::MayBeStopped, ..) => {
            "Save: over the limit"
        }
        (OverLimit::LikelyPaused | OverLimit::MayPause, ..) => "Save: over free space",
        (_, OutputSelectionMode::ExplicitOnly, true) => "Save: selected only, custom",
        (_, OutputSelectionMode::ExplicitOnly, false) => "Save: selected only",
        (_, OutputSelectionMode::SaveAll, true) => "Save: all signals, custom",
        (_, OutputSelectionMode::SaveAll, false) => "Save: all signals",
    }
}

/// `count` with its thousands grouped: `3,480`.
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// Text laid out in `font`, to measure and paint.
fn galley(ui: &Ui, text: &str, font: FontId, color: Color32) -> Arc<egui::Galley> {
    ui.painter().layout_no_wrap(text.to_owned(), font, color)
}

fn body_font() -> FontId {
    theme::sans(tokens::FS_2, FontWeight::Regular)
}

fn strong_font() -> FontId {
    theme::sans(tokens::FS_2, FontWeight::SemiBold)
}

/// Runs of text painted one after another from `left`, centred on `y`;
/// returns where the last ends.
fn paint_runs(ui: &Ui, left: f32, y: f32, runs: &[(&str, FontId, Color32)]) -> f32 {
    let mut x = left;
    for (text, font, color) in runs {
        let laid = galley(ui, text, font.clone(), *color);
        let width = laid.size().x;
        ui.painter()
            .galley(pos2(x, y - laid.size().y * 0.5), laid, *color);
        x += width;
    }
    x
}

/// The size strip: what a run keeps against the per-run limit, and when it
/// is over, a line that says what happens.
fn size_strip(ui: &mut Ui, estimate: Option<&SaveEstimate>, room: &Room) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let over = estimate.map_or(OverLimit::No, |estimate| estimate.against(room));
    let height = if over == OverLimit::No {
        STRIP_HEIGHT
    } else {
        STRIP_HEIGHT + ROW_HEIGHT - tokens::SP_3
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, c.bg_panel);
    ui.painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, c.border));
    let y = rect.top() + STRIP_HEIGHT * 0.5;
    let figure = if over == OverLimit::No {
        c.text
    } else {
        c.warn
    };
    let (sentence, sentence_end) = match estimate {
        Some(estimate) => {
            let signals = grouped(estimate.signals);
            let size = format_bytes(estimate.bytes);
            // "about" once a run has measured what a value comes to; "up
            // to" while only the full-width count, an upper bound, stands.
            let qualifier = estimate.basis.qualifier();
            let noun = if estimate.signals == 1 {
                " signal, "
            } else {
                " signals, "
            };
            let words = [
                ("Each run keeps about ", body_font(), c.text_dim),
                (signals.as_str(), strong_font(), figure),
                (noun, body_font(), c.text_dim),
                (qualifier, body_font(), c.text_dim),
                (size.as_str(), strong_font(), figure),
                (".", body_font(), c.text_dim),
            ];
            let end = paint_runs(ui, rect.left() + LABEL_X, y, &words);
            (
                format!("Each run keeps about {signals}{noun}{qualifier}{size}."),
                end,
            )
        }
        None => {
            let words = "A run's size is known once the test and its design resolve.";
            let end = paint_runs(
                ui,
                rect.left() + LABEL_X,
                y,
                &[(words, body_font(), c.text_faint)],
            );
            (words.to_owned(), end)
        }
    };
    // The meter and what it measures against, right-aligned: the cap, or
    // the drive's free space. A host that cannot say what its drive has
    // draws no meter.
    let size = estimate.map_or_else(String::new, |estimate| format_bytes(estimate.bytes));
    let measured = match room {
        Room::Cap { bytes, place } => Some((
            *bytes,
            match estimate {
                Some(_) => format!("{size} of a {} cap", format_bytes(*bytes)),
                None => format!("A {} cap", format_bytes(*bytes)),
            },
            Some(place.sentence()),
        )),
        Room::Free {
            drive, free_bytes, ..
        } => Some((
            *free_bytes,
            match estimate {
                Some(_) => format!("{size} of {} free on {drive}", format_bytes(*free_bytes)),
                None => format!("{} free on {drive}", format_bytes(*free_bytes)),
            },
            None,
        )),
        Room::Unknown => None,
    };
    let limit_text = measured
        .as_ref()
        .map_or_else(String::new, |(_, text, _)| text.clone());
    if let Some((against, text, _)) = &measured {
        let laid = galley(ui, text, body_font(), c.text_dim);
        let limit_left = rect.right() - LABEL_X - laid.size().x;
        ui.painter()
            .galley(pos2(limit_left, y - laid.size().y * 0.5), laid, c.text_dim);
        // The meter takes what the sentence leaves of its width, down to
        // half of it; a strip with less room draws the words alone.
        let meter_right = limit_left - tokens::SP_5;
        let meter_left = (meter_right - METER_WIDTH).max(sentence_end + tokens::SP_5);
        let meter = Rect::from_min_max(pos2(meter_left, y - 2.0), pos2(meter_right, y + 2.0));
        let fits = meter.width() >= METER_WIDTH * 0.5;
        if fits {
            ui.painter().rect_filled(meter, 2.0, c.bg_inset);
        }
        if let Some(estimate) = estimate.filter(|_| fits) {
            let share = (estimate.bytes as f64 / (*against).max(1) as f64).clamp(0.0, 1.0) as f32;
            let filled = Rect::from_min_size(
                meter.min,
                vec2((meter.width() * share).max(meter.height()), meter.height()),
            );
            let fill = if over == OverLimit::No {
                c.accent
            } else {
                c.warn
            };
            ui.painter().rect_filled(filled, 2.0, fill);
        }
    }
    let line = over.line();
    if let Some(line) = line {
        paint_runs(
            ui,
            rect.left() + LABEL_X,
            rect.top() + STRIP_HEIGHT + (height - STRIP_HEIGHT) * 0.5 - tokens::SP_2,
            &[(line, body_font(), c.warn)],
        );
    }
    let place = measured.as_ref().and_then(|(_, _, place)| *place);
    let spoken = [
        Some(sentence.as_str()),
        (!limit_text.is_empty()).then_some(limit_text.as_str()),
        line,
        place,
    ]
    .into_iter()
    .flatten()
    .map(|part| part.trim_end_matches('.'))
    .collect::<Vec<_>>()
    .join(". ")
        + ".";
    // Where the cap is set is said on the strip's hover: the strip keeps
    // the meter's one line.
    let response = match place {
        Some(place) => response.on_hover_text(place),
        None => response,
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &spoken));
}

/// A section band: its title, and a summary at its right.
fn band(ui: &mut Ui, title: &str, summary: Option<&str>) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), BAND_HEIGHT), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, c.bg_panel_2);
    for y in [rect.top(), rect.bottom()] {
        ui.painter()
            .hline(rect.x_range(), y, Stroke::new(1.0, c.border));
    }
    let font = theme::sans(tokens::FS_1, FontWeight::SemiBold);
    ui.painter().text(
        pos2(rect.left() + LABEL_X, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        font,
        c.text,
    );
    if let Some(summary) = summary {
        ui.painter().text(
            pos2(rect.right() - LABEL_X, rect.center().y),
            Align2::RIGHT_CENTER,
            summary,
            theme::sans(tokens::FS_1, FontWeight::Regular),
            c.text_dim,
        );
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, title));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_label(title);
    });
}

/// One settings row: its name at the left, then what `add` draws from the
/// control column, a hairline under it. Greyed with `unavailable`'s reason
/// in its hover.
fn row<R>(ui: &mut Ui, name: &str, unavailable: Option<&str>, add: impl FnOnce(&mut Ui) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::hover());
    ui.painter().text(
        pos2(rect.left() + LABEL_X, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        body_font(),
        if unavailable.is_some() {
            c.text_faint
        } else {
            c.text
        },
    );
    ui.painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, c.border));
    if let Some(reason) = unavailable {
        response.on_hover_text(reason);
    }
    let control = Rect::from_min_max(
        pos2(rect.left() + CONTROL_X, rect.top()),
        pos2(rect.right() - LABEL_X, rect.bottom()),
    );
    let mut inner = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(control)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    inner.spacing_mut().item_spacing.x = tokens::SP_5;
    inner.spacing_mut().interact_size.y = CONTROL_HEIGHT;
    if unavailable.is_some() {
        inner.disable();
    }
    add(&mut inner)
}

/// A hint after a row's control, faint and short.
fn hint(ui: &mut Ui, text: &str) {
    let c = Tokens::get(ui.ctx()).color;
    ui.label(
        egui::RichText::new(text)
            .color(c.text_faint)
            .font(body_font()),
    );
}

/// A switch, named for a reader of the screen; returns whether it was
/// pressed.
fn switch(ui: &mut Ui, name: &str, on: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(SWITCH_WIDTH, ROW_HEIGHT), Sense::click());
    paint_switch(ui, rect.center(), on, response.hovered(), ui.clip_rect());
    theme::paint_focus_ring(ui, &response, rect);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), on, name)
    });
    response.clicked()
}

/// A segmented control over `options`, `chosen` lit; the option pressed.
fn choose(ui: &mut Ui, id: &'static str, options: &[&str], chosen: usize) -> Option<usize> {
    let mut selected = chosen;
    segmented(ui, id, options, &mut selected, SegmentedWidth::Natural).then_some(selected)
}

const ONLY_WITH_ALL: &str = "Only with All signals";

/// The Signals section.
fn signals(
    ui: &mut Ui,
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    estimate: Option<&SaveEstimate>,
    choice: &mut Option<SaveChoice>,
) {
    band(ui, "Signals", None);
    let all = policy.output_selection_mode == OutputSelectionMode::SaveAll;
    let every_level_blocks = rules
        .iter()
        .filter(|rule| rule.keep == SaveBlockKeep::EveryLevel)
        .count();
    row(ui, "Keep", None, |ui| {
        let chosen = usize::from(!all);
        let modes = ["All signals", OutputSelectionMode::ExplicitOnly.label()];
        if let Some(picked) = choose(ui, "save.keep", &modes, chosen) {
            *choice = Some(SaveChoice::Mode(if picked == 0 {
                OutputSelectionMode::SaveAll
            } else {
                OutputSelectionMode::ExplicitOnly
            }));
        }
        if !all {
            let c = Tokens::get(ui.ctx()).color;
            let outputs = estimate.map_or(0, |estimate| estimate.outputs_saved);
            let ticked = if outputs == 1 {
                " output ticked Save and "
            } else {
                " outputs ticked Save and "
            };
            let blocks = if every_level_blocks == 1 {
                " block"
            } else {
                " blocks"
            };
            let mut job = egui::text::LayoutJob::default();
            for (text, font, color) in [
                (outputs.to_string(), strong_font(), c.text),
                (ticked.to_owned(), body_font(), c.text_dim),
                (every_level_blocks.to_string(), strong_font(), c.text),
                (blocks.to_owned(), body_font(), c.text_dim),
            ] {
                job.append(&text, 0.0, egui::TextFormat::simple(font, color));
            }
            ui.label(job);
        }
    });
    row(ui, "Depth", (!all).then_some(ONLY_WITH_ALL), |ui| {
        let chosen = match policy.levels {
            None => 0,
            Some(0) => 1,
            Some(_) => 2,
        };
        let below = policy.levels.filter(|below| *below > 0);
        if let Some(picked) = choose(
            ui,
            "save.depth",
            &["Every level", "Top level only", "Levels below the top"],
            chosen,
        ) {
            *choice = Some(SaveChoice::Levels(match picked {
                0 => None,
                1 => Some(0),
                _ => Some(below.unwrap_or(1)),
            }));
        }
        let counted = ui
            .add_enabled_ui(chosen == 2, |ui| {
                count_field(ui, &LEVELS_FIELD, policy.levels)
            })
            .inner;
        if let Some(typed) = counted {
            *choice = Some(typed.map_or(SaveChoice::UnreadableLevels, |below| {
                SaveChoice::Levels(Some(below))
            }));
        }
        if !all {
            hint(ui, ONLY_WITH_ALL);
        }
    });
    refusal_under_row(ui, &["save.levels"]);
    // Under "Selected only" these shape the blocks kept at every level.
    let shaped = (!all && every_level_blocks == 0)
        .then_some("Under Selected only, these apply to the blocks kept at every level");
    row(ui, "Currents", shaped, |ui| {
        let chosen = SavedCurrents::ALL
            .iter()
            .position(|currents| *currents == policy.currents)
            .unwrap_or(0);
        let labels = SavedCurrents::ALL.map(SavedCurrents::label);
        if let Some(picked) = choose(ui, "save.currents", &labels, chosen) {
            *choice = Some(SaveChoice::Currents(SavedCurrents::ALL[picked]));
        }
    });
    row(ui, "Device power", shaped, |ui| {
        if switch(ui, "Device power", policy.power) {
            *choice = Some(SaveChoice::Power(!policy.power));
        }
        hint(ui, "Each device\u{2019}s dissipation");
    });
    row(ui, "Operating points", shaped, |ui| {
        if switch(ui, "Operating points", policy.device_quantities) {
            *choice = Some(SaveChoice::DeviceQuantities(!policy.device_quantities));
        }
        hint(ui, "gm, gds, vth and the rest, for each device");
    });
    row(ui, "Digital events", None, |ui| {
        if switch(ui, "Digital events", policy.digital_events) {
            *choice = Some(SaveChoice::DigitalEvents(!policy.digital_events));
        }
        // Keep never narrows what a run records of an event-driven net.
        hint(
            ui,
            if all || !policy.digital_events {
                "Every change on an event-driven net"
            } else {
                "Every change on an event-driven net, under Selected only too"
            },
        );
    });
}

const ONLY_WITH_EVENTS: &str = "Only with Digital events";
const ONLY_WITH_EVERY_SIGNAL: &str = "Only with Every signal";

/// The Signals section's rows for a design that places a digital module: its
/// ports or every signal inside it, and how deep, as Depth says it for the
/// circuit. With digital events off a run records neither.
fn digital_signals(ui: &mut Ui, policy: &SimulationSavePolicy, choice: &mut Option<SaveChoice>) {
    let off = (!policy.digital_events).then_some(ONLY_WITH_EVENTS);
    let every = matches!(policy.hdl_signals, HdlSignals::Every { .. });
    row(ui, "Digital signals", off, |ui| {
        let options = ["Ports", "Every signal"];
        if let Some(picked) = choose(ui, "save.digital", &options, usize::from(every)) {
            *choice = Some(SaveChoice::HdlSignals(if picked == 0 {
                HdlSignals::Ports
            } else {
                HdlSignals::Every { depth: None }
            }));
        }
        hint(ui, off.unwrap_or("Of each digital module"));
    });
    // The design counts the module's own level; the row counts below it.
    let below = match policy.hdl_signals {
        HdlSignals::Every { depth } => depth.map(|depth| depth.get() - 1),
        HdlSignals::Ports => None,
    };
    let to = |below: Option<u32>| {
        SaveChoice::HdlSignals(HdlSignals::Every {
            depth: below.and_then(|below| std::num::NonZeroU32::new(below.saturating_add(1))),
        })
    };
    let greyed = off.or((!every).then_some(ONLY_WITH_EVERY_SIGNAL));
    row(ui, "Digital depth", greyed, |ui| {
        let chosen = match below {
            None => 0,
            Some(0) => 1,
            Some(_) => 2,
        };
        if let Some(picked) = choose(
            ui,
            "save.digital-depth",
            &["Every level", "Top level only", "Levels below the top"],
            chosen,
        ) {
            *choice = Some(to(match picked {
                0 => None,
                1 => Some(0),
                _ => Some(1),
            }));
        }
        let counted = ui
            .add_enabled_ui(chosen == 2, |ui| {
                count_field(ui, &DIGITAL_LEVELS_FIELD, below)
            })
            .inner;
        if let Some(typed) = counted {
            *choice = Some(typed.map_or(SaveChoice::UnreadableLevels, |below| to(Some(below))));
        }
    });
    refusal_under_row(ui, &[DIGITAL_LEVELS_FIELD.salt]);
}

/// A field that counts levels below the top: where it keeps what was typed,
/// and its name.
struct CountField {
    salt: &'static str,
    name: &'static str,
}

const LEVELS_FIELD: CountField = CountField {
    salt: "save.levels",
    name: "Number of levels below the top",
};
const DIGITAL_LEVELS_FIELD: CountField = CountField {
    salt: "save.digital-levels",
    name: "Number of levels below the top of a digital module",
};

/// The count of levels below the top, beside a depth choice: what is
/// kept while "Levels below the top" is chosen, else one, greyed. Enter,
/// Tab or a click away asks for what was typed, `None` where it is no
/// count; Escape leaves it.
fn count_field(ui: &mut Ui, field: &CountField, levels: Option<u32>) -> Option<Option<u32>> {
    let shown = levels.filter(|below| *below > 0).unwrap_or(1).to_string();
    let typed = typed_field(ui, field.salt, field.name, &shown, 44.0)?;
    match typed.parse::<u32>() {
        Ok(count) if Some(count) == levels => None,
        Ok(count) => Some(Some(count)),
        Err(_) => {
            refuse_field(ui.ctx(), field.salt, &typed, LEVELS_UNREAD);
            Some(None)
        }
    }
}

/// A short field showing `shown`; returns what the reader typed once they
/// leave it with something else, or press Enter on it.
fn typed_field(ui: &mut Ui, salt: &str, name: &str, shown: &str, width: f32) -> Option<String> {
    edited_field(ui, salt, name, shown, None, width).filter(|typed| !typed.is_empty())
}

/// [`typed_field`] for a figure that may be left empty to follow another:
/// `hint` stands in it, faint, while it is, and emptying it returns `""`.
fn edited_field(
    ui: &mut Ui,
    salt: &str,
    name: &str,
    shown: &str,
    hint: Option<&str>,
    width: f32,
) -> Option<String> {
    let id = egui::Id::new((TABLE_ID, salt));
    let draft = id.with("typed");
    // What was typed and refused stays in the field until other words are.
    let refused = field_refusal(ui.ctx(), salt);
    let kept = refused
        .as_ref()
        .map_or_else(|| shown.to_owned(), |refused| refused.text.clone());
    let mut text = if ui.memory(|memory| memory.has_focus(id)) {
        ui.data(|data| data.get_temp::<String>(draft))
            .unwrap_or(kept)
    } else {
        ui.data_mut(|data| data.remove::<String>(draft));
        kept
    };
    let response = ui.add_sized(
        vec2(width, crate::ui::widgets::control_height(ui)),
        egui::TextEdit::singleline(&mut text)
            .id(id)
            .hint_text(egui::RichText::new(hint.unwrap_or_default()).font(theme::field_mono()))
            .font(theme::field_mono())
            .vertical_align(egui::Align::Center)
            .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 0)),
    );
    name_control(ui, &response, name);
    if let Some(refused) = &refused {
        if refused.text == text {
            let t = Tokens::get(ui.ctx());
            ui.painter().rect_stroke(
                response.rect,
                t.radius,
                Stroke::new(1.0, t.color.err),
                egui::StrokeKind::Inside,
            );
        } else {
            forget_refusal(ui.ctx(), salt);
        }
    }
    // Reached by Tab or a click, what it shows is selected, so the first
    // key typed replaces it. A click places the caret as it presses, so it
    // is selected again as the click that brought the keyboard ends.
    let pressing = id.with("pressing");
    if response.gained_focus() && ui.input(|input| input.pointer.any_pressed()) {
        ui.data_mut(|data| data.insert_temp(pressing, true));
    }
    let pressed = ui
        .data(|data| data.get_temp::<bool>(pressing))
        .unwrap_or(false);
    if response.gained_focus() || (pressed && response.clicked()) {
        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(text.chars().count()),
            )));
        egui::TextEdit::store_state(ui.ctx(), id, state);
    }
    if response.clicked() || response.changed() || !response.has_focus() {
        ui.data_mut(|data| data.remove::<bool>(pressing));
    }
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(draft, text.clone()));
    }
    if !response.lost_focus() {
        return None;
    }
    ui.data_mut(|data| data.remove::<String>(draft));
    let (escaped, entered) = ui.input(|input| {
        (
            input.key_pressed(egui::Key::Escape),
            input.key_pressed(egui::Key::Enter),
        )
    });
    let typed = text.trim();
    if escaped {
        forget_refusal(ui.ctx(), salt);
        return None;
    }
    // Words already refused are not asked for again until they change.
    let refused_again = refused.is_some_and(|refused| refused.text == typed);
    (!refused_again && (typed != shown || entered)).then(|| typed.to_owned())
}

/// What a Save panel field last refused: the words, kept in the field, and
/// why, said under its row.
#[derive(Clone, Debug)]
struct FieldRefusal {
    text: String,
    reason: String,
}

/// The fields whose refusals the panel keeps, by salt.
const REFUSING_FIELDS: [&str; 6] = [
    LEVELS_FIELD.salt,
    DIGITAL_LEVELS_FIELD.salt,
    "save.relative",
    "save.absolute",
    "save.interval",
    "save.runs-kept",
];

/// What the Depth row's count says when it does not read.
pub(super) const LEVELS_UNREAD: &str = "Type a whole number of levels below the top, such as 2.";

/// Where the field `salt` keeps its refusal.
fn refusal_slot(salt: &str) -> egui::Id {
    egui::Id::new((TABLE_ID, salt)).with("refused")
}

/// The refusal the field `salt` keeps, if any.
fn field_refusal(ctx: &egui::Context, salt: &str) -> Option<FieldRefusal> {
    ctx.data(|data| data.get_temp::<FieldRefusal>(refusal_slot(salt)))
}

/// Keep `text` in the field `salt`, refused for `reason`.
fn refuse_field(ctx: &egui::Context, salt: &str, text: &str, reason: &str) {
    let refusal = FieldRefusal {
        text: text.to_owned(),
        reason: reason.to_owned(),
    };
    ctx.data_mut(|data| data.insert_temp(refusal_slot(salt), refusal));
}

/// Let the field `salt` show its value again.
fn forget_refusal(ctx: &egui::Context, salt: &str) {
    ctx.data_mut(|data| data.remove::<FieldRefusal>(refusal_slot(salt)));
}

/// Let every field of the panel show its value again.
fn forget_refusals(ctx: &egui::Context) {
    for salt in REFUSING_FIELDS {
        forget_refusal(ctx, salt);
    }
}

/// Under a row, the reason one of its fields `salts` refused what was
/// typed, across the row. Nothing when none did.
fn refusal_under_row(ui: &mut Ui, salts: &[&str]) {
    let refused = salts.iter().find_map(|salt| field_refusal(ui.ctx(), salt));
    if let Some(refusal) = refused {
        let left = ui.cursor().left() + LABEL_X;
        crate::ui::widgets::compact_field_refusal(ui, left, LABEL_X, &refusal.reason);
    }
}

/// One row of the Blocks table: a block, a fold of an instance array, a
/// cell, or a rule whose block is gone.
struct BlockRow {
    /// What the Block or Cell column names.
    name: String,
    /// The Cell column, or the Placed count in the Cells view.
    cell: String,
    signals: Option<u64>,
    /// How deep in the tree, for its indent.
    depth: usize,
    /// The occurrences a press on a box sets a rule for: one, an array's
    /// members, or none for a cell or a gone rule.
    targets: Vec<SaveBlockTarget>,
    /// The rule each box shows as the row's own.
    own: Option<SaveBlockKeep>,
    /// The rule an enclosing block passes down.
    inherited: Option<SaveBlockKeep>,
    /// Whether it has blocks below it, and whether they show.
    folds: Option<bool>,
    /// The scope the fold state is kept under.
    scope: String,
    /// A rule whose block or cell the design no longer has.
    gone: bool,
}

/// The tree's expanded blocks and the table's view and filter, kept across
/// frames.
#[derive(Clone, Default)]
struct BlocksView {
    expanded: HashSet<String>,
    cells: bool,
    filter: String,
}

fn blocks_view_id() -> egui::Id {
    egui::Id::new((TABLE_ID, "save.blocks"))
}

/// The Blocks section.
fn blocks(
    ui: &mut Ui,
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    estimate: &SaveEstimate,
    choice: &mut Option<SaveChoice>,
) {
    let mut view: BlocksView = ui
        .data(|data| data.get_temp(blocks_view_id()))
        .unwrap_or_default();
    band(ui, "Blocks", Some(&rules_summary(rules)));
    let all = policy.output_selection_mode == OutputSelectionMode::SaveAll;
    // The filter, and Blocks | Cells.
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::hover());
    let mut bar = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                pos2(rect.left() + LABEL_X, rect.top()),
                pos2(rect.right() - LABEL_X, rect.bottom()),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    bar.spacing_mut().item_spacing.x = tokens::SP_4;
    bar.spacing_mut().interact_size.y = CONTROL_HEIGHT;
    let switch_width = segmented_natural(&bar, &["Blocks", "Cells"]);
    let filter_width = bar.available_width() - switch_width - tokens::SP_4;
    search_field(
        &mut bar,
        blocks_view_id().with("filter"),
        "Filter blocks",
        "Filter by name, path or cell",
        filter_width,
        &mut view.filter,
    );
    if let Some(picked) = choose(
        &mut bar,
        "save.blocks.view",
        &["Blocks", "Cells"],
        usize::from(view.cells),
    ) {
        view.cells = picked == 1;
    }
    let c = Tokens::get(ui.ctx()).color;
    ui.painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, c.border));
    // The head.
    let (head, head_response) =
        ui.allocate_exact_size(vec2(ui.available_width(), TABLE_ROW_HEIGHT), Sense::hover());
    ui.painter().rect_filled(head, 0.0, c.bg_panel);
    ui.painter()
        .hline(head.x_range(), head.bottom(), Stroke::new(1.0, c.border));
    let head_font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let columns: [(&str, f32, Align2, bool); 5] = [
        (
            if view.cells { "Cell" } else { "Block" },
            LABEL_X,
            Align2::LEFT_CENTER,
            true,
        ),
        if view.cells {
            ("Placed", PLACED_RIGHT, Align2::RIGHT_CENTER, true)
        } else {
            ("Cell", CELL_X, Align2::LEFT_CENTER, true)
        },
        ("Signals", SIGNALS_RIGHT, Align2::RIGHT_CENTER, true),
        ("Every level", EVERY_LEVEL_X, Align2::CENTER_CENTER, true),
        ("Skip", SKIP_X, Align2::CENTER_CENTER, all),
    ];
    let spoken = columns
        .iter()
        .map(|(title, ..)| *title)
        .collect::<Vec<_>>()
        .join(", ");
    head_response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &spoken));
    for (title, x, align, live) in columns {
        ui.painter().text(
            pos2(head.left() + x, head.center().y),
            align,
            title,
            head_font.clone(),
            if live { c.text_dim } else { c.text_faint },
        );
    }
    let rows = if view.cells {
        cell_rows(policy, rules, estimate)
    } else {
        instance_rows(policy, rules, estimate, &view)
    };
    let filter = view.filter.trim().to_lowercase();
    let rows: Vec<BlockRow> = rows
        .into_iter()
        .filter(|row| {
            filter.is_empty()
                || row.name.to_lowercase().contains(&filter)
                || row.cell.to_lowercase().contains(&filter)
                || row.scope.to_lowercase().contains(&filter)
        })
        .collect();
    let height = TABLE_ROW_HEIGHT * (rows.len() as f32).clamp(1.0, BLOCK_ROWS_SHOWN);
    egui::ScrollArea::vertical()
        .id_salt(blocks_view_id().with("rows"))
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show_rows(ui, TABLE_ROW_HEIGHT, rows.len().max(1), |ui, range| {
            if rows.is_empty() {
                let (rect, response) = ui.allocate_exact_size(
                    vec2(ui.available_width(), TABLE_ROW_HEIGHT),
                    Sense::hover(),
                );
                let says = if filter.is_empty() {
                    "The design has no blocks."
                } else {
                    "No block matches the filter."
                };
                ui.painter().text(
                    pos2(rect.left() + LABEL_X, rect.center().y),
                    Align2::LEFT_CENTER,
                    says,
                    body_font(),
                    c.text_faint,
                );
                response
                    .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, says));
                return;
            }
            for row in &rows[range] {
                block_row(ui, row, all, &mut view, choice);
            }
        })
        .noted(ui.ctx());
    ui.data_mut(|data| data.insert_temp(blocks_view_id(), view));
}

/// The kit's natural width of a segmented control over `options`.
fn segmented_natural(ui: &Ui, options: &[&str]) -> f32 {
    crate::ui::widgets::segmented_natural_width(ui, options)
}

/// "2 at every level, 1 skipped", or the block's name when it is the one.
fn rules_summary(rules: &[SaveBlockRule]) -> String {
    // The members of an array ruled alike count once, as the array's one
    // folded row shows them.
    if let [
        SaveBlockRule {
            target: SaveBlockTarget::Cell(cell),
            keep,
        },
    ] = rules
    {
        return match keep {
            SaveBlockKeep::EveryLevel => format!("{cell} at every level"),
            SaveBlockKeep::Skip => format!("{cell} skipped"),
        };
    }
    let mut counted = HashSet::new();
    let (mut every, mut skipped) = (0, 0);
    for rule in rules {
        let at = match &rule.target {
            SaveBlockTarget::Instance(path) => {
                let path = path.to_string();
                let (parent, leaf) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
                let leaf = array_member(leaf).map_or(leaf, |(stem, _)| stem);
                format!("{parent}/{}", leaf.to_lowercase())
            }
            SaveBlockTarget::Cell(cell) => format!("cell {}", cell.to_lowercase()),
        };
        if counted.insert((at, rule.keep == SaveBlockKeep::EveryLevel)) {
            if rule.keep == SaveBlockKeep::EveryLevel {
                every += 1;
            } else {
                skipped += 1;
            }
        }
    }
    let mut parts = Vec::new();
    if every > 0 {
        parts.push(format!("{every} at every level"));
    }
    if skipped > 0 {
        parts.push(format!("{skipped} skipped"));
    }
    if parts.is_empty() {
        "Kept as Keep and Depth say".to_owned()
    } else {
        parts.join(", ")
    }
}

/// The last name on `occurrence`'s path: `XOUT` of `/X1/XOUT`.
fn leaf_name(occurrence: &OccurrenceNets) -> String {
    occurrence
        .occurrence()
        .to_string()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// `XBIT12` as `("XBIT", 12)`: a stem longer than the bare prefix and the
/// index after it.
fn array_member(name: &str) -> Option<(&str, u64)> {
    let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if stem.len() == name.len() || stem.len() < 2 {
        return None;
    }
    name[stem.len()..].parse().ok().map(|index| (stem, index))
}

/// The tree's rows, its folds open as `view` keeps them.
fn instance_rows(
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    estimate: &SaveEstimate,
    view: &BlocksView,
) -> Vec<BlockRow> {
    let occurrences = &estimate.occurrences;
    let mut rows = Vec::new();
    let searching = !view.filter.trim().is_empty();
    // Searching shows every block, the tree open.
    walk(
        occurrences,
        0,
        0,
        policy,
        rules,
        estimate,
        view,
        searching,
        &mut rows,
    );
    rows.extend(gone_rules(rules, occurrences));
    rows
}

#[allow(clippy::too_many_arguments)]
fn walk(
    occurrences: &[OccurrenceNets],
    index: usize,
    depth: usize,
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    estimate: &SaveEstimate,
    view: &BlocksView,
    open_all: bool,
    rows: &mut Vec<BlockRow>,
) {
    let children: Vec<usize> = occurrences_inside_range(occurrences, index).collect();
    // An instance array: siblings of one cell whose names count on from one
    // stem. The design lists them in any order (XBIT10 before XBIT2); they
    // fold to one row where the first of them stands when their indices run
    // unbroken.
    let mut arrays: HashMap<(String, String), Vec<(u64, usize)>> = HashMap::new();
    for &child in &children {
        let occurrence = &occurrences[child];
        if let Some((stem, at)) = array_member(&leaf_name(occurrence)) {
            arrays
                .entry((stem.to_lowercase(), occurrence.cell().to_lowercase()))
                .or_default()
                .push((at, child));
        }
    }
    let mut shown = HashSet::new();
    for &child in &children {
        if shown.contains(&child) {
            continue;
        }
        let first = &occurrences[child];
        let name = leaf_name(first);
        let array = array_member(&name).and_then(|(stem, _)| {
            let mut members = arrays
                .get(&(stem.to_lowercase(), first.cell().to_lowercase()))?
                .clone();
            members.sort_unstable();
            let (start, end) = (members.first()?.0, members.last()?.0);
            (members.len() > 1 && end - start + 1 == members.len() as u64)
                .then(|| (stem.to_owned(), start, end, members))
        });
        if let Some((stem, start, end, members)) = array {
            let members: Vec<usize> = members.into_iter().map(|(_, member)| member).collect();
            shown.extend(members.iter().copied());
            rows.push(member_row(
                occurrences,
                &members,
                format!("{stem}<{start}:{end}>"),
                format!("{} \u{d7}{}", first.cell(), members.len()),
                depth,
                policy,
                rules,
                estimate,
            ));
            continue;
        }
        let mut block = member_row(
            occurrences,
            &[child],
            name,
            first.cell().to_owned(),
            depth,
            policy,
            rules,
            estimate,
        );
        let has_children = !occurrences_inside_range(occurrences, child).is_empty();
        let open = open_all || view.expanded.contains(&block.scope);
        block.folds = has_children.then_some(open);
        rows.push(block);
        if has_children && open {
            walk(
                occurrences,
                child,
                depth + 1,
                policy,
                rules,
                estimate,
                view,
                open_all,
                rows,
            );
        }
    }
}

/// The row for the blocks at `members`, under `name`.
#[allow(clippy::too_many_arguments)]
fn member_row(
    occurrences: &[OccurrenceNets],
    members: &[usize],
    name: String,
    cell: String,
    depth: usize,
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    estimate: &SaveEstimate,
) -> BlockRow {
    let targets: Vec<SaveBlockTarget> = members
        .iter()
        .map(|index| SaveBlockTarget::Instance(occurrences[*index].occurrence().clone()))
        .collect();
    let own = targets
        .first()
        .and_then(|target| rule_for(rules, target))
        .map(|rule| rule.keep)
        .filter(|keep| {
            targets
                .iter()
                .all(|target| rule_for(rules, target).map(|rule| rule.keep) == Some(*keep))
        });
    let first = &occurrences[members[0]];
    // Without a rule of its own, the rule its cell or a block around it
    // holds decides for it, and its boxes show that rule dimmed.
    let cells = cells_along(occurrences, first.occurrence());
    let inherited = own
        .is_none()
        .then(|| {
            rule_in_force(
                rules,
                BlockAt {
                    path: first.occurrence(),
                    cells: &cells,
                },
            )
        })
        .flatten();
    let signals = members
        .iter()
        .filter_map(|index| estimate.census.inside(*index))
        .map(|count| count.kept(policy))
        .sum();
    BlockRow {
        name,
        cell,
        signals: Some(signals),
        depth,
        targets,
        own,
        inherited,
        folds: None,
        scope: first.scope().to_owned(),
        gone: false,
    }
}

/// The cell of each block on the path to `path`, the first level first.
fn cells_along<'a>(
    occurrences: &'a [OccurrenceNets],
    path: &rspice_vocabulary::hierarchy_path::InstancePath,
) -> Vec<&'a str> {
    let mut cells = Vec::new();
    let mut level = Some(path.clone());
    while let Some(at) = level.filter(|at| !at.is_root()) {
        cells.push(
            rspice_simulation::output_contract::selection::occurrence_at(occurrences, &at)
                .map_or("", |index| occurrences[index].cell()),
        );
        level = at.parent();
    }
    cells.reverse();
    cells
}

/// The Cells view's rows: each cell the design places, with how many
/// instances and what they keep.
fn cell_rows(
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    estimate: &SaveEstimate,
) -> Vec<BlockRow> {
    let occurrences = &estimate.occurrences;
    let mut cells: Vec<(String, u64, u64)> = Vec::new();
    for (index, occurrence) in occurrences.iter().enumerate().skip(1) {
        let signals = estimate
            .census
            .inside(index)
            .map_or(0, |count| count.kept(policy));
        match cells
            .iter_mut()
            .find(|(cell, ..)| cell.eq_ignore_ascii_case(occurrence.cell()))
        {
            Some((_, count, total)) => {
                *count += 1;
                *total += signals;
            }
            None => cells.push((occurrence.cell().to_owned(), 1, signals)),
        }
    }
    cells.sort_by_cached_key(|(cell, ..)| cell.to_lowercase());
    let mut rows: Vec<BlockRow> = cells
        .into_iter()
        .map(|(cell, count, signals)| {
            let target = SaveBlockTarget::Cell(cell.clone());
            BlockRow {
                own: rule_for(rules, &target).map(|rule| rule.keep),
                name: cell,
                cell: grouped(count),
                signals: Some(signals),
                depth: 0,
                targets: vec![target],
                inherited: None,
                folds: None,
                scope: String::new(),
                gone: false,
            }
        })
        .collect();
    rows.extend(
        gone_rules(rules, occurrences)
            .filter(|row| matches!(row.targets.first(), Some(SaveBlockTarget::Cell(_)))),
    );
    rows
}

/// A row for each rule whose block or cell the design no longer has.
fn gone_rules<'a>(
    rules: &'a [SaveBlockRule],
    occurrences: &'a [OccurrenceNets],
) -> impl Iterator<Item = BlockRow> + 'a {
    rules
        .iter()
        .filter(|rule| match &rule.target {
            SaveBlockTarget::Instance(path) => {
                rspice_simulation::output_contract::selection::occurrence_at(occurrences, path)
                    .is_none()
            }
            SaveBlockTarget::Cell(cell) => !occurrences
                .iter()
                .skip(1)
                .any(|occurrence| occurrence.cell().eq_ignore_ascii_case(cell)),
        })
        .map(|rule| BlockRow {
            name: match &rule.target {
                SaveBlockTarget::Instance(path) => path.to_string(),
                SaveBlockTarget::Cell(cell) => cell.clone(),
            },
            cell: "Not in the design".to_owned(),
            signals: None,
            depth: 0,
            targets: vec![rule.target.clone()],
            own: Some(rule.keep),
            inherited: None,
            folds: None,
            scope: String::new(),
            gone: true,
        })
}

/// Draw one row of the Blocks table.
fn block_row(
    ui: &mut Ui,
    row: &BlockRow,
    all: bool,
    view: &mut BlocksView,
    choice: &mut Option<SaveChoice>,
) {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), TABLE_ROW_HEIGHT), Sense::hover());
    ui.painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, c.border));
    // A skipped block, and a rule whose block is gone, read faint across
    // the row. A block an enclosing block's rule covers reads as passed
    // down: its name muted, its cell and count fainter, as its tick is.
    let skipped = row.own.or(row.inherited) == Some(SaveBlockKeep::Skip);
    let dim = skipped || row.gone;
    let covered = row.own.is_none() && row.inherited.is_some();
    let ink = if dim {
        c.text_faint
    } else if covered {
        c.text_dim
    } else {
        c.text
    };
    let indent = LABEL_X + TREE_INDENT * row.depth as f32;
    if let Some(open) = row.folds {
        let fold = Rect::from_center_size(
            pos2(rect.left() + indent + 4.0, rect.center().y),
            vec2(12.0, 12.0),
        );
        let response = ui.interact(
            fold.expand(4.0),
            ui.id().with(("fold", &row.scope)),
            Sense::click(),
        );
        let mark = if open { "\u{2304}" } else { "\u{203a}" };
        ui.painter().text(
            fold.center(),
            Align2::CENTER_CENTER,
            mark,
            body_font(),
            c.text_dim,
        );
        theme::paint_focus_ring(ui, &response, response.rect);
        let name = format!("{} {}", if open { "Collapse" } else { "Expand" }, row.name);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
        if response.clicked() {
            if open {
                view.expanded.remove(&row.scope);
            } else {
                view.expanded.insert(row.scope.clone());
            }
        }
    }
    // The tree keeps a fold's width before every name; the Cells view has
    // no folds, so its names stand under the head's.
    let name_x = if view.cells { indent } else { indent + 18.0 };
    ui.painter().text(
        pos2(rect.left() + name_x, rect.center().y),
        Align2::LEFT_CENTER,
        &row.name,
        body_font(),
        ink,
    );
    // A count in the Cells view, a cell's name (or why a rule's block is
    // gone) in the tree.
    let (cell_x, cell_align, cell_font) = if view.cells && !row.gone {
        (
            PLACED_RIGHT,
            Align2::RIGHT_CENTER,
            theme::mono(tokens::FS_1, FontWeight::Regular),
        )
    } else {
        (CELL_X, Align2::LEFT_CENTER, body_font())
    };
    ui.painter().text(
        pos2(rect.left() + cell_x, rect.center().y),
        cell_align,
        &row.cell,
        cell_font,
        if dim || covered {
            c.text_faint
        } else {
            c.text_dim
        },
    );
    if let Some(signals) = row.signals {
        ui.painter().text(
            pos2(rect.left() + SIGNALS_RIGHT, rect.center().y),
            Align2::RIGHT_CENTER,
            grouped(signals),
            theme::mono(tokens::FS_1, FontWeight::Regular),
            if dim || covered {
                c.text_faint
            } else {
                c.text_dim
            },
        );
    }
    for (keep, x, live) in [
        (SaveBlockKeep::EveryLevel, EVERY_LEVEL_X, true),
        (
            SaveBlockKeep::Skip,
            SKIP_X,
            all || row.own == Some(SaveBlockKeep::Skip),
        ),
    ] {
        let own = row.own == Some(keep);
        let passed_down = !own && row.own.is_none() && row.inherited == Some(keep);
        let box_rect = Rect::from_center_size(
            pos2(rect.left() + x, rect.center().y),
            vec2(
                crate::ui::widgets::CHECK_BOX_SIDE,
                crate::ui::widgets::CHECK_BOX_SIDE,
            ),
        );
        let response = ui.interact(
            box_rect.expand(4.0),
            ui.id().with(("keep", &row.name, &row.scope, x as i32)),
            if live { Sense::click() } else { Sense::hover() },
        );
        let state = if own || passed_down {
            CheckState::On
        } else {
            CheckState::Off
        };
        paint_check_box(
            ui.painter(),
            box_rect,
            state,
            live && !passed_down,
            response.hovered(),
        );
        theme::paint_focus_ring(ui, &response, response.rect);
        let name = match keep {
            SaveBlockKeep::EveryLevel => format!("Save every level inside {}", row.name),
            SaveBlockKeep::Skip => format!("Skip {} when saving", row.name),
        };
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Checkbox, live, own, &name)
        });
        if live && response.clicked() {
            *choice = Some(SaveChoice::Blocks(
                row.targets.clone(),
                (!own).then_some(keep),
            ));
        }
    }
}

/// The Waveforms section.
fn waveforms(ui: &mut Ui, policy: &SimulationSavePolicy, choice: &mut Option<SaveChoice>) {
    band(ui, "Waveforms", None);
    row(ui, "Precision", None, |ui| {
        let chosen = usize::from(policy.precision == SavedPrecision::Single);
        if let Some(picked) = choose(ui, "save.precision", &["Double", "Single"], chosen) {
            *choice = Some(SaveChoice::Precision(SavedPrecision::ALL[picked]));
        }
        hint(
            ui,
            match policy.precision {
                SavedPrecision::Double => "About sixteen significant digits",
                SavedPrecision::Single => "About seven significant digits, on half the disk",
            },
        );
    });
    row(ui, "Points kept", None, |ui| {
        let chosen = KeptPoints::ALL
            .iter()
            .position(|kept| *kept == policy.kept_points)
            .unwrap_or(0);
        let labels = KeptPoints::ALL.map(KeptPoints::label);
        let picked = ui.scope(|ui| choose(ui, "save.points", &labels, chosen));
        picked.response.on_hover_text(
            "Which of the points a transient solves its waveforms keep; other analyses keep \
             every point",
        );
        if let Some(picked) = picked.inner {
            *choice = Some(SaveChoice::KeptPoints(KeptPoints::ALL[picked]));
        }
    });
    match policy.kept_points {
        KeptPoints::EverySolved => {}
        KeptPoints::WithinTolerance => {
            tolerance_row(ui, policy, choice);
            refusal_under_row(ui, &["save.relative", "save.absolute"]);
        }
        KeptPoints::FixedInterval => {
            interval_row(ui, policy, choice);
            refusal_under_row(ui, &["save.interval"]);
        }
    }
    row(ui, "Plot while running", None, |ui| {
        if switch(ui, "Plot while running", policy.live_streaming_enabled) {
            *choice = Some(SaveChoice::PlotWhileRunning(!policy.live_streaming_enabled));
        }
        hint(ui, "Waveforms draw as the run solves them");
    });
    row(ui, "Keep partial results", None, |ui| {
        if switch(
            ui,
            "Keep partial results",
            policy.retain_failure_diagnostics,
        ) {
            *choice = Some(SaveChoice::KeepFailedWaveforms(
                !policy.retain_failure_diagnostics,
            ));
        }
        hint(
            ui,
            "When a run fails or is stopped, its waveforms so far are kept",
        );
    });
}

/// The Tolerance row, while a transient keeps its points within one: the
/// relative tolerance in percent and the absolute one. A figure that does
/// not read, or is not above zero, stays in its field, refused.
fn tolerance_row(ui: &mut Ui, policy: &SimulationSavePolicy, choice: &mut Option<SaveChoice>) {
    row(ui, "Tolerance", None, |ui| {
        let relative = trimmed_number(policy.relative_tolerance * 100.0);
        if let Some(typed) = typed_field(
            ui,
            "save.relative",
            "Relative tolerance in percent",
            &relative,
            52.0,
        ) {
            *choice = Some(match typed.trim_end_matches('%').trim().parse::<f64>() {
                Ok(percent) if above_zero(percent) => SaveChoice::Tolerance {
                    relative: percent / 100.0,
                    absolute: policy.absolute_tolerance,
                },
                Ok(_) => refused(ui, "save.relative", &typed, TOLERANCE_ABOVE_ZERO),
                Err(_) => refused(
                    ui,
                    "save.relative",
                    &typed,
                    "Type the relative tolerance as a percent, such as 0.1.",
                ),
            });
        }
        hint(ui, "% relative");
        let absolute = format_engineering_display_with(
            policy.absolute_tolerance,
            EngineeringPrecision::Adaptive,
        );
        if let Some(typed) = typed_field(ui, "save.absolute", "Absolute tolerance", &absolute, 52.0)
        {
            *choice = Some(match parse_typed_value(&typed.replace('\u{b5}', "u")) {
                Ok(absolute) if above_zero(absolute) => SaveChoice::Tolerance {
                    relative: policy.relative_tolerance,
                    absolute,
                },
                Ok(_) => refused(ui, "save.absolute", &typed, TOLERANCE_ABOVE_ZERO),
                Err(_) => refused(
                    ui,
                    "save.absolute",
                    &typed,
                    "Type the absolute tolerance as a number, such as 1u.",
                ),
            });
        }
        hint(ui, "absolute, in each signal\u{2019}s unit");
    });
}

/// The Interval row, while a transient keeps its points at a fixed one. A
/// figure that does not read, or is not above zero, stays in its field,
/// refused.
fn interval_row(ui: &mut Ui, policy: &SimulationSavePolicy, choice: &mut Option<SaveChoice>) {
    row(ui, "Interval", None, |ui| {
        let shown = policy
            .interval
            .map(|interval| {
                format_engineering_display_with(interval, EngineeringPrecision::Adaptive)
            })
            .unwrap_or_default();
        if let Some(typed) = typed_field(ui, "save.interval", "Interval in seconds", &shown, 72.0) {
            *choice = Some(
                match parse_typed_value(typed.trim_end_matches('s').trim()) {
                    Ok(interval) if above_zero(interval) => SaveChoice::Interval(interval),
                    Ok(_) => refused(
                        ui,
                        "save.interval",
                        &typed,
                        "The interval must be greater than zero.",
                    ),
                    Err(_) => refused(
                        ui,
                        "save.interval",
                        &typed,
                        "Type the interval in seconds, such as 1n.",
                    ),
                },
            );
        }
        hint(ui, "s");
    });
}

/// What a tolerance at or under zero is told.
const TOLERANCE_ABOVE_ZERO: &str = "Each tolerance must be greater than zero.";

/// Whether `value` is a figure above zero.
fn above_zero(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

/// Keep `typed` in the field `salt`, refused for `reason`, and the choice
/// that says so in the Console and the status bar.
fn refused(ui: &Ui, salt: &str, typed: &str, reason: &'static str) -> SaveChoice {
    refuse_field(ui.ctx(), salt, typed, reason);
    SaveChoice::UnreadableNumber(reason)
}

/// The width of the Storage section's two fields, one under the other: a
/// count of runs, and a cap's number with its unit menu after it.
const STORAGE_FIELD_WIDTH: f32 = 124.0;

/// The Storage section: what this project keeps of its runs. Each field
/// left empty follows Preferences, whose figure stands in it, faint.
fn storage(
    ui: &mut Ui,
    model: &crate::workbench::app_state::Model,
    choice: &mut Option<SaveChoice>,
) {
    band(ui, "Storage", None);
    let retained = &model.simulation.retained;
    let preferences = &model.preferences;
    row(ui, "Runs kept", None, |ui| {
        let shown = retained
            .retained_dataset_limit
            .map(|runs| runs.to_string())
            .unwrap_or_default();
        let inherited = preferences.runs_kept().to_string();
        let typed = edited_field(
            ui,
            "save.runs-kept",
            "Runs kept",
            &shown,
            Some(&inherited),
            STORAGE_FIELD_WIDTH,
        );
        if let Some(typed) = typed {
            let asked = runs_kept_choice(&typed);
            if let SaveChoice::UnreadableNumber(reason) = asked {
                refuse_field(ui.ctx(), "save.runs-kept", &typed, reason);
            }
            *choice = Some(asked);
        }
        // Said beside the field, as Disk per run says its refusal.
        let refusal = field_refusal(ui.ctx(), "save.runs-kept").map(|refused| refused.reason);
        described(
            ui,
            "Runs a test keeps before it drops the oldest. Left empty, it follows Preferences.",
            refusal.as_deref(),
        );
    });
    row(ui, "Disk per run", None, |ui| {
        const MIB: u64 = 1 << 20;
        let output = SizeField::new(
            egui::Id::new((TABLE_ID, "save.disk-per-run")),
            "Disk per run",
            retained.disk_per_run_bytes,
        )
        .may_be_empty(preferences.disk_per_run_cap(), "No cap")
        .range(MIB, u64::from(u32::MAX) * MIB)
        .show(ui, STORAGE_FIELD_WIDTH);
        match output.edit {
            Some(SizeEdit::Set(bytes)) => *choice = Some(SaveChoice::DiskPerRun(Some(bytes))),
            Some(SizeEdit::Cleared) => *choice = Some(SaveChoice::DiskPerRun(None)),
            None => {}
        }
        described(
            ui,
            "The most one run\u{2019}s saved outputs may take. Left empty, it follows \
             Preferences: no cap, or the cap set there.",
            output.refusal.as_deref(),
        );
    });
}

/// What typing `typed` in Runs kept asks for: the project's own count, or,
/// emptied, Preferences'.
pub(super) fn runs_kept_choice(typed: &str) -> SaveChoice {
    use rspice_simulation_contract::output_policy::RunRetention;
    if typed.is_empty() {
        return SaveChoice::RunsKept(None);
    }
    match typed.replace([',', '_'], "").parse::<usize>() {
        Ok(runs) if (1..=RunRetention::MOST_RUNS_KEPT).contains(&runs) => {
            SaveChoice::RunsKept(Some(runs))
        }
        _ => SaveChoice::UnreadableNumber(
            "Type the runs kept as a count from 1 to 10,000, such as 20.",
        ),
    }
}

/// What a Storage field says beside it, faint: that left empty it follows
/// Preferences. `whole`, the whole sentence, is its hover, as a row holds
/// one line. While the field refuses what it holds, `refusal` says why in
/// the error tone instead.
fn described(ui: &mut Ui, whole: &str, refusal: Option<&str>) {
    let c = Tokens::get(ui.ctx()).color;
    match refusal {
        Some(refusal) => {
            ui.add(
                egui::Label::new(egui::RichText::new(refusal).color(c.err).font(body_font()))
                    .truncate(),
            );
        }
        None => {
            ui.label(
                egui::RichText::new("Left empty, it follows Preferences")
                    .color(c.text_faint)
                    .font(body_font()),
            )
            .on_hover_text(whole);
        }
    }
}

/// `value` with no trailing zeros: `0.1`, `2`.
fn trimmed_number(value: f64) -> String {
    let text = format!("{value:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// The footer: Restore defaults at its left, as clear of the rule above it
/// and of the panel's edge below as a row's control is of its rules.
fn footer(ui: &mut Ui, choice: &mut Option<SaveChoice>) {
    let c = Tokens::get(ui.ctx()).color;
    egui::Frame::NONE
        .fill(c.bg_panel)
        .inner_margin(egui::Margin {
            left: LABEL_X as i8,
            right: LABEL_X as i8,
            top: CONTROL_GAP as i8,
            bottom: CONTROL_GAP as i8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().interact_size.y = CONTROL_HEIGHT;
            if Button::new("Restore defaults").show(ui).clicked() {
                *choice = Some(SaveChoice::RestoreDefaults);
            }
        });
}
