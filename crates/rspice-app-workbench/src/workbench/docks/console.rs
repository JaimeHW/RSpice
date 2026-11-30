//! Unified console, problems, measurements, and task history.

pub mod log_anchor;
pub mod problems;
mod references;
pub mod transcript;

use problems::{ProblemCount, active_problem_count, problems};

use egui::{Align, Layout, ScrollArea, Sense, Ui, Vec2};

use crate::diagnostics::LogSeverity;
use crate::simulation::status::simulation_progress_percent;
use crate::state::SimulationState;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Problem, paint_problem_mark};
use crate::workbench::framework::workbench_host::{ConsoleHost, WorkbenchHost};
use rspice_results::specification::SpecificationComparison;
use rspice_results::verification::{
    CellStatus, Sheet, difference_text, format_bound, format_value, limit_text,
};

use super::super::layout::LayoutSpec;
use super::super::state::{ConsoleChannel, ConsolePage};
use crate::ui::panels::WorkbenchIcon;
use crate::workbench::framework::command_registry::ids;

pub const CONSOLE_HEADER_HEIGHT: f32 = 31.0;
const CONSOLE_TOUCH_HEADER_HEIGHT: f32 = 44.0;
/// The open page's mark along the foot of its tab, over the strip's rule.
const CONSOLE_TAB_UNDERLINE: f32 = 2.0;
/// A tab's state glyph after its name, at the size of a toolbar icon, and
/// the gap before it.
const CONSOLE_TAB_GLYPH: f32 = 14.0;
const CONSOLE_TAB_GLYPH_GAP: f32 = 6.0;
const CONSOLE_ACTION_SIZE: f32 = 27.0;
const CONSOLE_ACTION_MARGIN_RIGHT: f32 = 3.0;
pub const CONSOLE_BODY_PADDING_TOP: f32 = 7.0;
pub const CONSOLE_BODY_PADDING_BOTTOM: f32 = 7.0;
/// Where a page's text stands from the dock's sides. A table's bands and
/// row fills run edge to edge; only what is written in them is inset.
pub const CONSOLE_BODY_PADDING_X: f32 = 10.0;
pub const CONSOLE_ROW_MIN_HEIGHT: f32 = 16.0;
/// A table's header band: one line, like every row under it, with a little
/// air so the headings read as headings.
const CONSOLE_TABLE_HEADER_HEIGHT: f32 = CONSOLE_ROW_MIN_HEIGHT + 4.0;
pub const CONSOLE_COLUMN_GAP: f32 = 9.0;
/// How far a table cell's text stands inside the cell, and how far the cell
/// runs past its widest text. Two of them are the gutter between one
/// column's widest text and the next column's, the same between every pair.
pub const CONSOLE_CELL_INSET: f32 = 6.0;
/// Side of a row's leading problem mark, and the gutter every row reserves for
/// it so a marked row's columns line up with an unmarked row's. Both read from
/// the kit, so a console row's mark is the mark every other panel sets.
use crate::ui::widgets::{
    PROBLEM_MARK_ADVANCE as CONSOLE_MARK_GUTTER, PROBLEM_MARK_SIDE as CONSOLE_MARK_SIDE,
};
const CONSOLE_FONT_SIZE: f32 = tokens::FS_1;

pub fn show(ui: &mut Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    transcript::collect_save(ui.ctx(), app.session_mut());
    references::settle(app);
    ui.spacing_mut().item_spacing.y = 0.0;
    header(ui, app, layout);
    if !layout.show_console_body {
        return;
    }
    let page = shown_page(app);
    let body_rect = ui.available_rect_before_wrap();
    ui.painter()
        .rect_filled(body_rect, 0.0, Tokens::get(ui.ctx()).color.bg_inset);
    // The page runs from side to side and down to the dock's foot: a
    // table's header band and row fills meet the dock's edges, its last row
    // cut by the foot as a scrolled list's is, and the plot's well meets
    // them too. Each page insets its own text by `CONSOLE_BODY_PADDING_X`
    // (see `padded`), and prose keeps the foot's inset as well (see
    // `prose`). The top is inset here for every page alike, under the band
    // a page's toolbar covers it with.
    let content_rect = egui::Rect::from_min_max(
        egui::pos2(body_rect.left(), body_rect.top() + CONSOLE_BODY_PADDING_TOP),
        body_rect.right_bottom(),
    );
    let body = ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(content_rect)
            .layout(Layout::top_down(Align::Min)),
        |ui| match page {
            ConsolePage::Plot => {
                let run_plan = app.availability(ids::RUN_SIMULATION);
                app.session_mut().plot_page(ui, run_plan);
            }
            ConsolePage::Console => {
                // The command decides what Clear may clear and does the
                // clearing; the toolbar only offers it.
                let clear = clear_is_offered(layout, app.workbench().console_view.channel)
                    .then(|| console_clear_action(app.is_enabled(ids::CLEAR_CONSOLE)));
                if toolbar(ui, |ui| {
                    console_toolbar(ui, app.session_mut(), layout, clear)
                }) {
                    app.execute(ids::CLEAR_CONSOLE);
                }
                // The transcript is prose, and keeps the inset on every side.
                ui.add_space(CONSOLE_BODY_PADDING_TOP);
                if prose_fits(ui) {
                    prose(ui, |ui| transcript::console(ui, app.session_mut()));
                }
            }
            ConsolePage::Problems => {
                // A waiver changes what refuses a run, as the rule deck does,
                // so a run prepared or checked before it is not authorized
                // after it.
                if problems(ui, app.session_mut()) {
                    app.simulation_input_changed();
                }
            }
            ConsolePage::Measurements => measurements(ui, app),
            ConsolePage::Cursors => app.session_mut().cursors_page(ui),
            ConsolePage::Calculator => app.session_mut().calculator_page(ui),
            ConsolePage::TaskLog => task_log(ui, app),
            ConsolePage::References => references::references(ui, app),
        },
    );
    // The page's region is the whole of what it owns, whatever it drew in
    // it: a screen reader, and a test, reads where the page stands.
    ui.ctx().accesskit_node_builder(body.response.id, |node| {
        node.set_role(egui::accesskit::Role::TabPanel);
        node.set_label(page.label());
        node.set_bounds(egui::accesskit::Rect {
            x0: content_rect.min.x.into(),
            y0: content_rect.min.y.into(),
            x1: content_rect.max.x.into(),
            y1: content_rect.max.y.into(),
        });
    });
}

/// The page the dock shows: the one chosen, unless it is a page the dock
/// does not offer now (Plot away from the pages that plot in the dock, or
/// with nothing to plot; Cursors with no sheet that has them), when it is
/// the console's.
fn shown_page(app: &impl WorkbenchHost) -> ConsolePage {
    match app.workbench().console_page {
        ConsolePage::Plot if !plot_offered(app) => ConsolePage::Console,
        ConsolePage::Cursors if !app.session().offers_cursors() => ConsolePage::Console,
        ConsolePage::Calculator if !app.session().offers_calculator() => ConsolePage::Console,
        page => page,
    }
}

/// Whether the dock offers its Plot page now.
pub fn plot_offered(app: &impl WorkbenchHost) -> bool {
    app.workbench().offers_plot_page(
        app.platform().project_lifecycle.is_open(),
        app.model()
            .simulation
            .retained
            .has_retained_result_dataset(),
    )
}

