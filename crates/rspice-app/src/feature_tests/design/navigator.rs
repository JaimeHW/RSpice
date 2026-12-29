//! The design navigator drawn through the design context a whole application
//! lends, or through the whole frame: the hierarchy tree, the library rows and
//! what their gestures open.

use crate::workbench::RSpiceApp;
use rspice_app_design::schematic::view::sheet_visibility::{self, SheetScope};
use rspice_app_design::workbench::design::navigator::tests::{
    add_master, announced_name, click_events, key_event, painted_panel, painted_runs, painted_text,
    placed, port, run_rect,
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

/// The navigator held open across frames, so a press and the frame that reads
/// it belong to one session.
///
/// A disclosure is only worth anything if it survives the frame it was set in,
/// and a case that wrote the persisted flag itself would prove nothing about
/// the band the reader actually presses.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct NavigatorPanel {
    pub(super) ctx: egui::Context,
    pub(super) app: RSpiceApp,
    /// The dock's height, which is what decides whether the rail scrolls.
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
    /// The panel at a height every rail fits in, so a case that is not about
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
                        navigator(ui, &mut app.design_cx());
                    });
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

    /// Fold every rail this design draws.
    ///
    /// What is left is the panel's own bands, so the order a traversal has to
    /// produce is the order [`DESIGN_NAVIGATOR_SECTION_ORDER`] declares rather
    /// than whatever the fixture happens to place inside them.
    pub(super) fn fold_every_section(&mut self) {
        for section in DESIGN_NAVIGATOR_SECTION_ORDER {
            let title = section.title();
            if self.band_if_present(title).is_some() {
                self.click(title);
            }
        }
    }

    /// The one band announcing `title`, or nothing when this design draws no
    /// such rail.
    ///
    /// Absence is an answer — the RF ports band is drawn only above a design
    /// that places a port — but a title announced *twice* never is, so that
    /// stays a failure either way.
    pub(super) fn band_if_present(&self, title: &str) -> Option<(egui::Rect, Option<bool>)> {
        let hits = self
            .controls
            .iter()
            .filter(|(label, _, _)| label == title)
            .collect::<Vec<_>>();
        assert!(
            hits.len() <= 1,
            "expected at most one control announcing {title:?}, found {}; the rail announces: \
             {:#?}",
            hits.len(),
            self.controls
                .iter()
                .map(|(label, _, _)| label.as_str())
                .collect::<Vec<_>>()
        );
        hits.first().map(|(_, rect, expanded)| (*rect, *expanded))
    }

    /// The one band announcing `title`, which this design is expected to draw.
    pub(super) fn band(&self, title: &str) -> (egui::Rect, Option<bool>) {
        self.band_if_present(title).unwrap_or_else(|| {
            panic!(
                "expected a control announcing {title:?}; the rail announces: {:#?}",
                self.controls
                    .iter()
                    .map(|(label, _, _)| label.as_str())
                    .collect::<Vec<_>>()
            )
        })
    }

    /// The disclosure position the band publishes to a screen reader.
    pub(super) fn expanded(&self, title: &str) -> Option<bool> {
        self.band(title).1
    }

    /// Press the band, then settle the frame the press produced.
    pub(super) fn click(&mut self, title: &str) {
        let at = self.band(title).0.center();
        self.pass(click_events(at));
        self.pass(Vec::new());
    }

    /// The count the section states, read from the band its own title is
    /// painted in rather than from the frame at large.
    pub(super) fn stated_count(&self, title: &str) -> Option<String> {
        let heading = title.to_owned();
        let band = self
            .runs
            .iter()
            .find(|(run, _, _)| run.as_str() == heading)?
            .1;
        self.runs
            .iter()
            .find(|(run, rect, _)| {
                run.as_str() != heading && (rect.center().y - band.center().y).abs() <= 2.0
            })
            .map(|(run, _, _)| run.clone())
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

    /// Every run one section painted under its own band.
    ///
    /// Read from the band down to the next one rather than from the frame at
    /// large, because the rails answer about one design and say the same words
    /// about it: a port named `ALPHA` puts `ALPHA` in the ports rail and in the
    /// nets rail both, and a search of the whole frame would call a folded
    /// section open on the strength of its neighbour.
    pub(super) fn rows_under(&self, title: &str) -> Vec<String> {
        let band = self.band(title).0;
        let next = DESIGN_NAVIGATOR_SECTION_ORDER
            .iter()
            .map(|section| section.title())
            .filter(|other| *other != title)
            .filter_map(|other| self.band_if_present(other))
            .map(|(rect, _)| rect.top())
            .filter(|top| *top > band.top())
            .fold(f32::INFINITY, f32::min);
        self.runs
            .iter()
            .filter(|(_, rect, _)| rect.top() >= band.bottom() && rect.bottom() <= next)
            .map(|(run, _, _)| run.clone())
            .collect()
    }
}

