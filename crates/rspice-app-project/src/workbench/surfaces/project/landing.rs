//! No-project landing workspace.
//!
//! This is not a synthetic project overview. It projects only durable
//! device-local recents and verified interrupted-session candidates, then
//! dispatches the same file and lifecycle workflows as the application menu.

use egui::{
    Align, Align2, Frame, Layout, Margin, Rect, Response, ScrollArea, Sense, Stroke, Ui, UiBuilder,
    Vec2, WidgetInfo, WidgetType, pos2, vec2,
};
use rspice_ui_kit::arranged::Noted as _;

use crate::services::recent_files::RecentFile;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Button, Problem, paint_problem_mark};
use crate::workbench::app_state::PlatformState;
use crate::workbench::design_system::{WorkbenchIcon, action_row, centered_content_rect};
use crate::workbench::framework::feature::Cx;
use crate::workbench::lifecycle::recovery::{RecoveryCandidate, RecoveryIntegrity};
use crate::workbench::project::ProjectFeature;
use crate::workbench::project::workspace_state::ProjectLauncherFilter;
use crate::workbench::slots::ProjectState;
use crate::workbench::tools::project_launcher::recent_rows::{
    self, COMPACT_WIDTH, NothingListed, RecentPick, RecentProject, RecentRowAction,
};

const CONTENT_MAX_WIDTH: f32 = 1240.0;
const DESKTOP_GUTTER: f32 = 30.0;
const BODY_TOP: f32 = 14.0;
const BODY_BOTTOM: f32 = 26.0;
const RAIL_WIDTH: f32 = 322.0;
const COLUMN_GAP: f32 = 18.0;
const STACK_BREAKPOINT: f32 = 900.0;
/// Side of a problem mark set in front of a card head's fact: read from the
/// kit, so a marked head and an unmarked one keep the same rhythm.
use crate::ui::widgets::PROBLEM_MARK_SIDE as MARK_SIDE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingAction {
    NewProject,
    OpenProject,
    OpenNetlist,
    OpenSchematic,
    /// The Examples dialog: a working circuit, opened unsaved.
    Examples,
    OpenRecent(RecentFile),
    /// Pin, locate or remove one recent project.
    Recent(RecentRowAction),
    ReviewRecovery,
}

/// Draw the landing over the project feature's context and return what the
/// reader asked of it in this frame.
pub fn landing(ui: &mut Ui, cx: &mut Cx<'_, ProjectFeature>) -> Option<LandingAction> {
    let mut action = None;
    egui::Frame::new()
        .fill(Tokens::get(ui.ctx()).color.bg_app)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            landing_header(ui);
            landing_body(ui, cx, &mut action);
        });
    action
}

/// One line says where the reader is; the table and the actions under it
/// say what can be done.
fn landing_header(ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width().max(1.0);
    let height = t.metrics.ctl_h + 2.0 * t.metrics.bar_pad;
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, t.color.bg_app);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    let content = centered_content_rect(rect, DESKTOP_GUTTER, CONTENT_MAX_WIDTH);
    ui.painter().text(
        content.left_center(),
        Align2::LEFT_CENTER,
        "No project open",
        theme::sans(tokens::FS_3, FontWeight::SemiBold),
        t.color.text,
    );
    response
        .widget_info(|| WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), "No project open"));
}

