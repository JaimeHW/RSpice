//! The component property dialog opened, drawn and committed through the whole application:
//! open_property_editor takes the whole application, and a commit is undone as a step of the
//! project's design history.

use crate::workbench::app_state::AppState;
use rspice_app_design::workbench::app::dialogs::design_request::DesignRequest;
use rspice_app_design::workbench::app::dialogs::property_dialog::{
    PropertyDialog, component_property_session_error,
};
use rspice_app_state::state::{CellViewRef, Component, ComponentType, Point, PropertyValue};
use rspice_design::schematic::document_policy::PropertyCommitPolicy;
use rspice_schematic_editor::component_properties::ComponentPropertyDialogResult;
use rspice_ui_kit::raster::HeadlessContext as _;

/// Draw the editor as its dialog step does, over the application's parts,
/// then answer what it raised as the shell does straight after.
pub(super) fn render_property_dialog(
    ctx: &egui::Context,
    state: &mut AppState,
) -> ComponentPropertyDialogResult {
    let result = PropertyDialog {
        dialog: &mut state.design.tabbed_property_dialog,
        registry: &mut state.design.property_registry,
        stimulus_link: &mut state.design.stimulus_link,
        selected_stimulus_definition: &mut state.design.selected_stimulus_definition,
        model: &mut state.model,
        workbench: &mut state.workbench,
    }
    .render_property_dialog(ctx);
    if let Some(DesignRequest::ReopenPropertyEditor(component_id)) =
        state.workbench.outbox.take::<DesignRequest>()
    {
        state.open_property_editor(component_id);
    }
    result
}

pub(super) fn dialog_input(events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1_100.0, 850.0),
        )),
        events,
        ..Default::default()
    }
}

fn key_event(key: egui::Key) -> egui::Event {
    key_event_with_modifiers(key, egui::Modifiers::NONE)
}

