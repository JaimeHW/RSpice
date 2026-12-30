//! Project-owned hierarchy and executable-view configuration sets.
//!
//! A configuration set is the durable authority that decides which design
//! root, DUT instance, executable views, stop views, scoped overrides, cell
//! bindings, and model profile participate in netlisting. Mutations use
//! clone-and-validate transactions so invalid input or a stale revision
//! cannot partially alter the catalog.
//!
//! Every hierarchical path here is persisted as text and read through
//! [`InstancePath`] and [`InstancePathPattern`]: this module decides what a
//! configuration is, never what a path is. Identity follows from that — two
//! scopes are the same scope when their fold keys match, and ordering,
//! duplicate detection and overlap all read that one key, so no two of them
//! can disagree about whether two overrides name the same instance.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest as ShaDigest, Sha256};
use thiserror::Error;

use rspice_vocabulary::product::ContentDigest;

use rspice_design_model::cell_view::{CellViewRef, validate_cell_view_name_segment};
use rspice_vocabulary::hierarchy_path::{
    HierarchyPathError, InstancePath, InstancePathPattern, PatternSegment,
};

pub const CONFIGURATION_SET_CATALOG_SCHEMA_VERSION: u16 = 3;

// The hierarchy-audit receipts in `rspice-design-model` name this identity, so
// it is defined there and re-exported from the module that owns configuration
// sets.
pub use rspice_design_model::ConfigurationSetId;

/// Exact-path view override inside a configuration's expanded DUT hierarchy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationSetOverride {
    pub instance_path: String,
    pub executable_views: Vec<String>,
    pub stop_view: Option<String>,
    #[serde(default = "default_configuration_platforms")]
    pub eligible_platforms: Vec<ConfigurationPlatform>,
    /// The cell that runs in the instance's place; `None` runs the cell it
    /// places. Only a binding naming one instance holds one: a pattern names
    /// instances of many cells, and no one cell fits them all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<BindingTarget>,
}

/// Ordered view list for every instance of one library cell.
///
/// A cell binding governs each instance of `library`/`cell` that no override
/// names, ahead of the configuration's global view list. Library and cell
/// match case-insensitively. A binding for a cell the hierarchy never reaches
/// is kept and binds nothing, so removing a cell does not discard its binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationCellBinding {
    pub library: String,
    pub cell: String,
    pub executable_views: Vec<String>,
    pub stop_view: Option<String>,
    /// The cell that runs in place of every instance of this one; `None`
    /// runs the cell itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<BindingTarget>,
}

impl ConfigurationCellBinding {
    /// Whether the cell this binding runs, whose views it searches, is
    /// `library`/`cell`.
    pub fn runs(&self, library: &str, cell: &str) -> bool {
        match &self.target {
            Some(target) => target.names(library, cell),
            None => {
                self.library.eq_ignore_ascii_case(library) && self.cell.eq_ignore_ascii_case(cell)
            }
        }
    }
}

/// Whether a binding's view list or its stop names `view`.
pub fn names_view(views: &[String], stop: &Option<String>, view: &str) -> bool {
    views
        .iter()
        .chain(stop)
        .any(|named| named.eq_ignore_ascii_case(view))
}

/// Have a binding's view list and its stop name `to` where they named `from`,
/// once each. Returns whether either did.
fn rename_view_in(
    views: &mut Vec<String>,
    stop: &mut Option<String>,
    from: &str,
    to: &str,
) -> bool {
    if !names_view(views, stop, from) {
        return false;
    }
    for named in views.iter_mut().chain(stop.as_mut()) {
        if named.eq_ignore_ascii_case(from) {
            to.clone_into(named);
        }
    }
    let mut seen = HashSet::new();
    views.retain(|named| seen.insert(named.to_ascii_lowercase()));
    true
}

/// Another cell a binding puts in the place of the one the design places,
/// from any library the project reaches: a behavioural model for a
/// transistor-level block, or the same cell from another library.
///
/// The binding's view list is searched in this cell, and the cell must hold
/// every pin the placement connects, by name, width and direction; a pin of
/// its own the placement does not connect is left unconnected, as Virtuoso's
/// netlister leaves a switch master's extra terminal. Library and cell are
/// names, so a library held in the project and one it references bind alike.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingTarget {
    pub library: String,
    pub cell: String,
}

impl BindingTarget {
    pub fn new(library: impl Into<String>, cell: impl Into<String>) -> Self {
        Self {
            library: library.into(),
            cell: cell.into(),
        }
    }

    /// Whether this names `library`/`cell`, as the catalog folds names.
    pub fn names(&self, library: &str, cell: &str) -> bool {
        self.library.eq_ignore_ascii_case(library) && self.cell.eq_ignore_ascii_case(cell)
    }

    /// `library/cell`, as the page and its sentences name a cell.
    pub fn display_path(&self) -> String {
        format!("{}/{}", self.library, self.cell)
    }
}

/// Editable semantic definition. Stable identity, revision, lineage, and
/// digest are catalog-owned and therefore cannot be supplied by callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationSetDefinition {
    pub name: String,
    pub root: CellViewRef,
    pub dut_path: String,
    pub executable_view_policy: Vec<String>,
    pub stop_views: Vec<String>,
    #[serde(default)]
    pub unresolved_policy: UnresolvedBindingPolicy,
    #[serde(default)]
    pub black_box_policy: ConfigurationBlackBoxPolicy,
    pub overrides: Vec<ConfigurationSetOverride>,
    /// Omitted while empty, so a definition without cell bindings serializes,
    /// and therefore digests, exactly as one written before they existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cell_bindings: Vec<ConfigurationCellBinding>,
    #[serde(default)]
    pub model_profile: ConfigurationModelProfile,
    pub owner: String,
}

/// A black-box boundary is never inferred from a missing implementation. The
/// only release-qualified policy requires an explicit, materialized source
/// view selected as a stop boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigurationBlackBoxPolicy {
    #[default]
    MaterializedSourceBoundariesOnly,
}

impl ConfigurationBlackBoxPolicy {
    pub const fn label(self) -> &'static str {
        match self {
            Self::MaterializedSourceBoundariesOnly => "Materialized source boundaries only",
        }
    }
}

/// Execution platforms that a scoped hierarchy binding is authorized to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigurationPlatform {
    Desktop,
    Browser,
}

impl ConfigurationPlatform {
    pub const ALL: [Self; 2] = [Self::Desktop, Self::Browser];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Browser => "Browser",
        }
    }

    pub const fn current() -> Self {
        if cfg!(target_arch = "wasm32") {
            Self::Browser
        } else {
            Self::Desktop
        }
    }
}

#[cfg(test)]
fn all_configuration_platforms() -> Vec<ConfigurationPlatform> {
    ConfigurationPlatform::ALL.to_vec()
}

fn default_configuration_platforms() -> Vec<ConfigurationPlatform> {
    vec![ConfigurationPlatform::Desktop]
}

/// Stable authority for the model environment used by a configuration. Exact
/// process sections remain owned by the active simulation run set and are
/// materialized from its sealed model-source snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigurationModelProfile {
    #[default]
    ProjectRunSetSections,
}

impl ConfigurationModelProfile {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ProjectRunSetSections => "Project technology · run-set sections",
        }
    }
}

/// Fail-closed policy for a cell that cannot resolve within the configured
/// ordered views. Reviewed fallback appends the legacy requested-view order
/// and records every use in the immutable hierarchy receipt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnresolvedBindingPolicy {
    #[default]
    BlockNetlist,
    ExplicitFallbackWithReview,
}

impl UnresolvedBindingPolicy {
    pub const ALL: [Self; 2] = [Self::BlockNetlist, Self::ExplicitFallbackWithReview];

    pub const fn label(self) -> &'static str {
        match self {
            Self::BlockNetlist => "Block netlist",
            Self::ExplicitFallbackWithReview => "Use explicit fallback with review",
        }
    }
}

/// Exact semantic subset copied when cloning a configuration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfigurationCloneScope {
    #[default]
    AllBindings,
    BindingsOnly,
    EnvironmentOnly,
}

impl ConfigurationCloneScope {
    pub const ALL: [Self; 3] = [Self::AllBindings, Self::BindingsOnly, Self::EnvironmentOnly];

    pub const fn label(self) -> &'static str {
        match self {
            Self::AllBindings => "All bindings",
            Self::BindingsOnly => "Bindings only",
            Self::EnvironmentOnly => "Environment only",
        }
    }
}

/// Immutable clone provenance. The source may later be removed; its stable ID
/// and exact revision remain sufficient to retain lineage without fabricating
/// a live dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationSetLineage {
    pub source_id: ConfigurationSetId,
    pub source_revision: u64,
}

/// Current revision of one project configuration set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationSet {
    id: ConfigurationSetId,
    revision: u64,
    lineage: Option<ConfigurationSetLineage>,
    semantic_digest: ContentDigest,
    definition: ConfigurationSetDefinition,
}

