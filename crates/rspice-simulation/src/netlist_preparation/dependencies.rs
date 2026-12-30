//! Resolve and seal authored and generated source dependencies for the execution host.

use super::{IncludeSearchChain, contains_external_include_directive};
use crate::model_sources::SealedModelExecutionSources;
use crate::preparation::{PreparationError, PreparationStage};
#[cfg(not(target_arch = "wasm32"))]
use rspice_core::netlist::IncludeProcessor;
use std::path::{Path, PathBuf};

pub fn expand_generated_dependencies(
    source: &str,
    origin: Option<&Path>,
    include_search: &IncludeSearchChain,
    catalog: &rspice_model_library::ModelCatalog,
) -> Result<(String, Vec<rspice_core::netlist::ResolvedIncludeDependency>), PreparationError> {
    #[cfg(target_arch = "wasm32")]
    let sealed = crate::model_sources::seal_catalog_execution_sources(catalog)
        .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?;
    #[cfg(not(target_arch = "wasm32"))]
    let _ = catalog;

    expand_generated_dependencies_with_sealed_sources(source, origin, include_search, {
        #[cfg(target_arch = "wasm32")]
        {
            Some(&sealed)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            None
        }
    })
}

pub fn expand_generated_dependencies_with_sealed_sources(
    source: &str,
    origin: Option<&Path>,
    include_search: &IncludeSearchChain,
    sealed_sources: Option<&SealedModelExecutionSources>,
) -> Result<(String, Vec<rspice_core::netlist::ResolvedIncludeDependency>), PreparationError> {
    expand_generated_dependencies_mapped(
        source,
        origin,
        include_search,
        sealed_sources,
        None,
        &rspice_core::NoAbort,
    )
}

