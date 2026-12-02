//! The Simulate workspace's navigator: the project's tests, then the pages
//! of the one that is open, each marked by what the last check found there.

use egui::{ScrollArea, Ui};

use crate::state::{PreflightRemediation, PreflightReport, SimulationPage};
use crate::ui::widgets::{ListRow, Problem};
use crate::workbench::app_state::Model;
use crate::workbench::surfaces::simulate::TestsListState;
use crate::workbench::surfaces::simulate::tests_list::{TestsAction, tests_list};

use super::super::super::design_system::{WorkbenchIcon, section_header};

/// What the Simulate workspace's navigator reads: the model, the page in
/// front, the last check's report and whether the design has a discrete
/// side for connect rules to convert at.
pub(in crate::workbench) struct SimulateNavigator<'a> {
    pub(in crate::workbench) model: &'a Model,
    pub(in crate::workbench) page: SimulationPage,
    pub(in crate::workbench) report: Option<&'a PreflightReport>,
    pub(in crate::workbench) discrete_side: bool,
}

/// What the reader asked of the Simulate navigator while it drew: a page to
/// open, and what they asked of the tests list.
#[derive(Default)]
pub(in crate::workbench) struct SimulateNavigatorAsked {
    pub(in crate::workbench) open: Option<SimulationPage>,
    pub(in crate::workbench) tests: Vec<TestsAction>,
}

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
    ScrollArea::vertical()
        .id_salt("workbench.simulation.navigator")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            // The dock's own header names the tests, which come first.
            asked.tests = tests_list(ui, navigator.model, navigator.report, tests);
            section_header(ui, "Setup", None);
            for page in PAGES {
                if page == SimulationPage::ConnectRules
                    && !navigator.discrete_side
                    && navigator.page != page
                {
                    continue;
                }
                let row = ListRow::new(page.label())
                    .glyph(simulate_nav_icon(page))
                    .problem(page_problem(navigator.report, page))
                    .open(navigator.page == page)
                    .show(ui);
                if row.response.clicked() {
                    asked.open = Some(page);
                }
            }
        });
    asked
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
