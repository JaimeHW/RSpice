//! The Navigator drawn through a whole application: the design tree and what
//! its rows answer, the menus of its rows, references, wireless net selection
//! and the keyboard's walk.

use super::navigator::{NavigatorPanel, SEARCH_HINT, interface_design, recursive_design};
use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::navigator::hierarchy_tree::{
    OccurrenceState, TreeItem, cannot_open,
};
use rspice_app_design::workbench::design::navigator::lists::NavigatorList;
use rspice_app_design::workbench::design::navigator::tests::{add_master, click_events, placed};
use rspice_app_design::workbench::design::navigator::*;
use rspice_app_state::state::{CellViewRef, ComponentType, InstancePath, SchematicState};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::requests::FocusNavigatorSearch;
use rspice_app_workbench::workbench::state::navigator_tree::{
    NavigatorTreeNode, NavigatorTreeState,
};
use rspice_design::connectivity::summary::DesignNet;
use std::collections::HashSet;

/// The cells the tree lists for one app against one reading position, each
/// with its path, how far it can be read and whether it is unfolded.
fn blocks(
    app: &RSpiceApp,
    tree: &NavigatorTreeState,
) -> Vec<(InstancePath, OccurrenceState, Option<bool>)> {
    let lines = hierarchy_tree::tree_lines(&app.state.model, tree, &mut Default::default());
    lines
        .lines
        .iter()
        .filter_map(|line| match &line.item {
            TreeItem::Block(block) => {
                Some((block.path.clone(), block.state.clone(), line.unfolded))
            }
            TreeItem::Sheet(_) => None,
        })
        .collect()
}

/// The node of the block at `path` of the design in front.
fn node_of(app: &RSpiceApp, path: &InstancePath) -> NavigatorTreeNode {
    let root = app.state.model.workspace.content.occurrence_root();
    hierarchy_tree::cell_node(root, path)
}

/// A design of one sheet that places no block has no structure to show, and
/// the panel is its search field, the switch and the list.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_design_of_one_sheet_without_blocks_has_no_tree() {
    let panel = NavigatorPanel::open(interface_design());
    assert_eq!(panel.tree_rows(), Vec::<String>::new());
    let panel = NavigatorPanel::open(recursive_design());
    assert_eq!(panel.tree_rows()[1..], ["XA, child"]);
}

/// Children are built by unfolding a node and by nothing else, and the
/// design's own cycle ends in a leaf that says why.
#[test]
fn navigator_expansion_is_lazy_and_cycle_guarded() {
    let app = recursive_design();
    let root = InstancePath::root();
    let instance = root.child("XA").expect("the fixture instance is nameable");
    let leaf = instance.child("XLEAF").expect("the leaf is nameable");
    let recursion = instance.child("XLOOP").expect("the cycle is nameable");
    let mut tree = NavigatorTreeState::default();
    let bound = OccurrenceState::Bound;

    assert_eq!(
        blocks(&app, &tree),
        [
            (root.clone(), bound.clone(), Some(true)),
            (instance.clone(), bound.clone(), Some(false)),
        ],
        "a design opens on the blocks it places and no deeper"
    );

    tree.expand(node_of(&app, &instance));
    assert_eq!(
        blocks(&app, &tree)[1..],
        [
            (instance, bound.clone(), Some(true)),
            (leaf, bound, None),
            (recursion, OccurrenceState::Recursive, None),
        ]
    );

    tree.toggle(node_of(&app, &root));
    assert_eq!(
        blocks(&app, &tree).len(),
        1,
        "a folded cell costs one row, not one row per instance below it"
    );
}

/// The descent a double-click makes lands the active document on exactly the
/// occurrence the row names, and on the way back up it ascends to it.
#[test]
fn an_occurrence_row_lands_the_session_on_that_occurrence() {
    let mut app = recursive_design();
    let instance = InstancePath::root()
        .child("XA")
        .expect("the fixture instance is nameable");
    let leaf = instance.child("XLEAF").expect("the leaf is nameable");

    hierarchy_tree::open_occurrence(
        &mut app.state.design,
        &mut app.state.model,
        &mut app.state.workbench,
        &app.state.runs,
        &leaf,
    );
    assert_eq!(app.state.model.workspace.content.occurrence_path(), leaf);
    assert_eq!(
        app.state.model.workspace.content.active_view,
        CellViewRef::new("work", "leaf", "schematic")
    );

    hierarchy_tree::open_occurrence(
        &mut app.state.design,
        &mut app.state.model,
        &mut app.state.workbench,
        &app.state.runs,
        &instance,
    );
    assert_eq!(
        app.state.model.workspace.content.occurrence_path(),
        instance
    );
    assert_eq!(
        app.state.model.workspace.content.active_view,
        CellViewRef::new("work", "child", "schematic")
    );
}

