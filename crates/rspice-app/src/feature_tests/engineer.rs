//! An engineer at the whole application: the pointer and the keyboard, one
//! frame per event, on a window large enough for a whole drawing. New
//! project, a cell's HDL view written and compiled, parts placed from the
//! shelf and set in the inspector, pins named by labels and grounds, the
//! plan's pages, Run, a measurement over the result, and the project saved
//! and reopened. The drawn exit projects are its first users.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use rspice_app_services::workbench::lifecycle::project_lifecycle::without_audit;
use rspice_app_state::simulation::plan::AnalysisDraft;
use rspice_app_state::state::{ComponentType, Point, SimulationRun};
use rspice_results::run::SimulationRunLifecycle;

use crate::feature_tests::replay::{Control, PRIMARY, Replay, controls, only};
use crate::workbench::RSpiceApp;

/// How long one run may take before it is taken to have hung: a corpus
/// transient in an unoptimized build.
pub(super) const RUN_LIMIT: Duration = Duration::from_secs(20 * 60);

/// A placed part's pins in terminal order, each under its port's name.
pub(super) type Pins = Vec<(String, Point)>;

/// The pin `name` of a placed part.
pub(super) fn pin(pins: &Pins, name: &str) -> Point {
    pins.iter()
        .find(|(pin, _)| pin.eq_ignore_ascii_case(name))
        .map(|(_, at)| *at)
        .unwrap_or_else(|| panic!("no pin {name} in {pins:?}"))
}

/// The application in a window large enough for the whole drawing, worked
/// with the pointer and the keyboard alone, one frame per event: a press
/// finds its control in the frame on show, as a reader's eye does, and only
/// renders another when that frame does not show it yet.
pub(super) struct Engineer {
    pub(super) replay: Replay,
    /// The controls the last frame published.
    shown: Vec<Control>,
    /// Where the last frame drew the schematic canvas.
    canvas: Option<egui::accesskit::Rect>,
}

/// A press or release of the primary button at `pos`.
fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// A key pressed and released with `modifiers`.
fn stroke(key: Key, modifiers: Modifiers) -> [egui::Event; 2] {
    [true, false].map(|pressed| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers,
    })
}

/// `text` as typed, each line break the Enter key.
fn typed(text: &str) -> Vec<egui::Event> {
    let mut events = Vec::new();
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            events.extend(stroke(Key::Enter, Modifiers::NONE));
        }
        if !line.is_empty() {
            events.push(egui::Event::Text(line.to_owned()));
        }
    }
    events
}

impl Engineer {
    /// File > New project, named `name`.
    pub(super) fn new_project(name: &str) -> Self {
        let mut engineer = Self {
            replay: Replay::new().sized(egui::vec2(2880.0, 1800.0)),
            shown: Vec::new(),
            canvas: None,
        };
        engineer.press("File", Role::MenuItem);
        engineer.press("New project\u{2026}", Role::MenuItem);
        // The dialog opens on the name it offers, selected: typing replaces it.
        engineer.type_text(name);
        engineer.key(Key::Enter, Modifiers::NONE);
        engineer
    }

    /// One frame carrying `events`; the controls it published. Held
    /// unsaved-changes answers go unaudited: the lifecycle's own tests
    /// audit them, and here each audit would capture the whole drawing
    /// again on every frame, half of what the drawing costs.
    pub(super) fn step(&mut self, events: Vec<egui::Event>) -> &[Control] {
        let tree = without_audit(|| self.replay.frame(events))
            .platform_output
            .accesskit_update
            .expect("a frame with AccessKit on publishes its tree");
        if let Some(bounds) = tree.nodes.iter().find_map(|(_, node)| {
            (node.role() == Role::Canvas)
                .then(|| node.bounds())
                .flatten()
        }) {
            self.canvas = Some(bounds);
        }
        self.shown = controls(&tree);
        &self.shown
    }

    /// The one control named `label` with `role` pressed and released at its
    /// centre, once two frames in a row have drawn it there: a popup's or a
    /// window's first frame lays it out unseen and takes no press.
    pub(super) fn press(&mut self, label: &str, role: Role) -> &[Control] {
        let shown = |controls: &[Control]| {
            let mut found = controls
                .iter()
                .filter(|control| control.label == label && control.role == role);
            match (found.next(), found.next()) {
                (Some(control), None) => Some(control.center),
                _ => None,
            }
        };
        let mut before = shown(&self.shown);
        let mut at = None;
        for _ in 0..4 {
            let now = shown(self.step(Vec::new()));
            if now.is_some() && now == before {
                at = now;
                break;
            }
            before = now;
        }
        let at = at.unwrap_or_else(|| only(&self.shown, label, role).center);
        self.step(vec![egui::Event::PointerMoved(at), button(at, true)]);
        self.step(vec![button(at, false)])
    }