fn landing_body(ui: &mut Ui, cx: &mut Cx<'_, ProjectFeature>, action: &mut Option<LandingAction>) {
    let available = ui.available_rect_before_wrap();
    ui.allocate_rect(available, Sense::hover());
    let mut content = centered_content_rect(available, DESKTOP_GUTTER, CONTENT_MAX_WIDTH);
    content.min.y = (content.top() + BODY_TOP).min(content.bottom());
    content.max.y = (content.bottom() - BODY_BOTTOM).max(content.top());

    if content.width() >= STACK_BREAKPOINT {
        let rail_width = RAIL_WIDTH.min((content.width() * 0.40).max(1.0));
        let continue_width = (content.width() - rail_width - COLUMN_GAP).max(1.0);
        let left_rect = Rect::from_min_size(content.min, vec2(continue_width, content.height()));
        let right_rect = Rect::from_min_max(
            pos2(left_rect.right() + COLUMN_GAP, content.top()),
            content.right_bottom(),
        );

        let mut left = ui.new_child(
            UiBuilder::new()
                .max_rect(left_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        left.set_clip_rect(left_rect);
        continue_column(&mut left, cx, action, TableHeight::FillColumn);

        let mut right = ui.new_child(
            UiBuilder::new()
                .max_rect(right_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        right.set_clip_rect(right_rect);
        ScrollArea::vertical()
            .id_salt("workbench.project.landing.rail")
            .auto_shrink([false, false])
            .show(&mut right, |ui| start_rail(ui, action))
            .noted(ui.ctx());
    } else {
        let mut stacked = ui.new_child(
            UiBuilder::new()
                .max_rect(content)
                .layout(Layout::top_down(Align::Min)),
        );
        stacked.set_clip_rect(content);
        ScrollArea::vertical()
            .id_salt("workbench.project.landing.stacked")
            .auto_shrink([false, false])
            .show(&mut stacked, |ui| {
                // The width beside the scroll bar, once the page scrolls: the
                // content's own width ran its right edge under the bar.
                ui.set_min_width(ui.available_width());
                continue_column(ui, cx, action, TableHeight::AboveTheRail);
                ui.add_space(16.0);
                start_rail(ui, action);
            })
            .noted(ui.ctx());
    }
}

/// How tall the recent table stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TableHeight {
    /// Beside the start rail: the column's whole height, which is the page's
    /// content.
    FillColumn,
    /// Above the start rail in one scrolling column: short enough that the
    /// rail's first actions stay in view.
    AboveTheRail,
}

fn continue_column(
    ui: &mut Ui,
    cx: &mut Cx<'_, ProjectFeature>,
    action: &mut Option<LandingAction>,
    table_height: TableHeight,
) {
    let candidates = cx.platform.recovery_catalog.candidates.clone();
    if !candidates.is_empty() {
        recovery_card(ui, &candidates, action);
        ui.add_space(8.0);
    }
    recent_projects(ui, cx, action, table_height);
}

fn recovery_card(
    ui: &mut Ui,
    candidates: &[RecoveryCandidate],
    action: &mut Option<LandingAction>,
) {
    let t = Tokens::get(ui.ctx());
    let candidate = &candidates[0];
    // A session the reader has to look at is worth one mark, in the card's
    // head. Washing the card, its border, its heading, its count and its
    // icon in the same tone said it five more times.
    let shown = Frame::new()
        .fill(t.color.bg_panel)
        .stroke(Stroke::new(1.0, t.color.border))
        .corner_radius(t.radius)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            compact_section_header(
                ui,
                "Interrupted session",
                &format!("{} to review", candidates.len()),
                Some(Problem::Warning),
            );
            Frame::new()
                .inner_margin(Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(vec2(17.0, 32.0), Sense::hover());
                        WorkbenchIcon::History.paint(
                            ui.painter(),
                            Rect::from_center_size(icon_rect.center(), Vec2::splat(14.0)),
                            t.color.text_dim,
                        );
                        ui.allocate_ui_with_layout(
                            vec2((ui.available_width() - 86.0).max(1.0), 34.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&candidate.display_name)
                                            .font(theme::sans(tokens::FS_1, FontWeight::SemiBold))
                                            .color(t.color.text),
                                    )
                                    .truncate(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(recovery_detail(candidate))
                                            .font(theme::sans(
                                                tokens::FS_MICRO,
                                                FontWeight::Regular,
                                            ))
                                            .color(t.color.text_dim),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        if Button::new("Review…").show(ui).clicked() {
                            *action = Some(LandingAction::ReviewRecovery);
                        }
                    });
                });
        });
    ui.ctx().accesskit_node_builder(shown.response.id, |node| {
        node.set_label("Interrupted session recovery");
        node.set_description(recovery_detail(candidate));
    });
}

fn recovery_detail(candidate: &RecoveryCandidate) -> String {
    let contents = match &candidate.integrity {
        RecoveryIntegrity::Verified {
            components,
            wires,
            changed_objects,
            ..
        } => changed_objects.map_or_else(
            || format!("{components} components · {wires} wires"),
            |changed| format!("{changed} changed objects"),
        ),
        RecoveryIntegrity::Invalid(_) => "checkpoint needs diagnostics".to_owned(),
    };
    format!("{contents} · {}", candidate.age)
}

