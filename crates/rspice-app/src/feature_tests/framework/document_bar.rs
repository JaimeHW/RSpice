//! The document bar: which documents each workspace's strip lists and keeps,
//! what activating, cycling and closing a tab does to them, and how the tabs
//! share the strip's width and scroll into view.

use crate::workbench::{AppState, RSpiceApp};
use rspice_app_code::workbench::chrome::document_bar::code::netlist_workspace_documents;
use rspice_app_code::workbench::documents::netlist_document::fixtures::{
    DECK_INCLUDE, seed_deck_with_include,
};
use rspice_app_state::state::{SimulationRun, ViewType};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::document_bar::*;
use rspice_app_workbench::workbench::layout::LayoutSpec;
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

fn multi_document_netlist_state() -> AppState {
    let mut state = AppState::default();
    state.workbench.workspace = Workspace::Netlist;
    seed_deck_with_include(&mut state.model, &mut state.code.netlist);
    state
}

/// A schematic's tab names its cell alone and any other view's names its
/// kind too. A cell whose name is open from two libraries names its library
/// on every view's tab, the schematic of one and the symbol of the other
/// alike, and two schematics of one cell, which would read the same, each
/// name their view. The title bar names the one in front with its view, and
/// the window its cell, each with the library where the tab has it.
#[test]
fn tabs_that_would_read_alike_name_their_library() {
    use rspice_app_design::workbench::chrome::document_bar::design::design_documents;
    use rspice_app_design::workbench::chrome::title_bar::design::{
        design_title_cell, window_title_cell,
    };
    use rspice_app_state::state::{CellViewRef, OpenCellView};

    let mut state = AppState::default();
    state.model.workspace.content.open_views = [
        ("user", "filter", "schematic"),
        ("vendor", "filter", "symbol"),
        ("user", "amp", "schematic"),
        ("user", "amp", "symbol"),
        ("user", "osc", "schematic"),
        ("user", "osc", "schematic_lvs"),
    ]
    .into_iter()
    .map(|(library, cell, view)| {
        let view_type = if view == "symbol" {
            ViewType::Symbol
        } else {
            ViewType::Schematic
        };
        OpenCellView::new(CellViewRef::new(library, cell, view), view_type)
    })
    .collect();
    let documents = design_documents(&state.model);
    let labels = documents
        .iter()
        .map(|document| document.label())
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        [
            "user/filter",
            "vendor/filter \u{b7} symbol",
            "amp",
            "amp \u{b7} symbol",
            "osc \u{b7} schematic",
            "osc \u{b7} schematic_lvs",
        ]
    );
    state.model.workspace.content.active_view = CellViewRef::new("vendor", "filter", "symbol");
    assert_eq!(
        design_title_cell(&state.model),
        "vendor/filter \u{b7} symbol"
    );
    assert_eq!(window_title_cell(&state.model), "vendor/filter");
    state.model.workspace.content.active_view = CellViewRef::new("user", "amp", "schematic");
    assert_eq!(design_title_cell(&state.model), "amp \u{b7} schematic");
    assert_eq!(window_title_cell(&state.model), "amp");
}

#[test]
fn design_strip_retains_the_single_active_cell_view() {
    assert!(!document_strip_visible(Workspace::Design, 0));
    assert!(document_strip_visible(Workspace::Design, 1));
    assert!(document_strip_visible(Workspace::Design, 2));
}

/// Models is one page, so its strip, which would hold that page's tab
/// alone, is not drawn.
#[test]
fn models_draws_no_strip_for_its_one_page() {
    assert!(!document_strip_visible(Workspace::Models, 0));
    assert!(!document_strip_visible(Workspace::Models, 1));

    let mut state = AppState::default();
    state.workbench.workspace = Workspace::Models;
    let descriptors = document_descriptors(&state);
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].id, WorkspaceDocumentId::Models);
    assert_eq!(descriptors[0].label, "Models");
    assert!(descriptors[0].open);
    assert!(!descriptors[0].closable);
}

/// Every other workspace that opens documents draws its strip from the
/// first one.
#[test]
fn a_workspace_draws_its_strip_from_its_first_document() {
    for workspace in [
        Workspace::Project,
        Workspace::Simulate,
        Workspace::Stimulus,
        Workspace::Verify,
        Workspace::Netlist,
    ] {
        assert!(!document_strip_visible(workspace, 0), "{workspace:?}");
        assert!(document_strip_visible(workspace, 1), "{workspace:?}");
        assert!(document_strip_visible(workspace, 2), "{workspace:?}");
    }
}

