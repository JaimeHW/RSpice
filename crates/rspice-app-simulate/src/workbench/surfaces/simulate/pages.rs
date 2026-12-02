//! Setup-page routing, and the dialog the page bar opens.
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

/// Whether the surface reads the dispatcher's answers this frame on `page`:
/// the Analyses page's bar states why the plot will not open.
pub fn reads_foreign_answers(page: SimulationPage) -> bool {
    page == SimulationPage::Analyses
}

/// Render the selected setup page. The surface draws the Analyses route and
/// the Variables, Outputs, Corners & sweeps and Models pages itself, so they
/// never reach here.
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
    // Each page is flush to the surface's edges, under the bar: no page
    // gutter. The Options page is one form and two grids, Stimuli one table,
    // and Connect rules two tables under their bands.
    ui.push_id(page.label(), |ui| match page {
        SimulationPage::Analyses
        | SimulationPage::Variables
        | SimulationPage::Outputs
        | SimulationPage::RunSet
        | SimulationPage::MonteCarlo
        | SimulationPage::Optimization
        | SimulationPage::Models => {}
        SimulationPage::Solver => super::page_solver::show(ui, cx),
        SimulationPage::Excitations => {
            super::page_excitations::show(ui, cx, &excitations, &rf_ports);
        }
        SimulationPage::ConnectRules => super::page_connect_rules::show(ui, cx),
    });
}

/// What the run is driven by: every excitation the configured design places,
/// at every occurrence the run reaches one through.
///
/// The whole design rather than the open sheet, because that is the question
/// this page asks. A source drawn inside a child master is netlisted, biases
/// the circuit and is read by the analyses exactly as one drawn at the root is,
/// and the editor's own buffer would tell the root of every hierarchical design
/// it places no sources at all.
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
pub(super) fn design_excitations(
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

/// The converters the last run's decks inserted, while the design and the
/// test stand as that run ran them: `Some` of none where it inserted none,
/// `None` where no run started from a check, or the design or the test
/// moved since.
pub fn ran_converters<'a>(
    model: &Model,
    runs: &'a RunsState,
) -> Option<&'a [crate::workbench::app_state::run_preflight::CheckedConverters]> {
    let ran = runs.preflight.ran.as_ref()?;
    let (topology_root, topology_revision, topology_closure) = model.configured_topology_revision();
    ran.report
        .is_current_for(
            model.workspace.content.project.revision().get(),
            &topology_root,
            topology_revision,
            &topology_closure,
            model.active_plan_revision(),
        )
        .then_some(ran.converters.as_slice())
}