/// A design whose root places one master that resolves and two occurrences of
/// one that does not: `work/missing` is never given a cell, so the resolver
/// records it unresolved rather than binding it.
fn design_with_a_broken_master() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let components = &mut app.state.model.schematic.document_mut_for_test().components;
    components.push(placed(101, "XA", "work", "child"));
    components.push(placed(102, "XGONE", "work", "missing"));
    components.push(placed(103, "XGONE2", "work", "missing"));
    app.state.sync_active_schematic_to_workspace();
    add_master(
        &mut app.state.model,
        "work",
        "child",
        SchematicState::default(),
    );
    app
}

/// A block whose cell the design cannot find stays in the tree and says why.
#[test]
fn a_block_whose_cell_is_missing_says_why_on_its_row() {
    let app = design_with_a_broken_master();
    let lines = hierarchy_tree::tree_lines(
        &app.state.model,
        &NavigatorTreeState::default(),
        &mut Default::default(),
    );
    let reasons = lines
        .lines
        .iter()
        .filter_map(|line| match &line.item {
            TreeItem::Block(block) => Some((block.label.as_str(), cannot_open(block))),
            TreeItem::Sheet(_) => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(reasons[1], ("XA", None));
    for (row, name) in [(2, "XGONE"), (3, "XGONE2")] {
        let (label, reason) = &reasons[row];
        assert_eq!(*label, name);
        let reason = reason.as_deref().expect("the row says why");
        assert!(
            reason.starts_with(&format!("{name} cannot be opened: ")) && reason.contains("missing"),
            "{reason}"
        );
    }
}

/// A design that places one built-in part: the potentiometer, bound into
/// the engine's own `rspice` namespace rather than into a library.
fn design_placing_a_built_in_part() -> (RSpiceApp, InstancePath) {
    use rspice_app_state::state::{functional_library_binding, functional_part};

    let descriptor =
        functional_part("rspice.functional.potentiometer").expect("the potentiometer is shelved");
    let binding = functional_library_binding(descriptor);

    let mut app = RSpiceApp::test_instance();
    let mut component = rspice_app_state::state::Component::new(
        401,
        ComponentType::CellInstance,
        rspice_app_state::state::Point::new(40, 40),
    )
    .with_library_cell(binding);
    component.name = "X1".to_owned();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(component);
    app.state.sync_active_schematic_to_workspace();

    let occurrence = InstancePath::root()
        .child("X1")
        .expect("the fixture instance is nameable");
    (app, occurrence)
}

/// A master the engine implements is not one the tree can open.
///
/// A built-in part is staged under `rspice`, which is a binding label and
/// not a library, so there is no cell view behind it. Going into it once
/// re-rooted the session onto a blank schematic belonging to no cell, which
/// read as the device having an empty schematic of its own.
#[test]
fn a_built_in_device_cannot_be_gone_into() {
    let (mut app, occurrence) = design_placing_a_built_in_part();
    let root_view = app.state.model.workspace.content.active_view.clone();
    let device = CellViewRef::new("rspice", "RSPICE_FN_POT", "functional");

    assert_eq!(
        blocks(&app, &NavigatorTreeState::default())[1..],
        [(occurrence.clone(), OccurrenceState::Device, None)],
        "the device occurrence is bound, but not to anything that can be read"
    );
    assert!(
        !hierarchy_tree::authored_view(&app.state.model.library_manager, &device),
        "no library holds the engine's own part"
    );
    assert!(
        hierarchy_tree::authored_view(&app.state.model.library_manager, &root_view),
        "the project's own master is openable"
    );

    hierarchy_tree::open_occurrence(
        &mut app.state.design,
        &mut app.state.model,
        &mut app.state.workbench,
        &app.state.runs,
        &occurrence,
    );
    assert_eq!(
        app.state.model.workspace.content.active_view, root_view,
        "descending into a device leaves the session where it stood"
    );
    assert_eq!(
        app.state.model.workspace.content.occurrence_path(),
        InstancePath::root()
    );
    assert!(
        app.state
            .model
            .workspace
            .clone_schematic_editor(&device.key())
            .is_none(),
        "no blank schematic is minted for a cell view the project does not have"
    );
}

/// The object menu's find item answers about the object it was raised over:
/// the panel comes back searching for that object's own name, not for nothing.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn finding_references_seeds_the_navigator_filter_with_the_object_name() {
    let mut app = RSpiceApp::test_instance();
    app.state.design.show_component_shelf();

    find_navigator_object_references(
        &mut app.state.design,
        &mut app.state.workbench,
        &NavigatorObject::Net {
            name: "VOUT".to_owned(),
            wire_ids: Vec::new(),
            component_ids: Vec::new(),
        },
    );

    assert_eq!(
        app.state
            .workbench
            .navigator_trees
            .filter(Workspace::Design),
        "VOUT"
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert!(!app.state.design.component_shelf_shown());
    assert!(app.state.workbench.navigator_visible);
    assert!(
        app.state
            .workbench
            .outbox
            .peek::<FocusNavigatorSearch>()
            .is_some()
    );
}

#[test]
fn wireless_navigator_net_selection_is_exact_and_self_invalidating() {
    let mut app = RSpiceApp::test_instance();
    let net = DesignNet {
        name: "PORT_OUT".to_owned(),
        authored_name: true,
        other_names: Vec::new(),
        class: rspice_design::connectivity::summary::NetClass::Signal,
        terminals: vec![rspice_design::connectivity::summary::NetTerminal {
            component_id: 9,
            reference: "X1".to_owned(),
            pin: "OUT".to_owned(),
        }],
        port: Some(rspice_app_state::state::PortDirection::Out),
        wire_ids: Vec::new(),
        domain: Default::default(),
    };
    let session = &mut app.state.model.schematic.session;
    session.editor.selection.select_only_component(9);
    session
        .editor
        .net_highlight
        .highlight_named_wires(&net.name, HashSet::new());
    assert!(app.state.model.whole_net_selection_matches(&net));

    let session = &mut app.state.model.schematic.session;
    session.editor.selection.select_only_component(10);
    session.editor.net_highlight.clear();
    assert!(!app.state.model.whole_net_selection_matches(&net));
}

// ------------------------------------------------------- rows from the keys

/// The search field hands the keyboard to the rows under it, and the vertical
/// keys walk them from there, Home and End to their ends. The ends hold
/// rather than wrap: a list that wraps takes a reader who meant to stop at
/// the bottom back to the top without saying so.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn down_from_the_search_field_steps_into_the_rows_and_the_vertical_keys_walk_them() {
    let mut app = interface_design();
    app.state.design.navigator.view.list = NavigatorList::Ports;
    let mut panel = NavigatorPanel::open(app);
    let [first, second, last] = [
        "ALPHA, #1 \u{00b7} in",
        "BETA, #2 \u{00b7} in",
        "GAMMA, #3 \u{00b7} out",
    ];

    panel.focus_filter();
    assert_eq!(
        panel.focused(),
        Some(SEARCH_HINT),
        "the field takes the keyboard it was asked for"
    );

    for (key, row) in [
        (egui::Key::ArrowDown, first),
        (egui::Key::ArrowDown, second),
        (egui::Key::ArrowDown, last),
        (egui::Key::ArrowDown, last),
        (egui::Key::ArrowUp, second),
        (egui::Key::Home, first),
        (egui::Key::ArrowUp, first),
        (egui::Key::End, last),
    ] {
        panel.press(key);
        assert_eq!(panel.focused(), Some(row), "{key:?}");
    }
}

/// Right and Left carry the triangle's own semantics: they disclose the row
/// the keyboard is on, and climb out of one that has nothing left to
/// disclose.
///
/// Both halves of each key matter. Right on an open row steps onto its first
/// child rather than doing nothing, and Left on a leaf climbs to the row that
/// holds it rather than doing nothing, which is what makes a deep design
/// walkable without a pointer at all.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_horizontal_keys_disclose_a_row_of_the_tree_and_climb_out_of_it() {
    let mut app = recursive_design();
    app.state.workbench.activate(Workspace::Design);
    let top = app.state.model.workspace.content.active_view.cell.clone();
    let mut panel = NavigatorPanel::open(app);
    let block = "XA, child";

    panel.focus_filter();
    panel.press(egui::Key::ArrowDown);
    assert_eq!(panel.focused(), Some(top.as_str()));
    panel.press(egui::Key::ArrowRight);
    assert_eq!(
        panel.focused(),
        Some(block),
        "Right on an open row steps onto the first row under it"
    );
    assert_eq!(panel.tree_row("XA").1, Some(false));

    panel.press(egui::Key::ArrowRight);
    assert_eq!(panel.tree_row("XA").1, Some(true));
    assert_eq!(
        panel.focused(),
        Some(block),
        "unfolding a row is reading it rather than moving off it"
    );

    // The triangle is a control of its own beside the row, and a step is from
    // row to row: it never lands on one.
    panel.press(egui::Key::ArrowDown);
    let child = panel.focused().map(str::to_owned);
    assert_eq!(child.as_deref(), Some("XLEAF, leaf"));

    panel.press(egui::Key::ArrowLeft);
    assert_eq!(
        panel.focused(),
        Some(block),
        "Left climbs out of a row with nothing under it to the row that holds it"
    );
    panel.press(egui::Key::ArrowLeft);
    assert_eq!(panel.tree_row("XA").1, Some(false), "and folds an open one");
    panel.press(egui::Key::ArrowLeft);
    assert_eq!(panel.focused(), Some(top.as_str()));
}

