//! The design navigator drawn through the design context a whole application
//! lends, or through the whole frame: the hierarchy tree, the library rows and
//! what their gestures open.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::navigator::lists::NavigatorList;
use rspice_app_design::workbench::design::navigator::tests::{
    add_master, announced_name, click_events, key_event, painted_runs, painted_text, placed, port,
    run_rect,
};
use rspice_app_design::workbench::design::navigator::*;
use rspice_app_state::state::{
    CellViewRef, ComponentType, InstancePath, PortDirection, SchematicState,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::framework::requests::FocusNavigatorSearch;
use rspice_app_workbench::workbench::state::navigator_tree::NavigatorTreeNode;
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

/// A design that recurses. The root places `XA` of `work/child`, and
/// `work/child` places a leaf beside a second instance of the root cell — so
/// `/XA/XLOOP` is the occurrence the resolver refuses to descend.
pub(super) fn recursive_design() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let root = app.state.model.workspace.content.active_view.clone();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(placed(101, "XA", "work", "child"));
    app.state.sync_active_schematic_to_workspace();

    let mut child = SchematicState::default();
    let components = &mut child.document_mut_for_test().components;
    components.push(placed(201, "XLEAF", "work", "leaf"));
    components.push(placed(202, "XLOOP", &root.library, &root.cell));
    add_master(&mut app.state.model, "work", "child", child);
    add_master(
        &mut app.state.model,
        "work",
        "leaf",
        SchematicState::default(),
    );
    app
}

/// A design whose active cell view holds two sheets: the named source `VIN`
/// on the sheet the session is on, `VBIAS` on the one it is not.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn two_sheet_named_signals() -> RSpiceApp {
    use rspice_app_state::state::SheetDefinition;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let components = &mut app.state.model.schematic.document_mut_for_test().components;
    for (id, name) in [(301, "VIN"), (302, "VBIAS")] {
        let mut source = rspice_app_state::state::Component::new(
            id,
            ComponentType::VoltageSource,
            rspice_app_state::state::Point::new(20, 20),
        );
        source.name = name.to_owned();
        components.push(source);
    }
    app.state.sync_active_schematic_to_workspace();

    let workspace = &mut app.state.model.workspace.content;
    let key = workspace.active_schematic_reference().key();
    let first = workspace
        .design_management
        .bootstrap_for_cell_view(&key, "Input stage", [301, 302])
        .expect("the fixture cell view takes a sheet catalog");
    let catalog = workspace
        .design_management
        .sheet_catalog_mut(&key)
        .expect("the catalog was just bootstrapped");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Output stage".to_owned(),
            },
            Some(first),
        )
        .expect("a second sheet");
    catalog
        .assign_objects(catalog.revision(), second, [302])
        .expect("the off-sheet source takes its assignment");
    catalog
        .set_active(first)
        .expect("the first sheet is active");
    app
}

/// A cell whose interface is declared out of document order: the pin the
/// contract puts second is the one drawn first.
pub(super) fn interface_design() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let components = &mut app.state.model.schematic.document_mut_for_test().components;
    for (id, name, order, direction) in [
        (401, "BETA", 2, PortDirection::In),
        (402, "ALPHA", 1, PortDirection::In),
        (403, "GAMMA", 3, PortDirection::Out),
    ] {
        components.push(port(
            id,
            name,
            Some(order),
            direction,
            "carries the proving signal",
        ));
    }
    app.state.sync_active_schematic_to_workspace();
    app
}

/// What the search field says while it is empty, which is what it is called.
pub(super) const SEARCH_HINT: &str = "Find part, net or port\u{2026}";

/// The navigator held open across frames, so a press and the frame that reads
/// it belong to one session.
///
/// A disclosure is only worth anything if it survives the frame it was set in,
/// and a case that wrote the persisted flag itself would prove nothing about
/// the row the reader actually presses.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct NavigatorPanel {
    pub(super) ctx: egui::Context,
    pub(super) app: RSpiceApp,
    /// The dock's height, which is what decides whether the lists scroll.
    height: f32,
    /// Every control the frame announced: what it says, where it is, and the
    /// disclosure position it publishes.
    pub(super) controls: Vec<(String, egui::Rect, Option<bool>)>,
    /// Every run of text the frame painted.
    pub(super) runs: Vec<(String, egui::Rect, egui::Color32)>,
    /// What the keyboard is on, as the accessibility tree reports it.
    focus: Option<String>,
    /// Which traversal keys were still in the input once the panel had run:
    /// the whole of the panel's consumption contract, read from the outside.
    survived: Vec<egui::Key>,
}

