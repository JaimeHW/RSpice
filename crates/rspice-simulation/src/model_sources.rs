//! Authentication and materialization of immutable model-source snapshots.

mod named_sources;
pub use named_sources::{PartNamedSources, named_model_sources};

mod catalog_sealing;
pub use catalog_sealing::{seal_catalog_execution_sources, seal_plan_execution_sources};

mod sections_in_effect;
pub use sections_in_effect::{FileSection, SectionsInEffect, sections_in_effect};

mod project_provenance;
pub use project_provenance::prepared_project_model_sources;
pub(crate) use project_provenance::prepared_project_model_sources_of;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use rspice_core::display_source_path;
#[cfg(not(target_arch = "wasm32"))]
use rspice_model_library::is_foreign_platform_absolute_path;
use rspice_model_library::shipped::{KeptDevice, RSPICE_LIBRARY};
use rspice_model_library::source_paths::{portable_dependency_target_key, portable_path_key};
use rspice_model_library::{
    CornerModelBinding, MaterializedPlanBinding, ModelExecutionPlan, ModelLibrary,
    ModelSourceAuthority, NamedModelSources, ProcessCorner, SourceBytes, first_unreachable_source,
    is_portable_absolute_path, resolve_materialized_definition_namespace,
};
use rspice_vocabulary::product::{ContentDigest, ModelSections};
use sha2::{Digest as _, Sha256};

/// One immutable, authenticated model-source snapshot for a simulation run.
/// The exact bytes are intentionally transient and are never serialized into
/// project/session state.
#[derive(Debug, Clone)]
pub struct SealedModelExecutionSources {
    bundle: rspice_core::netlist::SealedSourceBundle,
    sources: Vec<(PathBuf, String)>,
    edges: Vec<rspice_core::netlist::SealedSourceEdge>,
    model_library_source_paths: Vec<PathBuf>,
    libraries: Vec<SealedExecutionLibrary>,
    /// The source each component names for a definition.
    named_sources: NamedModelSources,
    /// The RSpice library's devices the design names, each with the text the
    /// project keeps of it: the last source of the lookup order.
    library_devices: Vec<KeptDevice>,
    /// The linked files whose bytes are not the ones read when they were
    /// added: the run reads them as they are now, and its log says so.
    changed_files: Vec<PathBuf>,
    /// The sections the nominal point reads of the files the run set's
    /// rows name: the reference selection reads them, and the test's own
    /// choice of every other file.
    nominal: ModelSections,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedModelLibraryVerilogARoot {
    pub path: PathBuf,
    pub netlist_alias: Option<String>,
    pub selected_module: Option<String>,
}

/// Exact model-library bytes and AHDL roots authenticated by one run seal.
/// PDK artifacts are intentionally excluded; they have their own
/// manifest-governed authority and compiler path.
#[derive(Debug, Clone)]
pub struct SealedModelLibraryVerilogAAuthority {
    closure_digest: ContentDigest,
    sources: Vec<(PathBuf, String)>,
    roots: Vec<SealedModelLibraryVerilogARoot>,
}

impl SealedModelLibraryVerilogAAuthority {
    pub fn closure_digest(&self) -> ContentDigest {
        self.closure_digest
    }

    pub fn sources(&self) -> &[(PathBuf, String)] {
        &self.sources
    }

