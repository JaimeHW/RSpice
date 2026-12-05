//! The name File ▸ Export suggests for a drawing of the design: the name its
//! netlist is suggested under, with the sheet where it is one of several and
//! the pages where a range of them is exported.

use crate::workbench::app::veriloga_flow_tests::User;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_hardcopy::workbench::hardcopy::commands::HardcopyCommand;
use rspice_app_services::workbench::workflows::export_workflow::{
    ExportWorkflowIo, SaveDialogConfig,
};
use std::cell::RefCell;
use std::rc::Rc;

/// A save dialog that keeps each name it is asked to suggest, and is
/// cancelled, so nothing is written.
#[derive(Clone, Default)]
struct Suggestions(Rc<RefCell<Vec<String>>>);

impl ExportWorkflowIo for Suggestions {
    fn show_save_dialog(
        &self,
        config: SaveDialogConfig<'_>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        self.0.borrow_mut().push(config.default_name.to_owned());
        Ok(None)
    }

    fn write_text_file(&self, _path: &std::path::Path, _contents: &str) -> Result<(), String> {
        Err("the save dialog was cancelled".to_owned())
    }

    fn write_waveform_csv(
        &self,
        _dataset: &rspice_app_services::io::WaveformDataset,
        _path: &std::path::Path,
    ) -> Result<(), String> {
        Ok(())
    }
}

impl Suggestions {
    fn last(&self) -> String {
        self.0
            .borrow()
            .last()
            .cloned()
            .expect("a save dialog opened")
    }
}

/// The opamp example in a new project, one of its parts on a second sheet
/// when `two_sheets`.
fn opamp(two_sheets: bool) -> User {
    use rspice_app_state::state::SheetDefinition;
    let mut app = crate::RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Design);
    rspice_app_state::workbench::examples::load_example(
        "Opamp Inverting Amplifier",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    if two_sheets {
        // A sheet holds objects by id across kinds, so no two may share one.
        let document = app.state.model.schematic.document_mut_for_test();
        for (index, wire) in document.wires.iter_mut().enumerate() {
            wire.id = 1000 + index as u64;
        }
        for (index, label) in document.net_labels.iter_mut().enumerate() {
            label.id = 2000 + index as u64;
        }
        for (index, junction) in document.junctions.iter_mut().enumerate() {
            junction.id = 3000 + index as u64;
        }
        app.state.model.schematic.recalculate_runtime_state();
        app.state.sync_active_schematic_to_workspace();
        let document = app.state.model.schematic.document();
        let ids = document
            .components
            .iter()
            .map(|component| component.id)
            .chain(document.wires.iter().map(|wire| wire.id))
            .chain(document.net_labels.iter().map(|label| label.id))
            .chain(document.junctions.iter().map(|junction| junction.id))
            .collect::<Vec<_>>();
        let moved = document.components[0].id;
        let key = app
            .state
            .model
            .workspace
            .content
            .active_schematic_reference()
            .key();
        let designs = &mut app.state.model.workspace.content.design_management;
        let first = designs
            .bootstrap_for_cell_view(&key, "Sheet 1", ids)
            .unwrap();
        let catalog = designs.sheet_catalog_mut(&key).unwrap();
        let second = catalog
            .create_sheet(
                SheetDefinition {
                    name: "Sheet 2".to_owned(),
                },
                Some(first),
            )
            .unwrap();
        catalog
            .assign_objects(catalog.revision(), second, [moved])
            .unwrap();
        catalog.set_active(first).unwrap();
        app.state.sync_active_schematic_to_workspace();
    }
    let mut user = User::new(app);
    user.settle();
    user
}

/// File ▸ Export ▸ Image or PDF, waited out until its preview stands.
fn open_export(user: &mut User) {
    user.app
        .execute_command_key(HardcopyCommand::ExportActiveView.key());
    user.wait_for("the export dialog", |app| {
        let dialog = &app.state.hardcopy.hardcopy;
        dialog.open && !dialog.busy && dialog.preview.is_some()
    });
}

/// The name the export's Save… suggests.
fn suggested_by_save(user: &mut User, suggestions: &Suggestions) -> String {
    user.app.export_workflow_io = Box::new(suggestions.clone());
    user.settle();
    user.click("Save\u{2026}");
    user.wait_for("the save dialog", |app| !app.state.hardcopy.hardcopy.busy);
    suggestions.last()
}

/// The image of a design is suggested under the name its netlist is: the
/// cell, where the export suggested the library, cell and view
/// ("user-top-schematic.pdf") against the netlist's "top.spice". One sheet of
/// several adds the sheet's name, as KiCad names a sheet's plot.
#[test]
fn a_drawing_is_suggested_under_its_netlists_name() {
    let suggestions = Suggestions::default();
    let mut user = opamp(false);
    user.app.export_workflow_io = Box::new(suggestions.clone());
    user.app
        .execute_command_key(SourceCommand::ExportNetlist.key());
    user.settle();
    let netlist = suggestions.last();
    let design = netlist.strip_suffix(".spice").expect("a SPICE netlist");
    open_export(&mut user);
    assert_eq!(
        suggested_by_save(&mut user, &suggestions),
        format!("{design}.pdf")
    );

    let mut user = opamp(true);
    open_export(&mut user);
    assert_eq!(
        suggested_by_save(&mut user, &suggestions),
        format!("{design}-Sheet-1.pdf"),
        "one sheet of two"
    );
}

/// Every sheet together is the design, suggested under its name, and a range
/// of the pages adds them: the second page of two alone is "top-page-2.pdf",
/// where it was suggested under the name of the file holding both.
#[test]
fn a_range_of_pages_is_suggested_with_its_pages() {
    let suggestions = Suggestions::default();
    let mut user = opamp(true);
    user.app.export_workflow_io = Box::new(suggestions.clone());
    user.app
        .execute_command_key(SourceCommand::ExportNetlist.key());
    user.settle();
    let netlist = suggestions.last();
    let design = netlist.strip_suffix(".spice").expect("a SPICE netlist");
    open_export(&mut user);
    user.click("This sheet");
    user.click("Every sheet");
    user.wait_for("every sheet", |app| {
        let dialog = &app.state.hardcopy.hardcopy;
        !dialog.busy
            && dialog
                .preview_plan
                .as_ref()
                .is_some_and(|plan| plan.pagination().pages().len() == 2)
    });
    assert_eq!(
        suggested_by_save(&mut user, &suggestions),
        format!("{design}.pdf"),
        "every sheet"
    );

    user.app.state.hardcopy.hardcopy.page_range = Some((2, 2));
    user.app.state.hardcopy.hardcopy.refresh_preview();
    user.wait_for("the second page alone", |app| {
        let dialog = &app.state.hardcopy.hardcopy;
        !dialog.busy
            && dialog
                .preview_plan
                .as_ref()
                .is_some_and(|plan| plan.pagination().pages().len() == 1)
    });
    assert_eq!(
        suggested_by_save(&mut user, &suggestions),
        format!("{design}-page-2.pdf"),
        "pages 2 to 2"
    );
}
