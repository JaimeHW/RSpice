//! File ▸ Export ▸ Netlist. The export writes the deck the run executes, with
//! every enabled analysis's card and its Verilog-A beside it, so the file runs
//! in the CLI as the design runs here. With a deck in front of the Netlist
//! workspace it writes a copy of that deck instead. It records in the
//! model's Console, and a refusal is prompted on the session's status bar.

use std::sync::{Arc, Mutex, mpsc};

use super::netlist_export::record_netlist_warnings_in;
use crate::diagnostics::{LogSeverity, LogSource};
use crate::simulation::controller::prepared_run::ExportModelCheck;
use crate::workbench::app_state::Model;
use crate::workbench::workflows::export_workflow::{ExportWorkflowIo, SaveDialogConfig};
use crate::workbench::{MessageCatalog, MessageId, WorkbenchSession};

/// The checks of exported netlists against the models Run reads, each made
/// away from the frame, until the frame loop records what it found
/// ([`land_export_model_checks`]).
#[derive(Debug, Clone, Default)]
pub struct ExportModelChecks(Vec<Arc<Mutex<mpsc::Receiver<Option<String>>>>>);

impl ExportModelChecks {
    /// Whether no check is being made.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Make `check` away from the frame: it flattens the deck, which on a
    /// large design takes seconds. Where there are no threads, in the
    /// browser, it is made now.
    fn start(&mut self, check: ExportModelCheck) {
        let (sender, refusal) = mpsc::channel();
        self.0.push(Arc::new(Mutex::new(refusal)));
        rspice_app_services::workbench::platform::spawn_or_inline(move || {
            let _ = sender.send(check.run_refusal());
        });
    }

    /// What the checks that ended since the last call found, in the order
    /// their exports were made: what Run refuses in each deck, if anything.
    fn take_landed(&mut self) -> Vec<Option<String>> {
        let mut landed = Vec::new();
        self.0.retain(|check| {
            let Ok(check) = check.lock() else {
                return false;
            };
            match check.try_recv() {
                Ok(refusal) => {
                    landed.push(refusal);
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => false,
            }
        });
        landed
    }
}

/// Check the deck an export wrote against the models Run reads, away from
/// the frame; or, where the check cannot be made, say in the Console why
/// the export did not check them.
fn check_exported_models(
    model: &mut Model,
    checks: &mut ExportModelChecks,
    check: Result<ExportModelCheck, String>,
    messages: MessageCatalog,
) {
    match check {
        Ok(check) => checks.start(check),
        Err(why) => {
            model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                messages.format(MessageId::NetlistExportNotChecked, &[("reason", &why)]),
            );
        }
    }
}

/// Say in a warning notice what the checks of exported netlists that have
/// ended found: what Run refuses in a deck, in Run's words. The file was
/// written; it will not run as it stands.
pub fn land_export_model_checks(
    model: &mut Model,
    checks: &mut ExportModelChecks,
    messages: MessageCatalog,
) {
    for reason in checks.take_landed().into_iter().flatten() {
        model.report_warning(
            messages.text(MessageId::NetlistExportWillNotRunTitle),
            reason,
        );
    }
}