    pub fn roots(&self) -> &[SealedModelLibraryVerilogARoot] {
        &self.roots
    }
}

#[derive(Debug, Clone)]
struct SealedExecutionLibrary {
    name: String,
    /// What every model block sealed from this library is labelled as. Settled
    /// at sealing time from the library's own provenance, because the sealed
    /// bundle is all a materializer has and a bundle path names bytes.
    provenance: String,
    root_path: PathBuf,
    corners: Vec<ProcessCorner>,
    section_chosen: Option<String>,
    allows_selected_section_override: bool,
}

/// One corner section materialized out of the sealed bundle, with the identity
/// needed to label it and the domains it covers.
struct MaterializedCornerSection {
    source_label: String,
    section: String,
    materialized_model_cards: String,
}

/// The model cards a process selection binds, and the Verilog-A source
/// directives its sections read, each with the file that wrote it.
///
/// The two are one materialization. A section's Verilog-A is part of what the
/// section binds, so the runtimes a deck installs are the ones the sections it
/// selected name, never those of a section it did not select.
struct MaterializedSelection {
    bindings: Vec<MaterializedPlanBinding>,
    veriloga: Vec<rspice_core::netlist::VerilogAInclude>,
}

impl SealedModelExecutionSources {
    /// Add the active root using exact portable identities from this sealed closure.
    /// Unresolved or ambiguous dependencies fail without consulting host search paths.
    pub fn bundle_for_root(
        &self,
        root_path: &Path,
        root_source: &str,
    ) -> Result<rspice_core::netlist::SealedSourceBundle, String> {
        if !is_portable_absolute_path(root_path) {
            return Err(format!(
                "The netlist's own path is not a full path: {}",
                display_source_path(root_path)
            ));
        }

        let root_key = portable_path_key(root_path);
        let matching_roots = self
            .sources
            .iter()
            .filter(|(path, _)| portable_path_key(path) == root_key)
            .collect::<Vec<_>>();
        if matching_roots.len() > 1 {
            return Err(format!(
                "Two of this run's model files are both read from '{}'",
                display_source_path(root_path)
            ));
        }

        let mut sources = self.sources.clone();
        let mut edges = self.edges.clone();
        if let Some((accepted_path, accepted_source)) = matching_roots.first().copied() {
            if accepted_source != root_source {
                return Err(format!(
                    "The netlist '{}' is also one of this run's model files, with different text",
                    display_source_path(root_path)
                ));
            }
            if accepted_path != root_path {
                for (path, _) in &mut sources {
                    if path == accepted_path {
                        *path = root_path.to_path_buf();
                    }
                }
                for edge in &mut edges {
                    if edge.owner == *accepted_path {
                        edge.owner = root_path.to_path_buf();
                    }
                    if edge.target == *accepted_path {
                        edge.target = root_path.to_path_buf();
                    }
                }
            }
        } else {
            sources.push((root_path.to_path_buf(), root_source.to_owned()));
        }

        let mut root_edge_keys = HashSet::new();
        for requested_path in root_external_source_paths(root_source) {
            let requested_path = rspice_core::netlist::normalize_source_path_literal(
                &requested_path,
            )
            .map_err(|error| {
                format!(
                    "'{}' includes a file by a path that cannot be read: {error}",
                    display_source_path(root_path)
                )
            })?;
            if !root_edge_keys.insert(requested_path.clone()) {
                continue;
            }
            if edges.iter().any(|edge| {
                portable_path_key(&edge.owner) == root_key && edge.requested_path == requested_path
            }) {
                continue;
            }

            let target_key = portable_dependency_target_key(root_path, &requested_path)?;
            let candidates = self
                .sources
                .iter()
                .filter(|(path, _)| portable_path_key(path) == target_key)
                .map(|(path, _)| path)
                .collect::<Vec<_>>();
            let target = match candidates.as_slice() {
                [target] => (*target).clone(),
                [] => {
                    return Err(format!(
                        "The file '{}' that '{}' reads is not among this run's model files",
                        requested_path,
                        display_source_path(root_path)
                    ));
                }
                _ => {
                    return Err(format!(
                        "The file '{}' that '{}' reads matches more than one of this run's model files",
                        requested_path,
                        display_source_path(root_path)
                    ));
                }
            };
            edges.push(rspice_core::netlist::SealedSourceEdge {
                owner: root_path.to_path_buf(),
                requested_path,
                target,
            });
        }

        rspice_core::netlist::SealedSourceBundle::try_new_with_edges(sources, edges)
            .map_err(|error| format!("The files the netlist reads cannot be put together: {error}"))
    }

    /// The model sources and `files`, the deck the project keeps as text
    /// and the files kept with it, as one bundle: a request the model
    /// sources' edges do not answer is read from beside the file that writes
    /// it, among the members.
    pub fn relative_bundle_with(
        &self,
        files: Vec<(PathBuf, String)>,
    ) -> Result<rspice_core::netlist::SealedSourceBundle, String> {
        rspice_core::netlist::SealedSourceBundle::try_new_relative_with_edges(
            self.sources.iter().cloned().chain(files),
            self.edges.iter().cloned(),
        )
        .map_err(|error| format!("The deck's files could not be read together: {error}"))
    }