#[test]
fn netlist_roots_and_dependencies_are_independent_stable_tabs() {
    let mut state = multi_document_netlist_state();
    assert_eq!(
        document_descriptors(&state).len(),
        2,
        "resolved closures are available in the navigator, not opened as thousands of tabs"
    );
    rspice_app_code::workbench::documents::netlist_document::open_netlist_dependency_from_root_in(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        rspice_app_code::workbench::documents::netlist_document::NetlistRoot::Generated,
        "models/resistor.inc",
        state.workbench.messages(),
    )
    .unwrap();
    rspice_app_code::workbench::documents::netlist_document::open_netlist_dependency_from_root_in(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        rspice_app_code::workbench::documents::netlist_document::NetlistRoot::Deck,
        DECK_INCLUDE,
        state.workbench.messages(),
    )
    .unwrap();
    rspice_app_code::workbench::documents::netlist_document::open_generated_primary_in(
        &mut state.model,
        &mut state.code.netlist,
    );
    let descriptors = document_descriptors(&state);
    assert_eq!(descriptors.len(), 4);
    assert!(matches!(
        descriptors[0].id,
        WorkspaceDocumentId::NetlistGenerated(_)
    ));
    assert!(matches!(
        descriptors[1].id,
        WorkspaceDocumentId::NetlistDependency { .. }
    ));
    assert!(matches!(
        descriptors[2].id,
        WorkspaceDocumentId::NetlistOwned(_)
    ));
    assert!(matches!(
        descriptors[3].id,
        WorkspaceDocumentId::NetlistDependency { .. }
    ));
    assert!(descriptors[0].active);

    let deck_include = descriptors[3].id.clone();
    assert!(activate_document(&mut state, &deck_include));
    assert_eq!(
        state.code.netlist.front.root_kind(),
        rspice_app_code::workbench::documents::netlist_document::NetlistRoot::Deck
    );
    assert_eq!(state.code.netlist.front.include(), Some(DECK_INCLUDE));
    assert_eq!(active_document_id(&state), Some(deck_include.clone()));

    let generated_dependency = descriptors[1].id.clone();
    let documents = netlist_workspace_documents(
        state
            .code
            .netlist_tabs(&state.model, state.workbench.messages()),
    );
    assert!(close_document(
        &mut state,
        &generated_dependency,
        &documents
    ));
    assert_eq!(
        active_document_id(&state),
        Some(deck_include),
        "closing an inactive include must not switch the active editor"
    );
}

#[test]
fn registry_scopes_active_documents_by_workspace() {
    let mut registry = rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentRegistry::default();
    let dataset = rspice_app_state::product::DatasetId::new();

    registry.activate(WorkspaceDocumentId::SimulationPlan);
    registry.activate(WorkspaceDocumentId::ResultDataset(dataset));

    assert_eq!(
        registry.active(Workspace::Simulate),
        Some(&WorkspaceDocumentId::SimulationPlan)
    );
    assert_eq!(
        registry.active(Workspace::Results),
        Some(&WorkspaceDocumentId::ResultDataset(dataset))
    );
    assert!(registry.active(Workspace::Design).is_none());
}

#[test]
fn activating_a_result_document_does_not_force_design_workspace() {
    let mut state = AppState::default();
    state.workbench.workspace = Workspace::Results;
    let run = SimulationRun::new(7);
    let dataset = run.dataset_id;
    state.model.simulation.retained.runs.push(run);

    assert!(activate_document(
        &mut state,
        &WorkspaceDocumentId::ResultDataset(dataset)
    ));
    assert_eq!(state.workbench.workspace, Workspace::Results);
    assert_eq!(state.model.simulation.view.active_run_idx, Some(0));
}

/// The document bar re-activates the open document every frame. Doing so
/// must be inert for the dataset that is already active: re-selecting its
/// run resynchronizes waveforms, and the resulting data-version change
/// retires cursors, the selected trace, the active pane, and pinned
/// readouts — which would make those states impossible to hold at all.
#[test]
fn reactivating_the_active_dataset_disturbs_no_result_state() {
    let mut state = AppState::default();
    state.workbench.workspace = Workspace::Results;
    let mut first = SimulationRun::new(1);
    first.add_analysis(rspice_app_state::state::AnalysisResult::new(
        1,
        rspice_app_state::state::AnalysisType::Transient,
        "TRAN",
    ));
    first.add_analysis(rspice_app_state::state::AnalysisResult::new(
        2,
        rspice_app_state::state::AnalysisType::Ac,
        "AC",
    ));
    let dataset = first.dataset_id;
    state.model.simulation.retained.runs = vec![first].into();
    assert!(state.model.simulation.select_run(0));
    assert!(state.model.simulation.select_analysis(1));
    let version = state.model.simulation.view.data_version;

    for _ in 0..3 {
        assert!(activate_document_by_id(
            &mut state,
            &WorkspaceDocumentId::ResultDataset(dataset)
        ));
    }

    assert_eq!(
        state.model.simulation.view.data_version, version,
        "re-activating the active dataset must not advance the data version"
    );
    assert_eq!(
        state.model.simulation.view.active_analysis_idx,
        Some(1),
        "re-activation must not snap the analysis selection back to the first"
    );
}

/// Simulate lists no document: its pages are its navigator's rows. It used
/// to list one, the plan, that the strip hid because it stood alone, so the
/// window session held a document nothing could open, close or save.
#[test]
fn the_simulate_workspace_lists_no_document() {
    let mut state = AppState::default();
    state.workbench.workspace = Workspace::Simulate;
    assert!(available_documents_for_workspace(&state, Workspace::Simulate).is_empty());
}

