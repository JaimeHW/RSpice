//! Stable, ordered simulation-plan editor and fail-closed preflight.

mod add_to_outputs;
mod advanced_options;
mod analysis_editor;
pub(in crate::workbench::surfaces) mod analysis_form;
mod analysis_list;
pub mod catalog;
pub mod checkpoint_exchange;
mod contract_card;
pub(crate) mod drafts;
pub mod lifecycle;
pub(crate) mod name_field;
mod output_evidence;
pub(crate) mod page_connect_rules;
pub(crate) mod page_excitations;
pub mod page_kit;
pub mod page_models;
pub mod page_outputs;
pub mod page_runset;
pub(crate) mod page_solver;
pub(crate) mod page_variables;
pub mod pages;
pub mod participation;
mod periodic_sources;
mod plan_configuration;
mod plan_issue_wording;
mod run_points;
pub(crate) mod run_setup_view;
mod shared_fields;
pub(crate) mod tests_compare;
pub(crate) mod tests_exchange;
pub(crate) mod tests_list;
mod title_row;
pub mod transient_checkpoint_exchange;
pub mod variable_import;
mod variable_on_drawings;
pub mod workflows;
pub mod workload;

use analysis_editor::*;
use analysis_list::*;
use catalog::*;
use contract_card::*;
use lifecycle::*;
use periodic_sources::*;
use plan_issue_wording::*;
use title_row::*;
use workflows::*;

pub(crate) use add_to_outputs::add_to_outputs;
pub(crate) use analysis_editor::inline_form;
pub(crate) use analysis_form::WaveFileTables;
pub use analysis_list::{AnalysisListState, commit_analysis_name};
pub(crate) use analysis_list::{ListRow, duplicate_analyses, kept_plan_rows, set_analyses_enabled};
pub use contract_card::{engineering_statement, plan_statement_for};
pub(crate) use lifecycle::delete_analyses;
pub use pages::reads_foreign_answers;
pub use periodic_sources::PeriodicSources;
pub use tests_list::TestsListState;

use std::collections::HashSet;

use egui::{Align, Align2, Layout, Rect, ScrollArea, Sense, Stroke, Ui, vec2};
use rspice_ui_kit::arranged::Noted as _;

use crate::product::{AnalysisInstanceId, ContentDigest, SimulationPlanId};
use crate::simulation::SimulationController;
use crate::simulation::dialog::{NoiseReferenceType, PssDialogState};
use crate::simulation::plan::{
    AnalysisDependency, AnalysisDependencyRepairContext, AnalysisDraft, AnalysisKind,
    AnalysisLifecycleReceipt, AnalysisPlanIssue,
};
use crate::state::{SimulationPage, VerificationPage};
use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Button, Dialog, DialogChoice, DialogInitialFocus, DialogSize, Problem};
use crate::workbench::app_state::{Model, SimSetupState};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::{CommandSet, Cx};
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::slots::SimulateState;
use crate::workbench::state::{SimulationWorkflowDialog, WorkbenchSession, Workspace};
use rspice_simulation::runner::{TfRunConfig, infer_tf_run_config};

use super::super::design_system::{
    WorkbenchIcon, property_row, property_row_control_columns, property_row_problem,
};
use crate::workbench::simulate::commands::SimulateCommand;

/// The window width at and under which the Analyses route stacks its list
/// over the editor: a phone's. A desktop window keeps the list a column
/// beside the editor however much of the centre the docks take.
const SIMULATION_STACK_BREAKPOINT: f32 = 820.0;
pub(super) use crate::ui::widgets::SWITCH_WIDTH as ANALYSIS_SWITCH_WIDTH;
pub(super) use crate::ui::widgets::paint_switch;
const ANALYSIS_STACK_TABLET_MIN_WIDTH: f32 = 175.0;
const ANALYSIS_STACK_DESKTOP_MIN_WIDTH: f32 = 190.0;
const ANALYSIS_EDITOR_TABLET_MIN_WIDTH: f32 = 330.0;
const ANALYSIS_EDITOR_DESKTOP_MIN_WIDTH: f32 = 360.0;
const STACKED_WORKSPACE_GAP: f32 = 9.0;
pub const ANALYSIS_CATEGORY_ORDER: [&str; 5] = AnalysisKind::GROUPS;

#[derive(Debug, Clone, Copy)]
pub enum AnalysisAction {
    BindDependency {
        prerequisite: AnalysisKind,
        target: AnalysisInstanceId,
    },
    /// Solve for itself what an optional prerequisite would hand it: a PSS,
    /// HB or QPSS starting from its own DC solve.
    StartFromOwnSolve {
        prerequisite: AnalysisKind,
    },
    RepairDependencies,
    PrepareAutonomousPss,
    Remove,
    SetEnabled(bool),
}

