//! Compact application status with exact engineering context.

use std::sync::Arc;

use egui::{Align, Frame, Galley, Layout, Panel, Sense, Ui, Vec2};

use crate::simulation::status::EngineAvailability;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Problem, paint_problem_mark};
use crate::workbench::app_state::diagnostic_store::listing::DiagnosticCounts;
use crate::workbench::framework::host::{
    Host, StatusCell, StatusControl, StatusKey, StatusMark, StatusText, StatusZone,
};
use crate::workbench::framework::workbench_host::WorkbenchHost;

use super::super::layout::LayoutSpec;

const STATUS_PADDING_X: f32 = 9.0;
const STATUS_MARK_GAP: f32 = 5.0;
/// Room a cell that opens a menu keeps after its words: a gap and the
/// chevron a select draws.
const STATUS_CHEVRON_ROOM: f32 = 12.0;
pub const STATUS_FONT_SIZE: f32 = tokens::FS_1;

pub fn show(root: &mut Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    let t = Tokens::get(ctx);
    let visibility = status_visibility(ctx.content_rect().width());
    let shown = Panel::bottom("workbench.status_bar")
        .exact_size(layout.status_bar_height)
        .frame(Frame::new().fill(t.color.bg_panel))
        .show_separator_line(true)
        .show(root, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let bar_width = ui.available_width();
            let height = ui.available_height();
            let frame = app.status_frame(ctx);
            let workspace = app.workbench().workspace;
            let (leading, trailing) = status_zones(ui, app, &frame, workspace, visibility);
            // Every place's width, the leading zone's then the trailing
            // zone's, fitted to the bar by what each cell gives up.
            let mut widths = [0.0; ZONE_CELLS * 2];
            let mut gives = [Gives::Nothing; ZONE_CELLS * 2];
            for (place, shown) in leading.iter().chain(&trailing).enumerate() {
                if let Some(shown) = shown {
                    widths[place] = shown.width;
                    gives[place] = shown.gives(ui);
                }
            }
            fit_status_cells(&mut widths, &gives, bar_width);
            let leading_widths: [f32; ZONE_CELLS] = std::array::from_fn(|place| widths[place]);
            let trailing_widths: [f32; ZONE_CELLS] =
                std::array::from_fn(|place| widths[ZONE_CELLS + place]);
            let groups = status_group_allocation(
                leading_widths.iter().sum(),
                trailing_widths.iter().sum(),
                bar_width,
            );
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(groups.left, height),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let widths = fit_status_widths(leading_widths, groups.left);
                        // Rules go between items, so the last item on the left
                        // draws none: a rule there would face empty bar.
                        let last = widths.iter().rposition(|width| *width > 0.0);
                        for (order, cell) in leading.into_iter().enumerate() {
                            if let Some(cell) = cell
                                && widths[order] > 0.0
                            {
                                paint_status_cell(
                                    ui,
                                    app,
                                    &frame,
                                    cell,
                                    Some(order) != last,
                                    widths[order],
                                );
                            }
                        }
                    },
                );

                ui.add_space(groups.gap);

                ui.allocate_ui_with_layout(
                    Vec2::new(groups.right, height),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let widths = fit_status_widths(trailing_widths, groups.right);
                        // The right group lays out from the window edge, so
                        // each item's rule falls between it and the one to its
                        // right; the rightmost would draw on the edge itself.
                        let rightmost = widths.iter().position(|width| *width > 0.0);
                        for (order, cell) in trailing.into_iter().enumerate() {
                            if let Some(cell) = cell
                                && widths[order] > 0.0
                            {
                                paint_status_cell(
                                    ui,
                                    app,
                                    &frame,
                                    cell,
                                    Some(order) != rightmost,
                                    widths[order],
                                );
                            }
                        }
                    },
                );
            });
        });
    ctx.accesskit_node_builder(shown.response.id, |node| {
        node.set_role(egui::accesskit::Role::ContentInfo);
        node.set_label("Application status");
    });
}

/// The most cells one end of the bar holds.
const ZONE_CELLS: usize = 8;

