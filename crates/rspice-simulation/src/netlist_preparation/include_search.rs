//! The project's ordered include search chain.
//!
//! One owner decides two things the rest of the application must not decide
//! twice: how the persisted entries become host directories, and which engine
//! entry point a host-file parse goes through. Every surface that resolves a
//! `.include`, `.inc` or `.lib` against the filesystem — the live editor, the
//! prepared-run expansion that seals a deck's dependencies, and the engine
//! bridge — walks this chain, so a relative name can never resolve one way in
//! the navigator and another way in the run.

use std::path::{Path, PathBuf};

use rspice_core::abort_signal::AbortSignal;
use rspice_core::netlist::{IncludeProcessor, NetlistParseOptions, ParseWithAbortError};

/// One persisted entry, resolved against the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeSearchEntry {
    authored: PathBuf,
    resolved: PathBuf,
    placed: bool,
}

impl IncludeSearchEntry {
    /// The entry exactly as the project persists it.
    pub fn authored(&self) -> &Path {
        &self.authored
    }

    /// The host directory the entry resolves to.
    pub fn resolved(&self) -> &Path {
        &self.resolved
    }

    /// Whether the entry names one directory of this host, there or not. A
    /// relative one does so only beside a saved project.
    pub const fn is_placed(&self) -> bool {
        self.placed
    }

    /// Whether that directory is present on this host. The disk is asked, and
    /// a share out of reach can take long to answer.
    pub fn exists(&self) -> bool {
        self.placed && directory_exists(&self.resolved)
    }
}

/// The folder a stored `entry` names: from `folder` when it is relative, `\`
/// being read as a separator on every system, since a project written on
/// Windows can be opened on another; itself when it is a whole path.
#[must_use]
pub fn include_folder_from(folder: &Path, entry: &Path) -> PathBuf {
    if entry.is_absolute() {
        return entry.to_path_buf();
    }
    let entry = entry.to_string_lossy();
    folder.join(entry.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR))
}

/// The project's ordered include search chain, resolved to host directories.
///
/// A relative entry is relative to the project's data root, so a moved project
/// folder keeps resolving; an absolute entry is a host decision and is taken as
/// written. A project that has never been saved has no data root, so a relative
/// entry cannot be resolved and is reported as missing rather than guessed at
/// against the process working directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IncludeSearchChain {
    entries: Vec<IncludeSearchEntry>,
    explicit_only: bool,
    editor_sources: Vec<(PathBuf, std::sync::Arc<str>)>,
}

impl IncludeSearchChain {
    /// Keep the declaring directory and explicitly supplied paths while
    /// excluding process-wide and working-directory fallbacks.
    #[must_use]
    pub fn with_explicit_search(mut self, explicit_only: bool) -> Self {
        self.explicit_only = explicit_only;
        self
    }

    /// Resolve the persisted entries against a project data root.
    #[must_use]
    pub fn resolve(authored: &[PathBuf], data_root: Option<&Path>) -> Self {
        Self {
            editor_sources: Vec::new(),
            explicit_only: false,
            entries: authored
                .iter()
                .map(|entry| {
                    let placed = entry.is_absolute() || data_root.is_some();
                    let resolved = match data_root {
                        Some(root) => include_folder_from(root, entry),
                        None => entry.clone(),
                    };
                    IncludeSearchEntry {
                        authored: entry.clone(),
                        resolved,
                        placed,
                    }
                })
                .collect(),
        }
    }

    /// The chain a project's includes resolve through: the project's own
    /// entries in its order, then the library folders this host adds, in
    /// theirs. The project's come first, so where both hold a name the
    /// project's file wins.
    ///
    /// Every surface that resolves a project's includes — a run, a check, a
    /// configuration's seal and the live editor — builds its chain here, so
    /// no two of them can walk different ones.
    ///
    /// A library folder belongs to the host, not the project, so only one
    /// named by a full path is searched. One the chain already holds is not
    /// added again, so the engine numbers its search paths as the chain does.
    #[must_use]
    pub fn for_project(
        project: &rspice_project_contract::ProjectDescriptor,
        library_folders: &[PathBuf],
    ) -> Self {
        let mut chain = Self::resolve(project.include_search_paths(), project.data_root());
        for folder in library_folders {
            if !folder.is_absolute() || chain.entries.iter().any(|entry| entry.resolved == *folder)
            {
                continue;
            }
            chain.entries.push(IncludeSearchEntry {
                authored: folder.clone(),
                resolved: folder.clone(),
                placed: true,
            });
        }
        chain
    }