/// A Design session with the top schematic and `extra` further schematics
/// open, then a Verilog-A module, which is the active document.
#[cfg(not(target_arch = "wasm32"))]
fn design_session(extra: usize) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    for index in 0..extra {
        open_new_view(
            &mut app,
            &format!("stage_{index}"),
            "schematic",
            ViewType::Schematic,
        );
    }
    open_new_view(&mut app, "testdev", "veriloga", ViewType::VerilogA);
    app
}

/// Give the project's root library `view` of `cell` and open it: a tab whose
/// view no library holds can be neither shown nor closed.
#[cfg(not(target_arch = "wasm32"))]
fn open_new_view(app: &mut RSpiceApp, cell: &str, view: &str, view_type: ViewType) {
    use rspice_app_state::state::{Cell, CellViewRef, View};

    let model = &mut app.state.model;
    let name = model.workspace.content.project.root_library.clone();
    let library = model
        .library_manager
        .get_library_mut(&name)
        .expect("the root library");
    if library.get_cell(cell).is_none() {
        library.add_cell(Cell::new(cell));
    }
    library
        .get_cell_mut(cell)
        .expect("the cell")
        .add_view(View::new(view, view_type));
    model
        .workspace
        .open_view(CellViewRef::new(&name, cell, view), view_type);
}

/// Draw the strip alone across a 1440 pt window, as `frame::show` does.
#[cfg(not(target_arch = "wasm32"))]
fn strip_frame(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    strip_frame_across(ctx, app, events, 1440.0)
}

/// Draw the strip alone across a window `width` wide.
#[cfg(not(target_arch = "wasm32"))]
fn strip_frame_across(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    events: Vec<egui::Event>,
    width: f32,
) -> egui::FullOutput {
    let size = egui::vec2(width, 900.0);
    ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |ui| {
            let layout = LayoutSpec::resolve(size.x, size.y, &app.state.workbench);
            show(ui, app, layout);
        },
    )
}

/// A press on a tab opens its document and leaves keyboard focus where it
/// was. Taking focus on a press painted the keyboard focus ring around
/// every tab the pointer chose.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_pressed_tab_activates_without_taking_keyboard_focus() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = design_session(0);
    let top = app.state.model.workspace.content.open_views[0]
        .reference
        .clone();
    assert_ne!(app.state.model.workspace.content.active_view, top);
    strip_frame(&ctx, &mut app, Vec::new());

    // The top schematic is the first tab, at the strip's left edge.
    let at = egui::pos2(12.0, 15.0);
    strip_frame(
        &ctx,
        &mut app,
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    strip_frame(
        &ctx,
        &mut app,
        vec![egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    strip_frame(&ctx, &mut app, Vec::new());

    assert_eq!(app.state.model.workspace.content.active_view, top);
    assert_eq!(ctx.memory(|memory| memory.focused()), None);
}

/// The active tab is scrolled into view when the strip holds more tabs
/// than it can show. With the overflow menu gone, a document activated
/// off the strip's edge would otherwise have no visible tab.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_active_tab_past_the_strips_edge_is_scrolled_into_view() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = design_session(30);

    let nodes = settled_strip(&ctx, &mut app);
    let active = nodes
        .iter()
        .find(|node| node.role() == egui::accesskit::Role::Tab && node.is_selected() == Some(true))
        .and_then(egui::accesskit::Node::bounds)
        .expect("the active tab is in the tree");
    let button = hidden_button(&nodes)
        .and_then(egui::accesskit::Node::bounds)
        .expect("tabs are out of view, so the strip lists them");
    assert!(
        active.x0 >= 0.0 && active.x1 <= button.x0 + 0.5,
        "the active tab spans {}..{}, outside the tabs' track 0..{}",
        active.x0,
        active.x1,
        button.x0
    );
}

/// A finger hovers nowhere, so on touch an unsaved tab shows its close at
/// all times with its dot just before it, where a mouse sees the dot alone
/// until it points at the tab. A tap on the dot opens the tab and closes
/// nothing; a tap on the close closes it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn on_touch_an_unsaved_tab_shows_its_close_beside_its_dot() {
    use egui::epaint::Shape;

    /// The closes and dots `shape` paints inside `tab`.
    fn marks(
        shape: &Shape,
        tab: egui::Rect,
        closes: &mut Vec<egui::Rect>,
        dots: &mut Vec<egui::Pos2>,
    ) {
        match shape {
            Shape::Text(text) if text.galley.text() == "\u{d7}" => {
                let bounds = text.visual_bounding_rect();
                if tab.contains(bounds.center()) {
                    closes.push(bounds);
                }
            }
            Shape::Circle(circle) if tab.contains(circle.center) => dots.push(circle.center),
            Shape::Vec(shapes) => {
                for shape in shapes {
                    marks(shape, tab, closes, dots);
                }
            }
            _ => {}
        }
    }
    /// Settle the strip and return the unsaved tab's bounds and the closes
    /// and dots painted inside it.
    fn unsaved_tab(
        ctx: &egui::Context,
        app: &mut RSpiceApp,
    ) -> (egui::Rect, Vec<egui::Rect>, Vec<egui::Pos2>) {
        let nodes = settled_strip(ctx, app);
        let bounds = tab_nodes(&nodes)
            .into_iter()
            .find(|node| node.description() == Some("Unsaved changes. Press Delete to close."))
            .and_then(egui::accesskit::Node::bounds)
            .expect("the unsaved tab is in view");
        let tab = egui::Rect::from_min_max(
            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
        );
        let output = strip_frame(ctx, app, Vec::new());
        let (mut closes, mut dots) = (Vec::new(), Vec::new());
        for clipped in &output.shapes {
            marks(&clipped.shape, tab, &mut closes, &mut dots);
        }
        (tab, closes, dots)
    }
    fn tap(ctx: &egui::Context, app: &mut RSpiceApp, at: egui::Pos2) {
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        strip_frame(ctx, app, vec![egui::Event::PointerMoved(at), press(true)]);
        strip_frame(ctx, app, vec![press(false), egui::Event::PointerGone]);
        strip_frame(ctx, app, Vec::new());
    }

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    // A schematic holds unsaved changes, behind the top one.
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    let top = app.state.model.workspace.content.active_view.clone();
    let mut cell = rspice_app_state::state::Cell::new("stage");
    cell.add_view(rspice_app_state::state::View::new(
        "schematic",
        ViewType::Schematic,
    ));
    app.state
        .model
        .library_manager
        .get_library_mut(&top.library)
        .expect("the project's library")
        .add_cell(cell);
    let unsaved = rspice_app_state::state::CellViewRef::new(&top.library, "stage", "schematic");
    app.state.open_workspace_view(unsaved.clone());
    app.state.model.mark_active_drawing(true);
    assert!(activate_document(
        &mut app.state,
        &WorkspaceDocumentId::CellView(top)
    ));
    let unsaved_id = WorkspaceDocumentId::CellView(unsaved.clone());
    let is_open = |app: &RSpiceApp| {
        visible_documents(&app.state)
            .iter()
            .any(|document| document.id == unsaved_id)
    };

    // A mouse that points nowhere sees the dot alone.
    let (_, closes, dots) = unsaved_tab(&ctx, &mut app);
    assert!(
        closes.is_empty(),
        "under a mouse the close waits for the pointer: {closes:?}"
    );
    assert_eq!(dots.len(), 1, "the tab is marked unsaved");

    // A finger sees the close, and the dot before it.
    rspice_app_workbench::ui::Theme::default().apply_for_pointer(&ctx, true);
    let (tab, closes, dots) = unsaved_tab(&ctx, &mut app);
    let ([close], [dot]) = (closes.as_slice(), dots.as_slice()) else {
        panic!("on touch the tab shows one close and one dot: {closes:?}, {dots:?}");
    };
    assert!(
        dot.x < close.left(),
        "the dot {dot:?} stands before the close {close:?}"
    );

    tap(&ctx, &mut app, *dot);
    assert!(is_open(&app), "a tap on the dot closed the tab {tab:?}");
    assert_eq!(
        app.state.model.workspace.content.active_view, unsaved,
        "a tap on the dot opens the tab"
    );

    let (_, closes, _) = unsaved_tab(&ctx, &mut app);
    tap(&ctx, &mut app, closes[0].center());
    assert!(!is_open(&app), "a tap on the close closes the tab");
}