    /// Expand an active root through the authenticated model source closure
    /// without consulting a filesystem.
    pub fn expand_root_dependencies(
        &self,
        root_path: &Path,
        root_source: &str,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<(String, Vec<rspice_core::netlist::ResolvedIncludeDependency>), String> {
        let bundle = self.bundle_for_root(root_path, root_source)?;
        let mut processor = rspice_core::netlist::IncludeProcessor::new_sealed(root_path, bundle);
        let expanded = processor
            .expand_content_with_abort(root_source, root_path, abort)
            .map_err(|error| {
                format!(
                    "The files '{}' reads cannot be put together: {error}",
                    display_source_path(root_path)
                )
            })?;
        Ok((expanded, processor.resolved_dependencies().to_vec()))
    }

    /// [`Self::expand_root_dependencies`], with the file and line that wrote
    /// each line of the expanded text.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn expand_root_dependencies_with_line_map(
        &self,
        root_path: &Path,
        root_source: &str,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<
        (
            String,
            rspice_core::netlist::ExpandedLineMap,
            Vec<rspice_core::netlist::ResolvedIncludeDependency>,
        ),
        String,
    > {
        let bundle = self.bundle_for_root(root_path, root_source)?;
        let mut processor = rspice_core::netlist::IncludeProcessor::new_sealed(root_path, bundle);
        let (expanded, lines) = processor
            .expand_content_rewriting_with_line_map_and_abort(
                root_source,
                root_path,
                &mut |_, _| None,
                abort,
            )
            .map_err(|error| {
                format!(
                    "The files '{}' reads cannot be put together: {error}",
                    display_source_path(root_path)
                )
            })?;
        Ok((expanded, lines, processor.resolved_dependencies().to_vec()))
    }

    /// Freeze the exact model namespace for the nominal run: each file the
    /// run set's rows name at the sections the nominal point reads of it,
    /// each other file with sections at the section the test chose of it,
    /// every other file whole. A run set's points read through
    /// [`Self::corner_model_bindings`], which keeps the same choice for
    /// every file no section row of the point names.
    pub fn reference_model_execution_plan(&self) -> Result<ModelExecutionPlan, String> {
        let materialized = self.reference_bindings()?.bindings;
        let selected_library_corners = self
            .entries_for(&self.nominal)?
            .into_iter()
            .map(|(library, corner)| {
                (
                    library.name.clone(),
                    corner.map(|corner| corner.name.clone()),
                )
            })
            .collect::<Vec<_>>();

        ModelExecutionPlan::try_new(selected_library_corners, materialized, &self.named_sources)
    }

    /// Materialize the exact model cards the nominal run reads.
    pub fn reference_model_cards(&self) -> Result<Vec<String>, String> {
        self.reference_model_execution_plan()
            .map(|plan| plan.model_cards())
    }

    /// Materialize every model section the points of a run set read, from
    /// this same immutable snapshot: for each of `section_sets`, the
    /// sections it names of the files it names, and of every other file the
    /// section the test chose of it.
    pub fn corner_model_bindings(
        &self,
        section_sets: &[ModelSections],
    ) -> Result<Vec<CornerModelBinding>, String> {
        let mut resolved = Vec::new();
        for sections in section_sets {
            let materialized = self.bindings_for(std::slice::from_ref(sections))?.bindings;
            let bindings =
                resolve_materialized_definition_namespace(materialized, &self.named_sources)?;
            resolved.extend(bindings);
        }
        Ok(resolved)
    }

    /// The section each library entry is read at for the points that read
    /// `sections`, in library order: the sections `sections` names for its
    /// files, each file's entries replaced by one entry per section at the
    /// place of its first, and for every other file with sections the
    /// section the test chose of it. `None` reads an entry whole.
    fn entries_for<'s>(
        &'s self,
        sections: &ModelSections,
    ) -> Result<Vec<(&'s SealedExecutionLibrary, Option<&'s ProcessCorner>)>, String> {
        let mut entries = Vec::with_capacity(self.libraries.len());
        let mut named: Vec<&str> = Vec::new();
        for library in &self.libraries {
            if let Some(read) = sections.of(&library.name) {
                if named
                    .iter()
                    .any(|file| file.eq_ignore_ascii_case(&library.name))
                {
                    continue;
                }
                named.push(&library.name);
                for section in read {
                    let corner = library
                        .corners
                        .iter()
                        .find(|corner| corner.name.eq_ignore_ascii_case(section) && seals(corner))
                        .ok_or_else(|| {
                            format!("Model file '{}' has no section '{section}'", library.name)
                        })?;
                    entries.push((library, Some(corner)));
                }
            } else if reads_whole(library) {
                // Every test reads every model file of the project, so a file
                // with no sections is read whole whatever the point.
                entries.push((library, None));
            } else {
                entries.push((library, Some(chosen_section(library)?)));
            }
        }
        if let Some(file) = sections.files().iter().find(|file| {
            !named
                .iter()
                .any(|held| held.eq_ignore_ascii_case(&file.file))
        }) {
            return Err(format!(
                "This test reads no model file '{}' for its sections",
                file.file
            ));
        }
        Ok(entries)
    }

    fn bindings_for(
        &self,
        section_sets: &[ModelSections],
    ) -> Result<MaterializedSelection, String> {
        self.bindings_labelled(section_sets.iter().map(|sections| (sections, sections)))
    }

    /// The nominal point's bindings: what it reads, each labelled as the
    /// reference selection, which the nominal run is.
    fn reference_bindings(&self) -> Result<MaterializedSelection, String> {
        let reference = ModelSections::chosen();
        self.bindings_labelled(std::iter::once((&self.nominal, &reference)))
    }

