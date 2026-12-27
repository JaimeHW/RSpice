//! The inspector over several selected instances, drawn through a whole
//! application: the instances as a table, then the properties they share,
//! edited for every one of them as one step of the design's history.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::inspector;
use rspice_app_state::state::{Component, ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_ui_kit::raster::HeadlessContext as _;
use std::collections::HashMap;

/// The inspector at the dock's width over a selection, driven by pointer and
/// keyboard events.
struct Panel {
    ctx: egui::Context,
    app: RSpiceApp,
    controls: HashMap<String, egui::Rect>,
    painted: Vec<(String, egui::Rect)>,
}

impl Panel {
    /// Parts of `kinds`, with `values`, placed and all selected.
    fn selecting(parts: &[(ComponentType, &str)]) -> (Self, Vec<u64>) {
        Self::selecting_drawn(
            &parts
                .iter()
                .map(|(kind, value)| (*kind, None, *value))
                .collect::<Vec<_>>(),
        )
    }

    /// Parts of `kinds`, each drawn with its skin and given its value,
    /// placed and all selected.
    fn selecting_drawn(parts: &[(ComponentType, Option<&str>, &str)]) -> (Self, Vec<u64>) {
        let mut app = RSpiceApp::test_instance();
        app.state.workbench.activate(Workspace::Design);
        let ids = parts
            .iter()
            .enumerate()
            .map(|(index, (kind, skin, value))| {
                let id = app
                    .state
                    .model
                    .schematic
                    .add_component(*kind, Point::new(200 * index as i32, 0));
                let component = app
                    .state
                    .model
                    .schematic
                    .document_mut_for_test()
                    .components
                    .iter_mut()
                    .find(|component| component.id == id)
                    .expect("the placed part");
                (*value).clone_into(&mut component.value);
                component.symbol_variant = skin.map(str::to_owned);
                id
            })
            .collect::<Vec<_>>();
        app.state.model.schematic.clear_undo_history();
        for id in &ids {
            app.state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_component(*id);
        }
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut panel = Self {
            ctx,
            app,
            controls: HashMap::new(),
            painted: Vec::new(),
        };
        // The first pass only measures.
        panel.pass(Vec::new());
        panel.pass(Vec::new());
        (panel, ids)
    }

    fn pass(&mut self, events: Vec<egui::Event>) {
        let app = &mut self.app;
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360.0, 4_000.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        inspector::prepare(&mut app.design_cx());
                        rspice_ui_kit::panels::panel_body(ui, |ui| {
                            inspector::show(ui, &mut app.design_cx());
                        });
                    });
            },
        );
        self.painted = painted_texts(&output);
        if let Some(update) = output.platform_output.accesskit_update {
            for (_, node) in update.nodes {
                if let (Some(label), Some(bounds)) = (node.label(), node.bounds()) {
                    self.controls.insert(
                        label.to_owned(),
                        egui::Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        ),
                    );
                }
            }
        }
    }

    /// The control whose accessible name starts with `label`: a captioned
    /// field is named with its unit after it.
    fn control(&self, label: &str) -> egui::Rect {
        self.controls
            .iter()
            .filter(|(name, _)| name.starts_with(label))
            .min_by_key(|(name, _)| name.len())
            .map(|(_, rect)| *rect)
            .unwrap_or_else(|| panic!("no control named {label}: {:?}", self.controls.keys()))
    }

    fn click(&mut self, label: &str) {
        let pos = self.control(label).center();
        self.pass(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        self.pass(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        self.pass(Vec::new());
    }

    /// Type `text` over the focused field's text.
    fn type_over(&mut self, text: &str) {
        self.pass(vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: Some(egui::Key::A),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
            egui::Event::Text(text.to_owned()),
        ]);
    }

    /// Type `text` over the focused field's text and press Enter.
    fn enter(&mut self, text: &str) {
        self.type_over(text);
        self.pass(vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        self.pass(Vec::new());
    }

    fn texts(&self) -> Vec<&str> {
        self.painted.iter().map(|(text, _)| text.as_str()).collect()
    }

    fn value(&self, id: u64) -> String {
        self.app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component: &&Component| component.id == id)
            .map(|component| component.value.clone())
            .expect("the part")
    }
}