fn recent_projects(
    ui: &mut Ui,
    cx: &mut Cx<'_, ProjectFeature>,
    action: &mut Option<LandingAction>,
    table_height: TableHeight,
) {
    let t = Tokens::get(ui.ctx());
    let rows = recent_project_rows(cx.state, cx.platform);
    let compact = ui.available_width() < COMPACT_WIDTH;
    // A stacked landing page lives inside an outer scroll area, where the
    // available height can be unbounded. Keep the table useful without ever
    // allowing it to claim an infinite or phone-hostile viewport.
    let height = if compact {
        if rows.is_empty() {
            222.0
        } else {
            (142.0 + rows.len() as f32 * recent_rows::compact_row_height(ui)).clamp(250.0, 390.0)
        }
    } else if table_height == TableHeight::FillColumn {
        ui.available_height().max(180.0)
    } else {
        ui.available_height().clamp(180.0, 420.0)
    };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().rect(
        rect,
        t.radius,
        t.color.bg_panel,
        Stroke::new(1.0, t.color.border),
        egui::StrokeKind::Inside,
    );

    let mut panel = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink(1.0))
            .layout(Layout::top_down(Align::Min)),
    );
    let keys = recent_rows::SearchKeys::take(&panel, recent_search_id());
    recent_toolbar(&mut panel, cx, rows.len());
    // As the search stands now that its field took this frame's typing.
    let rows = recent_project_rows(cx.state, cx.platform);
    let rows_rect = panel.available_rect_before_wrap();
    panel.allocate_rect(rows_rect, Sense::hover());
    let mut rows_ui = panel.new_child(
        UiBuilder::new()
            .max_rect(rows_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    rows_ui.set_clip_rect(rows_rect);
    let nothing = NothingListed::because_of(
        &cx.platform.recent_files,
        &cx.state.project_launcher_query,
        cx.state.project_launcher_filter,
    );
    match recent_rows::recent_projects_list(
        &mut rows_ui,
        "workbench.project.landing.recents",
        &rows,
        (&cx.state.project_launcher_query, keys),
        |ui| recent_empty_state(ui, nothing),
    ) {
        Some(RecentPick::Open(recent)) => *action = Some(LandingAction::OpenRecent(recent)),
        Some(RecentPick::Row(row_action)) => *action = Some(LandingAction::Recent(row_action)),
        None => {}
    }
}

fn recent_toolbar(ui: &mut Ui, cx: &mut Cx<'_, ProjectFeature>, shown: usize) {
    let t = Tokens::get(ui.ctx());
    let frame = Frame::new()
        .fill(t.color.bg_panel_2)
        .inner_margin(Margin::symmetric(9, 4))
        .show(ui, |ui| {
            // The band spans the panel, however little its controls take.
            ui.set_min_width(ui.available_width());
            ui.set_min_height(t.metrics.ctl_h);
            if ui.available_width() < COMPACT_WIDTH {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    recent_toolbar_title(ui, shown);
                    ui.add_space((ui.available_width() - 98.0).max(4.0));
                    recent_toolbar_filters(ui, cx);
                });
                ui.add_space(4.0);
                let search_width = ui.available_width();
                recent_toolbar_search(ui, cx, search_width);
            } else {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.0;
                    recent_toolbar_title(ui, shown);
                    let search_width = (ui.available_width() - 118.0).clamp(150.0, 250.0);
                    recent_toolbar_search(ui, cx, search_width);
                    recent_toolbar_filters(ui, cx);
                });
            }
        });
    ui.painter().hline(
        frame.response.rect.x_range(),
        frame.response.rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
}

fn recent_toolbar_title(ui: &mut Ui, shown: usize) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        egui::RichText::new("Recent projects")
            .font(theme::sans(tokens::FS_1, FontWeight::SemiBold))
            .color(t.color.text),
    );
    ui.label(
        egui::RichText::new(shown.to_string())
            .font(theme::mono(tokens::FS_0, FontWeight::Regular))
            .color(t.color.text_dim),
    );
}

fn recent_search_id() -> egui::Id {
    egui::Id::new("workbench.project.landing.search")
}

fn recent_toolbar_search(ui: &mut Ui, cx: &mut Cx<'_, ProjectFeature>, width: f32) {
    let search = ui.add_sized(
        [width.max(1.0), 24.0],
        egui::TextEdit::singleline(&mut cx.state.project_launcher_query)
            .id(recent_search_id())
            .hint_text("Project or path…"),
    );
    ui.ctx().accesskit_node_builder(search.id, |node| {
        node.set_label("Search recent projects");
    });
}