fn key_event_with_modifiers(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn state_with_resistor() -> AppState {
    let mut state = AppState::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    let mut component = Component::new(44, ComponentType::Resistor, Point::new(4, 8));
    component.name = "R1".to_owned();
    component.value = "1k".to_owned();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(component);
    state.model.schematic.clear_undo_history();
    state
}

#[test]
fn last_closed_property_group_meets_the_footer() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = state_with_resistor();
    state.open_property_editor(44);
    let mut frame = |time| {
        let mut input = dialog_input(Vec::new());
        input.time = Some(time);
        ctx.run_headless(input, |ui| {
            render_property_dialog(ui, &mut state);
        })
    };
    // Let the dialog finish opening and settle at its measured height.
    for time in [0.0, 0.1, 0.2] {
        drop(frame(time));
    }
    let output = frame(0.3);
    // Locate the last band by its vertically centered title.
    let title = output
        .shapes
        .iter()
        .find_map(|paint| match &paint.shape {
            egui::Shape::Text(text) if text.galley.text() == "Temperature" => {
                Some(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            _ => None,
        })
        .expect("R1 ends with a closed Temperature group");
    let bottom = title.center().y + rspice_ui_kit::panels::PANEL_SECTION_H * 0.5;
    assert!(
        output.shapes.iter().any(|paint| matches!(
            &paint.shape,
            egui::Shape::LineSegment { points: [a, b], .. }
                if a.x < title.left() && b.x > title.right()
                    && (a.y - bottom).abs() <= 1.0 && (b.y - bottom).abs() <= 1.0
        )),
        "the footer rule must meet the last band at {bottom}"
    );
}

fn add_current_output(state: &mut AppState) -> rspice_app_state::product::SimulationPlanId {
    let plan = state.model.sim_setup.stable_analysis_plan().unwrap().id();
    let output = rspice_app_state::state::SavedOutput::new(
        "resistor current",
        "I(R1)",
        rspice_app_state::state::SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .unwrap();
    state
        .model
        .workspace
        .content
        .add_saved_output(plan, output)
        .unwrap();
    plan
}

#[test]
fn retained_component_properties_reject_changed_context_without_committing() {
    for change in [
        "project",
        "view",
        "symbol-tab",
        "design",
        "buffer",
        "occurrence",
        "sheet",
        "sheet-revision",
        "content",
        "topology",
        "symbol-context",
        "read-only",
        "safe-mode",
        "missing",
        "object",
    ] {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut state = state_with_resistor();
        let master = CellViewRef::new("work", "property_parent", "schematic");
        state.model.workspace.descend_into(
            "X1".to_owned(),
            master.clone(),
            rspice_app_state::state::ViewType::Schematic,
        );
        let first = state
            .model
            .workspace
            .content
            .design_management
            .bootstrap_for_cell_view(&master.key(), "Sheet 1", [])
            .unwrap();
        let note = rspice_app_state::state::DesignNote::new(
            99,
            Point::new(0, 20),
            rspice_app_state::state::DesignNoteKind::PlainText,
            "Original note",
        )
        .unwrap();
        state
            .model
            .schematic
            .document_mut_for_test()
            .design_notes
            .push(note.clone());
        state.model.schematic.init_undo_history();
        state.open_property_editor(44);
        assert_eq!(
            state.design.tabbed_property_dialog.source,
            Some(rspice_app_design::workbench::app::schematic::edit_authority::schematic_editor_request_source(
                &state
            ))
        );
        assert!(
            component_property_session_error(&state.design.tabbed_property_dialog, &state.model)
                .is_none()
        );
        state
            .design
            .tabbed_property_dialog
            .draft
            .set_value("r", PropertyValue::Expression("2k".to_owned()));
        let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
            render_property_dialog(ctx, &mut state);
        });
        assert!(state.design.tabbed_property_dialog.session_error.is_none());
        match change {
            "project" => state.model.workspace.content.project = Default::default(),
            "view" => {
                state.model.workspace.content.active_view =
                    CellViewRef::new("work", "replacement", "schematic")
            }
            "symbol-tab" => {
                state.model.workspace.content.active_view =
                    CellViewRef::new("work", "property_parent", "symbol")
            }
            "design" => state.model.design_execution_epoch += 1,
            "buffer" => state.model.active_schematic_epoch += 1,
            "occurrence" => {
                state.model.workspace.ascend_one().unwrap();
                state.model.workspace.descend_into(
                    "X2".to_owned(),
                    master.clone(),
                    rspice_app_state::state::ViewType::Schematic,
                );
            }
            "sheet" | "sheet-revision" => {
                let catalog = state
                    .model
                    .workspace
                    .content
                    .design_management
                    .sheet_catalog_mut(&master.key())
                    .unwrap();
                let second = catalog
                    .create_sheet(
                        rspice_app_state::state::SheetDefinition {
                            name: "Sheet 2".to_owned(),
                        },
                        Some(first),
                    )
                    .unwrap();
                if change == "sheet" {
                    catalog.set_active(second).unwrap();
                }
            }
            "content" => {
                let topology = state.model.schematic.topology_version();
                assert!(
                    state
                        .model
                        .schematic
                        .edit_design_note_properties(
                            note,
                            rspice_app_state::state::DesignNoteKind::PlainText,
                            "Changed note".to_owned(),
                            (100, Default::default()),
                        )
                        .unwrap()
                );
                assert_eq!(state.model.schematic.topology_version(), topology);
            }
            "topology" => state.model.schematic.bump_topology_version(),
            "symbol-context" => {
                state
                    .model
                    .workspace
                    .content
                    .schematic_buffers
                    .insert("work/other/schematic".to_owned(), Default::default());
            }
            "read-only" => state.model.schematic.session.read_only = true,
            "safe-mode" => state.model.safe_mode.activate(
                rspice_app_state::state::write_policy::LocalSafeModeOptions {
                    open_project_read_only: true,
                    ..Default::default()
                },
                "component-properties test".to_owned(),
            ),
            "missing" => state.design.tabbed_property_dialog.source = None,
            "object" => {
                state.model.schematic.document_mut_for_test().components[0].name = "R2".to_owned()
            }
            _ => unreachable!(),
        }
        assert!(
            component_property_session_error(&state.design.tabbed_property_dialog, &state.model)
                .is_some(),
            "{change}"
        );
        let source = state.design.tabbed_property_dialog.source.clone();
        let before =
            rspice_app_state::state::SchematicSnapshot::capture(state.model.schematic.document());
        let versions = (
            state.model.schematic.content_version(),
            state.model.schematic.topology_version(),
        );
        let undo = state.model.schematic.undo_description().map(str::to_owned);
        let project_undo = state.model.project_undo_sequence();
        let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Enter)]), |ctx| {
            render_property_dialog(ctx, &mut state);
        });
        assert!(state.design.tabbed_property_dialog.open, "{change}");
        assert!(
            state.design.tabbed_property_dialog.session_error.is_some(),
            "{change}"
        );
        assert_eq!(
            state.design.tabbed_property_dialog.source, source,
            "{change}"
        );
        assert_eq!(
            state.design.tabbed_property_dialog.draft.values["r"],
            PropertyValue::Expression("2k".to_owned()),
            "{change}"
        );
        assert!(
            state.design.tabbed_property_dialog.draft.is_modified("r"),
            "{change}"
        );
        assert!(
            before.is_equal_document(state.model.schematic.document()),
            "{change}"
        );
        assert_eq!(
            (
                state.model.schematic.content_version(),
                state.model.schematic.topology_version()
            ),
            versions,
            "{change}"
        );
        assert_eq!(
            state.model.schematic.undo_description(),
            undo.as_deref(),
            "{change}"
        );
        assert_eq!(
            state.model.project_undo_sequence(),
            project_undo,
            "{change}"
        );
    }
}

#[test]
fn rendered_component_primary_commits_name_with_one_real_undo_record() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = state_with_resistor();
    let plan = add_current_output(&mut state);
    state.open_property_editor(44);
    state
        .design
        .tabbed_property_dialog
        .draft
        .set_value("name", PropertyValue::String("R99".to_owned()));
    state
        .design
        .tabbed_property_dialog
        .draft
        .set_value("r", PropertyValue::Expression("2k".to_owned()));

    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Enter)]), |ctx| {
        render_property_dialog(ctx, &mut state);
    });

    assert!(!state.design.tabbed_property_dialog.open);
    assert!(state.design.tabbed_property_dialog.source.is_none());
    assert_eq!(state.model.schematic.document().components[0].name, "R99");
    assert_eq!(state.model.schematic.document().components[0].value, "2k");
    assert_eq!(
        state
            .model
            .workspace
            .content
            .plan_data(plan)
            .unwrap()
            .saved_outputs[0]
            .source_expression,
        "I(R99)"
    );
    assert!(!state.model.schematic.can_undo());
    assert_eq!(
        state.undo_project_design().unwrap(),
        Some("edit properties".to_owned())
    );
    assert_eq!(state.model.schematic.document().components[0].name, "R1");
    assert_eq!(state.model.schematic.document().components[0].value, "1k");
    assert_eq!(
        state
            .model
            .workspace
            .content
            .plan_data(plan)
            .unwrap()
            .saved_outputs[0]
            .source_expression,
        "I(R1)"
    );
    assert!(state.model.project_undo_sequence().is_none());
    assert!(state.redo_project_design().unwrap().is_some());
    assert_eq!(state.model.schematic.document().components[0].name, "R99");
    assert_eq!(state.model.schematic.document().components[0].value, "2k");
    assert_eq!(
        state
            .model
            .workspace
            .content
            .plan_data(plan)
            .unwrap()
            .saved_outputs[0]
            .source_expression,
        "I(R99)"
    );
}

