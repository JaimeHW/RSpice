//! The netlist transfer forms drawn through the application's context.

use rspice_app_code::workbench::surfaces::netlist::transfer::export_generated_dialog_window;

/// A refusal is one line in the footer beside Cancel and Export…: the
/// netlist that could not be generated used to say so in two.
#[test]
fn every_refusal_is_one_footer_line() {
    use rspice_app_state::state::GenerationRefusal;
    let refused = |observed: &str| GenerationRefusal::Refused {
        input: None,
        observed: observed.to_owned(),
        required: None,
        remedy: None,
    };
    let refusals = [
        (
            "'blank' has no parts yet, so there is nothing to export.",
            Some(GenerationRefusal::NothingToNetlist {
                cell: "blank".to_owned(),
            }),
            None,
        ),
        ("unresolved model", Some(refused("unresolved model")), None),
        ("No netlist has been generated yet.", None, None),
        (
            "The file could not be written: access is denied.",
            None,
            Some("The file could not be written: access is denied."),
        ),
    ];
    for (refusal, generation_refusal, export_error) in refusals {
        let mut app = crate::workbench::RSpiceApp::test_instance();
        app.state.code.netlist.export_dialog.open = true;
        app.state.code.netlist.export_dialog.error = export_error.map(str::to_owned);
        app.state.model.netlist_artifacts.generation_refusal = generation_refusal;
        let painted = rspice_app_workbench::ui::widgets::painted_runs::painted_runs(
            egui::vec2(1440.0, 900.0),
            rspice_app_workbench::ui::tokens::Mode::Light,
            3,
            |ctx| {
                export_generated_dialog_window(ctx, &mut crate::workbench::features::cx(&mut app))
            },
        );
        let line = painted
            .rect_of("Source map")
            .expect("the Source map option")
            .height();
        let rect = painted
            .rect_of(refusal)
            .unwrap_or_else(|| panic!("{refusal} is painted"));
        assert!(
            rect.height() < 1.5 * line,
            "{refusal:?} is {} tall, a line is {line}",
            rect.height()
        );
    }
}

/// A save picker that keeps the name it was asked to suggest, and is
/// cancelled.
#[derive(Clone, Default)]
struct CancelsPicker(std::sync::Arc<std::sync::Mutex<Option<String>>>);

impl rspice_app_services::workbench::workflows::export_workflow::ExportWorkflowIo
    for CancelsPicker
{
    fn show_save_dialog(
        &self,
        config: rspice_app_services::workbench::workflows::export_workflow::SaveDialogConfig<'_>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        *self.0.lock().expect("the picker's name") = Some(config.default_name.to_owned());
        Ok(None)
    }

    fn write_text_file(&self, _path: &std::path::Path, _contents: &str) -> Result<(), String> {
        panic!("a cancelled picker writes nothing")
    }

    fn write_waveform_csv(
        &self,
        _dataset: &rspice_app_services::io::WaveformDataset,
        _path: &std::path::Path,
    ) -> Result<(), String> {
        panic!("a cancelled picker writes nothing")
    }
}

/// Cancelling the file picker leaves the dialog as it was: still open, its
/// choices kept, and no error in its footer or anywhere else. The picker
/// suggested a file named after the design.
#[test]
fn cancelling_the_export_picker_leaves_the_dialog_as_it_was() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;
    use rspice_app_code::workbench::code::commands::SourceCommand;
    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "Opamp Inverting Amplifier",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    let picker = CancelsPicker::default();
    app.export_workflow_io = Box::new(picker.clone());
    let mut replay = Replay::of(app);
    replay
        .app
        .state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Netlist);
    replay.frames(Vec::new());
    replay.app.state.code.generated.wait_for_generated_deck();
    replay.frames(Vec::new());
    assert!(
        replay
            .app
            .state
            .model
            .netlist_artifacts
            .generated_document
            .is_some(),
        "the opamp's netlist is built"
    );
    replay
        .app
        .execute_command_key(SourceCommand::ExportNetlist.key());
    replay.frames(Vec::new());
    let dialog = replay.app.state.code.netlist.export_dialog.clone();
    assert!(dialog.open, "Export netlist opens the dialog");
    let notices = replay.app.state.model.notices.take().len();

    replay.click("Export\u{2026}", Role::Button);

    let after = &replay.app.state.code.netlist.export_dialog;
    assert!(after.open, "the dialog stays open");
    assert_eq!(after.error, None, "the footer says nothing went wrong");
    assert_eq!(
        (after.bundle_dependencies, after.include_source_map),
        (dialog.bundle_dependencies, dialog.include_source_map),
        "its choices are kept"
    );
    assert_eq!(
        replay.app.state.model.notices.take().len(),
        notices,
        "no notice says the export failed"
    );
    assert_eq!(
        picker.0.lock().expect("the picker's name").clone(),
        Some(format!(
            "{}.spice",
            replay.app.state.model.export_file_stem("circuit")
        )),
        "the picker suggests the design's name"
    );
}
