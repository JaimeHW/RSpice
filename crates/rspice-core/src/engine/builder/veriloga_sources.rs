//! Resolve a deck's Verilog sources before allocating mixed instances.
//!
//! Group module selections by source so one active closure supplies their
//! compilation and connection rules. Freeze discovery before executable
//! elaboration, bound retained source closures, and key runtime variants by
//! selected rules and the original model specialization. The sources of a
//! design with several are one compilation unit, read in deck order.

use super::connect_modules::DesignConnectRules;
use super::veriloga_cache::{
    CachedVerilogAModel, canonicalize_for_cache, is_sealed_veriloga_virtual_path,
    lookup_cached_veriloga_with_limits_and_abort, lookup_registered_connection_library,
    prepare_veriloga_unit,
};
use crate::abort_signal::AbortSignal;
use crate::netlist::VerilogAInclude;
use crate::{ElaborationError, ElaborationErrorKind, ResourceLimits, SimulationError};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Every refusal here is about one `.VERILOGA` source, so the source is the
/// subject and the span points at the file. No instance has been reached yet:
/// sources resolve once for the whole design, before any X-card is bound.
fn source_refusal(
    path: &Path,
    kind: ElaborationErrorKind,
    detail: impl Into<String>,
) -> SimulationError {
    ElaborationError::new(kind, detail).in_source(path).into()
}

/// A hint for diagnostics about independently loaded files, never for selection.
fn lexical_design_units(path: &Path) -> Vec<(bool, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut words = Vec::new();
    let mut characters = text.char_indices().peekable();
    while let Some((at, character)) = characters.next() {
        match character {
            '/' if characters.peek().is_some_and(|(_, next)| *next == '/') => {
                characters.find(|(_, character)| *character == '\n');
            }
            '/' if characters.peek().is_some_and(|(_, next)| *next == '*') => {
                characters.next();
                let mut previous = ' ';
                characters.find(|(_, character)| {
                    let closes = previous == '*' && *character == '/';
                    previous = *character;
                    closes
                });
            }
            '"' => {
                let mut escaped = false;
                characters.find(|(_, character)| {
                    let closes = !escaped && *character == '"';
                    escaped = !escaped && *character == '\\';
                    closes
                });
            }
            character if character.is_ascii_alphabetic() || "_`$\\".contains(character) => {
                let mut end = at + character.len_utf8();
                while let Some(&(next_at, next)) = characters.peek() {
                    if !(next.is_ascii_alphanumeric() || "_$".contains(next)) {
                        break;
                    }
                    end = next_at + next.len_utf8();
                    characters.next();
                }
                words.push(&text[at..end]);
            }
            _ => {}
        }
    }
    words
        .windows(2)
        .filter(|pair| matches!(pair[0], "module" | "macromodule" | "paramset"))
        .map(|pair| (pair[0] == "paramset", pair[1].to_owned()))
        .collect()
}

/// Select from the frozen, preprocessed declarations of this file, including
/// declarations in its headers. A name several paramsets share selects the
/// whole group. Leave an unrequested file to its usual selection diagnostic.
fn selections_for_instance<'a>(
    selected: Option<&str>,
    declared: &[&'a str],
    requested: &impl Fn(&str) -> bool,
) -> Vec<&'a str> {
    match selected {
        Some(selected) if declared.contains(&selected) => Vec::new(),
        Some(selected) => declared
            .iter()
            .copied()
            .filter(|module| {
                rspice_veriloga::paramset_overload(module).is_some_and(|(name, _)| name == selected)
            })
            .collect(),
        None if declared.len() < 2 => Vec::new(),
        None => declared
            .iter()
            .copied()
            .filter(|module| requested(module))
            .collect(),
    }
}

#[derive(Default)]
struct DependencyVersions {
    observed: HashMap<PathBuf, ([u8; 32], PathBuf)>,
}