    /// The menu of the first control named `label` a reader can click,
    /// opened with a right click at its centre once two frames in a row have
    /// drawn it there.
    pub(super) fn context_menu(&mut self, label: &str) -> &[Control] {
        let clickable = |control: &&Control| {
            control.label == label
                && matches!(
                    control.role,
                    Role::Button
                        | Role::TreeItem
                        | Role::Row
                        | Role::ListItem
                        | Role::ListBoxOption
                )
        };
        let mut before = self
            .shown
            .iter()
            .find(clickable)
            .map(|control| control.center);
        let mut at = None;
        for _ in 0..4 {
            let now = self
                .step(Vec::new())
                .iter()
                .find(clickable)
                .map(|control| control.center);
            if now.is_some() && now == before {
                at = now;
                break;
            }
            before = now;
        }
        let at = at.unwrap_or_else(|| panic!("no {label} to right-click"));
        let secondary = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.step(vec![egui::Event::PointerMoved(at), secondary(true)]);
        self.step(vec![secondary(false)])
    }

    /// The text one frame paints, a run of text a line: what a reader sees,
    /// including the cells no control names.
    pub(super) fn painted(&mut self) -> String {
        fn collect(shape: &egui::epaint::Shape, painted: &mut String) {
            match shape {
                egui::epaint::Shape::Text(text) => {
                    painted.push_str(&text.galley.job.text);
                    painted.push('\n');
                }
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, painted);
                    }
                }
                _ => {}
            }
        }
        let output = without_audit(|| self.replay.frame(Vec::new()));
        let mut painted = String::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut painted);
        }
        painted
    }

    pub(super) fn key(&mut self, key: Key, modifiers: Modifiers) -> &[Control] {
        self.step(stroke(key, modifiers).into())
    }

    /// Typed text in one frame, each line break the Enter key.
    pub(super) fn type_text(&mut self, text: &str) -> &[Control] {
        self.step(typed(text))
    }

    /// The focused field's text selected and replaced by `text` in one
    /// frame, as a typist does it, and committed with Enter when `enter`.
    pub(super) fn retype(&mut self, text: &str, enter: bool) -> &[Control] {
        let mut events: Vec<_> = stroke(Key::A, PRIMARY).into();
        events.extend(typed(text));
        if enter {
            events.extend(stroke(Key::Enter, Modifiers::NONE));
        }
        self.step(events)
    }

    /// The command `label` from the palette: its key, the search cleared
    /// and given `label`, the row of that name pressed, and the frames until
    /// the command has run: one takes the press, and in the next a field
    /// being typed in lets go before the command.
    pub(super) fn command(&mut self, label: &str) {
        self.key(Key::K, PRIMARY);
        self.press("Command search", Role::ComboBox);
        self.retype(label, false);
        let row = only(&self.shown, label, Role::ListBoxOption);
        assert!(
            !row.description.starts_with("Unavailable:"),
            "{label}: {}",
            row.description
        );
        self.press(label, Role::ListBoxOption);
        self.step(Vec::new());
        self.step(Vec::new());
    }

    /// The cell `cell` with its module `source` as its `view_type` view:
    /// New cell, the view written in the code editor, and Compile, which
    /// gives the cell the symbol its ports draw.
    pub(super) fn module(&mut self, cell: &str, view_type: &str, source: &str) {
        self.press("File", Role::MenuItem);
        self.press("New cell\u{2026}", Role::MenuItem);
        self.press("Cell name", Role::TextInput);
        self.type_text(cell);
        self.press("Schematic", Role::CheckBox);
        self.press("Create", Role::Button);
        self.press("File", Role::MenuItem);
        self.press("New cell view\u{2026}", Role::MenuItem);
        self.press("Type", Role::ComboBox);
        self.press(view_type, Role::ListBoxOption);
        self.press("Create", Role::Button);
        self.press("Verilog-A/AMS source editor", Role::MultilineTextInput);
        let mut events: Vec<_> = stroke(Key::A, PRIMARY).into();
        events.push(egui::Event::Paste(source.to_owned()));
        self.step(events);
        self.press("Compile Verilog-A/AMS (F7)", Role::Button);
        let compiled = format!("Compiled {cell}:");
        let started = Instant::now();
        loop {
            let shown = self.step(Vec::new());
            if shown
                .iter()
                .any(|control| control.role == Role::Status && control.label.starts_with(&compiled))
            {
                break;
            }
            let status: Vec<_> = shown
                .iter()
                .filter(|control| control.role == Role::Status)
                .map(|control| control.label.as_str())
                .collect();
            assert!(
                started.elapsed() < Duration::from_secs(120),
                "{cell} did not compile: {status:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The tab of the top cell's schematic, from the Schematic workspace
    /// when the workspace on show has no document tabs.
    pub(super) fn top_sheet(&mut self) {
        self.cell_sheet("top");
    }

    /// Switch to the cell's schematic tab, even when its symbol is also open.
    pub(super) fn cell_sheet(&mut self, cell: &str) {
        let tab = format!("{cell} \u{b7} Schematic");
        if !self
            .step(Vec::new())
            .iter()
            .any(|control| control.role == Role::Tab && control.label == tab)
        {
            self.press("Schematic", Role::Button);
        }
        self.press(&tab, Role::Tab);
    }

    /// Where the schematic point `at` is on the screen. The drawings were
    /// laid out at 100 % with the canvas corner on the schematic's origin,
    /// and some run past the A4 sheet a schematic opens framed on, so the
    /// engineer holds the camera there, with no fit pending to move it.
    pub(super) fn screen(&mut self, at: Point) -> egui::Pos2 {
        let bounds = match self.canvas {
            Some(bounds) => bounds,
            None => {
                self.step(Vec::new());
                self.canvas.expect("the schematic canvas")
            }
        };
        let editor = &mut self.replay.app.state.model.schematic.session.editor;
        (editor.needs_fit, editor.needs_drawing_sheet_fit) = (false, false);
        (editor.zoom, editor.pan) = (1.0, (0.0, 0.0));
        let x = bounds.x0 + f64::from(at.x);
        let y = bounds.y0 + f64::from(at.y);
        assert!(
            x < bounds.x1 && y < bounds.y1,
            "{at:?} is off the canvas {bounds:?}"
        );
        egui::pos2(x as f32, y as f32)
    }

    /// A press and release on the canvas at `at`, the pointer brought there
    /// first: the canvas places and picks where the pointer hovered.
    pub(super) fn tap(&mut self, at: Point) -> &[Control] {
        let pos = self.screen(at);
        self.step(vec![egui::Event::PointerMoved(pos)]);
        self.step(vec![button(pos, true)]);
        self.step(vec![button(pos, false)])
    }

    pub(super) fn escape(&mut self) {
        self.key(Key::Escape, Modifiers::NONE);
    }

    /// The inspector field `label` given `text`.
    pub(super) fn field(&mut self, label: &str, text: &str) {
        self.press(label, Role::TextInput);
        let shown = self.retype(text, true).to_vec();
        // A refused entry is kept, outlined, in its field and never reaches
        // the design: say what refused it rather than draw on without it.
        let inline_edit = &self.replay.app.state.workbench.inline_edit;
        assert!(
            !inline_edit.is_open(),
            "{label} = {text} was not applied: {} {:?}",
            shown
                .iter()
                .find(|control| control.label == label)
                .map_or("", |control| control.description.as_str()),
            inline_edit
                .refused()
                .iter()
                .map(|refused| (&refused.buffer, &refused.error))
                .collect::<Vec<_>>()
        );
    }

    /// The shelf's `row`, found by `query`, placed with its origin at `at`,
    /// then selected and its inspector `fields` set. Its pins.
    pub(super) fn place(
        &mut self,
        query: &str,
        row: &str,
        at: (i32, i32),
        fields: &[(&str, &str)],
    ) -> Pins {
        let origin = Point::new(at.0, at.1);
        self.command("Place instance");
        self.press("Place component or cell\u{2026}", Role::TextInput);
        self.retype(query, false);
        self.press(row, Role::Button);
        self.tap(origin);
        self.escape();
        self.escape();
        let placed = self.last_part();
        assert_eq!(placed.pos, origin, "{row} lands where it was put down");
        self.tap(origin);
        for (label, text) in fields {
            self.field(label, text);
        }
        self.escape();
        self.pins_of(&self.last_part())
    }

    /// The fields in the inspector's fold `group` of the part at `at` set:
    /// the part selected again, its fold opened if it is shut (a fold is a
    /// heading, and a shut one is spoken as its title and how many fields it
    /// holds), and each field given its text.
    pub(super) fn set_in_group(&mut self, at: (i32, i32), group: &str, fields: &[(&str, &str)]) {
        self.tap(Point::new(at.0, at.1));
        let shut = format!("{group}, ");
        let label = self
            .step(Vec::new())
            .iter()
            .find(|control| control.role == Role::Heading && control.label.starts_with(&shut))
            .map(|control| control.label.clone());
        if let Some(label) = label {
            self.press(&label, Role::Heading);
        }
        for (label, text) in fields {
            self.field(label, text);
        }
        self.escape();
    }

    pub(super) fn last_part(&self) -> rspice_app_state::state::Component {
        self.replay
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .last()
            .cloned()
            .expect("a placed part")
    }

    /// The pins of `component` where the sheet draws them, a numbered pin
    /// named by the binding's terminal order.
    pub(super) fn pins_of(&self, component: &rspice_app_state::state::Component) -> Pins {
        let model = &self.replay.app.state.model;
        let resolver = rspice_design::symbol_resolver::SymbolResolver::new(
            model.library_manager.catalog(),
            &model.workspace.content.schematic_buffers,
        );
        let order = component
            .library_cell
            .as_ref()
            .map(|binding| binding.terminal_order.clone())
            .unwrap_or_default();
        rspice_design::connectivity::terminal_positions(component, &|binding| {
            resolver.resolve_binding(binding)
        })
        .into_iter()
        .enumerate()
        .map(|(index, (pin, at))| {
            let port =
                if order.is_empty() || order.iter().any(|port| port.eq_ignore_ascii_case(&pin)) {
                    pin
                } else {
                    order.get(index).cloned().unwrap_or(pin)
                };
            (port, at)
        })
        .collect()
    }

    /// A net label `net` on the pin at `at`.
    pub(super) fn label(&mut self, at: Point, net: &str) {
        self.command("Place net label");
        self.tap(at);
        // The label takes its name on the frame after the typing.
        self.type_text(net);
        self.key(Key::Enter, Modifiers::NONE);
        // The field in use has the first Escape, the tool the next.
        for _ in 0..2 {
            self.escape();
            self.step(Vec::new());
            self.step(Vec::new());
        }
        let labels = &self.replay.app.state.model.schematic.document().net_labels;
        assert!(
            labels
                .iter()
                .any(|label| label.pos == at && label.name == net),
            "{net} is not on {at:?}"
        );
    }

    /// A ground symbol on the pin at `at`, hanging below it.
    pub(super) fn ground(&mut self, at: Point) {
        self.command("Place ground");
        self.tap(at);
        self.escape();
        let ground = self.last_part();
        assert_eq!(ground.kind, ComponentType::Ground);
        let pins = self.pins_of(&ground);
        assert_eq!(
            pins.first().map(|(_, pin)| *pin),
            Some(at),
            "ground on {at:?}"
        );
    }

    /// Each pin given its net: `0` is a ground symbol, an empty net leaves
    /// the pin alone, any other a label.
    pub(super) fn connect(&mut self, pins: &Pins, nets: &[&str]) {
        assert_eq!(pins.len(), nets.len(), "a net for every pin of {pins:?}");
        for ((_, at), net) in pins.iter().zip(nets) {
            match *net {
                "" => {}
                "0" => self.ground(*at),
                net => self.label(*at, net),
            }
        }
    }

    /// The plan's page `page`: Simulate > Setup > `page`.
    pub(super) fn setup_page(&mut self, page: &str) {
        self.press("Simulate", Role::MenuItem);
        self.press("Setup", Role::MenuItem);
        self.press(page, Role::MenuItem);
    }

    /// Every node voltage and source current saved, from the Save panel on
    /// the plan's Outputs page, whose button names what is saved now.
    pub(super) fn save_all_signals(&mut self) {
        self.setup_page("Outputs");
        self.open_save_menu();
        self.press("All signals", Role::RadioButton);
        self.escape();
    }

    /// The Save panel on the plan's Outputs page opened from its button,
    /// whose label says what is saved now; the page is open.
    pub(super) fn open_save_menu(&mut self) {
        let saved = self
            .step(Vec::new())
            .iter()
            .find(|control| control.role == Role::Button && control.label.starts_with("Save:"))
            .map(|control| control.label.clone())
            .expect("the Outputs page's bar holds the Save button");
        self.press(&saved, Role::Button);
    }

    /// A new cell `cell` with a schematic, from File > New cell…, its sheet
    /// open.
    pub(super) fn schematic_cell(&mut self, cell: &str) {
        self.press("File", Role::MenuItem);
        self.press("New cell\u{2026}", Role::MenuItem);
        self.press("Cell name", Role::TextInput);
        self.type_text(cell);
        self.press("Create", Role::Button);
        self.cell_sheet(cell);
    }

    /// Pins `names` (space-separated) on the open sheet from the Create pins
    /// form, of direction `direction` and analog, each put down at its
    /// point in `at`. A pin names the net it stands for.
    pub(super) fn pins(&mut self, names: &str, direction: &str, at: &[(i32, i32)]) {
        self.command("Create pins");
        // The form offers the next free name after the last pin's.
        self.press("Names", Role::TextInput);
        self.retype(names, false);
        self.press(direction, Role::RadioButton);
        self.press("Analog", Role::RadioButton);
        self.press("Place", Role::Button);
        for point in at {
            self.tap(Point::new(point.0, point.1));
        }
        self.escape();
        self.escape();
        let placed: Vec<_> = self
            .replay
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .filter(|part| part.kind == ComponentType::Port)
            .map(|part| part.value.clone())
            .collect();
        for name in names.split_whitespace() {
            assert!(
                placed.iter().any(|pin| pin == name),
                "pin {name} is placed: {placed:?}"
            );
        }
    }

    /// The symbol of the cell `cell` made from its open schematic.
    pub(super) fn symbol_from_schematic(&mut self, cell: &str) {
        self.command("Create symbol from schematic");
        let opened = format!("/{cell}/symbol.");
        let shown = self.step(Vec::new());
        assert!(
            shown
                .iter()
                .any(|control| control.role == Role::Status && control.label.ends_with(&opened)),
            "the symbol of {cell} opens"
        );
    }

    /// A measurement the plan defines with a `.MEAS` card of its own, as an
    /// imported schematic's `.meas` directive brings one: tracked, named
    /// `name`, measured by `card` when the plan runs. No view writes a card.
    pub(super) fn plan_measurement(&mut self, name: &str, card: &str) {
        use rspice_results::specification::{SpecEntry, SpecPointScope, SpecificationDefinition};

        let model = &mut self.replay.app.state.model;
        let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
        let mut definition = SpecificationDefinition::new_from_projection(&SpecEntry {
            measurement: name.to_owned(),
            expression: card.to_owned(),
            min: None,
            max: None,
            unit: String::new(),
            scope: SpecPointScope::AllPoints,
        });
        definition.define_measurement = true;
        definition
            .validate()
            .unwrap_or_else(|error| panic!("{card} is a card the plan can run: {error}"));
        let mut definitions = model
            .workspace
            .content
            .plan_data(plan)
            .map(|data| data.specification_definitions.clone())
            .unwrap_or_default();
        definitions.push(definition);
        model
            .workspace
            .content
            .replace_active_specification_definitions(plan, definitions);
    }

    /// The design variable `name` given `value` on Variables: Add
    /// variable, its name and Enter, its value and Enter. The new row's name
    /// opens a frame after the press, and its value a frame after the Enter.
    pub(super) fn variable(&mut self, name: &str, value: &str) {
        self.setup_page("Variables");
        self.press("Add variable", Role::Button);
        self.step(Vec::new());
        self.type_text(name);
        self.key(Key::Enter, Modifiers::NONE);
        self.step(Vec::new());
        self.type_text(value);
        self.key(Key::Enter, Modifiers::NONE);
        let model = &self.replay.app.state.model;
        let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
        let created = model.workspace.content.plan_data(plan).is_some_and(|data| {
            data.design_variables
                .iter()
                .any(|variable| variable.name == name && variable.expression == value)
        });
        assert!(created, "{name} = {value} is a design variable");
    }

    /// The run's own connect rules on the Connect rules page: run_rules
    /// selected, which starts from the shipped default set, and each of
    /// `module`'s `cells` typed into its column.
    pub(super) fn run_connect_rules(&mut self, module: &str, cells: &[(&str, &str)]) {
        self.setup_page("Connect rules");
        self.press("Rule set choices", Role::Button);
        self.press("run_rules", Role::ListBoxOption);
        for (column, text) in cells {
            self.table_cell(("module", module), column, text);
        }
    }

    /// `text` typed in the cell under `column` of the kit table's row whose
    /// `head` column holds `row`.
    pub(super) fn table_cell(&mut self, (head, row): (&str, &str), column: &str, text: &str) {
        self.open_table_cell((head, row), column);
        self.field(&format!("{row} {column}"), text);
    }

    /// A press on the cell under `column` in a kit table, on the row whose
    /// `head` column holds `row`: a closed cell is announced "Edit <column>:
    /// <value>" on its row's line, and the press opens it into the field
    /// named "<row> <column>". A table in a dialog just opened stands a few
    /// frames later, so the row is waited for until two frames in a row have
    /// drawn it in one place.
    fn open_table_cell(&mut self, (head, row): (&str, &str), column: &str) {
        let lead = format!("{head}: {row},");
        let mut before = None;
        let row_y = (0..6)
            .find_map(|_| {
                let now = self
                    .step(Vec::new())
                    .iter()
                    .find(|control| control.label.to_lowercase().starts_with(&lead))
                    .map(|control| control.center.y);
                let settled = now.filter(|_| now == before);
                before = now;
                settled
            })
            .unwrap_or_else(|| panic!("a row announced {lead:?}"));
        let head = format!("Edit {column}:");
        let cells: Vec<egui::Pos2> = self
            .shown
            .iter()
            .filter(|control| {
                control.label.starts_with(&head) && (control.center.y - row_y).abs() < 8.0
            })
            .map(|control| control.center)
            .collect();
        assert_eq!(cells.len(), 1, "one {column} cell in the {row} row");
        let at = cells[0];
        self.step(vec![egui::Event::PointerMoved(at), button(at, true)]);
        self.step(vec![button(at, false)]);
    }

    /// Simulate > Setup > Models > Add file…, the picker answered with
    /// `file` and the sheet with Add as it stands. The library the file
    /// became, once the project lists it, or what the sheet says instead.
    pub(super) fn add_model_file(&mut self, file: &Path) -> Result<String, String> {
        self.add_model_files(&[file.to_owned()])
            .map(|mut names| names.remove(0))
    }

    /// Simulate > Setup > Models > Add file…, which is Add model file…:
    /// the picker answered with every one of `files` at once, and the sheet
    /// that lists them with Add as it stands. The libraries they became, in
    /// the order the project lists them, or what the sheet says of the first
    /// file it cannot add instead.
    pub(super) fn add_model_files(&mut self, files: &[PathBuf]) -> Result<Vec<String>, String> {
        use rspice_app_services::io::file_exchange::{
            ScriptedChoice, script_next_choice, take_pickers_opened,
        };
        self.setup_page("Models");
        let listed = |engineer: &Self| {
            engineer
                .replay
                .app
                .state
                .model
                .model_library_manager
                .lookup_order()
                .into_iter()
                .map(|library| library.name.clone())
                .collect::<Vec<_>>()
        };
        let before = listed(self);
        take_pickers_opened();
        script_next_choice(match files {
            [file] => ScriptedChoice::Chose(file.clone()),
            files => ScriptedChoice::ChoseSeveral(files.to_vec()),
        });
        self.press("Add file\u{2026}", Role::Button);
        let started = Instant::now();
        while !self.replay.app.state.models.model_files.is_read() {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "{files:?} were never listed on the sheet"
            );
            self.step(Vec::new());
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            take_pickers_opened(),
            ["Model file"],
            "Add file\u{2026} asks for model files"
        );
        // The row of a file the sheet cannot add says so, and why: a row
        // that is no tick is read as text, its words its value.
        let refused = self
            .step(Vec::new())
            .iter()
            .filter_map(|control| {
                let (name, why) = control
                    .value
                    .strip_prefix("Warning: ")?
                    .split_once(", Not added. ")?;
                Some(format!("{name} was not added. {why}"))
            })
            .collect::<Vec<_>>();
        let add = self
            .shown
            .iter()
            .find(|control| {
                control.role == Role::Button
                    && (control.label == "Add file"
                        || (control.label.starts_with("Add ") && control.label.ends_with(" files")))
            })
            .map(|control| control.label.clone())
            .expect("the sheet offers Add");
        if refused.len() == files.len() {
            self.press("Cancel", Role::Button);
            return Err(refused[0].clone());
        }
        self.press(&add, Role::Button);
        let started = Instant::now();
        loop {
            self.step(Vec::new());
            let after = listed(self);
            if after.len() >= before.len() + files.len() - refused.len() {
                return match refused.first() {
                    Some(refused) => Err(refused.clone()),
                    None => Ok(after[before.len()..].to_vec()),
                };
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "{files:?} were not added: {after:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The section the test reads of the one file the project lists, now
    /// `from` alone, made `section` alone from its row's Section cell on
    /// Models: `section` ticked, then `from` unticked, and the menu shut.
    pub(super) fn model_section(&mut self, from: &str, section: &str) {
        self.press(&format!("Edit Section: {from}"), Role::Button);
        if !from.eq_ignore_ascii_case(section) {
            self.press(section, Role::CheckBox);
            self.press(from, Role::CheckBox);
        }
        self.escape();
    }

    /// The plan's transient: Simulate > Setup > Analyses, its stop and
    /// step.
    pub(super) fn transient(&mut self, step: &str, stop: &str) {
        self.setup_page("Analyses");
        self.field("Stop time", stop);
        self.field("Step time", step);
        let plan = self
            .replay
            .app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the plan resolves");
        let transient = plan
            .instances()
            .iter()
            .find_map(|instance| match instance.draft() {
                AnalysisDraft::Transient(setup) => Some((setup.step.clone(), setup.stop.clone())),
                _ => None,
            })
            .expect("the plan holds a transient");
        assert_eq!(
            transient,
            (step.to_owned(), stop.to_owned()),
            "the transient as typed"
        );
    }

    /// The transient started from the circuit's initial conditions rather
    /// than its operating point: Use initial conditions on Analyses.
    pub(super) fn initial_conditions(&mut self) {
        self.setup_page("Analyses");
        self.press("Use initial conditions", Role::CheckBox);
        let plan = self
            .replay
            .app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the plan resolves");
        let uic = plan.instances().iter().any(
            |instance| matches!(instance.draft(), AnalysisDraft::Transient(setup) if setup.uic),
        );
        assert!(uic, "the transient starts from its initial conditions");
    }

    /// Run, and the new run once it has ended.
    pub(super) fn run(&mut self) -> SimulationRun {
        self.run_with(|_| ())
    }

    /// Run, do `meanwhile` to the app once the run is going, and the new run
    /// once it has ended.
    pub(super) fn run_with(&mut self, meanwhile: impl FnOnce(&mut RSpiceApp)) -> SimulationRun {
        let earlier = self
            .replay
            .app
            .state
            .model
            .simulation
            .retained
            .runs
            .first()
            .map(|run| run.run_id);
        self.key(Key::F5, Modifiers::NONE);
        let started = Instant::now();
        let mut meanwhile = Some(meanwhile);
        loop {
            self.step(Vec::new());
            let runs = &self.replay.app.state.model.simulation.retained.runs;
            let new = runs.first().filter(|run| Some(run.run_id) != earlier);
            let going = new.is_some_and(|run| {
                matches!(
                    run.lifecycle,
                    SimulationRunLifecycle::Preparing | SimulationRunLifecycle::Running
                )
            });
            if going && let Some(meanwhile) = meanwhile.take() {
                meanwhile(&mut self.replay.app);
                continue;
            }
            if let Some(run) = new
                && !going
            {
                assert_eq!(
                    run.lifecycle,
                    SimulationRunLifecycle::Completed,
                    "{}",
                    format!("{:?}", run.log)
                        .chars()
                        .take(3000)
                        .collect::<String>()
                );
                return run.clone();
            }
            // A run Check refused never starts: say why now rather than wait
            // out the limit for a run that is not coming.
            let preflight = &self.replay.app.state.runs.preflight;
            if preflight.checking.is_none()
                && let Some(report) = &preflight.report
            {
                assert!(
                    report.blockers.is_empty(),
                    "Run was refused: {:?}; design checks: {:?}",
                    report
                        .blockers
                        .iter()
                        .map(|blocker| format!("{}: {}", blocker.check, blocker.observed))
                        .collect::<Vec<_>>(),
                    self.replay
                        .app
                        .state
                        .model
                        .design_checks
                        .drc_results
                        .as_ref()
                        .map(|result| result
                            .errors()
                            .iter()
                            .map(|violation| violation.message.clone())
                            .collect::<Vec<_>>())
                );
            }
            assert!(started.elapsed() < RUN_LIMIT, "the run did not end");
            // The run is the simulator's: a frame only looks in on it.
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Add measurement over the result on show: the command, `expression`
    /// typed into its field, and Add to outputs, which adds it to the test
    /// that made the run. The value the project reads of it.
    pub(super) fn measure(&mut self, expression: &str) -> f64 {
        self.command("Add measurement");
        self.press("Expression", Role::TextInput);
        self.type_text(expression);
        let shown = self.press("Add to outputs", Role::Button).to_vec();
        // The test takes it after the frame, and reads it from the run on
        // the next.
        self.step(Vec::new());
        // A form that stays open says why under its field, or in the status
        // line.
        assert!(
            self.replay
                .app
                .state
                .results
                .result_document_dialog
                .is_none(),
            "Add did not keep {expression}: {:?} {:?}",
            self.replay
                .app
                .state
                .workbench
                .prompt
                .as_ref()
                .map(|prompt| &prompt.text),
            shown
                .iter()
                .skip_while(|control| control.role != Role::Dialog)
                .filter(|control| !control.label.is_empty())
                .map(|control| format!("{:?} {} {}", control.role, control.label, control.value))
                .collect::<Vec<_>>()
        );
        kept(&self.replay.app, expression)
    }

    /// The project saved, and reopened by a fresh application.
    pub(super) fn reopened(&mut self) -> RSpiceApp {
        let path = std::env::temp_dir().join(format!(
            "rspice-drawn-{}-{}.rspiceproj",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        assert!(
            self.replay.app.state.save_project_to_path(&path),
            "the project saves"
        );
        let mut reopened = RSpiceApp::test_instance();
        let loaded = reopened.state.load_project_from_path(&path);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
        let mut lock = path.as_os_str().to_os_string();
        lock.push(".rspice.lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
        assert!(loaded, "the project reopens");
        // What its first frame reads: the outputs the test gained after the
        // shown run, read from that run.
        let model = &mut reopened.state.model;
        model
            .simulation
            .refresh_verification(&model.sim_setup, &model.workspace.content);
        reopened
    }
}

/// A file of its own under the system's scratch directory, removed with its
/// directory when dropped: a model file an engineer has on disk.
pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new(name: &str, text: &str) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "rspice-engineer-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&directory).expect("a scratch directory");
        let file = directory.join(name);
        std::fs::write(&file, text).expect("the file is written");
        Self(file)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(directory) = self.0.parent() {
            let _ = std::fs::remove_dir_all(directory);
        }
    }
}

/// What the open test's output `expression` reads on the run shown, else on
/// the first run that kept a value of it: one number, or why there is none.
pub(super) fn output_value(app: &RSpiceApp, expression: &str) -> Option<Result<f64, String>> {
    use rspice_app_state::state::SavedOutputMaterializationStatus as Status;
    let model = &app.state.model;
    let plan = model.sim_setup.stable_analysis_plan().ok()?.id();
    let output = model
        .workspace
        .content
        .plan_data(plan)?
        .saved_outputs
        .iter()
        .find(|output| output.source_expression == expression)?;
    let simulation = &model.simulation;
    let mut why = None;
    for run in simulation
        .active_run()
        .into_iter()
        .chain(simulation.retained.runs.iter())
    {
        for (_, receipt) in simulation.output_receipts(run, output.id) {
            match &receipt.status {
                Status::Evaluated { value } => return Some(Ok(value.value())),
                Status::Unavailable { reason } => why = why.or_else(|| Some(reason.clone())),
                _ => {}
            }
        }
    }
    Some(Err(why.unwrap_or_else(|| "no run read it".to_owned())))
}

/// What the project's measurement `expression` reads: the open test's
/// output, else the measurement a view keeps, on the run shown, else on the
/// first run that reads it. The project keeps the definition, never a value.
pub(super) fn kept(app: &RSpiceApp, expression: &str) -> f64 {
    use rspice_app_results::workbench::documents::result_document::document_edit::measurement_reading::read_kept;
    if let Some(value) = output_value(app, expression) {
        return value.unwrap_or_else(|why| panic!("{expression} reads no value: {why}"));
    }
    let simulation = &app.state.model.simulation;
    app.state
        .model
        .workspace
        .content
        .visualization_documents
        .iter()
        .flat_map(|document| {
            document
                .measurements()
                .iter()
                .map(move |measurement| (document, measurement))
        })
        .filter(|(_, measurement)| measurement.expression.as_deref() == Some(expression))
        .find_map(|(document, measurement)| {
            simulation
                .active_run()
                .into_iter()
                .chain(simulation.retained.runs.iter())
                .find_map(|run| {
                    read_kept(app.state.results_reads(), document, measurement, run).ok()
                })
        })
        .map(|read| read.value)
        .unwrap_or_else(|| panic!("{expression} is kept and reads"))
}
