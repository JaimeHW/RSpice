//! Where following a finding lands.
//!
//! The destinations a dispatch finding names are covered beside the report
//! that produces them, in `feature_tests::run::preflight`. What is here is the hop itself:
//! a request recorded by a page is served once, by the frame boundary, and
//! the two routes whose destination has to be resolved rather than named — a
//! netlist record, and a source document in whichever editor owns its bundle.

use super::*;
use crate::workbench::app_state::AppState;
use rspice_app_state::state::{
    Cell, CellViewRef, ComponentType, Library, NetLabel, Point, View, ViewType,
};
use rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute;
use rspice_design::drc::DrcViolationType;

fn context() -> Context {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx
}

/// A request is served once. Serving it twice would re-open a destination the
/// reader has since navigated away from, on every frame after the click.
#[test]
fn a_requested_route_is_applied_once() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Results);
    app.state
        .model
        .diagnostics
        .request_route(DiagnosticRoute::Repair(
            PreflightRemediation::SimulationPlan { analysis: None },
        ));

    apply_pending(&context(), &mut app);
    assert_eq!(
        app.state.workbench.workspace,
        rspice_app_state::workbench::workspace::Workspace::Simulate
    );

    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Results);
    apply_pending(&context(), &mut app);
    assert_eq!(
        app.state.workbench.workspace,
        rspice_app_state::workbench::workspace::Workspace::Results,
        "a served request must not be served again",
    );
}

/// A source route resolves its own destination from the bundle's owner.
///
/// A bundle the project no longer holds says so rather than selecting a
/// document in whatever editor happened to be open — which is what carrying
/// only the language would have done, since the Verilog-A bundle in front of
/// the reader is whichever cell view is active.
#[test]
fn a_source_route_to_a_departed_bundle_states_its_refusal() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let before = app.state.workbench.workspace;
    app.state
        .model
        .diagnostics
        .request_route(DiagnosticRoute::CodeDocument {
            bundle: rspice_app_state::state::ProjectSourceId::new(),
            logical_path: std::sync::Arc::from("amp.va"),
            line: Some(3),
            column: Some(1),
        });

    apply_pending(&context(), &mut app);

    assert_eq!(
        app.state.workbench.workspace, before,
        "a route that cannot resolve must not move the reader"
    );
    let refusal = app.state.prompt_text().expect("the refusal is stated");
    assert!(
        refusal.contains("amp.va") && refusal.contains("no longer part of this project"),
        "{refusal}"
    );
}

/// A source route opens the editor that owns the bundle and selects the
/// document in it. A Verilog-A bundle is a cell view's, so the route opens
/// that view in Design with the reported file chosen.
#[test]
fn a_source_route_opens_its_document_in_the_editor_that_owns_it() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let (reference, bundle_id) = crate::workbench::app::veriloga_design_tests::add_veriloga_cell(
        &mut app.state,
        "gain",
        "gain.va",
        "gain",
    );
    app.state.workbench.activate(Workspace::Results);
    app.state
        .model
        .diagnostics
        .request_route(DiagnosticRoute::CodeDocument {
            bundle: bundle_id,
            logical_path: std::sync::Arc::from("gain.va"),
            line: Some(2),
            column: None,
        });

    apply_pending(&context(), &mut app);

    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert_eq!(app.state.model.workspace.content.active_view, reference);
    assert_eq!(
        app.state
            .code
            .source_editing
            .veriloga
            .selected_file
            .as_ref()
            .map(|selection| (selection.bundle_id, selection.logical_path.as_str())),
        Some((bundle_id, "gain.va"))
    );
}

#[test]
fn a_retired_header_route_cannot_open_an_unrelated_file_in_the_same_bundle() {
    use crate::workbench::app::veriloga_design_tests::add_veriloga_cell;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let (_, bundle) = add_veriloga_cell(&mut app.state, "gain", "gain.va", "gain");
    app.state.workbench.activate(Workspace::Results);
    let module = PreflightRemediation::VerilogAModule {
        bundle,
        module: "gain".into(),
    };
    assert!(remediation_refusal(&app.state, &module).is_none());
    let route = DiagnosticRoute::CodeDocument {
        bundle,
        logical_path: "removed/defs.svh".into(),
        line: Some(2),
        column: Some(28),
    };
    let refusal = route_refusal(&app.state, &route).unwrap();
    assert!(refusal.contains("removed/defs.svh"));
    app.state.model.diagnostics.request_route(route);
    apply_pending(&context(), &mut app);
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .selected_file
            .is_none()
    );
}