impl DependencyVersions {
    fn record(
        &mut self,
        root: &Path,
        path: &Path,
        identity: [u8; 32],
    ) -> Result<(), SimulationError> {
        match self.observed.entry(path.to_path_buf()) {
            std::collections::hash_map::Entry::Occupied(previous) => {
                let (first_identity, first_root) = previous.get();
                if first_identity != &identity {
                    return Err(source_refusal(
                        path,
                        ElaborationErrorKind::MissingSource,
                        format!(
                            "this dependency changed while sources '{}' and '{}' were being elaborated; retry with a stable source snapshot",
                            first_root.display(),
                            root.display()
                        ),
                    ));
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert((identity, root.to_path_buf()));
            }
        }
        Ok(())
    }
}

/// A frozen preparation or authenticated cache registration. Discover every
/// group's rules before compiling any hierarchy which could need those rules.
struct SourceGroup {
    indices: Vec<usize>,
    prepared: Option<rspice_veriloga::PreparedRuntimeSource>,
}

/// The compiler's resolution for a plain `wreal`, as the deck's `.options
/// wreal_resolution` names it.
pub(super) fn wreal_resolution(
    option: Option<crate::netlist::WrealResolution>,
) -> rspice_veriloga::canonical_ir::digital::DigitalRealResolution {
    use crate::netlist::WrealResolution as Deck;
    use rspice_veriloga::canonical_ir::digital::DigitalRealResolution as Resolution;
    match option.unwrap_or_default() {
        Deck::Single => Resolution::Single,
        Deck::Sum => Resolution::Sum,
        Deck::Average => Resolution::Average,
        Deck::Minimum => Resolution::Minimum,
        Deck::Maximum => Resolution::Maximum,
    }
}

pub(super) struct ResolvedIncludes<'a> {
    pub(super) sources: Cow<'a, [VerilogAInclude]>,
    pub(super) models: Vec<Option<CachedVerilogAModel>>,
}

pub(super) fn resolve_includes<'a>(
    netlist: &'a crate::Netlist,
    elements: &[crate::netlist::Element],
    library_map: Option<&Path>,
    rules: &mut DesignConnectRules,
    deck: &super::veriloga_cache::DeckHdl,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<ResolvedIncludes<'a>, SimulationError> {
    use super::veriloga_cache::normalize_model_key;
    let masters = std::cell::OnceCell::new();
    let requested = |module: &str| {
        let masters = masters.get_or_init(|| {
            let mut names = HashSet::new();
            for element in elements {
                if let crate::netlist::ElementKind::Subcircuit { subckt_name, .. } = &element.kind {
                    names.insert(normalize_model_key(subckt_name));
                    if let Some(card) = super::find_model_def(netlist, subckt_name) {
                        names.insert(normalize_model_key(&card.model_type));
                    }
                }
            }
            names
        });
        masters.contains(&normalize_model_key(module))
            || rspice_veriloga::paramset_overload(module)
                .is_some_and(|(name, _)| masters.contains(&normalize_model_key(name)))
    };
    let mut sources = Cow::Borrowed(netlist.veriloga_includes.as_slice());
    let models = resolve_include_units(
        &mut sources,
        requested,
        library_map,
        rules,
        deck,
        limits,
        abort,
    )
    .map_err(|error| explain_separate_units(error, &sources))?;
    Ok(ResolvedIncludes { sources, models })
}

/// The code of the compiler's refusal of an instance whose module its
/// compilation unit does not declare.
const UNDEFINED_MODULE_CODE: &str = "VA-SEM-UNDEFINED-MODULE";

/// A source its line gives macros (`define=`) compiles as a unit of its own,
/// so a module it instantiates from another deck file is undefined in it, and
/// so is one of its modules another file instantiates. Such a refusal says
/// that, naming the file that declares the module, instead of "Undefined
/// module".
fn explain_separate_units(error: SimulationError, includes: &[VerilogAInclude]) -> SimulationError {
    if !includes.iter().any(VerilogAInclude::standalone) {
        return error;
    }
    let SimulationError::Elaboration(refusal) = error else {
        return error;
    };
    let mut diagnostics = refusal.compiler_diagnostics().to_vec();
    let mut explained = false;
    for diagnostic in &mut diagnostics {
        if diagnostic.code != UNDEFINED_MODULE_CODE {
            continue;
        }
        let Some(site) = diagnostic.path.as_deref().map(Path::new) else {
            continue;
        };
        let site = canonicalize_for_cache(site);
        let (here, elsewhere): (Vec<_>, Vec<_>) = includes
            .iter()
            .partition(|include| canonicalize_for_cache(&include.file_path) == site);
        let Some(first) = here.first() else {
            continue;
        };
        // One file loaded both with and without macros is two units; which
        // one refused is not known here.
        if here
            .iter()
            .any(|include| include.standalone() != first.standalone())
        {
            continue;
        }
        let Some((module, declaring)) = elsewhere.iter().find_map(|include| {
            lexical_design_units(&include.file_path)
                .into_iter()
                .map(|(_, name)| name)
                .find(|module| diagnostic.message.contains(&format!("'{module}'")))
                .map(|module| (module, include))
        }) else {
            continue;
        };
        let declaring_path = declaring.file_path.display();
        diagnostic.message = if let Some(option) = first.standalone_option() {
            format!(
                "module '{module}' is declared in '{declaring_path}', another file of the deck, but this file was loaded with {option} and so compiles on its own, without the deck's other files; `include that file here, or load this one without {option}"
            )
        } else if let Some(option) = declaring.standalone_option() {
            format!(
                "module '{module}' is declared in '{declaring_path}', which was loaded with {option} and so compiles on its own, without the deck's other files, and no other file can instantiate its modules; load it without {option} to share them"
            )
        } else {
            continue;
        };
        explained = true;
    }
    if explained {
        SimulationError::Elaboration(Box::new((*refusal).with_compiler_diagnostics(diagnostics)))
    } else {
        SimulationError::Elaboration(refusal)
    }
}

