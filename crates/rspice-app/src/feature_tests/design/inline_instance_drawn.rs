//! Inline instance edits drawn through a whole application: drafts, quoted neighbours,
//! rejected fields, stale authority, and the functional and gate presets.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::inspector::inline_instance::*;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::console_views::InlineEditField;
use rspice_ui_kit::panels::PropertyRowCaption;
use rspice_ui_kit::raster::HeadlessContext as _;
use std::collections::HashMap;

#[test]
fn parameter_field_commit_preserves_quoted_neighbors_and_undo_restores_duplicate_source() {
    let mut editor = Editor::new();
    let original = r#"label="a  b" note="before" NOTE='stale'"#;
    editor
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components[0]
        .params = original.to_owned();
    let note = r#"["a b" "C:\my data"] w=0"#;
    editor.edit("Note", note);
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].params,
        original
    );
    editor.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    let committed = editor.app.state.model.schematic.document().components[0]
        .params
        .clone();
    assert!(committed.starts_with(r#"label="a  b" note="#));
    assert_eq!(
        rspice_app_state::state::parse_params_string(&committed),
        HashMap::from([
            ("label".to_owned(), "a  b".to_owned()),
            ("note".to_owned(), note.to_owned()),
        ])
    );
    assert_eq!(
        rspice_app_state::state::params_string::parameter_entries(&committed).count(),
        2
    );
    assert_eq!(
        field_value(
            &editor.app.state.model.schematic.document().components[0],
            &InlineEditField::Parameter("note".to_owned())
        ),
        note
    );
    assert!(editor.app.state.model.schematic.undo());
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].params,
        original
    );
    assert!(!editor.app.state.model.schematic.can_undo());
    assert!(editor.app.state.model.schematic.redo());
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].params,
        committed
    );
}

#[test]
fn malformed_parameter_text_retains_the_field_draft_until_raw_text_is_repaired() {
    let mut editor = Editor::new();
    let original = "note='unterminated";
    editor
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components[0]
        .params = original.to_owned();
    editor.edit("Note", "repair");
    editor.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].params,
        original
    );
    let draft = editor.app.state.workbench.inline_edit.session().unwrap();
    assert_eq!(draft.buffer, "repair");
    assert!(draft.error.as_ref().unwrap().contains("unterminated"));
    assert!(!editor.app.state.model.schematic.can_undo());
    editor.pass(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
    let repaired = r#"note="repaired" label=" a  b ""#;
    editor.edit("Parameters", repaired);
    editor.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].params,
        repaired
    );
    assert_eq!(
        rspice_app_state::state::parse_params_string(repaired)["label"],
        " a  b "
    );
    assert!(editor.app.state.workbench.inline_edit.session().is_none());

    editor.edit("Parameters", "note=one NOTE=two");
    editor.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].params,
        repaired
    );
    assert!(
        editor
            .app
            .state
            .workbench
            .inline_edit
            .session()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .contains("more than once")
    );
    editor.pass(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
    assert!(editor.app.state.model.schematic.undo());
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].params,
        original
    );
    assert!(!editor.app.state.model.schematic.can_undo());
}

#[test]
fn direct_property_dialog_open_captures_the_committed_inline_value() {
    let mut editor = Editor::new();
    editor.edit("Value", "12");
    editor.app.state.open_property_editor(editor.id);
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].value,
        "12"
    );
    assert_eq!(
        editor
            .app
            .state
            .design
            .tabbed_property_dialog
            .component_baseline
            .as_ref()
            .unwrap()
            .value,
        "12"
    );
    assert!(editor.app.state.workbench.inline_edit.session().is_none());
}