/// Frame the strip until its scroll has settled, and return what the last
/// frame named for a screen reader.
#[cfg(not(target_arch = "wasm32"))]
fn settled_strip(ctx: &egui::Context, app: &mut RSpiceApp) -> Vec<egui::accesskit::Node> {
    settled_strip_across(ctx, app, 1440.0)
}

/// [`settled_strip`] across a window `width` wide.
#[cfg(not(target_arch = "wasm32"))]
fn settled_strip_across(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    width: f32,
) -> Vec<egui::accesskit::Node> {
    let mut output = strip_frame_across(ctx, app, Vec::new(), width);
    // The scroll animates; give it the frames it takes.
    for _ in 0..60 {
        output = strip_frame_across(ctx, app, Vec::new(), width);
    }
    output
        .platform_output
        .accesskit_update
        .expect("accessibility tree")
        .nodes
        .into_iter()
        .map(|(_, node)| node)
        .collect()
}

/// What a screen reader calls `node`: a label, or a plain label's text.
#[cfg(not(target_arch = "wasm32"))]
fn name(node: &egui::accesskit::Node) -> Option<&str> {
    node.label().or_else(|| node.value())
}

#[cfg(not(target_arch = "wasm32"))]
fn hidden_button(nodes: &[egui::accesskit::Node]) -> Option<&egui::accesskit::Node> {
    nodes.iter().find(|node| {
        name(node).is_some_and(|label| {
            label.ends_with(" more open documents") || label == "1 more open document"
        })
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn tab_nodes(nodes: &[egui::accesskit::Node]) -> Vec<&egui::accesskit::Node> {
    nodes
        .iter()
        .filter(|node| node.role() == egui::accesskit::Role::Tab)
        .collect()
}

/// The Netlist page with a tab of each kind: the generated netlist, a deck,
/// the deck's include and the last manual run's input.
#[cfg(not(target_arch = "wasm32"))]
fn netlist_session_of_every_tab() -> RSpiceApp {
    use rspice_app_code::workbench::documents::netlist_document::{
        NetlistRoot, open_netlist_dependency_from_root_in, open_run_deck_snapshot_in,
    };
    let mut app = RSpiceApp::test_instance();
    app.state = multi_document_netlist_state();
    let state = &mut app.state;
    open_netlist_dependency_from_root_in(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        NetlistRoot::Deck,
        DECK_INCLUDE,
        state.workbench.messages(),
    )
    .expect("the deck's include opens");
    state.runs.manual_run.last_run_buffer = Some("ran\nR1 1 0 1k\n.op\n.end\n".into());
    state.runs.manual_run.last_run_id = Some(3);
    assert!(open_run_deck_snapshot_in(
        &mut state.model,
        &mut state.code.netlist,
        &state.runs
    ));
    app
}

/// Results with a retained run, whose tab is pinned, and a saved result
/// document.
#[cfg(not(target_arch = "wasm32"))]
fn results_session_of_runs_and_a_document() -> RSpiceApp {
    use rspice_app_results::workbench::documents::result_document::create_document;
    use rspice_app_state::state::{
        AnalysisResult, AnalysisType, RetainedTrace, SimulationRunLifecycle,
    };
    let mut app = RSpiceApp::test_instance();
    let runs = (1..=1)
        .map(|id| {
            let mut run = SimulationRun::new(id);
            run.lifecycle = SimulationRunLifecycle::Completed;
            run.add_analysis(
                AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
                    RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0], "#fff"),
                ]),
            );
            run
        })
        .collect::<Vec<_>>();
    let dataset = runs[0].dataset_id;
    app.state.model.simulation.retained.runs = runs.into();
    assert!(app.state.model.simulation.select_run(0));
    assert!(app.state.model.simulation.select_analysis(0));
    app.state.results.create_result_document = create_document::draft_over(
        app.state.results_reads(),
        "Review".to_owned(),
        Some(dataset),
        "viewer-waveform".to_owned(),
        rspice_results::document_creation::ResultDocumentLayout::SinglePane,
    );
    create_document::commit(&mut app.state.results_parts()).expect("the document is saved");
    app.state.workbench.activate(Workspace::Results);
    app
}