impl ConfigurationSet {
    #[must_use]
    pub const fn id(&self) -> ConfigurationSetId {
        self.id
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub const fn lineage(&self) -> Option<ConfigurationSetLineage> {
        self.lineage
    }

    #[must_use]
    pub const fn semantic_digest(&self) -> ContentDigest {
        self.semantic_digest
    }

    #[must_use]
    pub const fn definition(&self) -> &ConfigurationSetDefinition {
        &self.definition
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.definition.name
    }

    #[must_use]
    pub const fn root(&self) -> &CellViewRef {
        &self.definition.root
    }

    #[must_use]
    pub fn dut_path(&self) -> &str {
        &self.definition.dut_path
    }

    #[must_use]
    pub fn executable_view_policy(&self) -> &[String] {
        &self.definition.executable_view_policy
    }

    #[must_use]
    pub fn stop_views(&self) -> &[String] {
        &self.definition.stop_views
    }

    #[must_use]
    pub fn overrides(&self) -> &[ConfigurationSetOverride] {
        &self.definition.overrides
    }

    #[must_use]
    pub fn cell_bindings(&self) -> &[ConfigurationCellBinding] {
        &self.definition.cell_bindings
    }

    #[must_use]
    pub const fn model_profile(&self) -> ConfigurationModelProfile {
        self.definition.model_profile
    }

    #[must_use]
    pub fn owner(&self) -> &str {
        &self.definition.owner
    }

    fn validate(&self) -> Result<(), ConfigurationSetError> {
        if self.id.is_nil() {
            return Err(ConfigurationSetError::NilIdentity);
        }
        if self.revision == 0 {
            return Err(ConfigurationSetError::ZeroRevision(self.id));
        }
        if let Some(lineage) = self.lineage {
            if lineage.source_id.is_nil() {
                return Err(ConfigurationSetError::NilLineageIdentity(self.id));
            }
            if lineage.source_id == self.id {
                return Err(ConfigurationSetError::SelfLineage(self.id));
            }
            if lineage.source_revision == 0 {
                return Err(ConfigurationSetError::ZeroLineageRevision(self.id));
            }
        }
        validate_definition(&self.definition)?;
        let expected = semantic_digest(&self.definition)?;
        if self.semantic_digest != expected {
            return Err(ConfigurationSetError::SemanticDigestMismatch(self.id));
        }
        Ok(())
    }
}

/// Schema-versioned project catalog. A missing catalog at the owning project
/// field migrates through `Default`; once a catalog object exists, its schema
/// and all retained content validate fail-closed during deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationSetCatalog {
    schema_version: u16,
    configurations: Vec<ConfigurationSet>,
    active_configuration_id: Option<ConfigurationSetId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigurationSetCatalogWire {
    schema_version: u16,
    #[serde(default)]
    configurations: Vec<ConfigurationSet>,
    #[serde(default)]
    active_configuration_id: Option<ConfigurationSetId>,
}

impl<'de> Deserialize<'de> for ConfigurationSetCatalog {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ConfigurationSetCatalogWire::deserialize(deserializer)?;
        let catalog = Self {
            schema_version: wire.schema_version,
            configurations: wire.configurations,
            active_configuration_id: wire.active_configuration_id,
        };
        catalog.validate().map_err(serde::de::Error::custom)?;
        Ok(catalog)
    }
}

impl Default for ConfigurationSetCatalog {
    fn default() -> Self {
        Self {
            schema_version: CONFIGURATION_SET_CATALOG_SCHEMA_VERSION,
            configurations: Vec::new(),
            active_configuration_id: None,
        }
    }
}

impl ConfigurationSetCatalog {
    #[must_use]
    pub const fn schema_version(&self) -> u16 {
        self.schema_version
    }

    #[must_use]
    pub fn configurations(&self) -> &[ConfigurationSet] {
        &self.configurations
    }

    #[must_use]
    pub const fn active_configuration_id(&self) -> Option<ConfigurationSetId> {
        self.active_configuration_id
    }

    #[must_use]
    pub fn find(&self, id: ConfigurationSetId) -> Option<&ConfigurationSet> {
        self.configurations.iter().find(|entry| entry.id == id)
    }

    #[must_use]
    pub fn active(&self) -> Option<&ConfigurationSet> {
        self.active_configuration_id.and_then(|id| self.find(id))
    }

    /// Return every configuration whose executable root is owned by the
    /// requested cell or exact view. Callers use this before destructive
    /// library operations so a valid catalog can never be made dangling.
    #[must_use]
    pub fn roots_in_scope(
        &self,
        library: &str,
        cell: &str,
        view: Option<&str>,
    ) -> Vec<&ConfigurationSet> {
        self.configurations
            .iter()
            .filter(|configuration| {
                let root = configuration.root();
                root.library.eq_ignore_ascii_case(library)
                    && root.cell.eq_ignore_ascii_case(cell)
                    && view.is_none_or(|view| root.view.eq_ignore_ascii_case(view))
            })
            .collect()
    }

    /// Remap configuration roots and cell bindings as part of a cell rename.
    /// Every affected configuration receives a new revision and semantic
    /// digest, while the catalog is committed only after the complete
    /// candidate validates. A rename onto a cell another binding already names
    /// is refused rather than letting either binding silently win.
    pub fn rename_cell_roots(
        &mut self,
        library: &str,
        old_cell: &str,
        new_cell: &str,
    ) -> Result<usize, ConfigurationSetError> {
        self.remap_definitions(|_, definition| {
            let root = &mut definition.root;
            let mut changed = false;
            if root.library.eq_ignore_ascii_case(library)
                && root.cell.eq_ignore_ascii_case(old_cell)
            {
                root.cell = new_cell.to_owned();
                changed = true;
            }
            changed
                | remap_cell_bindings(
                    &mut definition.cell_bindings,
                    |binding| {
                        binding.library.eq_ignore_ascii_case(library)
                            && binding.cell.eq_ignore_ascii_case(old_cell)
                    },
                    |binding| binding.cell = new_cell.to_owned(),
                )
                | remap_binding_targets(
                    definition,
                    |target| target.names(library, old_cell),
                    |target| target.cell = new_cell.to_owned(),
                )
        })
    }

    /// Remap configuration roots and cell bindings as part of a cell moving
    /// to another library, under its name there.
    pub fn move_cell_roots(
        &mut self,
        (from_library, from_cell): (&str, &str),
        (to_library, to_cell): (&str, &str),
    ) -> Result<usize, ConfigurationSetError> {
        self.remap_definitions(|_, definition| {
            let names_cell = |library: &str, cell: &str| {
                library.eq_ignore_ascii_case(from_library) && cell.eq_ignore_ascii_case(from_cell)
            };
            let root = &mut definition.root;
            let mut changed = false;
            if names_cell(&root.library, &root.cell) {
                to_library.clone_into(&mut root.library);
                to_cell.clone_into(&mut root.cell);
                changed = true;
            }
            changed
                | remap_cell_bindings(
                    &mut definition.cell_bindings,
                    |binding| names_cell(&binding.library, &binding.cell),
                    |binding| {
                        to_library.clone_into(&mut binding.library);
                        to_cell.clone_into(&mut binding.cell);
                    },
                )
                | remap_binding_targets(
                    definition,
                    |target| target.names(from_library, from_cell),
                    |target| {
                        to_library.clone_into(&mut target.library);
                        to_cell.clone_into(&mut target.cell);
                    },
                )
        })
    }

    /// Remap configuration roots and cell bindings as part of a library
    /// rename.
    pub fn rename_library_roots(
        &mut self,
        from_library: &str,
        to_library: &str,
    ) -> Result<usize, ConfigurationSetError> {
        self.remap_definitions(|_, definition| {
            let root = &mut definition.root;
            let mut changed = false;
            if root.library.eq_ignore_ascii_case(from_library) {
                root.library = to_library.to_owned();
                changed = true;
            }
            changed
                | remap_cell_bindings(
                    &mut definition.cell_bindings,
                    |binding| binding.library.eq_ignore_ascii_case(from_library),
                    |binding| binding.library = to_library.to_owned(),
                )
                | remap_binding_targets(
                    definition,
                    |target| target.library.eq_ignore_ascii_case(from_library),
                    |target| target.library = to_library.to_owned(),
                )
        })
    }

    /// Remap configuration roots, and the bindings that search the views of
    /// the cell, as part of a view rename inside that cell.
    ///
    /// A binding that names no cell to run searches the views of the cell its
    /// instances place, which the design says and a configuration does not:
    /// `runs_cell` answers for the instance binding written as the path it is
    /// given. The global view list is searched for every cell, so it is left
    /// as authored; [`Self::view_lists_naming`] lists who still names a view.
    pub fn rename_view_roots(
        &mut self,
        library: &str,
        cell: &str,
        from_view: &str,
        to_view: &str,
        runs_cell: impl Fn(ConfigurationSetId, &str) -> bool,
    ) -> Result<usize, ConfigurationSetError> {
        self.remap_definitions(|id, definition| {
            let root = &mut definition.root;
            let mut changed = root.library.eq_ignore_ascii_case(library)
                && root.cell.eq_ignore_ascii_case(cell)
                && root.view.eq_ignore_ascii_case(from_view);
            if changed {
                root.view = to_view.to_owned();
            }
            for binding in &mut definition.overrides {
                let runs = match &binding.target {
                    Some(target) => target.names(library, cell),
                    None => runs_cell(id, &binding.instance_path),
                };
                if runs {
                    changed |= rename_view_in(
                        &mut binding.executable_views,
                        &mut binding.stop_view,
                        from_view,
                        to_view,
                    );
                }
            }
            for binding in &mut definition.cell_bindings {
                if binding.runs(library, cell) {
                    changed |= rename_view_in(
                        &mut binding.executable_views,
                        &mut binding.stop_view,
                        from_view,
                        to_view,
                    );
                }
            }
            changed
        })
    }

    /// The configurations whose global view list or stop list names `view`.
    pub fn view_lists_naming(&self, view: &str) -> impl Iterator<Item = &ConfigurationSet> {
        self.configurations.iter().filter(move |configuration| {
            let definition = configuration.definition();
            definition
                .executable_view_policy
                .iter()
                .chain(&definition.stop_views)
                .any(|named| named.eq_ignore_ascii_case(view))
        })
    }