/// The object rails answer about the sheet on screen when the reader asks
/// them to, and about the whole cell view until then.
///
/// Asked of the Stimuli rail, which is where a source is listed: named
/// signals is the plan's saved probes, and a probe has no sheet of its own.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_sheet_scope_narrows_the_object_rails_to_the_active_sheet() {
    let mut app = two_sheet_named_signals();
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);

    sheet_visibility::set_sheet_scope(&ctx, SheetScope::AllSheets);
    let every_sheet = painted_panel(&ctx, |ui| {
        stimulus_section(ui, &mut app.design_cx());
    });
    assert!(
        every_sheet.contains("VIN") && every_sheet.contains("VBIAS"),
        "the default scope lists the whole cell view: {every_sheet}"
    );

    sheet_visibility::set_sheet_scope(&ctx, SheetScope::ActiveSheet);
    let this_sheet = painted_panel(&ctx, |ui| {
        stimulus_section(ui, &mut app.design_cx());
    });
    assert!(
        this_sheet.contains("VIN"),
        "an object on the active sheet is kept: {this_sheet}"
    );
    assert!(
        !this_sheet.contains("VBIAS"),
        "an object owned by another sheet is filtered out: {this_sheet}"
    );
}

/// The scope is a reading position, not an edit: moving it must leave the
/// governed catalog and the project revision exactly where they were.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn moving_the_sheet_scope_never_touches_the_project() {
    let mut app = two_sheet_named_signals();
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let revision = app.state.model.workspace.content.project.revision().get();
    let catalog = app.state.model.workspace.content.design_management.clone();

    for scope in SheetScope::OPTIONS {
        sheet_visibility::set_sheet_scope(&ctx, scope);
        let _ = painted_panel(&ctx, |ui| navigator(ui, &mut app.design_cx()));
    }

    assert_eq!(
        app.state.model.workspace.content.project.revision().get(),
        revision
    );
    assert_eq!(app.state.model.workspace.content.design_management, catalog);
}

/// The unfold is a reading position held per workspace, so a second frame
/// reads back what the first left and another workspace reads its own.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn navigator_tree_expansion_survives_a_re_render_and_is_per_workspace() {
    let mut app = recursive_design();
    app.state.workbench.activate(Workspace::Design);
    let root = NavigatorTreeNode::Occurrence(InstancePath::root().fold_key());
    let instance = NavigatorTreeNode::Occurrence(
        InstancePath::root()
            .child("XA")
            .expect("the fixture instance is nameable")
            .fold_key(),
    );
    for node in [root.clone(), instance.clone()] {
        app.state
            .workbench
            .navigator_trees
            .for_workspace(Workspace::Design)
            .expand(node);
    }

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut frame = || {
        painted_text(&ctx.run_headless(Default::default(), |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    ui.set_width(260.0);
                    hierarchy_tree::occurrences_section(ui, &mut app.design_cx());
                });
        }))
    };
    let first = frame();
    let second = frame();
    assert!(
        first.contains("XLEAF") && second.contains("XLEAF"),
        "an unfolded node keeps its children across frames: {second}"
    );
    assert!(
        second.contains("XLOOP") && second.contains("recursive"),
        "the recursive occurrence is painted and marked: {second}"
    );

    assert!(
        app.state
            .workbench
            .navigator_trees
            .for_workspace(Workspace::Design)
            .is_expanded(&instance)
    );
    assert!(
        !app.state
            .workbench
            .navigator_trees
            .for_workspace(Workspace::Verify)
            .is_expanded(&root),
        "one workspace's unfold is not another's"
    );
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
fn the_nets_section_of_an_unresolved_configuration_lists_no_buffer_nets() {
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

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);

    let resolved = painted_text(&ctx.run_headless(Default::default(), |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                ui.set_width(260.0);
                net_section(ui, &mut app.design_cx());
            });
    }));
    assert!(
        resolved.contains("VOUT"),
        "the fixture sheet lists its net while the configuration resolves: {resolved}"
    );

    unresolve_configuration(&mut app.state);

    let refused = painted_text(&ctx.run_headless(Default::default(), |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                ui.set_width(260.0);
                net_section(ui, &mut app.design_cx());
            });
    }));
    assert!(
        !refused.contains("XABSENT"),
        "Problems states why once, and the rail does not repeat it: {refused}"
    );
    assert!(
        !refused.contains("VOUT"),
        "an unresolved configuration must not fall back to the editor buffer: {refused}"
    );
}