#[test]
fn a_header_route_keeps_the_active_module_of_a_shared_bundle() {
    use crate::workbench::app::veriloga_design_tests::{add_veriloga_cell, open_in_design};
    use rspice_design::project_sources::ProjectSourceFile;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let (_, bundle) = add_veriloga_cell(&mut app.state, "main", "main.va", "main");
    let (secondary, other) = add_veriloga_cell(&mut app.state, "gain", "gain.va", "gain");
    let sources = &mut app.state.model.workspace.content.project_sources;
    let mut shared = sources.remove_bundle(bundle).unwrap();
    let gain = sources.remove_bundle(other).unwrap();
    shared.share_with(secondary.clone()).unwrap();
    shared
        .add_file(
            "main.va",
            ProjectSourceFile::try_new("gain.va", gain.root().content()).unwrap(),
            None,
        )
        .unwrap();
    for path in ["pkg/defs.svh", "ip/defs.svh"] {
        shared
            .add_file(
                "gain.va",
                ProjectSourceFile::try_new(path, "// a header\n").unwrap(),
                None,
            )
            .unwrap();
    }
    sources.insert_bundle(shared).unwrap();
    open_in_design(&mut app.state, &secondary);
    let route = DiagnosticRoute::CodeDocument {
        bundle,
        logical_path: "ip/defs.svh".into(),
        line: Some(1),
        column: Some(3),
    };
    assert!(route_refusal(&app.state, &route).is_none());
    app.state.model.diagnostics.request_route(route);
    apply_pending(&context(), &mut app);
    assert_eq!(app.state.model.workspace.content.active_view, secondary);
    let selected = app
        .state
        .code
        .source_editing
        .veriloga
        .selected_file
        .as_ref()
        .unwrap();
    assert_eq!(selected.logical_path, "ip/defs.svh");
}

/// A netlist record is opened by its canonical identity, and an identity the
/// collection no longer holds is refused in the editor's own words.
#[test]
fn a_netlist_route_to_a_retired_record_states_its_refusal() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state
        .model
        .diagnostics
        .request_route(DiagnosticRoute::NetlistDiagnostic(uuid::Uuid::nil()));

    apply_pending(&context(), &mut app);

    assert_eq!(
        app.state.prompt_text(),
        Some("That finding is no longer listed."),
        "an unresolvable record must say so rather than opening nothing silently"
    );
}

/// A rule finding is about an object in one drawing. Checking `top`, opening
/// `aux` and following a `top` finding used to centre and select in `aux` —
/// on whatever object there happened to carry the same id.
#[test]
fn following_a_rule_finding_opens_its_cell_view_before_selecting() {
    use rspice_app_state::state::{
        Cell, CellViewRef, ComponentType, Library, Point, View, ViewType,
    };
    use rspice_design::drc::{DrcLocation, DrcResult, DrcViolation, DrcViolationType};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let mut library = Library::new("work");
    for name in ["top", "aux"] {
        let mut cell = Cell::new(name);
        cell.add_view(View::new("schematic", ViewType::Schematic));
        library.add_cell(cell);
    }
    app.state.model.library_manager.add_library(library);
    let top = CellViewRef::new("work", "top", "schematic");
    let aux = CellViewRef::new("work", "aux", "schematic");

    app.state.open_workspace_view(top.clone());
    let resistor = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    app.state.sync_active_schematic_to_workspace();
    let mut result = DrcResult::new();
    result.add_violation(DrcViolation::new(
        1,
        DrcViolationType::MissingParameter,
        "R1 has no resistance",
        DrcLocation::Component {
            id: resistor,
            name: "R1".to_owned(),
        },
    ));
    result.completed = true;
    app.state
        .publish_active_design_check_result(result)
        .expect("the checks publish against top");
    let route = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .find_map(|record| record.route.clone())
        .expect("a finding about a drawn object has somewhere to go");

    // The other drawing has an object of its own, which ids are allocated per
    // drawing and so may well share the resistor's.
    app.state.open_workspace_view(aux.clone());
    app.state
        .model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(-200, -200));
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        aux
    );

    app.state.model.diagnostics.request_route(route);
    apply_pending(&context(), &mut app);

    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        top,
        "the finding's own view opens"
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .components
            .contains(&resistor),
        "the object is selected in the view the finding is about"
    );
    assert!(
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .any(|component| component.id == resistor && component.kind == ComponentType::Resistor),
        "and that view is the one holding the resistor"
    );
}

