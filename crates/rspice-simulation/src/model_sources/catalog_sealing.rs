//! Validate catalog selection and seal exact execution-source bytes.

use super::{SealedModelExecutionSources, seal_model_sources};
use rspice_model_library::{ModelCatalog, ModelFileChoice, NamedModelSources, corners_read};
use std::path::Path;

pub fn seal_catalog_execution_sources(
    catalog: &ModelCatalog,
) -> Result<SealedModelExecutionSources, String> {
    // Each library as a test that says nothing of it reads it.
    let mut libraries: Vec<_> = catalog
        .libraries()
        .filter(|library| library.has_execution_source())
        .flat_map(|library| {
            corners_read(library, &[])
                .into_iter()
                .map(move |corner| (library, corner))
        })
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

/// Seal what a test making `choices`, with the run set `run_set`, runs with,
/// where components name the sources `named` for their models: each file it
/// reads under the sections it reads, the nominal point reading those the
/// run set's rows give it.
pub fn seal_plan_execution_sources(
    catalog: &ModelCatalog,
    choices: &[ModelFileChoice],
    run_set: &rspice_simulation_contract::run_set::RunSetState,
    named: NamedModelSources,
) -> Result<SealedModelExecutionSources, String> {
    Ok(seal_model_sources(
        catalog.sources_read(choices),
        named,
        read_external_model_source,
    )?
    .reading_nominal(run_set.nominal_sections()))
}

/// The bytes of an external model source, as the host has them now.
#[cfg(not(target_arch = "wasm32"))]
fn read_external_model_source(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| error.to_string())
}

#[cfg(target_arch = "wasm32")]
fn read_external_model_source(path: &Path) -> Result<Vec<u8>, String> {
    Err(format!(
        "a browser cannot read '{}' from your computer; add the model file to the project",
        path.display()
    ))
}
