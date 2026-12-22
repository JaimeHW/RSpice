//! Validating captured external sources and publishing complete catalog imports.
//!
//! The caller acquires files and preprocesses HDL; this boundary owns source
//! consistency, dependency edges, content pins, limits and atomic publication.

use super::ModelCatalog;
use crate::source_bundle::ImportLimits;
use crate::{
    ModelLibrary, ModelSourceAuthority, ModelSourceContent, ModelSourceEdge, ModelSourcePin,
    first_unreachable_source,
};
use rspice_core_base::source_location::display_source_path;
use rspice_core_netlist::library::{LibParseResult, ResolvedLibDependency, ResolvedLibSource};
use rspice_vocabulary::product::ContentDigest;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Provider-owned HDL documents and edges returned by the host preprocessor.
/// Compiler built-in headers are omitted from `sources`.
pub struct CapturedHdlSources {
    pub sources: Vec<(PathBuf, String)>,
    pub dependencies: Vec<ResolvedLibDependency>,
}

impl ModelCatalog {
    /// Validate one captured parse and publish it only after all source and
    /// projection checks succeed. The HDL callback acquires each discovered root.
    pub fn import_external_library(
        &mut self,
        path: &Path,
        mut result: LibParseResult,
        section: Option<&str>,
        limits: ImportLimits,
        mut capture_hdl: impl FnMut(&Path) -> Result<CapturedHdlSources, String>,
    ) -> Result<String, String> {
        let lib_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed")
            .to_string();

        refuse_unimportable_parse(&result, &format!("'{}'", display_source_path(path)))?;
        if let Some(source) = result
            .resolved_sources
            .iter()
            .find(|source| source.path == path)
        {
            crate::read_touchstone(path, &source.bytes)?;
        }
        extend_hdl_closure(&mut result, &mut capture_hdl)?;
        result
            .resolved_sources
            .sort_by(|left, right| left.path.cmp(&right.path));
        result.resolved_dependencies.sort();
        result.resolved_dependencies.dedup();
        let total_bytes = result
            .resolved_sources
            .iter()
            .try_fold(0usize, |total, source| {
                total.checked_add(source.bytes.len())
            })
            .ok_or_else(|| {
                "The model file and the files it includes are too large to add".to_owned()
            })?;
        if total_bytes > limits.max_total_bytes {
            return Err(format!(
                "The model file and the files it includes come to {total_bytes} bytes, over the project limit of {} bytes",
                limits.max_total_bytes
            ));
        }
        let mut source_closure = result
            .resolved_sources
            .iter()
            .map(|source| ModelSourcePin {
                path: source.path.clone(),
                digest: ContentDigest::from_bytes(Sha256::digest(source.bytes.as_ref()).into()),
            })
            .collect::<Vec<_>>();
        source_closure.sort_by(|left, right| left.path.cmp(&right.path));
        let mut source_contents = result
            .resolved_sources
            .iter()
            .map(|source| ModelSourceContent {
                path: source.path.clone(),
                bytes: source.bytes.as_ref().to_vec(),
            })
            .collect::<Vec<_>>();
        source_contents.sort_by(|left, right| left.path.cmp(&right.path));
        for content in &source_contents {
            let source = rspice_core_netlist::netlist::decode_source_bytes(&content.bytes)
                .map_err(|error| {
                    format!(
                        "The model file '{}' is not text RSpice can read: {error}",
                        display_source_path(&content.path)
                    )
                })?;
            Self::validate_model_source_dialect(&content.path, &source)?;
        }
        if source_closure.is_empty() {
            return Err(format!(
                "Nothing could be read from the model file '{}'",
                display_source_path(path)
            ));
        }
        let mut source_edges = result
            .resolved_dependencies
            .iter()
            .map(|edge| ModelSourceEdge {
                owner: edge.owner.clone(),
                requested_path: edge.requested_path.clone(),
                target: edge.target.clone(),
            })
            .collect::<Vec<_>>();
        source_edges.sort();
        source_edges.dedup();
        if let Some(unreachable) = first_unreachable_source(path, &source_closure, &source_edges) {
            return Err(format!(
                "The model file '{}' was read with '{}', which none of its files includes",
                display_source_path(path),
                display_source_path(unreachable)
            ));
        }

        if let Some(existing) = self.get_library(&lib_name)
            && existing.root_path.as_deref() != Some(path)
        {
            return Err(format!(
                "The project already has a model file named {lib_name}. Remove that one from \
                 the project, or rename this file, and add it again."
            ));
        }

        // Build a complete replacement and publish it only after every parse
        // and section check succeeds. A failed refresh never leaves a partly
        // updated model catalog behind.
        let mut library = self
            .get_library(&lib_name)
            .cloned()
            .unwrap_or_else(|| ModelLibrary::new(&lib_name));
        library.root_path = Some(path.to_path_buf());
        library.source_authority = ModelSourceAuthority::External;
        library.source_closure = source_closure;
        library.source_contents = source_contents;
        library.source_edges = source_edges;
        let library =
            library.with_parsed_catalog(&result, path, section, &path.display().to_string())?;

        self.add_library(library);
        Ok(lib_name)
    }