#[test]
fn rendered_property_commit_refusal_keeps_the_design_and_draft_intact() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = state_with_resistor();
    let plan = add_current_output(&mut state);
    state
        .model
        .workspace
        .content
        .plan_data_mut(plan)
        .unwrap()
        .saved_outputs[0]
        .revision = rspice_app_state::product::ObjectRevision::new(u64::MAX).unwrap();
    let before =
        rspice_app_state::state::SchematicSnapshot::capture(state.model.schematic.document());
    let payloads = state
        .model
        .workspace
        .content
        .simulation_plan_payloads
        .clone();
    state.open_property_editor(44);
    let opened_source = state.design.tabbed_property_dialog.source.clone();
    state
        .design
        .tabbed_property_dialog
        .draft
        .set_value("name", PropertyValue::String("R99".to_owned()));
    state
        .design
        .tabbed_property_dialog
        .draft
        .set_value("r", PropertyValue::Expression("2k".to_owned()));
    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Enter)]), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    assert!(before.is_equal_document(state.model.schematic.document()));
    assert_eq!(
        state.model.workspace.content.simulation_plan_payloads,
        payloads
    );
    assert!(state.design.tabbed_property_dialog.open);
    assert!(
        state
            .design
            .tabbed_property_dialog
            .draft
            .commit_error
            .is_some()
    );
    assert_eq!(state.design.tabbed_property_dialog.source, opened_source);
    assert!(
        state
            .design
            .tabbed_property_dialog
            .draft
            .is_modified("name")
    );
    assert!(state.design.tabbed_property_dialog.draft.is_modified("r"));
    assert_eq!(
        state.design.tabbed_property_dialog.draft.values["name"],
        PropertyValue::String("R99".to_owned())
    );
    assert!(!state.model.schematic.can_undo());
    assert!(state.model.project_undo_sequence().is_none());
}

#[test]
fn malformed_parameter_refusal_keeps_rendered_property_edits_and_references_isolated() {
    for source in ["note='unterminated", "temp=27 TEMP=85"] {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut state = state_with_resistor();
        state.model.schematic.document_mut_for_test().components[0].params = source.to_owned();
        add_current_output(&mut state);
        let before =
            rspice_app_state::state::SchematicSnapshot::capture(state.model.schematic.document());
        let payloads = state
            .model
            .workspace
            .content
            .simulation_plan_payloads
            .clone();
        state.open_property_editor(44);
        state
            .design
            .tabbed_property_dialog
            .draft
            .set_value("name", PropertyValue::String("R99".to_owned()));
        state
            .design
            .tabbed_property_dialog
            .draft
            .set_value("r", PropertyValue::Expression("2k".to_owned()));
        let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
            render_property_dialog(ctx, &mut state);
        });
        let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Enter)]), |ctx| {
            render_property_dialog(ctx, &mut state);
        });
        assert!(before.is_equal_document(state.model.schematic.document()));
        assert_eq!(
            state.model.workspace.content.simulation_plan_payloads,
            payloads
        );
        assert!(state.design.tabbed_property_dialog.open);
        assert!(
            state
                .design
                .tabbed_property_dialog
                .draft
                .commit_error
                .as_ref()
                .or(state.design.tabbed_property_dialog.session_error.as_ref())
                .unwrap()
                .contains("Parameters")
        );
        assert!(
            state
                .design
                .tabbed_property_dialog
                .draft
                .is_modified("name")
        );
        assert!(state.design.tabbed_property_dialog.draft.is_modified("r"));
        assert!(!state.model.schematic.can_undo());
        assert!(state.model.project_undo_sequence().is_none());
    }
}

#[test]
fn component_dirty_escape_discards_the_isolated_draft() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = state_with_resistor();
    state.open_property_editor(44);
    state
        .design
        .tabbed_property_dialog
        .draft
        .set_value("name", PropertyValue::String("R99".to_owned()));

    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Escape)]), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    assert!(!state.design.tabbed_property_dialog.open);
    assert!(state.design.tabbed_property_dialog.source.is_none());
    assert_eq!(state.model.schematic.document().components[0].name, "R1");
}

