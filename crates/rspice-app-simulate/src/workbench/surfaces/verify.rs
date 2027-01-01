//! Verification evidence, specifications, checks and history.
//!
//! Every Verify page has one grammar, the ADE results view's: a toolbar row
//! (title, the run it reads when there is a choice, one summary line, its
//! actions), one dense table of the run's own values, the detail of a row only
//! when that row is selected, and — when the run holds nothing for the page —
//! one line saying what produces data, with the action that produces it.

pub(crate) mod checks;
mod corners;
mod export;
mod histogram;
mod kept;
mod monte_carlo;
pub(crate) mod reference;
pub(crate) mod reference_plot;
mod reference_rows;
mod reference_signals;
mod regression_contract;
pub(crate) mod specification_edit;
pub(crate) mod specifications;
pub mod toolbar;
mod verdict;

use egui::Ui;
use sha2::{Digest as _, Sha256};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::Problem;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight};
use crate::workbench::slots::SimulateState;

use super::super::state::VerificationSessionState;
use super::super::state::workbench_session::WidthClass;
use crate::state::VerificationPage;
use rspice_results::verification::{difference_text, format_bound, format_value};

use checks::*;
use corners::*;
use kept::kept;
use monte_carlo::*;
use reference::reference_view;
use regression_contract::*;
use specifications::specifications;
use toolbar::TestChoice;

pub(crate) use corners::{FactSection, corners_facts, corners_line, failing_points};
pub(crate) use monte_carlo::contributors::ContributorsState;
pub(crate) use monte_carlo::inspector as monte_carlo_inspector;
pub(crate) use monte_carlo::{monte_carlo_gate, yields_below_gate};
pub use reference::{offers_plot as reference_plot_offered, plot_page as show_reference_plot};

pub fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    super::simulate::open_asked_page(cx);
    // Every page here states the open test, so it opens on that test's own
    // newest run where the one shown is another test's.
    if let Some(plan) = verification_plan_id(cx.model) {
        cx.model.simulation.show_own_run_of(plan);
    }
    let page = cx.state.verification_page;
    // A refused action is stated under the toolbar of the page it was taken
    // on; another page has no business repeating it.
    let shown_page = egui::Id::new("workbench.verify.shown_page");
    if ui
        .ctx()
        .data(|data| data.get_temp::<VerificationPage>(shown_page))
        != Some(page)
    {
        cx.state.verification.action_problem = None;
        ui.ctx().data_mut(|data| data.insert_temp(shown_page, page));
        if page == VerificationPage::Corners && phone_width(ui.ctx()) {
            open_by_point(cx);
        }
    }
    export::poll(ui.ctx(), cx);
    let t = Tokens::get(ui.ctx());
    let surface = ui.available_rect_before_wrap();
    ui.painter().rect_filled(surface, 0.0, t.color.bg_app);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        match page {
            VerificationPage::Specifications => specifications(ui, cx),
            VerificationPage::Corners => corners(ui, cx),
            VerificationPage::MonteCarlo => monte_carlo(ui, cx),
            VerificationPage::Checks => checks_view(ui, cx),
            VerificationPage::Reference => reference_view(ui, cx),
        }
    });
    if let Some(test) = toolbar::take_picked_test(ui.ctx()) {
        super::simulate::tests_list::open_test(cx, test);
        ui.ctx().request_repaint();
    }
}

/// The inspector's heading while Verify shows Monte Carlo, and the kind of
/// thing it states: the chosen specification or trial; `None` with nothing
/// chosen, or on another page.
pub fn monte_carlo_heading(
    model: &Model,
    simulate: &SimulateState,
) -> Option<(String, &'static str)> {
    (simulate.verification_page == VerificationPage::MonteCarlo)
        .then(|| monte_carlo::heading(model, &simulate.verification))
        .flatten()
}

/// Whether the window is phone-width, the width the app's own layout turns
/// to bottom navigation and drawers at.
fn phone_width(ctx: &egui::Context) -> bool {
    WidthClass::for_width(ctx.content_rect().width()) == WidthClass::Phone
}

