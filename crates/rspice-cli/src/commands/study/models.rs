//! Seal a study's typed Verilog-A sources with the execution preparation
//! compiler. A compile-va interface report is not an executable model.

use super::{CliError, Config, Path, PathBuf, StudyDocument, Value, invalid};
use rspice_core::netlist::{lexer::quote_deck_path, parse_veriloga_source_directive};
use rspice_simulation::{
    execution::HeadlessRunInput,
    netlist_preparation::{
        IncludeSearchChain, SealedDeckHdl, seal_deck_hdl_sources_with_preprocessing_limits,
        splice_before_terminal_end_card,
    },
    veriloga::valid_veriloga_netlist_identifier,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    sync::Arc,
};

#[derive(Clone, Default)]
pub(super) struct BoundModels(Option<Arc<SealedDeckHdl>>);

impl BoundModels {
    pub(super) fn source<'a>(&'a self, circuit: &'a str) -> &'a str {
        self.0.as_ref().map_or(circuit, |hdl| &hdl.source)
    }

    pub(super) fn install(&self, input: &mut HeadlessRunInput<'_>) {
        if let Some(hdl) = &self.0 {
            input.veriloga_runtimes = hdl.runtimes.clone();
            input.included_hdl_lines = hdl.included.clone();
        }
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0
            .iter()
            .flat_map(|hdl| &hdl.dependencies)
            .flat_map(|source| [source.resolved_path(), source.resolution().resolved()])
    }

    pub(super) fn dependency_bytes(&self) -> usize {
        let mut seen = HashSet::new();
        self.0
            .iter()
            .flat_map(|hdl| &hdl.dependencies)
            .filter(|dep| seen.insert(dep.resolved_path()))
            .fold(0usize, |bytes, dep| {
                bytes.saturating_add(dep.source().len())
            })
    }

    pub(super) fn report(&self) -> Value {
        let Some(hdl) = &self.0 else {
            return json!({"bindings": [], "sources": [], "dependency_bytes": 0});
        };
        let bindings = hdl
            .runtimes
            .device_runtimes()
            .map(|device| {
                json!({
                    "module": device.module_name(),
                    "alias": device.netlist_alias(),
                    "source_key": device.source_key(),
                    "source_digest": device.source_digest().to_string(),
                    "artifact_digest": device.artifact_digest().to_string(),
                })
            })
            .collect::<Vec<_>>();
        let sources = hdl
            .dependencies
            .iter()
            .map(|dep| {
                json!({
                    "path": dep.resolved_path(),
                    "owner": dep.owner_path(),
                    "line": dep.directive_line(),
                    "sha256": format!("{:x}", Sha256::digest(dep.source().as_bytes())),
                })
            })
            .collect::<Vec<_>>();
        json!({"bindings": bindings, "sources": sources, "dependency_bytes": self.dependency_bytes()})
    }
}

pub(super) fn bind_models(
    document: &StudyDocument,
    circuit: &str,
    path: &Path,
    include_search_paths: &[PathBuf],
    config: &Config,
) -> Result<BoundModels, CliError> {
    if document.circuit.models.is_empty() {
        return Ok(BoundModels::default());
    }
    let reject = |message| invalid(path, message, None);
    let field = |source: &Path| {
        source
            .to_str()
            .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
            .and_then(quote_deck_path)
            .ok_or_else(|| reject(format!("Invalid study model path '{}'", source.display())))
    };
    let limits = config.resources.limits();
    let check_size = |bytes: usize| {
        if bytes > limits.max_netlist_bytes {
            return Err(super::map_document_error(
                super::StudyDocumentError::InputTooLarge {
                    bytes,
                    limit: limits.max_netlist_bytes,
                },
                path,
            ));
        }
        Ok(())
    };
    let header_paths = include_search_paths
        .iter()
        .cloned()
        .chain(super::super::input::hdl_include_paths(&[], config)?)
        .collect::<Vec<_>>();
    let mut headers = String::new();
    for directory in &header_paths {
        write!(headers, " incdir={}", field(directory)?).unwrap();
        check_size(headers.len())?;
    }
    let mut block = String::new();
    let mut requested = HashMap::new();
    for model in &document.circuit.models {
        let alias = &model.alias;
        let module = &model.module;
        if !valid_veriloga_netlist_identifier(alias) || !valid_veriloga_netlist_identifier(module) {
            return Err(reject(format!(
                "Invalid study model module '{module}' or alias '{alias}'"
            )));
        }
        if requested
            .insert(alias.to_ascii_lowercase(), module.as_str())
            .is_some()
        {
            return Err(reject(format!("Duplicate study model alias '{alias}'")));
        }
        let file = field(&model.path)?;
        let card = format!(".veriloga {file} {alias} module={module}{headers}");
        // JSON permits characters that SPICE treats as separators or comments.
        // Never execute a different path/module than the one the document named.
        if !parse_veriloga_source_directive(&card).is_some_and(|entry| {
            entry.file_path == model.path
                && entry.model_name.as_ref() == Some(alias)
                && entry.selected_module.as_ref() == Some(module)
                && entry.include_paths == header_paths
        }) {
            return Err(reject(format!(
                "Cannot represent study model '{alias}' as a SPICE directive"
            )));
        }
        check_size(
            circuit
                .len()
                .saturating_add(block.len())
                .saturating_add(card.len() + 1),
        )?;
        writeln!(block, "{card}").unwrap();
    }

    let source = splice_before_terminal_end_card(circuit, &block);
    let search = IncludeSearchChain::resolve(include_search_paths, path.parent())
        .with_explicit_search(config.isolated);
    let hdl = seal_deck_hdl_sources_with_preprocessing_limits(
        &source,
        Some(path),
        &search,
        limits,
        rspice_veriloga::SourceProviderLimits {
            max_include_depth: limits.max_include_depth,
            max_expanded_bytes: limits.max_expanded_source_bytes,
            ..rspice_veriloga::SourceProviderLimits::UNBOUNDED
        },
    )
    .map_err(|error| match error.resource_limit {
        Some(limit) => super::super::compile_va::source_limit(error.path, limit),
        None => invalid(path, error.to_string(), Some(error.line)),
    })?;
    for device in hdl.runtimes.device_runtimes() {
        let alias = device.netlist_alias().to_ascii_lowercase();
        if requested.remove(&alias) != Some(device.module_name()) {
            return Err(reject(format!("Unexpected study model binding '{alias}'")));
        }
    }
    if !requested.is_empty() || hdl.runtimes.len() != document.circuit.models.len() {
        return Err(reject(
            "Every study model must resolve to one declared device before .end".into(),
        ));
    }
    Ok(BoundModels(Some(Arc::new(hdl))))
}