/// A step past the end of the panel brings the row it lands on into view, and
/// so does a part picked on the canvas. Only the rows in view are drawn, so
/// the last of them has to be there for the step to find.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_row_reached_by_a_key_or_picked_on_the_canvas_is_scrolled_into_view() {
    let height = 300.0;
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.document_mut_for_test().components = (1..=80)
        .map(|id| {
            let at = rspice_app_state::state::Point::new(100 * id as i32, 40);
            rspice_app_state::state::Component::new(id, ComponentType::Resistor, at)
                .with_name_value(format!("R{id}"), "1k")
        })
        .collect();
    app.state.sync_active_schematic_to_workspace();
    let mut panel = NavigatorPanel::open_within(app, height);
    let in_view = |panel: &NavigatorPanel, name: &str| {
        let row = panel.control(name).0;
        assert!(
            row.top() >= 0.0 && row.bottom() <= height,
            "{name} is scrolled into the panel: {row:?} in {height} px"
        );
    };
    assert!(
        panel.list_rows().len() < 40,
        "rows out of view are not drawn"
    );

    panel.focus_filter();
    panel.press(egui::Key::ArrowDown);
    panel.press(egui::Key::End);
    assert_eq!(panel.focused(), Some("R80, 1k"));
    // The scroll is animated, so it lands over the frames after the press
    // rather than inside it.
    panel.settle();
    in_view(&panel, "R80");

    let editor = &mut panel.app.state.model.schematic.session.editor;
    editor.selection.select_only_component(40);
    panel.settle();
    in_view(&panel, "R40");
}

