//! Compiler preparation for retained model-source imports.
//!
//! The model library owns portable source data. This service prepares every HDL
//! root before constructing the import; the caller owns live catalog publication.

pub use rspice_model_library::source_bundle::{FileNaming, HandedFiles};
use rspice_model_library::{
    ModelLibrary,
    file_contents::ModelFileContents,
    source_bundle::{self, HdlSourceInclude, HdlSourceInputs, ImportLimits},
};

/// Wire metadata for the model files handed to the browser worker: what each
/// transferred buffer is named, and which of them to read. Each file read
/// answers with a [`ReadModelFile`], in the order `entries` lists them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserModelImportWorkerMetadata {
    pub protocol_version: u16,
    pub naming: FileNaming,
    pub entries: Vec<String>,
    pub file_names: Vec<String>,
}

pub const BROWSER_MODEL_IMPORT_PROTOCOL_VERSION: u16 = 5;

/// Maximum encoded library payload accepted by the browser import client.
pub const MAX_MODEL_IMPORT_RESPONSE_BYTES: usize = 256 * 1024 * 1024;

/// One model file read from the bytes handed over, with every file it
/// includes: what it holds, and the library the project keeps.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReadModelFile {
    pub contents: ModelFileContents,
    pub library: ModelLibrary,
}

/// Read `entry`, one of the files in `handed`, with every file it includes,
/// under the limits a project keeps sources at.
pub fn read_handed_model_file(handed: &HandedFiles, entry: &str) -> Result<ReadModelFile, String> {
    let prepared = handed.prepare(entry, None, project_import_limits())?;
    let includes = validate_hdl_sources(prepared.hdl_inputs(), project_veriloga_limits())?;
    let (library, contents) = prepared.into_read_model_file(includes)?;
    Ok(ReadModelFile { contents, library })
}

/// Import with the project source and compiler limits shared by desktop and worker hosts.
pub fn import_project_source_bundle(
    display_name: &str,
    root_member: Option<&str>,
    files: Vec<(String, Vec<u8>)>,
    section: Option<&str>,
) -> Result<(String, ModelLibrary), String> {
    import_source_bundle(
        display_name,
        root_member,
        files,
        section,
        project_import_limits(),
        project_veriloga_limits(),
    )
}

const fn project_veriloga_limits() -> rspice_veriloga::VirtualCompileLimits {
    rspice_veriloga::VirtualCompileLimits {
        max_files: rspice_design::project_sources::MAX_PROJECT_SOURCE_FILES,
        max_path_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES,
        max_file_bytes: rspice_design::project_sources::MAX_PROJECT_CODE_SOURCE_BYTES,
        max_total_source_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_BUNDLE_BYTES,
        max_include_depth: rspice_design::project_sources::MAX_PROJECT_SOURCE_DEPENDENCY_DEPTH,
        max_expanded_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_BUNDLE_BYTES
            .saturating_mul(2),
        max_module_name_bytes: 128,
    }
}

pub const fn project_import_limits() -> ImportLimits {
    ImportLimits {
        max_total_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_BUNDLE_BYTES,
    }
}

/// Prepare the complete selected source closure and build its retained model catalog.
///
/// HDL preparation and include discovery use the same immutable source snapshot
/// consumed by catalog construction. No partial library is returned on failure.
pub fn import_source_bundle(
    display_name: &str,
    root_member: Option<&str>,
    files: Vec<(String, Vec<u8>)>,
    section: Option<&str>,
    limits: ImportLimits,
    veriloga_limits: rspice_veriloga::VirtualCompileLimits,
) -> Result<(String, ModelLibrary), String> {
    let prepared = source_bundle::prepare(display_name, root_member, files, section, limits)?;
    let includes = validate_hdl_sources(prepared.hdl_inputs(), veriloga_limits)?;
    prepared.into_model_library(includes)
}

fn validate_hdl_sources(
    input: HdlSourceInputs<'_>,
    veriloga_limits: rspice_veriloga::VirtualCompileLimits,
) -> Result<Vec<HdlSourceInclude>, String> {
    let mut includes = Vec::new();
    let virtual_files = input
        .sources
        .iter()
        .map(|(path, source)| rspice_veriloga::VirtualSourceFile::new(path, source))
        .collect::<Vec<_>>();

    for veriloga_root in input.roots {
        let bundle =
            rspice_veriloga::VirtualSourceBundle::new(veriloga_root, virtual_files.iter().cloned())
                .map_err(|error| {
                    format!(
                        "Uploaded Verilog-A bundle rooted at '{veriloga_root}' is invalid: {error}"
                    )
                })?;
        let prepared = rspice_veriloga::VerilogACompiler::default()
            .prepare_virtual_runtime_source(&bundle, veriloga_limits)
            .map_err(|error| {
                format!(
                    "Uploaded Verilog-A bundle rooted at '{veriloga_root}' cannot be compiled: {error}"
                )
            })?;
        if prepared.module_names().next().is_none() && !prepared.is_connect_library() {
            return Err(format!(
                "Uploaded Verilog-A root '{veriloga_root}' declares no device modules or connection library"
            ));
        }
        includes.extend(
            prepared
                .include_graph()
                .iter()
                .map(|include| HdlSourceInclude {
                    including_path: include.including_path.clone(),
                    requested_path: include.requested_path.clone(),
                    included_path: include.included_path.clone(),
                }),
        );
    }
    Ok(includes)
}

#[cfg(test)]
mod tests;
