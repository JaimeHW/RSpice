//! The Simulate and Verify workspaces' navigators and Verify's inspector,
//! over what the feature lends the docks that draw them.

use crate::workbench::app_state::Model;
use crate::workbench::docks::inspector::verify::verify as verify_inspector;
use crate::workbench::docks::navigator::simulate::{
    SimulateNavigator, simulate as simulate_navigator,
};
use crate::workbench::docks::navigator::verify::{VerifyNavigator, verify as verify_navigator};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::Workspace;
use crate::workbench::surfaces::simulate::tests_list::{TestsAction, carry_out_asked};
use crate::workbench::surfaces::simulate::{AskedPage, open_asked_page};
use crate::workbench::surfaces::verify::{reference, set_reference_run};

use super::SimulateFeature;

/// The navigator of the workspace in front: the Verify flows, or the
/// Simulate tests and pages. What the reader asked of it is carried out once
/// it has drawn: a page opens in place, and what they asked of the tests
/// list is done. While a field is being typed in, that waits until the field
/// has let go and its page has taken what it held.
pub(super) fn show_navigator(cx: &mut Cx<'_, SimulateFeature>, ui: &mut egui::Ui) {
    if cx.wb.workspace == Workspace::Verify {
        refresh_verification(cx, ui.ctx());
        let asked = verify_navigator(
            ui,
            &VerifyNavigator {
                model: cx.model,
                simulate: cx.state,
            },
        );
        if let Some(page) = asked.open {
            cx.state.asked_page = Some(AskedPage::Verify(page));
            open_asked_page(cx);
            cx.wb.close_drawer();
        }
        if let Some(index) = asked.run {
            let _ = cx.model.simulation.select_run(index);
        }
        if let Some(run) = asked.reference {
            cx.state.verification.action_problem = set_reference_run(cx, run).err();
        }
        if let Some(index) = asked.results
            && cx.model.simulation.select_run(index)
        {
            cx.execute(ids::RESULTS_WORKSPACE);
        }
        return;
    }
    let discrete_side = discrete_side(ui, cx.model);
    let asked = simulate_navigator(
        ui,
        &SimulateNavigator {
            model: cx.model,
            page: cx.state.simulation_page,
            report: cx.runs.preflight.report.as_ref(),
            discrete_side,
            tests_height: cx.wb.tests_list_height,
        },
        &mut cx.state.tests_list,
    );
    if let Some(height) = asked.tests_height {
        cx.wb.tests_list_height = Some(height);
    }
    if let Some(page) = asked.open {
        cx.state.asked_page = Some(AskedPage::Simulate(page));
        open_asked_page(cx);
        cx.wb.close_drawer();
    }
    if asked
        .tests
        .iter()
        .any(|action| matches!(action, TestsAction::Open(_)))
    {
        cx.wb.close_drawer();
    }
    for action in asked.tests {
        cx.state.tests_list.ask(action);
    }
    carry_out_asked(ui.ctx(), cx);
}

/// Whether the design has a discrete side for connect rules to convert at:
/// a Verilog or Verilog-AMS view among the project's sources, or a
/// connectrules block a source or a bound library declares. Read once per
/// source revision, library revision and binding, not once a frame.
fn discrete_side(ui: &egui::Ui, model: &Model) -> bool {
    let sources = &model.workspace.content.project_sources;
    let choices = &model.sim_setup.model_file_choices;
    let id = sources.iter_bundles().fold(
        egui::Id::new(("simulate.discrete-side", model.library_manager.revision())),
        |id, bundle| id.with((bundle.id(), bundle.revision().get())),
    );
    let id = id.with((model.model_library_manager.content_stamp(), choices));
    if let Some(known) = ui.data(|data| data.get_temp::<bool>(id)) {
        return known;
    }
    let discrete_view = sources.iter_bundles().any(|bundle| {
        let crate::state::ProjectSourceOwner::CellView { reference } = bundle.owner() else {
            return false;
        };
        model
            .library_manager
            .get_library(&reference.library)
            .and_then(|library| library.get_cell(&reference.cell))
            .and_then(|cell| cell.get_view(&reference.view))
            .is_some_and(|view| {
                matches!(
                    view.view_type,
                    crate::state::ViewType::Verilog
                        | crate::state::ViewType::VerilogAms
                        | crate::state::ViewType::SystemVerilog
                )
            })
    });
    let known = discrete_view
        || !crate::simulation::plan::connect_rules::declared_blocks(
            sources,
            &model.model_library_manager,
            choices,
        )
        .is_empty();
    ui.data_mut(|data| data.insert_temp(id, known));
    known
}

/// Verify's inspector: the flow's details. Simulate keeps none; each of its
/// pages edits its selected row itself.
pub(super) fn show_inspector(cx: &mut Cx<'_, SimulateFeature>, ui: &mut egui::Ui) {
    if cx.wb.workspace == Workspace::Verify {
        refresh_verification(cx, ui.ctx());
        verify_inspector(ui, cx);
    }
}

/// Judge the run Verify reads against the plan as it stands, before a dock
/// states anything about it: the docks may draw before the view does, and
/// the judgement is kept until the run, the plan or the project changes. A
/// reference whose waveforms are still being compared is looked at again
/// soon.
fn refresh_verification(cx: &mut Cx<'_, SimulateFeature>, ctx: &egui::Context) {
    let model = &mut *cx.model;
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);
    if reference::refresh(cx) {
        ctx.request_repaint_after(reference::LOOK_AGAIN);
    }
}

#[cfg(test)]
mod tests {
    use super::show_navigator;
    use crate::state::VerificationPage;
    use crate::workbench::simulate::test_host::SimulateTestHost;
    use crate::workbench::state::Workspace;
    use crate::workbench::state::workbench_session::Drawer;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// Picking a view in the compact navigator drawer closes the drawer, as
    /// picking a Simulate page does, so the view is not left under it.
    #[test]
    fn picking_a_verify_view_closes_the_navigator_drawer() {
        let mut harness = SimulateTestHost::harness();
        harness.wb.activate(Workspace::Verify);
        harness.wb.drawer = Some(Drawer::Navigator);
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let input = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 640.0),
            )),
            events,
            ..Default::default()
        };
        let row = ctx
            .run_headless(input(Vec::new()), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| show_navigator(&mut harness.cx(), ui));
            })
            .platform_output
            .accesskit_update
            .expect("AccessKit tree update")
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.label()
                    .is_some_and(|label| label.starts_with(VerificationPage::MonteCarlo.label()))
            })
            .and_then(|(_, node)| node.bounds())
            .expect("the Monte Carlo row");
        let at = egui::pos2(
            ((row.x0 + row.x1) / 2.0) as f32,
            ((row.y0 + row.y1) / 2.0) as f32,
        );
        let _ = ctx.run_headless(
            input(vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::default(),
                },
            ]),
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| show_navigator(&mut harness.cx(), ui));
            },
        );

        assert_eq!(
            harness.state.verification_page,
            VerificationPage::MonteCarlo
        );
        assert_eq!(harness.wb.drawer, None);
    }
}
