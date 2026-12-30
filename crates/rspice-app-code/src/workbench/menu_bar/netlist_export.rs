//! Netlist menu actions.
//!
//! The Netlist workspace's export of the Generated netlist: the deck Run
//! runs, written as File ▸ Export ▸ Netlist writes it, alone with its
//! Verilog-A beside it or in a .zip with every file it reads. And what the
//! deck's builds record beside it.

use std::path::PathBuf;

use super::netlist_actions::{
    ExportModelChecks, SpiceDeckSave, check_exported_models, record_written_deck, write_spice_deck,
};
use crate::diagnostics::{LogSeverity, LogSource};
use crate::io::deck_bundle::{
    BundledFile, DataFile, IncludedFile, build_deck_bundle, bundled_files,
};
use crate::workbench::app_state::Model;
use crate::workbench::surfaces::netlist::generation::{GeneratedBuilds, GeneratedDeckFiles};
use crate::workbench::workflows::export_workflow::{ExportWorkflowIo, SaveDialogConfig};
use crate::workbench::{MessageCatalog, MessageId};

/// How the Generated netlist leaves the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedExport {
    /// The deck, with its Verilog-A beside it.
    Deck,
    /// A .zip of the deck and every file it reads, with the source map when
    /// it is asked for.
    Bundle { source_map: bool },
}

/// Export the Generated netlist shown, as `export` says, to the file the
/// reader picks, named after the design unless they name it otherwise.
/// None when the reader cancelled the picker; why nothing was written when
/// it could not be, which the caller shows where the export was asked for.
pub fn export_generated_netlist(
    model: &mut Model,
    checks: &mut ExportModelChecks,
    builds: &GeneratedBuilds,
    export: GeneratedExport,
    io: &(impl ExportWorkflowIo + ?Sized),
    messages: MessageCatalog,
) -> Result<Option<PathBuf>, String> {
    let (artifact, files) = shown_generated(model, builds)
        .ok_or_else(|| messages.text(MessageId::NetlistExportNotGenerated))?;
    let stem = model.export_file_stem("circuit");
    let check = files.model_check.clone();
    let written = match export {
        GeneratedExport::Deck => {
            let Some(written) = write_spice_deck(
                model,
                artifact.source(),
                &files.model_library_veriloga,
                files.read_in_place > 0,
                SpiceDeckSave {
                    title: &messages.text(MessageId::NetlistExportGeneratedTitle),
                    stem: &stem,
                },
                io,
                messages,
            )?
            else {
                return Ok(None);
            };
            record_written_deck(model, &written, io, messages);
            written.path
        }
        GeneratedExport::Bundle { source_map } => {
            // Known before the file is asked for.
            if let Err(unread) = &files.data_files {
                return Err(unread.clone());
            }
            let Some(mut path) = io.show_save_dialog(SaveDialogConfig {
                title: &messages.text(MessageId::NetlistExportGeneratedZipTitle),
                default_name: &format!("{stem}.zip"),
                filter_name: &messages.text(MessageId::NetlistZipFilter),
                filter_extensions: &["zip"],
            })?
            else {
                return Ok(None);
            };
            crate::io::file_exchange::ensure_file_extension(&mut path, "zip");
            let deck_stem = path.file_stem().map_or_else(
                || "netlist".to_owned(),
                |stem| stem.to_string_lossy().into_owned(),
            );
            let bundle = generated_bundle(model, artifact, files, &deck_stem, source_map)?;
            io.observe_destination(&path)
                .and_then(|destination| {
                    io.write_bytes_file_observed(&destination, &bundle, "application/zip")
                })
                .map_err(|error| error.to_string())?;
            model.record(
                LogSeverity::Info,
                LogSource::Studio,
                crate::workbench::workflows::export_workflow::export_completion_message(
                    &messages.text(MessageId::NetlistExportedNetlistAndIncludes),
                    &path,
                    None,
                    io,
                ),
            );
            path
        }
    };
    // What Run refuses in the deck is said in Run's words once the check,
    // away from the frame, has ended: the file was written all the same.
    check_exported_models(model, checks, check, messages);
    Ok(Some(written))
}

/// The Generated netlist shown and what its build read, when the page shows
/// one.
fn shown_generated<'a>(
    model: &'a Model,
    builds: &'a GeneratedBuilds,
) -> Option<(&'a crate::state::GeneratedArtifact, &'a GeneratedDeckFiles)> {
    let document = model.netlist_artifacts.generated_document.as_ref()?;
    Some((document.generated_artifact()?, builds.files_of(document)?))
}

/// The .zip of the Generated netlist `artifact` named `stem`: the deck as
/// File ▸ Export ▸ Netlist writes it, its Verilog-A, every file it includes,
/// every data file it reads, and its source map when `source_map` asks for
/// it.
fn generated_bundle(
    model: &Model,
    artifact: &crate::state::GeneratedArtifact,
    files: &GeneratedDeckFiles,
    stem: &str,
    source_map: bool,
) -> Result<Vec<u8>, String> {
    let export = rspice_app_runs::simulation::spice_export::spice_export(
        artifact.source(),
        &model.workspace,
        &files.model_library_veriloga,
        stem,
    )?;
    let stem = rspice_app_runs::simulation::spice_export::portable_name(stem);
    let deck_path = format!("{stem}.spice");
    let beside = export
        .sources
        .into_iter()
        .map(|source| BundledFile {
            path: source.relative_path,
            bytes: source.content.into_bytes(),
        })
        .collect::<Vec<_>>();
    let includes = files
        .includes
        .iter()
        .map(|include| IncludedFile {
            owner: include.owner_path(),
            line: include.directive_line(),
            path: include.resolved_path(),
            text: include.source(),
        })
        .collect::<Vec<_>>();
    let data = files.data_files.as_deref().map_err(String::clone)?;
    let (deck, included) = bundled_files(
        &export.netlist,
        None,
        &deck_path,
        &beside,
        &includes,
        bundled_data(data)?,
    )?;
    let mut members = beside;
    members.extend(included.into_iter().map(|(_, file)| file));
    let map = source_map.then(|| {
        serde_json::json!({
            "schema": "rspice-generated-source-map/v1",
            "deck": deck_path,
            "entries": artifact.source_map(),
        })
    });
    build_deck_bundle(&deck_path, &deck, &members, map.as_ref())
}

