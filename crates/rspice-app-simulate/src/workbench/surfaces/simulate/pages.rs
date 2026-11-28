//! Setup-page routing and the shared page heading.
//!
//! The analyses page owns the ordered plan; every other route owns exactly one
//! plan-scoped concern. Routing lives here so the surface entry point stays a
//! scroll host and each page states only what it owns.

use egui::Ui;

use crate::state::SimulationPage;
use crate::ui::widgets::Button;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::run_preflight::PreflightCurrency;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use rspice_app_runs::workbench::slots::runs::RunsState;

use super::super::super::design_system::{heading, workspace_title_row};
use super::page_kit::setup_page;

/// Whether the surface reads the dispatcher's answers this frame on `page`:
/// the Analyses route's heading states why the split stage will not open.
pub fn reads_foreign_answers(page: SimulationPage) -> bool {
    page == SimulationPage::Analyses
}

/// Render the selected setup page. The analyses route is handled by the
/// surface itself and never reaches here.
pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, page: SimulationPage) {
    // Resolving either list walks the design's nets, so only the page that
    // shows them pays for it.
    let (excitations, rf_ports) = if page == SimulationPage::Excitations {
        design_excitations(cx.model)
    } else {
        (Vec::new(), Vec::new())
    };
    workspace_title_row(ui, |ui| page_heading(ui, cx, page));
    setup_page(ui, |ui| match page {
        SimulationPage::Analyses => {}
        SimulationPage::Excitations => {
            super::page_excitations::show(ui, cx, &excitations, &rf_ports);
        }
        SimulationPage::Variables => super::page_variables::show(ui, cx),
        SimulationPage::Outputs => super::page_outputs::show(ui, cx),
        SimulationPage::RunSet => super::page_runset::show(ui, cx),
        SimulationPage::Models => super::page_models::show(ui, cx),
        SimulationPage::ConnectRules => super::page_connect_rules::show(ui, cx),
        SimulationPage::Solver => super::page_solver::show(ui, cx),
        SimulationPage::Save => super::page_save::show(ui, cx),
    });
}

/// What the run is driven by: every excitation the configured design places,
/// at every occurrence the run reaches one through.
///
/// The whole design rather than the open sheet, because that is the question
/// this page asks. A source drawn inside a child master is netlisted, biases
/// the circuit and is read by the analyses exactly as one drawn at the root is
/// — and while this page read the editor's own buffer, the root of every
/// hierarchical design was told it places no sources at all.
///
/// A design whose configuration does not resolve falls back to that buffer.
/// The alternative is a page that answers "nothing" to "what drives this
/// circuit" because a binding elsewhere is unresolved, which is the wrong
/// answer to a different question; the rows say which reading they came from
/// by carrying no occurrence.
///
/// The reading itself is
/// [`whole_design_excitations`](crate::simulation::placed_sources::whole_design_excitations),
/// beside the count the navigator rail states for this page, so the number on
/// the way in and the rows on the way out cannot come from different designs.
fn design_excitations(
    model: &Model,
) -> (
    Vec<crate::simulation::placed_sources::PlacedSource>,
    Vec<crate::simulation::placed_sources::PlacedRfPort>,
) {
    crate::simulation::placed_sources::whole_design_excitations(
        &model.library_manager,
        &model.workspace,
        &model.schematic,
        model.sim_setup.analysis_plan.as_ref(),
    )
}

/// The page's title and its own action.
fn page_heading(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, page: SimulationPage) {
    ui.horizontal(|ui| {
        let available = ui.available_width();
        let action = primary_action(page);
        let action_width = if action.is_some() { 190.0 } else { 0.0 };
        ui.allocate_ui_with_layout(
            egui::vec2((available - action_width).max(1.0), 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                heading(ui, page.title(), None);
            },
        );
        let Some((label, command)) = action else {
            return;
        };
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if Button::new(label).accent().show(ui).clicked() {
                command(cx);
            }
        });
    });
}

/// Where this session's check report stands.
///
/// A session with no report short-circuits before the topology closure is
/// walked: that walk traverses the configured hierarchy, and paying it on
/// every frame to learn "no check yet" would charge the whole design for a
/// fact the state already holds.
pub fn preflight_currency(model: &Model, runs: &RunsState) -> PreflightCurrency {
    if runs.preflight.report.is_none() {
        return PreflightCurrency::Absent;
    }
    let (topology_root, topology_revision, topology_closure) = model.configured_topology_revision();
    runs.preflight.currency(
        model.workspace.content.project.revision().get(),
        &topology_root,
        topology_revision,
        &topology_closure,
        model.active_plan_revision(),
    )
}

type PageCommand = fn(&mut Cx<'_, SimulateFeature>);

fn primary_action(page: SimulationPage) -> Option<(&'static str, PageCommand)> {
    match page {
        SimulationPage::Variables => Some(("Add variable…", open_variable_dialog)),
        SimulationPage::Outputs => Some(("Add output…", open_output_dialog)),
        // Excitations has no primary action: a source is placed on the
        // schematic, and offering "Add source…" here would open a drawing tool
        // from a page that cannot show the drawing.
        SimulationPage::Analyses
        | SimulationPage::Excitations
        | SimulationPage::RunSet
        | SimulationPage::Models
        | SimulationPage::ConnectRules
        | SimulationPage::Solver
        | SimulationPage::Save => None,
    }
}

fn open_variable_dialog(cx: &mut Cx<'_, SimulateFeature>) {
    cx.state.simulation_workflow = Some(
        crate::workbench::state::SimulationWorkflowDialog::DesignVariable(
            crate::workbench::state::DesignVariableDraft::default(),
        ),
    );
}

fn open_output_dialog(cx: &mut Cx<'_, SimulateFeature>) {
    cx.state.simulation_workflow = Some(
        crate::workbench::state::SimulationWorkflowDialog::SavedOutput(
            crate::workbench::state::SavedOutputDraft::default(),
        ),
    );
}
