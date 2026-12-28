//! The frame driver the Verilog-A flow tests share with the shell's own
//! whole-frame tests, and the device they build: someone at the
//! application driving whole frames, a new project and a Verilog-A device
//! created from its canvas, compiled, placed, wired and run. The flow tests
//! themselves are the source feature's, in feature_tests/code/veriloga_flow.

use rspice_ui_kit::raster::HeadlessContext as _;
use std::time::{Duration, Instant};

use super::*;
use rspice_app_code::workbench::app::dialogs::library::new_veriloga_device::PortDraft;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::{
    CellViewRef, Component, ComponentType, Point, PortDirection, SymbolDocument, Tool,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_design::library::metadata::{cell_parameter_contract, decode_source_view_ports};
use rspice_design::symbol::generated::GENERATED_SYMBOL_VIEW;

const SIZE: egui::Vec2 = egui::vec2(1440.0, 900.0);
pub(crate) const CELL: &str = "vcvs_gain";
/// The device's ports: the inputs, the outputs and the inouts.
pub(crate) const PORTS: [&str; 3] = ["inp inn", "out", "gnd"];
/// The module the user writes: `out` driven `gain` times the input
/// difference above `gnd`.
pub(crate) const MODULE: &str = "`include \"disciplines.vams\"\n\nmodule vcvs_gain(inp, inn, out, gnd);\n  input inp, inn;\n  output out;\n  inout gnd;\n  electrical inp, inn, out, gnd;\n  (* units=\"V/V\", desc=\"Voltage gain\" *) parameter real gain = 10 from (0:inf);\n  analog V(out, gnd) <+ gain * (V(inp) - V(inn));\nendmodule\n";

/// Someone at the application: its egui context, the application, what the
/// last frame named for a screen reader, with where it drew each name, and
/// what its live status regions said.
pub(crate) struct User {
    pub(crate) ctx: egui::Context,
    pub(crate) app: RSpiceApp,
    /// How large the window is.
    pub(crate) size: egui::Vec2,
    pub(crate) named: Vec<(String, egui::Rect)>,
    /// The named nodes of the last frame that are ticked or not.
    pub(crate) toggled: Vec<(String, bool)>,
    /// What the last frame's named nodes also said of themselves.
    pub(crate) described: Vec<(String, String)>,
    pub(crate) live: Vec<String>,
    /// What the last frame painted.
    pub(crate) shapes: Vec<egui::epaint::ClippedShape>,
    /// The nodes of the last frame, by name.
    pub(crate) node_ids: Vec<(String, egui::accesskit::NodeId)>,
    /// The named nodes of the last frame with their roles and where each
    /// was drawn, for a name that controls of several roles share.
    roles: Vec<(
        String,
        egui::accesskit::NodeId,
        egui::accesskit::Role,
        Option<egui::Rect>,
    )>,
    /// The name of the node holding the keyboard in the last frame.
    pub(crate) focused: Option<String>,
    /// What the host says of its windows beside the main one, on every
    /// frame until it is changed.
    pub(crate) windows: egui::ViewportIdMap<egui::ViewportInfo>,
    /// What the frames asked of the host's windows, oldest first, until a
    /// test takes it.
    pub(crate) commands: Vec<(egui::ViewportId, egui::ViewportCommand)>,
}

impl User {
    pub(crate) fn new(app: RSpiceApp) -> Self {
        let ctx = egui::Context::default();
        // The keys pressed are those of Windows and Linux.
        ctx.set_os(egui::os::OperatingSystem::Nix);
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut user = Self {
            ctx,
            app,
            size: SIZE,
            named: Vec::new(),
            toggled: Vec::new(),
            described: Vec::new(),
            live: Vec::new(),
            shapes: Vec::new(),
            node_ids: Vec::new(),
            roles: Vec::new(),
            focused: None,
            windows: egui::ViewportIdMap::default(),
            commands: Vec::new(),
        };
        user.app.symbol_library =
            rspice_app_design::schematic::symbols::SymbolLibrary::load_embedded().ok();
        user.app.state.workbench.inspector_visible = true;
        user.settle();
        user
    }

    /// One application frame, in the order `eframe::App::ui` runs one, closed
    /// at its own boundary: every step that drives the design, the compile,
    /// the run, the selection's cross-probe and the live session. The account
    /// and autosave have no part in this flow.
    pub(crate) fn frame(&mut self, events: Vec<egui::Event>) {
        let Self {
            ctx,
            app,
            size,
            named,
            toggled,
            described,
            live,
            shapes,
            node_ids,
            roles,
            focused,
            windows,
            commands,
        } = self;
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, *size)),
            events,
            ..Default::default()
        };
        raw.viewports
            .extend(windows.iter().map(|(id, info)| (*id, info.clone())));
        let output = ctx.run_headless(raw, |ui| {
            let ctx = ui.ctx().clone();
            let before = FrameSimulationInput::capture(&app.state);
            app.prepare_frame(&ctx);
            app.meet_live_session(&ctx);
            app.render_frame_chrome(ui);
            app.render_secondary_application_windows(&ctx);
            #[cfg(not(target_arch = "wasm32"))]
            app.render_plot_window(&ctx);
            app.refresh_live_checks(&ctx);
            app.render_frame_dialogs(&ctx);
            app.end_frame(&before);
        });
        *shapes = output.shapes;
        for (id, viewport) in output.viewport_output {
            commands.extend(viewport.commands.into_iter().map(|command| (id, command)));
        }
        named.clear();
        toggled.clear();
        described.clear();
        live.clear();
        node_ids.clear();
        roles.clear();
        *focused = None;
        let update = output.platform_output.accesskit_update;
        let focus = update.as_ref().map(|update| update.focus);
        for (id, node) in update.into_iter().flat_map(|update| update.nodes) {
            if let Some(name) = node.label() {
                node_ids.push((name.to_owned(), id));
                roles.push((
                    name.to_owned(),
                    id,
                    node.role(),
                    node.bounds().map(|bounds| {
                        egui::Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        )
                    }),
                ));
                if let Some(state) = node.toggled() {
                    toggled.push((name.to_owned(), state == egui::accesskit::Toggled::True));
                }
                if Some(id) == focus {
                    *focused = Some(name.to_owned());
                }
            }
            if node.role() == egui::accesskit::Role::Status
                && node.live().is_some()
                && let Some(label) = node.label()
            {
                live.push(label.to_owned());
            }
            if let (Some(name), Some(description)) = (node.label(), node.description()) {
                described.push((name.to_owned(), description.to_owned()));
            }
            let (Some(name), Some(bounds)) = (node.label().or_else(|| node.value()), node.bounds())
            else {
                continue;
            };
            named.push((
                name.to_owned(),
                egui::Rect::from_min_max(
                    egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                    egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                ),
            ));
        }
    }

    pub(crate) fn settle(&mut self) {
        self.frame(Vec::new());
        self.frame(Vec::new());
    }

    /// Put the keyboard on `name`, as a screen reader does.
    pub(crate) fn focus_on(&mut self, name: &str) {
        let target = self
            .node_ids
            .iter()
            .find(|(candidate, _)| candidate == name)
            .unwrap_or_else(|| panic!("no node named {name:?}: {:?}", self.node_ids))
            .1;
        self.focus(target);
    }

    /// The node named `name` with `role` in the last frame, where controls
    /// of other roles share its name, such as a list row and its check box:
    /// its id, and where it was drawn.
    fn with_role(
        &self,
        name: &str,
        role: egui::accesskit::Role,
    ) -> (egui::accesskit::NodeId, Option<egui::Rect>) {
        self.roles
            .iter()
            .find(|(candidate, _, held, _)| candidate == name && *held == role)
            .map(|(_, id, _, rect)| (*id, *rect))
            .unwrap_or_else(|| panic!("no {role:?} named {name:?}"))
    }

    /// The keyboard given to the node named `name` with `role`.
    pub(crate) fn focus_on_role(&mut self, name: &str, role: egui::accesskit::Role) {
        let (target, _) = self.with_role(name, role);
        self.focus(target);
    }

    /// The node named `name` with `role` pressed at its centre.
    pub(crate) fn click_role(&mut self, name: &str, role: egui::accesskit::Role) {
        let (_, rect) = self.with_role(name, role);
        let at = rect
            .unwrap_or_else(|| panic!("the {role:?} named {name:?} is drawn"))
            .center();
        self.press(at, egui::PointerButton::Primary);
        self.settle();
    }

    /// The keyboard given to the node `target`, as a screen reader gives it.
    fn focus(&mut self, target: egui::accesskit::NodeId) {
        self.frame(vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Focus,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            },
        )]);
        self.settle();
    }

    /// Where the last frame drew `name`.
    pub(crate) fn find(&self, name: &str) -> Option<egui::Rect> {
        self.named
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, rect)| *rect)
    }

    /// Whether the control named `name` was ticked in the last frame.
    pub(crate) fn ticked(&self, name: &str) -> Option<bool> {
        self.toggled
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, ticked)| *ticked)
    }

    pub(crate) fn expect(&self, name: &str) -> egui::Rect {
        self.find(name).unwrap_or_else(|| {
            panic!(
                "nothing on screen is named {name:?}; named: {:?}",
                self.named.iter().map(|(name, _)| name).collect::<Vec<_>>()
            )
        })
    }

    pub(crate) fn press(&mut self, at: egui::Pos2, button: egui::PointerButton) {
        self.frame(vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        self.frame(vec![egui::Event::PointerButton {
            pos: at,
            button,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
    }

    pub(crate) fn click(&mut self, name: &str) {
        let at = self.expect(name).center();
        self.press(at, egui::PointerButton::Primary);
        self.settle();
    }

    /// Frame until `done` holds, as the application would while it waits.
    pub(crate) fn wait_for(&mut self, what: &str, done: impl Fn(&RSpiceApp) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(300);
        while !done(&self.app) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
            self.frame(Vec::new());
        }
    }

    pub(crate) fn component(&self, id: u64) -> Component {
        self.app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .cloned()
            .expect("the component is on the sheet")
    }

    /// Place `kind` with its first terminal on `terminal`, as a placement
    /// click on the canvas does.
    pub(crate) fn place(&mut self, kind: ComponentType, terminal: Point) -> u64 {
        let anchor = Component::new(0, kind, Point::origin())
            .terminal_positions_resolved(None)
            .first()
            .map(|(_, offset)| *offset)
            .expect("the device has a terminal");
        let mut placed = None;
        let schematic = &mut self.app.state.model.schematic;
        assert!(
            schematic.with_undo(format!("place {}", kind.display_name()), |schematic| {
                placed = Some(schematic.add_armed_component(kind, terminal - anchor));
            })
        );
        placed.expect("the device is placed")
    }

    /// Draw a wire through `points` with the canvas's wire tool.
    pub(crate) fn wire(&mut self, points: &[Point]) {
        let schematic = &mut self.app.state.model.schematic;
        schematic.start_wire(points[0]);
        for point in &points[1..] {
            schematic.extend_wire(*point);
        }
        assert!(
            schematic.finish_wire(|_| false).is_some(),
            "the wire is drawn"
        );
    }

    /// The other terminal of a two-terminal device placed by [`Self::place`].
    pub(crate) fn second_terminal(&self, id: u64) -> Point {
        self.component(id)
            .terminal_positions_resolved(None)
            .get(1)
            .map(|(_, at)| *at)
            .expect("a second terminal")
    }
}

/// What one Run plan consumed and produced: the deck, and the voltage of the
/// node `out` drives at the operating point and every point computed after it.
pub(crate) struct RunOutcome {
    pub(crate) deck: String,
    pub(crate) out_volts: Vec<f64>,
}

/// The device as the flow leaves it: its view.
pub(crate) struct Device {
    pub(crate) view: CellViewRef,
}

/// Steps 1 and 2: a new project, and the device `cell` with `ports` typed in
/// its port table, created from its canvas. Returns the top
/// schematic and the device's view, which the Design workspace shows.
pub(crate) fn new_device(cell: &str, ports: [&str; 3]) -> (User, CellViewRef, CellViewRef) {
    let (mut user, top) = new_project();
    let library = top.library.clone();

    // 2. A right-click on the empty canvas, then New Verilog-A device….
    let canvas = user.expect("Schematic canvas");
    user.press(canvas.center(), egui::PointerButton::Secondary);
    user.settle();
    user.click("New Verilog-A device…");
    let form = &mut user.app.state.code.new_veriloga_device;
    assert!(form.open, "the canvas row opens the form");
    assert_eq!(
        form.library, library,
        "the form offers the project's design library"
    );
    form.name = cell.to_owned();
    form.ports = port_rows(ports);
    user.settle();
    user.click("Create");
    let view = CellViewRef::new(&library, cell, "veriloga");
    assert!(!user.app.state.code.new_veriloga_device.open);
    assert_eq!(user.app.state.model.workspace.content.active_view, view);
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    (user, top, view)
}

/// The table's rows for `ports`, the names of the inputs, the outputs and
/// the inouts, each list in the order typed.
pub(crate) fn port_rows(ports: [&str; 3]) -> Vec<PortDraft> {
    [PortDirection::In, PortDirection::Out, PortDirection::InOut]
        .into_iter()
        .zip(ports)
        .flat_map(|(direction, names)| {
            names
                .split_whitespace()
                .map(move |name| PortDraft::new(name, direction))
        })
        .collect()
}

/// Step 1: File → New project. Returns the project's top schematic, which
/// the Design workspace shows.
pub(crate) fn new_project() -> (User, CellViewRef) {
    let mut user = User::new(RSpiceApp::test_instance());

    // 1. File → New project, not keeping the session's unsaved scratch work.
    user.app.execute_command_key(ids::NEW_PROJECT);
    user.settle();
    if user.app.state.workbench.confirmation_dialog.visible {
        user.click("Don't save");
    }
    assert!(
        user.app.state.project.new_project.open,
        "New project asks for the project's identity"
    );
    user.app.state.project.new_project.name = "Verilog-A flow".to_owned();
    user.settle();
    user.click("Create");
    assert!(
        !user.app.state.project.new_project.open,
        "the project is created"
    );
    let project = &user.app.state.model.workspace.content.project;
    let (library, top_cell) = (project.root_library.clone(), project.top_cell.clone());
    let top = CellViewRef::new(&library, &top_cell, "schematic");
    assert_eq!(user.app.state.model.workspace.content.active_view, top);
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    (user, top)
}

/// Frame until the editor has read the source in front as it stands, as it
/// does once its writer pauses: the outline, the rails and the language
/// tools answer from that reading.
pub(crate) fn wait_for_reading(user: &mut User) {
    user.wait_for("the editor's reading of the source", |app| {
        let veriloga = &app.state.code.source_editing.veriloga;
        rspice_app_code::workbench::documents::source_editing::selected_veriloga_source_in(
            &app.state.model,
        )
        .is_ok_and(|selected| {
            veriloga
                .reading
                .as_ref()
                .is_some_and(|reading| reading.reads(selected.bundle()))
        })
    });
    user.settle();
}

/// Compile the open view as the toolbar's Compile does, and frame until the
/// result is published.
pub(crate) fn compile(user: &mut User) {
    assert!(
        user.app
            .command_key_enabled(SourceCommand::CompileVerilogA.key())
    );
    user.app
        .execute_command_key(SourceCommand::CompileVerilogA.key());
    user.wait_for("the compile result", |app| {
        !app.state.code.source_editing.veriloga.compiles.busy()
    });
    user.settle();
}

/// Steps 1 to 7: a new project, the device created from the canvas, written,
/// compiled, placed in the top schematic, wired and set to `gain=5`.
pub(crate) fn wired_device() -> (User, Device) {
    let (mut user, top, view) = new_device(CELL, PORTS);
    let top_cell = top.cell.clone();

    // 3. The module.
    super::veriloga_interface_tests::edit_source(&mut user.app, MODULE);
    user.settle();

    // 4. Compile, which asks nothing: the next frame starts it, and the frame
    // loop publishes it.
    compile(&mut user);
    assert!(!user.app.state.application_modal_open());
    assert!(
        user.app
            .state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_failure()
            .is_none(),
        "{:?}",
        user.app
            .state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_failure()
    );
    assert!(
        user.app
            .state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_receipt()
            .is_some()
    );

    // 5. The cell's interface, symbol and parameters, and the offer.
    let cell = user
        .app
        .state
        .model
        .library_manager
        .get_library(&view.library)
        .and_then(|library| library.get_cell(CELL))
        .expect("the cell");
    let module_view = cell.get_view("veriloga").expect("the veriloga view");
    let ports = module_view
        .metadata
        .get("veriloga.ports")
        .and_then(|encoded| decode_source_view_ports(encoded))
        .expect("the compile states the cell's ports");
    assert_eq!(
        ports
            .iter()
            .map(|port| port.name.as_str())
            .collect::<Vec<_>>(),
        ["inp", "inn", "out", "gnd"]
    );
    let symbol = SymbolDocument::load_from_view(
        cell.get_view(GENERATED_SYMBOL_VIEW)
            .expect("the generated symbol view"),
    )
    .expect("the symbol loads");
    assert_eq!(symbol.pins.len(), 4);
    let contract = cell_parameter_contract(cell, Some(module_view)).expect("a valid contract");
    assert!(
        contract.iter().any(|parameter| parameter.name == "gain"),
        "{contract:?}"
    );
    let place = format!("Place in {top_cell}");
    assert!(user.find(&place).is_some(), "the toolbar offers {place}");

    // 6. Place in …, then a placement click on the schematic.
    user.click(&place);
    assert!(
        !user
            .app
            .state
            .prompt_text()
            .is_some_and(|text| text.contains("armed")),
        "the armed cursor is the answer: {:?}",
        user.app.state.prompt_text()
    );
    assert_eq!(user.app.state.model.workspace.content.active_view, top);
    assert_eq!(
        user.app.state.model.schematic.session.editor.tool,
        Tool::Place(ComponentType::CellInstance)
    );
    let canvas = user.expect("Schematic canvas");
    user.press(canvas.center(), egui::PointerButton::Primary);
    user.settle();
    user.app.state.model.schematic.cancel_tool();
    let instances = user
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| {
            component
                .library_cell
                .as_ref()
                .is_some_and(|binding| binding.cell == CELL)
        })
        .map(|component| component.id)
        .collect::<Vec<_>>();
    let &[instance] = instances.as_slice() else {
        panic!("one click places one instance: {instances:?}");
    };
    let symbols = rspice_app_design::schematic::view::schematic_symbol_context(&user.app.state);
    let placed = user.component(instance);
    assert!(
        symbols.resolved_symbol(&placed).is_some(),
        "the canvas draws the instance's generated symbol, not an unresolved cell"
    );
    let pins = symbols.named_terminal_points(&placed);
    let pin = |name: &str| {
        pins.iter()
            .find(|(pin, _)| pin == name)
            .map(|(_, at)| *at)
            .unwrap_or_else(|| panic!("the instance draws pin {name}: {pins:?}"))
    };
    let (inp, inn, out, gnd) = (pin("inp"), pin("inn"), pin("out"), pin("gnd"));

    // `inp` from a 1 V source over ground, far enough out that the source's
    // value reads clear of the `inn` route.
    let source_plus = inp + Point::new(-100, 0);
    user.wire(&[inp, source_plus]);
    let source = user.place(ComponentType::VoltageSource, source_plus);
    let source_minus = user.second_terminal(source);
    let source_ground = source_minus + Point::new(0, 20);
    user.wire(&[source_minus, source_ground]);
    user.place(ComponentType::Ground, source_ground);
    let expected = user.component(source);
    let mut one_volt = expected.clone();
    one_volt.value = "1".to_owned();
    assert_eq!(
        user.app
            .state
            .model
            .edit_component_transaction(&expected, one_volt, "edit value"),
        Ok(true)
    );
    // `inn` and `gnd` to ground.
    for (terminal, step) in [(inn, -20), (gnd, 20)] {
        let ground = terminal + Point::new(step, 40);
        user.wire(&[terminal, terminal + Point::new(step, 0), ground]);
        user.place(ComponentType::Ground, ground);
    }
    // `out` into a 1 kΩ load to ground.
    let load_plus = out + Point::new(40, 0);
    user.wire(&[out, load_plus]);
    let load = user.place(ComponentType::Resistor, load_plus);
    assert_eq!(user.component(load).value, "1k");
    let load_minus = user.second_terminal(load);
    let load_ground = load_minus + Point::new(20, 60);
    user.wire(&[load_minus, load_minus + Point::new(20, 0), load_ground]);
    user.place(ComponentType::Ground, load_ground);
    user.settle();

    // 7. gain=5, typed into the inspector's row for it.
    user.app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(instance);
    user.settle();
    user.click("gain, V/V");
    user.frame(vec![
        egui::Event::Key {
            key: egui::Key::A,
            physical_key: Some(egui::Key::A),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        },
        egui::Event::Text("5".to_owned()),
    ]);
    user.frame(vec![egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: Some(egui::Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    user.settle();
    assert_eq!(
        rspice_app_state::state::parse_params_string(&user.component(instance).params).get("gain"),
        Some(&"5".to_owned())
    );

    (user, Device { view })
}

/// Step 8: Run plan, exactly as the toolbar's run control does, and the
/// result it publishes.
pub(crate) fn run_plan(user: &mut User, device: &Device) -> RunOutcome {
    run_plan_of_instance(user, device, None)
}

/// [`run_plan`] for an instance whose line names `card` rather than its module
/// and carries no value of its own.
pub(crate) fn run_plan_of_instance(
    user: &mut User,
    device: &Device,
    card: Option<&str>,
) -> RunOutcome {
    assert!(
        user.app
            .state
            .model
            .workspace
            .content
            .configuration_sets
            .configurations()
            .is_empty(),
        "no configuration is made by hand"
    );
    let runs_before = user.app.state.model.simulation.retained.runs.len();
    assert!(user.app.command_key_enabled(SimulateCommand::Run.key()));
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.frame(Vec::new());
    if let Some(report) = user.app.state.runs.preflight.report.as_ref() {
        assert!(
            report.blockers.is_empty(),
            "Run plan is blocked: {:#?}",
            report.blockers
        );
    }
    // Every deck preflight retained until the run took one.
    let mut retained = Vec::<(String, rspice_app_state::product::ContentDigest)>::new();
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        if let Some((deck, digest)) = user.app.simulation_controller.retained_run_deck()
            && retained.last().is_none_or(|(_, last)| *last != digest)
        {
            retained.push((deck.to_owned(), digest));
        }
        let state = &user.app.state;
        if state.model.simulation.retained.runs.len() > runs_before
            && !state.model.simulation.execution.has_active_execution()
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for the run");
        std::thread::sleep(Duration::from_millis(5));
        user.frame(Vec::new());
    }
    let run = user
        .app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .max_by_key(|run| run.id)
        .expect("the run is retained");
    let consumed = run
        .prepared_receipt()
        .map(rspice_results::run_receipt::PreparedRunReceipt::prepared_snapshot_digest)
        .expect("the run carries its receipt");
    assert_eq!(
        retained.len(),
        1,
        "Run plan prepares one deck: {:?}",
        retained
            .iter()
            .map(|(_, digest)| digest)
            .collect::<Vec<_>>()
    );
    let deck = retained
        .into_iter()
        .find(|(_, digest)| *digest == consumed)
        .map(|(deck, _)| deck)
        .expect("the run consumed the deck preflight retained");
    for analysis in &run.analyses {
        assert!(analysis.success, "{:?}", analysis.error_message);
    }
    let problems = user
        .app
        .state
        .model
        .log_buffer
        .entries()
        .filter(|entry| {
            matches!(
                entry.severity,
                rspice_app_state::diagnostics::LogSeverity::Error
                    | rspice_app_state::diagnostics::LogSeverity::Warning
            )
        })
        .map(|entry| entry.message.clone())
        .collect::<Vec<_>>();
    assert!(
        problems.is_empty(),
        "the flow raises no problem of its own: {problems:#?}"
    );

    // The module's instance, with the value the inspector set.
    let state = &user.app.state;
    let alias = rspice_design::hierarchy::project_veriloga_binding_for_view(
        state.model.workspace.content.project.id(),
        &state.model.workspace.content.project_sources,
        state.model.library_manager.catalog(),
        &device.view,
    )
    .expect("the view owns its bundle")
    .netlist_alias()
    .to_owned();
    let master = card.map_or(alias, str::to_owned);
    let line = deck
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|tokens| {
            tokens
                .iter()
                .any(|token| token.eq_ignore_ascii_case(&master))
                && tokens
                    .first()
                    .is_some_and(|name| name.to_ascii_uppercase().starts_with('X'))
        })
        .unwrap_or_else(|| panic!("the deck instantiates {master}:\n{deck}"));
    assert_eq!(
        line.len(),
        if card.is_some() { 6 } else { 7 },
        "name, four terminals, the master, gain unless a card sets it: {line:?}"
    );
    assert!(line[5].eq_ignore_ascii_case(&master), "{line:?}");
    if card.is_none() {
        assert!(line[6].eq_ignore_ascii_case("gain=5"), "{line:?}");
    }
    let out_node = line[3].to_owned();

    // A new project's first Run of a drawing with only a DC source runs an
    // operating point; a plan that runs a transient starts from that point,
    // its first sample, and a static circuit holds it.
    let name = format!("V({out_node})");
    let out_volts = match run
        .analyses
        .iter()
        .find_map(|analysis| analysis.dc_op.as_ref())
    {
        Some(op) => vec![
            op.node_voltages
                .iter()
                .find(|value| value.name.eq_ignore_ascii_case(&name))
                .unwrap_or_else(|| panic!("{name} in {:?}", op.node_voltages))
                .value,
        ],
        None => run
            .analyses
            .iter()
            .flat_map(|analysis| analysis.waveforms.iter())
            .find(|wave| wave.name.eq_ignore_ascii_case(&name))
            .unwrap_or_else(|| panic!("{name} is retained"))
            .y
            .samples(..)
            .collect::<Vec<f64>>(),
    };
    assert!(!out_volts.is_empty(), "{name} has samples");
    RunOutcome { deck, out_volts }
}

pub(crate) fn assert_five_volts(outcome: &RunOutcome) {
    assert!(
        outcome
            .out_volts
            .iter()
            .all(|volts| ((volts - 5.0) / 5.0).abs() <= 1e-9),
        "V(out) = {:?} V from:\n{}",
        &outcome.out_volts[..outcome.out_volts.len().min(8)],
        outcome.deck
    );
}