    /// The bindings each point reads, labelled by the sections each pair
    /// names it with.
    fn bindings_labelled<'s>(
        &self,
        points: impl IntoIterator<Item = (&'s ModelSections, &'s ModelSections)>,
    ) -> Result<MaterializedSelection, String> {
        let mut bindings = Vec::new();
        let mut veriloga = Vec::new();
        for (reads, point_sections) in points {
            for (library, corner) in self.entries_for(reads)? {
                match corner {
                    Some(corner) => {
                        let (sections, section_veriloga) =
                            self.materialize_library_corner(library, corner)?;
                        veriloga.extend(section_veriloga);
                        for section in sections {
                            let binding = MaterializedPlanBinding::try_new(
                                CornerModelBinding {
                                    sections: point_sections.clone(),
                                    source_label: section.source_label,
                                    section: Some(section.section),
                                    materialized_model_cards: section.materialized_model_cards,
                                },
                                library.name.clone(),
                                library.allows_selected_section_override,
                            )?;
                            bindings.push(binding);
                        }
                    }
                    None => {
                        let mut processor = rspice_core::netlist::IncludeProcessor::new_sealed(
                            &library.root_path,
                            self.bundle.clone(),
                        )
                        .reading_sources_through(rspice_core::library::importable_source_text);
                        let (materialized_model_cards, root_veriloga) = processor
                            .process_sealed_root_reading_veriloga(&library.root_path, None)
                            .map_err(|error| {
                                format!(
                                    "Model file '{}' cannot be read from '{}': {error}",
                                    library.name,
                                    display_source_path(&library.root_path)
                                )
                            })?;
                        veriloga.extend(root_veriloga);
                        let Some(materialized_model_cards) =
                            without_veriloga_source_directives(materialized_model_cards)
                        else {
                            continue;
                        };
                        let binding = MaterializedPlanBinding::try_new(
                            CornerModelBinding {
                                sections: point_sections.clone(),
                                source_label: library.provenance.clone(),
                                section: None,
                                materialized_model_cards,
                            },
                            library.name.clone(),
                            false,
                        )?;
                        bindings.push(binding);
                    }
                }
            }
            for device in &self.library_devices {
                bindings.push(MaterializedPlanBinding::try_new(
                    CornerModelBinding {
                        sections: point_sections.clone(),
                        source_label: RSPICE_LIBRARY.to_owned(),
                        section: None,
                        materialized_model_cards: device.text.clone(),
                    },
                    RSPICE_LIBRARY.to_owned(),
                    false,
                )?);
            }
        }
        Ok(MaterializedSelection { bindings, veriloga })
    }

    fn materialize_library_corner(
        &self,
        library: &SealedExecutionLibrary,
        corner: &ProcessCorner,
    ) -> Result<
        (
            Vec<MaterializedCornerSection>,
            Vec<rspice_core::netlist::VerilogAInclude>,
        ),
        String,
    > {
        if let Err(errors) = corner.validate_contract() {
            return Err(format!(
                "Model file '{}' has a corner '{}' whose sections do not go together: {}",
                library.name,
                corner.name,
                errors.join("; ")
            ));
        }
        let source_path = corner
            .file_path
            .as_deref()
            .unwrap_or(library.root_path.as_path());
        let bindings = corner.effective_section_bindings();
        if bindings.is_empty() {
            return Err(format!(
                "Model file '{}' has a corner '{}' that names no section",
                library.name, corner.name
            ));
        }

        let mut domains_by_section =
            BTreeMap::<(PathBuf, String), Vec<rspice_model_library::CornerSectionDomain>>::new();
        for binding in bindings {
            domains_by_section
                .entry((source_path.to_path_buf(), binding.section))
                .or_default()
                .push(binding.domain);
        }

        let mut sections = Vec::with_capacity(domains_by_section.len());
        let mut veriloga = Vec::new();
        for ((path, section), mut domains) in domains_by_section {
            domains.sort();
            domains.dedup();
            let mut processor =
                rspice_core::netlist::IncludeProcessor::new_sealed(&path, self.bundle.clone())
                    .reading_sources_through(rspice_core::library::importable_source_text);
            let (materialized_model_cards, section_veriloga) = processor
                .process_sealed_root_reading_veriloga(&path, Some(&section))
                .map_err(|error| {
                    format!(
                        "The {} section '{}' of model file '{}' cannot be read for corner '{}' from '{}': {error}",
                        domains
                            .iter()
                            .map(|domain| domain.label())
                            .collect::<Vec<_>>()
                            .join(" + "),
                        section,
                        library.name,
                        corner.name,
                        display_source_path(&path)
                    )
                })?;
            veriloga.extend(section_veriloga);
            let Some(materialized_model_cards) =
                without_veriloga_source_directives(materialized_model_cards)
            else {
                continue;
            };
            sections.push(MaterializedCornerSection {
                source_label: format!(
                    "{} [{}] ({})",
                    library.provenance,
                    section,
                    domains
                        .iter()
                        .map(|domain| domain.label())
                        .collect::<Vec<_>>()
                        .join(" + ")
                ),
                section,
                materialized_model_cards,
            });
        }
        Ok((sections, veriloga))
    }
}

/// A model library's materialized cards without its Verilog-A source
/// directives, or `None` when the directives were all there was.
///
/// Each directive a selected section reads is compiled from the sealed library
/// into a runtime of its own (`reference_model_library_veriloga_authority`,
/// `corner_model_library_veriloga_authority`), and the deck names that runtime
/// on an exact `.veriloga` line of its own. Spliced into the
/// deck as the library wrote it, the directive names a file the deck does not
/// carry, which the deck's source closure refuses, so a library that ships
/// Verilog-A could never run. A directive's continuation records go with it.
///
/// A library, or a section, of Verilog-A alone — a connection library of
/// connect rules, a set of behavioral devices — reaches the deck only as its
/// runtimes, and has no cards to bind.
pub(crate) fn without_veriloga_source_directives(cards: String) -> Option<String> {
    if !cards
        .lines()
        .any(|line| rspice_core::netlist::parse_veriloga_source_directive(line).is_some())
    {
        return Some(cards);
    }
    let mut kept = String::with_capacity(cards.len());
    let mut dropping = false;
    for line in cards.split_inclusive('\n') {
        if dropping && line.trim_start().starts_with('+') {
            continue;
        }
        dropping = rspice_core::netlist::parse_veriloga_source_directive(line.trim_end()).is_some();
        if !dropping {
            kept.push_str(line);
        }
    }
    kept.lines()
        .any(|line| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with('*')
        })
        .then_some(kept)
}