/// The tab strip's height: a touch target under a finger.
pub fn strip_height(ctx: &egui::Context) -> f32 {
    if Tokens::get(ctx).metrics.ctl_h >= 44.0 {
        CONSOLE_TOUCH_HEADER_HEIGHT
    } else {
        CONSOLE_HEADER_HEIGHT
    }
}

fn header(ui: &mut Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let t = Tokens::get(ui.ctx());
    let problems = active_problem_count(app.session(), ui.ctx().cumulative_pass_nr());
    let touch_targets = Tokens::get(ui.ctx()).metrics.ctl_h >= 44.0;
    let header_height = strip_height(ui.ctx());
    let open = layout.show_console_body;
    // The strip's last row of pixels, inside the strip: centred on its
    // bottom edge, half the line fell on the body, whose fill then painted
    // over it, and the strip had no visible rule at all. Painted before the
    // tabs, so the open page's underline lies over it rather than under it.
    if open {
        let strip = egui::Rect::from_min_size(
            ui.cursor().min,
            Vec2::new(ui.available_width(), header_height),
        );
        ui.painter().hline(
            strip.x_range(),
            strip.bottom() - 0.5,
            egui::Stroke::new(1.0, t.color.border),
        );
    }
    // The strip holds the pages and what acts on the dock itself. A page's
    // own controls are on the band under it, so moving between the pages
    // never moves the tabs.
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), header_height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let action_width = console_trailing_actions_width(layout, touch_targets);
            egui::ScrollArea::horizontal()
                .id_salt("workbench.console.tabs.scroll")
                .max_width((ui.available_width() - action_width).max(header_height))
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    console_tabs(ui, app, problems, header_height, open);
                });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let control_size = if touch_targets {
                    CONSOLE_TOUCH_HEADER_HEIGHT
                } else {
                    CONSOLE_ACTION_SIZE
                };
                ui.add_space(CONSOLE_ACTION_MARGIN_RIGHT);
                // The chevron points the way the dock will go.
                let (icon, label) = if open {
                    (WorkbenchIcon::ChevronDown, "Collapse console")
                } else {
                    (WorkbenchIcon::ChevronUp, "Expand console")
                };
                if console_action(ui, "toggle", icon, label, false, control_size).clicked() {
                    if open {
                        app.workbench_mut().console_maximized = false;
                    }
                    app.execute(ids::TOGGLE_CONSOLE);
                }
                if !layout.compact_shell && !touch_targets {
                    ui.add_space(CONSOLE_ACTION_MARGIN_RIGHT);
                    if console_action(
                        ui,
                        "maximize",
                        WorkbenchIcon::Focus,
                        if app.workbench().console_maximized {
                            "Restore console"
                        } else {
                            "Maximize console"
                        },
                        app.workbench().console_maximized,
                        control_size,
                    )
                    .clicked()
                    {
                        app.execute(ids::TOGGLE_CONSOLE_MAXIMIZED);
                    }
                }
            });
        },
    );
}

/// The Console page's toolbar: the log's filters, and `clear` at the far end
/// where the page offers it. Returns whether Clear was pressed.
///
/// The controls wrap on a compact shell, which has no room for them on one
/// line and offers no Clear.
fn console_toolbar(
    ui: &mut Ui,
    state: &mut impl ConsoleHost,
    layout: LayoutSpec,
    clear: Option<ConsoleClearAction>,
) -> bool {
    if layout.compact_shell {
        ui.horizontal_wrapped(|ui| transcript::toolbar(ui, state));
        return false;
    }
    ui.horizontal(|ui| {
        // Clear is set first, from the right, so the find field knows the
        // room it leaves. The filters are clipped to that room, so a narrow
        // dock cuts the find field short rather than painting it under Clear.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let cleared = clear.is_some_and(|clear| {
                crate::ui::widgets::Button::new("Clear")
                    .enabled(clear.enabled)
                    .accessible_label(clear.label)
                    .show(ui)
                    .on_hover_text(clear.label)
                    .on_disabled_hover_text(clear.label)
                    .clicked()
            });
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                // Clipped across only: the row is as tall as an egui control,
                // a point shorter than the chips, which lost their foot to a
                // clip on both axes.
                let clip = ui.clip_rect();
                ui.set_clip_rect(egui::Rect::from_x_y_ranges(
                    ui.max_rect().x_range().intersection(clip.x_range()),
                    clip.y_range(),
                ));
                transcript::toolbar(ui, state);
            });
            cleared
        })
        .inner
    })
    .inner
}

/// Whether the Console page offers Clear. A run's log is a record, so it has
/// no Clear at all, and a compact shell has no room for it.
pub fn clear_is_offered(layout: LayoutSpec, channel: ConsoleChannel) -> bool {
    !(layout.compact_shell || matches!(channel, ConsoleChannel::Run(_)))
}

pub fn console_trailing_actions_width(layout: LayoutSpec, touch_targets: bool) -> f32 {
    let control_size = if touch_targets {
        CONSOLE_TOUCH_HEADER_HEIGHT
    } else {
        CONSOLE_ACTION_SIZE
    };
    let actions = 1 + usize::from(!layout.compact_shell && !touch_targets);
    actions as f32 * (control_size + CONSOLE_ACTION_MARGIN_RIGHT)
}

/// The page tabs. `open` says whether the dock shows a page under them: a
/// collapsed dock marks no tab as the one open, and a press on any tab opens
/// the dock on that page.
pub fn console_tabs(
    ui: &mut Ui,
    app: &mut impl WorkbenchHost,
    problems: ProblemCount,
    height: f32,
    open: bool,
) {
    let mut requested = None;
    let mut expand = false;
    let mut focus = None;
    // The Plot tab leads while there is a result to plot on a page that plots
    // in the dock; the References tab stands for a list, and goes when the
    // list does; the Cursors tab stands beside Measurements while a sheet
    // with cursors is shown.
    let plot = plot_offered(app);
    let plot_status = if plot {
        app.session_mut().plot_status()
    } else {
        None
    };
    let cursors = app.session().offers_cursors();
    let calculator = app.session().offers_calculator();
    let pages = plot
        .then_some(ConsolePage::Plot)
        .into_iter()
        .chain(ConsolePage::ALL.into_iter().flat_map(|page| {
            let measured = page == ConsolePage::Measurements;
            std::iter::once(page)
                .chain((measured && cursors).then_some(ConsolePage::Cursors))
                .chain((measured && calculator).then_some(ConsolePage::Calculator))
        }))
        .chain(
            app.workbench()
                .source_references
                .is_some()
                .then_some(ConsolePage::References),
        )
        .collect::<Vec<_>>();
    let mut ids = Vec::with_capacity(pages.len());
    // A row of the tabs' own height. `horizontal` starts a row at the control
    // height and centres in that, which set a tab taller than a control below
    // the strip's foot, over the page under it.
    ui.spacing_mut().interact_size.y = height;
    let tabs = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        for (index, page) in pages.iter().copied().enumerate() {
            let count = match page {
                ConsolePage::Problems => problems.total(),
                ConsolePage::Measurements => app
                    .session()
                    .measurements_count()
                    .unwrap_or_else(|| active_measurement_count(&app.model().simulation)),
                ConsolePage::TaskLog => app.model().simulation.retained.runs.len(),
                ConsolePage::Plot
                | ConsolePage::Console
                | ConsolePage::Cursors
                | ConsolePage::Calculator => 0,
                ConsolePage::References => app
                    .workbench()
                    .source_references
                    .as_ref()
                    .map_or(0, |list| list.rows.len()),
            };
            // The badge has room for one number. Which severities that number
            // is made of is said in the tab's name and under the pointer, so
            // the strip can never imply that twelve advisories are twelve
            // errors. The Plot tab's mark says the plotted result's state the
            // same way: its whole sentence is under the pointer.
            let status = plot_status.as_ref().filter(|_| page == ConsolePage::Plot);
            let breakdown = match page {
                ConsolePage::Problems if count > 0 => Some(problems.announcement()),
                ConsolePage::Plot => status.map(rspice_results_ui::operational::sentence),
                _ => None,
            };
            let current = shown_page(app) == page;
            let response = console_tab(
                ui,
                page,
                TabState {
                    current,
                    open,
                    count,
                    status,
                },
                breakdown,
                height,
            );
            ids.push(response.id);
            // A pointer press opens a page without taking keyboard focus, so
            // the focus ring appears only for a reader who is using the keys.
            if response.clicked() {
                requested = Some(page);
                expand = !open;
            }
            if response.has_focus() {
                let key = ui.input_mut(|input| {
                    if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) {
                        Some(-1_i32)
                    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) {
                        Some(1_i32)
                    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Home) {
                        Some(i32::MIN)
                    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::End) {
                        Some(i32::MAX)
                    } else {
                        None
                    }
                });
                focus = key.map(|direction| {
                    if direction == i32::MIN {
                        0
                    } else if direction == i32::MAX {
                        pages.len() - 1
                    } else {
                        (index as i32 + direction).rem_euclid(pages.len() as i32) as usize
                    }
                });
            }
        }
    });
    ui.ctx().accesskit_node_builder(tabs.response.id, |node| {
        node.set_role(egui::accesskit::Role::TabList);
        node.set_label("Console pages");
    });
    if let Some(index) = focus {
        requested = Some(pages[index]);
        ui.memory_mut(|memory| memory.request_focus(ids[index]));
    }
    if let Some(page) = requested {
        app.workbench_mut().choose_dock_page(page, plot);
    }
    if expand {
        app.workbench_mut().open_console();
    }
}