/// A tab that offers a close closes, and one that offers none does not:
/// the strip's spoken "Press Delete to close." and the close answer one
/// rule, on the Netlist page's tabs of every kind and on Results', whose
/// run tab is pinned and offers no close.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_tab_offering_a_close_closes() {
    let mut answers = Vec::new();
    for session in [
        netlist_session_of_every_tab as fn() -> RSpiceApp,
        results_session_of_runs_and_a_document,
    ] {
        let count = visible_documents(&session().state).len();
        for index in 0..count {
            let ctx = egui::Context::default();
            rspice_app_workbench::ui::Theme::default().apply(&ctx);
            ctx.enable_accesskit();
            let mut app = session();
            let nodes = settled_strip(&ctx, &mut app);
            let documents = visible_documents(&app.state);
            let label = documents[index].label();
            let read_only = format!("{label}, read-only");
            let tab = tab_nodes(&nodes)
                .into_iter()
                .find(|tab| name(tab) == Some(label.as_str()) || name(tab) == Some(&read_only))
                .unwrap_or_else(|| panic!("{label} has a tab"));
            let offers = tab
                .description()
                .is_some_and(|said| said.ends_with("Press Delete to close."));
            let closes = close_document(&mut app.state, &documents[index].id, &documents);
            assert_eq!(
                offers, closes,
                "{label}: offers a close {offers}, closes {closes}"
            );
            answers.push((documents[index].id.clone(), closes));
        }
    }
    let pinned = answers
        .iter()
        .filter(|(id, _)| matches!(id, WorkspaceDocumentId::ResultDataset(_)))
        .collect::<Vec<_>>();
    assert_eq!(pinned.len(), 1, "{answers:?}");
    assert!(pinned.iter().all(|(_, closes)| !closes), "{answers:?}");
    assert_eq!(
        answers.iter().filter(|(_, closes)| *closes).count(),
        answers.len() - 1,
        "every tab but the run's closes: {answers:?}"
    );
}

/// Tabs are one width whatever they name. Too many for the window at that
/// width, they shrink together until they fit, so every one stays in view and
/// nothing is offered as hidden. The active one is as wide as the rest.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tabs_are_one_width_and_shrink_together_before_the_strip_scrolls() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = design_session(15);

    let nodes = settled_strip(&ctx, &mut app);
    let tabs = tab_nodes(&nodes);
    assert_eq!(tabs.len(), 17);
    let expected = 1440.0 / 17.0;
    for tab in &tabs {
        let bounds = tab.bounds().expect("a tab has bounds");
        assert!(
            (bounds.x1 - bounds.x0 - expected).abs() < 0.1,
            "{:?} is {} pt wide, not {expected}",
            name(tab),
            bounds.x1 - bounds.x0
        );
    }
    for tab in &tabs {
        let bounds = tab.bounds().expect("a tab has bounds");
        assert!(
            bounds.x0 >= 0.0 && bounds.x1 <= 1440.5,
            "{:?} spans {}..{}",
            tab.label(),
            bounds.x0,
            bounds.x1
        );
    }
    assert!(hidden_button(&nodes).is_none(), "nothing is hidden");
}