/// A cell with something to show this frame: what it shows, its words laid
/// out once, to be measured and then painted.
struct ShownCell<'a, H: Host> {
    cell: &'static StatusCell<H>,
    text: StatusText<'a>,
    galley: Arc<Galley>,
    /// The width it asks for, its words whole.
    width: f32,
    /// The width it asks for without its detail, when it has one to give up.
    short_width: Option<f32>,
}

impl<'a, H: Host> ShownCell<'a, H> {
    fn measure(ui: &Ui, cell: &'static StatusCell<H>, text: StatusText<'a>) -> Self {
        let t = Tokens::get(ui.ctx());
        let galley = ui.painter().layout_no_wrap(
            text.text.to_string(),
            status_text_font(),
            t.color.text_dim,
        );
        let around = status_padding_x(ui) * 2.0
            + status_mark_width(text.mark)
            + if text.control == StatusControl::Menu {
                STATUS_CHEVRON_ROOM
            } else {
                0.0
            };
        let width = around + galley.size().x;
        let short_width = text.short.map(|chars| around + words_end(&galley, chars));
        Self {
            cell,
            text,
            galley,
            width,
            short_width,
        }
    }

    /// What the cell gives up on a bar too narrow for every cell.
    fn gives(&self, ui: &Ui) -> Gives {
        match (self.cell.key, self.text.mark) {
            (StatusKey::Prompt, mark) => {
                // Its mark and an ellipsis, which names it whole on hover.
                let least = self.width - self.galley.size().x + ellipsis(ui).size().x;
                if matches!(mark, StatusMark::Problem(_)) {
                    Gives::Problem { least }
                } else {
                    Gives::Information { least }
                }
            }
            _ => self
                .short_width
                .map_or(Gives::Nothing, |short| Gives::Detail { short }),
        }
    }
}

/// One end of the bar, by place.
type Zone<'a, H> = [Option<ShownCell<'a, H>>; ZONE_CELLS];

/// Offer each place to the cells the host lists for it, in their order: the
/// first that reports in `workspace`, fits the bar, and has something to say
/// takes it.
fn status_zones<'a, H: Host>(
    ui: &Ui,
    app: &mut H,
    frame: &'a H::StatusFrame,
    workspace: H::WorkspaceKey,
    visibility: StatusVisibility,
) -> (Zone<'a, H>, Zone<'a, H>) {
    let mut leading: Zone<'a, H> = Default::default();
    let mut trailing: Zone<'a, H> = Default::default();
    for cell in app.status_cells() {
        if !cell.workspace.is_none_or(|only| only == workspace) || !visibility.shows(cell.key) {
            continue;
        }
        let zone = match cell.zone {
            StatusZone::Leading => &mut leading,
            StatusZone::Trailing => &mut trailing,
        };
        if zone[cell.order].is_none() {
            zone[cell.order] =
                (cell.content)(app, frame).map(|text| ShownCell::measure(ui, cell, text));
        }
    }
    (leading, trailing)
}

/// How a status cell gives up room on a bar too narrow for every cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gives {
    /// Nothing: it keeps its width, and only a bar too narrow for the cells
    /// that never give way squeezes it with them.
    Nothing,
    /// The engine's place: first its detail, keeping `short` of its width,
    /// and then, once information has gone, the whole cell.
    Detail { short: f32 },
    /// Information: once the engine's detail has gone, the room the rest of
    /// the bar leaves it, and the whole cell once that is less than `least`.
    Information { least: f32 },
    /// A refusal or a failure: after everything else, the room the rest of
    /// the bar leaves it, and the whole cell once that is less than `least`.
    Problem { least: f32 },
}