/// What a tab shows of the page it names.
#[derive(Debug, Clone, Copy)]
struct TabState<'a> {
    /// The dock's current page: the one it shows, or will show when opened.
    current: bool,
    /// Whether the dock shows a page at all.
    open: bool,
    /// The page's badge; zero shows none.
    count: usize,
    /// The state of what the page shows, as a glyph after its name: the
    /// plotted result's, when it is not complete.
    status: Option<&'a rspice_results_ui::operational::ResultOperationalStatus>,
}

fn console_tab(
    ui: &mut Ui,
    page: ConsolePage,
    state: TabState<'_>,
    breakdown: Option<String>,
    height: f32,
) -> egui::Response {
    let TabState {
        current,
        open,
        count,
        status,
    } = state;
    // Only a page the dock is showing is marked as the open one. The current
    // page's tab stays the strip's keyboard stop while the dock is collapsed.
    let selected = current && open;
    let t = Tokens::get(ui.ctx());
    let font = theme::sans(CONSOLE_FONT_SIZE, FontWeight::Regular);
    let galley = ui
        .painter()
        .layout_no_wrap(page.label().to_owned(), font, t.color.text_dim);
    let count_width = if count > 0 {
        let digits = count.to_string().len() as f32;
        (digits * 6.5 + 8.0).max(15.0) + 4.0
    } else {
        0.0
    };
    let status_width = if status.is_some() {
        CONSOLE_TAB_GLYPH + CONSOLE_TAB_GLYPH_GAP
    } else {
        0.0
    };
    let width = 20.0 + galley.size().x + count_width + status_width;
    let mut sense = Sense::click();
    if !current {
        sense = sense.difference(Sense::focusable_noninteractive());
    }
    let (rect, response) = strip_control(ui, page.label(), Vec2::new(width, height), sense);
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            page.label(),
        )
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Tab);
        node.set_selected(selected);
        match breakdown.as_deref() {
            Some(breakdown) => node.set_label(format!("{}, {breakdown}", page.label())),
            None if count > 0 => node.set_label(format!("{}, {count}", page.label())),
            None => {}
        }
    });
    if response.hovered() {
        // The tab runs the strip's full height; its fill stops short of the
        // strip's rule.
        let fill = if open {
            rect.with_max_y(rect.bottom() - 1.0)
        } else {
            rect
        };
        ui.painter().rect_filled(fill, 0.0, t.color.bg_hover);
    }
    let text_color = if selected {
        t.color.text
    } else {
        t.color.text_dim
    };
    let name_right = rect.left() + 10.0 + galley.size().x;
    ui.painter().galley(
        egui::pos2(rect.left() + 10.0, rect.center().y - galley.size().y * 0.5),
        galley,
        text_color,
    );
    if let Some(status) = status {
        let glyph = egui::Rect::from_min_size(
            egui::pos2(
                name_right + CONSOLE_TAB_GLYPH_GAP,
                rect.center().y - CONSOLE_TAB_GLYPH * 0.5,
            ),
            Vec2::splat(CONSOLE_TAB_GLYPH),
        );
        rspice_results_ui::operational::paint_status_glyph(ui, glyph, status);
    }
    if count > 0 {
        let digits = count.to_string();
        let badge_width = (digits.len() as f32 * 6.5 + 8.0).max(15.0);
        let badge = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 10.0 - badge_width * 0.5, rect.center().y),
            Vec2::new(badge_width, 15.0),
        );
        // A count is a number, not a verdict: every tab's pill is neutral.
        ui.painter().rect_filled(badge, 7.0, t.color.bg_active);
        ui.painter().text(
            badge.center(),
            egui::Align2::CENTER_CENTER,
            digits,
            theme::mono(CONSOLE_FONT_SIZE, FontWeight::Medium),
            t.color.text_dim,
        );
    }
    if selected {
        // Edge to edge of the tab, as its hover fill is, and down on the
        // strip's rule, joining the tab to the page under it.
        ui.painter().rect_filled(
            rect.with_min_y(rect.bottom() - CONSOLE_TAB_UNDERLINE),
            0.0,
            t.color.accent,
        );
    }
    theme::paint_focus_ring(ui, &response, rect);
    match breakdown {
        Some(breakdown) => response.on_hover_text(breakdown),
        None => response,
    }
}

/// Lay out one of the strip's controls under an id of its own.
///
/// An automatic id counts what the frame laid out before it, and that count
/// changes the frame a run finishes. A press on a tab in that frame was
/// released on a control with another id, and the click was dropped.
fn strip_control(ui: &mut Ui, key: &str, size: Vec2, sense: Sense) -> (egui::Rect, egui::Response) {
    let (_, slot) = ui.allocate_space(size);
    let rect = ui.layout().align_size_within_rect(size, slot);
    let id = ui.id().with(("workbench.console.strip", key));
    (rect, ui.interact(rect, id, sense))
}

fn console_action(
    ui: &mut Ui,
    key: &str,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    size: f32,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = strip_control(ui, key, Vec2::splat(size), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label)
    });
    if selected {
        ui.painter().rect_filled(rect, t.radius, t.color.accent_dim);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
    }
    let icon_rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(16.0));
    let icon_color = if ui.is_enabled() {
        t.color.text_dim
    } else {
        t.color.text_faint
    };
    icon.paint(ui.painter(), icon_rect, icon_color);
    theme::paint_focus_ring(ui, &response, rect);
    response.on_hover_text(label)
}