/// The keys a rail may claim, and the one it must not.
#[cfg(not(target_arch = "wasm32"))]
const TRAVERSAL_KEYS: [egui::Key; 7] = [
    egui::Key::ArrowUp,
    egui::Key::ArrowDown,
    egui::Key::ArrowLeft,
    egui::Key::ArrowRight,
    egui::Key::Home,
    egui::Key::End,
    egui::Key::Escape,
];

#[cfg(not(target_arch = "wasm32"))]
impl NavigatorPanel {
    /// The panel at a height all its rows fit in, so a case that is not about
    /// scrolling never has to think about it.
    pub(super) fn open(app: RSpiceApp) -> Self {
        Self::open_within(app, 1600.0)
    }

    /// The panel in a dock of `height`, for the cases that are.
    pub(super) fn open_within(app: RSpiceApp, height: f32) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut panel = Self {
            ctx,
            app,
            height,
            controls: Vec::new(),
            runs: Vec::new(),
            focus: None,
            survived: Vec::new(),
        };
        // Twice: the first pass builds the font set and the second lays out
        // against it, and a band measured before the fonts exist is not the
        // band the header ends up in.
        panel.pass(Vec::new());
        panel.pass(Vec::new());
        panel
    }

    /// One rendered pass, and what it published.
    pub(super) fn pass(&mut self, events: Vec<egui::Event>) {
        let app = &mut self.app;
        let height = self.height;
        let mut survived = Vec::new();
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(260.0, height),
                )),
                events,
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        ui.set_width(260.0);
                        // As the dock that holds the panel sets it.
                        ui.spacing_mut().item_spacing.y = 0.0;
                        navigator(ui, &mut app.design_cx());
                    });
                // What the panel asked of the shell, as the shell answers it.
                app.after_contribution();
                // Read once the panel has had the press: what is still in the
                // input is what the panel left for the canvas behind it.
                survived = TRAVERSAL_KEYS
                    .into_iter()
                    .filter(|key| {
                        ctx.ctx()
                            .input_mut(|input| input.consume_key(egui::Modifiers::NONE, *key))
                    })
                    .collect();
            },
        );
        self.survived = survived;
        self.runs = painted_runs(&output);
        let update = output.platform_output.accesskit_update;
        self.focus = update.as_ref().and_then(|update| {
            update
                .nodes
                .iter()
                .find(|(id, _)| *id == update.focus)
                .and_then(|(_, node)| announced_name(node))
        });
        self.controls = update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| {
                        let label = node.label()?.to_owned();
                        let bounds = node.bounds()?;
                        Some((
                            label,
                            egui::Rect::from_min_max(
                                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                            ),
                            node.is_expanded(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    /// One press, and the frame that settles what it moved.
    ///
    /// Two passes, because a fold moved from the keyboard is applied once the
    /// rail is painted — exactly as a press on the caret is — so the rows it
    /// discloses belong to the frame after. What the press left behind is
    /// carried across from the pass that carried the press.
    pub(super) fn press(&mut self, key: egui::Key) {
        self.pass(vec![key_event(key)]);
        let survived = std::mem::take(&mut self.survived);
        self.pass(Vec::new());
        self.survived = survived;
    }

    /// Run the panel until whatever it set in motion has stopped moving.
    ///
    /// egui animates a scroll over the frames after the one that asked for it,
    /// so a case reading where a row ended up has to let those frames run.
    pub(super) fn settle(&mut self) {
        for _ in 0..60 {
            self.pass(Vec::new());
        }
    }

    /// What the keyboard is on.
    pub(super) fn focused(&self) -> Option<&str> {
        self.focus.as_deref()
    }

    /// Every run the last pass painted, one to a line.
    pub(super) fn painted(&self) -> String {
        self.runs
            .iter()
            .map(|(run, _, _)| run.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether the panel left `key` for whatever stands behind it.
    pub(super) fn survived(&self, key: egui::Key) -> bool {
        self.survived.contains(&key)
    }

    /// Put the keyboard in the filter field, through the route the Find
    /// command uses.
    pub(super) fn focus_filter(&mut self) {
        self.app.state.workbench.outbox.push(FocusNavigatorSearch);
        self.pass(Vec::new());
    }

    /// The controls called `name`, whatever their rows say beside it.
    fn called(&self, name: &str) -> Vec<(egui::Rect, Option<bool>)> {
        let is_name = |label: &str| {
            let rest = label.strip_prefix(name);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(", "))
        };
        self.controls
            .iter()
            .filter(|(label, _, _)| is_name(label))
            .map(|(_, rect, expanded)| (*rect, *expanded))
            .collect()
    }

    fn only(&self, name: &str, found: &[(egui::Rect, Option<bool>)]) -> (egui::Rect, Option<bool>) {
        match found {
            [one] => *one,
            _ => panic!(
                "expected one control called {name:?}, found {}; the panel announces: {:#?}",
                found.len(),
                self.announced_rows(|_| true)
            ),
        }
    }

    /// The one control called `name`, or nothing when there is none.
    pub(super) fn control_if_present(&self, name: &str) -> Option<(egui::Rect, Option<bool>)> {
        let found = self.called(name);
        (!found.is_empty()).then(|| self.only(name, &found))
    }

    /// The one control called `name`.
    pub(super) fn control(&self, name: &str) -> (egui::Rect, Option<bool>) {
        self.only(name, &self.called(name))
    }

    /// Where the switch between the lists stands: the design tree is above
    /// it and the list below it.
    fn switch_bottom(&self) -> f32 {
        self.control("Sources").0.bottom()
    }

    /// The row of the design tree called `name`. A block is a part too, and
    /// the list under the tree has a row of the same name.
    pub(super) fn tree_row(&self, name: &str) -> (egui::Rect, Option<bool>) {
        let switch = self.switch_bottom();
        let mut found = self.called(name);
        found.retain(|(rect, _)| rect.bottom() < switch);
        self.only(name, &found)
    }

    /// The names of the design tree's rows, top to bottom.
    pub(super) fn tree_rows(&self) -> Vec<String> {
        let switch = self.control("Parts").0.top();
        self.rows_between(self.search_bottom(), switch)
    }

    /// The names of the rows of the list, top to bottom.
    pub(super) fn list_rows(&self) -> Vec<String> {
        self.rows_between(self.switch_bottom(), f32::INFINITY)
    }

    fn search_bottom(&self) -> f32 {
        self.control(SEARCH_HINT).0.bottom()
    }

    fn rows_between(&self, top: f32, bottom: f32) -> Vec<String> {
        let mut rows = self
            .controls
            .iter()
            .filter(|(label, rect, _)| {
                rect.center().y > top
                    && rect.center().y < bottom
                    && !matches!(
                        label.as_str(),
                        "Expand" | "Collapse" | "Resize the design tree"
                    )
            })
            .collect::<Vec<_>>();
        rows.sort_by(|(_, a, _), (_, b, _)| a.top().total_cmp(&b.top()));
        rows.into_iter()
            .map(|(label, _, _)| label.clone())
            .collect()
    }

    /// Press the control called `name`, then settle the frame it produced.
    pub(super) fn click(&mut self, name: &str) {
        self.click_at(self.control(name).0.center());
    }

    /// Press the row of the design tree called `name`.
    pub(super) fn click_tree(&mut self, name: &str) {
        self.click_at(self.tree_row(name).0.center());
    }

    fn click_at(&mut self, at: egui::Pos2) {
        self.pass(click_events(at));
        self.pass(Vec::new());
    }

    /// Press the triangle of the row at `row`.
    pub(super) fn unfold(&mut self, row: egui::Rect) {
        let caret = self
            .controls
            .iter()
            .find(|(label, rect, _)| {
                matches!(label.as_str(), "Expand" | "Collapse")
                    && (rect.center().y - row.center().y).abs() < 1.0
            })
            .map(|(_, rect, _)| rect.center())
            .expect("the row carries its own disclosure control");
        self.click_at(caret);
    }

    /// Search for `text`.
    pub(super) fn search(&mut self, text: &str) {
        self.app.state.workbench.set_navigator_filter(text);
        self.pass(Vec::new());
        self.pass(Vec::new());
    }

    /// The accessible names of the controls `keep` admits, top to bottom.
    ///
    /// Ordered by where they were laid out rather than by the order the tree
    /// was published in: the accessibility update is a node set, and a rail's
    /// claim is about the order a reader meets its rows in.
    pub(super) fn announced_rows(&self, keep: impl Fn(&str) -> bool) -> Vec<String> {
        let mut hits = self
            .controls
            .iter()
            .filter(|(label, _, _)| keep(label))
            .collect::<Vec<_>>();
        hits.sort_by(|(_, left, _), (_, right, _)| left.top().total_cmp(&right.top()));
        hits.into_iter()
            .map(|(label, _, _)| label.clone())
            .collect()
    }
}

/// A drawing of several sheets lists them under its cell, each with the
/// number of its page. A click on a sheet lists what that sheet draws, a
/// click on the cell lists every sheet again, and neither edits the project.
/// The sources are the whole design's whichever is listed.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_click_on_a_sheet_lists_its_parts_and_one_on_the_cell_lists_them_all() {
    let app = two_sheet_named_signals();
    let cell = app.state.model.workspace.content.active_view.cell.clone();
    let mut panel = NavigatorPanel::open(app);
    let names = |rows: Vec<String>| {
        rows.into_iter()
            .filter_map(|row| row.split(", ").next().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        panel.tree_rows(),
        [cell.as_str(), "1 Input stage", "2 Output stage"]
    );
    assert_eq!(names(panel.list_rows()), ["VBIAS", "VIN"]);

    let revision = panel.app.state.model.workspace.content.project.revision();
    panel.click("1 Input stage");
    assert_eq!(names(panel.list_rows()), ["VIN"]);
    assert_eq!(
        panel.app.state.model.workspace.content.project.revision(),
        revision,
        "reading one sheet edits nothing"
    );

    panel.click("2 Output stage");
    panel.pass(Vec::new());
    let model = &panel.app.state.model;
    assert_eq!(
        model.sheet_name(model.active_sheet_id().expect("a sheet is active")),
        "Output stage"
    );
    assert_eq!(names(panel.list_rows()), ["VBIAS"]);
    panel.click("Sources");
    assert_eq!(names(panel.list_rows()), ["VBIAS", "VIN"]);

    panel.click("Parts");
    panel.click_tree(&cell);
    assert_eq!(names(panel.list_rows()), ["VBIAS", "VIN"]);
}

/// What the reader unfolded stays unfolded from frame to frame, and is one
/// workspace's own.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn what_is_unfolded_in_the_tree_stays_and_is_the_workspaces_own() {
    let mut app = recursive_design();
    app.state.workbench.activate(Workspace::Design);
    let mut panel = NavigatorPanel::open(app);
    let rows = panel.tree_rows().len();

    panel.unfold(panel.tree_row("XA").0);
    assert_eq!(panel.tree_row("XA").1, Some(true));
    assert_eq!(panel.tree_rows().len(), rows + 2);
    panel.pass(Vec::new());
    panel.tree_row("XLEAF");

    let trees = &mut panel.app.state.workbench.navigator_trees;
    let revisions = [Workspace::Design, Workspace::Verify]
        .map(|workspace| trees.for_workspace(workspace).revision());
    assert!(revisions[0] > 0 && revisions[1] == 0, "{revisions:?}");
}

/// The keyboard find is a different promise: it raises an empty box to type
/// into, so whatever the rail was already filtering by survives it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_plain_find_command_leaves_the_navigator_filter_alone() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    *app.state
        .workbench
        .navigator_trees
        .filter_mut(Workspace::Design) = "VOUT".to_owned();

    app.execute_command_key(ids::FIND_IN_DESIGN);

    assert_eq!(
        app.state
            .workbench
            .navigator_trees
            .filter(Workspace::Design),
        "VOUT"
    );
    assert!(
        app.state
            .workbench
            .outbox
            .peek::<FocusNavigatorSearch>()
            .is_some()
    );
}

/// Find raised the search flag but left the left dock on the Component shelf
/// that Place instance had opened, so nothing took the focus, and the stale
/// flag stole it later when the reader switched tabs (audit E-10). Find, by
/// menu or by Ctrl+F, now brings the Navigator tab forward.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn find_brings_the_navigator_tab_forward_over_the_component_shelf() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.design.show_component_shelf();

    app.execute_command_key(ids::FIND_IN_DESIGN);

    assert!(!app.state.design.component_shelf_shown());
    assert!(
        app.state
            .workbench
            .outbox
            .peek::<FocusNavigatorSearch>()
            .is_some()
    );
}

/// Give the workspace an active configuration that cannot resolve: its
/// DUT path names an instance the expanded hierarchy has not got. The
/// design projection refuses such a configuration, so a rail that still
/// lists nets afterwards is listing the editor buffer's.
fn unresolve_configuration(state: &mut crate::workbench::app_state::AppState) {
    let root = state.model.workspace.content.active_view.clone();
    state
        .model
        .workspace
        .content
        .configuration_sets
        .create(rspice_app_state::state::ConfigurationSetDefinition {
            name: "Unresolvable DUT".to_owned(),
            root,
            dut_path: "/XABSENT".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: Vec::new(),
            unresolved_policy: rspice_app_state::state::UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy:
                rspice_app_state::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: rspice_app_state::state::ConfigurationModelProfile::ProjectRunSetSections,
            owner: "projection consumer test".to_owned(),
        })
        .expect("the fixture configuration is well formed");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_nets_of_an_unresolved_configuration_are_not_listed_from_the_drawing() {
    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(rspice_app_state::state::Wire::segment(
            1,
            rspice_app_state::state::Point::new(0, 0),
            rspice_app_state::state::Point::new(40, 0),
        ));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(rspice_app_state::state::NetLabel::new(
            2,
            rspice_app_state::state::Point::new(0, 0),
            "VOUT",
        ));
    app.state.sync_active_schematic_to_workspace();

    app.state.design.navigator.view.list = NavigatorList::Nets;
    let mut panel = NavigatorPanel::open(app);
    assert!(
        panel.control_if_present("VOUT").is_some(),
        "the drawing's net is listed while the configuration resolves"
    );

    unresolve_configuration(&mut panel.app.state);
    panel.pass(Vec::new());

    let refused = panel.painted();
    assert!(
        refused.contains("This design has errors, which are listed in Problems."),
        "{refused}"
    );
    assert!(
        !refused.contains("XABSENT") && !refused.contains("VOUT"),
        "Problems states why once, and no net is listed that the run has no name for: {refused}"
    );
}

/// A net row unfolds into the pins on it, and a pin row selects and centres
/// the part that pin belongs to, the way KiCad's net navigator lists a net's
/// pads. The row used to stop at the net: the pin count was there, but which
/// parts made it up took a trip to the canvas.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_net_row_unfolds_into_its_pins_and_a_pin_row_selects_its_part() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let schematic = &mut app.state.model.schematic;
    let resistor = schematic.add_component(
        ComponentType::Resistor,
        rspice_app_state::state::Point::new(200, 200),
    );
    let pin = schematic.document().components[0].terminal_positions()[1].1;
    let far = rspice_app_state::state::Point::new(pin.x + 100, pin.y);
    let document = schematic.document_mut_for_test();
    document
        .wires
        .push(rspice_app_state::state::Wire::segment(901, pin, far));
    document
        .net_labels
        .push(rspice_app_state::state::NetLabel::new(902, far, "VOUT"));
    app.state.sync_active_schematic_to_workspace();
    app.state.design.navigator.view.list = NavigatorList::Nets;
    let mut panel = NavigatorPanel::open(app);

    // Its row says how many pins are on it, to the ear as to the eye.
    let (row, expanded) = panel.control("VOUT, 1");
    assert_eq!(expanded, Some(false), "a net with pins on it starts folded");
    panel.unfold(row);
    assert_eq!(
        panel.control("VOUT, 1").1,
        Some(true),
        "the caret unfolds the net"
    );
    assert!(
        panel
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .is_empty(),
        "unfolding a net reads it; it selects nothing"
    );

    let pins = panel.announced_rows(|label| label.starts_with("R1, "));
    assert_eq!(pins.len(), 1, "one pin of R1 is on VOUT: {pins:?}");
    panel.click(&pins[0]);

    let editor = &panel.app.state.model.schematic.session.editor;
    assert!(
        editor.selection.has_component(resistor),
        "the pin row selects the part the pin belongs to"
    );
    assert_eq!(
        editor.center_request,
        Some(rspice_app_state::state::Point::new(200, 200)),
        "and centres it"
    );
}

/// A declared bus is one row of the list of nets, its declaration and its
/// width, folding the nets its bits are in the order the declaration lists
/// them and in its own spelling, as Virtuoso's navigator shows a bus. The
/// bits were four rows of their own at the top of the list, in the deck's
/// `DATA#0` spelling. A press on the bus row selects the bus.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_declared_bus_is_one_net_row_that_folds_its_bits() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic = SchematicState::default();
    let bus = app
        .state
        .model
        .schematic
        .add_bus(
            vec![
                rspice_app_state::state::Point::new(0, 600),
                rspice_app_state::state::Point::new(400, 600),
            ],
            Some(
                rspice_app_state::state::BusDeclaration::parse("DATA<3:0>")
                    .expect("the declaration parses"),
            ),
        )
        .expect("the bus is drawn");
    app.state.sync_active_schematic_to_workspace();
    app.state.design.navigator.view.list = NavigatorList::Nets;
    let mut panel = NavigatorPanel::open(app);

    let bus_rows = |panel: &NavigatorPanel| panel.announced_rows(|label| label.starts_with("DATA"));
    assert_eq!(
        bus_rows(&panel),
        ["DATA<3:0>, [4]"],
        "the bus is one row and its bits are not rows of their own"
    );
    let (row, expanded) = panel.control("DATA<3:0>");
    assert_eq!(expanded, Some(false), "a bus starts folded");
    panel.unfold(row);
    assert_eq!(
        bus_rows(&panel),
        [
            "DATA<3:0>, [4]",
            "DATA<3>, 0",
            "DATA<2>, 0",
            "DATA<1>, 0",
            "DATA<0>, 0"
        ],
        "the caret unfolds the bits under the bus, as it declares them"
    );
    assert!(
        panel
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .is_empty(),
        "unfolding a bus reads it; it selects nothing"
    );

    panel.click("DATA<3:0>, [4]");
    let selection = &panel.app.state.model.schematic.session.editor.selection;
    assert!(
        selection.has_bus(bus) && selection.count() == 1,
        "the bus row selects the bus and nothing else"
    );
}