/// Every run of text a frame painted, and where.
fn painted_texts(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
    fn walk(shape: &egui::epaint::Shape, into: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::epaint::Shape::Text(text) => into.push((
                text.galley.text().to_owned(),
                egui::Rect::from_min_size(text.pos, text.galley.size()),
            )),
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    walk(shape, into);
                }
            }
            _ => {}
        }
    }
    let mut painted = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut painted);
    }
    painted
}

/// Two resistors list as instances, each by its name, kind and value, and
/// share the whole resistor form; their resistances differ, so that field
/// reads Mixed.
#[test]
fn two_resistors_share_their_form_and_a_differing_value_reads_mixed() {
    let (panel, _) = Panel::selecting(&[
        (ComponentType::Resistor, "1k"),
        (ComponentType::Resistor, "2k"),
    ]);
    let texts = panel.texts();
    for expected in [
        "2 selected",
        "Instance",
        "Kind",
        "Value",
        "Resistor",
        "Resistance",
        "Mixed",
    ] {
        assert!(texts.contains(&expected), "{expected:?}: {texts:?}");
    }
    assert!(
        !texts.contains(&"Name"),
        "a name cannot be given to two parts at once: {texts:?}"
    );
}

/// What is typed into a shared field goes to every selected part, and one
/// undo takes it back from all of them.
#[test]
fn a_shared_edit_applies_to_every_part_as_one_undo_step() {
    let (mut panel, ids) = Panel::selecting(&[
        (ComponentType::Resistor, "1k"),
        (ComponentType::Resistor, "2k"),
    ]);
    panel.click("Resistance");
    panel.enter("4.7k");
    for id in &ids {
        assert_eq!(panel.value(*id), "4.7k");
    }
    assert!(panel.app.state.model.schematic.undo());
    assert_eq!(panel.value(ids[0]), "1k");
    assert_eq!(panel.value(ids[1]), "2k");
    assert!(
        !panel.app.state.model.schematic.can_undo(),
        "the edit was one step"
    );
}

/// A resistor and a capacitor share no value: the form offers only what
/// both have, and neither part's own value.
#[test]
fn a_mixed_kind_selection_offers_only_what_its_parts_share() {
    let (panel, _) = Panel::selecting(&[
        (ComponentType::Resistor, "1k"),
        (ComponentType::Capacitor, "1n"),
    ]);
    let texts = panel.texts();
    assert!(texts.contains(&"Multiplier"), "{texts:?}");
    for own in ["Resistance", "Capacitance"] {
        assert!(!texts.contains(&own), "{own} is not shared: {texts:?}");
    }
}

/// A press on an instance's row narrows the selection to that instance.
#[test]
fn a_press_on_an_instance_narrows_the_selection_to_it() {
    let (mut panel, ids) = Panel::selecting(&[
        (ComponentType::Resistor, "1k"),
        (ComponentType::Resistor, "2k"),
    ]);
    let name = panel
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == ids[1])
        .map(|component| component.name.clone())
        .expect("the second part");
    let at = panel
        .painted
        .iter()
        .find(|(text, _)| *text == name)
        .map(|(_, rect)| rect.center())
        .expect("its row");
    panel.controls.insert(
        "row".to_owned(),
        egui::Rect::from_center_size(at, egui::vec2(2.0, 2.0)),
    );
    panel.click("row");
    let selection = &panel.app.state.model.schematic.session.editor.selection;
    assert_eq!(selection.count(), 1);
    assert!(selection.has_component(ids[1]));
}

