//! Application adapters for portable project execution context.
//!
//! The project crate owns persisted data and validation. These
//! adapters capture workbench state and report host source availability.

use crate::state::model_library::{
    ModelLibrary, ModelLibraryManager, ModelSourceAuthority, ProjectDevices,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::state::model_library::{first_unreachable_source, is_foreign_platform_absolute_path};

use rspice_app_state::workbench::app_state::sim_setup::SimSetupState;
use rspice_project::{ProjectExecutionContext, ProjectModelLibrary};

/// Capture persisted execution inputs without storing editor or catalog-browser state.
pub fn capture_execution_context(
    simulation_plan: &SimSetupState,
    model_libraries: &ModelLibraryManager,
) -> Result<ProjectExecutionContext, String> {
    let mut context = ProjectExecutionContext::from_setup(
        simulation_plan.setup.clone(),
        // In the project's order, which is the order a run reads the files.
        model_libraries
            .catalog()
            .libraries()
            .map(ProjectModelLibrary::from)
            .collect(),
    )?;
    context.library_devices = model_libraries.catalog().devices().kept().to_vec();
    Ok(context)
}

/// Read `library` as a capture of the project checks it, before the project
/// keeps it: on the thread that made it, so that the window need not.
pub fn read_model_file_ahead(library: &ModelLibrary) {
    ProjectModelLibrary::from(library).read_ahead();
}

/// Restore editor/catalog state after the schema check and validation succeed.
pub fn restore_execution_context(
    mut context: ProjectExecutionContext,
) -> Result<(SimSetupState, ModelLibraryManager, Vec<String>), String> {
    let mut warnings = context.prepare_after_restore()?;
    context.validate()?;
    warnings.extend(model_source_warnings(&context.model_libraries));
    let mut manager = ModelLibraryManager::new();
    for library in context.model_libraries {
        manager.add_library(library.into_model_library());
    }
    manager.set_devices(ProjectDevices::keeping(context.library_devices)?);
    let mut simulation_plan = SimSetupState {
        setup: context.simulation_plan,
        session: Default::default(),
    };
    simulation_plan.prepare_after_restore();
    Ok((simulation_plan, manager, warnings))
}

#[cfg(not(target_arch = "wasm32"))]
fn model_source_warnings(libraries: &[ProjectModelLibrary]) -> Vec<String> {
    let mut warnings = Vec::new();
    for library in libraries {
        if library.source_authority != ModelSourceAuthority::External {
            continue;
        }
        let Some(path) = library.root_path.as_deref() else {
            continue;
        };
        if library.source_closure.is_empty() {
            warnings.push(format!(
                "Model file '{}' was saved with no copy of what it read; each run reads '{}' as it is then.",
                library.name,
                path.display()
            ));
            continue;
        }
        if is_foreign_platform_absolute_path(path)
            || library
                .source_closure
                .iter()
                .any(|source| is_foreign_platform_absolute_path(&source.path))
        {
            warnings.push(format!(
                "Model file '{}' is read from '{}', a path of another operating system. Locate the file on this computer before a run that reads it.",
                library.name,
                path.display()
            ));
            continue;
        }
        if library.source_closure.len() > 1 && library.source_edges.is_empty() {
            warnings.push(format!(
                "Model file '{}' was saved without saying which of its files includes which. Reload '{}' before a run that reads it.",
                library.name,
                path.display()
            ));
            continue;
        }
        if !library.source_edges.is_empty()
            && let Some(unreachable) =
                first_unreachable_source(path, &library.source_closure, &library.source_edges)
        {
            warnings.push(format!(
                "Model file '{}' was saved with '{}', which none of its files includes. Reload the file before a run that reads it.",
                library.name,
                unreachable.display()
            ));
            continue;
        }
        // A file not found is said once for the whole project, with
        // Locate…, by `Model::report_missing_model_files`.
        for source in &library.source_closure {
            if !source.path.is_file() {
                break;
            }
            match ModelLibraryManager::calculate_source_digest(&source.path) {
                Ok(actual_digest) if actual_digest == source.digest => {}
                Ok(_) => {
                    warnings.push(format!(
                        "Model file '{}' changed since it was added: '{}' is not what it was. Runs read it as it is now.",
                        library.name,
                        source.path.display()
                    ));
                    break;
                }
                Err(error) => {
                    warnings.push(format!(
                        "Model file '{}' reads '{}', which cannot be read ({error}). Locate the file before a run that reads it.",
                        library.name,
                        source.path.display()
                    ));
                    break;
                }
            }
        }
    }
    warnings
}

#[cfg(target_arch = "wasm32")]
fn model_source_warnings(libraries: &[ProjectModelLibrary]) -> Vec<String> {
    libraries
        .iter()
        .filter(|library| library.source_authority == ModelSourceAuthority::External)
        .filter_map(|library| {
            library.root_path.as_ref().map(|path| {
                format!(
                    "Model file '{}' is linked to '{}', which a browser cannot read. Add the file again here before a run that reads it.",
                    library.name,
                    path.display()
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