/// Export a copy of `deck` as it is in the editor, edits not yet saved
/// included, to the file the reader picks: in the deck's own encoding and
/// line separators, its include lines as written. The deck itself stays
/// where it is and keeps its file.
pub fn action_export_deck_with_io(
    model: &mut Model,
    deck: &crate::workbench::documents::deck_files::OpenDeck,
    io: &(impl ExportWorkflowIo + ?Sized),
    messages: MessageCatalog,
) {
    let failed = messages.text(MessageId::NetlistDeckExportFailed);
    let file = &deck.root;
    let name = file.name();
    let extension = std::path::Path::new(&name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("cir")
        .to_owned();
    let bytes = match file.encoding.encode(&file.line_ending.write(&file.text)) {
        Ok(bytes) => bytes,
        Err(error) => {
            model.report_failure(failed, error);
            return;
        }
    };
    let picked = io.show_save_dialog(SaveDialogConfig {
        title: &messages.text(MessageId::NetlistExportDeckTitle),
        default_name: &name,
        filter_name: &messages.text(MessageId::NetlistDeckFilter),
        filter_extensions: &[extension.as_str()],
    });
    let mut path = match picked {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(error) => {
            model.report_failure(failed, error);
            return;
        }
    };
    crate::io::file_exchange::ensure_file_extension(&mut path, &extension);
    let written = io
        .observe_destination(&path)
        .and_then(|destination| io.write_bytes_file_observed(&destination, &bytes, "text/plain"));
    match written {
        Ok(()) => {
            model.record(
                LogSeverity::Info,
                LogSource::Studio,
                crate::workbench::workflows::export_workflow::export_completion_message(
                    &messages.text(MessageId::NetlistExportedDeck),
                    &path,
                    None,
                    io,
                ),
            );
        }
        Err(error) => model.report_failure(failed, error),
    }
}

pub fn action_export_netlist_with_io(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    checks: &mut ExportModelChecks,
    io: &(impl ExportWorkflowIo + ?Sized),
) {
    // The deck the run executes, with every enabled analysis's card, so the
    // file runs in the CLI as the design runs here.
    let messages = wb.messages();
    let failed = messages.text(MessageId::NetlistExportFailedTitle);
    if model.schematic.document().components.is_empty() {
        wb.prompt(messages.text(MessageId::NetlistExportNoCircuit));
        return;
    }
    let exported =
        match crate::simulation::controller::SimulationController::prepare_design_netlist_for_export(
            model,
        ) {
            Ok(exported) => exported,
            Err(error) => {
                model.report_failure(failed, error.to_string());
                return;
            }
        };
    record_netlist_warnings_in(model, exported.warnings.clone());
    // Where a saved file cannot be opened again, a netlist that names its
    // Verilog-A sources beside it is refused before the file is asked for.
    if !io.saved_paths_are_reopenable() {
        match super::netlist_compat::spice_export(
            &exported.netlist,
            &model.workspace,
            &exported.model_library_veriloga,
            "netlist",
        ) {
            Ok(export) if export.sources.is_empty() => {}
            Ok(_) => {
                model.report_failure(
                    failed,
                    messages.text(MessageId::NetlistExportVerilogANeedsZip),
                );
                return;
            }
            Err(error) => {
                model.report_failure(failed, error);
                return;
            }
        }
    }
    let extension = "spice";
    let default_name = format!("{}.{extension}", model.export_file_stem("circuit"));
    let filter_name = messages.text(MessageId::NetlistNetlistFilter);

    match io.show_save_dialog(SaveDialogConfig {
        title: &messages.text(MessageId::NetlistExportNetlistTitle),
        default_name: &default_name,
        filter_name: &filter_name,
        filter_extensions: &[extension],
    }) {
        Ok(Some(mut path)) => {
            crate::io::file_exchange::ensure_file_extension(&mut path, extension);

            // The deck names its sources relative to where it was saved, so
            // only now can it be written.
            let deck_stem = path
                .file_stem()
                .map_or_else(|| "netlist".into(), |stem| stem.to_string_lossy());
            let export = match super::netlist_compat::spice_export(
                &exported.netlist,
                &model.workspace,
                &exported.model_library_veriloga,
                &deck_stem,
            ) {
                Ok(export) => export,
                Err(error) => {
                    model.report_failure(failed, error);
                    return;
                }
            };
            let (netlist_content, sources) = (export.netlist, export.sources);
            if !sources.is_empty() && !io.saved_paths_are_reopenable() {
                model.report_failure(
                    failed,
                    messages.text(MessageId::NetlistExportVerilogANeedsZip),
                );
                return;
            }
            let folder = path.parent().map(std::path::Path::to_path_buf);
            let export = io
                .observe_destination(&path)
                .and_then(|destination| io.write_text_file_observed(&destination, &netlist_content))
                .and_then(|()| {
                    sources.iter().try_for_each(|source| {
                        let target = folder
                            .as_deref()
                            .unwrap_or(std::path::Path::new(""))
                            .join(&source.relative_path);
                        let destination = io.observe_destination(&target)?;
                        io.write_text_file_observed(&destination, &source.content)
                    })
                });
            match export {
                Ok(()) => {
                    let detail = (!sources.is_empty()).then(|| {
                        messages.counted(
                            sources.len(),
                            MessageId::NetlistExportVerilogABesideSingular,
                            MessageId::NetlistExportVerilogABeside,
                        )
                    });
                    model.record(
                        LogSeverity::Info,
                        LogSource::Studio,
                        crate::workbench::workflows::export_workflow::export_completion_message(
                            &filter_name,
                            &path,
                            detail,
                            io,
                        ),
                    );
                    // Written as a netlister writes one, models left to the
                    // simulator; what Run refuses in it is said in Run's
                    // words once the check, away from the frame, has ended.
                    check_exported_models(model, checks, exported.model_check, messages);
                }
                Err(e) => model.report_failure(failed, e.to_string()),
            }
        }
        Ok(None) => {
            // User cancelled - no message needed
        }
        Err(e) => model.report_failure(failed, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the deck's libraries cannot be read, as in the browser, the
    /// export says in the Console that it did not check the deck against the
    /// models Run reads, and why, and makes no check.
    #[test]
    fn an_export_that_cannot_check_its_models_says_why() {
        let mut model = Model::session_start();
        let mut checks = ExportModelChecks::default();
        let why = "In the browser, the files this deck reads have not been imported";
        let from = model.log_buffer.entries().count();
        check_exported_models(
            &mut model,
            &mut checks,
            Err(why.to_owned()),
            MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        );
        assert!(checks.is_empty(), "no check is made");
        let said = model
            .log_buffer
            .entries()
            .skip(from)
            .map(|entry| (entry.severity, entry.message.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            said,
            [(
                LogSeverity::Warning,
                format!("Not checked against Run: {why}")
            )]
        );
    }
}