/// Apply what the frame before left for the surface. A removal confirmed in
/// the destructive review is applied here, by the surface that owns the
/// plan, rather than by the modal that asked, and the hop a refused removal
/// offers is taken here for the same reason. Both land before the shell
/// takes the dispatcher's answers the surface reads, so those answers are
/// taken on the plan and the route it draws. So does the page the navigator
/// asked for, held back while the field being typed in let go.
pub fn prepare(cx: &mut Cx<'_, SimulateFeature>) {
    open_asked_page(cx);
    apply_confirmed_analysis_removal(cx);
    lifecycle::apply_requested_blocker_reveal(cx.state);
    if let Err(error) = resolve_active_analysis_instance(cx.model, cx.state) {
        record_failure(cx, &error);
    }
}

/// A page the reader asked for in a navigator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskedPage {
    Simulate(SimulationPage),
    Verify(VerificationPage),
}

/// Open the page the navigator asked for, once the field being typed in has
/// let go and its page has taken what it held. Text there that does not read
/// keeps Simulate's page in front, and a notice says why.
pub(in crate::workbench) fn open_asked_page(cx: &mut Cx<'_, SimulateFeature>) {
    if cx.state.asked_page.is_none() || cx.wb.open_field.let_go() {
        return;
    }
    match cx.state.asked_page.take() {
        Some(AskedPage::Simulate(page)) if drafts::commit_open_drafts(cx).is_ok() => {
            cx.state.simulation_page = page;
        }
        Some(AskedPage::Verify(page)) => cx.state.verification_page = page,
        Some(AskedPage::Simulate(_)) | None => {}
    }
}

/// Draw the surface [`prepare`] readied.
pub fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    // What the Simulate menu and the navigator asked of the tests, held back
    // while the field being typed in let go.
    tests_list::carry_out_asked(ui.ctx(), cx);
    let t = Tokens::get(ui.ctx());
    egui::Frame::new().fill(t.color.bg_app).show(ui, |ui| {
        // A run of the plan held for more memory than is free asks above
        // every page of it: Run anyway, or Stop, which Stop's command
        // carries out as it stops any run.
        memory_band(ui, cx);
        // One bar over every page, outside the page's scroll: the test, the
        // design it runs, the page's own action and the newest run.
        let page = cx.state.simulation_page;
        page_bar(ui, cx, page);
        // The track this surface is laid out in, with the scrollbar's gutter
        // withheld from it whether or not a bar is showing.
        //
        // Reading `available_width()` inside the scroll area answers to whether
        // a bar is up *this pass*, and that is not a fixed question: a route's
        // height is a function of its width, a bar appears when the route is
        // taller than the viewport, and the bar's reveal is animated over some
        // ten passes. So a route that grew just past the viewport — opening the
        // advanced-options panel on Solver does exactly that — narrowed a
        // fraction of a point per pass for a third of a second, and every
        // control on the page walked left with it while the reader reached for
        // one. Spending the gutter unconditionally makes the width a function
        // of the frame's width alone, and the loop cannot form.
        let track = ui.available_width();
        let gutter = ui.spacing().scroll.allocated_width();
        let surface_width = (track - gutter).max(1.0);
        let window_width = ui.ctx().content_rect().width();
        let responsive_width = window_width.min(surface_width);
        if page == SimulationPage::Analyses && analysis_workspace_is_split(window_width) {
            split_analysis_route(ui, cx, surface_width, responsive_width);
            return;
        }
        // The Variables, Outputs, Corners & sweeps and Models pages are tables that
        // scroll their own rows, flush to the surface's four edges: no page
        // gutter and no surface scroll.
        if page == SimulationPage::Variables {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.push_id(page.label(), |ui| page_variables::show(ui, cx));
            return;
        }
        if page == SimulationPage::Outputs {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.push_id(page.label(), |ui| page_outputs::show(ui, cx));
            return;
        }
        if page == SimulationPage::RunSet {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.push_id(page.label(), |ui| page_runset::show(ui, cx));
            return;
        }
        if page == SimulationPage::MonteCarlo {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.push_id(page.label(), |ui| page_runset::show_monte_carlo(ui, cx));
            return;
        }
        if page == SimulationPage::Optimization {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.push_id(page.label(), |ui| page_runset::show_optimization(ui, cx));
            return;
        }
        if page == SimulationPage::Models {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.push_id(page.label(), |ui| page_models::show(ui, cx));
            return;
        }
        // The Options page is one form over two grids, flush to the surface's
        // edges. Its height does not follow its width, so its own scroll
        // keeps a bar's gutter only while the page is taller than the surface
        // and the loop above cannot form.
        if page == SimulationPage::Solver {
            ScrollArea::vertical()
                .id_salt("workbench.simulate.options")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    pages::show(ui, cx, page);
                })
                .noted(ui.ctx());
            return;
        }
        let output = ScrollArea::vertical()
            .id_salt("workbench.simulate.surface")
            .vertical_scroll_offset(cx.state.simulation_surface_scroll_y)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let scroll_content_origin_y = ui.min_rect().top();
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.set_width(surface_width);
                if page == SimulationPage::Analyses {
                    // A narrow surface: the stack above the editor, both in
                    // this one scroll, on one resolution of the plan's
                    // participation as on the split route.
                    let participation = cx.state.run_set.participation(cx.model);
                    analysis_list(ui, cx, &participation, false);
                    ui.add_space(STACKED_WORKSPACE_GAP);
                    analysis_editor(ui, cx, scroll_content_origin_y, &participation);
                } else {
                    pages::show(ui, cx, page);
                }
            })
            .noted(ui.ctx());
        cx.state.simulation_surface_list = Some(output.id);
        settle_surface_scroll(ui, cx.state, output.state.offset.y);
    });
}