/// A file can have several module selections. Both discovery and compilation
/// must open it once per preprocessing profile and agree on unit boundaries.
pub(super) struct SourceGroups {
    pub(super) shared: Vec<Vec<usize>>,
    pub(super) separate: Vec<Vec<usize>>,
}

pub(super) fn group_sources(
    includes: &[VerilogAInclude],
    library_map: bool,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<SourceGroups, SimulationError> {
    let mut group_indices = HashMap::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (index, include) in includes.iter().enumerate() {
        super::check_build_abort(abort)?;
        // RSpice's own module is compiled from memory, by itself, below.
        if include.generated_source.is_some() {
            continue;
        }
        // A sealed runtime and a registered library were compiled before the
        // deck was read; no deck macro can reach their preprocessing.
        if let Some(option) = include.preprocessing_option()
            && is_sealed_veriloga_virtual_path(&include.file_path)
        {
            return Err(source_refusal(
                &include.file_path,
                ElaborationErrorKind::CompileRefusal,
                format!(
                    "this registered Verilog-A runtime was compiled before the deck was read, so {option} cannot reach its preprocessor; set it in the build settings",
                ),
            ));
        }
        // A file is one source per set of macros its lines define: the same
        // file under different defines compiles once for each.
        let next_group = groups.len();
        let group = *group_indices
            .entry((
                canonicalize_for_cache(&include.file_path),
                &include.defines,
                &include.undefines,
                &include.include_paths,
                include.discipline_resolution,
            ))
            .or_insert_with(|| {
                groups.push(Vec::new());
                next_group
            });
        groups[group].push(index);
    }
    // The HDL sources of a run are one compilation unit (IEEE 1364-2005
    // clause 19), except a sealed runtime, which is registered whole, and a
    // connection library, which is a library of its own that a design selects
    // by source. A unit of one file is that file, as it always was, unless a
    // library map places it. A source its line gives macros (`define=`)
    // compiles alone too, so the macros reach that source's preprocessing and
    // no other file's, and no other file's macros reach it.
    if !library_map && groups.len() < 2 {
        return Ok(SourceGroups {
            shared: Vec::new(),
            separate: groups,
        });
    }
    let mut shared = Vec::new();
    let mut separate = Vec::new();
    for group in groups {
        super::check_build_abort(abort)?;
        let include = &includes[group[0]];
        let path = &include.file_path;
        if include.standalone()
            || is_sealed_veriloga_virtual_path(path)
            || declares_connect_items(path, limits.max_dependency_source_bytes)
        {
            separate.push(group);
        } else {
            shared.push(group);
        }
    }
    if shared.len() == 1 && !library_map {
        separate.append(&mut shared);
        separate.sort_by_key(|group| group[0]);
    }
    Ok(SourceGroups { shared, separate })
}

fn resolve_include_units(
    includes: &mut Cow<'_, [VerilogAInclude]>,
    requested: impl Fn(&str) -> bool,
    library_map: Option<&Path>,
    rules: &mut DesignConnectRules,
    deck: &super::veriloga_cache::DeckHdl,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<Option<CachedVerilogAModel>>, SimulationError> {
    // A library map (IEEE 1364-2005 section 13.2) places the unit's files in
    // libraries and brings in files of its own.
    let library_map = library_map
        .map(super::hdl_library_map::LibraryMap::read)
        .transpose()?;
    let SourceGroups {
        shared: unit_groups,
        separate: groups,
    } = group_sources(includes, library_map.is_some(), limits, abort)?;
    let mut models = vec![None; includes.len()];
    for (index, include) in includes.iter().enumerate() {
        let (Some(source), Some(module)) = (&include.generated_source, &include.selected_module)
        else {
            continue;
        };
        let entry = super::veriloga_cache::compile_generated_veriloga(
            &include.file_path,
            module,
            source,
            &deck.with_source(include),
            limits,
            abort,
        )?;
        if let Some(artifact) = entry.canonical_ir.as_deref() {
            rules.register_artifact(&include.file_path, artifact)?;
        }
        models[index] = Some(entry);
    }
    let mut dependency_versions = DependencyVersions::default();
    let mut frozen = Vec::new();
    let mut retained_source_bytes = 0usize;
    let mut admit_source = |bytes: usize| -> Result<(), SimulationError> {
        retained_source_bytes = retained_source_bytes.saturating_add(bytes);
        crate::ResourceLimitError::ensure(
            crate::ResourceKind::ExpandedSourceBytes,
            retained_source_bytes,
            limits.max_expanded_source_bytes,
        )?;
        Ok(())
    };
    for group in groups {
        super::check_build_abort(abort)?;
        let path = &includes[group[0]].file_path;
        let deck = &deck.with_source(&includes[group[0]]);
        if let Some(library) = lookup_registered_connection_library(path, limits, abort)? {
            for &index in &group {
                if let Some(module) = &includes[index].selected_module {
                    return Err(source_refusal(
                        path,
                        ElaborationErrorKind::ModuleNotSelected,
                        format!(
                            "this source is a registered connection library; device module '{module}' cannot be selected"
                        ),
                    ));
                }
            }
            admit_source(library.preprocessed_source().len())?;
            let specification = library
                .connect_specification()
                .map_err(|error| source_refusal(path, ElaborationErrorKind::ConnectRule, error))?;
            rules.register(path, specification)?;
            continue;
        }
        let mut needs_preparation = false;
        let mut cached_identity = None;
        for &index in &group {
            let include = &includes[index];
            models[index] = lookup_cached_veriloga_with_limits_and_abort(
                path,
                include.selected_module.as_deref(),
                deck,
                limits,
                abort,
            )?;
            match models[index]
                .as_ref()
                .and_then(|entry| entry.canonical_ir.as_deref())
            {
                Some(artifact) => {
                    needs_preparation |= cached_identity
                        .as_ref()
                        .is_some_and(|identity| identity != &artifact.metadata.source_identity);
                    cached_identity = Some(artifact.metadata.source_identity.clone());
                }
                None => {
                    needs_preparation |= !models[index]
                        .as_ref()
                        .is_some_and(|entry| entry.dependencies.is_empty());
                }
            }
        }
        let prepared = if needs_preparation {
            let prepared = prepare_veriloga_unit(&[path], None, deck, limits, abort)?;
            admit_source(prepared.preprocessed_source().len())?;
            for dependency in prepared.dependencies() {
                dependency_versions.record(path, &dependency.path, dependency.content_identity)?;
            }
            let specification = prepared.connect_specification();
            let has_modules = specification.declares_module;
            if !has_modules && !prepared.is_connect_library() {
                return Err(source_refusal(
                    path,
                    ElaborationErrorKind::UnknownModule,
                    "this source declares neither a device module nor a connection library",
                ));
            }
            rules.register(path, specification)?;
            if !has_modules {
                for &index in &group {
                    if let Some(module) = &includes[index].selected_module {
                        return Err(source_refusal(
                            path,
                            ElaborationErrorKind::UnknownModule,
                            format!(
                                "this source declares no device module, so module '{module}' cannot be selected"
                            ),
                        ));
                    }
                    models[index] = None;
                }
                continue;
            }
            // A partial cache hit must not mix source snapshots. Compile all
            // selected modules from this frozen preparation in the second pass,
            // except a registered bytecode-only model: it has no canonical
            // artifact to recompile or compare, and it is the registration's
            // own authority for this path. It is kept only while every file it
            // was registered against is the version this preparation read.
            for &index in &group {
                if let Some(entry) = models[index]
                    .as_ref()
                    .filter(|entry| entry.canonical_ir.is_none())
                {
                    for dependency in &entry.dependencies {
                        dependency_versions.record(
                            path,
                            &dependency.canonical_path,
                            dependency.content_hash,
                        )?;
                    }
                } else {
                    models[index] = None;
                }
            }
            Some(prepared)
        } else {
            let mut admitted = false;
            for &index in &group {
                if let Some(entry) = &models[index] {
                    if let Some(artifact) = entry.canonical_ir.as_deref() {
                        if !admitted {
                            admit_source(
                                artifact
                                    .connections
                                    .source()
                                    .or(artifact.parameter_source.as_deref())
                                    .map_or(0, str::len),
                            )?;
                            admitted = true;
                        }
                        rules.register_artifact(path, artifact)?;
                    }
                    for dependency in &entry.dependencies {
                        dependency_versions.record(
                            path,
                            &dependency.canonical_path,
                            dependency.content_hash,
                        )?;
                    }
                }
            }
            None
        };
        frozen.push(SourceGroup {
            indices: group,
            prepared,
        });
    }
    let mut unit = if unit_groups.is_empty() {
        None
    } else {
        Some(unit_first_pass(
            includes,
            unit_groups,
            library_map.as_ref(),
            rules,
            UnitState {
                models: &mut models,
                dependency_versions: &mut dependency_versions,
                admit_source: &mut admit_source,
                deck,
            },
            limits,
            abort,
        )?)
    };
    super::check_build_abort(abort)?;
    // Discovery and compilation share one preparation, including macros
    // carried across files in a compilation unit. A cached single-module
    // source needs no discovery. Look up newly selected modules by their
    // explicit keys and verify their dependencies against that same snapshot.
    let mut expand = |indices: &mut Vec<usize>,
                      declared: Vec<&str>,
                      unit: Option<&super::veriloga_cache::CacheUnit>|
     -> Result<(), SimulationError> {
        for position in 0..indices.len() {
            let index = indices[position];
            let chosen = selections_for_instance(
                includes[index].selected_module.as_deref(),
                &declared,
                &requested,
            );
            for (ordinal, module) in chosen.into_iter().enumerate() {
                let sources = includes.to_mut();
                let slot = if ordinal == 0 {
                    index
                } else {
                    let slot = sources.len();
                    sources.push(sources[index].clone());
                    models.push(None);
                    indices.push(slot);
                    slot
                };
                let include = &mut sources[slot];
                include.selected_module = Some(module.to_owned());
                let path = &include.file_path;
                models[slot] = if let Some(identity) = unit {
                    super::veriloga_cache::lookup_unit_veriloga(
                        path,
                        Some(module),
                        identity,
                        deck,
                        limits,
                        abort,
                    )?
                } else {
                    lookup_cached_veriloga_with_limits_and_abort(
                        path,
                        Some(module),
                        &deck.with_source(include),
                        limits,
                        abort,
                    )?
                };
                if let Some(entry) = &models[slot] {
                    for dependency in &entry.dependencies {
                        dependency_versions.record(
                            path,
                            &dependency.canonical_path,
                            dependency.content_hash,
                        )?;
                    }
                }
            }
        }
        Ok(())
    };
    for group in &mut frozen {
        if let Some(prepared) = &group.prepared {
            expand(&mut group.indices, prepared.module_names().collect(), None)?;
        }
    }
    if let Some(unit) = &mut unit
        && let Some(prepared) = &unit.prepared
    {
        for (group, file) in unit.groups.iter_mut().zip(prepared.unit_files()) {
            expand(
                group,
                file.modules.iter().map(|module| module.as_str()).collect(),
                Some(&unit.cache),
            )?;
        }
    }
    // Every deck source is registered: a requested name none declares may
    // select a shipped rule set now.
    rules.finish_registration()?;
    let configuration = rules.configuration()?;
    let control = super::veriloga_cache::VerilogACompileControl { abort };
    for group in frozen {
        let path = &includes[group.indices[0]].file_path;
        let deck = &deck.with_source(&includes[group.indices[0]]);
        let mut compiled_selections = HashMap::new();
        for index in group.indices {
            super::check_build_abort(abort)?;
            let selected = includes[index].selected_module.as_deref();
            if let Some(cached) = compiled_selections.get(&includes[index].selected_module) {
                models[index] = Some(CachedVerilogAModel::clone(cached));
                continue;
            }
            let original = models[index].as_ref();
            let artifact = original.and_then(|entry| entry.canonical_ir.as_deref());
            let needs_configuration = configuration.as_deref().is_some_and(|configuration| {
                artifact.is_none_or(|artifact| {
                    artifact.connections.source().is_some()
                        && artifact.connections.configuration() != Some(configuration)
                })
            });
            if let Some(original) = original
                && !needs_configuration
            {
                compiled_selections
                    .insert(includes[index].selected_module.clone(), original.clone());
                continue;
            }
            // A replay reads the artifact's retained source, already
            // preprocessed under its line's macros. The configured cache
            // and the compiler must agree on the original equation.
            let mut replay_deck;
            let deck = if let Some(original) = original
                && group.prepared.is_none()
            {
                replay_deck = deck.clone();
                replay_deck.limexp = original.model.limexp;
                replay_deck.discipline_resolution =
                    artifact.map(|ir| ir.metadata.discipline_resolution());
                &replay_deck
            } else {
                deck
            };
            // Contextual hits use the authenticated source and root assignments,
            // never only the path of a potentially replaced registration.
            if let Some(configuration) = configuration.as_deref() {
                let identity = match (&group.prepared, artifact) {
                    (Some(prepared), _) => {
                        prepared
                            .runtime_source_identity(selected)
                            .map_err(|error| {
                                source_refusal(
                                    path,
                                    ElaborationErrorKind::ModuleNotSelected,
                                    error.to_string(),
                                )
                            })?
                    }
                    (None, Some(artifact)) => artifact.runtime_source_identity(),
                    _ => {
                        return Err(source_refusal(
                            path,
                            ElaborationErrorKind::MissingSource,
                            "configured runtime requires retained source",
                        ));
                    }
                };
                if let Some(cached) = super::veriloga_cache::lookup_configured_veriloga(
                    path,
                    selected,
                    super::veriloga_cache::configuration_identity(identity, configuration),
                    None,
                    deck,
                    limits,
                    abort,
                )? {
                    // A cold preparation and a disk entry must agree on every
                    // dependency version already frozen in the first pass.
                    for dependency in &cached.dependencies {
                        dependency_versions.record(
                            path,
                            &dependency.canonical_path,
                            dependency.content_hash,
                        )?;
                    }
                    compiled_selections
                        .insert(includes[index].selected_module.clone(), cached.clone());
                    models[index] = Some(cached);
                    continue;
                }
            }
            let replay;
            let prepared = if let Some(prepared) = &group.prepared {
                prepared
            } else {
                let artifact = artifact.ok_or_else(|| {
                    source_refusal(
                        path,
                        ElaborationErrorKind::MissingSource,
                        "configured runtime requires retained source",
                    )
                })?;
                let compiler = rspice_veriloga::VerilogACompiler::new(
                    super::veriloga_cache::deck_include_compiler_options(deck),
                );
                replay = compiler
                    .prepare_artifact_runtime_source(artifact, &control)
                    .map_err(|error| {
                        if abort.is_aborted() {
                            SimulationError::Aborted
                        } else {
                            source_refusal(
                                path,
                                ElaborationErrorKind::CompileRefusal,
                                error.to_string(),
                            )
                        }
                    })?;
                &replay
            };
            let entry = super::veriloga_cache::compile_and_cache_prepared_with_connections(
                path,
                selected,
                prepared,
                configuration.as_deref(),
                None,
                original.map_or(&[], |entry| entry.dependencies.as_slice()),
                deck,
                limits,
                abort,
            )?;
            compiled_selections.insert(includes[index].selected_module.clone(), entry.clone());
            models[index] = Some(entry);
        }
    }
    if let Some(unit) = unit {
        unit_second_pass(
            includes,
            unit,
            configuration.as_deref(),
            &mut models,
            &mut dependency_versions,
            limits,
            abort,
        )?;
    }
    Ok(models)
}

/// Whether a source declares a connect module or a `connectrules` block.
///
/// Such a file is a library of its own, which a design selects by source and
/// whose names may repeat another library's, so it stays out of the design's
/// compilation unit and compiles alone as before. The test is lexical and
/// errs towards that: a file that only mentions the keywords, in a comment,
/// compiles alone too.
fn declares_connect_items(path: &Path, limit: usize) -> bool {
    use std::io::Read as _;

    let mut text = String::new();
    if std::fs::File::open(path)
        .and_then(|file| file.take(limit as u64).read_to_string(&mut text))
        .is_err()
    {
        return false;
    }
    let identifier =
        |character: char| character.is_ascii_alphanumeric() || "_$".contains(character);
    ["connectmodule", "connectrules"].iter().any(|word| {
        text.match_indices(word).any(|(at, _)| {
            !text[..at].chars().next_back().is_some_and(identifier)
                && !text[at + word.len()..]
                    .chars()
                    .next()
                    .is_some_and(identifier)
        })
    })
}

/// What the unit's passes share with the per-file passes of the same design.
struct UnitState<'a> {
    models: &'a mut [Option<CachedVerilogAModel>],
    dependency_versions: &'a mut DependencyVersions,
    admit_source: &'a mut dyn FnMut(usize) -> Result<(), SimulationError>,
    /// What the deck gives every compile beyond its sources.
    deck: &'a super::veriloga_cache::DeckHdl,
}

/// A compilation unit of several files, after its first pass.
struct UnitPass {
    /// The includes of each file, in deck order.
    groups: Vec<Vec<usize>>,
    cache: super::veriloga_cache::CacheUnit,
    /// What the deck gives every compile beyond its sources, which keys every
    /// record.
    deck: super::veriloga_cache::DeckHdl,
    /// The unit's preparation, unless every selection was a cache hit.
    prepared: Option<Box<rspice_veriloga::PreparedRuntimeSource>>,
}

/// Deck roots, then any other library files, in the order that macros see.
pub(super) fn unit_inputs(
    includes: &[VerilogAInclude],
    groups: &[Vec<usize>],
    library_map: Option<&super::hdl_library_map::LibraryMap>,
) -> Result<(Vec<PathBuf>, Option<rspice_veriloga::UnitLibraries>), SimulationError> {
    let mut files: Vec<PathBuf> = groups
        .iter()
        .map(|group| includes[group[0]].file_path.clone())
        .collect();
    // A file the deck also names is read once, where the deck names it, in
    // the map's library.
    let libraries = match library_map {
        None => None,
        Some(map) => {
            let named = files
                .iter()
                .map(|path| canonicalize_for_cache(path))
                .collect();
            files.extend(map.other_files(&named));
            Some(rspice_veriloga::UnitLibraries {
                files: files
                    .iter()
                    .map(|path| map.library_of(path))
                    .collect::<Result<_, _>>()?,
                declared: map.declared(),
                configs: map.configs(),
            })
        }
    };
    Ok((files, libraries))
}

/// The first pass over a design's files that form one compilation unit.
///
/// The files are the library `work`, read in deck order: macros and
/// `timescale` carry from one file into the next (IEEE 1364-2005 sections
/// 19.3 and 19.8), and a module of one file may instantiate a module of
/// another. A library map instead places each file in a library and adds the
/// files it names that the deck does not, after the deck's, in map order
/// (clause 13). Each selection is cached under the unit, so a design that
/// compiled before needs no preparation; otherwise the unit is prepared once
/// and its connect rules registered.
fn unit_first_pass(
    includes: &[VerilogAInclude],
    groups: Vec<Vec<usize>>,
    library_map: Option<&super::hdl_library_map::LibraryMap>,
    rules: &mut DesignConnectRules,
    state: UnitState<'_>,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<UnitPass, SimulationError> {
    use super::veriloga_cache::{cache_unit, lookup_unit_veriloga, prepare_veriloga_unit};
    let UnitState {
        models,
        dependency_versions,
        admit_source,
        deck,
    } = state;
    let (files, libraries) = unit_inputs(includes, &groups, library_map)?;
    let cache = cache_unit(files, libraries);
    let mut whole_hit = true;
    for &index in groups.iter().flatten() {
        super::check_build_abort(abort)?;
        let include = &includes[index];
        models[index] = lookup_unit_veriloga(
            &include.file_path,
            include.selected_module.as_deref(),
            &cache,
            deck,
            limits,
            abort,
        )?;
        whole_hit &= models[index].is_some();
    }
    // Hits are kept: each was compiled in this unit from files whose contents
    // are its recorded dependencies, and a file that changed since disagrees
    // with the preparation below on its version.
    let mut admitted = false;
    for &index in groups.iter().flatten() {
        let include = &includes[index];
        let Some(entry) = &models[index] else {
            continue;
        };
        if let Some(artifact) = entry.canonical_ir.as_deref() {
            if !admitted {
                admit_source(
                    artifact
                        .connections
                        .source()
                        .or(artifact.parameter_source.as_deref())
                        .map_or(0, str::len),
                )?;
                admitted = true;
            }
            rules.register_artifact(&include.file_path, artifact)?;
        }
        for dependency in &entry.dependencies {
            dependency_versions.record(
                &include.file_path,
                &dependency.canonical_path,
                dependency.content_hash,
            )?;
        }
    }
    let prepared = if whole_hit {
        None
    } else {
        let paths: Vec<&Path> = cache.files.iter().map(PathBuf::as_path).collect();
        let prepared = Box::new(prepare_veriloga_unit(
            &paths,
            cache.libraries.as_ref(),
            deck,
            limits,
            abort,
        )?);
        if !admitted {
            admit_source(prepared.preprocessed_source().len())?;
        }
        for dependency in prepared.dependencies() {
            dependency_versions.record(paths[0], &dependency.path, dependency.content_identity)?;
        }
        let specification = prepared.connect_specification();
        // The deck's sources; a file only the map names is no source a
        // design selects.
        for path in &paths[..groups.len()] {
            rules.register(path, specification.clone())?;
        }
        // A file of the unit may declare no module: the macros and
        // `timescale` later files read. It has no model.
        for (file, group) in prepared.unit_files().iter().zip(&groups) {
            if !file.modules.is_empty() {
                continue;
            }
            for &index in group {
                if let Some(module) = &includes[index].selected_module {
                    return Err(source_refusal(
                        &file.path,
                        ElaborationErrorKind::UnknownModule,
                        format!(
                            "this source declares no device module, so module '{module}' cannot be selected"
                        ),
                    ));
                }
            }
        }
        Some(prepared)
    };
    Ok(UnitPass {
        groups,
        cache,
        deck: deck.clone(),
        prepared,
    })
}

/// The second pass over a compilation unit: compile what the cache did not
/// hold, or what the design's connect configuration changes.
fn unit_second_pass(
    includes: &[VerilogAInclude],
    unit: UnitPass,
    configuration: Option<&rspice_veriloga::ConnectionConfiguration>,
    models: &mut [Option<CachedVerilogAModel>],
    dependency_versions: &mut DependencyVersions,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    use super::veriloga_cache::{
        UnitSelection, configuration_identity, lookup_configured_veriloga,
    };
    let mut compiled_selections: HashMap<(usize, Option<String>), CachedVerilogAModel> =
        HashMap::new();
    for (file, indices) in unit.groups.iter().enumerate() {
        for &index in indices {
            super::check_build_abort(abort)?;
            let include = &includes[index];
            let path = include.file_path.as_path();
            let selected = include.selected_module.as_deref();
            let key = (file, include.selected_module.clone());
            if let Some(cached) = compiled_selections.get(&key) {
                models[index] = Some(CachedVerilogAModel::clone(cached));
                continue;
            }
            let original = models[index].take();
            let artifact = original
                .as_ref()
                .and_then(|entry| entry.canonical_ir.as_deref());
            let needs_configuration = configuration.is_some_and(|configuration| {
                artifact.is_none_or(|artifact| {
                    artifact.connections.source().is_some()
                        && artifact.connections.configuration() != Some(configuration)
                })
            });
            if let Some(original) = original
                && !needs_configuration
            {
                compiled_selections.insert(key, original.clone());
                models[index] = Some(original);
                continue;
            }
            // A whole hit reaches here only to apply a configuration, which
            // replays the unit from its preparation.
            let Some(prepared) = unit.prepared.as_deref() else {
                return Err(source_refusal(
                    path,
                    ElaborationErrorKind::MissingSource,
                    "configured runtime requires retained source",
                ));
            };
            let modules = &prepared.unit_files()[file].modules;
            if modules.is_empty() {
                continue; // Directives only: no model.
            }
            let module = match (selected, modules.as_slice()) {
                (Some(module), _) => module,
                (None, [module]) => module.as_str(),
                (None, modules) => {
                    return Err(source_refusal(
                        path,
                        ElaborationErrorKind::ModuleNotSelected,
                        format!(
                            "the file declares multiple modules: {}; select one with module=<name> on the line that loads it",
                            modules
                                .iter()
                                .map(|module| module.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                }
            };
            if let Some(configuration) = configuration {
                let identity = prepared
                    .runtime_source_identity(Some(module))
                    .map_err(|error| {
                        source_refusal(
                            path,
                            ElaborationErrorKind::ModuleNotSelected,
                            error.to_string(),
                        )
                    })?;
                if let Some(cached) = lookup_configured_veriloga(
                    path,
                    selected,
                    configuration_identity(identity, configuration),
                    Some(&unit.cache),
                    &unit.deck,
                    limits,
                    abort,
                )? {
                    for dependency in &cached.dependencies {
                        dependency_versions.record(
                            path,
                            &dependency.canonical_path,
                            dependency.content_hash,
                        )?;
                    }
                    compiled_selections.insert(key, cached.clone());
                    models[index] = Some(cached);
                    continue;
                }
            }
            let entry = super::veriloga_cache::compile_and_cache_prepared_with_connections(
                path,
                selected,
                prepared,
                configuration,
                Some(UnitSelection {
                    cache: &unit.cache,
                    module,
                }),
                &[],
                &unit.deck,
                limits,
                abort,
            )?;
            compiled_selections.insert(key, entry.clone());
            models[index] = Some(entry);
        }
    }
    Ok(())
}
