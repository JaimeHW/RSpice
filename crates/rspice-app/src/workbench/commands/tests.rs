//! Tests for command dispatch and menu availability.
//!
//! The cases here mostly assert absence: a command whose behaviour is not
//! implemented must not be offered, and one whose preconditions are unmet must
//! report unavailable rather than dispatch and fail.
//!
//! They are grouped by the surface whose commands they hold to account. This
//! file keeps only the fixtures more than one group builds on, so each group
//! can be read as the whole claim about its surface.

mod catalog;
mod code_pages;
mod design_menu;
mod drawing_sheets;
mod execution;
mod project;
mod rows;
mod schematic_editing;
mod schematic_placement;
mod sheets;
mod simulation_plan;
mod view_state;

use super::*;
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_results::workbench::results::commands::ResultsCommand;
use rspice_app_sheets::workbench::sheets::commands::SheetsCommand;
use rspice_app_state::product::{AnalysisInstanceId, ContentDigest, SimulationPlanId};
use rspice_app_state::state::Wire;
use rspice_app_state::state::{
    AnalysisResult, AnalysisResultProvenance, AnalysisResultSourceDomain, AnalysisType,
    PreparedRunReceipt, PreparedRunTaskReceipt, PreparedSourceCheckReceipt,
};
use rspice_app_state::state::{ComponentType, Tool};
use rspice_app_state::state::{SimulationPage, VerificationPage};
use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;

/// Paste as its key runs it while the platform's clipboard holds no text:
/// what Copy kept in this window.
pub(crate) fn paste_by_key(app: &mut RSpiceApp) {
    use rspice_app_workbench::workbench::framework::command_registry::ids;
    use rspice_app_workbench::workbench::framework::system_clipboard::ClipboardAnswer;

    app.state.workbench.clipboard.brought = Some(ClipboardAnswer::NoText);
    app.execute_command_key(ids::PASTE);
}

fn app_with_selected_authored_symbol() -> RSpiceApp {
    use rspice_app_state::state::{
        Cell, Component, Library, LibraryCellInstance, Point, PortDirection, PortSpec,
        SymbolDocument, SymbolPin, View, ViewType, Wire,
    };

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;

    let document = SymbolDocument {
        pins: vec![
            SymbolPin::new("OUT", PortDirection::Out, Some(Point::new(70, 20))),
            SymbolPin::new("IN", PortDirection::In, Some(Point::new(-40, -10))),
        ],
        ..SymbolDocument::default()
    };
    let mut symbol_view = View::new("symbol", ViewType::Symbol);
    document
        .store_in_view(&mut symbol_view)
        .expect("authored symbol stores");
    let mut cell = Cell::new("amp");
    cell.add_view(symbol_view);
    let mut library = Library::new("command_test");
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);

    let interface = [
        PortSpec {
            name: "IN".to_owned(),
            direction: PortDirection::In,
        },
        PortSpec {
            name: "OUT".to_owned(),
            direction: PortDirection::Out,
        },
    ];
    let mut binding = LibraryCellInstance::new("command_test", "amp", "schematic");
    binding.bind_interface(&interface);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(
            Component::new(701, ComponentType::CellInstance, Point::new(100, 50))
                .with_library_cell(binding),
        );
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(702, Point::new(60, 40), Point::new(60, 0)));
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(701);
    app
}

/// The active plan's identity and its first instance, which a seeded run is
/// sealed against so the return edge has something exact to resolve.
pub(crate) fn plan_binding(app: &RSpiceApp) -> (SimulationPlanId, AnalysisInstanceId) {
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance owns a stable analysis plan");
    (
        plan.id(),
        plan.instances()
            .first()
            .expect("the default plan holds one instance")
            .id(),
    )
}

/// Which plan a seeded prepared run is sealed against.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunOrigin {
    /// The app's own active plan, so the return edge resolves.
    ActivePlan,
    /// A test the project no longer has: deleted since its run.
    DeletedTest,
    /// No plan at all: a deck run by hand.
    ManualDeck,
}

/// A project with one retained, prepared run sealed against `origin`.
pub(crate) fn app_with_prepared_run(origin: RunOrigin) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let (active_plan, analysis_id) = plan_binding(&app);
    let project_revision = app.state.model.workspace.content.project.revision();
    let (domain, plan_id, source_check) = match origin {
        RunOrigin::ActivePlan => (
            AnalysisResultSourceDomain::SimulationPlan,
            Some(active_plan),
            PreparedSourceCheckReceipt::SchematicDrc(ContentDigest::from_bytes([0x33; 32])),
        ),
        RunOrigin::DeletedTest => (
            AnalysisResultSourceDomain::SimulationPlan,
            Some(SimulationPlanId::new()),
            PreparedSourceCheckReceipt::SchematicDrc(ContentDigest::from_bytes([0x33; 32])),
        ),
        RunOrigin::ManualDeck => (
            AnalysisResultSourceDomain::ManualDeck,
            None,
            PreparedSourceCheckReceipt::ManualSourceCheck(ContentDigest::from_bytes([0x33; 32])),
        ),
    };
    let receipt = PreparedRunReceipt::new(rspice_app_state::state::PreparedRunReceiptInput {
        source_domain: domain,
        simulation_plan_id: plan_id,
        project_revision,
        prepared_snapshot_digest: ContentDigest::from_bytes([0x11; 32]),
        source_content_digest: ContentDigest::from_bytes([0x22; 32]),
        source_check_receipt: source_check,
        project_model_sources: Vec::new(),
        specifications: Vec::new(),
        specification_policy: rspice_results::specification::PreparedSpecificationPolicy::default(),
        tasks: vec![
            PreparedRunTaskReceipt::new(
                analysis_id,
                project_revision,
                Vec::new(),
                1,
                ContentDigest::from_bytes([0x44; 32]),
            )
            .expect("valid prepared task"),
        ],
    })
    .expect("valid prepared run receipt");
    app.state
        .model
        .simulation
        .start_prepared_run(receipt)
        .unwrap()
        .add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "retained TRAN").with_provenance(
                AnalysisResultProvenance::new_with_source_domain(
                    AnalysisResultSourceDomain::SimulationPlan,
                    analysis_id,
                    project_revision,
                    ContentDigest::from_bytes([0x44; 32]),
                    Vec::new(),
                )
                .expect("valid prepared analysis provenance"),
            ),
        );
    // A test's run keeps the setup it ran, as the run path writes it.
    let model = &mut app.state.model;
    let kept = plan_id.and_then(|test| {
        rspice_simulation_contract::run_setup::TestSetup::of(
            &model.sim_setup,
            &model.workspace.content.simulation_plan_payloads,
            test,
        )
        .and_then(|setup| setup.kept(None, Vec::new(), Vec::new()))
        .ok()
    });
    if let Some(run) = model.simulation.retained.runs.first_mut() {
        run.setup = kept;
    }
    app.state.model.simulation.place_shown_run(Some(0));
    app.state.model.simulation.view.active_analysis_idx = Some(0);
    app
}
