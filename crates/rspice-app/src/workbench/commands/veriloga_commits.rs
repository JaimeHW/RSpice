//! Committing the source feature's two Verilog-A forms, answered for its
//! requests: File > Import Verilog-A/AMS and New Verilog-A device…, and the
//! Verilog-A files Add model files brings in.
//!
//! The source feature makes the cells over the model and its own state
//! (app/dialogs/library). What it made is a cell view, which is a Design
//! document, so opening it reaches past the source feature. The shell does that
//! part here, in this order: it opens the view, brings Design forward, puts a
//! new device's starter receipt in front, and records what was made. The two
//! stay methods on the app so that the source feature's tests reach them the
//! way the shell's arms do.

use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::app::dialogs::library::{new_veriloga_device, veriloga_import};
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::state::CellViewRef;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::requests::VerilogAFileToImport;

impl RSpiceApp {
    /// Create the import form's cells and open the first in Design.
    pub(crate) fn commit_veriloga_import(&mut self) -> Result<CellViewRef, String> {
        let state = &mut self.state;
        let imported = veriloga_import::publish_veriloga_import(
            &mut state.model,
            &mut state.code.source_editing.veriloga,
        )?;
        // A cell view is a Design document; the first module opens there.
        state.open_workspace_view(imported.first.clone());
        state.workbench.activate(Workspace::Design);
        state.record(LogSeverity::Info, LogSource::Studio, imported.record);
        Ok(imported.first)
    }

    /// Make the cells of each Verilog-A file Add model files brought in, in
    /// the library its sheet chose. The Models page stays in front, the
    /// status line says what was made, and a notice which files were not
    /// added.
    pub(crate) fn import_veriloga_files(&mut self, files: Vec<VerilogAFileToImport>) {
        let state = &mut self.state;
        let mut made = Vec::new();
        let mut failed = Vec::new();
        for file in files {
            match veriloga_import::import_veriloga_file(
                &mut state.model,
                &mut state.code.source_editing.veriloga,
                &file,
            ) {
                Ok(imported) => {
                    state.record(
                        LogSeverity::Info,
                        LogSource::Studio,
                        imported.record.clone(),
                    );
                    made.push(imported.record);
                }
                Err(error) => {
                    let name = file.path.file_name().map_or_else(
                        || file.path.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                    failed.push((name, error));
                }
            }
        }
        rspice_app_models::workbench::models::model_files::report_not_added(
            &mut state.model,
            &failed,
        );
        if made.is_empty() {
            return;
        }
        // The sheet has just said on the status line which model files it
        // added; what the import made follows it there.
        let made = made.join(" ");
        let said = match state.workbench.prompt.take() {
            Some(added) => format!("{} {made}", added.text.trim_end()),
            None => made,
        };
        state.workbench.prompt(said);
    }

    /// Create the drafted device's cell and open its module in Design.
    pub(crate) fn commit_new_veriloga_device(&mut self) -> Result<CellViewRef, String> {
        let state = &mut self.state;
        let created = new_veriloga_device::publish_new_veriloga_device(
            &mut state.model,
            &mut state.code.new_veriloga_device,
            &mut state.code.source_editing.veriloga,
            &state.workbench.messages(),
        )?;
        // The module is a view of the cell, so it opens as a Design document.
        state.open_workspace_view(created.reference.clone());
        state.workbench.activate(Workspace::Design);
        state
            .code
            .source_editing
            .veriloga
            .compiles
            .keep_receipt(created.receipt);
        state.record(LogSeverity::Info, LogSource::Studio, created.record);
        Ok(created.reference)
    }
}
