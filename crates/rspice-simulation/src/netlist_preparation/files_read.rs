//! The files on this computer that a deck reads, for whoever takes the deck
//! to another one.

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use super::IncludeSearchChain;

/// The files that a run of the deck `source`, which is in the file `origin`,
/// reads: what it includes, its Verilog sources with their headers, and the
/// data its sources, models, N-ports, vector cards and bias cards name. The
/// path is the one the search chose, before links resolve. A file can be
/// named twice, and one that is not there can be named too.
#[cfg(not(target_arch = "wasm32"))]
pub fn files_read(
    source: &str,
    origin: &Path,
    include_search: &IncludeSearchChain,
) -> Vec<PathBuf> {
    let limits = rspice_core::ResourceLimits::default();
    let mut processor =
        rspice_core::netlist::IncludeProcessor::new(origin).with_resource_limits(limits);
    include_search.apply_to(&mut processor);
    // A deck whose includes cannot all be read still names the others.
    let expanded = processor
        .expand_content(source, origin)
        .unwrap_or_else(|error| {
            log::info!("the files of a netlist could not all be read: {error}");
            source.to_owned()
        });
    let mut files: Vec<PathBuf> = processor
        .resolved_dependencies()
        .iter()
        .map(|dependency| dependency.resolution().resolved().to_path_buf())
        .collect();
    files.extend(super::hdl_sources::files_read(
        source,
        origin,
        include_search,
        limits,
    ));
    let folder = origin.parent().unwrap_or(Path::new("."));
    files.extend(crate::data_files::files_named(&expanded, folder, limits));
    files.extend(crate::preparation::bias_files::files_read(
        &expanded, origin, limits,
    ));
    files
}

/// The files that calls in the Verilog source `text` read: `$readmemh`,
/// `$readmemb`, `$sdf_annotate`, and `$fopen` for reading. Only a name
/// written out in the call is known before the design runs.
pub fn files_in_calls(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['/', '"', '$']) {
        rest = &rest[at..];
        if rest.starts_with("//") {
            rest = rest.split_once('\n').map_or("", |(_, rest)| rest);
        } else if rest.starts_with("/*") {
            rest = rest.split_once("*/").map_or("", |(_, rest)| rest);
        } else if rest.starts_with('"') {
            rest = quoted(rest).map_or("", |(_, rest)| rest);
        } else if rest.starts_with('$') {
            let end = rest[1..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .map_or(rest.len(), |end| end + 1);
            let (call, after) = rest.split_at(end);
            rest = after;
            let Some((name, after)) = after.trim_start().strip_prefix('(').and_then(quoted) else {
                continue;
            };
            let reads = match call {
                "$readmemh" | "$readmemb" | "$sdf_annotate" => true,
                "$fopen" => (after.trim_start().strip_prefix(','))
                    .and_then(quoted)
                    .is_some_and(|(mode, _)| mode.starts_with('r')),
                _ => false,
            };
            if reads && !name.is_empty() {
                names.push(name);
            }
        } else {
            rest = &rest[1..];
        }
    }
    names
}

/// The text of the string that `text` starts with, and what follows it.
fn quoted(text: &str) -> Option<(String, &str)> {
    let text = text.trim_start().strip_prefix('"')?;
    let mut string = String::new();
    let mut characters = text.char_indices();
    while let Some((at, character)) = characters.next() {
        match character {
            '"' => return Some((string, &text[at + 1..])),
            '\\' => string.push(characters.next()?.1),
            character => string.push(character),
        }
    }
    None
}
