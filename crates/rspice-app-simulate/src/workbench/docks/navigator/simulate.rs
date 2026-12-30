//! The Simulate workspace's navigator: the project's tests, then the pages
//! of the one that is open, each marked by what the last check found there.
//!
//! A divider the reader drags parts the two. The tests list scrolls above
//! it and the Setup pages stand under it, in view however many tests there
//! are. Until it is dragged the list takes the height of its tests while
//! the pages still fit whole under it, and scrolls past that; dragged, it
//! keeps the height it was left at. It keeps one test row at least, and the
//! Setup heading under it; pages squeezed past that scroll under their
//! heading. Nothing scrolls the rail as a whole.

use egui::{Rect, ScrollArea, Sense, Ui, UiBuilder};
use rspice_ui_kit::arranged::Noted as _;

use crate::state::{PreflightRemediation, PreflightReport, SimulationPage};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::{ListRow, Problem, list_row_height};
use crate::workbench::app_state::Model;
use crate::workbench::surfaces::simulate::TestsListState;
use crate::workbench::surfaces::simulate::tests_list::{TestsAction, tests_list};

use super::super::super::design_system::{PANEL_SECTION_H, WorkbenchIcon, section_header};

/// What the Simulate workspace's navigator reads: the model, the page in
/// front, the last check's report and whether the design has a discrete
/// side for connect rules to convert at.
pub(in crate::workbench) struct SimulateNavigator<'a> {
    pub(in crate::workbench) model: &'a Model,
    pub(in crate::workbench) page: SimulationPage,
    pub(in crate::workbench) report: Option<&'a PreflightReport>,
    pub(in crate::workbench) discrete_side: bool,
    /// The height the reader left the tests list at, once they dragged the
    /// divider under it.
    pub(in crate::workbench) tests_height: Option<f32>,
}

/// What the reader asked of the Simulate navigator while it drew: a page to
/// open, and what they asked of the tests list.
#[derive(Default)]
pub(in crate::workbench) struct SimulateNavigatorAsked {
    pub(in crate::workbench) open: Option<SimulationPage>,
    pub(in crate::workbench) tests: Vec<TestsAction>,
    /// The height the divider was dragged to, for the session to keep.
    pub(in crate::workbench) tests_height: Option<f32>,
}

/// How far either side of the divider a press takes it.
const DIVIDER_REACH: f32 = 3.0;

/// The pages in the order a test is set up: what it runs, what it varies
/// and reads, where it runs (one page for each run mode), then what drives
/// it and how the engine solves it. Connect rules follows where the design
/// has a discrete side; Save stands last.
const PAGES: [SimulationPage; 10] = [
    SimulationPage::Analyses,
    SimulationPage::Variables,
    SimulationPage::Outputs,
    SimulationPage::RunSet,
    SimulationPage::MonteCarlo,
    SimulationPage::Optimization,
    SimulationPage::Models,
    SimulationPage::Excitations,
    SimulationPage::Solver,
    SimulationPage::ConnectRules,
];