/// The rows claim a key only while one of them holds the keyboard.
///
/// The canvas nudges a selection and traverses objects with the same four
/// arrows, and a panel that ate them from the side would take the canvas's
/// own keys away from it. Escape is never the rows' at all.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_rows_claim_the_arrows_only_while_one_holds_the_keyboard() {
    let mut app = interface_design();
    app.state.design.navigator.view.list = NavigatorList::Ports;
    let mut panel = NavigatorPanel::open(app);

    panel.press(egui::Key::ArrowDown);
    assert_eq!(panel.focused(), None);
    assert!(
        panel.survived(egui::Key::ArrowDown),
        "nothing in the panel holds the keyboard, so the press is the canvas's"
    );

    panel.focus_filter();
    for key in [
        egui::Key::ArrowDown,
        egui::Key::ArrowDown,
        egui::Key::ArrowRight,
    ] {
        panel.press(key);
        assert!(!panel.survived(key), "a row on the keyboard owns {key:?}");
    }
    assert!(panel.focused().is_some_and(|row| row.starts_with("BETA")));

    panel.press(egui::Key::Escape);
    assert!(
        panel.survived(egui::Key::Escape),
        "and nothing else: Escape goes on meaning put the tool away"
    );
}

/// The rows stand down while the menu of one is open.
///
/// The object menu is raised from the same rows this traversal walks, and a
/// keyboard-raised one is anchored to the row it came from — on every frame it
/// stays open, not only the frame that opened it. Rows that went on
/// answering the arrows would scroll that row, and the menu pinned to it, out
/// from under the reader looking at it. So they leave the press alone,
/// which is the guard the canvas already keeps over its own object traversal.
///
/// The press is the menu's: an open menu owns the keyboard, and Down walks to
/// its first row.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_open_row_menu_takes_the_arrows_back_from_the_rows() {
    let mut app = interface_design();
    app.state.design.navigator.view.list = NavigatorList::Ports;
    let mut panel = NavigatorPanel::open(app);
    panel.focus_filter();
    panel.press(egui::Key::ArrowDown);
    assert!(panel.focused().is_some_and(|row| row.starts_with("ALPHA")));

    panel.pass(vec![egui::Event::Key {
        key: egui::Key::F10,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::SHIFT,
    }]);
    panel.pass(Vec::new());
    assert!(
        panel.painted().lines().any(|line| line == "Properties…"),
        "Shift+F10 raised the focused row's menu: {}",
        panel.painted()
    );

    panel.press(egui::Key::ArrowDown);
    assert_eq!(
        panel.focused(),
        Some("Open"),
        "with the menu up the press is the menu's, which walks to its first row"
    );
}