fn recent_toolbar_filters(ui: &mut Ui, cx: &mut Cx<'_, ProjectFeature>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for filter in ProjectLauncherFilter::ALL {
            if segment_button(
                ui,
                filter.label(),
                cx.state.project_launcher_filter == filter,
            )
            .clicked()
            {
                cx.state.project_launcher_filter = filter;
            }
        }
    });
}

fn segment_button(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let t = Tokens::get(ui.ctx());
    let width = match label {
        "Pinned" => 56.0,
        _ => 42.0,
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, t.metrics.grid_row_h), Sense::click());
    ui.painter().rect_filled(
        rect,
        0.0,
        if selected {
            t.color.bg_active
        } else if response.hovered() {
            t.color.bg_hover
        } else {
            t.color.bg_inset
        },
    );
    ui.painter().rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, t.color.border),
        egui::StrokeKind::Inside,
    );
    if selected {
        ui.painter().rect_filled(
            Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.right_bottom()),
            0.0,
            t.color.accent,
        );
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        if selected {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    theme::paint_focus_ring(ui, &response, rect);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn recent_empty_state(ui: &mut Ui, nothing: NothingListed) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 82.0), Sense::hover());
    let mut empty = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Center)),
    );
    empty.add_space(21.0);
    empty.label(
        egui::RichText::new(nothing.title())
            .font(theme::sans(tokens::FS_1, FontWeight::SemiBold))
            .color(t.color.text),
    );
    empty.label(
        egui::RichText::new(nothing.body())
            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
            .color(t.color.text_dim),
    );
    response
        .widget_info(|| WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), nothing.title()));
}

/// The recent projects the landing lists: the device's recents, narrowed and
/// ordered by the launcher's search, filter and sort, which the landing
/// shares. No project is open under the landing.
fn recent_project_rows(project: &ProjectState, platform: &PlatformState) -> Vec<RecentProject> {
    recent_rows::recent_projects(
        &platform.recent_files,
        &project.project_launcher_query,
        project.project_launcher_filter,
        project.project_launcher_sort,
        None,
    )
}

fn start_rail(ui: &mut Ui, action: &mut Option<LandingAction>) {
    for (title, detail, icon, primary, next) in [
        (
            "New project…",
            if cfg!(target_arch = "wasm32") {
                "Library and top cell"
            } else {
                "Folder, library and top cell"
            },
            WorkbenchIcon::Add,
            true,
            LandingAction::NewProject,
        ),
        (
            "Open project…",
            if cfg!(target_arch = "wasm32") {
                "A .rspiceproj file on this device"
            } else {
                "Local or shared .rspiceproj"
            },
            WorkbenchIcon::Folder,
            false,
            LandingAction::OpenProject,
        ),
        (
            "Open SPICE deck…",
            "LTspice · QSPICE · ngspice · HSPICE · Xyce · Spectre · CDL",
            WorkbenchIcon::Code,
            false,
            LandingAction::OpenNetlist,
        ),
        (
            "Open schematic…",
            "Single .rsch cell view",
            WorkbenchIcon::Design,
            false,
            LandingAction::OpenSchematic,
        ),
        (
            "Examples…",
            "Working circuits, ready to run",
            WorkbenchIcon::Simulate,
            false,
            LandingAction::Examples,
        ),
    ] {
        if action_row(ui, title, detail, icon, primary).clicked() {
            *action = Some(next);
        }
        ui.add_space(5.0);
    }
}