// Keep one include resolution pass. A project export also needs the provenance of
// the actual expanded lines, including files nested under a section selection.
pub(crate) fn expand_generated_dependencies_mapped(
    source: &str,
    origin: Option<&Path>,
    include_search: &IncludeSearchChain,
    sealed_sources: Option<&SealedModelExecutionSources>,
    mapping: Option<(
        &mut rspice_core::netlist::ExpandedLineMap,
        rspice_core::ResourceLimits,
    )>,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<(String, Vec<rspice_core::netlist::ResolvedIncludeDependency>), PreparationError> {
    if !contains_external_include_directive(source) {
        return Ok((source.to_owned(), Vec::new()));
    }

    #[cfg(target_arch = "wasm32")]
    {
        // The browser resolves only through the authenticated bundle.
        let _ = (include_search, mapping, abort);
        let origin = origin
            .filter(|path| rspice_model_library::is_portable_absolute_path(path))
            .ok_or_else(|| {
                PreparationError::new(
                    PreparationStage::SourceChecks,
                    "In the browser, a deck that reads other files runs only once it is imported with them",
                )
            })?;
        let origin = absolute_source_identity(origin)?;
        let sealed_sources = sealed_sources.ok_or_else(|| {
            PreparationError::new(
                PreparationStage::ModelBindings,
                "In the browser, the files this deck reads have not been imported",
            )
        })?;
        sealed_sources
            .expand_root_dependencies(&origin, source, &rspice_core::abort_signal::NoAbort)
            .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = sealed_sources;
        let owner = generated_source_owner(origin)?;
        let mut processor = IncludeProcessor::new(&owner);
        include_search.apply_to(&mut processor);
        let (lines, limits) = mapping.unzip();
        if let Some(limits) = limits {
            processor = processor.with_resource_limits(limits);
        }
        let mut library_files = super::LibraryFiles::of(&owner);
        let (expanded, origins) = processor
            .expand_content_rewriting_with_line_map_and_abort(
                source,
                &owner,
                &mut |location, text| library_files.line(location, text),
                abort,
            )
            .map_err(|error| unread_dependency(error, &owner))?;
        if let Some(lines) = lines {
            *lines = origins.in_memory(&owner);
        }
        Ok((expanded, processor.resolved_dependencies().to_vec()))
    }
}

/// `source` with each include directive it writes itself naming, by absolute
/// path, the file expanding it read, so the deck reads the same files from
/// any folder and without the search chain that found them.
/// `dependencies` are what expanding `source` resolved. A directive inside an
/// included file resolves against that file, so it is left as written.
#[cfg(not(target_arch = "wasm32"))]
pub fn name_resolved_includes(
    source: &str,
    dependencies: &[rspice_core::netlist::ResolvedIncludeDependency],
) -> String {
    let included = dependencies
        .iter()
        .map(rspice_core::netlist::ResolvedIncludeDependency::resolved_path)
        .collect::<std::collections::HashSet<_>>();
    let own = dependencies
        .iter()
        .filter(|dependency| !included.contains(dependency.owner_path()))
        .map(|dependency| (dependency.directive_line(), dependency))
        .collect::<std::collections::HashMap<_, _>>();
    if own.is_empty() {
        return source.to_owned();
    }
    let mut named = String::with_capacity(source.len());
    for (index, line) in source.split_inclusive('\n').enumerate() {
        let Some(dependency) = own.get(&(index + 1)) else {
            named.push_str(line);
            continue;
        };
        // The path the search chose, before links resolve; a search entry
        // that is itself relative leaves only the canonical path absolute.
        let chosen = dependency.resolution().resolved();
        let path = if chosen.is_absolute() {
            chosen
        } else {
            dependency.resolved_path()
        };
        let path = rspice_design::deck::written_path(path);
        let path = path.to_string_lossy();
        let quoted = rspice_core::netlist::lexer::quote_deck_path(&path)
            .unwrap_or_else(|| format!("\"{path}\""));
        // The path follows the directive's keyword.
        let keyword = line.split_whitespace().next().unwrap_or("");
        let after = line.find(keyword).map_or(0, |start| start + keyword.len());
        let (head, rest) = line.split_at(after);
        let requested = dependency.requested_path();
        let token = [
            format!("\"{requested}\""),
            format!("'{requested}'"),
            requested.to_owned(),
        ]
        .into_iter()
        .find(|token| rest.contains(token.as_str()));
        named.push_str(head);
        match token {
            Some(token) => named.push_str(&rest.replacen(&token, &quoted, 1)),
            None => named.push_str(rest),
        }
    }
    named
}

/// Refuse unless every host source `dependencies` names still reads as it did.
///
/// Expanding a deck's includes reads the host: each directive walks its
/// search chain, takes the first candidate that exists, and splices in what
/// that file decodes to. A deck prepared earlier is the deck the host gives
/// now only when every candidate a chain tried still exists or still does not,
/// and every file a chain chose still decodes to the text that was spliced in.
/// That is what this checks, file by file, without expanding anything. A
/// dependency resolved through an authenticated in-memory edge examined no
/// host path and is left alone.
pub fn verify_host_dependencies(
    dependencies: &[rspice_core::netlist::ResolvedIncludeDependency],
) -> Result<(), String> {
    use rspice_core::netlist::IncludeSearchStage;

    for dependency in dependencies {
        let resolution = dependency.resolution();
        if resolution.stage() == IncludeSearchStage::SealedEdge {
            continue;
        }
        for candidate in resolution.tried() {
            if candidate.path().exists() != candidate.exists() {
                return Err(format!(
                    "'{}' {} since '{}' was resolved",
                    rspice_core::display_source_path(candidate.path()),
                    if candidate.exists() {
                        "was removed"
                    } else {
                        "appeared"
                    },
                    dependency.requested_path()
                ));
            }
        }
        let path = dependency.resolved_path();
        let unchanged = std::fs::read(path)
            .ok()
            .and_then(|bytes| rspice_core::netlist::decode_source_bytes(&bytes).ok())
            .is_some_and(|source| source == dependency.source());
        if !unchanged {
            return Err(format!(
                "'{}' changed since it was read",
                rspice_core::display_source_path(path)
            ));
        }
    }
    Ok(())
}

/// The host's identity for a deck's file: what a manual deck's receipt names
/// and its includes are searched from, as the host resolves it now.
pub fn absolute_source_identity(path: &Path) -> Result<PathBuf, PreparationError> {
    #[cfg(target_arch = "wasm32")]
    if rspice_model_library::is_portable_absolute_path(path) {
        return Ok(path.to_path_buf());
    }
    if path.is_absolute() {
        return Ok(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    }
    let current = std::env::current_dir().map_err(|error| {
        PreparationError::new(
            PreparationStage::SourceChecks,
            format!("Cannot tell which folder the deck is in: {error}"),
        )
    })?;
    let joined = current.join(path);
    Ok(joined.canonicalize().unwrap_or(joined))
}

fn path_identity(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// What the deck of a design not saved yet is read as: a file in a folder no
/// machine has, so nothing is found beside it. A file it names by its full
/// path, or that a library folder holds, is read all the same.
#[cfg(windows)]
const UNSAVED_DESIGN: &str = r"\\?\unsaved design\design.cir";
#[cfg(not(windows))]
const UNSAVED_DESIGN: &str = "/unsaved design/design.cir";

/// The file a generated deck's include lines are read from, as written: the
/// design's, or, for a design not saved yet, one in no folder. A run and the
/// Netlist page's check read them from the same place, so the page finds what
/// the run would.
pub fn generated_source_owner(origin: Option<&Path>) -> Result<PathBuf, PreparationError> {
    match origin {
        Some(path) => absolute_source_identity(path),
        None => Ok(PathBuf::from(UNSAVED_DESIGN)),
    }
}

/// A manual deck expanded through its include chain.
pub struct ExpandedManualDependencies {
    pub expanded: String,
    /// The deck's own path as the host names it, when it has one.
    pub canonical_origin: Option<String>,
    pub dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    /// The file and line that wrote each expanded line, when the expansion
    /// included a file.
    pub source_lines: Option<std::sync::Arc<rspice_core::netlist::ExpandedLineMap>>,
}

/// Expand the manual deck `source` saved at `origin` through its include
/// chain. `rewrite` names the line each written line becomes, by the file and
/// line that wrote it: a sealed Verilog-A source line an included file
/// writes. The expansion's line map comes back when it included a file.
pub fn expand_manual_dependencies(
    source: &str,
    origin: Option<&Path>,
    stored: Option<crate::execution::preparation::StoredDeckInputs<'_>>,
    include_search: &IncludeSearchChain,
    sealed_sources: &SealedModelExecutionSources,
    rewrite: &dyn Fn(&rspice_core::netlist::NetlistSourceLocation) -> Option<String>,
    limits: rspice_core::ResourceLimits,
) -> Result<ExpandedManualDependencies, PreparationError> {
    if let Some(stored) = stored {
        return expand_stored_deck(source, stored, sealed_sources, rewrite, limits);
    }
    let Some(origin) = origin else {
        if rspice_core::netlist::is_spectre_source(Path::new(""), source) {
            return expand_unsaved_spectre_deck(source, sealed_sources, rewrite, limits);
        }
        return Ok(ExpandedManualDependencies {
            expanded: source.to_owned(),
            canonical_origin: None,
            dependencies: Vec::new(),
            source_lines: None,
        });
    };
    let absolute_origin = absolute_source_identity(origin)?;

    #[cfg(target_arch = "wasm32")]
    {
        // The browser resolves only through the authenticated bundle, which
        // carries its own edges; a host directory chain has nothing to add,
        // and nothing read from the host was sealed to rewrite.
        let _ = (include_search, rewrite, limits);
        let (expanded, lines, dependencies) = sealed_sources
            .expand_root_dependencies_with_line_map(
                &absolute_origin,
                source,
                &rspice_core::abort_signal::NoAbort,
            )
            .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
        Ok(ExpandedManualDependencies {
            expanded,
            canonical_origin: Some(path_identity(&absolute_origin)),
            dependencies,
            source_lines: crate::execution::included_line_map(lines),
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = sealed_sources;
        let mut processor = IncludeProcessor::new(&absolute_origin).with_resource_limits(limits);
        include_search.apply_to(&mut processor);
        let mut library_files = super::LibraryFiles::of(&absolute_origin);
        let (expanded, lines) = processor
            .expand_content_rewriting_with_line_map_and_abort(
                source,
                &absolute_origin,
                &mut |location, text| {
                    let named = library_files.line(location, text);
                    rewrite(location).or(named)
                },
                &rspice_core::abort_signal::NoAbort,
            )
            .map_err(|error| unread_dependency(error, &absolute_origin))?;
        Ok(ExpandedManualDependencies {
            expanded,
            canonical_origin: Some(path_identity(&absolute_origin)),
            dependencies: processor.resolved_dependencies().to_vec(),
            source_lines: crate::execution::included_line_map(lines),
        })
    }
}

/// The refusal of the deck at `deck` whose includes could not be read. A
/// failure the include search placed at a line of the deck itself, such as a
/// file found in none of the folders it looked in, is that line's, in the
/// search's own words; any other says what could not be sealed.
#[cfg(not(target_arch = "wasm32"))]
fn unread_dependency(
    error: rspice_core::netlist::ParseWithAbortError,
    deck: &Path,
) -> PreparationError {
    use rspice_core::netlist::{ParseError, ParseWithAbortError};
    let error = first_unread(error);
    // A file a design not saved yet names by a relative path is missing for
    // want of a folder, not from one.
    if let ParseWithAbortError::Parse(ParseError::SourceNotFound {
        origin: Some(origin),
        requested,
        ..
    }) = &error
        && deck == Path::new(UNSAVED_DESIGN)
        && origin.path.as_deref() == Some(deck)
        && !Path::new(requested).is_absolute()
    {
        return PreparationError::new(
            PreparationStage::SourceChecks,
            format!("{requested} not found. Save the project to use a file next to it."),
        )
        .at_line(Some(origin.line));
    }
    let placed = match &error {
        ParseWithAbortError::Parse(ParseError::Syntax { line, message }) => {
            Some((*line, message.clone()))
        }
        ParseWithAbortError::Parse(
            missing @ ParseError::SourceNotFound {
                origin: Some(origin),
                ..
            },
        ) => Some((origin.line, missing.to_string())),
        _ => None,
    };
    if let Some((line, message)) = placed
        && line > 0
    {
        // The search names the deck as a diagnostic shows a path, without
        // the verbatim prefix a canonical Windows path carries.
        let shown = deck.display().to_string();
        let shown = shown.strip_prefix(r"\\?\").unwrap_or(&shown);
        if let Some(said) = message.strip_prefix(&format!("{shown}:{line}: ")) {
            return PreparationError::new(PreparationStage::SourceChecks, said).at_line(Some(line));
        }
    }
    PreparationError::new(
        PreparationStage::SourceChecks,
        format!("Could not read the deck's includes: {error}"),
    )
}

/// The one file a run refuses on when a deck names several it cannot read:
/// the first, as the run stops at it. The check names every one.
fn first_unread(
    error: rspice_core::netlist::ParseWithAbortError,
) -> rspice_core::netlist::ParseWithAbortError {
    use rspice_core::netlist::{ParseError, ParseWithAbortError};
    match error {
        ParseWithAbortError::Parse(ParseError::MissingSources(mut missing))
            if !missing.is_empty() =>
        {
            ParseWithAbortError::Parse(missing.remove(0))
        }
        other => other,
    }
}

/// The title of a Spectre deck with no file, which has no title line and no
/// path to name.
const UNSAVED_SPECTRE_TITLE: &str = "Spectre deck";

/// Expand `source`, a deck with no file that switches to Spectre, from
/// memory, as a deck the project keeps with no files is: only the expansion
/// reads Spectre. It is read under a placeholder name that nothing shows:
/// its lines are named by number alone, and its title names no path.
fn expand_unsaved_spectre_deck(
    source: &str,
    sealed_sources: &SealedModelExecutionSources,
    rewrite: &dyn Fn(&rspice_core::netlist::NetlistSourceLocation) -> Option<String>,
    limits: rspice_core::ResourceLimits,
) -> Result<ExpandedManualDependencies, PreparationError> {
    let (root, files) = rspice_design::deck::stored_deck_sources("deck", source, &[]);
    let bundle = sealed_sources
        .relative_bundle_with(files)
        .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
    let mut processor = rspice_core::netlist::IncludeProcessor::new_sealed(&root, bundle)
        .with_resource_limits(limits);
    let (expanded, lines) = processor
        .expand_content_rewriting_with_line_map_and_abort(
            source,
            &root,
            &mut |location, _| rewrite(location),
            &rspice_core::abort_signal::NoAbort,
        )
        .map_err(|error| unsaved_deck_refusal(error, &root))?;
    // The expansion's first line is the title it writes for a Spectre root,
    // which names the placeholder.
    let body = expanded.split_once('\n').map_or("", |(_, body)| body);
    Ok(ExpandedManualDependencies {
        expanded: format!("{UNSAVED_SPECTRE_TITLE}\n{body}"),
        canonical_origin: None,
        dependencies: processor.resolved_dependencies().to_vec(),
        source_lines: crate::execution::included_line_map(lines.in_memory(&root)),
    })
}

/// The refusal of a deck with no file whose expansion failed. A failure the
/// expansion placed at a line of the deck is that line's, in its own words
/// without the placeholder path the deck was read under.
fn unsaved_deck_refusal(
    error: rspice_core::netlist::ParseWithAbortError,
    root: &Path,
) -> PreparationError {
    use rspice_core::netlist::{ParseError, ParseWithAbortError};
    let error = first_unread(error);
    if let ParseWithAbortError::Parse(ParseError::Syntax { line, message }) = &error
        && *line > 0
    {
        let placeholder = format!("{}:{line}: ", root.display());
        let said = message.strip_prefix(&placeholder).unwrap_or(message);
        return PreparationError::new(PreparationStage::SourceChecks, said).at_line(Some(*line));
    }
    PreparationError::new(PreparationStage::SourceChecks, error.to_string())
}

/// Expand a deck the project keeps as text through the files kept with it,
/// each read from beside the deck by the path its include line writes, and
/// through the model sources sealed for the run. Nothing is read from a
/// disk: a path no file of the deck is, an absolute one among them, is the
/// error on the line that names it.
fn expand_stored_deck(
    source: &str,
    stored: crate::execution::preparation::StoredDeckInputs<'_>,
    sealed_sources: &SealedModelExecutionSources,
    rewrite: &dyn Fn(&rspice_core::netlist::NetlistSourceLocation) -> Option<String>,
    limits: rspice_core::ResourceLimits,
) -> Result<ExpandedManualDependencies, PreparationError> {
    let (root, files) = rspice_design::deck::stored_deck_sources(stored.name, source, stored.files);
    let bundle = sealed_sources
        .relative_bundle_with(files)
        .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
    let mut processor = rspice_core::netlist::IncludeProcessor::new_sealed(&root, bundle)
        .with_resource_limits(limits);
    let (expanded, lines) = processor
        .expand_content_rewriting_with_line_map_and_abort(
            source,
            &root,
            &mut |location, _| rewrite(location),
            &rspice_core::abort_signal::NoAbort,
        )
        .map_err(|error| {
            PreparationError::new(
                PreparationStage::SourceChecks,
                first_unread(error).to_string(),
            )
        })?;
    Ok(ExpandedManualDependencies {
        expanded,
        canonical_origin: None,
        dependencies: processor.resolved_dependencies().to_vec(),
        source_lines: crate::execution::included_line_map(lines),
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// A deck whose library the run found beside its schematic and through a
    /// library folder names both by absolute path, as a person writes one,
    /// reads the same models from another folder with no search chain, and
    /// leaves the include the library itself writes as written.
    #[test]
    fn a_deck_names_the_files_its_includes_resolved_to() {
        let root =
            std::env::temp_dir().join(format!("rspice_named_includes_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // A run reads the design from its resolved path, which on Windows
        // starts with `\\?\`.
        let resolved = root.canonicalize().unwrap();
        let root = rspice_design::deck::plain_path(&resolved);
        let (project, library, elsewhere) = (
            root.join("project"),
            root.join("lib"),
            root.join("elsewhere"),
        );
        for folder in [&project, &library, &elsewhere] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(
            project.join("device.lib"),
            ".lib tt\n.include \"inner.inc\"\n.endl tt\n.lib ff\nRff a 0 4k\n.endl ff\n",
        )
        .unwrap();
        std::fs::write(project.join("inner.inc"), "Rtt a 0 9k\n").unwrap();
        std::fs::write(library.join("load.inc"), "Rload a 0 1k\n").unwrap();
        let deck = "deck\n.lib \"device.lib\" tt\n.include load.inc\nV1 a 0 1\n.op\n.end\n";
        let search = crate::netlist_preparation::IncludeSearchChain::resolve(
            std::slice::from_ref(&library),
            None,
        );
        let (expanded, dependencies) = expand_generated_dependencies_with_sealed_sources(
            deck,
            Some(&resolved.join("project").join("top.rsch")),
            &search,
            None,
        )
        .unwrap();

        let named = name_resolved_includes(deck, &dependencies);

        let quoted = |path: std::path::PathBuf| format!("\"{}\"", path.display());
        assert_eq!(
            named,
            format!(
                "deck\n.lib {} tt\n.include {}\nV1 a 0 1\n.op\n.end\n",
                quoted(project.join("device.lib")),
                quoted(library.join("load.inc"))
            )
        );
        let (moved, _) = expand_generated_dependencies_with_sealed_sources(
            &named,
            Some(&elsewhere.join("deck.cir")),
            &crate::netlist_preparation::IncludeSearchChain::default(),
            None,
        )
        .unwrap();
        assert_eq!(moved, expanded);
        assert!(
            moved.contains("Rtt a 0 9k") && moved.contains("Rload a 0 1k"),
            "{moved}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A library a drawing includes finds the data file it names beside
    /// itself, as it does in a deck, and not a file of that name beside the
    /// design. A line of the design's own is left as written.
    #[test]
    fn a_drawings_library_finds_its_data_file_beside_itself() {
        let root =
            std::env::temp_dir().join(format!("rspice_drawing_library_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("parts")).unwrap();
        for file in ["pad.s2p", "parts/pad.s2p"] {
            std::fs::write(root.join(file), "# MHz S RI R 50\n0 0 0 1 0 1 0 0 0\n").unwrap();
        }
        std::fs::write(
            root.join("parts/pads.lib"),
            ".model pad S TSTONEFILE=pad.s2p\n",
        )
        .unwrap();
        let project = root.join("amp.rspiceproj");
        std::fs::write(&project, "").unwrap();
        let (expanded, _) = expand_generated_dependencies_with_sealed_sources(
            "design\n.include parts/pads.lib\n.model own S TSTONEFILE=pad.s2p\n.end\n",
            Some(&project),
            &crate::netlist_preparation::IncludeSearchChain::default(),
            None,
        )
        .unwrap();
        assert!(
            expanded.contains(".model pad S TSTONEFILE=\"parts/pad.s2p\"")
                && expanded.contains(".model own S TSTONEFILE=pad.s2p"),
            "{expanded}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The deck of a design not saved yet reads a file named by its full
    /// path and one a library folder holds. A file named beside the design
    /// is refused at its line, also where the folder the program runs in
    /// holds one of that name.
    #[test]
    fn a_design_not_saved_yet_reads_nothing_from_the_working_folder() {
        let library =
            std::env::temp_dir().join(format!("rspice_unsaved_design_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&library);
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(library.join("load.inc"), "Rload a 0 1k\n").unwrap();
        let search = crate::netlist_preparation::IncludeSearchChain::resolve(
            std::slice::from_ref(&library),
            None,
        );
        let expand = |include: &str| {
            expand_generated_dependencies_with_sealed_sources(
                &format!("design\n.include {include}\n.end\n"),
                None,
                &search,
                None,
            )
        };
        let whole = library.join("load.inc").display().to_string();
        for named in ["load.inc", &format!("\"{whole}\"")] {
            let (expanded, _) = expand(named).unwrap();
            assert!(expanded.contains("Rload a 0 1k"), "{expanded}");
        }
        assert!(
            Path::new("Cargo.toml").exists(),
            "the working folder's file"
        );
        for named in ["Cargo.toml", "../rspice-simulation/Cargo.toml"] {
            let refusal = expand(named).unwrap_err();
            assert_eq!(
                refusal.message(),
                format!("{named} not found. Save the project to use a file next to it.")
            );
        }
        let _ = std::fs::remove_dir_all(&library);
    }
}