/// Closed with the pointer, a tab gives its place to the next one, whose
/// close comes under the pointer, so several close one after another without
/// moving it. Once the pointer leaves the strip, the tabs left share it again.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn several_tabs_close_one_after_another_without_moving_the_pointer() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = design_session(13);
    let nodes = settled_strip(&ctx, &mut app);
    let tabs = tab_nodes(&nodes);
    assert_eq!(tabs.len(), 15);
    // The fifth from the left: the tree lists them in no such order.
    let mut bounds: Vec<_> = tabs.iter().filter_map(|tab| tab.bounds()).collect();
    bounds.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    let bounds = bounds[4];
    // The middle of the 16 pt box 4 pt from the tab's right edge.
    let at = egui::pos2(
        bounds.x1 as f32 - 12.0,
        (bounds.y0 + bounds.y1) as f32 * 0.5,
    );
    let front = app.state.model.workspace.content.active_view.clone();
    for left in [14, 13, 12] {
        for pressed in [true, false] {
            let mut events = vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }];
            if pressed {
                events.insert(0, egui::Event::PointerMoved(at));
            }
            strip_frame(&ctx, &mut app, events);
        }
        assert_eq!(visible_documents(&app.state).len(), left);
        // The next tab stands under the pointer a frame later, which is when
        // egui can tell that a press hits it.
        strip_frame(&ctx, &mut app, Vec::new());
        assert_eq!(
            app.state.model.workspace.content.active_view, front,
            "the document in front stays there"
        );
    }
    let strip_end = |nodes: &[egui::accesskit::Node]| {
        tab_nodes(nodes)
            .iter()
            .filter_map(|tab| tab.bounds())
            .map(|bounds| bounds.x1)
            .fold(0.0, f64::max)
    };
    let held = strip_end(&settled_strip(&ctx, &mut app));
    assert!(
        held < 1300.0,
        "the tabs end at {held}, held under the pointer"
    );
    strip_frame(
        &ctx,
        &mut app,
        vec![egui::Event::PointerMoved(egui::pos2(700.0, 400.0))],
    );
    let shared = strip_end(&settled_strip(&ctx, &mut app));
    assert!((shared - 1440.0).abs() < 0.5, "the tabs end at {shared}");
}

/// A design of seven blocks with each block's schematic and symbol open
/// after the top schematic: fifteen documents, the top one active.
#[cfg(not(target_arch = "wasm32"))]
fn block_session() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    let top = app.state.model.workspace.content.active_view.clone();
    for cell in [
        "class_ab", "opamp", "trim", "bandgap", "slice", "ldo", "refbuf",
    ] {
        open_new_view(&mut app, cell, "schematic", ViewType::Schematic);
        open_new_view(&mut app, cell, "symbol", ViewType::Symbol);
    }
    app.state.model.workspace.content.active_view = top;
    app
}

/// Crowded past the tabs' narrowest, the strip shows as many whole tabs as
/// it holds, and those in view reach "+N", which counts the rest.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_crowded_strip_fills_with_whole_tabs_up_to_the_hidden_tabs_button() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = block_session();

    let nodes = settled_strip_across(&ctx, &mut app, 981.0);
    let tabs = tab_nodes(&nodes);
    assert_eq!(tabs.len(), 15);
    let button = hidden_button(&nodes).expect("fifteen tabs overflow 981 pt");
    let track_end = button.bounds().expect("the button has bounds").x0;
    let in_view = tabs
        .iter()
        .filter_map(|tab| tab.bounds())
        .filter(|bounds| bounds.x0 >= -0.5 && bounds.x1 <= track_end + 0.5)
        .collect::<Vec<_>>();
    let whole = in_view.len();
    assert_eq!(
        whole,
        (track_end / f64::from(TAB_MIN_WIDTH)) as usize,
        "whole tabs in view"
    );
    // The tabs in view reach "+N": no band of empty strip stands before it.
    let end = in_view.iter().map(|bounds| bounds.x1).fold(0.0, f64::max);
    assert!(
        (track_end - end).abs() < 1.0,
        "the tabs end at {end}, \"+N\" starts at {track_end}"
    );
    assert_eq!(
        name(button),
        Some(format!("{} more open documents", 15 - whole).as_str())
    );
}