// ---------------------------------------------------------- the search field

/// The filter offers the control that empties it exactly while there is
/// something to empty, and Escape does the same from the keyboard — leaving
/// the field, so one press both clears the query and gives the keyboard back.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_filter_is_emptied_by_its_own_control_and_by_escape() {
    let mut panel = NavigatorPanel::open(interface_design());
    panel.focus_filter();
    assert!(
        panel.control_if_present("Clear the filter").is_none(),
        "an empty filter has nothing to offer to empty"
    );

    panel
        .app
        .state
        .workbench
        .navigator_trees
        .filter_mut(Workspace::Design)
        .push_str("ALPHA");
    panel.pass(Vec::new());
    let clear = panel
        .control_if_present("Clear the filter")
        .expect("a filter holding a query offers the control that empties it")
        .0;
    assert!(
        clear.center().x > panel.control(SEARCH_HINT).0.center().x,
        "which sits in the field's own right inset"
    );

    panel.pass(click_events(clear.center()));
    panel.pass(Vec::new());
    assert_eq!(
        panel.app.state.workbench.navigator_filter(),
        "",
        "a press on it empties the query"
    );
    assert_eq!(
        panel.focused(),
        Some(SEARCH_HINT),
        "and leaves the reader in the field they were typing in"
    );

    panel
        .app
        .state
        .workbench
        .navigator_trees
        .filter_mut(Workspace::Design)
        .push_str("ALPHA");
    panel.pass(Vec::new());
    panel.press(egui::Key::Escape);
    assert_eq!(
        panel.app.state.workbench.navigator_filter(),
        "",
        "Escape empties it too"
    );
    assert_eq!(
        panel.focused(),
        None,
        "and hands the keyboard back rather than holding it in an empty field"
    );
    assert!(
        panel.control_if_present("Clear the filter").is_none(),
        "so the control goes with the query"
    );
}

/// Unfold the blocks `paths` name in the design tree.
#[cfg(not(target_arch = "wasm32"))]
fn expand_occurrences(app: &mut RSpiceApp, paths: &[&InstancePath]) {
    let nodes = paths
        .iter()
        .map(|path| node_of(app, path))
        .collect::<Vec<_>>();
    let tree = app
        .state
        .workbench
        .navigator_trees
        .for_workspace(Workspace::Design);
    for node in nodes {
        tree.expand(node);
    }
}

/// A click on a block's row in the tree finds the block on the sheet that
/// places it, selected and centred, and leaves the reader where they are; a
/// double-click goes into it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_occurrence_click_finds_the_block_and_a_double_click_descends() {
    let mut app = recursive_design();
    app.state.workbench.activate(Workspace::Design);
    expand_occurrences(&mut app, &[&InstancePath::root()]);
    let mut panel = NavigatorPanel::open(app);

    panel.click_tree("XA");

    let state = &panel.app.state;
    assert_eq!(
        state.model.workspace.content.occurrence_path(),
        InstancePath::root(),
        "a click stays on the sheet that places the block"
    );
    let editor = &state.model.schematic.session.editor;
    assert!(editor.selection.has_component(101));
    let position = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == 101)
        .map(|component| component.pos);
    assert_eq!(editor.center_request, position);

    let at = panel.tree_row("XA").0.center();
    let mut events = click_events(at);
    events.extend(click_events(at));
    panel.pass(events);
    panel.pass(Vec::new());

    assert_eq!(
        panel.app.state.model.workspace.content.occurrence_path(),
        InstancePath::root().child("XA").expect("nameable")
    );
}