pub fn active_measurement_count(simulation: &SimulationState) -> usize {
    simulation.active_run().map_or(0, |run| {
        run.analyses
            .iter()
            .map(|analysis| analysis.measurements.len())
            .sum()
    })
}

/// Join the columns a painted console row shows into the one string a screen
/// reader announces, skipping the columns a continuation row leaves blank.
fn row_announcement(columns: &[&str]) -> String {
    columns
        .iter()
        .filter(|column| !column.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// [`row_announcement`], with the severity a row's mark shows said first,
/// because a screen reader cannot see the mark.
fn announced_row(problem: Option<Problem>, columns: &[&str]) -> String {
    let label = row_announcement(columns);
    match problem {
        Some(problem) => problem.announce(&label),
        None => label,
    }
}

/// Paint a row's leading problem mark into the gutter every row reserves, so
/// marked and unmarked rows keep their columns aligned. A row with no problem
/// leaves the gutter empty.
fn paint_row_mark(ui: &Ui, left: f32, top: f32, problem: Option<Problem>) {
    if let Some(problem) = problem {
        paint_problem_mark(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(
                    left + CONSOLE_MARK_SIDE * 0.5,
                    top + CONSOLE_ROW_MIN_HEIGHT * 0.5,
                ),
                Vec2::splat(CONSOLE_MARK_SIDE),
            ),
            problem,
        );
    }
}

fn measurements(ui: &mut Ui, app: &mut impl WorkbenchHost) {
    if app.session_mut().measurements_page(ui) {
        return;
    }
    let rows = active_measurement_rows(app);
    let run_label = app
        .model()
        .simulation
        .active_run()
        .map(|run| run.label.clone());
    let add_measurement = toolbar(ui, |ui| {
        ui.horizontal(|ui| {
            if let Some(label) = run_label.as_deref() {
                ui.label(
                    egui::RichText::new(label)
                        .font(theme::mono(CONSOLE_FONT_SIZE, FontWeight::Regular))
                        .color(Tokens::get(ui.ctx()).color.text_dim),
                );
            } else {
                muted(ui, "No retained result selected");
            }
            // The kit's button, at the kit's control height, so this toolbar
            // is as tall as the Problems page's and the table under it starts
            // where that page's does.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                crate::ui::widgets::Button::new("+ Add measurement…")
                    .enabled(app.model().simulation.active_analysis().is_some())
                    .show(ui)
                    .on_disabled_hover_text(
                        "Select a retained result analysis before creating a measurement",
                    )
                    .clicked()
            })
            .inner
        })
        .inner
    });
    if rows.is_empty() {
        ui.add_space(CONSOLE_BODY_PADDING_TOP);
        if prose_fits(ui) {
            padded(ui, |ui| {
                if app.model().simulation.active_run().is_some() {
                    muted(ui, "This dataset has no computed measurements.");
                } else {
                    muted(
                        ui,
                        "Select a retained result dataset to inspect measurements.",
                    );
                }
            });
        }
    } else {
        measurement_table(ui, &rows);
    }
    // Add measurement draws over the result viewer, so it opens there.
    if add_measurement {
        app.workbench_mut()
            .activate(crate::workbench::state::Workspace::Results);
        app.execute(ids::MEASUREMENT_LIBRARY);
    }
}

fn task_log(ui: &mut Ui, app: &mut impl WorkbenchHost) {
    let mut open_log = None;
    ScrollArea::vertical()
        .id_salt("workbench.task_log")
        .auto_shrink([false, true])
        // egui otherwise keeps a scrolled area at least 64 points tall, past
        // the bottom edge of a dock dragged shorter than that.
        .min_scrolled_height(0.0)
        .show(ui, |ui| {
            if app.model().simulation.retained.runs.is_empty() {
                padded(ui, |ui| {
                    muted(
                        ui,
                        "Queued, active, cancelled, and completed simulation tasks will appear here.",
                    );
                });
            }
            // Both columns fit their widest text, measured in the row's own
            // font: the status over every state a run can be in, so a row
            // does not shift when its run finishes, and the label over the
            // runs listed.
            let columns = TaskColumns {
                status: widest_status_width(ui),
                label: app.model().simulation
                    .retained
                    .runs
                    .iter()
                    .map(|run| task_text_width(ui, &run.label, FontWeight::Medium))
                    .fold(0.0, f32::max),
            };
            for run in &app.model().simulation.retained.runs {
                let active = app.model().simulation.execution.active_execution
                    == run.execution_identity()
                    && !run.lifecycle.is_terminal();
                let (status, problem) = run_lifecycle_presentation(run.lifecycle);
                let progress = if active {
                    format!(
                        " · {}%",
                        simulation_progress_percent(app.model().simulation.execution.progress)
                    )
                } else {
                    String::new()
                };
                let revision = run.prepared_receipt().map_or_else(
                    || "revision unavailable".to_owned(),
                    |receipt| format!("revision {}", receipt.project_revision().get()),
                );
                let analyses = run.analyses.len();
                let row = issue_row(
                    ui,
                    columns,
                    problem,
                    status,
                    &run.label,
                    &format!(
                        "{analyses} {} · {}{progress} · {revision}",
                        if analyses == 1 {
                            "analysis"
                        } else {
                            "analyses"
                        },
                        crate::quantity::format_elapsed(run.elapsed_time)
                    ),
                );
                row.context_menu(|ui| {
                    if ui.button("Open run log").clicked() {
                        open_log = Some(run.id);
                        ui.close();
                    }
                });
            }
        });
    if let Some(run) = open_log {
        app.open_run_log(run);
    }
}

#[derive(Debug, Clone)]
pub struct MeasurementTableRow {
    pub name: String,
    expression: String,
    pub value: String,
    pub specification: String,
    pub margin: String,
    /// Where the run solved the measurement: the point Verify's sheet names
    /// it by, or its analysis when the run solved one point.
    pub at: String,
    pub status: &'static str,
    /// The measurement failed its contract or could not be evaluated. Only
    /// the status cell of a failed row is coloured; a pass is neutral.
    pub failed: bool,
}

/// What Verify's sheet says of one measurement: the limit the plan holds for
/// it, and the judge's answer at the point the measurement's analysis solved.
/// The console states no project verdict of its own, so it cannot disagree
/// with Verify about a run.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectVerdict {
    /// The plan's limit, as the sheet holds it.
    pub comparison: SpecificationComparison,
    /// The unit the limit is stated in; empty for the measurement's own.
    pub unit: String,
    /// The value is inside the guarded limit.
    pub holds: bool,
    /// Room before the guarded limit; negative once it is broken.
    pub signed_margin: Option<f64>,
}

impl ProjectVerdict {
    /// The first row of `sheet` that names `measurement` and judged a value
    /// at the point of the run's analysis at position `analysis`. `None` when
    /// the run answers none of the plan's limits or no such row judged one
    /// there.
    #[must_use]
    pub fn of(sheet: &Sheet, measurement: &str, analysis: usize) -> Option<Self> {
        if !sheet.is_judged() {
            return None;
        }
        let point = sheet.point_of_analysis(analysis)?;
        sheet
            .rows
            .iter()
            .filter(|row| row.measurement.eq_ignore_ascii_case(measurement))
            .find_map(|row| {
                let cell = row.cells.get(point)?;
                let holds = match cell.status {
                    CellStatus::Pass | CellStatus::Near => true,
                    CellStatus::Fail | CellStatus::Error => false,
                    CellStatus::Excluded | CellStatus::Absent => return None,
                };
                Some(Self {
                    comparison: row.comparison.clone(),
                    unit: row.unit.clone(),
                    holds,
                    signed_margin: cell.signed_margin,
                })
            })
    }
}