/// Keep the offset the surface's scroll ended on, moved by whatever the
/// editor's anchor asked for this frame.
fn settle_surface_scroll(ui: &Ui, state: &mut SimulateState, offset_y: f32) {
    let pending_delta = std::mem::take(&mut state.simulation_surface_pending_scroll_delta_y);
    state.simulation_surface_scroll_y =
        adjusted_scroll_for_stack_delta(offset_y, 0.0, pending_delta);
    if pending_delta != 0.0 {
        ui.ctx().request_repaint();
    }
}

impl SimulateFeature {
    /// Paint whichever plan-editing overlay is open, over whatever workspace the
    /// reader is on, and carry any refusal it raised to a toast.
    ///
    /// The frame calls this, not [`show`]. Compare is opened from the tests
    /// list, which the navigator draws beside other workspaces too; the other
    /// drafts are each opened by a control on one setup page — a design
    /// variable from Variables, a saved output from Outputs, and so on.
    ///
    /// The catalogue is the reason they are hosted together anyway. Its invoker
    /// is the navigator's creating action, which the panel draws on every setup
    /// route, and `SimulateCommand::AddAnalysis`, which reaches it from the
    /// Simulate menu and the palette on any workspace. `palette_open` is one of
    /// the terms of [`crate::workbench::AppState::application_modal_open`], so
    /// an overlay armed with nothing to render it would take every keyboard
    /// shortcut in the application and leave no painted modal to press Escape
    /// on. A host that runs once a frame wherever the reader is standing cannot
    /// arm an overlay that no pass draws.
    pub fn render_workflow_dialogs(cx: &mut Cx<'_, Self>, ctx: &egui::Context) {
        checkpoint_exchange::poll(ctx, cx);
        transient_checkpoint_exchange::poll(ctx, cx);
        simulation_workflow_dialog(ctx, cx);
        analysis_catalog(ctx, cx);
    }
}

