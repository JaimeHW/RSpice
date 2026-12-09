//! Validate catalog selection and seal exact execution-source bytes.

use super::{SealedModelExecutionSources, seal_model_sources};
use rspice_model_library::{ModelCatalog, NamedModelSources, SimulationPlanModelBinding};
use std::path::Path;

pub fn seal_catalog_execution_sources(
    catalog: &ModelCatalog,
) -> Result<SealedModelExecutionSources, String> {
    let mut libraries: Vec<_> = catalog
        .libraries()
        .filter(|library| library.source_authority.has_execution_source())
        .map(|library| (library, library.selected_corner.clone()))
        .collect();
    // The lookup order: the project's own models, then the files by name.
    libraries.sort_by(|(left, _), (right, _)| {
        (!left.source_authority.is_project_owned(), &left.name)
            .cmp(&(!right.source_authority.is_project_owned(), &right.name))
    });
    seal_model_sources(
        libraries,
        NamedModelSources::new(),
        read_external_model_source,
    )
}

/// Seal what a test reading `bindings` runs with, where components name the
/// sources `named` for their models.
pub fn seal_plan_execution_sources(
    catalog: &ModelCatalog,
    bindings: &[SimulationPlanModelBinding],
    named: NamedModelSources,
) -> Result<SealedModelExecutionSources, String> {
    let mut libraries = catalog.resolve_simulation_plan_bindings(bindings)?;
    // The lookup order: the project's own models, then the files in the
    // order the test reads them.
    libraries.sort_by_key(|(library, _)| !library.source_authority.is_project_owned());
    seal_model_sources(libraries, named, read_external_model_source)
}

/// The bytes of an external model source, as the host has them now.
#[cfg(not(target_arch = "wasm32"))]
fn read_external_model_source(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| error.to_string())
}

#[cfg(target_arch = "wasm32")]
fn read_external_model_source(path: &Path) -> Result<Vec<u8>, String> {
    Err(format!(
        "browser execution cannot authenticate external model path '{}'",
        path.display()
    ))
}