/// One source of the loop [`draw_source_loop`] draws.
pub(crate) struct LoopSource {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) position: Point,
}

/// Three voltage sources drawn round one loop, `a` to `b` to `0` and back to
/// `a`, each joined by labels on its terminals, in `work/top`, beside an empty
/// `work/aux`. `top` is open and checked; the loop is the one finding that
/// involves the three.
pub(crate) fn draw_source_loop(
    state: &mut AppState,
) -> (CellViewRef, CellViewRef, Vec<LoopSource>) {
    let mut library = Library::new("work");
    for name in ["top", "aux"] {
        let mut cell = Cell::new(name);
        cell.add_view(View::new("schematic", ViewType::Schematic));
        library.add_cell(cell);
    }
    state.model.library_manager.add_library(library);
    let top = CellViewRef::new("work", "top", "schematic");
    let aux = CellViewRef::new("work", "aux", "schematic");
    state.open_workspace_view(top.clone());

    let mut label = 9000;
    let mut sources = Vec::new();
    for (index, (plus, minus)) in [("a", "b"), ("b", "0"), ("0", "a")].into_iter().enumerate() {
        let id = state.model.schematic.add_component(
            ComponentType::VoltageSource,
            Point::new(300 * index as i32, 0),
        );
        let component = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .expect("the source is placed")
            .clone();
        for (pin, node) in [("+", plus), ("-", minus)] {
            let point = component
                .terminal_positions()
                .into_iter()
                .find_map(|(name, point)| (name == pin).then_some(point))
                .expect("a voltage source has both terminals");
            label += 1;
            state
                .model
                .schematic
                .document_mut_for_test()
                .net_labels
                .push(NetLabel::new(label, point, node));
        }
        sources.push(LoopSource {
            id,
            name: component.name.clone(),
            position: component.pos,
        });
    }
    state.sync_active_schematic_to_workspace();
    let result = state
        .check_active_cellview()
        .expect("the checks run on top");
    assert_eq!(
        result
            .violations()
            .iter()
            .filter(|finding| finding.violation_type == DrcViolationType::SourceToSource)
            .count(),
        1,
        "one loop: {:?}",
        result.violations()
    );
    (top, aux, sources)
}

/// The identity the published loop finding carries.
pub(crate) fn loop_finding(state: &AppState, subject: &CellViewRef) -> uuid::Uuid {
    let rspice_app_state::workbench::app_state::design_checks::DesignCheckStatus::Current(receipt) =
        state.design_check_status(subject)
    else {
        panic!("the check of the subject is current");
    };
    receipt
        .result
        .violations()
        .iter()
        .zip(state.model.design_rule_finding_identities(subject))
        .find_map(|(finding, identity)| {
            (finding.violation_type == DrcViolationType::SourceToSource).then_some(identity)
        })
        .expect("the loop is published")
}