/// The object menu answers the same key on the Navigator's own rows. A
/// keyboard open has no pointer position for the menu to sit at, so the row
/// anchors it — on every frame it stays open, not only the one that opened it,
/// or the menu would paint once and vanish before it could be read.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_object_menu_opens_from_the_keyboard_on_the_focused_row() {
    /// The row the keyboard is on, as the accessibility tree reports it.
    fn focused_label(output: &egui::FullOutput) -> Option<String> {
        let update = output.platform_output.accesskit_update.as_ref()?;
        update
            .nodes
            .iter()
            .find(|(id, _)| *id == update.focus)
            .and_then(|(_, node)| node.label().map(str::to_owned))
    }

    let mut app = interface_design();
    app.state.design.navigator.view.list = NavigatorList::Ports;
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    // A closure over the app rather than a helper handed it, so the frame
    // harness costs the whole-application-access ratchet nothing.
    let mut navigator_output = |events: Vec<egui::Event>| {
        ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(260.0, 1600.0),
                )),
                events,
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        ui.set_width(260.0);
                        // As the dock that holds the panel sets it.
                        ui.spacing_mut().item_spacing.y = 0.0;
                        navigator(ui, &mut app.design_cx());
                    });
            },
        )
    };
    let _ = navigator_output(Vec::new());
    let _ = navigator_output(Vec::new());

    let key = |key, modifiers| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    // Walk the keyboard onto a port row the way a reader without a pointer
    // reaches it.
    let mut landed = false;
    for _ in 0..80 {
        let output = navigator_output(vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
        if focused_label(&output).is_some_and(|label| label.starts_with("ALPHA")) {
            landed = true;
            break;
        }
    }
    assert!(
        landed,
        "a navigator object row must be reachable from the keyboard"
    );

    let _ = navigator_output(vec![key(egui::Key::F10, egui::Modifiers::SHIFT)]);
    // The frame after the opening one is the load-bearing frame: a menu whose
    // anchor only lives on the opening frame is gone by now.
    let output = navigator_output(Vec::new());
    let runs = painted_runs(&output);
    let find = run_rect(&runs, "Find ALPHA").unwrap_or_else(|| {
        panic!(
            "Shift+F10 keeps the focused row's object menu open: {}",
            painted_text(&output)
        )
    });

    let _ = navigator_output(click_events(find.center()));
    assert_eq!(
        app.state.workbench.navigator_filter(),
        "ALPHA",
        "and the menu acts on the row the keyboard was on"
    );
}