fn root_external_source_paths(source: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut inline_library_depth = 0usize;
    for line in source.lines() {
        let directive = line.split_whitespace().next().unwrap_or_default();
        if directive.eq_ignore_ascii_case(".endl") {
            inline_library_depth = inline_library_depth.saturating_sub(1);
            continue;
        }
        if let Some((path, section)) = rspice_core::netlist::parse_lib_directive(line) {
            if section.is_none() {
                inline_library_depth = inline_library_depth.saturating_add(1);
            } else if inline_library_depth == 0 {
                paths.push(path);
            }
            continue;
        }
        if inline_library_depth == 0
            && let Some(path) = rspice_core::netlist::parse_include_directive(line)
        {
            paths.push(path);
        }
    }
    paths
}

/// Authenticate selected library bytes and freeze their materialization inputs.
///
/// The caller validates live catalog decisions and plan bindings before selecting
/// libraries. This checks the complete pinned byte closure through the supplied
/// host reader; it does not authorize publication or dispatch into a live project.
pub fn seal_model_sources<F>(
    libraries: Vec<(&ModelLibrary, Option<String>)>,
    named_sources: NamedModelSources,
    mut read_external: F,
) -> Result<SealedModelExecutionSources, String>
where
    F: FnMut(&Path) -> Result<Vec<u8>, String>,
{
    // The final flag selects retained project bytes (`true`) or a live,
    // re-authenticated external read (`false`). A path can never mix the
    // two authorities across libraries.
    let mut expected_sources =
        BTreeMap::<PathBuf, (Option<ContentDigest>, Vec<String>, bool)>::new();
    let mut retained_sources = BTreeMap::<PathBuf, SourceBytes>::new();
    let mut expected_edges = BTreeMap::<(PathBuf, String), PathBuf>::new();
    let mut sealed_libraries = Vec::with_capacity(libraries.len());
    for (library, section_chosen) in libraries {
        let root_path = library.root_path.as_ref().ok_or_else(|| {
            format!(
                "Model file '{}' does not say where it is read from; add the file again",
                library.name
            )
        })?;
        // Both a project-owned library and a retained import carry their bytes in
        // the project, so both are sealed from those bytes rather than re-read
        // from a host path that may not exist here.
        let retained = library.source_authority.uses_retained_bytes();
        if library.source_closure.is_empty() {
            // A linked file with nothing read when it was added is read as
            // it is now. A kept file is its bytes, so it has them.
            if retained {
                return Err(format!(
                    "The project keeps no text for model file '{}'; add the file again",
                    library.name
                ));
            }
            expected_sources
                .entry(root_path.clone())
                .or_insert((None, Vec::new(), false))
                .1
                .push(library.name.clone());
        } else if !library
            .source_closure
            .iter()
            .any(|source| source.path == *root_path)
        {
            return Err(format!(
                "The files kept for model file '{}' do not include the file itself, '{}'; add the file again",
                library.name,
                display_source_path(root_path)
            ));
        }

        let source_paths = library
            .source_closure
            .iter()
            .map(|source| source.path.clone())
            .collect::<HashSet<_>>();

        for source in &library.source_closure {
            #[cfg(not(target_arch = "wasm32"))]
            if !retained && is_foreign_platform_absolute_path(&source.path) {
                return Err(format!(
                    "Model file '{}' reads '{}', a path of another operating system; locate the file on this computer before running",
                    library.name,
                    display_source_path(&source.path)
                ));
            }
            if !is_portable_absolute_path(&source.path) {
                return Err(format!(
                    "Model file '{}' reads '{}', which is not a full path; add the file again",
                    library.name,
                    display_source_path(&source.path)
                ));
            }
            match expected_sources.entry(source.path.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert((Some(source.digest), vec![library.name.clone()], retained));
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    // Two linked files read one dependency as it is now, so
                    // the bytes each read when it was added do not matter.
                    if retained && entry.get().0.is_some_and(|digest| digest != source.digest) {
                        return Err(format!(
                            "Two model files of the project keep different copies of '{}'; add them again",
                            display_source_path(&source.path)
                        ));
                    }
                    if entry.get().2 != retained {
                        return Err(format!(
                            "'{}' is read by one model file that is copied into the project and by another that is linked; keep both the same way",
                            display_source_path(&source.path)
                        ));
                    }
                    entry.get_mut().1.push(library.name.clone());
                }
            }
        }
        if library.source_edges.is_empty()
            && let Some(unresolved) = library
                .source_closure
                .iter()
                .find(|source| source.path != *root_path)
        {
            return Err(format!(
                "Model file '{}' was read with '{}', but does not say which of its files includes it; add the file again",
                library.name,
                display_source_path(&unresolved.path)
            ));
        }
        if !library.source_edges.is_empty()
            && let Some(unreachable) =
                first_unreachable_source(root_path, &library.source_closure, &library.source_edges)
        {
            return Err(format!(
                "Model file '{}' was read with '{}', which neither '{}' nor any file it reads includes; add the file again",
                library.name,
                display_source_path(unreachable),
                display_source_path(root_path)
            ));
        }
        for edge in &library.source_edges {
            if !source_paths.contains(&edge.owner) || !source_paths.contains(&edge.target) {
                return Err(format!(
                    "Model file '{}' says that '{}' includes '{}', and one of the two was not kept; add the file again",
                    library.name,
                    display_source_path(&edge.owner),
                    display_source_path(&edge.target)
                ));
            }
            let requested_path = rspice_core::netlist::normalize_source_path_literal(
                &edge.requested_path,
            )
            .map_err(|error| {
                format!(
                    "Model file '{}' includes a file by a path that cannot be read: {error}",
                    library.name
                )
            })?;
            let key = (edge.owner.clone(), requested_path);
            if let Some(existing) = expected_edges.get(&key) {
                if existing != &edge.target {
                    return Err(format!(
                        "Two model files read different files for '{}' in '{}'; add them again",
                        key.1,
                        display_source_path(&key.0)
                    ));
                }
            } else {
                expected_edges.insert(key, edge.target.clone());
            }
        }
        if !library.source_contents.is_empty() {
            if library.source_contents.len() != library.source_closure.len() {
                return Err(format!(
                    "The project does not keep the text of every file that model file '{}' reads; add the file again",
                    library.name
                ));
            }
            for (pin, content) in library.source_closure.iter().zip(&library.source_contents) {
                if pin.path != content.path {
                    return Err(format!(
                        "The text kept for model file '{}' is not listed in the same order as its files, at '{}'; add the file again",
                        library.name,
                        display_source_path(&pin.path)
                    ));
                }
                if content.bytes.digest() != pin.digest {
                    return Err(format!(
                        "The text model file '{}' keeps of '{}' is damaged; add the file again",
                        library.name,
                        display_source_path(&pin.path)
                    ));
                }
                match retained_sources.entry(content.path.clone()) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(content.bytes.clone());
                    }
                    std::collections::btree_map::Entry::Occupied(entry)
                        if entry.get() != &content.bytes =>
                    {
                        return Err(format!(
                            "Two model files of the project keep different copies of '{}'; add them again",
                            display_source_path(&content.path)
                        ));
                    }
                    std::collections::btree_map::Entry::Occupied(_) => {}
                }
            }
        }
        if retained {
            let Some(digest) = library.source_authority.retained_root_digest() else {
                unreachable!("retained authority was checked above")
            };
            if library.source_contents.len() != library.source_closure.len() {
                return Err(format!(
                    "The project does not keep the text of every file that model file '{}' reads; add the file again",
                    library.name
                ));
            }
            if library
                .source_closure
                .iter()
                .find(|source| source.path == *root_path)
                .is_none_or(|source| source.digest != digest)
            {
                return Err(format!(
                    "The text the project keeps of model file '{}' is not its latest version; add the file again",
                    library.name
                ));
            }
        }

        // Seal the corner definitions themselves, not just their names: a
        // corner carries the section bindings and source path that
        // materializing a process card needs, and re-deriving them from a
        // name after sealing would reopen the very state the seal fixes.
        let mut corners = library
            .corners
            .values()
            .filter(|corner| seals(corner))
            .cloned()
            .collect::<Vec<_>>();
        corners.sort_by_key(|corner| corner.name.to_ascii_lowercase());
        if let Some(pair) = corners
            .windows(2)
            .find(|pair| pair[0].name.eq_ignore_ascii_case(&pair[1].name))
        {
            return Err(format!(
                "Model file '{}' has two corners that differ only in capital letters, '{}' and '{}'",
                library.name, pair[0].name, pair[1].name
            ));
        }
        for corner in &corners {
            let Some(source_path) = corner.file_path.as_ref() else {
                continue;
            };
            if !source_paths.contains(source_path) {
                return Err(format!(
                    "Model file '{}' has a corner '{}' that reads '{}', which is not one of its files",
                    library.name,
                    corner.name,
                    display_source_path(source_path)
                ));
            }
        }
        sealed_libraries.push(SealedExecutionLibrary {
            name: library.name.clone(),
            provenance: library.provenance_label(),
            root_path: root_path.clone(),
            corners,
            section_chosen,
            allows_selected_section_override: matches!(
                library.source_authority,
                ModelSourceAuthority::ProjectOwned { .. }
            ),
        });
    }

    for ((owner, requested_path), target) in &expected_edges {
        if !expected_sources.contains_key(owner) || !expected_sources.contains_key(target) {
            return Err(format!(
                "'{}' includes '{}' as '{}', and one of the two files was not kept; add the model file again",
                display_source_path(owner),
                display_source_path(target),
                requested_path
            ));
        }
    }

    let mut authenticated_sources = Vec::with_capacity(expected_sources.len());
    let mut changed_files = Vec::new();
    for (path, (expected_digest, owners, retained)) in expected_sources {
        let bytes = if retained {
            retained_sources.remove(&path).ok_or_else(|| {
                format!(
                    "The project keeps no text for '{}' (used by {}); add the file again",
                    display_source_path(&path),
                    owners.join(", ")
                )
            })?
        } else {
            SourceBytes::from(read_external(&path).map_err(|error| {
                format!(
                    "The model file '{}' (used by {}) cannot be read: {error}",
                    display_source_path(&path),
                    owners.join(", ")
                )
            })?)
        };
        let actual_digest = bytes.digest();
        if let Some(expected_digest) = expected_digest
            && actual_digest != expected_digest
        {
            // A linked file is read as it is now; the log says it changed.
            if !retained {
                changed_files.push(path.clone());
            } else {
                return Err(format!(
                    "The project's copy of '{}' is damaged; add the file again",
                    display_source_path(&path)
                ));
            }
        }
        let content = bytes.read().map_err(|error| {
            format!(
                "The model file '{}' is not text RSpice can read: {error}",
                display_source_path(&path),
            )
        })?;
        authenticated_sources.push((path, content.to_owned()));
    }

    let edges = expected_edges
        .into_iter()
        .map(
            |((owner, requested_path), target)| rspice_core::netlist::SealedSourceEdge {
                owner,
                requested_path,
                target,
            },
        )
        .collect::<Vec<_>>();
    let bundle = rspice_core::netlist::SealedSourceBundle::try_new_with_edges(
        authenticated_sources.clone(),
        edges.clone(),
    )
    .map_err(|error| format!("The run's model files cannot be put together: {error}"))?;
    Ok(SealedModelExecutionSources {
        bundle,
        model_library_source_paths: authenticated_sources
            .iter()
            .map(|(path, _)| path.clone())
            .collect(),
        sources: authenticated_sources,
        edges,
        libraries: sealed_libraries,
        named_sources,
        library_devices: Vec::new(),
        changed_files,
        nominal: ModelSections::chosen(),
    })
}