/// Where the run solved its analysis at position `analysis`, as Verify's At
/// column names it: the sheet's point when the run solved more than one,
/// the analysis `label` when it solved one.
fn solved_at(sheet: Option<&Sheet>, analysis: usize, label: &str) -> String {
    sheet
        .filter(|sheet| sheet.points.len() > 1)
        .and_then(|sheet| sheet.points.get(sheet.point_of_analysis(analysis)?))
        .map_or_else(|| label.to_owned(), |point| point.label.clone())
}

/// The selected run's measurements, each with what Verify's sheet says of it.
pub fn active_measurement_rows(app: &impl WorkbenchHost) -> Vec<MeasurementTableRow> {
    let Some(run) = app.model().simulation.active_run() else {
        return Vec::new();
    };
    let sheet = app.model().simulation.verification_sheet();
    let project = |measurement: &str, analysis: usize| {
        sheet.and_then(|sheet| ProjectVerdict::of(sheet, measurement, analysis))
    };
    // Each measurement reads as its plan spells it; the engine folds it.
    let notations = crate::state::bus_notations(&app.model().workspace, &app.model().schematic);
    let mut rows: Vec<MeasurementTableRow> = run
        .analyses
        .iter()
        .enumerate()
        .flat_map(|(position, analysis)| {
            let notations = &notations;
            let project = &project;
            analysis.measurements.iter().map(move |measurement| {
                let verdict = project(&measurement.name, position);
                let at = solved_at(sheet, position, &analysis.label);
                let mut row = measurement_table_row(measurement, &at, verdict.as_ref());
                if let std::borrow::Cow::Owned(authored) =
                    notations.display_measurement(&measurement.name)
                {
                    row.name = authored;
                }
                row
            })
        })
        .collect();
    // Derived AC stability margins join the table as rows of their own, with
    // the stability inspector card's numbers. A deck-declared measurement of
    // the same name keeps authority. A plan limit on one states a verdict
    // only where Verify's sheet judged a value at that point, as for any row.
    //
    // Fail closed exactly as the Bode sheet does. A failed solve's retained
    // vectors are whatever the engine emitted before it gave up, and a margin
    // read off them is not a measurement.
    if let Some(summary) = crate::state::ac_bode_summary_for_selection(
        run,
        app.model().simulation.view.active_analysis_idx,
    ) && let Some(analysis) = run.analyses.get(summary.analysis_index)
        && analysis.success
    {
        let label = analysis.label.as_str();
        let metrics = summary.metrics;
        for (name, value, event_axis) in [
            ("phase_margin", metrics.pm_deg, metrics.ugf),
            ("gain_margin", metrics.gm_db, metrics.f180),
            ("unity_gain_freq", metrics.ugf, metrics.ugf),
            ("bandwidth_3db", metrics.f3db, metrics.f3db),
        ] {
            let Some(value) = value else { continue };
            if rows.iter().any(|row| row.name.eq_ignore_ascii_case(name)) {
                continue;
            }
            let verdict = project(name, summary.analysis_index);
            let derived = rspice_core::MeasureResult {
                name: name.to_owned(),
                value: Some(value),
                raw_value: Some(value),
                error: None,
                passed: true,
                expected: None,
                tolerance: None,
                failure_limit: None,
                failure_limit_exceeded: false,
                event_axis,
                units: None,
            };
            let at = solved_at(sheet, summary.analysis_index, label);
            rows.push(measurement_table_row(&derived, &at, verdict.as_ref()));
        }
    }
    rows
}

/// The units one measurement's row states its numbers in.
struct RowUnits {
    /// The value's, and the plan's limit and margin against it: the unit the
    /// sheet judges the value in, otherwise the measurement's own.
    value: String,
    /// GOAL and its tolerance, which stay in the measurement's own unit.
    goal: String,
    /// FAILVALUE, held against the raw value in its own unit.
    raw: String,
}

impl RowUnits {
    fn of(measurement: &rspice_core::MeasureResult, project: Option<&ProjectVerdict>) -> Self {
        let own = measurement
            .units
            .as_ref()
            .and_then(|units| units.value.symbol());
        let value = project
            .map(|project| project.unit.trim())
            .filter(|unit| !unit.is_empty())
            .or(own)
            .unwrap_or_default()
            .to_owned();
        // A measurement with no units of its own is read in the sheet's, as
        // the sheet judges it; its goal is a number on the same scale.
        let goal = match &measurement.units {
            Some(units) => units.value.symbol().unwrap_or_default().to_owned(),
            None => value.clone(),
        };
        let raw = measurement
            .units
            .as_ref()
            .and_then(|units| units.raw_value.symbol())
            .unwrap_or_default()
            .to_owned();
        Self { value, goal, raw }
    }
}

/// One measurement's row: its value, and its verdict against every contract
/// that binds it: the plan's, as Verify's sheet judged it, and the deck's own
/// GOAL and FAILVALUE. Numbers are spelled as Verify spells them, each in its
/// unit; `at` is where the run solved it.
pub fn measurement_table_row(
    measurement: &rspice_core::MeasureResult,
    at: &str,
    project: Option<&ProjectVerdict>,
) -> MeasurementTableRow {
    let units = RowUnits::of(measurement, project);
    let value = measurement
        .value_in_unit(project.map_or("", |project| project.unit.as_str()))
        .ok()
        .flatten();
    let specification_text = measurement_contract_text(measurement, project, &units);
    let (status, failed, margin) = if let Some(error) = measurement
        .error
        .as_deref()
        .filter(|_| measurement.value.is_none())
        .filter(|error| !error.trim().is_empty())
    {
        ("ERROR", true, error.to_owned())
    } else if measurement_has_contract(measurement, project) {
        measurement_contract_verdict(measurement, project, &units)
    } else if let Some(error) = measurement
        .error
        .as_deref()
        .filter(|error| !error.trim().is_empty())
    {
        ("ERROR", true, error.to_owned())
    } else {
        ("NO SPEC", false, "\u{2014}".to_owned())
    };
    MeasurementTableRow {
        name: measurement.name.clone(),
        expression: "\u{2014}".to_owned(),
        value: value.map_or_else(
            || "\u{2014}".to_owned(),
            |value| format_value(value, &units.value),
        ),
        specification: specification_text,
        margin,
        at: at.to_owned(),
        status,
        failed,
    }
}

fn measurement_has_contract(
    measurement: &rspice_core::MeasureResult,
    project: Option<&ProjectVerdict>,
) -> bool {
    project.is_some() || measurement.expected.is_some() || measurement.failure_limit.is_some()
}

fn measurement_contract_text(
    measurement: &rspice_core::MeasureResult,
    project: Option<&ProjectVerdict>,
    units: &RowUnits,
) -> String {
    let mut contracts = Vec::with_capacity(3);
    if let Some(project) = project {
        contracts.push((
            "PROJECT",
            limit_text(&project.comparison, &units.value).unwrap_or_else(|| "tracked".to_owned()),
        ));
    }
    if let Some(expected) = measurement.expected {
        let bound = |value: f64| format_bound(value, &units.goal);
        contracts.push((
            "GOAL",
            measurement.tolerance.map_or_else(
                || format!("= {}", bound(expected)),
                |tolerance| format!("{} \u{b1} {}", bound(expected), bound(tolerance)),
            ),
        ));
    }
    if let Some(limit) = measurement.failure_limit {
        contracts.push((
            "FAILVALUE",
            format!("|raw| < {}", format_bound(limit, &units.raw)),
        ));
    }

    match contracts.as_slice() {
        [] => "\u{2014}".to_owned(),
        [(_, text)] => text.clone(),
        _ => contracts
            .into_iter()
            .map(|(label, text)| format!("{label} {text}"))
            .collect::<Vec<_>>()
            .join(" \u{b7} "),
    }
}