/// `files` as a bundle takes them: each by the file it was read from, and
/// one kept in memory by the path the deck names. Why one cannot be read.
fn bundled_data(
    files: &[rspice_simulation::data_files::DeckDataFile],
) -> Result<Vec<DataFile<'_>>, String> {
    files
        .iter()
        .map(|file| {
            Ok(DataFile {
                named: &file.path,
                path: file
                    .read_from
                    .as_deref()
                    .unwrap_or_else(|| std::path::Path::new(&file.path)),
                bytes: file.bytes()?,
            })
        })
        .collect()
}

/// The Generated netlist shown as a deck file named `stem`, and the
/// Verilog-A sources to write beside it, as Export writes them: what Save
/// netlist as a new deck writes.
pub fn generated_deck_file(
    model: &Model,
    builds: &GeneratedBuilds,
    stem: &str,
    messages: MessageCatalog,
) -> Result<rspice_app_runs::simulation::spice_export::NetlistExport, String> {
    let (artifact, files) = shown_generated(model, builds)
        .ok_or_else(|| messages.text(MessageId::NetlistExportNotGenerated))?;
    rspice_app_runs::simulation::spice_export::spice_export(
        artifact.source(),
        &model.workspace,
        &files.model_library_veriloga,
        stem,
    )
}

/// The deck file `deck` and every file it reads, its data files too, found
/// as a run finds them, as one .zip whose deck reads them wherever it is
/// unpacked: a file inside the deck's folder at its path there, any other
/// beside the deck by its name, and each line that names one rewritten in
/// the archived copy only.
pub fn deck_file_bundle(
    model: &Model,
    deck: &crate::workbench::documents::deck_files::DeckFiles,
) -> Result<Vec<u8>, String> {
    use crate::workbench::documents::deck_files::file_identity;
    let (expanded, resolved) = deck_file_includes(model, deck)?;
    let root = &deck.root;
    let beside = root.path.parent().filter(|_| !deck.is_stored());
    let mut data = rspice_simulation::data_files::deck_data_files(
        &expanded,
        beside,
        rspice_simulation::execution::run_memory::deck_limits(
            rspice_app_runs::simulation::controller::machine_memory(),
        ),
        &rspice_core::abort_signal::NoAbort,
    )
    .map_err(|error| error.to_string())?;
    for file in &mut data {
        file.read_from = file.read_from.as_deref().map(file_identity);
    }
    // One spelling of every path, so the deck's folder and the files its
    // include lines name compare as the files they are.
    let paths = resolved
        .iter()
        .map(|include| {
            (
                file_identity(include.owner_path()),
                file_identity(include.resolved_path()),
            )
        })
        .collect::<Vec<_>>();
    let includes = resolved
        .iter()
        .zip(&paths)
        .map(|(include, (owner, path))| IncludedFile {
            owner,
            line: include.directive_line(),
            path,
            text: include.source(),
        })
        .collect::<Vec<_>>();
    let folder = root.path.parent().map(file_identity);
    let name = rspice_app_runs::simulation::spice_export::portable_name(&root.name());
    let text = root.line_ending.write(&root.text);
    let (archived, files) = bundled_files(
        &text,
        folder.as_deref(),
        &name,
        &[],
        &includes,
        bundled_data(&data)?,
    )?;
    let files: Vec<_> = files.into_iter().map(|(_, file)| file).collect();
    build_deck_bundle(&name, &archived, &files, None)
}

/// The text of the deck file `deck` with every file it includes read in,
/// and those files, found as a run finds them.
#[cfg(not(target_arch = "wasm32"))]
fn deck_file_includes(
    model: &Model,
    deck: &crate::workbench::documents::deck_files::DeckFiles,
) -> Result<(String, Vec<rspice_core::netlist::ResolvedIncludeDependency>), String> {
    crate::workbench::documents::deck_files::expanded_with_dependencies(model, deck)
}

/// The browser keeps every deck as text, so no deck there includes a file.
#[cfg(target_arch = "wasm32")]
fn deck_file_includes(
    _model: &Model,
    deck: &crate::workbench::documents::deck_files::DeckFiles,
) -> Result<(String, Vec<rspice_core::netlist::ResolvedIncludeDependency>), String> {
    Ok((deck.root.text.to_string(), Vec::new()))
}

/// One Console line for a deck the reader asked for that could not be written:
/// what was asked, and every reason the generator gave.
pub fn netlist_failure_text(action: &str, reasons: &[String]) -> String {
    format!("{action} failed: {}", reasons.join("; "))
}

/// The shell's `record_netlist_warnings`, in the model's Console.
pub fn record_netlist_warnings_in(model: &mut Model, warnings: Vec<String>) {
    for warning in warnings {
        model.record(LogSeverity::Warning, LogSource::Studio, warning);
    }
}