/// Text typed into a shared field and never entered goes to the parts it was
/// typed for: when other parts are selected, and before a command reads them.
#[test]
fn a_typed_shared_value_goes_to_the_parts_it_was_typed_for() {
    let (mut panel, ids) = Panel::selecting(&[
        (ComponentType::Resistor, "1k"),
        (ComponentType::Resistor, "2k"),
        (ComponentType::Resistor, "3k"),
    ]);
    let narrow = |panel: &mut Panel| {
        let selection = &mut panel.app.state.model.schematic.session.editor.selection;
        selection.clear();
        selection.select_component(ids[0]);
        selection.select_component(ids[1]);
        panel.pass(Vec::new());
        panel.pass(Vec::new());
    };
    panel.click("Resistance");
    panel.type_over("9k");
    assert_eq!(panel.value(ids[0]), "1k", "nothing is written while typing");
    narrow(&mut panel);
    for id in &ids {
        assert_eq!(panel.value(*id), "9k");
    }
    assert!(panel.app.state.model.schematic.undo());
    assert_eq!(panel.value(ids[2]), "3k", "one step took all of them back");

    narrow(&mut panel);
    panel.click("Resistance");
    panel.type_over("7k");
    assert!(panel.app.state.commit_pending_inspector_edit());
    for (id, value) in ids.iter().zip(["7k", "7k", "3k"]) {
        assert_eq!(panel.value(*id), value);
    }
}

/// A shared value the parts refuse stays in its field with the reason. It
/// holds a command back, which names the field, and other parts cannot be
/// selected over it until it is put right or given up.
#[test]
fn a_refused_shared_value_stays_with_its_parts() {
    let (mut panel, ids) = Panel::selecting(&[
        (ComponentType::Resistor, "1k"),
        (ComponentType::Resistor, "2k"),
    ]);
    panel.click("Resistance");
    panel.enter("not a value");
    for _ in 0..2 {
        panel.app.state.workbench.prompt = None;
        assert!(!panel.app.state.commit_pending_inspector_edit());
        let said = &panel.app.state.workbench.prompt.as_ref().unwrap().text;
        assert!(said.contains("Resistance of 2 parts"), "{said}");
    }

    let selection = &mut panel.app.state.model.schematic.session.editor.selection;
    selection.select_only_component(ids[0]);
    panel.pass(Vec::new());
    panel.pass(Vec::new());
    let selection = &panel.app.state.model.schematic.session.editor.selection;
    assert!(selection.has_component(ids[1]), "both parts are selected");
    assert!(panel.texts().contains(&"not a value"));
    assert_eq!(
        (panel.value(ids[0]), panel.value(ids[1])),
        ("1k".to_owned(), "2k".to_owned())
    );

    panel.app.state.workbench.inline_edit.discard_all();
    assert!(panel.app.state.commit_pending_inspector_edit());
}

/// Twelve zener diodes with no model share a Model row with Choose model…
/// beside it, which asks for a model rather than offering the standard
/// defaults. Choose model… gives the one model chosen there to every zener,
/// and one undo takes it back from all of them.
#[test]
fn a_model_chosen_over_twelve_zeners_goes_to_every_one_as_one_undo_step() {
    use rspice_app_design::workbench::app::dialogs::selection::shared_properties::apply_model_to_instances;

    let (mut panel, ids) = Panel::selecting(&[(ComponentType::Diode, ""); 12]);
    for component in &mut panel
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
    {
        component.symbol_variant = Some("zener".to_owned());
    }
    panel.app.state.model.schematic.clear_undo_history();
    panel.pass(Vec::new());
    panel.pass(Vec::new());
    let texts = panel.texts();
    for expected in ["12 selected", "Model", "Choose a model"] {
        assert!(texts.contains(&expected), "{expected:?}: {texts:?}");
    }
    assert!(
        !texts.contains(&"SPICE defaults"),
        "a zener does not run the standard defaults: {texts:?}"
    );

    panel.click("Choose model\u{2026}");
    let state = &mut panel.app.state;
    assert!(
        state.design.selection_model.picker.open,
        "Choose model… opens over the selection"
    );
    let changed = apply_model_to_instances(
        &state.design.selection_model,
        &state.design.property_registry,
        &mut state.model,
        &mut state.workbench,
        "zeners.lib",
        "BZX84C5V1",
    )
    .expect("every zener takes the model");
    assert_eq!(changed, 12);
    for id in &ids {
        assert_eq!(panel.value(*id), "BZX84C5V1");
    }
    assert!(panel.app.state.model.schematic.undo());
    for id in &ids {
        assert_eq!(
            panel.value(*id),
            "",
            "one undo took it back from every zener"
        );
    }
    assert!(
        !panel.app.state.model.schematic.can_undo(),
        "the choice was one step"
    );
}