#[test]
fn returning_to_the_same_view_cannot_reauthorize_an_old_dialog() {
    let mut state = state_with_resistor();
    state.open_property_editor(44);
    let captured_epoch = state
        .design
        .tabbed_property_dialog
        .source
        .as_ref()
        .unwrap()
        .document_epoch;
    let original_view = state.model.workspace.content.active_view.clone();
    let mut detour = rspice_app_state::state::Cell::new("detour");
    detour.add_view(rspice_app_state::state::View::new(
        "schematic",
        rspice_app_state::state::ViewType::Schematic,
    ));
    state
        .model
        .library_manager
        .edit_library(&original_view.library)
        .expect("the project library")
        .add_cell(detour);

    state.open_workspace_view(CellViewRef::new(
        &original_view.library,
        "detour",
        "schematic",
    ));
    state.open_workspace_view(original_view.clone());

    assert_eq!(state.model.workspace.content.active_view, original_view);
    assert_ne!(state.model.active_schematic_epoch, captured_epoch);
    assert!(
        component_property_session_error(&state.design.tabbed_property_dialog, &state.model)
            .is_some()
    );
}

#[test]
fn escape_closes_nested_choose_model_before_dirty_parent_dialog() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = state_with_resistor();
    state.open_property_editor(44);
    state
        .design
        .tabbed_property_dialog
        .draft
        .set_value("name", PropertyValue::String("R99".to_owned()));
    state.design.tabbed_property_dialog.choose_model.open_for(
        "R99",
        ComponentType::Resistor,
        None,
        None,
    );

    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Escape)]), |ctx| {
        render_property_dialog(ctx, &mut state);
    });

    assert!(!state.design.tabbed_property_dialog.choose_model.open);
    assert!(state.design.tabbed_property_dialog.open);
    assert_eq!(state.model.schematic.document().components[0].name, "R1");
}

#[test]
fn first_parameter_editor_retains_invalid_source_across_repaints() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = state_with_resistor();
    state.open_property_editor(44);
    let original = state
        .design
        .tabbed_property_dialog
        .draft
        .numeric_text_draft("r")
        .expect("resistance source")
        .to_owned();

    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let _ = ctx.run_headless(
        dialog_input(vec![
            // Move explicitly to the end. Ctrl+A is Select All on
            // Windows/Linux but an Emacs-style line-start command on
            // macOS, which made this retained-source contract depend on
            // the host platform rather than the editor behavior under
            // test.
            key_event(egui::Key::End),
            egui::Event::Text("1e".to_owned()),
        ]),
        |ctx| {
            render_property_dialog(ctx, &mut state);
        },
    );
    let expected = format!("{original}1e");
    assert_eq!(
        state
            .design
            .tabbed_property_dialog
            .draft
            .numeric_text_draft("r"),
        Some(expected.as_str())
    );
    assert!(
        state
            .design
            .tabbed_property_dialog
            .draft
            .validation_errors
            .contains_key("r")
    );

    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    assert_eq!(
        state
            .design
            .tabbed_property_dialog
            .draft
            .numeric_text_draft("r"),
        Some(expected.as_str())
    );
}

/// A document an earlier build stored with "apply valid fields" still
/// loads, and its edits apply whole: one invalid field holds back the
/// valid one beside it until it is fixed.
#[test]
fn a_stored_partial_commit_setting_applies_edits_whole() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = state_with_resistor();
    state
        .model
        .schematic
        .document_mut_for_test()
        .document_policy
        .property_commit = PropertyCommitPolicy::ApplyValidFields;
    state.open_property_editor(44);
    let opened_source = state.design.tabbed_property_dialog.source.clone();
    state
        .design
        .tabbed_property_dialog
        .draft
        .set_value("name", PropertyValue::String(" R99 ".to_owned()));
    state
        .design
        .tabbed_property_dialog
        .draft
        .update_numeric_text_draft(
            "m",
            "0".to_owned(),
            Some("Multiplier must be at least 1".to_owned()),
        );

    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Enter)]), |ctx| {
        render_property_dialog(ctx, &mut state);
    });

    // The valid name is held back with the invalid multiplier.
    assert!(state.design.tabbed_property_dialog.open);
    assert_eq!(state.model.schematic.document().components[0].name, "R1");
    assert_eq!(state.model.schematic.document().components[0].params, "");
    assert_eq!(state.model.schematic.history().undo_count(), 0);
    assert_eq!(state.design.tabbed_property_dialog.source, opened_source);
    assert_eq!(
        state
            .design
            .tabbed_property_dialog
            .draft
            .numeric_text_draft("m"),
        Some("0")
    );
    assert!(state.design.tabbed_property_dialog.draft.is_modified("m"));
    assert!(
        state
            .design
            .tabbed_property_dialog
            .draft
            .is_modified("name")
    );

    state
        .design
        .tabbed_property_dialog
        .draft
        .update_numeric_text_draft("m", "2".to_owned(), None);
    state
        .design
        .tabbed_property_dialog
        .draft
        .set_value("m", PropertyValue::number(2.0));
    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Enter)]), |ctx| {
        render_property_dialog(ctx, &mut state);
    });

    assert!(!state.design.tabbed_property_dialog.open);
    assert!(state.design.tabbed_property_dialog.source.is_none());
    assert_eq!(state.model.schematic.document().components[0].name, "R99");
    assert_eq!(state.model.schematic.document().components[0].params, "m=2");
}