/// A loop is every source in it. Its record names each source as the drawing
/// does and says what it is to the loop, and following each one from another
/// view opens the loop's view and selects that source there.
#[test]
fn every_source_in_a_loop_is_named_and_followed_into_its_view() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let (top, aux, sources) = draw_source_loop(&mut app.state);
    let code = rspice_design::drc::DrcViolationType::SourceToSource.rule_code();
    let places = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .find(|record| record.canonical.code.as_ref() == code)
        .map(|record| record.related_places.clone())
        .expect("the loop is published");

    let mut labels: Vec<&str> = places.iter().map(|place| place.label.as_str()).collect();
    labels.sort_unstable();
    let mut expected: Vec<String> = sources
        .iter()
        .map(|source| format!("{} \u{00b7} source in the loop", source.name))
        .collect();
    expected.sort_unstable();
    assert_eq!(
        labels, expected,
        "each source, by the name it is drawn with"
    );

    for source in &sources {
        let place = places
            .iter()
            .find(|place| place.label.starts_with(&format!("{} ", source.name)))
            .expect("every source is a place");
        assert_eq!(place.cell_view, top, "drawn in the loop's own view");
        let route = place
            .route
            .clone()
            .expect("a drawn source has somewhere to go");

        app.state.open_workspace_view(aux.clone());
        app.state.model.diagnostics.request_route(route);
        apply_pending(&context(), &mut app);

        assert_eq!(
            app.state
                .model
                .workspace
                .content
                .active_schematic_reference(),
            top,
            "{}: the loop's view opens",
            source.name
        );
        assert_eq!(
            app.state
                .model
                .schematic
                .session
                .editor
                .selection
                .components
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            [source.id],
            "{}: that source alone is selected",
            source.name
        );
    }
}

/// Two instances carrying one name on two sheets of one cellview: the finding
/// is stated at one and names the other. Each is drawn on its own sheet, and
/// following either brings that sheet forward before selecting it, which is
/// what neither the finding's own route nor a related place did while either
/// stopped at the sheet in view.
#[test]
fn a_duplicate_name_on_another_sheet_is_named_and_followed_onto_its_sheet() {
    use rspice_app_state::state::{ComponentType, Point, SheetDefinition};
    use rspice_design::drc::DrcViolationType;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let subject = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    let ids = [Point::new(0, 0), Point::new(400, 0)].map(|at| {
        app.state
            .model
            .schematic
            .add_component(ComponentType::Resistor, at)
    });
    for component in app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .filter(|component| ids.contains(&component.id))
    {
        component.name = "R1".to_owned();
    }
    app.state.sync_active_schematic_to_workspace();
    let key = subject.key();
    let first = app
        .state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Page 1", [ids[0]])
        .expect("a fresh cell view accepts its first governed sheet");
    let catalog = app
        .state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("the sheet catalog was just created");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Page 2".to_owned(),
            },
            Some(first),
        )
        .expect("a second governed sheet inserts after the first");
    catalog
        .assign_objects(catalog.revision(), second, [ids[1]])
        .expect("the second instance belongs to the second page");
    catalog
        .set_active(first)
        .expect("the first page is in view");

    app.state
        .check_active_cellview()
        .expect("the checks run on the drawing");
    let code = DrcViolationType::DuplicateName.rule_code();
    let record = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .find(|record| record.canonical.code.as_ref() == code)
        .cloned()
        .expect("the duplicated name is published");
    let [place] = record.related_places.as_slice() else {
        panic!(
            "the finding names the other instance: {:?}",
            record.related_places
        );
    };
    assert_eq!(place.label, "R1 \u{00b7} also named R1");
    let (stated, other) = match place.location {
        rspice_design::drc::DrcLocation::Component { id, .. } if id == ids[0] => (ids[1], ids[0]),
        rspice_design::drc::DrcLocation::Component { id, .. } if id == ids[1] => (ids[0], ids[1]),
        ref location => panic!("the other instance, by where it is: {location:?}"),
    };
    let sheet_of = |id: u64| if id == ids[0] { first } else { second };

    for (route, id) in [
        (place.route.clone(), other),
        (record.route.clone(), stated),
        (place.route.clone(), other),
    ] {
        let route = route.expect("each instance has somewhere to go, on whichever sheet");
        app.state.model.diagnostics.request_route(route);
        apply_pending(&context(), &mut app);

        assert_eq!(
            rspice_app_sheets::workbench::app::actions::sheets::active_sheet_id(&app.state),
            Some(sheet_of(id)),
            "the sheet that draws #{id} is brought forward"
        );
        assert_eq!(
            app.state
                .model
                .schematic
                .session
                .editor
                .selection
                .components
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            [id],
            "and #{id} is selected on it"
        );
    }
}