    /// The configurations with a binding that names `library`, or its `cell`,
    /// or that cell's `view`: as the cell whose instances it binds or as the
    /// cell it runs in their place. A binding that names no cell of its own
    /// is the design's to tell (see [`Self::rename_view_roots`]).
    pub fn bindings_in_scope(
        &self,
        library: &str,
        cell: Option<&str>,
        view: Option<&str>,
    ) -> impl Iterator<Item = &ConfigurationSet> {
        let names = move |named_library: &str, named_cell: &str| {
            named_library.eq_ignore_ascii_case(library)
                && cell.is_none_or(|cell| named_cell.eq_ignore_ascii_case(cell))
        };
        let names_view = move |views: &[String], stop: &Option<String>| {
            view.is_none_or(|view| names_view(views, stop, view))
        };
        self.configurations.iter().filter(move |configuration| {
            let definition = configuration.definition();
            let runs = |target: &Option<BindingTarget>| {
                target
                    .as_ref()
                    .is_some_and(|target| names(&target.library, &target.cell))
            };
            definition.overrides.iter().any(|binding| {
                runs(&binding.target) && names_view(&binding.executable_views, &binding.stop_view)
            }) || definition.cell_bindings.iter().any(|binding| {
                let placed = names(&binding.library, &binding.cell);
                (runs(&binding.target) || placed && (view.is_none() || binding.target.is_none()))
                    && names_view(&binding.executable_views, &binding.stop_view)
            })
        })
    }

    /// Rewrite original paths in one declared configuration. Callers resolve
    /// each executable root separately, so a same-spelled instance in another
    /// root cannot accidentally acquire the edit. Wildcards remain open.
    pub fn remap_configuration_instance_paths(
        &mut self,
        id: ConfigurationSetId,
        mappings: &[(InstancePath, InstancePath)],
    ) -> Result<usize, ConfigurationSetError> {
        self.validate()?;
        let current = self.find(id).ok_or(ConfigurationSetError::NotFound(id))?;
        let revision = current.revision();
        let mut definition = current.definition().clone();
        let mut remapped = false;

        let dut = parse_instance_path("configuration.dut-path", &definition.dut_path)?;
        if let Some((from, to)) = mappings
            .iter()
            .filter(|(from, _)| dut.starts_with(from))
            .max_by_key(|(from, _)| from.depth())
        {
            let tail = dut.strip_prefix(from).expect("matched prefix");
            let rerooted =
                to.join(&tail)
                    .map_err(|source| ConfigurationSetError::InvalidInstancePath {
                        field: "configuration.dut-path",
                        path: definition.dut_path.clone(),
                        source,
                    })?;
            remapped |= rerooted != dut;
            definition.dut_path = rerooted.to_string();
        }

        for scoped in &mut definition.overrides {
            let pattern =
                parse_instance_path_pattern("configuration.override.path", &scoped.instance_path)?;
            let mut replacements = Vec::new();
            for (from, to) in mappings {
                if let Some(replacement) = remap_pattern_prefix(&pattern, from, to)? {
                    replacements.push((from.depth(), replacement));
                }
            }
            let Some((_, rerooted)) = replacements.into_iter().max_by_key(|(depth, _)| *depth)
            else {
                continue;
            };
            let rerooted = rerooted.to_string();
            remapped |= rerooted != scoped.instance_path;
            scoped.instance_path = rerooted;
        }

        if !remapped {
            return Ok(0);
        }
        self.update(id, revision, definition)?;
        Ok(1)
    }

    /// Apply one library rewrite to every configuration, revising and
    /// re-digesting each one the rewrite reports it touched, and committing
    /// only once the complete candidate validates.
    fn remap_definitions(
        &mut self,
        rewrite: impl Fn(ConfigurationSetId, &mut ConfigurationSetDefinition) -> bool,
    ) -> Result<usize, ConfigurationSetError> {
        self.validate()?;
        let mut candidate = self.clone();
        let mut changed = 0usize;
        for configuration in &mut candidate.configurations {
            if !rewrite(configuration.id, &mut configuration.definition) {
                continue;
            }
            configuration.revision = configuration
                .revision
                .checked_add(1)
                .ok_or(ConfigurationSetError::RevisionExhausted(configuration.id))?;
            configuration.semantic_digest = semantic_digest(&configuration.definition)?;
            changed += 1;
        }
        if changed == 0 {
            return Ok(0);
        }
        candidate.validate()?;
        *self = candidate;
        Ok(changed)
    }

    pub fn validate(&self) -> Result<(), ConfigurationSetError> {
        if self.schema_version != CONFIGURATION_SET_CATALOG_SCHEMA_VERSION {
            return Err(ConfigurationSetError::UnsupportedSchema(
                self.schema_version,
            ));
        }

        let mut ids = HashSet::with_capacity(self.configurations.len());
        let mut names = HashSet::with_capacity(self.configurations.len());
        for configuration in &self.configurations {
            configuration.validate()?;
            if !ids.insert(configuration.id) {
                return Err(ConfigurationSetError::DuplicateIdentity(configuration.id));
            }
            if !names.insert(folded_name(configuration.name())) {
                return Err(ConfigurationSetError::DuplicateName(
                    configuration.name().to_owned(),
                ));
            }
        }

        // No active configuration is a valid selection whether or not any
        // exist: it is the built-in default, which netlists the project's top
        // cell through the default view search order.
        match self.active_configuration_id {
            Some(active) if !ids.contains(&active) => {
                Err(ConfigurationSetError::ActiveConfigurationMissing(active))
            }
            _ => Ok(()),
        }
    }

    /// Create a configuration. The first configuration in an empty catalog
    /// becomes active; later creates preserve the user's exact active
    /// selection, including a return to the built-in default.
    pub fn create(
        &mut self,
        definition: ConfigurationSetDefinition,
    ) -> Result<ConfigurationSetId, ConfigurationSetError> {
        self.validate()?;
        let definition = normalize_definition(definition);
        validate_definition(&definition)?;
        self.require_unique_name(&definition.name, None)?;

        let id = ConfigurationSetId::new();
        let configuration = ConfigurationSet {
            id,
            revision: 1,
            lineage: None,
            semantic_digest: semantic_digest(&definition)?,
            definition,
        };
        let mut candidate = self.clone();
        if candidate.configurations.is_empty() {
            candidate.active_configuration_id = Some(id);
        }
        candidate.configurations.push(configuration);
        candidate.validate()?;
        *self = candidate;
        Ok(id)
    }

    /// Clone an exact source revision under a new unique name. The clone owns
    /// a new stable identity and starts at revision one while retaining source
    /// identity and revision as immutable lineage.
    #[cfg(any(test, feature = "test-support"))]
    pub fn clone_configuration(
        &mut self,
        source_id: ConfigurationSetId,
        expected_source_revision: u64,
        new_name: impl Into<String>,
    ) -> Result<ConfigurationSetId, ConfigurationSetError> {
        let defaults = self
            .find(source_id)
            .ok_or(ConfigurationSetError::NotFound(source_id))?
            .definition
            .clone();
        self.clone_configuration_scoped(
            source_id,
            expected_source_revision,
            new_name,
            ConfigurationCloneScope::AllBindings,
            defaults,
        )
    }

    /// Clone the exact mockup-selected semantic subset into caller-provided
    /// destination defaults. Defaults are independently validated, so a
    /// partial copy can never retain an invalid implicit root or policy.
    pub fn clone_configuration_scoped(
        &mut self,
        source_id: ConfigurationSetId,
        expected_source_revision: u64,
        new_name: impl Into<String>,
        scope: ConfigurationCloneScope,
        destination_defaults: ConfigurationSetDefinition,
    ) -> Result<ConfigurationSetId, ConfigurationSetError> {
        self.validate()?;
        let source = self
            .find(source_id)
            .ok_or(ConfigurationSetError::NotFound(source_id))?;
        require_revision(source, expected_source_revision)?;
        let mut definition = match scope {
            ConfigurationCloneScope::AllBindings => source.definition.clone(),
            ConfigurationCloneScope::BindingsOnly => {
                let mut definition = destination_defaults;
                definition.root = source.definition.root.clone();
                definition.dut_path = source.definition.dut_path.clone();
                definition.executable_view_policy =
                    source.definition.executable_view_policy.clone();
                definition.stop_views = source.definition.stop_views.clone();
                definition.unresolved_policy = source.definition.unresolved_policy;
                definition.black_box_policy = source.definition.black_box_policy;
                definition.overrides = source.definition.overrides.clone();
                definition.cell_bindings = source.definition.cell_bindings.clone();
                definition
            }
            ConfigurationCloneScope::EnvironmentOnly => {
                let mut definition = destination_defaults;
                definition.model_profile = source.definition.model_profile;
                definition
            }
        };
        definition.name = new_name.into();
        let definition = normalize_definition(definition);
        validate_definition(&definition)?;
        self.require_unique_name(&definition.name, None)?;

        let id = ConfigurationSetId::new();
        let clone = ConfigurationSet {
            id,
            revision: 1,
            lineage: Some(ConfigurationSetLineage {
                source_id,
                source_revision: expected_source_revision,
            }),
            semantic_digest: semantic_digest(&definition)?,
            definition,
        };
        let mut candidate = self.clone();
        candidate.configurations.push(clone);
        candidate.validate()?;
        *self = candidate;
        Ok(id)
    }

    /// Replace one complete semantic definition using optimistic revision
    /// authority. No-op updates are rejected and revision exhaustion fails
    /// before the live catalog changes.
    pub fn update(
        &mut self,
        id: ConfigurationSetId,
        expected_revision: u64,
        definition: ConfigurationSetDefinition,
    ) -> Result<u64, ConfigurationSetError> {
        self.validate()?;
        let current = self.find(id).ok_or(ConfigurationSetError::NotFound(id))?;
        require_revision(current, expected_revision)?;
        let definition = normalize_definition(definition);
        validate_definition(&definition)?;
        self.require_unique_name(&definition.name, Some(id))?;
        if current.definition == definition {
            return Err(ConfigurationSetError::NoChanges(id));
        }
        let committed_revision = current
            .revision
            .checked_add(1)
            .ok_or(ConfigurationSetError::RevisionExhausted(id))?;
        let digest = semantic_digest(&definition)?;

        let mut candidate = self.clone();
        let target = candidate
            .configurations
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or(ConfigurationSetError::NotFound(id))?;
        target.revision = committed_revision;
        target.semantic_digest = digest;
        target.definition = definition;
        candidate.validate()?;
        *self = candidate;
        Ok(committed_revision)
    }