/// The width each cell is drawn at on a bar `bar` wide, rewritten over the
/// width each asks for (`widths`) by what each gives up (`gives`). Cells give
/// way in a fixed order, rather than every cell shrinking: first the engine's
/// detail ("Desktop · 28 threads" becomes "Desktop"), then information, then
/// the engine's place, and last a refusal or a failure. Information, a
/// refusal and a failure shrink into the room left before they go. A cell
/// that goes is drawn at 0 and leaves its room to the others. Only the cells
/// that never give way can still overflow; the bar squeezes those.
pub fn fit_status_cells(widths: &mut [f32], gives: &[Gives], bar: f32) {
    const SLACK: f32 = 0.01;
    let asked = widths.to_vec();
    let mut room = bar;
    for (width, gives) in widths.iter_mut().zip(gives) {
        if *gives == Gives::Nothing {
            room -= *width;
        } else {
            *width = 0.0;
        }
    }
    // A refusal or a failure: as much as the bar has left, down to its least.
    for ((width, asked), gives) in widths.iter_mut().zip(&asked).zip(gives) {
        if let Gives::Problem { least } = *gives {
            let given = asked.min(room.max(0.0));
            if given + SLACK >= least {
                *width = given;
                room -= given;
            }
        }
    }
    // The engine's place, without its detail.
    for (width, gives) in widths.iter_mut().zip(gives) {
        if let Gives::Detail { short } = *gives
            && short <= room + SLACK
        {
            *width = short;
            room -= short;
        }
    }
    // Information: as much as is left, down to its least.
    for ((width, asked), gives) in widths.iter_mut().zip(&asked).zip(gives) {
        if let Gives::Information { least } = *gives {
            let given = asked.min(room.max(0.0));
            if given + SLACK >= least {
                *width = given;
                room -= given;
            }
        }
    }
    // The engine's detail, where there is room for it still.
    for ((width, asked), gives) in widths.iter_mut().zip(&asked).zip(gives) {
        if let Gives::Detail { short } = *gives
            && *width > 0.0
            && *asked - short <= room + SLACK
        {
            *width = *asked;
            room -= *asked - short;
        }
    }
}

/// Paint `shown` at `width`, and do what pressing it does.
fn paint_status_cell<H: Host>(
    ui: &mut egui::Ui,
    app: &mut H,
    frame: &H::StatusFrame,
    shown: ShownCell<'_, H>,
    rule_after: bool,
    width: f32,
) {
    let ShownCell {
        cell,
        text:
            StatusText {
                text,
                mark,
                control,
                hover,
                short,
            },
        galley,
        ..
    } = shown;
    let item = StatusItem {
        galley: &galley,
        text: &text,
        mark,
        short,
        menu: control == StatusControl::Menu,
    };
    let (response, whole) = match control {
        StatusControl::Label => status_item_sized(ui, &item, false, rule_after, width),
        StatusControl::Button | StatusControl::Menu => {
            status_item_sized(ui, &item, true, rule_after, width)
        }
        StatusControl::Guarded { enabled } => {
            ui.scope(|ui| {
                if !enabled {
                    ui.disable();
                }
                status_item_sized(ui, &item, true, rule_after, width)
            })
            .inner
        }
    };
    if cell.key == StatusKey::Prompt {
        // A refusal or a failure is heard as one, the way its mark reads.
        let label = match mark {
            StatusMark::Problem(problem) => problem.announce(&text),
            StatusMark::None | StatusMark::Live | StatusMark::Processor => text.to_string(),
        };
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Status);
            node.set_label(label);
            node.set_live(egui::accesskit::Live::Polite);
        });
    }
    // Words cut short are named whole under the pointer.
    let hover = hover.or_else(|| (!whole).then(|| text.clone()));
    let response = match hover {
        Some(hover) if control == (StatusControl::Guarded { enabled: false }) => {
            response.on_disabled_hover_text(hover)
        }
        Some(hover) => response.on_hover_text(hover),
        None => response,
    };
    if response.clicked()
        && let Some(activate) = cell.activate
    {
        activate(app, frame);
    }
    if control == StatusControl::Menu
        && let Some(menu) = cell.menu
    {
        menu(app, frame, ui, &response);
    }
}

