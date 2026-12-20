//! Resolve saved dependencies without opening an editable project or acquiring library locks.

use crate::cli::{CliError, Config};
use rspice_design::library::folder::{HostPlatform, RootTable};
use rspice_project::{ProjectFile, library_folder::read_library_folder, persistence::ProjectBytes};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub(super) struct Input {
    pub file: ProjectFile,
    pub sha256: String,
    pub library_files: Vec<(PathBuf, String)>,
}

pub(super) fn load(path: &Path, config: &Config) -> Result<Input, CliError> {
    let invalid = |message| CliError::ProjectInput {
        path: path.to_owned(),
        message,
    };
    let io = |source| {
        super::super::input::map_error(
            rspice_core::netlist::ParseError::Io(source).into(),
            path,
            None,
        )
    };
    let source = File::open(path).map_err(io)?;
    let limit = config.resources.limits().max_netlist_bytes;
    let mut bytes = Vec::new();
    source
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() > limit {
        return Err(CliError::ResourceLimit {
            path: path.to_owned(),
            source: rspice_core::ResourceLimitError {
                resource: rspice_core::ResourceKind::NetlistBytes,
                requested: bytes.len(),
                limit,
            },
        });
    }
    let project = ProjectBytes::from_bytes(bytes).map_err(|error| invalid(error.to_string()))?;
    let sha256 = project.digest().to_string();
    let mut file = project
        .decode(Some(path))
        .map_err(|error| invalid(error.to_string()))?
        .file;
    file.workspace.project.path = Some(path.to_owned());
    if !file.unsaved_library_files.is_empty() || file.unsaved_model_edit.is_some() {
        return Err(invalid(
            "Save pending library and model edits before exporting".into(),
        ));
    }
    let mut library_files = vec![];
    let roots = RootTable {
        preferences: &file.path_variables,
        environment: &|name| {
            if config.isolated {
                None
            } else {
                std::env::var(name).ok()
            }
        },
    };
    for reference in file.libraries.references().cloned().collect::<Vec<_>>() {
        let folder = reference
            .path
            .resolve(path.parent(), &roots, HostPlatform::current())
            .map_err(|e| invalid(format!("Library '{}': {e}", reference.name)))?;
        let read = read_library_folder(&folder).map_err(|error| {
            invalid(format!(
                "Library '{}': {}: {error:?}",
                reference.name,
                folder.display()
            ))
        })?;
        if read.manifest.record.id != reference.id || read.manifest.record.name != reference.name {
            return Err(invalid(format!(
                "{} does not hold the expected library '{}'",
                folder.display(),
                reference.name
            )));
        }
        for (member, outcome) in read.files() {
            let source = folder.join(member.relative_path());
            let (revision, _) =
                outcome.map_err(|error| invalid(format!("{}: {error:?}", source.display())))?;
            library_files.push((source, revision.digest.to_string()));
        }
        file.workspace
            .insert_library_image(&mut file.libraries, &read.image(), true)
            .map_err(invalid)?;
    }
    if !library_files.is_empty() {
        for schematic in file.workspace.schematic_buffers.values_mut() {
            schematic.revalidate_instance_bindings(file.libraries.catalog());
        }
    }
    if !config.isolated
        && let Some(context) = &mut file.execution_context
    {
        let errors = context.read_path_variables(&file.path_variables);
        if !errors.is_empty() {
            return Err(invalid(errors.join("\n")));
        }
    }
    Ok(Input {
        file,
        sha256,
        library_files,
    })
}