/// A rule finding about a view that is not open still says where it is: the
/// route is resolved in that view's own drawing rather than left out.
#[test]
fn a_rule_finding_about_a_view_that_is_not_open_keeps_its_route() {
    use rspice_app_state::state::{CellViewRef, ComponentType, Point, SchematicState};
    use rspice_design::drc::{DrcLocation, DrcResult, DrcViolation, DrcViolationType};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    let resistor = app
        .state
        .model
        .workspace
        .schematic_editor_mut(&root.key())
        .expect("default configured root buffer")
        .editor
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    app.state.model.workspace.content.active_view =
        CellViewRef::new("user", "unrelated_editor", "schematic");
    app.state.model.schematic = SchematicState::default();

    let mut result = DrcResult::new();
    result.add_violation(DrcViolation::new(
        1,
        DrcViolationType::MissingParameter,
        "R1 has no resistance",
        DrcLocation::Component {
            id: resistor,
            name: "R1".to_owned(),
        },
    ));
    result.completed = true;
    app.state
        .publish_configured_root_design_check_result(result)
        .expect("the root's findings publish");

    let route = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .find_map(|record| record.route.clone());
    assert!(
        matches!(
            route,
            Some(DiagnosticRoute::Anchor(rspice_app_state::diagnostics::LogAnchor::Schematic {
                ref cell_view,
                component: Some(component),
                ..
            })) if *cell_view == root && component == resistor
        ),
        "{route:?}"
    );
}

/// A requirement line on a result leaves for Verify through the shell: the
/// request a viewer raised opens the page it names, selecting the row the
/// sheet holds for its measurement however the result spelled it. One the
/// sheet holds no row for is said, and the selection stays.
#[test]
fn a_requirement_line_opens_its_row_in_verify() {
    use rspice_app_simulate::workbench::surfaces::verify::raster::seed_corner;
    use rspice_app_state::state::VerificationPage;
    use rspice_app_workbench::workbench::framework::requests::OpenInVerify;

    let mut app = RSpiceApp::test_instance();
    seed_corner(&mut app.state.model);
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Results);
    let follow = |app: &mut RSpiceApp, page, specification: Option<&str>| {
        app.state.workbench.outbox.push(OpenInVerify {
            page,
            specification: specification.map(str::to_owned),
            check: None,
        });
        app.after_contribution();
        assert_eq!(
            app.state.workbench.workspace,
            rspice_app_state::workbench::workspace::Workspace::Verify
        );
        assert_eq!(app.state.simulate.verification_page, page);
    };

    follow(&mut app, VerificationPage::Specifications, Some("GAIN"));
    assert_eq!(
        app.state.simulate.selected_specification.as_deref(),
        Some("gain")
    );

    follow(&mut app, VerificationPage::Specifications, Some("slew"));
    assert_eq!(
        app.state.simulate.selected_specification.as_deref(),
        Some("gain"),
        "a measurement with no specification selects nothing"
    );
    assert!(
        app.state
            .prompt_text()
            .is_some_and(|text| text.contains("slew")),
        "and is said"
    );

    follow(&mut app, VerificationPage::Checks, None);
}