/// One contract's room: how far the value it holds stands inside it,
/// negative once broken, and that value and its unit, which the room is
/// spelled against.
struct Margin<'a> {
    label: &'static str,
    room: f64,
    of: f64,
    unit: &'a str,
}

impl Margin<'_> {
    fn text(&self) -> String {
        difference_text(self.room, self.of, self.unit)
    }
}

/// The status word, whether it is a failure, and the margin text.
fn measurement_contract_verdict(
    measurement: &rspice_core::MeasureResult,
    project: Option<&ProjectVerdict>,
    units: &RowUnits,
) -> (&'static str, bool, String) {
    let Some(value) = measurement.value else {
        return ("NO DATA", false, "\u{2014}".to_owned());
    };
    if measurement.failure_limit.is_some() && measurement.raw_value.is_none() {
        return ("NO DATA", false, "raw value unavailable".to_owned());
    }
    // The value as the plan's limit holds it.
    let judged =
        match measurement.value_in_unit(project.map_or("", |project| project.unit.as_str())) {
            Ok(Some(judged)) => judged,
            Ok(None) => return ("NO DATA", false, "value unavailable".into()),
            Err(error) => return ("ERROR", true, error),
        };

    let passed = measurement.passed && project.is_none_or(|project| project.holds);
    let mut margins = Vec::with_capacity(3);
    if let Some((expected, tolerance)) = measurement.expected.zip(measurement.tolerance) {
        margins.push(Margin {
            label: "GOAL",
            room: tolerance - (value - expected).abs(),
            of: value,
            unit: &units.goal,
        });
    }
    if let Some((raw, limit)) = measurement.raw_value.zip(measurement.failure_limit) {
        let room = limit - raw.abs();
        // FAILVALUE is inclusive: equality is a failure. Preserve that fact in
        // the signed presentation even though the mathematical clearance is
        // exactly zero.
        margins.push(Margin {
            label: "FAILVALUE",
            room: if measurement.failure_limit_exceeded && room == 0.0 {
                -0.0
            } else {
                room
            },
            of: raw,
            unit: &units.raw,
        });
    }
    if let Some(room) = project.and_then(|project| project.signed_margin) {
        margins.push(Margin {
            label: "PROJECT",
            room,
            of: judged,
            unit: &units.value,
        });
    }

    if measurement.units.is_some() {
        // A measurement in units states each contract's room in its own.
        let mut stated = ["PROJECT", "GOAL", "FAILVALUE"]
            .into_iter()
            .filter_map(|label| margins.iter().find(|margin| margin.label == label))
            .map(|margin| format!("{} {}", margin.label, margin.text()))
            .collect::<Vec<_>>();
        if !passed && let Some(error) = &measurement.error {
            stated.push(error.clone());
        }
        return (
            if passed { "PASS" } else { "FAIL" },
            !passed,
            if stated.is_empty() {
                "unbounded".into()
            } else {
                stated.join("; ")
            },
        );
    }

    let has_numeric_bound = measurement.expected.zip(measurement.tolerance).is_some()
        || measurement.failure_limit.is_some()
        || project.is_some_and(|project| project.comparison != SpecificationComparison::Tracked);
    let limiting = margins
        .iter()
        .filter(|margin| margin.room.is_finite())
        .min_by(|left, right| left.room.total_cmp(&right.room));
    let margin = if passed {
        limiting.map_or_else(
            || {
                if has_numeric_bound {
                    "\u{2014}".to_owned()
                } else {
                    "unbounded".to_owned()
                }
            },
            Margin::text,
        )
    } else if let Some(margin) =
        limiting.filter(|margin| margin.room < 0.0 || margin.room.is_sign_negative())
    {
        margin.text()
    } else {
        measurement
            .error
            .as_deref()
            .filter(|error| !error.trim().is_empty())
            .unwrap_or("contract failed")
            .to_owned()
    };
    (if passed { "PASS" } else { "FAIL" }, !passed, margin)
}

/// The measurement table's headings, in the order its columns print.
const MEASUREMENT_HEADINGS: [&str; 7] = [
    "Measurement",
    "Expression",
    "Value",
    "Spec",
    "Margin",
    "At",
    "Status",
];

/// One measurement's cells, in [`MEASUREMENT_HEADINGS`] order, each with
/// whether it is printed in the monospace face. Names are words; values,
/// expressions and verdicts are monospace so their digits line up.
fn measurement_cells(row: &MeasurementTableRow) -> [(&str, bool); 7] {
    [
        (row.name.as_str(), false),
        (row.expression.as_str(), true),
        (row.value.as_str(), true),
        (row.specification.as_str(), true),
        (row.margin.as_str(), true),
        (row.at.as_str(), false),
        (row.status, true),
    ]
}

fn measurement_font(mono: bool, weight: FontWeight) -> egui::FontId {
    if mono {
        theme::mono(CONSOLE_FONT_SIZE, weight)
    } else {
        theme::sans(CONSOLE_FONT_SIZE, weight)
    }
}

