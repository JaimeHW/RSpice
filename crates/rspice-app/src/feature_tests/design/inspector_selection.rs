//! The inspector over several selected instances, drawn through a whole
//! application: the instances as a table, then the properties they share,
//! edited for every one of them as one step of the design's history.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::inspector;
use rspice_app_state::state::{Component, ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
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
        let mut app = RSpiceApp::test_instance();
        app.state.workbench.activate(Workspace::Design);
        let ids = parts
            .iter()
            .enumerate()
            .map(|(index, (kind, value))| {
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
        let output = self.ctx.run_ui(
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

    /// Type `text` over the focused field's text and press Enter.
    fn enter(&mut self, text: &str) {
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
        "R",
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

/// Text typed into a shared field and never entered stays with the parts it
/// was typed for: another selection with the same field reads what its own
/// parts hold.
#[test]
fn a_typed_shared_value_stays_with_its_selection() {
    let (mut panel, ids) = Panel::selecting(&[
        (ComponentType::Resistor, "1k"),
        (ComponentType::Resistor, "2k"),
        (ComponentType::Resistor, "3k"),
    ]);
    panel.click("Resistance");
    panel.pass(vec![
        egui::Event::Key {
            key: egui::Key::A,
            physical_key: Some(egui::Key::A),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        },
        egui::Event::Text("9k".to_owned()),
    ]);
    panel.pass(Vec::new());
    assert!(panel.texts().contains(&"9k"), "{:?}", panel.texts());

    let selection = &mut panel.app.state.model.schematic.session.editor.selection;
    selection.clear();
    selection.select_component(ids[0]);
    selection.select_component(ids[1]);
    panel.pass(Vec::new());
    panel.pass(Vec::new());
    let texts = panel.texts();
    assert!(!texts.contains(&"9k"), "{texts:?}");
    assert!(texts.contains(&"Mixed"), "{texts:?}");
    for (id, value) in ids.iter().zip(["1k", "2k", "3k"]) {
        assert_eq!(panel.value(*id), value, "nothing was written");
    }
}

/// Twelve zener diodes with no model share a Model row with Browse models
/// beside it, which asks for a model rather than offering the standard
/// defaults. The browser it opens gives the one model chosen there to every
/// zener, and one undo takes it back from all of them.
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

    panel.click("Browse models");
    let state = &mut panel.app.state;
    assert!(
        state.design.selection_model.browser.open,
        "Browse models opens the model browser over the selection"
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