/// Select in the Checks view the SOA check `check` names, as a result's
/// limit line asks; when the run Verify reads holds no such check, say so.
pub fn select_soa_check(
    model: &Model,
    simulate: &mut SimulateState,
    check: &crate::workbench::framework::requests::SoaCheckRef,
) -> Result<(), String> {
    if checks::select_soa_check(model, &mut simulate.verification, check) {
        Ok(())
    } else {
        Err(format!(
            "This run holds no {} check on {}.",
            soa_parameter_display(check.parameter),
            check.device
        ))
    }
}

/// The run the plan compares other runs against, by its identity.
pub fn reference_run(model: &Model) -> Option<crate::product::RunId> {
    active_regression_baseline(model)
}

/// Whether `run` may become the plan's reference run, and why not when it
/// may not.
pub fn reference_eligibility(model: &Model, run: crate::product::RunId) -> Result<(), String> {
    regression_baseline_eligibility(model, run).map(|_| ())
}

/// Make `run` the plan's reference run, as one plan change.
pub fn set_reference_run(
    cx: &mut Cx<'_, SimulateFeature>,
    run: crate::product::RunId,
) -> Result<(), String> {
    commit_regression_baseline(cx, Some(run))
}

/// The empty state of a page of a test that has not run, `text`, with the
/// button that runs it.
fn not_run_line(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, text: &str) {
    if toolbar::empty_line(ui, text, Some("Run")) {
        cx.execute(crate::workbench::simulate::commands::SimulateCommand::Run.key());
    }
}

/// Record how the action the reader just took went: a refusal is stated under
/// the toolbar, and an action that worked clears it and says nothing.
fn record_action(session: &mut VerificationSessionState, result: Result<(), String>) {
    session.action_problem = result.err();
}

/// What this page could not do, under the toolbar it was asked on: the
/// refusal of the last action, and the reason the run it reads cannot be held
/// against the plan's limits.
fn action_problem_line(ui: &mut Ui, model: &Model, simulate: &SimulateState) {
    if let Some(problem) = &simulate.verification.action_problem {
        let _ = crate::ui::widgets::problem_line(ui, Problem::Failure, problem);
    }
    // `NoDataset` is the empty state, which already says what produces data;
    // repeating it under the same toolbar would be two lines for one fact.
    if verification_run(model).is_some()
        && let Some(refusal) = verification_evidence_domain(model).refusal()
    {
        let _ = crate::ui::widgets::problem_line(
            ui,
            Problem::Warning,
            &format!("Values are unjudged: the {refusal}."),
        );
    }
}

/// How the run Verify reads relates to the plan whose limits it would be
/// judged against.
///
/// Classified through the one owner of that question, so this surface and the
/// studio's requirements page cannot reach different conclusions about the
/// same run.
fn verification_evidence_domain(model: &Model) -> crate::state::EvidenceDomain {
    model
        .simulation
        .evidence_domain(verification_plan_id(model))
}

/// The run these pages state: the one shown, unless it is another test's,
/// which it is only where the open test has no run of its own.
pub(in crate::workbench) fn verification_run(
    model: &Model,
) -> Option<&crate::state::SimulationRun> {
    model.simulation.active_run().filter(|_| {
        verification_evidence_domain(model) != crate::state::EvidenceDomain::AnotherPlan
    })
}

/// Whether a run is held that these pages can state: any but another test's.
pub(in crate::workbench) fn verification_run_held(model: &Model) -> bool {
    let plan = verification_plan_id(model);
    model
        .simulation
        .retained
        .runs
        .iter()
        .any(|run| run.evidence_domain(plan) != crate::state::EvidenceDomain::AnotherPlan)
}

/// The plan whose limits this surface reads, when the plan is stable.
fn verification_plan_id(model: &Model) -> Option<crate::product::SimulationPlanId> {
    model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id())
}

fn format_scalar(value: f64) -> String {
    format_value(value, "")
}

/// Invalidate both visible preflight evidence and the controller's retained
/// one-use permit at the same boundary as an authoritative plan mutation.
/// Historical results remain immutable and are intentionally unaffected.
pub(super) fn invalidate_plan_bound_preflight(cx: &mut Cx<'_, SimulateFeature>) {
    invalidate_preflight(cx);
}

#[cfg(any(test, feature = "test-support"))]
pub mod raster;
#[cfg(test)]
pub(crate) mod tests;