/// The component editor offers a LEVEL=1 MOSFET the fields its card reads,
/// as the inspector does: a width and a length, and no finger count or
/// stress distances, which only the BSIM cards read and a LEVEL=1 deck
/// ignores.
#[test]
fn a_level_1_mosfet_editor_offers_only_the_fields_its_card_reads() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = AppState::default();
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut state.model.schematic,
    );
    let mn = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "MN")
        .expect("the inverter has an MN")
        .id;
    state.open_property_editor(mn);
    assert!(state.design.tabbed_property_dialog.open);

    // The first pass only measures the dialog.
    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let output = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let painted: Vec<String> = super::raster_review::painted_text(&output.shapes)
        .into_iter()
        // A required field's label carries its mark.
        .map(|text| text.text.trim_end_matches(" *").to_owned())
        .collect();
    for read in ["Width", "Length"] {
        assert!(
            painted.iter().any(|text| text == read),
            "{read} is offered: {painted:?}"
        );
    }
    for unread in ["# fingers", "SA distance", "Stress"] {
        assert!(
            !painted.iter().any(|text| text == unread),
            "{unread} is not offered: {painted:?}"
        );
    }
}

/// On a read-only view a part's Properties still opens, so its values can be
/// read: every field is read-only, nothing typed reaches the draft, and the
/// one button closes the editor without touching the design.
#[test]
fn properties_open_read_only_on_a_read_only_view() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut state = state_with_resistor();
    state.model.schematic.session.read_only = true;
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(44);
    assert!(
        rspice_app_design::workbench::app::actions::property_edit::selected_object_properties_available_in(
            &state.design.property_registry,
            &state.model,
        ),
        "Properties is offered for the part"
    );
    let before = state.model.schematic.document().components.clone();
    state.open_property_editor(44);
    assert!(state.design.tabbed_property_dialog.open);

    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let output = ctx.run_headless(
        dialog_input(vec![
            key_event(egui::Key::End),
            egui::Event::Text("9".to_owned()),
        ]),
        |ctx| {
            render_property_dialog(ctx, &mut state);
        },
    );
    let painted: Vec<String> = super::raster_review::painted_text(&output.shapes)
        .into_iter()
        .map(|text| text.text)
        .collect();
    assert!(painted.iter().any(|text| text == "Close"), "{painted:?}");
    assert!(
        !painted.iter().any(|text| text == "Apply" || text == "OK"),
        "nothing can be applied: {painted:?}"
    );
    let draft = &state.design.tabbed_property_dialog.draft;
    assert!(
        !draft.has_modifications(),
        "a read-only field takes no text: {:?} {:?}",
        draft.values.get("r"),
        draft.numeric_text_draft("r")
    );

    // Escape closes it, as Close does.
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Escape)]), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    assert!(!state.design.tabbed_property_dialog.open);
    assert_eq!(state.model.schematic.document().components, before);
    assert!(!state.model.schematic.can_undo());
}

/// The editor of one placed part, opened and drawn twice so the second frame
/// is laid out, with what that frame painted.
fn drawn_editor_of(
    ctx: &egui::Context,
    component: Component,
) -> (AppState, Vec<egui::epaint::ClippedShape>) {
    let mut state = AppState::default();
    let id = component.id;
    let document = state.model.schematic.document_mut_for_test();
    document.components.clear();
    document.components.push(component);
    state.model.schematic.clear_undo_history();
    state.open_property_editor(id);
    assert!(state.design.tabbed_property_dialog.open);
    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    let output = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
        render_property_dialog(ctx, &mut state);
    });
    (state, output.shapes)
}

/// A zener's editor reads "Zener Diode" under its name and in its Symbol
/// row, as the palette row that placed it does, and never the key its
/// drawing is stored under.
#[test]
fn a_zeners_editor_names_it_and_its_drawing_by_its_palette_name() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut zener =
        Component::new(46, ComponentType::Diode, Point::new(4, 8)).with_name_value("D1", "");
    zener.symbol_variant = Some("zener".to_owned());
    let (_, shapes) = drawn_editor_of(&ctx, zener);
    let painted: Vec<String> = super::raster_review::painted_text(&shapes)
        .into_iter()
        .map(|text| text.text)
        .collect();
    let named = painted.iter().filter(|text| *text == "Zener Diode").count();
    assert!(named >= 2, "the subtitle and the Symbol row: {painted:?}");
    assert!(
        !painted.iter().any(|text| text == "zener"),
        "the key is not shown: {painted:?}"
    );
}