/// A tab too narrow for its name keeps its kind whole and the start of its
/// cell name, and its library goes first: a block open from two libraries reads
/// "band…" and "band… · symbol" twice, not the library's first characters
/// or a kind cut short.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_crowded_strip_cuts_a_tabs_name_and_keeps_its_kind_whole() {
    use rspice_app_state::state::CellViewRef;

    fn painted(shape: &egui::epaint::Shape, texts: &mut Vec<String>) {
        match shape {
            egui::epaint::Shape::Text(shape) => texts.push(shape.galley.text().to_owned()),
            egui::epaint::Shape::Vec(shapes) => {
                shapes.iter().for_each(|shape| painted(shape, texts));
            }
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    let library = app
        .state
        .model
        .workspace
        .content
        .project
        .root_library
        .clone();
    let top = app.state.model.workspace.content.active_view.clone();
    for (from, view, view_type) in [
        (library.as_str(), "schematic", ViewType::Schematic),
        (library.as_str(), "symbol", ViewType::Symbol),
        ("vendor", "symbol", ViewType::Symbol),
    ] {
        app.state
            .model
            .workspace
            .open_view(CellViewRef::new(from, "bandgap_reference", view), view_type);
    }
    app.state.model.workspace.content.active_view = top;
    strip_frame_across(&ctx, &mut app, Vec::new(), 1440.0);

    assert_eq!(visible_documents(&app.state).len(), 4);
    let width = 4.0 * 130.0;
    let mut output = strip_frame_across(&ctx, &mut app, Vec::new(), width);
    for _ in 0..60 {
        output = strip_frame_across(&ctx, &mut app, Vec::new(), width);
    }
    let mut texts = Vec::new();
    for clipped in &output.shapes {
        painted(&clipped.shape, &mut texts);
    }
    let cut = texts
        .iter()
        .filter(|text| text.contains('\u{2026}'))
        .collect::<Vec<_>>();
    assert_eq!(cut.len(), 3, "the block's three tabs are cut: {texts:?}");
    for text in &cut {
        let (kept, rest) = text.split_once('\u{2026}').expect("an ellipsis");
        assert!(
            kept.chars().count() >= 4 && "bandgap_reference".starts_with(kept),
            "{text} keeps the cell name's start, not its library's"
        );
        assert!(
            rest.is_empty() || rest == " \u{b7} symbol",
            "{text} keeps its kind whole"
        );
    }
    assert_eq!(
        cut.iter()
            .filter(|text| text.ends_with(" \u{b7} symbol"))
            .count(),
        2,
        "{cut:?}"
    );
}

/// The narrow strip of a design whose tabs named their kind with an icon
/// showed eight tabs across 821 pt before "+3". Named in words, a schematic
/// by its cell alone, at least as many show, and where some go to "+N" the
/// tabs in view reach it, with no band of empty strip before it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_narrow_strip_shows_as_many_tabs_as_it_did_with_icons() {
    use rspice_app_state::state::CellViewRef;

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    let library = app
        .state
        .model
        .workspace
        .content
        .project
        .root_library
        .clone();
    let top = app.state.model.workspace.content.active_view.clone();
    for (from, cell, view) in [
        (library.as_str(), "filter", "schematic"),
        ("vendor", "filter", "symbol"),
        (library.as_str(), "amp", "schematic"),
        (library.as_str(), "amp", "symbol"),
        (library.as_str(), "bandgap", "schematic"),
        (library.as_str(), "ldo", "schematic"),
        (library.as_str(), "refbuf", "schematic"),
        (library.as_str(), "class_ab", "schematic"),
        (library.as_str(), "slice", "schematic"),
        (library.as_str(), "trim", "symbol"),
    ] {
        let view_type = if view == "symbol" {
            ViewType::Symbol
        } else {
            ViewType::Schematic
        };
        app.state
            .model
            .workspace
            .open_view(CellViewRef::new(from, cell, view), view_type);
    }
    app.state.model.workspace.content.active_view = top;

    let nodes = settled_strip_across(&ctx, &mut app, 821.0);
    let tabs = tab_nodes(&nodes);
    assert_eq!(tabs.len(), 11);
    let button = hidden_button(&nodes);
    let track_end = button.map_or(821.0, |button| {
        button.bounds().expect("the button has bounds").x0
    });
    let whole = tabs
        .iter()
        .filter_map(|tab| tab.bounds())
        .filter(|bounds| bounds.x0 >= -0.5 && bounds.x1 <= track_end + 0.5)
        .collect::<Vec<_>>();
    assert!(whole.len() >= 8, "{} whole tabs in view", whole.len());
    if button.is_some() {
        let end = whole.iter().map(|bounds| bounds.x1).fold(0.0, f64::max);
        assert!(
            (track_end - end).abs() < 1.0,
            "the tabs end at {end}, \"+N\" starts at {track_end}"
        );
    }
}

/// Every tab stands on the strip's top, the row under the toolbar's line,
/// and runs down to its hairline: no strip shows above a tab.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_tab_stands_on_the_strips_top() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = design_session(2);
    let height = LayoutSpec::resolve(1440.0, 900.0, &app.state.workbench).document_bar_height;

    let nodes = settled_strip(&ctx, &mut app);
    let tabs = tab_nodes(&nodes);
    assert_eq!(tabs.len(), 4);
    for tab in tabs {
        let bounds = tab.bounds().expect("a tab has bounds");
        assert_eq!(
            (bounds.y0, bounds.y1),
            (0.0, f64::from(height)),
            "{:?} spans the strip's rows {}..{}",
            name(tab),
            bounds.y0,
            bounds.y1
        );
    }
}