/// The prompt the bar shows this frame, and the problem it reports, if any.
/// One that has gone is dropped here. Information that has not asks for the
/// frame that will drop it, because an idle window paints no frame of its
/// own; a refusal or a failure goes with the reader's next key or pointer
/// press, which paints one.
pub fn current_prompt(
    ctx: &egui::Context,
    slot: &mut Option<crate::workbench::state::StatusPrompt>,
) -> Option<(String, Option<Problem>)> {
    let prompt = slot.as_mut()?;
    let pressed = ctx.input(|input| {
        input.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key {
                    pressed: true,
                    repeat: false,
                    ..
                } | egui::Event::PointerButton { pressed: true, .. }
            )
        })
    });
    match prompt.stay(ctx.cumulative_pass_nr(), pressed) {
        Some(stay) => {
            if let crate::workbench::state::PromptStay::For(remaining) = stay {
                ctx.request_repaint_after(remaining);
            }
            Some((prompt.text.clone(), prompt.problem))
        }
        None => {
            *slot = None;
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusVisibility {
    pub coordinates: bool,
    pub selection: bool,
    pub platform: bool,
}

impl StatusVisibility {
    /// Whether the bar has room for what `key` reports: the dense metadata
    /// gives way on a narrow bar.
    fn shows(self, key: StatusKey) -> bool {
        match key {
            StatusKey::Context => self.coordinates,
            StatusKey::Selection => self.selection,
            StatusKey::Platform => self.platform,
            StatusKey::Prompt
            | StatusKey::Checks
            | StatusKey::Page
            | StatusKey::Zoom
            | StatusKey::Engine
            | StatusKey::Saving
            | StatusKey::ResultsWork
            | StatusKey::Importing
            | StatusKey::Dialect => true,
        }
    }
}

pub fn status_visibility(viewport_width: f32) -> StatusVisibility {
    let show_secondary = viewport_width > 900.0;
    StatusVisibility {
        coordinates: show_secondary,
        selection: show_secondary,
        platform: show_secondary,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatusGroupAllocation {
    pub left: f32,
    pub right: f32,
    pub gap: f32,
}

/// Reproduce the mockup's `justify-content: space-between` status composition.
/// Each group keeps its intrinsic content width while space is available. Only
/// genuine overflow compresses both groups, in proportion to their content.
pub fn status_group_allocation(
    left_desired: f32,
    right_desired: f32,
    available_width: f32,
) -> StatusGroupAllocation {
    let available_width = available_width.max(0.0);
    let left_desired = left_desired.max(0.0);
    let right_desired = right_desired.max(0.0);
    let desired = left_desired + right_desired;
    if desired <= available_width {
        return StatusGroupAllocation {
            left: left_desired,
            right: right_desired,
            gap: available_width - desired,
        };
    }
    if desired <= f32::EPSILON {
        return StatusGroupAllocation {
            left: 0.0,
            right: 0.0,
            gap: available_width,
        };
    }
    let scale = available_width / desired;
    let left = left_desired * scale;
    StatusGroupAllocation {
        left,
        right: available_width - left,
        gap: 0.0,
    }
}

/// What the checks segment states, from the same list the Problems page
/// lists and the tab badge counts, or nothing.
///
/// It counts the findings that stand against the design as it is. A finding
/// reported before the design was last edited is not one of them: the
/// Problems page shows it faint, and the next check states it again or
/// drops it.
///
/// With nothing open, any retained result describes the bootstrap placeholder
/// rather than the reader's work, and the coordinate segment already says no
/// project is loaded. Checks that have never run are not a finding either.
///
/// Three surfaces used to derive this independently — the status bar from
/// `dialogs.drc_results` or the netlist summary depending on which workspace
/// was open, the badge from the page, the page from four producers — and they
/// disagreed routinely. There is one list now, so there is one answer, and
/// the bar reads it once per pass for both the text and the mark.
pub fn check_summary(counts: DiagnosticCounts) -> Option<String> {
    let standing = DiagnosticCounts { stale: 0, ..counts };
    if standing == DiagnosticCounts::default() {
        return None;
    }
    let mut label = format!(
        "Problems · {}",
        crate::ui::accessibility::finding_counts_and_info(
            counts.errors,
            counts.warnings,
            counts.notes()
        )
    );
    // Findings whose inputs cannot be read are not out of date — nothing is
    // known to have moved — and saying so would send the reader to re-run
    // checks that cannot run.
    use std::fmt::Write as _;
    if counts.unavailable > 0 {
        let _ = write!(label, " · {} unavailable", counts.unavailable);
    }
    Some(label)
}

/// The mark in front of the checks segment: a failure while anything errors,
/// a warning while anything warns or cannot be evaluated, and
/// nothing otherwise, the way a compiler's problem count reads. A note or a
/// hint is counted among the advisories but raises no mark.
pub fn check_problem(counts: DiagnosticCounts) -> Option<Problem> {
    if counts.errors > 0 {
        Some(Problem::Failure)
    } else if counts.warnings > 0 || counts.unavailable > 0 {
        Some(Problem::Warning)
    } else {
        None
    }
}

/// The mark in front of the engine segment: a failure when the engine cannot
/// run, the one live dot while a run is in progress, and nothing otherwise.
pub fn engine_status_mark(availability: &EngineAvailability, run_in_progress: bool) -> StatusMark {
    if availability.failure_reason().is_some() {
        StatusMark::Problem(Problem::Failure)
    } else if run_in_progress {
        StatusMark::Live
    } else {
        StatusMark::None
    }
}

fn status_padding_x(ui: &egui::Ui) -> f32 {
    if ui.ctx().content_rect().width() <= 820.0 {
        7.0
    } else {
        STATUS_PADDING_X
    }
}

fn status_mark_size(mark: StatusMark) -> f32 {
    match mark {
        StatusMark::None => 0.0,
        // The kit's own, so the bar's refusal is the mark the panel above it
        // sets. Only the gap differs: `STATUS_MARK_GAP` is tighter than the
        // kit's, because the bar is one 22 pt strip rather than a row of body
        // text.
        StatusMark::Problem(_) => crate::ui::widgets::PROBLEM_MARK_SIDE,
        StatusMark::Live => 6.0,
        StatusMark::Processor => 16.0,
    }
}

/// What `mark` takes in front of a cell's words, its gap after it included.
fn status_mark_width(mark: StatusMark) -> f32 {
    if matches!(mark, StatusMark::None) {
        0.0
    } else {
        status_mark_size(mark) + STATUS_MARK_GAP
    }
}

pub fn status_text_font() -> egui::FontId {
    theme::mono(STATUS_FONT_SIZE, FontWeight::Regular)
}

/// Where the first `chars` characters of `galley` end.
fn words_end(galley: &Galley, chars: usize) -> f32 {
    galley
        .pos_from_cursor(egui::text::CCursor::new(chars))
        .min
        .x
}

/// How much of `galley` fits in `room`: where the last character that fits
/// whole ends.
fn words_within(galley: &Galley, room: f32) -> f32 {
    galley.rows.first().map_or(0.0, |row| {
        row.glyphs
            .iter()
            .map(|glyph| row.pos.x + glyph.pos.x + glyph.advance_width)
            .take_while(|end| *end <= room)
            .last()
            .unwrap_or(0.0)
    })
}

/// The ellipsis that ends words cut short.
fn ellipsis(ui: &egui::Ui) -> Arc<Galley> {
    ui.painter().layout_no_wrap(
        "\u{2026}".to_owned(),
        status_text_font(),
        Tokens::get(ui.ctx()).color.text_dim,
    )
}

fn fit_status_widths<const N: usize>(desired: [f32; N], available: f32) -> [f32; N] {
    let total = desired.iter().sum::<f32>();
    if total <= available || total <= f32::EPSILON {
        return desired;
    }
    let scale = (available / total).clamp(0.0, 1.0);
    desired.map(|width| width * scale)
}

/// What a cell paints: its words as laid out, the words themselves, its
/// mark, the characters it keeps without its detail, and whether it opens a
/// menu.
struct StatusItem<'a> {
    galley: &'a Arc<Galley>,
    text: &'a str,
    mark: StatusMark,
    short: Option<usize>,
    menu: bool,
}

/// Paint `item` `width` wide. Returns its response, and whether its words
/// showed whole.
fn status_item_sized(
    ui: &mut egui::Ui,
    item: &StatusItem<'_>,
    interactive: bool,
    rule_after: bool,
    width: f32,
) -> (egui::Response, bool) {
    let t = Tokens::get(ui.ctx());
    let padding_x = status_padding_x(ui);
    let mark_size = status_mark_size(item.mark);
    let mark_width = status_mark_width(item.mark);
    let chevron = if item.menu { STATUS_CHEVRON_ROOM } else { 0.0 };
    let width = width.min(ui.available_width().max(0.0));
    let room = (width - padding_x * 2.0 - mark_width - chevron).max(0.0);
    let whole = item.galley.size().x;
    // The words as the room takes them: whole, without their detail, or
    // cut short before an ellipsis. Each is the one layout, cut.
    let (shown, cut) = if whole <= room + 0.5 {
        (whole, None)
    } else if let Some(short) = item
        .short
        .map(|chars| words_end(item.galley, chars))
        .filter(|short| *short <= room + 0.5)
    {
        (short, None)
    } else {
        let ellipsis = ellipsis(ui);
        (
            words_within(item.galley, room - ellipsis.size().x),
            Some(ellipsis),
        )
    };
    let sense = if interactive {
        Sense::click()
    } else {
        Sense::hover().difference(Sense::focusable_noninteractive())
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, ui.available_height()), sense);
    // A screen reader cannot see the mark, so it hears the severity first.
    let announced = match item.mark {
        StatusMark::Problem(problem) => problem.announce(item.text),
        StatusMark::None | StatusMark::Live | StatusMark::Processor => item.text.to_owned(),
    };
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            if interactive {
                egui::WidgetType::Button
            } else {
                egui::WidgetType::Label
            },
            ui.is_enabled(),
            &announced,
        )
    });

    if interactive && response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }
    if rule_after {
        ui.painter().vline(
            rect.right(),
            rect.y_range(),
            egui::Stroke::new(1.0, t.color.border),
        );
    }

    // A cell after the first starts between pixels, where its mark smears
    // across one more column and its words round on their own, closing the
    // gap between them by a pixel or two. Snapped, every cell sets its mark
    // and words apart as the first one does.
    let mut text_x = {
        use egui::emath::GuiRounding;
        (rect.left() + padding_x).round_to_pixels(ui.pixels_per_point())
    };
    if !matches!(item.mark, StatusMark::None) {
        let mark_rect = egui::Rect::from_center_size(
            egui::pos2(text_x + mark_size * 0.5, rect.center().y),
            Vec2::splat(mark_size),
        );
        match item.mark {
            StatusMark::Problem(problem) => {
                paint_problem_mark(ui.painter(), mark_rect, problem);
            }
            StatusMark::Live => {
                ui.painter()
                    .circle_filled(mark_rect.center(), 3.0, t.color.accent);
            }
            StatusMark::Processor => paint_processor(ui.painter(), mark_rect, t.color.text_dim),
            StatusMark::None => {}
        }
        text_x += mark_width;
    }
    let text_y = rect.center().y - item.galley.size().y * 0.5;
    let words =
        egui::Rect::from_min_max(rect.left_top(), egui::pos2(text_x + shown, rect.bottom()))
            .intersect(rect);
    ui.painter().with_clip_rect(words).galley(
        egui::pos2(text_x, text_y),
        item.galley.clone(),
        t.color.text_dim,
    );
    let mut end = text_x + shown;
    if let Some(ellipsis) = &cut {
        ui.painter().with_clip_rect(rect).galley(
            egui::pos2(end, text_y),
            ellipsis.clone(),
            t.color.text_dim,
        );
        end += ellipsis.size().x;
    }
    if item.menu {
        crate::ui::widgets::paint_select_chevron(
            ui.painter(),
            egui::pos2(end + STATUS_CHEVRON_ROOM - 3.5, rect.center().y),
            t.color.text_dim,
        );
    }
    if interactive {
        theme::paint_focus_ring(ui, &response, rect);
    }
    (response, cut.is_none() && shown >= whole - 0.5)
}

fn paint_processor(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let body = rect.shrink(3.0);
    painter.rect_stroke(
        body,
        1.0,
        egui::Stroke::new(1.0, color),
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        body.shrink(2.0),
        0.0,
        egui::Stroke::new(1.0, color),
        egui::StrokeKind::Inside,
    );
    for offset in [4.0, 7.0, 10.0] {
        painter.hline(
            egui::Rangef::new(rect.left(), body.left()),
            rect.top() + offset,
            egui::Stroke::new(1.0, color),
        );
        painter.hline(
            egui::Rangef::new(body.right(), rect.right()),
            rect.top() + offset,
            egui::Stroke::new(1.0, color),
        );
    }
}