/// Where the frame painted `text`: the first such run after the one that
/// reads `after`, or anywhere.
fn painted_at(
    shapes: &[egui::epaint::ClippedShape],
    after: Option<&str>,
    text: &str,
) -> Option<egui::Pos2> {
    let runs = super::raster_review::leaf_shapes(shapes)
        .into_iter()
        .filter_map(|(_, shape)| match shape {
            egui::Shape::Text(run) => Some((
                run.galley.job.text.clone(),
                egui::Rect::from_min_size(run.pos, run.galley.size()).center(),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    let from = match after {
        Some(after) => runs.iter().position(|(run, _)| run == after)?,
        None => 0,
    };
    runs[from..]
        .iter()
        .find(|(run, _)| run == text)
        .map(|(_, at)| *at)
}

/// The Symbol row names each drawing as the palette names it, and picking
/// one stores that drawing's key, as the stored value always was. The two
/// names are too wide for chips in the editor's cell, so the row is a select.
#[test]
fn a_symbol_named_by_the_palette_stores_its_drawings_key() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let capacitor =
        Component::new(47, ComponentType::Capacitor, Point::new(4, 8)).with_name_value("C1", "1u");
    let (mut state, shapes) = drawn_editor_of(&ctx, capacitor);
    let painted = |shapes: &[egui::epaint::ClippedShape]| {
        super::raster_review::painted_text(shapes)
            .into_iter()
            .map(|text| text.text)
            .collect::<Vec<_>>()
    };
    assert!(
        !painted(&shapes).iter().any(|text| text == "default"),
        "the key is not shown"
    );
    let click = |ctx: &egui::Context, state: &mut AppState, at: egui::Pos2| {
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut output = None;
        for events in [
            vec![egui::Event::PointerMoved(at)],
            vec![press(true)],
            vec![press(false)],
            Vec::new(),
        ] {
            output = Some(ctx.run_headless(dialog_input(events), |ctx| {
                render_property_dialog(ctx, state);
            }));
        }
        output.expect("four frames ran").shapes
    };
    let select = painted_at(&shapes, Some("Symbol"), "Capacitor")
        .unwrap_or_else(|| panic!("the Symbol row reads the drawing: {:?}", painted(&shapes)));
    let open = click(&ctx, &mut state, select);
    let polarized = painted_at(&open, None, "Polarized Capacitor")
        .unwrap_or_else(|| panic!("the drawings are offered by name: {:?}", painted(&open)));
    assert!(
        !painted(&open).iter().any(|text| text == "polarized"),
        "the key is not offered"
    );
    let _ = click(&ctx, &mut state, polarized);

    let stored = state
        .design
        .tabbed_property_dialog
        .draft
        .values
        .get("symbol");
    assert!(
        matches!(stored, Some(PropertyValue::Enum { selected, .. }) if selected == "polarized"),
        "{stored:?}"
    );
}

/// A bare part's Model field reads as the inspector's does: "Choose a
/// model" on a zener, which the standard diode misdescribes, and "SPICE
/// defaults" on an NPN, which runs them. Neither reads its family's generic
/// card, a name the part does not store, and opening the editor writes
/// nothing into the field.
#[test]
fn a_bare_parts_model_field_says_what_it_runs_as_the_inspector_does() {
    let mut zener =
        Component::new(48, ComponentType::Diode, Point::new(4, 8)).with_name_value("D1", "");
    zener.symbol_variant = Some("zener".to_owned());
    let npn = Component::new(49, ComponentType::NpnBjt, Point::new(4, 8)).with_name_value("Q1", "");
    for (part, says, card) in [
        (zener, "Choose a model", "D"),
        (npn, "SPICE defaults", "npn"),
    ] {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let (state, shapes) = drawn_editor_of(&ctx, part);
        let painted: Vec<String> = super::raster_review::painted_text(&shapes)
            .into_iter()
            .map(|text| text.text)
            .collect();
        let field = painted.iter().skip_while(|text| *text != "Model").nth(1);
        assert_eq!(field.map(String::as_str), Some(says), "{painted:?}");
        assert!(
            !painted.iter().any(|text| text == card),
            "{card} is not shown: {painted:?}"
        );
        let draft = &state.design.tabbed_property_dialog.draft;
        assert!(!draft.has_modifications());
        assert!(
            draft
                .get_value("model")
                .is_none_or(|value| value == &PropertyValue::String(String::new())),
            "{:?}",
            draft.get_value("model")
        );
    }
}

/// The component editor drawn over a whole application's state with its
/// accessible names collected, driven by pointer events.
struct Editor {
    ctx: egui::Context,
    state: AppState,
    controls: Vec<(String, egui::Rect)>,
}

impl Editor {
    /// The editor opened on a DC source of 3.3 V with an AC magnitude of 1
    /// and a 50 Ω series resistance, on a wire from its + pin.
    fn on_a_dc_source() -> (Self, u64, Point) {
        let mut state = AppState::default();
        let id = state
            .model
            .schematic
            .add_component(ComponentType::VoltageSource, Point::origin());
        let (_, pin) = state.model.schematic.document().components[0].terminal_positions()[0];
        state
            .model
            .schematic
            .add_wire(vec![pin, Point::new(pin.x - 40, pin.y)])
            .expect("a wire on the pin");
        {
            let source = &mut state.model.schematic.document_mut_for_test().components[0];
            source.value = "3.3".to_owned();
            source.params = "ac=1 rs=50".to_owned();
        }
        state.model.schematic.clear_undo_history();
        state.open_property_editor(id);
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut editor = Self {
            ctx,
            state,
            controls: Vec::new(),
        };
        editor.pass(Vec::new());
        editor.pass(Vec::new());
        (editor, id, pin)
    }

    fn pass(&mut self, events: Vec<egui::Event>) {
        let state = &mut self.state;
        let output = self.ctx.run_headless(dialog_input(events), |ctx| {
            render_property_dialog(ctx, state);
        });
        // As the application does at the end of every frame.
        let _ = state.model.sync_active_schematic_for_frame();
        self.controls.clear();
        if let Some(update) = output.platform_output.accesskit_update {
            for (_, node) in update.nodes {
                if let (Some(label), Some(bounds)) = (node.label(), node.bounds()) {
                    self.controls.push((
                        label.to_owned(),
                        egui::Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        ),
                    ));
                }
            }
        }
    }

    fn click(&mut self, label: &str) {
        let at = self
            .controls
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, rect)| rect.center())
            .unwrap_or_else(|| {
                let names = self
                    .controls
                    .iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>();
                panic!("no control named {label}: {names:?}")
            });
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.pass(vec![egui::Event::PointerMoved(at), press(true)]);
        self.pass(vec![press(false)]);
        self.pass(Vec::new());
    }

    fn part(&self, id: u64) -> Component {
        self.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|part| part.id == id)
            .cloned()
            .expect("the part stands")
    }
}