/// One part goes by one name: a zener's title band and its Symbol row name
/// it as the palette does, never as the diode it is a skin of nor by the key
/// it stores.
#[test]
fn a_zener_is_titled_by_its_palette_name() {
    let (panel, ids) = Panel::selecting_drawn(&[(ComponentType::Diode, Some("zener"), "")]);
    let name = panel
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == ids[0])
        .map(|component| component.name.clone())
        .expect("the zener");
    // The title band sets the name and the kind as one line.
    let texts = panel.texts();
    let title = texts
        .iter()
        .position(|text| text.starts_with(name.as_str()) && text.len() > name.len())
        .unwrap_or_else(|| panic!("{name} titles the panel: {texts:?}"));
    assert_eq!(
        texts[title].strip_prefix(name.as_str()).map(str::trim),
        Some("Zener Diode"),
        "{texts:?}"
    );
    assert!(
        texts[title + 1..].contains(&"Zener Diode"),
        "the Symbol row names the drawing: {texts:?}"
    );
    for wrong in ["Diode", "zener"] {
        assert!(!texts.contains(&wrong), "{wrong}: {texts:?}");
    }
}

/// Every selected part is listed by the name the palette gives it, sources
/// included, and a part whose value is its model says what it runs while it
/// names none: no model where it cannot run without one, the standard
/// defaults where it can. A model chosen for the zeners is their value.
#[test]
fn selected_parts_list_their_palette_names_and_what_they_run() {
    let mut parts = vec![(ComponentType::Diode, Some("zener"), ""); 3];
    parts.extend([(ComponentType::Diode, Some("led"), ""); 2]);
    parts.extend([
        (ComponentType::Diode, None, ""),
        (ComponentType::Resistor, None, "1k"),
        (ComponentType::Nmos, None, ""),
        (ComponentType::VoltageSource, None, "5"),
    ]);
    let (mut panel, ids) = Panel::selecting_drawn(&parts);
    let texts = panel.texts();
    let count = |text: &str| texts.iter().filter(|painted| **painted == text).count();
    assert_eq!(count("Zener Diode"), 3, "{texts:?}");
    assert_eq!(count("LED"), 2, "{texts:?}");
    for kind in ["Diode", "Resistor", "NMOS", "Voltage Source"] {
        assert_eq!(count(kind), 1, "{kind}: {texts:?}");
    }
    for letter in ["D", "R", "M", "V DC"] {
        assert_eq!(count(letter), 0, "{letter}: {texts:?}");
    }
    assert_eq!(count("No model"), 5, "{texts:?}");
    assert_eq!(count("SPICE defaults"), 2, "{texts:?}");

    for component in &mut panel
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
    {
        if component.symbol_variant.as_deref() == Some("zener") {
            component.value = "BZX84C5V1".to_owned();
        }
    }
    panel.pass(Vec::new());
    let texts = panel.texts();
    let count = |text: &str| texts.iter().filter(|painted| **painted == text).count();
    assert_eq!(count("BZX84C5V1"), 3, "{texts:?}");
    assert_eq!(count("No model"), 2, "{texts:?}");
    assert_eq!(ids.len(), 9);
}