/// The measurements, as the dock's other table is drawn: a header band and
/// one row per measurement, both edge to edge, every column as wide as its
/// widest cell plus the cell inset on each side, and the last one taking
/// what is left. Every other row is striped, so a long row can be followed
/// across.
fn measurement_table(ui: &mut Ui, rows: &[MeasurementTableRow]) {
    let tokens = Tokens::get(ui.ctx());
    let width_of = |ui: &Ui, text: &str, font: egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font, egui::Color32::PLACEHOLDER)
            .size()
            .x
    };
    let mut widths = MEASUREMENT_HEADINGS.map(|heading| {
        width_of(
            ui,
            heading,
            theme::mono(CONSOLE_FONT_SIZE, FontWeight::SemiBold),
        )
    });
    for row in rows {
        for (width, (text, mono)) in widths.iter_mut().zip(measurement_cells(row)) {
            *width = width.max(width_of(
                ui,
                text,
                measurement_font(mono, FontWeight::Regular),
            ));
        }
    }
    let band = ui.available_rect_before_wrap().x_range();
    let mut starts = [0.0_f32; 7];
    let mut x = band.min + CONSOLE_BODY_PADDING_X - CONSOLE_CELL_INSET;
    for (start, width) in starts.iter_mut().zip(widths) {
        *start = x;
        x += width + 2.0 * CONSOLE_CELL_INSET;
    }

    // The header shows only over at least one whole row, so a dock dragged
    // short never cuts the band. The body runs to the dock's foot, its last
    // row cut by it as a scrolled list's is.
    if ui.available_height() + 0.5 < CONSOLE_TABLE_HEADER_HEIGHT + CONSOLE_ROW_MIN_HEIGHT {
        return;
    }
    let (_, header) = ui.allocate_space(Vec2::new(band.span(), CONSOLE_TABLE_HEADER_HEIGHT));
    let body_height = ui.available_height();
    paint_header_band(ui, header, &starts[1..], None);
    for (start, heading) in starts.iter().zip(MEASUREMENT_HEADINGS) {
        ui.painter().text(
            egui::pos2(start + CONSOLE_CELL_INSET, header.center().y),
            egui::Align2::LEFT_CENTER,
            heading,
            theme::mono(CONSOLE_FONT_SIZE, FontWeight::SemiBold),
            tokens.color.text_faint,
        );
    }
    ScrollArea::vertical()
        .id_salt("workbench.measurements")
        .auto_shrink([false, true])
        .max_height(body_height)
        // egui otherwise keeps a scrolled area at least 64 points tall,
        // past the dock's bottom edge.
        .min_scrolled_height(0.0)
        .show_rows(ui, CONSOLE_ROW_MIN_HEIGHT, rows.len(), |ui, range| {
            for index in range {
                let Some(row) = rows.get(index) else {
                    continue;
                };
                let (_, rect) =
                    ui.allocate_space(Vec2::new(ui.available_width(), CONSOLE_ROW_MIN_HEIGHT));
                if index % 2 == 1 {
                    paint_row_fill(ui, rect, band.max, ui.visuals().faint_bg_color);
                }
                for (column, (start, (text, mono))) in
                    starts.iter().zip(measurement_cells(row)).enumerate()
                {
                    // The status is the one verdict cell: a failure reads in
                    // the error colour, as ADE Assembler marks it, and a pass
                    // and every other status are plain text.
                    let ink = if column == 6 && row.failed {
                        tokens.color.err
                    } else {
                        tokens.color.text
                    };
                    let cell = egui::Rect::from_x_y_ranges(
                        *start..=starts.get(column + 1).copied().unwrap_or(band.max),
                        rect.y_range(),
                    );
                    ui.painter()
                        .with_clip_rect(cell.intersect(ui.clip_rect()))
                        .text(
                            egui::pos2(start + CONSOLE_CELL_INSET, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            text,
                            measurement_font(mono, FontWeight::Regular),
                            ink,
                        );
                }
                let label = row_announcement(&measurement_cells(row).map(|(text, _)| text));
                let response =
                    ui.interact(rect, ui.id().with(("measurement", index)), Sense::hover());
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Label,
                        ui.is_enabled(),
                        label.clone(),
                    )
                });
            }
        });
}

/// A console table's header band over `rect`: its fill, the cell under the
/// pointer where its cells are controls, the rule under it, and a hairline
/// at each of `dividers`, the left edges of every cell but the first — as
/// the Verify table draws its head. The band is drawn from edge to edge of
/// the dock; only the headings in it are inset.
fn paint_header_band(ui: &Ui, rect: egui::Rect, dividers: &[f32], hovered: Option<egui::Rect>) {
    let tokens = Tokens::get(ui.ctx());
    ui.painter().rect_filled(rect, 0.0, tokens.color.bg_panel_2);
    if let Some(cell) = hovered {
        ui.painter().rect_filled(cell, 0.0, tokens.color.bg_hover);
    }
    for x in dividers {
        ui.painter().vline(
            *x,
            rect.y_range(),
            egui::Stroke::new(1.0, tokens.color.border),
        );
    }
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, tokens.color.border),
    );
}

/// Fill a table row from its left edge to `right`, the dock's right edge.
///
/// A row is laid out inside its scroll area, which gives up the scrollbar's
/// width while the bar is drawn; the fill is not given up with it. It runs
/// on under the bar, and the bar is drawn over it. The widened clip is set,
/// not passed to `with_clip_rect`, which only ever narrows the clip in force.
fn paint_row_fill(ui: &Ui, row: egui::Rect, right: f32, fill: egui::Color32) {
    let mut clip = ui.clip_rect();
    clip.max.x = clip.max.x.max(right);
    let mut painter = ui.painter().clone();
    painter.set_clip_rect(clip);
    painter.rect_filled(row.with_max_x(right), 0.0, fill);
}

/// A run's lifecycle word, and the mark it earns. Lifecycle words are states,
/// not severities: only a failed run is a problem.
pub fn run_lifecycle_presentation(
    lifecycle: crate::state::SimulationRunLifecycle,
) -> (&'static str, Option<Problem>) {
    use crate::state::SimulationRunLifecycle as Lifecycle;
    match lifecycle {
        Lifecycle::Imported => ("IMPORTED", None),
        Lifecycle::Preparing => ("QUEUED", None),
        Lifecycle::Running => ("RUNNING", None),
        Lifecycle::Cancelling => ("CANCELLING", None),
        Lifecycle::Completed => ("DONE", None),
        Lifecycle::Failed => ("FAIL", Some(Problem::Failure)),
        Lifecycle::Aborted => ("CANCELLED", None),
        Lifecycle::Interrupted => ("INTERRUPTED", None),
    }
}

/// One task-history row: a leading mark for a failed run, then the run's
/// lifecycle, its label and its figures in neutral columns. It senses a
/// press so it can carry a context menu, and takes no focus.
fn issue_row(
    ui: &mut Ui,
    columns: TaskColumns,
    problem: Option<Problem>,
    status: &str,
    label: &str,
    message: &str,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    row_with_sense(
        ui,
        columns,
        problem,
        status,
        label,
        message,
        t.color.text_dim,
        t.color.text,
        Sense::CLICK,
    )
}

/// The widths of a task row's status and label columns.
#[derive(Debug, Clone, Copy)]
struct TaskColumns {
    status: f32,
    label: f32,
}

/// The width of the widest status a run can show.
pub fn widest_status_width(ui: &Ui) -> f32 {
    use crate::state::SimulationRunLifecycle as Lifecycle;
    [
        Lifecycle::Imported,
        Lifecycle::Preparing,
        Lifecycle::Running,
        Lifecycle::Cancelling,
        Lifecycle::Completed,
        Lifecycle::Failed,
        Lifecycle::Aborted,
        Lifecycle::Interrupted,
    ]
    .into_iter()
    .map(|lifecycle| {
        task_text_width(
            ui,
            run_lifecycle_presentation(lifecycle).0,
            FontWeight::Regular,
        )
    })
    .fold(0.0, f32::max)
}

pub fn task_text_width(ui: &Ui, text: &str, weight: FontWeight) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            theme::mono(CONSOLE_FONT_SIZE, weight),
            egui::Color32::PLACEHOLDER,
        )
        .size()
        .x
}

pub fn log_problem(severity: LogSeverity) -> Option<Problem> {
    match severity {
        LogSeverity::Error => Some(Problem::Failure),
        LogSeverity::Warning => Some(Problem::Warning),
        LogSeverity::Info | LogSeverity::Debug | LogSeverity::Trace => None,
    }
}