/// A source that follows a file stimulus whose file is not on disk has its
/// data from the stimulus alone. An edit in Properties or the inspector that
/// would leave it its own copy, still reading that file, is refused with the
/// reason; one of its own fields is taken, and it still follows.
#[test]
fn an_edit_does_not_take_a_source_from_the_only_copy_of_its_data() {
    use rspice_app_state::state::stimulus_library::definition::{
        StimulusDefinition, StimulusFamily, StimulusKind, StoredDataFile,
    };

    let mut state = AppState::default();
    let library = &mut state.model.workspace.content.stimulus_library;
    let held = library
        .new_definition(StimulusFamily::PwlFile, StimulusKind::Voltage)
        .expect("a File stimulus")
        .id();
    let held = library.get_mut(held).expect("the stimulus just made");
    let file = "no-such-folder/take.csv";
    held.value = file.to_owned();
    held.params = "td=1u".to_owned();
    held.data_file = Some(StoredDataFile::new(file, b"0 0\n1e-3 1\n".to_vec()));
    let held: StimulusDefinition = held.clone();
    let id = state
        .model
        .schematic
        .add_component(held.component_type(), Point::origin());
    let source = &mut state.model.schematic.document_mut_for_test().components[0];
    held.use_on(source).expect("follows");
    let follows = source.follows;
    state.model.schematic.clear_undo_history();
    let _ = state.model.sync_active_schematic_for_frame();

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let press_ok = |state: &mut AppState, field: &str, value: &str| {
        state.open_property_editor(id);
        let draft = &mut state.design.tabbed_property_dialog.draft;
        draft.set_value(field, PropertyValue::Expression(value.to_owned()));
        for events in [Vec::new(), vec![key_event(egui::Key::Enter)]] {
            let _ = ctx.run_headless(dialog_input(events), |ctx| {
                render_property_dialog(ctx, state);
            });
        }
        let dialog = &mut state.design.tabbed_property_dialog;
        let said = dialog.draft.commit_error.clone();
        dialog.close();
        said
    };
    let why = "its data file 'no-such-folder/take.csv' is not on disk";
    let said = press_ok(&mut state, "td", "7u").expect("refused");
    assert!(said.contains(why), "{said}");
    let part = |state: &AppState| state.model.schematic.document().components[0].clone();
    assert_eq!(part(&state).follows, follows);
    assert!(!state.model.schematic.can_undo());
    assert_eq!(press_ok(&mut state, "rs", "5"), None);
    assert_eq!(part(&state).follows, follows);
    assert!(part(&state).params.contains("rs=5"), "{:?}", part(&state));

    let library = &state.model.workspace.content.stimulus_library;
    let shown = library.driven(&part(&state)).into_owned();
    let mut later = shown.clone();
    later.params = later.params.replace("td=1u", "td=7u");
    assert_ne!(later.params, shown.params);
    let mut elsewhere = shown.clone();
    elsewhere.value = "other.csv".to_owned();
    let refused = (state.model)
        .edit_shown_component(&shown, later, "Edit td")
        .expect_err("the inspector refuses it too");
    assert!(refused.contains(why), "{refused}");
    let (committed, said) = (state.model)
        .edit_shown_component(&shown, elsewhere, "Edit file")
        .expect("another file is another source of data");
    assert!(committed && said.is_some());
    assert_eq!(part(&state).follows, None);
}

/// A source's function chosen in its Properties dialog is a draft, as every
/// other field there is: the part stays a DC source until OK, then becomes a
/// sine source on the same wire with the values both functions take, and
/// one Undo takes the whole OK back.
#[test]
fn a_function_chosen_in_properties_applies_with_ok_as_one_step() {
    let (mut editor, id, pin) = Editor::on_a_dc_source();
    let before = editor.state.model.schematic.document().clone();

    editor.click("Function");
    editor.click("Sinusoidal SIN");
    let draft = &editor.state.design.tabbed_property_dialog.draft;
    assert_eq!(draft.component_type, Some(ComponentType::VoltageSourceSin));
    assert!(
        draft.has_modifications(),
        "the change is the draft's to apply"
    );
    assert_eq!(
        editor.part(id),
        before.components[0],
        "the part is a DC source until OK"
    );

    editor.click("OK");
    assert!(!editor.state.design.tabbed_property_dialog.open);
    let sine = editor.part(id);
    assert_eq!(sine.kind, ComponentType::VoltageSourceSin);
    assert_eq!(
        (sine.name.as_str(), sine.pos),
        (before.components[0].name.as_str(), before.components[0].pos)
    );
    assert_eq!(sine.terminal_positions()[0].1, pin);
    let wired = editor.state.model.schematic.document().wires[0]
        .points
        .contains(&pin);
    assert!(wired, "the wire stays on the pin");
    let params = rspice_app_state::state::parse_params_string(&sine.params);
    assert_eq!(params.get("ac").map(String::as_str), Some("1"));
    assert_eq!(params.get("rs").map(String::as_str), Some("50"));
    assert_eq!(
        params.get("dc").map(String::as_str),
        Some("3.3"),
        "the DC level carries, as a sine has one: {params:?}"
    );

    assert!(editor.state.model.schematic.undo());
    assert_eq!(
        editor.state.model.schematic.document().components,
        before.components
    );
    assert!(!editor.state.model.schematic.can_undo(), "one step");
}