/// A sheet's overflow finding leaves for the sheet it is about: Show first
/// opens that drawing, selects the first object outside its drawing area and
/// lands in Design, and Review all opens the review of every such object,
/// from whatever view was in front when it was followed.
#[test]
fn a_sheet_overflow_finding_shows_the_first_object_or_reviews_them_all() {
    use rspice_app_state::workbench::app_state::diagnostic_store::OverflowStep;
    use rspice_app_state::workbench::workspace::Workspace;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let mut library = Library::new("work");
    for name in ["top", "aux"] {
        let mut cell = Cell::new(name);
        cell.add_view(View::new("schematic", ViewType::Schematic));
        library.add_cell(cell);
    }
    app.state.model.library_manager.add_library(library);
    let top = CellViewRef::new("work", "top", "schematic");
    let aux = CellViewRef::new("work", "aux", "schematic");

    app.state.open_workspace_view(top.clone());
    let outside: Vec<u64> = [100, 120]
        .into_iter()
        .map(|y| {
            app.state
                .model
                .schematic
                .add_wire(vec![Point::new(-92, y), Point::new(-88, y)])
                .expect("the wire is added")
        })
        .collect();
    app.state.sync_active_schematic_to_workspace();
    let facts = app.state.slot_facts();
    app.state.model.refresh_sheet_overflow(facts);
    let verbs = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .find(|record| !record.verbs.is_empty())
        .map(|record| {
            record
                .verbs
                .iter()
                .map(|verb| verb.route.clone())
                .collect::<Vec<_>>()
        })
        .expect("the sheet's finding is published");
    let [show_first, review_all] = verbs.as_slice() else {
        panic!("the finding offers two actions: {verbs:?}");
    };
    assert!(matches!(
        show_first,
        DiagnosticRoute::SheetOverflow { cell_view, step: OverflowStep::ShowFirst, .. }
            if *cell_view == top
    ));

    app.state.open_workspace_view(aux.clone());
    app.state.workbench.activate(Workspace::Results);
    app.state
        .model
        .diagnostics
        .request_route(show_first.clone());
    apply_pending(&context(), &mut app);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        top,
        "the sheet's own drawing opens"
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    let selected: Vec<u64> = app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .wires
        .iter()
        .copied()
        .collect();
    assert!(
        selected.len() == 1 && outside.contains(&selected[0]),
        "one object outside the drawing area is selected: {selected:?}"
    );
    assert!(!app.state.sheets.drawing_sheet_overflow_open);

    app.state.open_workspace_view(aux);
    app.state
        .model
        .diagnostics
        .request_route(review_all.clone());
    apply_pending(&context(), &mut app);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        top
    );
    assert!(
        app.state.sheets.drawing_sheet_overflow_open,
        "the review of every object outside the area opens"
    );
}

/// Zener diodes with no model, drawn on two sheets of the open drawing: D1
/// and D10 on Page 2, D2, D3 and D4 on Page 1, which is in view, beside an
/// LED with no model on Page 1. Returns the zeners by name and the two
/// sheets.
fn zeners_on_two_sheets(
    app: &mut RSpiceApp,
) -> (
    std::collections::HashMap<&'static str, u64>,
    rspice_app_state::state::SheetId,
    rspice_app_state::state::SheetId,
) {
    use rspice_app_state::state::SheetDefinition;

    let mut place = |name: &'static str, variant: &str, x: i32| {
        let id = app
            .state
            .model
            .schematic
            .add_component(ComponentType::Diode, Point::new(x, 0));
        let part = app
            .state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("the diode is drawn");
        name.clone_into(&mut part.name);
        part.value.clear();
        part.symbol_variant = Some(variant.to_owned());
        (name, id)
    };
    let zeners = [
        place("D1", "zener", 0),
        place("D2", "zener", 200),
        place("D3", "zener", 400),
        place("D4", "zener", 600),
        place("D10", "zener", 800),
    ]
    .into_iter()
    .collect::<std::collections::HashMap<_, _>>();
    let led = place("D20", "led", 1000).1;
    app.state.sync_active_schematic_to_workspace();
    let key = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let management = &mut app.state.model.workspace.content.design_management;
    let first = management
        .bootstrap_for_cell_view(
            &key,
            "Page 1",
            [zeners["D2"], zeners["D3"], zeners["D4"], led],
        )
        .expect("a fresh cell view accepts its first governed sheet");
    let catalog = management
        .sheet_catalog_mut(&key)
        .expect("the sheet catalog was just created");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Page 2".to_owned(),
            },
            Some(first),
        )
        .expect("a second governed sheet inserts after the first");
    catalog
        .assign_objects(catalog.revision(), second, [zeners["D1"], zeners["D10"]])
        .expect("two zeners belong to the second page");
    catalog
        .set_active(first)
        .expect("the first page is in view");
    (zeners, first, second)
}