/// One frame's input for the navigator alone, in a dock all its rows fit in.
#[cfg(not(target_arch = "wasm32"))]
fn navigator_input(events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(260.0, 1600.0),
        )),
        events,
        ..egui::RawInput::default()
    }
}

/// How long egui asks the host to wait before the frame after `output`.
#[cfg(not(target_arch = "wasm32"))]
fn repaint_delay(output: &egui::FullOutput) -> std::time::Duration {
    output
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .expect("the root viewport answers")
        .repaint_delay
}

/// Return to parent runs once the navigator has drawn, as the shell answers
/// what a feature raised, so the click's own frame still draws the
/// occurrence it leaves. The click is input, and egui asks for the frame
/// after any input at once; that frame draws the parent.
///
/// The path stands over the tree while no row of it is the drawing in front,
/// as when the reader folded the row that holds it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_parent_a_path_click_ascends_to_draws_on_the_frame_the_click_repaints() {
    let mut app = recursive_design();
    app.state.workbench.workspace = Workspace::Design;
    let top = app.state.model.workspace.content.active_view.clone();
    let instance = InstancePath::root()
        .child("XA")
        .expect("the fixture instance is nameable");
    hierarchy_tree::open_occurrence(
        &mut app.state.design,
        &mut app.state.model,
        &mut app.state.workbench,
        &app.state.runs,
        &instance,
    );
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    // As the shell draws it: the navigator in the design feature's context,
    // then what it raised answered.
    let frame = |app: &mut RSpiceApp, events| {
        ctx.run_headless(navigator_input(events), |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    ui.set_width(260.0);
                    navigator(ui, &mut app.design_cx());
                });
            app.after_contribution();
        })
    };
    let shown = frame(&mut app, Vec::new());
    assert!(
        run_rect(&painted_runs(&shown), "/XA").is_none(),
        "the tree shows where the canvas stands, so no path does"
    );
    app.state
        .workbench
        .navigator_trees
        .for_workspace(Workspace::Design)
        .toggle(NavigatorTreeNode::Top(top.key().to_ascii_lowercase()));
    let _ = frame(&mut app, Vec::new());
    let settled = frame(&mut app, Vec::new());
    let at = run_rect(&painted_runs(&settled), "/XA")
        .expect("with its row folded away the path names the occurrence")
        .center();

    let clicked = frame(&mut app, click_events(at));
    assert_eq!(
        app.state.model.workspace.content.occurrence_path(),
        InstancePath::root(),
        "the ascent ran once the navigator had drawn"
    );
    assert!(
        run_rect(&painted_runs(&clicked), "/XA").is_some(),
        "the click's own frame drew before the ascent ran"
    );
    assert_eq!(
        repaint_delay(&clicked),
        std::time::Duration::ZERO,
        "the click's input asks for the next frame at once"
    );

    let next = frame(&mut app, Vec::new());
    assert!(
        run_rect(&painted_runs(&next), "/XA").is_none(),
        "the next frame draws the parent, where no path row names an occurrence"
    );
}