impl SealedModelExecutionSources {
    /// These sources, the nominal point reading `nominal` of the files the
    /// run set's rows name, as the run set's `nominal_sections` says them:
    /// the reference selection then reads what the nominal point reads.
    #[must_use]
    pub(crate) fn reading_nominal(mut self, nominal: ModelSections) -> Self {
        self.nominal = nominal;
        self
    }

    /// These sources, with the RSpice library's devices `devices` after them.
    #[must_use]
    pub(crate) fn with_library_devices(mut self, devices: Vec<KeptDevice>) -> Self {
        self.library_devices = devices;
        self
    }

    /// The linked model files whose bytes changed since they were added,
    /// which the run reads as they are now.
    pub fn changed_model_files(&self) -> &[PathBuf] {
        &self.changed_files
    }

    pub(crate) fn export_sources(&self) -> &[(PathBuf, String)] {
        &self.sources
    }

    /// The model-library Verilog-A the reference selection's sections name:
    /// what a deck carrying the reference model cards installs.
    ///
    /// The selection is the one [`Self::reference_model_execution_plan`] binds
    /// cards from, so the runtimes and the cards can never come from two
    /// different sections.
    pub fn reference_model_library_veriloga_authority(
        &self,
    ) -> Result<Option<SealedModelLibraryVerilogAAuthority>, String> {
        let selection = self.reference_bindings()?;
        self.model_library_veriloga_authority(selection.veriloga)
    }