/// The Analyses route with the stack and the editor side by side.
///
/// The bar stays put over it, and each column scrolls its own content, and only
/// when that content runs past the bottom of the window: reading down a long
/// form never carries the list off the screen with it, and neither column
/// scrolls by a title's height with nothing below to scroll to.
fn split_analysis_route(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    surface_width: f32,
    responsive_width: f32,
) {
    // Lent to both columns: the list and the editor's run-points control both
    // read it, so the two cannot report a different space on the same frame.
    // Resolving it expands the declared space, which costs the size of the
    // space, so it is the expansion Corners & sweeps keeps, made again only
    // when the run set, the plan or an axis's unit changes.
    let participation = cx.state.run_set.participation(cx.model);
    let body = ui.available_rect_before_wrap();
    let (stack_width, _) = analysis_split_widths(surface_width, responsive_width);
    let stack_rect = Rect::from_min_size(body.min, vec2(stack_width, body.height()));
    // One point of the page's own tone parts the stack's panel from the editor.
    let editor_rect =
        Rect::from_min_max(egui::pos2(stack_rect.right() + 1.0, body.top()), body.max);
    ui.painter()
        .rect_filled(stack_rect, 0.0, Tokens::get(ui.ctx()).color.bg_panel);

    let mut stack = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(stack_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    ScrollArea::vertical()
        .id_salt("workbench.simulate.analysis-stack")
        .auto_shrink([false, false])
        .show(&mut stack, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            analysis_list(ui, cx, &participation, true);
        })
        .noted(ui.ctx());

    // The editor's height follows its width, so it withholds the scrollbar's
    // gutter whether or not a bar is up, for the reason `show` gives.
    let mut editor = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(editor_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    let editor_width = (editor_rect.width() - editor.spacing().scroll.allocated_width()).max(1.0);
    let output = ScrollArea::vertical()
        .id_salt("workbench.simulate.analysis-editor")
        .vertical_scroll_offset(cx.state.simulation_surface_scroll_y)
        .auto_shrink([false, false])
        .show(&mut editor, |ui| {
            let scroll_content_origin_y = ui.min_rect().top();
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width(editor_width);
            analysis_editor(ui, cx, scroll_content_origin_y, &participation);
        })
        .noted(ui.ctx());
    cx.state.simulation_surface_list = Some(output.id);
    settle_surface_scroll(ui, cx.state, output.state.offset.y);
    ui.advance_cursor_after_rect(body);
}

/// Whether the Analyses route puts its list beside the editor: on every
/// window wider than a phone's. The centre's own width does not decide it:
/// docks open at 1440 leave a centre a phone's width, and stacking the list
/// over the options there made one long page of what is two columns.
fn analysis_workspace_is_split(window_width: f32) -> bool {
    window_width > SIMULATION_STACK_BREAKPOINT
}

/// The list's and the editor's widths out of `available`. The editor takes a
/// little under half and the list the rest, since the list's table carries
/// the plan's whole summary on one line a row. Each keeps its least while
/// the room allows; under both, the editor keeps its least and the list
/// narrows, its Settings column eliding first.
pub fn analysis_split_widths(available: f32, viewport_width: f32) -> (f32, f32) {
    let usable = (available - 1.0).max(1.0);
    let (editor_fraction, list_min, editor_min) = analysis_column_constraints(viewport_width);
    let editor = (usable * editor_fraction)
        .min(usable - list_min)
        .max(editor_min)
        .min(usable);
    ((usable - editor).max(1.0), editor.max(1.0))
}

fn analysis_column_constraints(viewport_width: f32) -> (f32, f32, f32) {
    if viewport_width <= 1_020.0 {
        (
            0.5,
            ANALYSIS_STACK_TABLET_MIN_WIDTH,
            ANALYSIS_EDITOR_TABLET_MIN_WIDTH,
        )
    } else {
        (
            0.46,
            ANALYSIS_STACK_DESKTOP_MIN_WIDTH,
            ANALYSIS_EDITOR_DESKTOP_MIN_WIDTH,
        )
    }
}

fn flat_notice(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width().max(1.0);
    let response = egui::Frame::new()
        .fill(t.color.bg_app)
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            // `Frame` otherwise shrinks to the labels inside it. The mockup's
            // empty-state rails are full-column surfaces, so preserve the
            // containing column width before laying out wrapped copy.
            ui.set_width((width - 20.0).max(1.0));
            ui.spacing_mut().item_spacing.y = 3.0;
            add_contents(ui);
        })
        .response;
    ui.painter().hline(
        response.rect.x_range(),
        response.rect.bottom(),
        Stroke::new(1.0, t.color.border),
    );
}

/// The newest run this plan produced that holds a dataset: where it sits in
/// history and which run it is.
#[derive(Debug, Clone)]
struct PriorPlanRun {
    index: usize,
    sequence: u64,
    /// The name it has beside its number, if it has one.
    name: Option<String>,
}

/// The newest retained run this plan produced.
///
/// One derivation for the frame's "Open Run N" and the run it opens, so the
/// two cannot name different runs. A run exists from the moment it is
/// started, and `start_run_with_receipt` puts it at the front of history with
/// its receipt attached and nothing in it, so a run holding no analyses is
/// passed over.
fn prior_plan_run(model: &Model) -> Option<PriorPlanRun> {
    let plan_id = model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id())?;
    let simulation = &model.simulation;
    let index = simulation.retained.runs.iter().position(|run| {
        !run.analyses.is_empty()
            && run
                .prepared_receipt()
                .and_then(crate::state::PreparedRunReceipt::simulation_plan_id)
                == Some(plan_id)
    })?;
    let run = &simulation.retained.runs[index];
    Some(PriorPlanRun {
        index,
        sequence: run.id,
        name: run.own_name().map(str::to_owned),
    })
}

fn adjusted_scroll_for_stack_delta(scroll_y: f32, before: f32, after: f32) -> f32 {
    (scroll_y + after - before).max(0.0)
}

/// Paint a control row's label into the property list's label column, and
/// leave the cursor at the value column.
///
/// `allocate_exact_size` rather than a laid-out label: a label allocation that
/// shrinks to its own text is what put these rows' controls in a column of
/// their own.
pub(super) fn paint_control_row_label(ui: &mut Ui, label: &str, row_width: f32) {
    let (label_left, value_left) = property_row_control_columns(ui, row_width);
    let (rect, _) = ui.allocate_exact_size(
        vec2(value_left, ui.spacing().interact_size.y),
        Sense::hover(),
    );
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .text(
            egui::pos2(rect.left() + label_left, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            theme::sans(tokens::FS_0, FontWeight::Regular),
            Tokens::get(ui.ctx()).color.text_dim,
        );
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
pub(crate) mod page_tests;
#[cfg(test)]
mod tests;