/// Past the floor, the strip scrolls and "+N" counts exactly the tabs out
/// of view; choosing one from its menu opens that document.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_hidden_tabs_button_lists_the_tabs_out_of_view_and_opens_one() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = design_session(30);
    let top = app.state.model.workspace.content.open_views[0]
        .reference
        .clone();

    let nodes = settled_strip(&ctx, &mut app);
    let button = hidden_button(&nodes).expect("thirty-two tabs overflow 1440 pt");
    let track_end = button.bounds().expect("the button has bounds").x0;
    let out_of_view = tab_nodes(&nodes)
        .into_iter()
        .filter(|tab| {
            let bounds = tab.bounds().expect("a tab has bounds");
            bounds.x0 < -0.5 || bounds.x1 > track_end + 0.5
        })
        .count();
    assert!(out_of_view > 0);
    assert_eq!(
        name(button),
        Some(format!("{out_of_view} more open documents").as_str())
    );

    let press = |ctx: &egui::Context, app: &mut RSpiceApp, at: egui::Pos2| {
        strip_frame(
            ctx,
            app,
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        strip_frame(
            ctx,
            app,
            vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        )
    };
    let bounds = button.bounds().expect("the button has bounds");
    let at = egui::pos2(
        ((bounds.x0 + bounds.x1) * 0.5) as f32,
        ((bounds.y0 + bounds.y1) * 0.5) as f32,
    );
    press(&ctx, &mut app, at);
    let row = strip_frame(&ctx, &mut app, Vec::new())
        .platform_output
        .accesskit_update
        .expect("accessibility tree")
        .nodes
        .into_iter()
        .map(|(_, node)| node)
        .find(|node| node.role() != egui::accesskit::Role::Tab && name(node) == Some("top"))
        .expect("the scrolled-out first tab is in the menu");
    let bounds = row.bounds().expect("the menu row has bounds");
    let at = egui::pos2(
        ((bounds.x0 + bounds.x1) * 0.5) as f32,
        ((bounds.y0 + bounds.y1) * 0.5) as f32,
    );
    press(&ctx, &mut app, at);
    assert_eq!(app.state.model.workspace.content.active_view, top);

    let nodes = settled_strip(&ctx, &mut app);
    let first = tab_nodes(&nodes)
        .into_iter()
        .find(|tab| name(tab) == Some("top"))
        .and_then(egui::accesskit::Node::bounds)
        .expect("the opened document has a tab");
    assert!(
        first.x0 >= -0.5,
        "the opened document's tab scrolled into view"
    );
}

/// A session whose Simulate tab was a retired setup document opens with no
/// tab, as Simulate keeps none.
///
/// The registry is where an activated document identity was written, so a
/// reader upgrading across the deletion has one in their session file.
/// `ron` refuses an unknown enum variant outright and
/// `restore_eframe_session` discards the whole AppState on any error, so
/// the retired identity is read and dropped rather than refused, and
/// Simulate, whose pages are its navigator's rows, opens on no document.
#[test]
fn a_session_naming_the_retired_setup_document_opens_with_no_tab() {
    const SESSION: &str = r#"(
        active: {
            Simulate: AnalysisSetup("9f1b6f6c-0f1a-4f2e-9c6d-2a1b3c4d5e6f"),
            Models: Models,
        },
        closed: [AnalysisSetup("9f1b6f6c-0f1a-4f2e-9c6d-2a1b3c4d5e6f")],
    )"#;

    let registry: rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentRegistry =
        ron::from_str(SESSION).expect("a retired identity costs the reader nothing");
    assert!(
        registry.active(Workspace::Simulate).is_none(),
        "the retired identity is dropped, not restored"
    );
    assert_eq!(
        registry.active(Workspace::Models),
        Some(&WorkspaceDocumentId::Models),
        "its neighbours in the same session survive it"
    );

    let mut state = AppState::default();
    state.workbench.workspace = Workspace::Simulate;
    state.workbench.documents = registry;
    assert_eq!(active_document_id(&state), None);
}

/// A strip of two hundred tabs lists each workspace's documents a few times
/// a frame, not once or twice a tab, and lays out only the tabs it shows:
/// those in view, the active one among them.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_strip_of_two_hundred_tabs_lists_its_documents_once_and_draws_only_what_it_shows() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = design_session(200);
    // The active tab scrolls into view over the first frames.
    for _ in 0..60 {
        strip_frame(&ctx, &mut app, Vec::new());
    }

    DOCUMENT_LISTS.with(|lists| lists.set(0));
    TABS_LAID_OUT.with(|tabs| tabs.set(0));
    let output = strip_frame(&ctx, &mut app, Vec::new());
    let lists = DOCUMENT_LISTS.with(std::cell::Cell::get);
    let laid_out = TABS_LAID_OUT.with(std::cell::Cell::get);

    // Keeping the registry asks every workspace once; the strip asks its
    // own three times more.
    assert_eq!(
        lists,
        Workspace::ALL.len() + 4,
        "documents listed in one frame"
    );
    let in_view = (1440.0 / TAB_MIN_WIDTH).ceil() as usize + 1;
    assert!(
        (1..=in_view).contains(&laid_out),
        "{laid_out} of 202 tabs laid out; at most {in_view} fit in view"
    );
    fn says(shape: &egui::epaint::Shape, text: &str) -> bool {
        match shape {
            egui::epaint::Shape::Text(shape) => shape.galley.text().contains(text),
            egui::epaint::Shape::Vec(shapes) => shapes.iter().any(|shape| says(shape, text)),
            _ => false,
        }
    }
    // The active tab, the one Verilog-A view, shows its name.
    assert!(
        output
            .shapes
            .iter()
            .any(|clipped| says(&clipped.shape, "testdev")),
        "the active tab is drawn"
    );
}