/// Update pins from schematic runs once the navigator has drawn, so the
/// click's own frame still lists the port without a pin. The click is
/// input, and egui asks for the frame after any input at once; that frame
/// lists the pin the command placed.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_pins_a_contract_update_places_are_listed_on_the_frame_the_click_repaints() {
    use rspice_app_state::state::{Cell, Library, Point, View, ViewType};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    let mut library = Library::new("work");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("schematic", ViewType::Schematic));
    amp.add_view(View::new("symbol", ViewType::Symbol));
    library.add_cell(amp);
    app.state.model.library_manager.add_library(library);
    app.state
        .open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
    let mut schematic = SchematicState::default();
    let port = schematic.add_component(ComponentType::Port, Point::origin());
    schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == port)
        .expect("port exists")
        .value = "IN".to_owned();
    app.state.model.workspace.insert_schematic_editor(
        CellViewRef::new("work", "amp", "schematic").key(),
        schematic,
    );
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    // As the shell draws it: the navigator in the design feature's context,
    // then what it raised answered.
    let frame = |app: &mut RSpiceApp, events| {
        ctx.run_headless(navigator_input(events), |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    ui.set_width(260.0);
                    symbol::show(ui, &mut app.design_cx());
                });
            app.after_contribution();
        })
    };
    let _ = frame(&mut app, Vec::new());
    let settled = frame(&mut app, Vec::new());
    let runs = painted_runs(&settled);
    assert!(
        run_rect(&runs, "no pin").is_some(),
        "the declared port has no pin yet"
    );
    let at = runs
        .iter()
        .find(|(run, _, _)| run.starts_with("Update pins from"))
        .map(|(_, rect, _)| rect.center())
        .expect("a symbol with an interface offers the update beside its pins");

    let clicked = frame(&mut app, click_events(at));
    assert!(
        app.state
            .model
            .load_active_symbol_document()
            .expect("document loads")
            .pin("IN")
            .is_some(),
        "the update ran once the navigator had drawn"
    );
    assert!(
        run_rect(&painted_runs(&clicked), "no pin").is_some(),
        "the click's own frame drew before the update ran"
    );
    assert_eq!(
        repaint_delay(&clicked),
        std::time::Duration::ZERO,
        "the click's input asks for the next frame at once"
    );

    let next = painted_runs(&frame(&mut app, Vec::new()));
    assert!(
        run_rect(&next, "IN").is_some() && run_rect(&next, "no pin").is_none(),
        "the next frame lists the pin the update placed"
    );
}