    /// Enforce the model-library dialect boundary before any parsed
    /// projection is accepted. `.scs` sources admit the explicit
    /// `simulator lang=spice` interoperability profile and the fail-closed
    /// declarative Spectre model-library subset implemented by the core
    /// adapter. Unsupported native statements are errors, never discarded.
    pub fn validate_model_source_dialect(path: &Path, source: &str) -> Result<(), String> {
        rspice_core_netlist::library::adapt_spectre_model_library(path, source)
            .map(|_| ())
            .map_err(|error| {
                format!(
                    "{}:{} cannot be read as a model file: {}",
                    display_source_path(path),
                    error.line,
                    error.message
                )
            })
    }
}

/// Refuse a parse that leaves nothing to import, or whose errors concern the
/// file rather than one definition. A definition that fails on its own is
/// skipped and reported by the projection; the rest of its file imports.
pub(crate) fn refuse_unimportable_parse(
    result: &LibParseResult,
    subject: &str,
) -> Result<(), String> {
    let file_errors = result
        .errors
        .iter()
        .filter(|error| error.definition.is_none())
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    if !file_errors.is_empty() {
        return Err(format!(
            "{subject} cannot be read: {}",
            file_errors.join("; ")
        ));
    }
    let definitions = result.model_count() + result.subcircuit_count();
    if definitions == 0 && !(result.errors.is_empty() && result.encrypted.is_empty()) {
        let refused = result
            .encrypted
            .iter()
            .map(|block| block.message())
            .chain(result.errors.iter().map(ToString::to_string))
            .collect::<Vec<_>>();
        return Err(format!(
            "{subject} has no definition RSpice can import. {}",
            refused.join(" ")
        ));
    }
    Ok(())
}

fn extend_hdl_closure(
    result: &mut LibParseResult,
    capture_hdl: &mut impl FnMut(&Path) -> Result<CapturedHdlSources, String>,
) -> Result<(), String> {
    let mut roots = BTreeSet::<PathBuf>::new();
    for resolved in &result.resolved_sources {
        let projected = rspice_core_netlist::library::adapt_spectre_model_library(
            &resolved.path,
            &resolved.content,
        )
        .map_err(|error| {
            format!(
                "{}:{} names Verilog-A files that cannot be found: {}",
                display_source_path(&resolved.path),
                error.line,
                error.message
            )
        })?;
        for line in projected.lines() {
            let Some(include) = rspice_core_netlist::netlist::parse_veriloga_source_directive(line)
            else {
                continue;
            };
            let requested = rspice_core_netlist::netlist::normalize_source_path_literal(
                &include.file_path.to_string_lossy(),
            )
            .map_err(|error| {
                format!(
                    "{} names a Verilog-A file that cannot be read: {error}",
                    display_source_path(&resolved.path)
                )
            })?;
            let matches = result
                .resolved_dependencies
                .iter()
                .filter(|dependency| {
                    dependency.owner == resolved.path
                        && rspice_core_netlist::netlist::normalize_source_path_literal(
                            &dependency.requested_path,
                        )
                        .is_ok_and(|candidate| candidate == requested)
                })
                .collect::<Vec<_>>();
            let [dependency] = matches.as_slice() else {
                return Err(format!(
                    "{} includes the Verilog-A file '{}', which was found in {} places instead of one",
                    display_source_path(&resolved.path),
                    requested,
                    matches.len()
                ));
            };
            roots.insert(dependency.target.clone());
        }
    }

    for root in roots {
        let captured = capture_hdl(&root)?;
        let provider_paths = captured
            .sources
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<HashSet<_>>();
        for (path, source) in captured.sources {
            if let Some(existing) = result
                .resolved_sources
                .iter()
                .find(|existing| existing.path == path)
            {
                if existing.content.as_ref() != source.as_str() {
                    return Err(format!(
                        "The Verilog-A file '{}' changed while it was read; add the model file again",
                        display_source_path(&path)
                    ));
                }
                continue;
            }
            result.resolved_sources.push(ResolvedLibSource {
                path,
                bytes: Arc::from(source.as_bytes()),
                content: Arc::from(source),
            });
        }
        for dependency in captured.dependencies {
            if !provider_paths.contains(&dependency.target) {
                continue;
            }
            if let Some(existing) = result.resolved_dependencies.iter().find(|existing| {
                existing.owner == dependency.owner
                    && existing.requested_path == dependency.requested_path
            }) {
                if existing.target != dependency.target {
                    return Err(format!(
                        "The Verilog-A file '{}' that '{}' includes was found in two different places",
                        dependency.requested_path,
                        display_source_path(&dependency.owner)
                    ));
                }
            } else {
                result.resolved_dependencies.push(dependency);
            }
        }
    }
    Ok(())
}