/// A card's head: its name, and one fact about what is inside it. Both are
/// written as authored — the workbench's headers are sentence case — and the
/// fact carries a mark rather than a tone when the reader has to act on it.
fn compact_section_header(ui: &mut Ui, title: &str, meta: &str, problem: Option<Problem>) {
    let t = Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), t.metrics.grid_row_h),
        Sense::hover(),
    );
    ui.painter().rect_filled(rect, 0.0, t.color.bg_panel_2);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    ui.painter().text(
        pos2(rect.left() + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        theme::sans(tokens::FS_0, FontWeight::SemiBold),
        t.color.text_dim,
    );
    let meta_left = ui
        .painter()
        .text(
            pos2(rect.right() - 10.0, rect.center().y),
            Align2::RIGHT_CENTER,
            meta,
            theme::mono(tokens::FS_0, FontWeight::Regular),
            t.color.text_faint,
        )
        .left();
    if let Some(problem) = problem {
        paint_problem_mark(
            ui.painter(),
            Rect::from_center_size(
                pos2(meta_left - 6.0 - MARK_SIDE * 0.5, rect.center().y),
                Vec2::splat(MARK_SIDE),
            ),
            problem,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::recent_files::RecentKind;
    use rspice_app_services::workbench::slots::platform::remember_recent_file;

    use crate::workbench::framework::feature::harness::FeatureHarness;
    use crate::workbench::project::tests::harness;
    use crate::workbench::project::workspace_state::ProjectLauncherSort;

    /// The rows the landing lists for `harness`, read from the parts its page
    /// draws from.
    fn recent_project_rows(harness: &FeatureHarness<ProjectFeature>) -> Vec<RecentProject> {
        super::recent_project_rows(&harness.state, &harness.platform)
    }

    fn project_recent(path: &str, pinned: bool) -> RecentFile {
        RecentFile {
            kind: RecentKind::Project,
            path: path.into(),
            opened_at_unix_ms: 1_000,
            pinned,
            missing: false,
            project_name: String::new(),
        }
    }

    /// The landing lists what the launcher lists: the search matches a name
    /// or a path, and Pinned keeps the pinned rows.
    #[test]
    fn landing_recents_share_search_and_pin_with_the_launcher() {
        let mut harness = harness();
        harness.platform.recent_files = vec![
            project_recent("C:/Engineering/Analog/afe.rspiceproj", true),
            project_recent("C:/Engineering/Analog/ldo.rspiceproj", false),
            project_recent("//lab/rf/rf_pa.rspiceproj", true),
        ];
        harness.state.project_launcher_filter = ProjectLauncherFilter::Pinned;
        harness.state.project_launcher_query = "analog".to_owned();

        let rows = recent_project_rows(&harness);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "afe");
        assert!(rows[0].recent.pinned);
    }

    /// Pinned projects are listed before the others, by either order.
    #[test]
    fn pinned_projects_are_listed_first_in_both_orders() {
        let mut harness = harness();
        harness.platform.recent_files = vec![
            project_recent("C:/Work/delta.rspiceproj", false),
            project_recent("C:/Work/charlie.rspiceproj", true),
            project_recent("C:/Work/bravo.rspiceproj", false),
            project_recent("C:/Work/alpha.rspiceproj", true),
        ];
        for (sort, listed) in [
            (
                ProjectLauncherSort::LastOpened,
                ["charlie", "alpha", "delta", "bravo"],
            ),
            (
                ProjectLauncherSort::Name,
                ["alpha", "charlie", "bravo", "delta"],
            ),
        ] {
            harness.state.project_launcher_sort = sort;
            let rows = recent_project_rows(&harness);
            let names = rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>();
            assert_eq!(names, listed);
        }
    }

    /// Recent projects listed counts what the start page shows. It used to
    /// count schematics too, which the page never lists, so opening as many
    /// schematics as the count pushed every project off it.
    #[test]
    fn opening_schematics_never_pushes_a_project_off_the_start_page() {
        let mut harness = harness();
        harness.platform.recent_files.clear();
        let listed = harness.model.preferences.recent_files_listed();
        let project =
            |index: usize| std::path::PathBuf::from(format!("C:/Work/p{index}.rspiceproj"));
        let schematic = |index: usize| std::path::PathBuf::from(format!("C:/Work/s{index}.rsch"));
        for index in 0..=listed {
            remember_recent_file(
                &harness.model,
                &mut harness.platform,
                RecentKind::Project,
                &project(index),
            );
        }
        for index in 0..=listed {
            remember_recent_file(
                &harness.model,
                &mut harness.platform,
                RecentKind::Schematic,
                &schematic(index),
            );
        }

        let shown = recent_project_rows(&harness)
            .into_iter()
            .map(|row| row.recent.path)
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            (1..=listed).rev().map(project).collect::<Vec<_>>(),
            "the newest {listed} projects, newest first"
        );
        let schematics = harness
            .platform
            .recent_files
            .iter()
            .filter(|recent| recent.kind == RecentKind::Schematic)
            .count();
        assert_eq!(schematics, listed, "schematics stay bounded for recovery");
    }

    /// A row says when it was last opened as a date, not an age: two
    /// projects opened the same week read apart.
    #[test]
    fn a_row_states_the_date_it_was_last_opened() {
        assert_eq!(recent_rows::last_opened(0), "\u{2014}");
        let stamp = recent_rows::last_opened(1_760_000_000_000);
        let shape: String = stamp
            .chars()
            .map(|c| if c.is_ascii_digit() { '9' } else { c })
            .collect();
        assert_eq!(shape, "9999-99-99 99:99", "{stamp}");
    }
}