/// A net row announces its connection count, not only its name.
///
/// The nets rail paints the count in the meta column and the shared indented
/// row published the label alone, so a reader working by ear was told a net
/// exists and never how many pins reach it — which is the one number that
/// separates a wired node from a stub. The Stimulus Library's own case is in
/// `design::navigator::stimulus`; both rails are painted by
/// `nav_row_indented_styled_with_metrics`, and this pair is what holds it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_net_row_announces_the_meta_column_it_paints() {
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

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let output = ctx.run_headless(Default::default(), |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                ui.set_width(260.0);
                net_section(ui, &mut app.design_cx());
            });
    });
    let announced = output
        .platform_output
        .accesskit_update
        .expect("AccessKit tree")
        .nodes
        .into_iter()
        .filter_map(|(_, node)| announced_name(&node))
        .collect::<Vec<_>>();

    assert!(
        !announced.iter().any(|name| name == "VOUT"),
        "the row dropped its meta column on the way to AccessKit: {announced:?}"
    );
    assert!(
        announced.iter().any(|name| name.starts_with("VOUT, ")),
        "the net row must announce the count it paints beside the name: {announced:?}"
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
    let mut panel = NavigatorPanel::open(app);

    let net_row = |panel: &NavigatorPanel| {
        panel
            .controls
            .iter()
            .find(|(label, _, _)| label == "VOUT, 1")
            .map(|(_, rect, expanded)| (*rect, *expanded))
            .unwrap_or_else(|| {
                panic!(
                    "the nets rail announces: {:#?}",
                    panel.announced_rows(|_| true)
                )
            })
    };
    let (row, expanded) = net_row(&panel);
    assert_eq!(expanded, Some(false), "a net with pins on it starts folded");
    let caret = panel
        .controls
        .iter()
        .find(|(label, rect, _)| {
            label == "Expand" && (rect.center().y - row.center().y).abs() < 1.0
        })
        .map(|(_, rect, _)| rect.center())
        .expect("the net row carries its own disclosure control");
    panel.pass(click_events(caret));
    panel.pass(Vec::new());
    assert_eq!(net_row(&panel).1, Some(true), "the caret unfolds the net");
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

/// A declared bus is one row of the nets rail, its declaration and its
/// width, folding the nets its bits are in the order the declaration lists
/// them and in its own spelling, as Virtuoso's navigator shows a bus. The
/// bits were four rows of their own at the top of the rail, in the deck's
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
    let mut panel = NavigatorPanel::open(app);

    let bus_rows = |panel: &NavigatorPanel| panel.announced_rows(|label| label.starts_with("DATA"));
    assert_eq!(
        bus_rows(&panel),
        ["DATA<3:0>, [4]"],
        "the bus is one row and its bits are not rows of their own"
    );
    let (row, expanded) = panel
        .controls
        .iter()
        .find(|(label, _, _)| label == "DATA<3:0>, [4]")
        .map(|(_, rect, expanded)| (*rect, *expanded))
        .expect("the bus row is announced");
    assert_eq!(expanded, Some(false), "a bus starts folded");
    let caret = panel
        .controls
        .iter()
        .find(|(label, rect, _)| {
            label == "Expand" && (rect.center().y - row.center().y).abs() < 1.0
        })
        .map(|(_, rect, _)| rect.center())
        .expect("the bus row carries its own disclosure control");
    panel.pass(click_events(caret));
    panel.pass(Vec::new());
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

/// The object menu answers the same key on the navigator's own rails. A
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
        if focused_label(&output).as_deref() == Some("ALPHA") {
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
    let find = run_rect(&runs, "Filter by ALPHA").unwrap_or_else(|| {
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

/// One frame's input for the navigator alone, in a dock every rail fits in.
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
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_parent_a_path_click_ascends_to_draws_on_the_frame_the_click_repaints() {
    let mut app = recursive_design();
    app.state.workbench.workspace = Workspace::Design;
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
    let _ = frame(&mut app, Vec::new());
    let settled = frame(&mut app, Vec::new());
    let at = run_rect(&painted_runs(&settled), "/XA")
        .expect("below the root the path row names the occurrence")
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

/// A named signal's row shows its probe where the design draws it, never
/// the test's outputs in its place: a probe placed inside block X1, whose
/// row reads the engine's `V(x1.n1)`, descends to /X1 and selects the net,
/// from the root and from /X1 itself; a current named by the engine's name
/// for a resistor drawn C4, `RC4`, selects C4.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_named_signal_row_reveals_a_probe_inside_a_block() {
    use rspice_app_state::state::{Component, NetLabel, Point, SavedOutput, Wire};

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
    let model = &mut app.state.model;
    let plan = model.sim_setup.stable_analysis_plan().unwrap().id();
    for (name, expression) in [("V(/X1/N1)", "V(x1.n1)"), ("I(C4)", "I(RC4)")] {
        let output = SavedOutput::new(
            name,
            expression,
            rspice_app_state::state::SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .unwrap();
        model
            .workspace
            .content
            .add_saved_output(plan, output)
            .unwrap();
    }
    app.state.workbench.activate(Workspace::Design);
    let block_net = |panel: &mut NavigatorPanel, from: &str| {
        panel.click("V(/X1/N1)");
        panel.app.after_contribution();
        let state = &panel.app.state;
        assert_eq!(
            state.workbench.workspace,
            Workspace::Design,
            "from {from} the row stays on the drawing: {:?}",
            state.prompt_text()
        );
        assert_eq!(
            state.model.workspace.content.occurrence_path(),
            InstancePath::parse("/X1").unwrap(),
            "from {from} the row lands in X1"
        );
        assert!(
            state.model.schematic.session.editor.selection.has_wire(91),
            "from {from} the row selects X1's net"
        );
    };
    let mut panel = NavigatorPanel::open(app);
    block_net(&mut panel, "the root");
    panel.pass(Vec::new());
    block_net(&mut panel, "X1");

    let root = InstancePath::root();
    hierarchy_tree::open_occurrence(
        &mut panel.app.state.design,
        &mut panel.app.state.model,
        &mut panel.app.state.workbench,
        &panel.app.state.runs,
        &root,
    );
    panel.pass(Vec::new());
    panel.click("I(C4)");
    panel.app.after_contribution();
    let state = &panel.app.state;
    assert_eq!(state.workbench.workspace, Workspace::Design);
    assert!(
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(9102),
        "the row selects the part the engine calls RC4"
    );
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
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut listed = |query: &str| {
        app.state.workbench.set_navigator_filter(query);
        painted_panel(&ctx, |ui| {
            stimulus_section(ui, &mut app.design_cx());
        })
        .contains("VDATA")
    };

    assert!(listed("prbs"), "the type's plain name finds the source");
    assert!(
        listed("lfsr"),
        "and so does the keyword its line is written with"
    );
    assert!(!listed("trnoise"), "another type's keyword does not");
}