/// A row that cannot be opened says why: a click finds the instance on the
/// sheet that places it and states the reason.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_recursive_occurrence_says_why_it_cannot_be_opened() {
    let mut app = recursive_design();
    app.state.workbench.activate(Workspace::Design);
    let xa = InstancePath::root().child("XA").expect("nameable");
    expand_occurrences(&mut app, &[&InstancePath::root(), &xa]);
    let mut panel = NavigatorPanel::open(app);

    panel.click_tree("XLOOP");

    let state = &mut panel.app.state;
    assert_eq!(state.model.workspace.content.occurrence_path(), xa);
    assert!(
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(202)
    );
    state.drain_notices(&egui::Context::default());
    assert!(
        state
            .prompt_text()
            .is_some_and(|text| text.starts_with("XLOOP cannot be opened")),
        "{:?}",
        state.prompt_text()
    );
}

// ------------------------------------------------- the menu of a placed cell

/// One right-click at `at`.
#[cfg(not(target_arch = "wasm32"))]
fn secondary_click_events(at: egui::Pos2) -> Vec<egui::Event> {
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    vec![egui::Event::PointerMoved(at), button(true), button(false)]
}

/// Rename, Copy, Move and Delete cell are offered where the reader is
/// drawing: each item of a block's menu opens the project's own dialog for
/// the cell it places, over the Design workspace, which stays where it was. A
/// block whose cell no library holds has none to act on, so its row offers
/// none of them.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_blocks_menu_opens_its_cells_dialog_over_the_design() {
    use egui::accesskit::Role;

    for (choice, title) in [
        ("Rename cell\u{2026}", "Rename cell"),
        ("Copy cell\u{2026}", "Copy cell"),
        ("Move cell\u{2026}", "Move cell"),
        ("Delete cell\u{2026}", "Delete cell"),
    ] {
        let mut app = design_with_a_broken_master();
        app.state.open_project_session();
        app.state.workbench.activate(Workspace::Design);
        // Somewhere for Move to take the cell.
        add_master(
            &mut app.state.model,
            "spare",
            "other",
            SchematicState::default(),
        );
        let mut panel = NavigatorPanel::open(app);
        expand_occurrences(&mut panel.app, &[&InstancePath::root()]);
        panel.pass(Vec::new());

        let missing = panel.tree_row("XGONE").0.center();
        panel.pass(secondary_click_events(missing));
        panel.pass(Vec::new());
        assert!(
            !panel.painted().lines().any(|line| line == choice),
            "a block whose cell is missing offers no {choice}: {}",
            panel.painted()
        );
        panel.press(egui::Key::Escape);

        let child = panel.tree_row("XA").0.center();
        panel.pass(secondary_click_events(child));
        panel.pass(Vec::new());
        panel.click(choice);

        let mut app = panel.app;
        app.after_contribution();
        let nodes = super::frame_nodes(&mut app);
        assert!(
            nodes
                .iter()
                .any(|node| node.role() == Role::Dialog && node.label() == Some(title)),
            "{choice} draws {title:?} over the Design workspace"
        );
        assert!(
            nodes.iter().any(|node| node.value() == Some("work/child")),
            "{title:?} names the cell the block places"
        );
        assert_eq!(app.state.workbench.workspace, Workspace::Design);
    }
}

/// A block's menu opens each view its cell has, and offers none it lacks.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_blocks_menu_opens_the_views_its_cell_has() {
    let mut app = design_with_a_broken_master();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    expand_occurrences(&mut app, &[&InstancePath::root()]);
    let mut panel = NavigatorPanel::open(app);

    let block = panel.tree_row("XA").0.center();
    panel.pass(secondary_click_events(block));
    panel.pass(Vec::new());
    let painted = panel.painted();
    assert!(
        !painted.contains("Open symbol") && !painted.contains("Open Verilog-A"),
        "the cell has neither view: {painted}"
    );
    panel.click("Open schematic");
    panel.app.after_contribution();
    assert_eq!(
        panel.app.state.model.workspace.content.active_view,
        CellViewRef::new("work", "child", "schematic")
    );
}