/// A kind of part that needs a model is one finding, however many parts it
/// counts, with Show first and Select all where other findings offer
/// Follow, then the two ways to give it one: a model the project has, or
/// the file that defines it. Show first brings forward the sheet of the first part in
/// designator order and selects it; Select all selects every part of the
/// kind on that sheet, frames them, and says how many more stand on other
/// sheets. The parts are found again when it is followed, so one given a
/// model since is left out.
#[test]
fn a_missing_model_finding_shows_the_first_part_or_selects_every_part_of_its_kind() {
    use rspice_app_state::workbench::workspace::Workspace;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let (zeners, first, second) = zeners_on_two_sheets(&mut app);
    app.state
        .check_active_cellview()
        .expect("the checks run on the drawing");
    let code = DrcViolationType::MissingModel.rule_code();
    let findings = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .filter(|record| record.canonical.code.as_ref() == code)
        .cloned()
        .collect::<Vec<_>>();
    let rows = findings
        .iter()
        .map(|record| record.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            "5 zener diodes have no model, so the design cannot run.",
            "LED D20 has no model, so the design cannot run.",
        ]
    );
    let labels = |index: usize| {
        findings[index]
            .verbs
            .iter()
            .map(|verb| verb.label.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        labels(0),
        [
            "Show first",
            "Select all",
            "Choose model\u{2026}",
            "Add model file\u{2026}"
        ]
    );
    assert_eq!(
        labels(1),
        [
            "Show first",
            "Choose model\u{2026}",
            "Add model file\u{2026}"
        ],
        "one part has nothing to select all of"
    );
    assert_eq!(
        findings[0].related_places.len(),
        4,
        "the canvas marks every other zener"
    );
    let show_first = findings[0].verbs[0].route.clone();
    let select_all = findings[0].verbs[1].route.clone();

    app.state.workbench.activate(Workspace::Results);
    app.state.model.diagnostics.request_route(show_first);
    apply_pending(&context(), &mut app);
    let selected = |app: &RSpiceApp| {
        let mut selected = app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .components
            .iter()
            .copied()
            .collect::<Vec<_>>();
        selected.sort_unstable();
        selected
    };
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert_eq!(
        rspice_app_sheets::workbench::app::actions::sheets::active_sheet_id(&app.state),
        Some(second),
        "the sheet that draws D1 is brought forward"
    );
    assert_eq!(
        selected(&app),
        [zeners["D1"]],
        "D1 comes first by designator"
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .center_request
            .is_some(),
        "and the canvas frames it"
    );

    app.state
        .model
        .activate_sheet(first, |_| {})
        .expect("Page 1 comes forward again");
    app.state.model.schematic.session.editor.selection.clear();
    app.state
        .model
        .diagnostics
        .request_route(select_all.clone());
    apply_pending(&context(), &mut app);
    assert_eq!(
        rspice_app_sheets::workbench::app::actions::sheets::active_sheet_id(&app.state),
        Some(second),
        "Select all brings the first part's sheet forward"
    );
    let mut on_second = vec![zeners["D1"], zeners["D10"]];
    on_second.sort_unstable();
    assert_eq!(
        selected(&app),
        on_second,
        "every zener on that sheet, no LED"
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .zoom_request
            .is_some()
    );
    assert_eq!(
        app.state.prompt_text(),
        Some("Selected 2 zener diodes on Page 2. 3 more are on other sheets.")
    );

    // D1 given a model since: Select all finds the parts again and leaves it
    // out, so the first is now D2, on Page 1.
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == zeners["D1"])
        .expect("D1 is drawn")
        .value = "BZX84C5V1".to_owned();
    app.state.sync_active_schematic_to_workspace();
    app.state.model.diagnostics.request_route(select_all);
    apply_pending(&context(), &mut app);
    let mut on_first = vec![zeners["D2"], zeners["D3"], zeners["D4"]];
    on_first.sort_unstable();
    assert_eq!(
        rspice_app_sheets::workbench::app::actions::sheets::active_sheet_id(&app.state),
        Some(first)
    );
    assert_eq!(selected(&app), on_first);
    assert_eq!(
        app.state.prompt_text(),
        Some("Selected 3 zener diodes on Page 1. 1 more is on another sheet.")
    );
}