    /// The model-library Verilog-A the points reading `sections` name: what a
    /// deck materialized from [`Self::corner_model_bindings`] for them
    /// installs in place of the reference selection's.
    ///
    /// Corner libraries commonly bind one alias to a different source in each
    /// section. Each corner's runtimes are therefore its own: compiled from
    /// its sections, keyed by a digest of them, and never installed beside
    /// another corner's in one deck.
    pub(crate) fn corner_model_library_veriloga_authority(
        &self,
        sections: &ModelSections,
    ) -> Result<Option<SealedModelLibraryVerilogAAuthority>, String> {
        let selection = self.bindings_for(std::slice::from_ref(sections))?;
        self.model_library_veriloga_authority(selection.veriloga)
    }

    /// The authority for exactly the directives a selection read, each
    /// resolved through the sealed edge of the file that wrote it.
    fn model_library_veriloga_authority(
        &self,
        veriloga: Vec<rspice_core::netlist::VerilogAInclude>,
    ) -> Result<Option<SealedModelLibraryVerilogAAuthority>, String> {
        let model_paths = self
            .model_library_source_paths
            .iter()
            .map(|path| portable_path_key(path))
            .collect::<HashSet<_>>();
        let mut sources = self
            .sources
            .iter()
            .filter(|(path, _)| model_paths.contains(&portable_path_key(path)))
            .cloned()
            .collect::<Vec<_>>();
        sources.sort_by(|left, right| left.0.cmp(&right.0));

        let mut roots = Vec::<SealedModelLibraryVerilogARoot>::new();
        for include in veriloga {
            let Some(owner) = include.origin.path.as_deref() else {
                return Err(format!(
                    "No model file says where it reads the Verilog-A file '{}'",
                    display_source_path(&include.file_path)
                ));
            };
            let requested = rspice_core::netlist::normalize_source_path_literal(
                &include.file_path.to_string_lossy(),
            )
            .map_err(|error| {
                format!(
                    "'{}' names a Verilog-A file that cannot be read: {error}",
                    display_source_path(owner)
                )
            })?;
            let matches = self
                .edges
                .iter()
                .filter(|edge| {
                    portable_path_key(&edge.owner) == portable_path_key(owner)
                        && rspice_core::netlist::normalize_source_path_literal(&edge.requested_path)
                            .is_ok_and(|edge_requested| edge_requested == requested)
                })
                .collect::<Vec<_>>();
            let [edge] = matches.as_slice() else {
                return Err(format!(
                    "The Verilog-A file '{}' that '{}' reads was found in {} places instead of one; add the model file again",
                    requested,
                    display_source_path(owner),
                    matches.len()
                ));
            };
            if !model_paths.contains(&portable_path_key(&edge.target)) {
                return Err(format!(
                    "The Verilog-A file '{}' is not among the run's model files; add the model file again",
                    requested
                ));
            }
            roots.push(SealedModelLibraryVerilogARoot {
                path: edge.target.clone(),
                netlist_alias: include.model_name,
                selected_module: include.selected_module,
            });
        }
        roots.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| left.selected_module.cmp(&right.selected_module))
                .then_with(|| {
                    left.netlist_alias
                        .as_deref()
                        .unwrap_or_default()
                        .cmp(right.netlist_alias.as_deref().unwrap_or_default())
                })
        });
        roots.dedup();
        for pair in roots.windows(2) {
            if portable_path_key(&pair[0].path) == portable_path_key(&pair[1].path)
                && pair[0].selected_module == pair[1].selected_module
                && pair[0].netlist_alias != pair[1].netlist_alias
            {
                return Err(format!(
                    "The Verilog-A file '{}' is included under two different model names",
                    display_source_path(&pair[1].path)
                ));
            }
        }
        // One deck names one model per alias. Different sections may bind an
        // alias to different sources, because a deck selects one of them; the
        // sections one deck selects together may not.
        let mut bound_aliases = BTreeMap::<String, &SealedModelLibraryVerilogARoot>::new();
        for root in &roots {
            let Some(alias) = root.netlist_alias.as_deref() else {
                continue;
            };
            if let Some(bound) = bound_aliases.insert(alias.to_ascii_uppercase(), root)
                && (portable_path_key(&bound.path) != portable_path_key(&root.path)
                    || bound.selected_module != root.selected_module)
            {
                return Err(format!(
                    "The model name '{alias}' stands for both '{}' and '{}' in the sections this run reads",
                    display_source_path(&bound.path),
                    display_source_path(&root.path)
                ));
            }
        }
        if roots.is_empty() {
            return Ok(None);
        }

        let mut hasher = Sha256::new();
        hasher.update(b"rspice.sealed-model-library-veriloga/v2\0");
        for (path, source) in &sources {
            let path = portable_path_key(path);
            hasher.update((path.len() as u64).to_le_bytes());
            hasher.update(path.as_bytes());
            hasher.update((source.len() as u64).to_le_bytes());
            hasher.update(source.as_bytes());
        }
        for root in &roots {
            let path = portable_path_key(&root.path);
            hasher.update((path.len() as u64).to_le_bytes());
            hasher.update(path.as_bytes());
            if let Some(module) = &root.selected_module {
                hasher.update((module.len() as u64).to_le_bytes());
                hasher.update(module.as_bytes());
            } else {
                hasher.update(0_u64.to_le_bytes());
            }
            if let Some(alias) = &root.netlist_alias {
                hasher.update((alias.len() as u64).to_le_bytes());
                hasher.update(alias.as_bytes());
            } else {
                hasher.update(0_u64.to_le_bytes());
            }
        }
        Ok(Some(SealedModelLibraryVerilogAAuthority {
            closure_digest: ContentDigest::from_bytes(hasher.finalize().into()),
            sources,
            roots,
        }))
    }
}

/// Whether a library a run reads is read whole at every point: it has no
/// section to bind and the test picks none.
fn reads_whole(library: &SealedExecutionLibrary) -> bool {
    library.corners.is_empty() && library.section_chosen.is_none()
}

/// The section the test chose of `library`, which every point that names
/// none of the file's sections reads, or why there is none to read: the
/// file is named as the Models card names it.
fn chosen_section(library: &SealedExecutionLibrary) -> Result<&ProcessCorner, String> {
    let chosen = library.section_chosen.as_deref().ok_or_else(|| {
        let file = library.root_path.file_name().map_or_else(
            || library.name.clone(),
            |name| name.to_string_lossy().into_owned(),
        );
        format!("Choose a section for {file}")
    })?;
    library
        .corners
        .iter()
        .find(|corner| corner.name.eq_ignore_ascii_case(chosen))
        .ok_or_else(|| format!("Model file '{}' has no section '{chosen}'", library.name))
}

/// Whether sealing keeps `corner`. A corner with no source and no section
/// materializes nothing, so a run never binds it.
fn seals(corner: &ProcessCorner) -> bool {
    corner.file_path.is_some() || !corner.section_bindings.is_empty()
}

#[cfg(test)]
pub(crate) mod tests;