/// A saved signal is shown where the design draws it: one read inside block
/// X1, the engine's `V(x1.n1)`, descends to /X1 and selects the net, from the
/// root and from /X1 itself; a current named by the engine's name for a
/// resistor drawn C4, `RC4`, selects C4.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_saved_signal_read_inside_a_block_is_shown_there() {
    use rspice_app_state::state::{Component, NetLabel, Point, Wire};
    use rspice_app_workbench::workbench::framework::requests::ShowSavedOutput;

    let mut app = RSpiceApp::test_instance();
    let document = app.state.model.schematic.document_mut_for_test();
    document.components.push(placed(9101, "X1", "work", "blk"));
    document.components.push(
        Component::new(9102, ComponentType::Resistor, Point::new(400, 400))
            .with_name_value("C4", "1k"),
    );
    app.state.sync_active_schematic_to_workspace();
    let mut block = SchematicState::default();
    let drawing = block.document_mut_for_test();
    drawing
        .wires
        .push(Wire::new(91, vec![Point::new(0, 20), Point::new(80, 20)]));
    drawing
        .net_labels
        .push(NetLabel::new(92, Point::new(70, 20), "N1"));
    add_master(&mut app.state.model, "work", "blk", block);
    app.state.workbench.activate(Workspace::Simulate);
    let show = |app: &mut RSpiceApp, name: &str, expression: &str| {
        app.state.workbench.outbox.push(ShowSavedOutput {
            name: name.to_owned(),
            expression: expression.to_owned(),
        });
        app.after_contribution();
        assert_eq!(
            app.state.workbench.workspace,
            Workspace::Design,
            "{name} is shown on the drawing: {:?}",
            app.state.prompt_text()
        );
    };
    for from in ["the root", "X1"] {
        show(&mut app, "V(/X1/N1)", "V(x1.n1)");
        let model = &app.state.model;
        assert_eq!(
            model.workspace.content.occurrence_path(),
            InstancePath::parse("/X1").unwrap(),
            "from {from} the signal is shown in X1"
        );
        assert!(
            model.schematic.session.editor.selection.has_wire(91),
            "from {from} X1's net is selected"
        );
    }

    hierarchy_tree::open_occurrence(
        &mut app.state.design,
        &mut app.state.model,
        &mut app.state.workbench,
        &app.state.runs,
        &InstancePath::root(),
    );
    show(&mut app, "I(C4)", "I(RC4)");
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(9102),
        "the row selects the part the engine calls RC4"
    );
}