#[test]
fn escape_discards_valid_and_invalid_fields_without_design_or_history_changes() {
    for (label, draft) in [
        ("Instance", "V9"),
        ("Instance", "wrong name"),
        ("Value", "12"),
    ] {
        let mut editor = Editor::new();
        let before = rspice_app_state::state::SchematicSnapshot::capture(
            editor.app.state.model.schematic.document(),
        );
        let topology = editor.app.state.model.schematic.topology_version();
        editor.edit(label, draft);
        assert!(before.is_equal_document(editor.app.state.model.schematic.document()));
        editor.pass(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
        assert!(
            editor.app.state.workbench.inline_edit.session().is_none(),
            "{label}: {draft}"
        );
        assert!(before.is_equal_document(editor.app.state.model.schematic.document()));
        assert!(!editor.app.state.model.schematic.session.is_dirty);
        assert_eq!(
            editor.app.state.model.schematic.topology_version(),
            topology
        );
        assert!(!editor.app.state.model.schematic.can_undo());
        assert!(editor.app.state.model.project_undo_sequence().is_none());
    }
}

/// A refused field keeps its text and its reason, outlined in its own field,
/// while Tab or a click takes the reader on to the next one, which takes what
/// is typed there. Going back resumes the refused text; correcting it commits.
///
/// The refused field used to take focus back, so every keystroke meant for
/// the next field was silently dropped until the first was corrected.
#[test]
fn a_refused_field_keeps_its_text_while_the_next_field_takes_what_is_typed() {
    let mut editor = Editor::new();
    let instance = InlineEditField::Instance;
    editor.edit("Instance", "not a designator");
    editor.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    editor.pass(Vec::new());
    let session = editor.app.state.workbench.inline_edit.session().unwrap();
    assert_eq!(session.field, instance);
    assert_eq!(
        editor.ctx.memory(|memory| memory.focused()),
        session.widget,
        "Enter on refused text keeps the reader in the field"
    );
    editor.pass(vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
    editor.replace("12");
    editor.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    let component = &editor.app.state.model.schematic.document().components[0];
    assert_eq!(component.value, "12", "the next field took what was typed");
    assert_eq!(
        component.name, "V1",
        "the refused text never reached the design"
    );
    let inline_edit = &editor.app.state.workbench.inline_edit;
    assert!(inline_edit.session().is_none());
    assert_eq!(
        inline_edit.buffer_for(editor.id, &instance),
        Some("not a designator")
    );
    assert!(inline_edit.error_for(editor.id, &instance).is_some());
    assert!(
        editor.app.state.commit_inline_component_edit().is_err(),
        "a command still refuses while the field shows text the design does not hold"
    );

    editor.click("Note");
    editor.replace("kept");
    editor.click("Instance");
    let inline_edit = &editor.app.state.workbench.inline_edit;
    let session = inline_edit.session().unwrap();
    assert_eq!(session.field, instance);
    assert_eq!(session.buffer, "not a designator");
    assert!(session.error.is_some());
    assert!(inline_edit.refused().is_empty());
    assert_eq!(
        rspice_app_state::state::parse_params_string(
            &editor.app.state.model.schematic.document().components[0].params
        )["note"],
        "kept"
    );
    editor.replace("V9");
    editor.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    assert_eq!(
        editor.app.state.model.schematic.document().components[0].name,
        "V9"
    );
    assert!(!editor.app.state.workbench.inline_edit.is_open());
}

#[test]
fn changed_document_authority_or_component_never_reauthorizes_an_old_draft() {
    for change in ["design", "buffer", "project", "view", "component"] {
        let mut editor = Editor::new();
        editor.edit("Instance", "V9");
        match change {
            "design" => editor.app.state.model.design_execution_epoch += 1,
            "buffer" => editor.app.state.model.active_schematic_epoch += 1,
            "project" => {
                editor.app.state.model.workspace.content.project =
                    rspice_app_state::state::ProjectDescriptor::default()
            }
            "view" => {
                editor.app.state.model.workspace.content.active_view.cell = "different".to_owned()
            }
            "component" => {
                editor
                    .app
                    .state
                    .model
                    .schematic
                    .document_mut_for_test()
                    .components[0]
                    .value = "99".to_owned()
            }
            _ => unreachable!(),
        }
        let before = rspice_app_state::state::SchematicSnapshot::capture(
            editor.app.state.model.schematic.document(),
        );
        assert!(
            editor.app.state.commit_inline_component_edit().is_err(),
            "{change}"
        );
        assert!(
            before.is_equal_document(editor.app.state.model.schematic.document()),
            "{change}"
        );
        assert_eq!(
            editor
                .app
                .state
                .workbench
                .inline_edit
                .session()
                .unwrap()
                .buffer,
            "V9"
        );
        assert!(editor.app.state.model.project_undo_sequence().is_none());
    }
}

/// Choosing the 555's process in the inspector fills in that process's
/// parameters, each of which stays its own editable field.
#[test]
fn choosing_a_functional_preset_inline_fills_its_parameters() {
    let mut app = RSpiceApp::test_instance();
    let timer =
        rspice_app_state::state::functional_part("rspice.functional.timer555").expect("555");
    let id = app.state.model.schematic.add_library_cell_component(
        rspice_app_state::state::Point::origin(),
        rspice_app_state::state::functional_library_binding(timer),
    );
    let component = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .cloned()
        .expect("placed");
    let process = InlineEditField::Parameter("PROCESS".to_owned());
    let cmos = prepare_field_edit(
        &app.state.design,
        &app.state.model,
        &app.state.workbench,
        &component,
        &process,
        "CMOS",
    )
    .expect("a valid edit");
    assert!(
        cmos.params.contains("PROCESS=CMOS") && cmos.params.contains("RDIV=100k"),
        "{}",
        cmos.params
    );
    let rout = InlineEditField::Parameter("ROUT".to_owned());
    let tuned = prepare_field_edit(
        &app.state.design,
        &app.state.model,
        &app.state.workbench,
        &cmos,
        &rout,
        "75",
    )
    .expect("a valid edit");
    assert!(
        tuned.params.contains("ROUT=75") && tuned.params.contains("PROCESS=CMOS"),
        "{}",
        tuned.params
    );
}

/// The inspector lists the settings a part's type reads and no others, also
/// when a preset has filled the others in; the component editor draws the
/// same form.
#[test]
fn the_inspector_lists_only_the_settings_a_type_reads() {
    let mut app = RSpiceApp::test_instance();
    let mut placed = |stable_id: &str| {
        let part = rspice_app_state::state::functional_part(stable_id).expect("catalog part");
        let id = app.state.model.schematic.add_library_cell_component(
            rspice_app_state::state::Point::origin(),
            rspice_app_state::state::functional_library_binding(part),
        );
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .cloned()
            .expect("placed")
    };
    let thermistor = placed("rspice.functional.thermistor");
    let regulator = placed("rspice.functional.linear_regulator");
    let driver = placed("rspice.functional.half_bridge_gate_driver");
    let after = |component: &rspice_app_state::state::Component, setting: &str, choice: &str| {
        let edited = prepare_field_edit(
            &app.state.design,
            &app.state.model,
            &app.state.workbench,
            component,
            &InlineEditField::Parameter(setting.to_owned()),
            choice,
        )
        .expect("a valid edit");
        let declared = rspice_design::parameters::parse_params_string(&edited.params);
        rspice_app_design::workbench::design::inspector::component::inline_parameter_contract(
            &app.state.design,
            &app.state.model,
            &edited,
            &declared,
        )
        .into_iter()
        .map(|row| row.key)
        .filter(|key| {
            [
                "BETA", "TREF", "ALPHA", "RMAX", "VOUT", "VREF", "VHALF", "ISC", "IQ", "IMIN",
                "IADJ", "RBOOT",
            ]
            .contains(&key.as_str())
        })
        .collect::<Vec<_>>()
    };
    assert_eq!(after(&thermistor, "KIND", "5 Ω inrush NTC"), ["BETA"]);
    assert_eq!(
        after(&thermistor, "KIND", "10 Ω overload PTC"),
        ["TREF", "ALPHA", "RMAX"]
    );
    assert_eq!(after(&thermistor, "TYPE", "PTC"), ["TREF", "ALPHA", "RMAX"]);
    assert_eq!(after(&regulator, "PROT", "Foldback"), ["VOUT", "ISC", "IQ"]);
    assert_eq!(
        after(&regulator, "TYPE", "Adjustable"),
        ["VREF", "VHALF", "IMIN", "IADJ"]
    );
    assert_eq!(after(&driver, "BOOT", "None"), ["IQ"]);
    assert_eq!(after(&driver, "BOOT", "Built in"), ["RBOOT", "IQ"]);
    assert_eq!(
        after(&driver, "BOOT", "Built in, on with LO"),
        ["RBOOT", "IQ"]
    );
}

/// A placement that keeps text an earlier RSpice wrote runs that text, so
/// the inspector lists the parameters it declares with the defaults it gives
/// them, one this build's part no longer has among them.
#[test]
fn a_part_keeping_older_text_lists_that_texts_parameters() {
    let app = RSpiceApp::test_instance();
    let op_amp =
        rspice_app_state::state::functional_part("rspice.functional.opamp").expect("opamp");
    let mut binding = rspice_app_state::state::functional_library_binding(op_amp);
    let kept = binding
        .builtin_functional
        .as_mut()
        .and_then(|contract| contract.kept.as_mut())
        .expect("a placement keeps its text");
    kept.text = kept.text.replacen("VOS=0 ", "VOS=100m TRIM={2 * 3} ", 1);
    kept.version = "0.0.9".to_owned();
    let mut component = rspice_app_state::state::Component::new(
        1,
        rspice_app_state::state::ComponentType::CellInstance,
        rspice_app_state::state::Point::origin(),
    )
    .with_library_cell(binding);
    component.name = "X1".to_owned();
    let rows =
        rspice_app_design::workbench::design::inspector::component::inline_parameter_contract(
            &app.state.design,
            &app.state.model,
            &component,
            &Default::default(),
        );
    let reads = |key: &str| {
        rows.iter()
            .find(|row| row.key == key)
            .unwrap_or_else(|| panic!("{key} is listed"))
            .hint
            .clone()
    };
    assert!(reads("VOS").contains("100m"), "{}", reads("VOS"));
    assert!(reads("TRIM").contains("{2 * 3}"), "{}", reads("TRIM"));
}

/// Choosing how many inputs a gate draws in the inspector redraws it with
/// that many input pins.
#[test]
fn choosing_a_gates_input_count_inline_redraws_its_pins() {
    let mut app = RSpiceApp::test_instance();
    let gate = rspice_app_state::state::functional_part("rspice.functional.nand").expect("NAND");
    let id = app.state.model.schematic.add_library_cell_component(
        rspice_app_state::state::Point::origin(),
        rspice_app_state::state::functional_library_binding(gate),
    );
    let component = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .cloned()
        .expect("placed");
    assert_eq!(component.terminal_positions().len(), 3);
    let inputs = InlineEditField::Parameter("INPUTS".to_owned());
    let four = prepare_field_edit(
        &app.state.design,
        &app.state.model,
        &app.state.workbench,
        &component,
        &inputs,
        "4",
    )
    .expect("a valid edit");
    assert_eq!(four.terminal_positions().len(), 5, "{}", four.params);
    assert!(
        prepare_field_edit(
            &app.state.design,
            &app.state.model,
            &app.state.workbench,
            &component,
            &inputs,
            "6"
        )
        .is_err()
    );
}

pub(crate) struct Editor {
    ctx: egui::Context,
    pub(crate) app: RSpiceApp,
    pub(crate) id: u64,
    controls: HashMap<String, egui::Rect>,
}

impl Editor {
    pub(crate) fn new() -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.workbench.activate(Workspace::Design);
        let id = app.state.model.schematic.add_component(
            ComponentType::VoltageSource,
            rspice_app_state::state::Point::origin(),
        );
        app.state.model.schematic.clear_undo_history();
        app.state.model.schematic.session.is_dirty = false;
        Self {
            ctx,
            app,
            id,
            controls: HashMap::new(),
        }
    }

    pub(crate) fn pass(&mut self, events: Vec<egui::Event>) {
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360.0, 260.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                self.app.handle_shortcuts(ctx);
                let component = self
                    .app
                    .state
                    .model
                    .schematic
                    .document()
                    .components
                    .iter()
                    .find(|component| component.id == self.id)
                    .unwrap()
                    .clone();
                egui::CentralPanel::default().show(ctx, |ui| {
                    edit_row_with_hint(
                        ui,
                        &mut self.app.design_cx(),
                        &component,
                        InlineEditField::Instance,
                        "Instance",
                        "",
                        PropertyRowCaption::default(),
                    );
                    edit_row_with_hint(
                        ui,
                        &mut self.app.design_cx(),
                        &component,
                        InlineEditField::Value,
                        "Value",
                        "",
                        PropertyRowCaption::default(),
                    );
                    edit_row_with_hint(
                        ui,
                        &mut self.app.design_cx(),
                        &component,
                        InlineEditField::Parameter("note".to_owned()),
                        "Note",
                        "",
                        PropertyRowCaption::default(),
                    );
                    edit_row_with_hint(
                        ui,
                        &mut self.app.design_cx(),
                        &component,
                        InlineEditField::Parameters,
                        "Parameters",
                        "",
                        PropertyRowCaption::default(),
                    );
                });
                self.app.state.workbench.open_field.end_frame(ctx);
            },
        );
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

    /// Run the command `key` names, and draw the frames it waits in while the
    /// field being typed in lets go.
    pub(crate) fn run(&mut self, key: CommandKey) {
        self.app.execute_command_key(key);
        while self.app.state.workbench.open_field.is_waited_for() {
            self.pass(Vec::new());
        }
    }

    pub(crate) fn click(&mut self, label: &str) {
        let pos = self.controls[label].center();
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
    }

    pub(crate) fn replace(&mut self, text: &str) {
        self.pass(vec![
            key(egui::Key::A, egui::Modifiers::COMMAND),
            egui::Event::Text(text.to_owned()),
        ]);
    }

    pub(crate) fn edit(&mut self, label: &str, text: &str) {
        self.pass(Vec::new());
        self.click(label);
        self.replace(text);
    }
}

pub(crate) fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}