    /// Remove a non-active configuration under exact revision authority. An
    /// active set must first be replaced or deactivated explicitly so deletion
    /// can never silently change the design used for netlisting.
    pub fn remove(
        &mut self,
        id: ConfigurationSetId,
        expected_revision: u64,
    ) -> Result<(), ConfigurationSetError> {
        self.validate()?;
        let current = self.find(id).ok_or(ConfigurationSetError::NotFound(id))?;
        require_revision(current, expected_revision)?;
        if self.active_configuration_id == Some(id) {
            return Err(ConfigurationSetError::ActiveConfigurationRemoval(id));
        }

        let mut candidate = self.clone();
        candidate.configurations.retain(|entry| entry.id != id);
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    /// Activate an existing configuration. Activation does not revise the
    /// configuration because it changes catalog selection, not its semantics.
    pub fn activate(&mut self, id: ConfigurationSetId) -> Result<(), ConfigurationSetError> {
        self.validate()?;
        if self.find(id).is_none() {
            return Err(ConfigurationSetError::NotFound(id));
        }
        if self.active_configuration_id == Some(id) {
            return Ok(());
        }
        let mut candidate = self.clone();
        candidate.active_configuration_id = Some(id);
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    /// Return to the built-in default: no configuration is active, so
    /// netlisting resolves the project's top cell through the default view
    /// search order. Like activation this changes catalog selection, not any
    /// configuration, so no revision moves; returning to it again is a no-op.
    pub fn deactivate(&mut self) -> Result<(), ConfigurationSetError> {
        self.validate()?;
        if self.active_configuration_id.is_none() {
            return Ok(());
        }
        let mut candidate = self.clone();
        candidate.active_configuration_id = None;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    fn require_unique_name(
        &self,
        name: &str,
        except: Option<ConfigurationSetId>,
    ) -> Result<(), ConfigurationSetError> {
        let folded = folded_name(name);
        if self
            .configurations
            .iter()
            .any(|entry| Some(entry.id) != except && folded_name(entry.name()) == folded)
        {
            return Err(ConfigurationSetError::DuplicateName(name.to_owned()));
        }
        Ok(())
    }
}

fn require_revision(
    configuration: &ConfigurationSet,
    expected: u64,
) -> Result<(), ConfigurationSetError> {
    if configuration.revision != expected {
        return Err(ConfigurationSetError::RevisionConflict {
            id: configuration.id,
            expected,
            actual: configuration.revision,
        });
    }
    Ok(())
}

/// Bring an authored definition into the exact shape the catalog stores.
///
/// Normalization never rejects. A path that parses is restated in the
/// canonical grammar; one that does not keeps the author's text so
/// [`validate_definition`] — the one authority that refuses a malformed path —
/// can name it back to them.
fn normalize_definition(mut definition: ConfigurationSetDefinition) -> ConfigurationSetDefinition {
    definition.name = definition.name.trim().to_owned();
    definition.dut_path = canonical_instance_path_text(&definition.dut_path);
    definition.owner = definition.owner.trim().to_owned();
    definition.executable_view_policy = definition
        .executable_view_policy
        .into_iter()
        .map(|view| view.trim().to_ascii_lowercase())
        .collect();
    definition.stop_views = definition
        .stop_views
        .into_iter()
        .map(|view| view.trim().to_ascii_lowercase())
        .collect();
    for scoped in &mut definition.overrides {
        scoped.instance_path = canonical_pattern_text(&scoped.instance_path);
        scoped.executable_views = scoped
            .executable_views
            .drain(..)
            .map(|view| view.trim().to_ascii_lowercase())
            .collect();
        scoped.stop_view = scoped
            .stop_view
            .take()
            .map(|view| view.trim().to_ascii_lowercase());
        scoped.eligible_platforms.sort();
        scoped.eligible_platforms.dedup();
        normalize_target(&mut scoped.target);
    }
    sort_overrides(&mut definition.overrides);
    for binding in &mut definition.cell_bindings {
        binding.library = binding.library.trim().to_owned();
        binding.cell = binding.cell.trim().to_owned();
        normalize_target(&mut binding.target);
        // A cell bound to itself runs itself: that is no target.
        if binding
            .target
            .as_ref()
            .is_some_and(|target| target.names(&binding.library, &binding.cell))
        {
            binding.target = None;
        }
        binding.executable_views = binding
            .executable_views
            .drain(..)
            .map(|view| view.trim().to_ascii_lowercase())
            .collect();
        binding.stop_view = binding
            .stop_view
            .take()
            .map(|view| view.trim().to_ascii_lowercase());
    }
    sort_cell_bindings(&mut definition.cell_bindings);
    definition
}

/// A target is stored trimmed, as a cell binding's own names are.
fn normalize_target(target: &mut Option<BindingTarget>) {
    if let Some(named) = target.as_mut() {
        named.library = named.library.trim().to_owned();
        named.cell = named.cell.trim().to_owned();
    }
}

/// Store overrides in the one order the catalog recognizes.
///
/// The fold key is the primary key, so the stored order follows scope identity
/// rather than spelling: two catalogs governing the same scopes store them in
/// the same order however each was typed. The author's spelling breaks the
/// remaining ties, which keeps the order total and therefore reproducible.
fn sort_overrides(overrides: &mut [ConfigurationSetOverride]) {
    overrides.sort_by(|left, right| {
        override_fold_key(&left.instance_path)
            .cmp(&override_fold_key(&right.instance_path))
            .then_with(|| left.instance_path.cmp(&right.instance_path))
    });
}

/// The identity of the cell a binding names: its library and cell, folded the
/// way the catalog and the hierarchy resolver match library and cell names.
pub(crate) fn cell_binding_key(library: &str, cell: &str) -> (String, String) {
    (library.to_ascii_lowercase(), cell.to_ascii_lowercase())
}

/// Store cell bindings in the one order the catalog recognizes: by the cell
/// they name, with the author's spelling breaking the remaining ties.
fn sort_cell_bindings(bindings: &mut [ConfigurationCellBinding]) {
    bindings.sort_by(|left, right| {
        cell_binding_key(&left.library, &left.cell)
            .cmp(&cell_binding_key(&right.library, &right.cell))
            .then_with(|| (&left.library, &left.cell).cmp(&(&right.library, &right.cell)))
    });
}

/// Rename the cell every binding that names one runs in its placement's
/// place, where `names` says it is the cell renamed or moved.
fn remap_binding_targets(
    definition: &mut ConfigurationSetDefinition,
    names: impl Fn(&BindingTarget) -> bool,
    rename: impl Fn(&mut BindingTarget),
) -> bool {
    let mut changed = false;
    let targets = definition
        .overrides
        .iter_mut()
        .filter_map(|binding| binding.target.as_mut())
        .chain(
            definition
                .cell_bindings
                .iter_mut()
                .filter_map(|binding| binding.target.as_mut()),
        );
    for target in targets {
        if names(target) {
            rename(target);
            changed = true;
        }
    }
    changed
}

/// Rewrite every cell binding the selector names, then restore the stored
/// order the rewrite may have broken. Reports whether any binding was named.
fn remap_cell_bindings(
    bindings: &mut [ConfigurationCellBinding],
    selects: impl Fn(&ConfigurationCellBinding) -> bool,
    rewrite: impl Fn(&mut ConfigurationCellBinding),
) -> bool {
    let mut changed = false;
    for binding in bindings.iter_mut() {
        if selects(binding) {
            rewrite(binding);
            changed = true;
        }
    }
    if changed {
        sort_cell_bindings(bindings);
    }
    changed
}

/// Whether `definition` would be stored as it stands, checked the way the
/// catalog checks it on create and update. A name shared with another
/// configuration is the catalog's to refuse, not this.
pub fn check_definition(
    definition: &ConfigurationSetDefinition,
) -> Result<(), ConfigurationSetError> {
    validate_definition(&normalize_definition(definition.clone()))
}

fn validate_definition(
    definition: &ConfigurationSetDefinition,
) -> Result<(), ConfigurationSetError> {
    validate_text("configuration.name", &definition.name)?;
    definition
        .root
        .validate_name_segments()
        .map_err(|error| ConfigurationSetError::InvalidCellViewReference(error.to_string()))?;
    parse_instance_path("configuration.dut-path", &definition.dut_path)?;
    validate_view_policy(
        "configuration.executable-view-policy",
        &definition.executable_view_policy,
        true,
    )?;
    validate_view_policy("configuration.stop-views", &definition.stop_views, false)?;
    require_views_are_members(
        "configuration.stop-views",
        &definition.stop_views,
        &definition.executable_view_policy,
    )?;
    validate_text("configuration.owner", &definition.owner)?;

    if definition.overrides.windows(2).any(|pair| {
        override_fold_key(&pair[0].instance_path) > override_fold_key(&pair[1].instance_path)
    }) {
        return Err(ConfigurationSetError::UnsortedOverridePaths);
    }

    let mut scopes = HashSet::with_capacity(definition.overrides.len());
    let mut patterns = Vec::with_capacity(definition.overrides.len());
    for scoped in &definition.overrides {
        let pattern =
            parse_instance_path_pattern("configuration.override.path", &scoped.instance_path)?;
        if !scopes.insert(pattern_fold_key(&pattern)) {
            return Err(ConfigurationSetError::DuplicateOverridePath(
                scoped.instance_path.clone(),
            ));
        }
        patterns.push(pattern);
        // An override that names no views leaves them to what it would
        // otherwise inherit; its platforms still apply.
        validate_view_policy(
            "configuration.override.executable-views",
            &scoped.executable_views,
            false,
        )?;
        if let Some(stop_view) = scoped.stop_view.as_deref() {
            validate_executable_view("configuration.override.stop-view", stop_view)?;
            require_view_is_member(
                "configuration.override.stop-view",
                stop_view,
                &scoped.executable_views,
            )?;
        }
        if scoped.eligible_platforms.is_empty() {
            return Err(ConfigurationSetError::NoEligiblePlatforms(
                scoped.instance_path.clone(),
            ));
        }
        if let Some(target) = scoped.target.as_ref() {
            if InstancePath::parse(&scoped.instance_path).is_err() {
                return Err(ConfigurationSetError::PatternBindingTarget(
                    scoped.instance_path.clone(),
                ));
            }
            validate_binding_target(target)?;
        }
    }
    for (index, left) in patterns.iter().enumerate() {
        for (offset, right) in patterns.iter().enumerate().skip(index + 1) {
            if left.specificity() == right.specificity() && left.overlaps(right) {
                return Err(ConfigurationSetError::AmbiguousOverridePatterns {
                    left: definition.overrides[index].instance_path.clone(),
                    right: definition.overrides[offset].instance_path.clone(),
                });
            }
        }
    }
    validate_cell_bindings(&definition.cell_bindings)
}

/// A cell binding is refused on the same terms as an override: stored in
/// canonical order, unique per cell, and naming an ordered view list whose
/// stop view is one of its own views. A cell binding is its view list and the
/// cell it runs in place of its own, so one that names neither is no binding.
/// Whether the cell exists is not asked; a binding for a cell the hierarchy
/// never reaches binds nothing.
fn validate_cell_bindings(
    bindings: &[ConfigurationCellBinding],
) -> Result<(), ConfigurationSetError> {
    if bindings.windows(2).any(|pair| {
        cell_binding_key(&pair[0].library, &pair[0].cell)
            > cell_binding_key(&pair[1].library, &pair[1].cell)
    }) {
        return Err(ConfigurationSetError::UnsortedCellBindings);
    }
    let mut cells = HashSet::with_capacity(bindings.len());
    for binding in bindings {
        validate_cell_binding_name("configuration.cell-binding.library", &binding.library)?;
        validate_cell_binding_name("configuration.cell-binding.cell", &binding.cell)?;
        if !cells.insert(cell_binding_key(&binding.library, &binding.cell)) {
            return Err(ConfigurationSetError::DuplicateCellBinding {
                library: binding.library.clone(),
                cell: binding.cell.clone(),
            });
        }
        validate_view_policy(
            "configuration.cell-binding.executable-views",
            &binding.executable_views,
            binding.target.is_none(),
        )?;
        if let Some(stop_view) = binding.stop_view.as_deref() {
            validate_executable_view("configuration.cell-binding.stop-view", stop_view)?;
            require_view_is_member(
                "configuration.cell-binding.stop-view",
                stop_view,
                &binding.executable_views,
            )?;
        }
        if let Some(target) = binding.target.as_ref() {
            validate_binding_target(target)?;
        }
    }
    Ok(())
}

fn validate_binding_target(target: &BindingTarget) -> Result<(), ConfigurationSetError> {
    validate_cell_binding_name("configuration.binding-target.library", &target.library)?;
    validate_cell_binding_name("configuration.binding-target.cell", &target.cell)
}

fn validate_cell_binding_name(
    field: &'static str,
    name: &str,
) -> Result<(), ConfigurationSetError> {
    validate_cell_view_name_segment(name).map_err(|reason| {
        ConfigurationSetError::InvalidCellBindingName {
            field,
            name: name.to_owned(),
            reason: reason.to_string(),
        }
    })
}

fn validate_text(field: &'static str, value: &str) -> Result<(), ConfigurationSetError> {
    if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
        return Err(ConfigurationSetError::InvalidText { field });
    }
    Ok(())
}

/// Read a stored path in the canonical grammar.
///
/// [`InstancePath::parse`] also accepts the engine spelling `x1.x2`, which a
/// configuration never uses: its override scopes are patterns, and the pattern
/// grammar takes the display spelling only. Requiring the canonical rendering
/// here keeps one configuration's DUT path and its scopes in one grammar.
fn parse_instance_path(
    field: &'static str,
    path: &str,
) -> Result<InstancePath, ConfigurationSetError> {
    let parsed =
        InstancePath::parse(path).map_err(|source| ConfigurationSetError::InvalidInstancePath {
            field,
            path: path.to_owned(),
            source,
        })?;
    if parsed.to_string() != path {
        return Err(ConfigurationSetError::EngineSpelledInstancePath {
            field,
            path: path.to_owned(),
            display: parsed.to_string(),
        });
    }
    Ok(parsed)
}

fn parse_instance_path_pattern(
    field: &'static str,
    pattern: &str,
) -> Result<InstancePathPattern, ConfigurationSetError> {
    InstancePathPattern::parse(pattern).map_err(|source| {
        ConfigurationSetError::InvalidHierarchyPattern {
            field,
            pattern: pattern.to_owned(),
            source,
        }
    })
}

fn canonical_instance_path_text(path: &str) -> String {
    let path = path.trim();
    InstancePath::parse(path).map_or_else(|_| path.to_owned(), |parsed| parsed.to_string())
}

fn canonical_pattern_text(pattern: &str) -> String {
    let pattern = pattern.trim();
    InstancePathPattern::parse(pattern)
        .map_or_else(|_| pattern.to_owned(), |parsed| parsed.to_string())
}

/// The fold key of a stored override scope, or the author's text when it does
/// not parse — which keeps ordering total while validation is still the only
/// thing that refuses the entry.
fn override_fold_key(pattern: &str) -> String {
    InstancePathPattern::parse(pattern)
        .map_or_else(|_| pattern.to_owned(), |parsed| pattern_fold_key(&parsed))
}

/// The one identity of an override scope: its wildcard positions, and every
/// named position folded by [`InstancePath::fold_key`]. Taking the fold from
/// the path type is what stops the catalog's duplicate rule and the grammar's
/// overlap rule from disagreeing about two spellings of one instance.
fn pattern_fold_key(pattern: &InstancePathPattern) -> String {
    if pattern.is_root() {
        return InstancePath::root().fold_key();
    }
    pattern
        .segments()
        .iter()
        .map(|segment| match segment {
            PatternSegment::Star => format!("/{segment}"),
            PatternSegment::Name(name) => InstancePath::root()
                .child(name)
                .expect("a parsed pattern's named position is a one-segment path")
                .fold_key(),
        })
        .collect()
}

/// Re-root a pattern whose leading positions name `from` outright.
///
/// `InstancePathPattern` is only reachable through its parser, so the rewritten
/// scope is composed from the grammar's own segment rendering and handed
/// straight back to that parser — the depth and length limits are then applied
/// by the module that owns them rather than restated here.
fn remap_pattern_prefix(
    pattern: &InstancePathPattern,
    from: &InstancePath,
    to: &InstancePath,
) -> Result<Option<InstancePathPattern>, ConfigurationSetError> {
    if pattern.depth() < from.depth() {
        return Ok(None);
    }
    let (prefix, tail) = pattern.segments().split_at(from.depth());
    let mut named = InstancePath::root();
    for segment in prefix {
        let PatternSegment::Name(name) = segment else {
            return Ok(None);
        };
        named =
            named
                .child(name)
                .map_err(|source| ConfigurationSetError::InvalidHierarchyPattern {
                    field: "configuration.override.path",
                    pattern: pattern.to_string(),
                    source,
                })?;
    }
    if !named.starts_with(from) {
        return Ok(None);
    }
    let rerooted = to
        .segments()
        .iter()
        .map(|name| format!("/{name}"))
        .chain(tail.iter().map(|segment| format!("/{segment}")))
        .collect::<String>();
    let rerooted = if rerooted.is_empty() {
        InstancePath::root().to_string()
    } else {
        rerooted
    };
    parse_instance_path_pattern("configuration.override.path", &rerooted).map(Some)
}

fn validate_view_policy(
    field: &'static str,
    views: &[String],
    require_nonempty: bool,
) -> Result<(), ConfigurationSetError> {
    if require_nonempty && views.is_empty() {
        return Err(ConfigurationSetError::EmptyViewList { field });
    }
    let mut unique = HashSet::with_capacity(views.len());
    for view in views {
        validate_executable_view(field, view)?;
        if !unique.insert(view.to_ascii_lowercase()) {
            return Err(ConfigurationSetError::DuplicateView {
                field,
                view: view.clone(),
            });
        }
    }
    Ok(())
}

/// A configured view name is a view name, not a kind.
///
/// A configuration selects the view a cell is netlisted through, so any name a
/// library can give a view — `spice_tt`, `schematic_fast`, `extracted_c` — is
/// selectable here. The only constraint is the library's own name grammar,
/// which is why this defers to it instead of restating it.
fn validate_executable_view(field: &'static str, view: &str) -> Result<(), ConfigurationSetError> {
    validate_cell_view_name_segment(view).map_err(|reason| ConfigurationSetError::InvalidViewName {
        field,
        view: view.to_owned(),
        reason: reason.to_string(),
    })
}

fn require_views_are_members(
    field: &'static str,
    members: &[String],
    policy: &[String],
) -> Result<(), ConfigurationSetError> {
    for member in members {
        require_view_is_member(field, member, policy)?;
    }
    Ok(())
}

fn require_view_is_member(
    field: &'static str,
    member: &str,
    policy: &[String],
) -> Result<(), ConfigurationSetError> {
    if !policy.iter().any(|candidate| candidate == member) {
        return Err(ConfigurationSetError::StopViewOutsidePolicy {
            field,
            view: member.to_owned(),
        });
    }
    Ok(())
}

/// Configuration names are compared case-insensitively. A name is prose, not a
/// path, so it folds on its own terms and never through the path grammar.
fn folded_name(name: &str) -> String {
    name.to_lowercase()
}

fn semantic_digest(
    definition: &ConfigurationSetDefinition,
) -> Result<ContentDigest, ConfigurationSetError> {
    #[derive(Serialize)]
    struct SemanticMaterial<'a> {
        schema: &'static str,
        definition: &'a ConfigurationSetDefinition,
    }
    let bytes = serde_json::to_vec(&SemanticMaterial {
        schema: "rspice-project-configuration-set-semantic/v1",
        definition,
    })
    .map_err(|error| ConfigurationSetError::Serialization(error.to_string()))?;
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    Ok(ContentDigest::from_bytes(hasher.finalize().into()))
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConfigurationSetError {
    #[error("configuration-set catalog schema {0} is unsupported")]
    UnsupportedSchema(u16),
    #[error("configuration-set identity must not be nil")]
    NilIdentity,
    #[error("configuration-set identity {0} is duplicated")]
    DuplicateIdentity(ConfigurationSetId),
    #[error("configuration-set {0} has revision zero")]
    ZeroRevision(ConfigurationSetId),
    #[error("configuration-set {0} has a nil lineage source")]
    NilLineageIdentity(ConfigurationSetId),
    #[error("configuration-set {0} cannot derive from itself")]
    SelfLineage(ConfigurationSetId),
    #[error("configuration-set {0} has lineage revision zero")]
    ZeroLineageRevision(ConfigurationSetId),
    #[error("configuration-set name {0:?} is already in use (names are case-insensitive)")]
    DuplicateName(String),
    #[error("configuration-set {0} was not found")]
    NotFound(ConfigurationSetId),
    #[error(
        "configuration-set {id} revision conflict: expected {expected}, current revision is {actual}"
    )]
    RevisionConflict {
        id: ConfigurationSetId,
        expected: u64,
        actual: u64,
    },
    #[error("configuration-set {0} revision space is exhausted")]
    RevisionExhausted(ConfigurationSetId),
    #[error("configuration-set {0} has no semantic changes")]
    NoChanges(ConfigurationSetId),
    #[error("active configuration-set {0} must be replaced or deactivated before removal")]
    ActiveConfigurationRemoval(ConfigurationSetId),
    #[error("active configuration-set {0} does not exist in the catalog")]
    ActiveConfigurationMissing(ConfigurationSetId),
    #[error("configuration-set {0} has an invalid semantic digest")]
    SemanticDigestMismatch(ConfigurationSetId),
    #[error("configuration root has an invalid library/cell/view segment: {0}")]
    InvalidCellViewReference(String),
    #[error("{field} must be trimmed, non-empty, and contain no control characters")]
    InvalidText { field: &'static str },
    #[error("{field} contains invalid absolute instance path {path:?}: {source}")]
    InvalidInstancePath {
        field: &'static str,
        path: String,
        source: HierarchyPathError,
    },
    #[error("{field} holds the engine spelling {path:?}; a configuration names it {display}")]
    EngineSpelledInstancePath {
        field: &'static str,
        path: String,
        display: String,
    },
    #[error("{field} names no view")]
    EmptyViewList { field: &'static str },
    #[error("{field} view name {view:?} is invalid: {reason}")]
    InvalidViewName {
        field: &'static str,
        view: String,
        reason: String,
    },
    #[error("{field} contains duplicate executable view {view:?}")]
    DuplicateView { field: &'static str, view: String },
    #[error("{field} stop view {view:?} does not occur in its ordered executable policy")]
    StopViewOutsidePolicy { field: &'static str, view: String },
    #[error("scoped override path {0:?} is duplicated (paths are case-insensitive)")]
    DuplicateOverridePath(String),
    #[error("scoped override patterns {left:?} and {right:?} overlap at equal specificity")]
    AmbiguousOverridePatterns { left: String, right: String },
    #[error("{field} contains invalid bounded hierarchy pattern {pattern:?}: {source}")]
    InvalidHierarchyPattern {
        field: &'static str,
        pattern: String,
        source: HierarchyPathError,
    },
    #[error("scoped override paths must be stored in canonical case-insensitive order")]
    UnsortedOverridePaths,
    #[error("scoped override {0:?} must authorize at least one execution platform")]
    NoEligiblePlatforms(String),
    #[error("pattern binding {0:?} names instances of many cells and cannot bind them to one cell")]
    PatternBindingTarget(String),
    #[error("{field} name {name:?} is invalid: {reason}")]
    InvalidCellBindingName {
        field: &'static str,
        name: String,
        reason: String,
    },
    #[error(
        "cell binding {library}/{cell} is duplicated (library and cell names are case-insensitive)"
    )]
    DuplicateCellBinding { library: String, cell: String },
    #[error("cell bindings must be stored in canonical case-insensitive library/cell order")]
    UnsortedCellBindings,
    #[error("configuration-set digest serialization failed: {0}")]
    Serialization(String),
}

#[cfg(test)]
mod cell_binding_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(name: &str) -> ConfigurationSetDefinition {
        ConfigurationSetDefinition {
            name: name.to_owned(),
            root: CellViewRef::new("user", "top_tb", "testbench"),
            dut_path: "/XAFE".to_owned(),
            executable_view_policy: vec![
                "schematic".to_owned(),
                "extracted".to_owned(),
                "spice".to_owned(),
            ],
            stop_views: vec!["extracted".to_owned(), "spice".to_owned()],
            unresolved_policy: UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy: ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: vec![ConfigurationSetOverride {
                instance_path: "/XAFE/XADC".to_owned(),
                executable_views: vec!["spice".to_owned()],
                stop_view: Some("spice".to_owned()),
                eligible_platforms: all_configuration_platforms(),
                target: None,
            }],
            cell_bindings: Vec::new(),
            model_profile: ConfigurationModelProfile::ProjectRunSetSections,
            owner: "Analog design".to_owned(),
        }
    }

    #[test]
    fn semantic_digest_is_deterministic_and_round_trips() {
        let mut first = ConfigurationSetCatalog::default();
        let mut second = ConfigurationSetCatalog::default();
        let first_id = first.create(definition("Release")).expect("create first");
        let second_id = second.create(definition("Release")).expect("create second");

        assert_ne!(first_id, second_id);
        assert_eq!(
            first.find(first_id).unwrap().semantic_digest(),
            second.find(second_id).unwrap().semantic_digest()
        );
        let encoded = serde_json::to_string(&first).expect("serialize catalog");
        let restored: ConfigurationSetCatalog =
            serde_json::from_str(&encoded).expect("deserialize catalog");
        assert_eq!(restored, first);
        restored.validate().expect("restored catalog validates");
    }

    #[test]
    fn unsupported_and_unknown_catalog_schemas_fail_closed() {
        for schema in [0, CONFIGURATION_SET_CATALOG_SCHEMA_VERSION + 1] {
            let mut value = serde_json::to_value(ConfigurationSetCatalog::default()).unwrap();
            value["schema_version"] = serde_json::json!(schema);
            assert!(
                serde_json::from_value::<ConfigurationSetCatalog>(value).is_err(),
                "schema {schema} must fail closed"
            );
        }

        let mut unknown = serde_json::to_value(ConfigurationSetCatalog::default()).unwrap();
        unknown["future_policy"] = serde_json::json!(true);
        assert!(serde_json::from_value::<ConfigurationSetCatalog>(unknown).is_err());
    }

    #[test]
    fn clone_retains_exact_source_lineage_and_new_identity() {
        let mut catalog = ConfigurationSetCatalog::default();
        let source_id = catalog.create(definition("Release")).expect("source");
        let clone_id = catalog
            .clone_configuration(source_id, 1, "Post-layout")
            .expect("clone");
        let cloned = catalog.find(clone_id).expect("stored clone");

        assert_ne!(source_id, clone_id);
        assert_eq!(cloned.revision(), 1);
        assert_eq!(
            cloned.lineage(),
            Some(ConfigurationSetLineage {
                source_id,
                source_revision: 1,
            })
        );
        assert_eq!(catalog.active_configuration_id(), Some(source_id));
    }

    #[test]
    fn scoped_clone_copies_only_the_reviewed_semantic_subset() {
        let mut bindings_catalog = ConfigurationSetCatalog::default();
        let source_id = bindings_catalog
            .create(definition("Release"))
            .expect("source");
        let mut defaults = definition("Destination defaults");
        defaults.root = CellViewRef::new("user", "other_tb", "schematic");
        defaults.dut_path = "/XOTHER".to_owned();
        defaults.executable_view_policy = vec!["schematic".to_owned()];
        defaults.stop_views.clear();
        defaults.unresolved_policy = UnresolvedBindingPolicy::ExplicitFallbackWithReview;
        defaults.overrides.clear();
        defaults.owner = "Destination owner".to_owned();

        let bindings_id = bindings_catalog
            .clone_configuration_scoped(
                source_id,
                1,
                "Bindings clone",
                ConfigurationCloneScope::BindingsOnly,
                defaults.clone(),
            )
            .expect("bindings clone");
        let source = bindings_catalog
            .find(source_id)
            .expect("source remains")
            .clone();
        let bindings = bindings_catalog
            .find(bindings_id)
            .expect("bindings clone retained");
        assert_eq!(bindings.root(), source.root());
        assert_eq!(bindings.dut_path(), source.dut_path());
        assert_eq!(
            bindings.executable_view_policy(),
            source.executable_view_policy()
        );
        assert_eq!(bindings.stop_views(), source.stop_views());
        assert_eq!(bindings.overrides(), source.overrides());
        assert_eq!(
            bindings.model_profile(),
            ConfigurationModelProfile::ProjectRunSetSections
        );
        assert_eq!(bindings.owner(), "Destination owner");

        let environment_id = bindings_catalog
            .clone_configuration_scoped(
                source_id,
                1,
                "Environment clone",
                ConfigurationCloneScope::EnvironmentOnly,
                defaults.clone(),
            )
            .expect("environment clone");
        let environment = bindings_catalog
            .find(environment_id)
            .expect("environment clone retained");
        assert_eq!(environment.root(), &defaults.root);
        assert_eq!(environment.dut_path(), defaults.dut_path);
        assert_eq!(
            environment.executable_view_policy(),
            defaults.executable_view_policy
        );
        assert_eq!(environment.stop_views(), defaults.stop_views);
        assert_eq!(environment.overrides(), defaults.overrides);
        assert_eq!(environment.model_profile(), source.model_profile());
        assert_eq!(environment.owner(), "Destination owner");
    }

    #[test]
    fn active_configuration_must_be_replaced_before_removal() {
        let mut catalog = ConfigurationSetCatalog::default();
        let source_id = catalog.create(definition("Release")).expect("source");
        let clone_id = catalog
            .clone_configuration(source_id, 1, "Post-layout")
            .expect("clone");
        let before = catalog.clone();
        assert_eq!(
            catalog.remove(source_id, 1),
            Err(ConfigurationSetError::ActiveConfigurationRemoval(source_id))
        );
        assert_eq!(catalog, before, "failed removal is transactional");

        catalog.activate(clone_id).expect("activate replacement");
        catalog
            .remove(source_id, 1)
            .expect("remove inactive source");
        assert!(catalog.find(source_id).is_none());
        assert_eq!(catalog.active_configuration_id(), Some(clone_id));
    }

    #[test]
    fn deactivation_returns_to_the_default_without_revising_anything() {
        let mut catalog = ConfigurationSetCatalog::default();
        let source_id = catalog.create(definition("Release")).expect("source");
        let clone_id = catalog
            .clone_configuration(source_id, 1, "Post-layout")
            .expect("clone");
        let configurations = catalog.configurations().to_vec();

        catalog.deactivate().expect("return to the default");
        assert_eq!(catalog.active_configuration_id(), None);
        assert!(catalog.active().is_none());
        assert_eq!(
            catalog.configurations(),
            configurations.as_slice(),
            "a selection is not an edit: no revision or digest moves"
        );
        let deactivated = catalog.clone();
        catalog.deactivate().expect("deactivating again is a no-op");
        assert_eq!(catalog, deactivated);

        // A create on the default leaves the default in force.
        let corner_id = catalog.create(definition("Corner")).expect("create");
        assert_eq!(catalog.active_configuration_id(), None);

        catalog
            .remove(source_id, 1)
            .expect("the formerly active configuration can be removed");
        assert!(catalog.find(source_id).is_none());
        catalog.activate(clone_id).expect("activate another");
        assert_eq!(catalog.active_configuration_id(), Some(clone_id));
        assert!(catalog.find(corner_id).is_some());

        let mut tampered = catalog.clone();
        tampered.schema_version = 0;
        assert_eq!(
            tampered.deactivate(),
            Err(ConfigurationSetError::UnsupportedSchema(0)),
            "deactivation validates the catalog it changes, as activation does"
        );
        assert_eq!(tampered.active_configuration_id(), Some(clone_id));
    }

    #[test]
    fn a_stored_catalog_with_configurations_and_none_active_loads() {
        let mut catalog = ConfigurationSetCatalog::default();
        catalog.create(definition("Release")).expect("source");
        catalog.deactivate().expect("deactivate");
        let encoded = serde_json::to_string(&catalog).expect("serialize");
        assert!(encoded.contains(r#""active_configuration_id":null"#));

        let restored: ConfigurationSetCatalog =
            serde_json::from_str(&encoded).expect("a catalog on the default loads");
        restored
            .validate()
            .expect("a catalog on the default validates");
        assert_eq!(restored, catalog);
        assert_eq!(restored.configurations().len(), 1);
        assert!(restored.active().is_none());
    }

    #[test]
    fn cell_root_rename_revises_all_affected_configurations_atomically() {
        let mut catalog = ConfigurationSetCatalog::default();
        let first = catalog.create(definition("Release")).expect("first");
        let second = catalog
            .clone_configuration(first, 1, "Characterization")
            .expect("second");
        let old_first_digest = catalog.find(first).unwrap().semantic_digest();
        let old_second_digest = catalog.find(second).unwrap().semantic_digest();

        assert_eq!(
            catalog.rename_cell_roots("USER", "TOP_TB", "renamed_tb"),
            Ok(2)
        );
        for id in [first, second] {
            let configuration = catalog.find(id).expect("configuration remains");
            assert_eq!(configuration.root().cell, "renamed_tb");
            assert_eq!(configuration.revision(), 2);
        }
        assert_ne!(
            catalog.find(first).unwrap().semantic_digest(),
            old_first_digest
        );
        assert_ne!(
            catalog.find(second).unwrap().semantic_digest(),
            old_second_digest
        );
        assert_eq!(
            catalog
                .roots_in_scope("user", "renamed_tb", Some("testbench"))
                .len(),
            2
        );
        catalog.validate().expect("remapped catalog validates");
    }

    #[test]
    fn duplicate_names_and_override_paths_are_rejected_atomically() {
        let mut catalog = ConfigurationSetCatalog::default();
        catalog.create(definition("Release")).expect("source");
        let before = catalog.clone();
        assert_eq!(
            catalog.create(definition("release")),
            Err(ConfigurationSetError::DuplicateName("release".to_owned()))
        );
        assert_eq!(catalog, before);

        let mut invalid = definition("Characterization");
        let mut duplicate = invalid.overrides[0].clone();
        duplicate.instance_path = "/xafe/xadc".to_owned();
        invalid.overrides.push(duplicate);
        assert!(matches!(
            catalog.create(invalid),
            Err(ConfigurationSetError::DuplicateOverridePath(_))
        ));
        assert_eq!(catalog, before);
    }

    #[test]
    fn hierarchy_patterns_are_bounded_and_have_deterministic_precedence() {
        let mut catalog = ConfigurationSetCatalog::default();
        let mut valid = definition("Pattern policy");
        valid.overrides = vec![
            ConfigurationSetOverride {
                instance_path: "/*".to_owned(),
                executable_views: vec!["schematic".to_owned()],
                stop_view: None,
                eligible_platforms: all_configuration_platforms(),
                target: None,
            },
            ConfigurationSetOverride {
                instance_path: "/XAFE".to_owned(),
                executable_views: vec!["spice".to_owned()],
                stop_view: Some("spice".to_owned()),
                eligible_platforms: all_configuration_platforms(),
                target: None,
            },
        ];
        catalog
            .create(valid)
            .expect("specific path wins over wildcard");

        let before = catalog.clone();
        let mut ambiguous = definition("Ambiguous patterns");
        ambiguous.overrides = vec![
            ConfigurationSetOverride {
                instance_path: "/*/X1".to_owned(),
                executable_views: vec!["schematic".to_owned()],
                stop_view: None,
                eligible_platforms: all_configuration_platforms(),
                target: None,
            },
            ConfigurationSetOverride {
                instance_path: "/XAFE/*".to_owned(),
                executable_views: vec!["spice".to_owned()],
                stop_view: Some("spice".to_owned()),
                eligible_platforms: all_configuration_platforms(),
                target: None,
            },
        ];
        assert!(matches!(
            catalog.create(ambiguous),
            Err(ConfigurationSetError::AmbiguousOverridePatterns { .. })
        ));
        assert_eq!(catalog, before);

        let mut invalid = definition("Unbounded pattern");
        invalid.overrides[0].instance_path = "/**".to_owned();
        assert!(matches!(
            catalog.create(invalid),
            Err(ConfigurationSetError::InvalidHierarchyPattern { .. })
        ));
        assert_eq!(catalog, before);
    }

    #[test]
    fn scoped_binding_requires_an_explicit_execution_platform() {
        let mut catalog = ConfigurationSetCatalog::default();
        let mut invalid = definition("No execution target");
        invalid.overrides[0].eligible_platforms.clear();

        assert!(matches!(
            catalog.create(invalid),
            Err(ConfigurationSetError::NoEligiblePlatforms(_))
        ));
        assert!(catalog.configurations().is_empty());
    }

    #[test]
    fn stale_or_invalid_updates_preserve_the_complete_catalog() {
        let mut catalog = ConfigurationSetCatalog::default();
        let id = catalog.create(definition("Release")).expect("source");
        let before = catalog.clone();
        let mut changed = definition("Release updated");
        changed.executable_view_policy = vec!["fast schematic".to_owned()];
        assert!(matches!(
            catalog.update(id, 1, changed),
            Err(ConfigurationSetError::InvalidViewName { .. })
        ));
        assert_eq!(catalog, before);

        assert!(matches!(
            catalog.update(id, 2, definition("Release updated")),
            Err(ConfigurationSetError::RevisionConflict { .. })
        ));
        assert_eq!(catalog, before);
    }

    #[test]
    fn view_name_syntax_is_validated_and_a_custom_view_name_is_accepted() {
        let mut catalog = ConfigurationSetCatalog::default();
        for refused in ["", "a b", "a/b"] {
            let mut invalid = definition("Refused view name");
            invalid.executable_view_policy = vec![refused.to_owned()];
            invalid.stop_views.clear();
            assert!(
                matches!(
                    catalog.create(invalid),
                    Err(ConfigurationSetError::InvalidViewName { .. })
                ),
                "{refused:?} is not a view name"
            );
        }

        let mut custom = definition("Corner-specific views");
        custom.executable_view_policy = vec!["schematic_fast".to_owned(), "spice_tt".to_owned()];
        custom.stop_views = vec!["spice_tt".to_owned()];
        custom.overrides[0].executable_views = vec!["spice_tt".to_owned()];
        custom.overrides[0].stop_view = Some("spice_tt".to_owned());
        let id = catalog
            .create(custom)
            .expect("a project may name its own views");

        let stored = catalog.find(id).expect("stored configuration");
        assert_eq!(
            stored.executable_view_policy(),
            ["schematic_fast", "spice_tt"]
        );
        assert_eq!(stored.stop_views(), ["spice_tt"]);
    }

    #[test]
    fn a_configured_path_is_the_display_grammar_only() {
        let mut catalog = ConfigurationSetCatalog::default();
        let mut engine_spelled = definition("Engine spelling");
        engine_spelled.dut_path = "X1.X2".to_owned();
        engine_spelled.overrides.clear();
        let id = catalog
            .create(engine_spelled)
            .expect("the mutation boundary canonicalizes what it stores");
        assert_eq!(catalog.find(id).expect("stored").dut_path(), "/X1/X2");

        for engine in ["x1.x2", "X1.X2", "X1:X2"] {
            assert!(
                matches!(
                    parse_instance_path("configuration.dut-path", engine),
                    Err(ConfigurationSetError::EngineSpelledInstancePath { .. })
                ),
                "{engine} is the engine's spelling of a configured path"
            );
        }
        assert!(parse_instance_path("configuration.dut-path", "/X1/X2").is_ok());
    }

    fn scoped(instance_path: &str) -> ConfigurationSetOverride {
        ConfigurationSetOverride {
            instance_path: instance_path.to_owned(),
            executable_views: vec!["spice".to_owned()],
            stop_view: Some("spice".to_owned()),
            eligible_platforms: all_configuration_platforms(),
            target: None,
        }
    }

    #[test]
    fn fold_key_is_the_only_identity_rule() {
        // Two spellings of one scope, in the two alphabets the segment grammar
        // accepts. The old rules folded duplicates with Unicode case and
        // overlap with ASCII case, so the second pair was one scope to the
        // duplicate rule and two distinct scopes to the overlap rule.
        for (left, right) in [("/TOP/xafe", "/top/XAFE"), ("/XÉ/x1", "/Xé/X1")] {
            let mut duplicated = definition("Duplicated scope");
            duplicated.overrides = vec![scoped(left), scoped(right)];
            assert!(
                matches!(
                    ConfigurationSetCatalog::default().create(duplicated),
                    Err(ConfigurationSetError::DuplicateOverridePath(_))
                ),
                "{left} and {right} name one scope"
            );

            let mut ambiguous = definition("Overlapping scope");
            ambiguous.overrides = vec![
                scoped(&format!("{left}/*/A")),
                scoped(&format!("{right}/B/*")),
            ];
            assert!(
                matches!(
                    ConfigurationSetCatalog::default().create(ambiguous),
                    Err(ConfigurationSetError::AmbiguousOverridePatterns { .. })
                ),
                "{left} and {right} overlap by the rule that deduplicates them"
            );
        }

        // The fold is per character, so the final-sigma rule that `to_lowercase`
        // applies cannot split one scope into two.
        let capital = InstancePathPattern::parse("/XΣ").expect("capital sigma scope");
        let small = InstancePathPattern::parse("/Xσ").expect("small sigma scope");
        assert_eq!(pattern_fold_key(&capital), pattern_fold_key(&small));
        assert_eq!(
            pattern_fold_key(&InstancePathPattern::parse("/*/X1").expect("wildcard scope")),
            "/*/x1"
        );
        assert_eq!(
            pattern_fold_key(&InstancePathPattern::parse("/").expect("root scope")),
            InstancePath::root().fold_key()
        );
    }

    #[test]
    fn library_and_view_root_renames_revise_only_what_they_name() {
        let mut catalog = ConfigurationSetCatalog::default();
        let id = catalog
            .create(definition("Release"))
            .expect("configuration");

        assert_eq!(catalog.rename_library_roots("other", "renamed"), Ok(0));
        assert_eq!(catalog.find(id).expect("unchanged").revision(), 1);
        assert_eq!(catalog.rename_library_roots("USER", "shared"), Ok(1));
        assert_eq!(catalog.find(id).expect("renamed").root().library, "shared");
        assert_eq!(catalog.find(id).expect("renamed").revision(), 2);

        assert_eq!(
            catalog.rename_view_roots("shared", "top_tb", "schematic", "reviewed", |_, _| false),
            Ok(0),
            "a view rename in another view leaves the root alone"
        );
        assert_eq!(
            catalog.rename_view_roots("SHARED", "TOP_TB", "TESTBENCH", "reviewed", |_, _| false),
            Ok(1)
        );
        let renamed = catalog.find(id).expect("renamed");
        assert_eq!(renamed.root().view, "reviewed");
        assert_eq!(renamed.revision(), 3);
        catalog.validate().expect("renamed catalog validates");
    }

    #[test]
    fn instance_prefix_remap_follows_a_renamed_instance() {
        let mut catalog = ConfigurationSetCatalog::default();
        let mut source = definition("Release");
        source.overrides = vec![
            scoped("/XAFE/XADC"),
            scoped("/*/XPLL"),
            scoped("/XPMU/XLDO"),
        ];
        let id = catalog.create(source).expect("configuration");
        let digest = catalog.find(id).expect("stored").semantic_digest();

        let from = InstancePath::parse("/xafe").expect("renamed instance");
        let to = InstancePath::parse("/XANALOG").expect("new name");
        assert_eq!(
            catalog.remap_configuration_instance_paths(id, &[(from, to.clone())]),
            Ok(1)
        );

        let remapped = catalog.find(id).expect("remapped");
        assert_eq!(remapped.dut_path(), "/XANALOG");
        assert_eq!(
            remapped
                .overrides()
                .iter()
                .map(|scoped| scoped.instance_path.as_str())
                .collect::<Vec<_>>(),
            ["/*/XPLL", "/XANALOG/XADC", "/XPMU/XLDO"],
            "a wildcard position is left open and the untouched scope is kept"
        );
        assert_eq!(remapped.revision(), 2);
        assert_ne!(remapped.semantic_digest(), digest);
        catalog.validate().expect("remapped catalog validates");

        assert_eq!(
            catalog.remap_configuration_instance_paths(
                id,
                &[(
                    InstancePath::parse("/XNOWHERE").expect("absent instance"),
                    to
                )]
            ),
            Ok(0)
        );
        assert_eq!(catalog.find(id).expect("untouched").revision(), 2);
    }

    #[test]
    fn simultaneous_configuration_swaps_revise_once_and_collisions_roll_back() {
        let mut catalog = ConfigurationSetCatalog::default();
        let mut source = definition("Swaps");
        source.dut_path = "/X1/child".to_owned();
        source.overrides = vec![scoped("/X1/left"), scoped("/X2/right"), scoped("/*/common")];
        let id = catalog.create(source).unwrap();
        let mappings = [("/X1", "/X2"), ("/X2", "/X1")].map(|(from, to)| {
            (
                InstancePath::parse(from).unwrap(),
                InstancePath::parse(to).unwrap(),
            )
        });
        assert_eq!(
            catalog.remap_configuration_instance_paths(id, &mappings),
            Ok(1)
        );
        let changed = catalog.find(id).unwrap();
        assert_eq!(changed.dut_path(), "/X2/child");
        assert_eq!(changed.revision(), 2);
        let paths = changed
            .overrides()
            .iter()
            .map(|entry| entry.instance_path.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(paths, HashSet::from(["/X2/left", "/X1/right", "/*/common"]));
        let before = catalog.clone();
        let collisions = [("/X2/left", "/merged"), ("/X1/right", "/merged")].map(|(from, to)| {
            (
                InstancePath::parse(from).unwrap(),
                InstancePath::parse(to).unwrap(),
            )
        });
        assert!(
            catalog
                .remap_configuration_instance_paths(id, &collisions)
                .is_err()
        );
        assert_eq!(catalog, before);
    }

    #[test]
    fn path_remapping_requires_an_existing_configuration_and_preserves_other_roots() {
        let mut catalog = ConfigurationSetCatalog::default();
        let id = catalog.create(definition("Selected root")).unwrap();
        let mut other = definition("Independent root");
        other.root = CellViewRef::new("user", "other", "schematic");
        let other_id = catalog.create(other).unwrap();
        let other_before = catalog.find(other_id).unwrap().clone();
        let before = catalog.clone();
        let missing = ConfigurationSetId::new();
        assert_eq!(
            catalog.remap_configuration_instance_paths(missing, &[]),
            Err(ConfigurationSetError::NotFound(missing))
        );
        assert_eq!(catalog, before);
        let mappings = [(
            InstancePath::parse("/XAFE").unwrap(),
            InstancePath::parse("/XNEW").unwrap(),
        )];
        assert_eq!(
            catalog.remap_configuration_instance_paths(id, &mappings),
            Ok(1)
        );
        assert_eq!(catalog.find(id).unwrap().dut_path(), "/XNEW");
        assert_eq!(catalog.find(other_id).unwrap(), &other_before);
        assert_eq!(
            catalog.active_configuration_id(),
            before.active_configuration_id()
        );
    }

    #[test]
    fn instance_prefix_remap_can_re_root_onto_the_design_root() {
        let mut catalog = ConfigurationSetCatalog::default();
        let mut source = definition("Release");
        source.dut_path = "/XTB/XAFE".to_owned();
        source.overrides = vec![scoped("/XTB/XAFE/XADC")];
        let id = catalog.create(source).expect("configuration");

        assert_eq!(
            catalog.remap_configuration_instance_paths(
                id,
                &[(
                    InstancePath::parse("/XTB").expect("testbench wrapper"),
                    InstancePath::root()
                )]
            ),
            Ok(1)
        );
        let remapped = catalog.find(id).expect("remapped");
        assert_eq!(remapped.dut_path(), "/XAFE");
        assert_eq!(remapped.overrides()[0].instance_path, "/XAFE/XADC");
        catalog.validate().expect("re-rooted catalog validates");
    }
}