/// A device a run names by its path through a block, `x1.m1`, is shown in
/// that block from wherever the reader stands, and one inside the model a
/// part uses is shown by the part.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_device_of_a_run_is_shown_in_the_block_that_places_it() {
    use rspice_app_state::state::{Component, Point};
    use rspice_app_workbench::workbench::app::reveal::placed_instance_in;

    let transistor = |id: u64, name: &str| {
        Component::new(id, ComponentType::Nmos, Point::new(200, 200)).with_name_value(name, "NMOS")
    };
    let mut app = RSpiceApp::test_instance();
    let document = app.state.model.schematic.document_mut_for_test();
    document.components.push(placed(9101, "X1", "work", "blk"));
    document.components.push(transistor(9102, "M1"));
    app.state.sync_active_schematic_to_workspace();
    let mut block = SchematicState::default();
    block
        .document_mut_for_test()
        .components
        .push(transistor(93, "M1"));
    add_master(&mut app.state.model, "work", "blk", block);
    app.state.workbench.activate(Workspace::Simulate);

    for (device, path, part, inside) in [
        ("x1.m1", "/X1", 93, None),
        ("m1", "/", 9102, None),
        ("x1.m1.mcore", "/X1", 93, Some("M1")),
        ("X1.M1", "/X1", 93, None),
    ] {
        let drawn = app
            .state
            .model
            .drawn_device(device)
            .expect("the design draws it");
        assert_eq!(drawn.inside.as_deref(), inside, "{device}");
        placed_instance_in(
            &app.state.model,
            &mut app.state.workbench,
            Some(&drawn.occurrence),
            drawn.component_id,
        );
        app.after_contribution();
        let model = &app.state.model;
        assert_eq!(
            model.workspace.content.occurrence_path(),
            InstancePath::parse(path).unwrap(),
            "{device}"
        );
        assert!(
            model.schematic.session.editor.selection.has_component(part),
            "{device}"
        );
    }
    for absent in ["x1.m9", "x7.m1", "m9"] {
        assert!(
            app.state.model.drawn_device(absent).is_err(),
            "{absent} is drawn nowhere"
        );
    }
}

/// Find answers to a source's type by the plain name the Stimulus Library
/// gives it and by the keyword its netlist line spells it with, so a PRBS
/// source is found by "prbs" and by "lfsr", and not by another type's word.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn find_matches_a_source_by_its_type_name_and_its_netlist_keyword() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let mut source = rspice_app_state::state::Component::new(
        501,
        ComponentType::VoltageSourcePrbs,
        rspice_app_state::state::Point::new(40, 40),
    );
    source.name = "VDATA".to_owned();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(source);
    app.state.sync_active_schematic_to_workspace();
    let mut panel = NavigatorPanel::open(app);
    let mut listed = |query: &str| {
        panel.search(query);
        panel.control_if_present("VDATA").is_some()
    };

    assert!(listed("prbs"), "the type's plain name finds the source");
    assert!(
        listed("lfsr"),
        "and so does the keyword its line is written with"
    );
    assert!(!listed("trnoise"), "another type's keyword does not");
}
