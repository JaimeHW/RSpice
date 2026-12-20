//! Prepare and export a saved native project without starting the application.

mod export;
mod input;
mod prepare;

use super::publish::{
    self,
    destinations::{self, Role},
};
use crate::{
    abort,
    cli::{CliError, Config, ProjectNetlistArgs, map_atomic_output_error},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub(crate) fn execute(
    args: ProjectNetlistArgs,
    config: &Config,
    quiet: bool,
) -> Result<(), CliError> {
    abort::install_interrupt_handler();
    if super::is_stdin(&args.output) || super::is_stdin(&args.project) {
        return Err(CliError::InvalidArgument {
            message: "Native projects and output decks need file paths".into(),
            suggestion: Some("Use --summary - for JSON on stdout".into()),
        });
    }
    let path = std::path::absolute(&args.project).map_err(|source| CliError::InputReadError {
        path: args.project.clone(),
        source,
    })?;
    let invalid = |message| CliError::ProjectInput {
        path: args.project.clone(),
        message,
    };
    let mut input = input::load(&path, config)?;
    let prepared = prepare::prepare(&mut input.file, &args, config);
    if abort::reason().is_some() {
        return Err(CliError::Interrupted);
    }
    let prepared = prepared?;
    let exported =
        export::relocate(&input.file.workspace, &prepared, &args.output).map_err(invalid)?;
    let requested = exported.deck.len();
    let limit = config.resources.limits().max_netlist_bytes;
    if requested > limit {
        return Err(CliError::ResourceLimit {
            path: args.output,
            source: rspice_core::ResourceLimitError {
                resource: rspice_core::ResourceKind::NetlistBytes,
                requested,
                limit,
            },
        });
    }
    let summary = args.summary.unwrap_or_else(|| {
        let mut path = args.output.as_os_str().to_owned();
        path.push(".json");
        PathBuf::from(path)
    });
    let stdout = super::is_stdin(&summary);
    let outputs: Vec<_> = exported
        .files
        .keys()
        .chain([&args.output])
        .chain((!stdout).then_some(&summary))
        .map(|path| (Role::RESULT, path.as_path()))
        .collect();
    let (destinations, _scope) = destinations::begin(&outputs, &[])?;
    destinations.protect_inputs(config, &path)?;
    for source in prepared
        .sources
        .iter()
        .chain(prepared.origins.model_sources.iter().map(|(path, _)| path))
    {
        destinations.protect_inputs(config, source)?;
    }
    for dependency in prepared.snapshot.sealed_source_dependencies() {
        destinations.protect_inputs(config, dependency.resolved_path())?;
        destinations.protect_inputs(config, dependency.resolution().resolved())?;
    }
    for (library, _) in &input.library_files {
        destinations.protect_inputs(config, library)?;
    }
    for bundle in input.file.workspace.project_sources.iter_bundles() {
        if let Some(main) = bundle.file_path(path.parent()) {
            destinations.protect_inputs(config, &main)?;
            // Unlike the application we have no editor reconciliation step.
            // Read-only exports must never silently use a stale file-backed bundle.
            return Err(invalid(format!(
                "Embed HDL source '{}' in the project before export",
                main.display()
            )));
        }
    }
    destinations.finish()?;
    let receipt = export::summary(&prepared, &exported, &path, &input, &args.output);
    if abort::reason().is_some() {
        return Err(CliError::Interrupted);
    }
    let mut directories = NewDirectories::default();
    let transaction = publish::begin()?;
    for (source, text) in &exported.files {
        directories.create_below(&args.output, source)?;
        stage(source, text)?;
    }
    stage(&args.output, &exported.deck)?;
    if !stdout {
        publish::set_manifest(&summary, |writer| {
            serde_json::to_writer_pretty(&mut *writer, &receipt)
                .map_err(|error| CliError::output_json_error(&summary, error))?;
            writeln!(writer).map_err(|error| CliError::output_error(&summary, error))
        })
        .map_err(|error| map_atomic_output_error(&summary, error))?;
    }
    if abort::finish().is_some() {
        return Err(CliError::Interrupted);
    }
    transaction.commit_reports(|| {
        if stdout {
            crate::console::json(&receipt, true)
        } else if quiet {
            Ok(())
        } else {
            crate::console::line(format_args!(
                "Exported {} to {}",
                prepared.projection.root().key(),
                args.output.display()
            ))
        }
    })?;
    directories.0.clear();
    Ok(())
}

fn stage(path: &Path, text: &str) -> Result<(), CliError> {
    publish::artifact(path, |writer| {
        writer
            .write_all(text.as_bytes())
            .map_err(|error| CliError::output_error(path, error))
    })
    .map_err(|error| map_atomic_output_error(path, error))
}

fn sha256(source: &str) -> String {
    format!("{:x}", Sha256::digest(source.as_bytes()))
}

// Create only the deck-relative HDL subdirectories. Refuse links in this
// automatically derived tree, and remove new empty folders after rollback.
#[derive(Default)]
struct NewDirectories(Vec<PathBuf>);

impl NewDirectories {
    fn create_below(&mut self, deck: &Path, file: &Path) -> Result<(), CliError> {
        let root = deck.parent().unwrap_or(Path::new(""));
        let mut folder = root.to_owned();
        let relative = file.strip_prefix(root).expect("deck-relative sidecar");
        for part in relative.parent().unwrap().components() {
            folder.push(part);
            let write_error = |error| CliError::output_error(&folder, error);
            match std::fs::create_dir(&folder) {
                Ok(()) => self.0.push(folder.clone()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let metadata = std::fs::symlink_metadata(&folder).map_err(write_error)?;
                    if !metadata.is_dir() || metadata.is_symlink() {
                        return Err(write_error(std::io::Error::other(
                            "Expected an HDL source folder without links",
                        )));
                    }
                }
                Err(error) => return Err(write_error(error)),
            }
        }
        Ok(())
    }
}

impl Drop for NewDirectories {
    fn drop(&mut self) {
        for folder in self.0.iter().rev() {
            let _ = std::fs::remove_dir(folder);
        }
    }
}
