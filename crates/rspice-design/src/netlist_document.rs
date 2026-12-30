//! The generated netlist document, and the include outline and find/replace
//! every netlist text shares.
//!
//! None of this module touches egui: it owns source text, provenance,
//! validation identity and document transitions, which must behave
//! identically on native and in the browser.

mod document;
mod outline;
mod search;

pub use document::{
    DependencyMetadata, DependencyResolution, DependencySourceAuthority, DiagnosticSeverity,
    GeneratedArtifact, GeneratedProvenance, GeneratedSourceMapEntry, GenerationInput,
    NetlistDocument, NetlistDocumentId, SourceLocator, ValidationDiagnostic, content_digest,
};
pub use outline::{
    NetlistSourceIndex, OutlineEntries, OutlineEntry, OutlineEntryKind, OutlineSection,
    OutlineSectionKind,
};
pub use outline::{
    card_tokens, card_tokens_with_columns, deck_includes, parse_include_directives,
    same_include_graph,
};
pub use search::find_all_in_source_range_bounded_filter;
pub use search::{
    BoundedFindMatches, FindDirection, FindError, FindMatch, FindOptions,
    find_all_in_source_bounded, replace_source_ranges, replacement_refusal,
};

/// Name the configuration the test runs in generated `source`, on the line
/// after its title, when it runs one: `* Configuration: {name}`, as
/// Virtuoso's netlist header names its config view. Which configuration and
/// revision a run used is kept on its receipt, so a configuration that
/// leaves the deck as it was leaves its bytes as they were.
pub fn name_generated_configuration(
    configuration_sets: &crate::configuration_set::ConfigurationSetCatalog,
    mut source: String,
) -> String {
    let Some(configuration) = configuration_sets.active() else {
        return source;
    };
    let line = format!("* Configuration: {}\n", configuration.name());
    match source.find('\n') {
        Some(end) => source.insert_str(end + 1, &line),
        None => {
            source.push('\n');
            source.push_str(&line);
        }
    }
    source
}