    /// Every entry, in the order the resolver walks them.
    #[must_use]
    pub fn entries(&self) -> &[IncludeSearchEntry] {
        &self.entries
    }

    /// Whether this host can say anything about a search directory's presence.
    ///
    /// The browser has no host filesystem, so a row there states the chain's
    /// order and stops rather than calling every entry missing.
    #[must_use]
    pub const fn states_presence() -> bool {
        cfg!(not(target_arch = "wasm32"))
    }

    /// The host directories, in order, as the engine consumes them.
    #[must_use]
    pub fn directories(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .map(|entry| entry.resolved.clone())
            .collect()
    }

    /// The editor-provided input for one preparation or live check.
    pub fn with_editor_sources(mut self, files: Vec<(PathBuf, std::sync::Arc<str>)>) -> Self {
        self.editor_sources = files;
        self
    }

    /// Seed an include processor with this chain, in order.
    pub fn apply_to(&self, processor: &mut IncludeProcessor) {
        if self.explicit_only {
            processor.restrict_to_explicit_search();
        }
        for (path, text) in &self.editor_sources {
            processor.add_editor_source(path, text.clone());
        }
        for entry in &self.entries {
            processor.add_lib_path(entry.resolved.clone());
        }
    }

    /// Parse a host-backed deck, choosing the search-path entry point exactly
    /// when the project states a chain.
    ///
    /// This is the only place that choice is made. A parse without a source
    /// path resolves nothing from the host and never reaches the chain.
    pub fn parse_with_abort(
        &self,
        input: &str,
        source_path: Option<&Path>,
        options: NetlistParseOptions,
        abort: &dyn AbortSignal,
    ) -> Result<rspice_core::Netlist, ParseWithAbortError> {
        // A run reads a deck's includes from the deck's folder and never from
        // the process's working directory, so the deck is checked from there
        // too, and a missing file names the folders the run would look in.
        let mut options = options;
        options.explicit_search_paths_only |= self.explicit_only;
        let folder = |path: &Path| -> PathBuf {
            if path.is_dir() {
                path.to_path_buf()
            } else {
                path.parent().unwrap_or(Path::new(".")).to_path_buf()
            }
        };
        match source_path {
            Some(path) if !self.editor_sources.is_empty() || !self.entries.is_empty() => {
                rspice_core::Netlist::parse_with_editor_sources_and_abort(
                    input,
                    path,
                    &self.directories(),
                    &folder(path),
                    &self.editor_sources,
                    options,
                    abort,
                )
            }
            Some(path) => rspice_core::Netlist::parse_with_path_and_execution_dir_and_abort(
                input,
                path,
                &folder(path),
                options,
                abort,
            ),
            None => rspice_core::Netlist::parse_with_options_and_abort(input, options, abort),
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn directory_exists(_path: &Path) -> bool {
    // The browser build has no host filesystem to state anything about.
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn directory_exists(path: &Path) -> bool {
    path.is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_with_no_data_root_cannot_place_a_relative_entry() {
        let chain = IncludeSearchChain::resolve(&[PathBuf::from("models")], None);

        assert_eq!(chain.entries()[0].resolved(), Path::new("models"));
        assert!(
            !chain.entries()[0].is_placed(),
            "an unsaved project must not resolve a relative entry against the process directory"
        );
    }

    #[test]
    fn library_folders_follow_the_project_paths_and_are_searched_once() {
        let root = std::env::temp_dir().join("rspice-include-search-project");
        let mut project = rspice_project_contract::ProjectDescriptor::default();
        project
            .set_include_search_paths(vec![PathBuf::from("models")])
            .expect("a relative project path");
        project.path = Some(root.join("design.rspice"));
        let library = std::env::temp_dir().join("rspice-include-search-library");

        let chain = IncludeSearchChain::for_project(
            &project,
            &[
                library.clone(),
                PathBuf::from("relative"),
                library.clone(),
                root.join("models"),
            ],
        );

        assert_eq!(chain.directories(), vec![root.join("models"), library]);
    }
}
