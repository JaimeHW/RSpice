//! Setup-page routing, and the two dialogs the page bar opens.
//!
//! The analyses page owns the ordered plan; every other route owns exactly one
//! plan-scoped concern. Routing lives here so the surface entry point stays a
//! scroll host and each page states only what it owns.

use egui::Ui;

use crate::state::SimulationPage;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::run_preflight::PreflightCurrency;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
use rspice_app_runs::workbench::slots::runs::RunsState;

use super::page_kit::setup_page;

/// Whether the surface reads the dispatcher's answers this frame on `page`:
/// the Analyses page's bar states why the plot will not open.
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
    // Each page's controls are its own: under the page's name, a row on one
    // page is never the widget a row on another page or the Analyses list
    // was, whatever was drawn above it.
    ui.push_id(page.label(), |ui| {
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

/// Open the dialog that adds a design variable.
pub(super) fn open_variable_dialog(cx: &mut Cx<'_, SimulateFeature>) {
    cx.state.simulation_workflow = Some(
        crate::workbench::state::SimulationWorkflowDialog::DesignVariable(
            crate::workbench::state::DesignVariableDraft::default(),
        ),
    );
}

/// Open the dialog that adds a saved output.
pub(super) fn open_output_dialog(cx: &mut Cx<'_, SimulateFeature>) {
    cx.state.simulation_workflow = Some(
        crate::workbench::state::SimulationWorkflowDialog::SavedOutput(
            crate::workbench::state::SavedOutputDraft::default(),
        ),
    );
}