pub(in crate::workbench) fn simulate(
    ui: &mut Ui,
    navigator: &SimulateNavigator<'_>,
    tests: &mut TestsListState,
) -> SimulateNavigatorAsked {
    let mut asked = SimulateNavigatorAsked::default();
    let t = Tokens::get(ui.ctx());
    let pages: Vec<SimulationPage> = PAGES
        .into_iter()
        .filter(|page| {
            *page != SimulationPage::ConnectRules
                || navigator.discrete_side
                || navigator.page == *page
        })
        .collect();
    let rail = ui.available_rect_before_wrap();
    // What each part asks for whole: the tests list as tall as it drew last
    // frame, a refused name's reason line included (every test's row before
    // it has drawn), and the Setup heading over every page's.
    let row = list_row_height(&t, true);
    let drawn_id = ui.id().with("tests-drawn");
    let drawn = ui.ctx().data(|data| data.get_temp::<f32>(drawn_id));
    let listed = drawn.unwrap_or(navigator.model.sim_setup.plan_order().len() as f32 * row);
    let setup = PANEL_SECTION_H + pages.len() as f32 * list_row_height(&t, false);
    let least = row.min(listed);
    let most = (rail.height() - PANEL_SECTION_H).max(least);
    let height = navigator
        .tests_height
        .unwrap_or(rail.height() - setup)
        .min(listed)
        .clamp(least, most);
    let split = (rail.top() + height).round();

    // The dock's own header names the tests, which come first.
    let list = Rect::from_x_y_ranges(rail.x_range(), rail.top()..=split);
    let content = ui
        .scope_builder(UiBuilder::new().max_rect(list), |ui| {
            ScrollArea::vertical()
                .id_salt("workbench.simulation.tests")
                .auto_shrink([false, false])
                .max_height(list.height())
                .show(ui, |ui| {
                    asked.tests = tests_list(ui, navigator.model, navigator.report, tests);
                })
                .noted(ui.ctx())
                .content_size
                .y
        })
        .inner;
    // A list that drew taller or shorter than it was given is sized to it
    // in the next frame, asked for at once.
    if drawn.is_none_or(|drawn| (drawn - content).abs() > 0.5) {
        ui.ctx()
            .data_mut(|data| data.insert_temp(drawn_id, content));
        if (listed - content).abs() > 0.5 {
            ui.ctx().request_repaint();
        }
    }
    let under = Rect::from_x_y_ranges(rail.x_range(), split..=rail.bottom());
    ui.scope_builder(UiBuilder::new().max_rect(under), |ui| {
        ScrollArea::vertical()
            .id_salt("workbench.simulation.setup")
            .auto_shrink([false, false])
            .max_height(under.height())
            .show(ui, |ui| {
                section_header(ui, "Setup", None);
                for page in pages {
                    let row = ListRow::new(page.label())
                        .glyph(simulate_nav_icon(page))
                        .problem(page_problem(navigator.report, page))
                        .open(navigator.page == page)
                        .show(ui);
                    if row.response.clicked() {
                        asked.open = Some(page);
                    }
                }
            })
            .noted(ui.ctx());
    });
    asked.tests_height = divider(ui, rail, split, (least, most));
    ui.advance_cursor_after_rect(rail);
    asked
}

/// The divider at `split` across `rail`: the rule over the Setup heading,
/// which a drag moves between `least` and `most` of the tests list's
/// height. Returns the height it was dragged to.
fn divider(ui: &mut Ui, rail: Rect, split: f32, (least, most): (f32, f32)) -> Option<f32> {
    let t = Tokens::get(ui.ctx());
    let band = Rect::from_x_y_ranges(
        rail.x_range(),
        (split - DIVIDER_REACH)..=(split + DIVIDER_REACH),
    );
    let response = ui.interact(band, ui.id().with("tests-divider"), Sense::drag());
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Splitter);
        node.set_label("Divider between the tests and Setup");
    });
    let live = response.hovered() || response.dragged();
    if live {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let stroke = if response.dragged() {
        ui.visuals().widgets.active.fg_stroke
    } else if live {
        ui.visuals().widgets.hovered.fg_stroke
    } else {
        egui::Stroke::new(1.0, t.color.border)
    };
    ui.painter()
        .with_clip_rect(rail)
        .hline(rail.x_range(), split - 0.5 * stroke.width, stroke);
    let pointer = response
        .interact_pointer_pos()
        .filter(|_| response.dragged())?;
    Some((pointer.y - rail.top()).clamp(least, most))
}

/// The mark of the worst finding the last check made on `page`.
fn page_problem(report: Option<&PreflightReport>, page: SimulationPage) -> Option<Problem> {
    let report = report?;
    let on_page = |remediation: &PreflightRemediation| remediation.simulate_page() == Some(page);
    if report
        .blockers
        .iter()
        .any(|issue| on_page(&issue.remediation))
    {
        return Some(Problem::Failure);
    }
    report
        .advisories
        .iter()
        .any(|advisory| advisory.remediation.as_ref().is_some_and(on_page))
        .then_some(Problem::Warning)
}

const fn simulate_nav_icon(page: SimulationPage) -> WorkbenchIcon {
    match page {
        SimulationPage::Analyses => WorkbenchIcon::Results,
        SimulationPage::Excitations => WorkbenchIcon::ArrowRight,
        SimulationPage::Variables => WorkbenchIcon::Sliders,
        SimulationPage::Outputs => WorkbenchIcon::Probe,
        SimulationPage::RunSet => WorkbenchIcon::Grid,
        SimulationPage::MonteCarlo => WorkbenchIcon::Distribution,
        SimulationPage::Optimization => WorkbenchIcon::Optimum,
        SimulationPage::Models => WorkbenchIcon::Models,
        SimulationPage::ConnectRules => WorkbenchIcon::Compare,
        SimulationPage::Solver => WorkbenchIcon::Settings,
    }
}