/// The neutral ink a log line's message is painted in: primary for the lines
/// a reader acts on, quieter for notes, faintest for tracing.
pub fn log_message_color(tokens: &Tokens, severity: LogSeverity) -> egui::Color32 {
    match severity {
        LogSeverity::Error | LogSeverity::Warning => tokens.color.text,
        LogSeverity::Info | LogSeverity::Debug => tokens.color.text_dim,
        LogSeverity::Trace => tokens.color.text_faint,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleClearAction {
    pub enabled: bool,
    pub label: &'static str,
}

/// The Console page's Clear, which clears the session's log. Only that page
/// offers it: a finding leaves Problems when the check that made it no longer
/// does, measurements belong to a run's results, and the task history and a
/// run's log are records.
pub fn console_clear_action(session_has_output: bool) -> ConsoleClearAction {
    ConsoleClearAction {
        enabled: session_has_output,
        label: if session_has_output {
            "Clear the session log"
        } else {
            "The session log is already empty"
        },
    }
}

/// One task-history line: the problem-mark gutter, then the status, run and
/// figures columns. Severity is the mark's alone; the columns are neutral.
///
/// The row runs from side to side of the dock, so its hover fill does; its
/// text stands in the page's text column.
fn row_with_sense(
    ui: &mut Ui,
    columns: TaskColumns,
    problem: Option<Problem>,
    status: &str,
    label: &str,
    message: &str,
    label_color: egui::Color32,
    message_color: egui::Color32,
    sense: egui::Sense,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let message_x_offset = CONSOLE_BODY_PADDING_X
        + CONSOLE_MARK_GUTTER
        + columns.status
        + CONSOLE_COLUMN_GAP
        + columns.label
        + CONSOLE_COLUMN_GAP;
    let message_width = (ui.available_width() - message_x_offset - CONSOLE_BODY_PADDING_X).max(1.0);
    let message_galley = ui.painter().layout(
        message.to_owned(),
        theme::mono(CONSOLE_FONT_SIZE, FontWeight::Regular),
        message_color,
        message_width,
    );
    let row_height = message_galley.size().y.max(CONSOLE_ROW_MIN_HEIGHT);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), row_height), sense);
    // All three columns are painted galleys. Without this the row is
    // invisible to a screen reader, and a row a focusable sense turns into a
    // tab stop would take focus with nothing announced and nothing drawn.
    let announcement = announced_row(problem, &[status, label, message]);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            if sense.is_focusable() {
                egui::WidgetType::Button
            } else {
                egui::WidgetType::Label
            },
            ui.is_enabled(),
            announcement.clone(),
        )
    });
    // A row that can be clicked says so under the pointer. Painted before the
    // columns, so the fill sits behind its own text rather than over it.
    if sense.senses_click() && response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }
    let text_left = rect.left() + CONSOLE_BODY_PADDING_X;
    paint_row_mark(ui, text_left, rect.top(), problem);
    let status_x = text_left + CONSOLE_MARK_GUTTER;
    let label_x = status_x + columns.status + CONSOLE_COLUMN_GAP;
    let message_x = label_x + columns.label + CONSOLE_COLUMN_GAP;
    ui.painter().text(
        egui::pos2(status_x, rect.top() + CONSOLE_ROW_MIN_HEIGHT * 0.5),
        egui::Align2::LEFT_CENTER,
        status,
        theme::mono(CONSOLE_FONT_SIZE, FontWeight::Regular),
        t.color.text_faint,
    );
    ui.painter().text(
        egui::pos2(label_x, rect.top() + CONSOLE_ROW_MIN_HEIGHT * 0.5),
        egui::Align2::LEFT_CENTER,
        label,
        theme::mono(CONSOLE_FONT_SIZE, FontWeight::Medium),
        label_color,
    );
    let message_clip = egui::Rect::from_min_max(
        egui::pos2(message_x, rect.top()),
        egui::pos2(rect.right() - CONSOLE_BODY_PADDING_X, rect.bottom()),
    );
    let message_y = if message_galley.size().y <= CONSOLE_ROW_MIN_HEIGHT {
        rect.center().y - message_galley.size().y * 0.5
    } else {
        rect.top()
    };
    ui.painter().with_clip_rect(message_clip).galley(
        egui::pos2(message_x, message_y),
        message_galley,
        message_color,
    );
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// Run `add` in the page's text column: the page less `CONSOLE_BODY_PADDING_X`
/// on each side. What a page writes outside a table — its toolbar, a note,
/// an empty line, the transcript — stands here, so it lines up with the
/// first cell's text in the table below it.
pub fn padded<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let page = ui.available_rect_before_wrap();
    let column = egui::Rect::from_min_max(
        egui::pos2(page.left() + CONSOLE_BODY_PADDING_X, page.top()),
        egui::pos2(
            (page.right() - CONSOLE_BODY_PADDING_X).max(page.left() + CONSOLE_BODY_PADDING_X),
            page.bottom(),
        ),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(column)
            .layout(Layout::top_down(Align::Min)),
        add,
    )
    .inner
}

/// Run `add` as a page's prose: in the text column, short of the dock's foot
/// by `CONSOLE_BODY_PADDING_BOTTOM`. Prose keeps the inset on every side; a
/// table and the plot run to the foot.
pub fn prose<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let page = ui.available_rect_before_wrap();
    let text = page.with_max_y((page.bottom() - CONSOLE_BODY_PADDING_BOTTOM).max(page.top()));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(text)
            .layout(Layout::top_down(Align::Min)),
        |ui| padded(ui, add),
    )
    .inner
}

/// A page's toolbar: its controls in the text column, on a band of the
/// panel's own fill ruled off from the page under it, as the tab strip is.
/// The page's well starts under the rule; the controls used to stand on the
/// well itself, where their own input wells vanished into it and nothing
/// separated them from the rows they filter.
///
/// The band starts at the tab strip's rule, over the body's top inset, and
/// is one row of the design's row height: its last point is the rule, and
/// the compact controls on it keep an equal gap above and below, as on the
/// sheet's own bar. A standard control on it stands at the compact height
/// too. The band used to pad a full control height with the body's inset on
/// both sides, which left it half again as tall as what it holds. Every
/// page with a toolbar draws it here, at the same height, so moving between
/// them does not move it. A table's header band meets the rule; a page that
/// writes prose under it insets that by the body's top padding.
pub fn toolbar<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let band = ui.painter().add(egui::Shape::Noop);
    let t = Tokens::get(ui.ctx());
    let control = crate::ui::widgets::compact_height(&t.metrics);
    let gap = ((t.metrics.row_h - 1.0 - control) * 0.5).max(0.0);
    let top = ui.cursor().top() - CONSOLE_BODY_PADDING_TOP;
    let x = ui.max_rect().x_range();
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_x_y_ranges(
                x,
                top + gap..=ui.max_rect().bottom().max(top + gap),
            ))
            .layout(Layout::top_down(Align::Min)),
    );
    row.spacing_mut().interact_size.y = control;
    let inner = padded(&mut row, add);
    let bottom = (row.min_rect().bottom() + gap + 1.0).max(top + t.metrics.row_h);
    ui.advance_cursor_after_rect(egui::Rect::from_x_y_ranges(x, ui.cursor().top()..=bottom));
    let rect = egui::Rect::from_x_y_ranges(x, top..=bottom);
    ui.painter()
        .set(band, egui::Shape::rect_filled(rect, 0.0, t.color.bg_panel));
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    inner
}

/// Whether one whole line of prose fits in what is left of the page, above
/// the inset prose keeps at the dock's foot. A dock dragged shorter than a
/// page's toolbar and one line shows the toolbar alone, rather than a line
/// cut by its bottom edge.
pub fn prose_fits(ui: &Ui) -> bool {
    ui.available_height() + 0.5 >= CONSOLE_ROW_MIN_HEIGHT + CONSOLE_BODY_PADDING_BOTTOM
}

/// The line a page paints instead of rows.
///
/// It stands exactly where the page's first row would: same left edge, same
/// leading, same ink as a quiet row. An inset, centred notice floated in the
/// middle of an otherwise tight panel and read as a different surface from
/// the one the reader switched to; this reads as a list with nothing in it.
/// A page that runs side to side writes it in [`padded`].
pub fn muted(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .font(theme::mono(CONSOLE_FONT_SIZE, FontWeight::Regular))
                .color(t.color.text_faint),
        )
        .wrap(),
    );
}
