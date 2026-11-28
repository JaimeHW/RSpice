//! The Simulate workspace's navigator: the project's tests, then the pages
//! of the one that is open, each marked by what the last check found there.

use egui::{ScrollArea, Ui};

use crate::state::{PreflightRemediation, PreflightReport, SimulationPage};
use crate::ui::widgets::{ListRow, Problem};
use crate::workbench::app_state::Model;
use rspice_vocabulary::product::SimulationPlanId;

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
/// open, or a test to open in place of the one that is.
#[derive(Default)]
pub(in crate::workbench) struct SimulateNavigatorAsked {
    pub(in crate::workbench) open: Option<SimulationPage>,
    pub(in crate::workbench) test: Option<SimulationPlanId>,
}

/// The pages in the order a test is set up: what it runs, what it varies
/// and reads, where it runs, then what drives it and how the engine solves
/// it. Connect rules follows where the design has a discrete side; Save
/// stands last.
const PAGES: [SimulationPage; 9] = [
    SimulationPage::Analyses,
    SimulationPage::Variables,
    SimulationPage::Outputs,
    SimulationPage::RunSet,
    SimulationPage::Models,
    SimulationPage::Excitations,
    SimulationPage::Solver,
    SimulationPage::ConnectRules,
    SimulationPage::Save,
];

/// One test as its row names it.
struct TestRow {
    id: SimulationPlanId,
    name: String,
    open: bool,
    /// The sequence of its newest kept run.
    last_run: Option<u64>,
}

pub(in crate::workbench) fn simulate(
    ui: &mut Ui,
    navigator: &SimulateNavigator<'_>,
) -> SimulateNavigatorAsked {
    let mut asked = SimulateNavigatorAsked::default();
    ScrollArea::vertical()
        .id_salt("workbench.simulation.navigator")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let tests = tests(navigator.model);
            if !tests.is_empty() {
                section_header(ui, "Tests", None);
            }
            let (findings, worst) = test_findings(navigator.report);
            for test in &tests {
                // The open test reports what the last check found in it; a
                // test the check did not read reports its newest run.
                let (meta, problem) = if test.open && findings > 0 {
                    (problem_count(findings), worst)
                } else {
                    (
                        test.last_run
                            .map(|sequence| format!("Run {sequence}"))
                            .unwrap_or_default(),
                        None,
                    )
                };
                let mut row = ListRow::new(&test.name).open(test.open).problem(problem);
                if !meta.is_empty() {
                    row = row.meta(&meta);
                }
                let row = row.show(ui);
                if row.response.clicked() && !test.open {
                    asked.test = Some(test.id);
                }
            }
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

/// The project's tests, open or put away, by name; an archived test is not
/// one the reader works in.
fn tests(model: &Model) -> Vec<TestRow> {
    let setup = &model.sim_setup;
    let last_run = |id: SimulationPlanId| {
        model.simulation.retained.runs.iter().find_map(|run| {
            (run.prepared_receipt()
                .and_then(crate::state::PreparedRunReceipt::simulation_plan_id)
                == Some(id))
            .then_some(run.id)
        })
    };
    let mut rows = setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| TestRow {
            id: plan.id(),
            name: setup.active_plan_name().as_str().to_owned(),
            open: true,
            last_run: last_run(plan.id()),
        })
        .into_iter()
        .chain(
            setup
                .inactive_plans()
                .iter()
                .filter(|plan| !plan.archived())
                .map(|plan| TestRow {
                    id: plan.id(),
                    name: plan.name().as_str().to_owned(),
                    open: false,
                    last_run: last_run(plan.id()),
                }),
        )
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| row.name.to_lowercase());
    rows
}

/// How many findings the last check made, and the mark of the worst.
fn test_findings(report: Option<&PreflightReport>) -> (usize, Option<Problem>) {
    let Some(report) = report else {
        return (0, None);
    };
    let worst = if !report.blockers.is_empty() {
        Some(Problem::Failure)
    } else if !report.advisories.is_empty() {
        Some(Problem::Warning)
    } else {
        None
    };
    (report.blockers.len() + report.advisories.len(), worst)
}

fn problem_count(count: usize) -> String {
    if count == 1 {
        "1 problem".to_owned()
    } else {
        format!("{count} problems")
    }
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
        SimulationPage::Models => WorkbenchIcon::Models,
        SimulationPage::ConnectRules => WorkbenchIcon::Compare,
        SimulationPage::Solver => WorkbenchIcon::Settings,
        SimulationPage::Save => WorkbenchIcon::Save,
    }
}