/// Apply leaves the editor open on what it wrote, so the next change can be
/// applied too.
#[test]
fn apply_can_be_pressed_again_after_the_next_change() {
    let (mut editor, id, _) = Editor::on_a_dc_source();
    for resistance in ["75", "90"] {
        let draft = &mut editor.state.design.tabbed_property_dialog.draft;
        draft.set_value("rs", PropertyValue::Expression(resistance.to_owned()));
        editor.pass(Vec::new());
        editor.click("Apply");
        let dialog = &editor.state.design.tabbed_property_dialog;
        assert!(dialog.open);
        assert_eq!(dialog.session_error, None, "after {resistance}");
        assert!(!dialog.draft.has_modifications());
        let params = rspice_app_state::state::parse_params_string(&editor.part(id).params);
        assert_eq!(params.get("rs").map(String::as_str), Some(resistance));
    }
}

/// Cancel leaves a function chosen in the dialog unapplied.
#[test]
fn a_function_chosen_in_properties_goes_with_cancel() {
    let (mut editor, id, _) = Editor::on_a_dc_source();
    let before = editor.part(id);

    editor.click("Function");
    editor.click("Sinusoidal SIN");
    editor.click("Cancel");

    assert!(!editor.state.design.tabbed_property_dialog.open);
    assert_eq!(editor.part(id), before);
    assert!(!editor.state.model.schematic.can_undo());
}

/// Choosing the part's own function again returns the draft to the part as
/// it stands: its level is back where the DC source keeps it and there is
/// nothing to apply.
#[test]
fn choosing_the_parts_own_function_again_leaves_nothing_to_apply() {
    let (mut editor, _, _) = Editor::on_a_dc_source();
    let opened = editor
        .state
        .design
        .tabbed_property_dialog
        .draft
        .values
        .clone();

    editor.click("Function");
    editor.click("Sinusoidal SIN");
    editor.click("Function");
    editor.click("DC / AC");

    let draft = &editor.state.design.tabbed_property_dialog.draft;
    assert_eq!(draft.component_type, Some(ComponentType::VoltageSource));
    assert!(!draft.has_modifications(), "{:?}", draft.values);
    assert_eq!(draft.values.get("dc"), opened.get("dc"));
}

/// Changing only what a follower is in its Properties (its name and series
/// resistance) keeps it following, however the dialog respells the drive it
/// shows on the way back: `3m` returns as `0.003`, a field at its default
/// returns empty, and a PWL stimulus's empty list returns as the list the
/// field shows. None of that is an edit of the drive.
#[test]
fn a_properties_edit_of_a_followers_own_fields_keeps_it_following() {
    use rspice_app_state::state::parse_params_string;
    use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
    use rspice_app_state::state::stimulus_library::follow::is_source_field;

    for (kind, params) in [
        (ComponentType::VoltageSourceSin, "va=3m freq=1k td=0"),
        (ComponentType::VoltageSourcePwl, ""),
    ] {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut state = AppState::default();
        let mut stimulus = StimulusDefinition::new("drive", kind).expect("a stimulus");
        stimulus.params = params.to_owned();
        let followed = stimulus.id();
        state
            .model
            .workspace
            .content
            .stimulus_library
            .insert(stimulus.clone())
            .expect("the library takes it");
        let id = state.model.schematic.add_component(kind, Point::origin());
        let placed = |state: &AppState| {
            state
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == id)
                .cloned()
                .expect("the follower stands")
        };
        {
            let source = state
                .model
                .schematic
                .document_mut_for_test()
                .components
                .iter_mut()
                .find(|component| component.id == id)
                .expect("the placed source");
            stimulus.use_on(source).expect("it follows");
        }
        state.model.schematic.clear_undo_history();

        state.open_property_editor(id);
        let draft = &mut state.design.tabbed_property_dialog.draft;
        draft.set_value("name", PropertyValue::String("VDRIVE".to_owned()));
        draft.set_value("rs", PropertyValue::Expression("5".to_owned()));
        let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
            render_property_dialog(ctx, &mut state);
        });
        let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Enter)]), |ctx| {
            render_property_dialog(ctx, &mut state);
        });

        assert!(
            !state.design.tabbed_property_dialog.open,
            "{kind:?}: {:?}",
            state.design.tabbed_property_dialog.draft.commit_error
        );
        let source = placed(&state);
        assert_eq!(source.name, "VDRIVE", "{kind:?}");
        assert_eq!(
            source.follows,
            Some(followed),
            "{kind:?}: {:?}",
            state.prompt_text()
        );
        assert_eq!(source.value, "", "{kind:?}: a follower holds no drive");
        let own = parse_params_string(&source.params);
        assert_eq!(own.get("rs").map(String::as_str), Some("5"), "{kind:?}");
        assert!(
            own.keys().all(|key| is_source_field(key)),
            "{kind:?}: only its own fields stay on it: {own:?}"
        );
    }
}
