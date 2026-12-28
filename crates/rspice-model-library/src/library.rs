//! Model source authority.
//!
//! Where a model came from and what that entitles it to. A PDK model is
//! read-only; a project model can be edited; an unauthenticated source
//! cannot seal a run. The authority is carried with the model rather than
//! inferred from its path.

use rspice_core_base::source_location::display_source_path;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{DeviceModel, ModelDefinitionMetadata, ProcessCorner};
use crate::lookup::DefinitionKind;
use rspice_vocabulary::product::{ContentDigest, ModelSourceId, ObjectRevision};

/// The comment every materialized model block is sealed under in a deck.
///
/// One spelling, in one place, because three things depend on it agreeing: the
/// corner materializer that writes it into the deck an engine reads, the model
/// execution plan that writes it into a reference deck, and the executed-deck
/// archive that reads it back to say which model sources a completed run was
/// actually given. Two spellings would mean a deck a reader can see and a
/// workspace cannot describe.
///
/// It lives beside the authority it labels rather than beside either writer,
/// so both writers and the reader can name it without any of them reaching
/// across a layer for it.
pub const SEALED_MODEL_SOURCE_MARKER: &str = "* RSpice model source: ";

/// The names a file's typical section goes by, the one preferred first: the
/// section adding a file chooses for every test.
pub const TYPICAL_SECTIONS: [&str; 4] = ["typical", "tt", "tm", "nom"];

/// The sealed model sources one deck's own comments name.
pub fn sealed_model_sources(deck: &str) -> Vec<String> {
    deck.lines()
        .filter_map(|line| line.trim_start().strip_prefix(SEALED_MODEL_SOURCE_MARKER))
        .map(|label| label.trim().to_owned())
        .collect()
}

/// Ownership and execution policy for a model library's source material.
///
/// External libraries are re-authenticated from the live filesystem for every
/// native run. Project-owned sources and retained imports execute from their
/// digest-checked bytes on every platform. A retained import remains
/// read-only and does not acquire project-authoring metadata merely because
/// its bytes travel with the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModelSourceAuthority {
    External,
    RetainedImport {
        source_id: ModelSourceId,
        digest: ContentDigest,
    },
    ProjectOwned {
        source_id: ModelSourceId,
        revision: ObjectRevision,
        digest: ContentDigest,
    },
}

impl ModelSourceAuthority {
    #[must_use]
    pub const fn is_project_owned(self) -> bool {
        matches!(self, Self::ProjectOwned { .. })
    }

    #[must_use]
    pub const fn uses_retained_bytes(self) -> bool {
        matches!(
            self,
            Self::RetainedImport { .. } | Self::ProjectOwned { .. }
        )
    }

    #[must_use]
    pub const fn retained_root_digest(self) -> Option<ContentDigest> {
        match self {
            Self::RetainedImport { digest, .. } | Self::ProjectOwned { digest, .. } => Some(digest),
            Self::External => None,
        }
    }
}

/// Host-local absolute identity used only inside the authenticated in-memory
/// source resolver. Project ownership is carried by `ModelSourceId`; this path
/// is regenerated on restore so cross-platform projects never depend on the
/// path syntax of the machine that saved them.
pub fn project_owned_source_path(source_id: ModelSourceId) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(format!(
            r"C:\__rspice_project__\model-sources\{source_id}\definition.model"
        ))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(format!(
            "/__rspice_project__/model-sources/{source_id}/definition.model"
        ))
    }
}

/// One canonical member of an explicitly accepted external model-source
/// closure. Paths are absolute, symlink-resolved identities captured by the
/// library parser; digests identify the exact bytes parsed at refresh time.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSourcePin {
    pub path: PathBuf,
    pub digest: rspice_vocabulary::product::ContentDigest,
}

/// Authenticated bytes retained for one pinned source. Native execution
/// revalidates external libraries against the live filesystem, while
/// project-owned execution and browser execution use these retained bytes.
/// Keeping the bytes in the project also makes recovery checkpoints
/// self-contained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSourceContent {
    pub path: PathBuf,
    /// Written as one base64 string. Serde writes a byte vector as an array
    /// of numbers, one to a line in a saved project, which made a project
    /// twenty times the size of the model files it carries. A project saved
    /// with the array still opens.
    #[serde(with = "base64_bytes")]
    pub bytes: Vec<u8>,
}

impl ModelSourceContent {
    /// The file's text as a run reads it, in whichever encoding it is kept.
    /// Bytes no run reads as text show as replacement marks.
    #[must_use]
    pub fn text(&self) -> String {
        rspice_core_netlist::netlist::decode_source_bytes(&self.bytes)
            .unwrap_or_else(|_| String::from_utf8_lossy(&self.bytes).into_owned())
    }

    /// Why the file's text cannot be written, when it is kept in an encoding
    /// RSpice only reads. `file` is what the sentence calls it.
    #[must_use]
    pub fn unwritable(&self, file: &str) -> Option<String> {
        crate::part_text_edit::unwritable(&self.bytes, file)
    }
}

mod base64_bytes {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserializer, Serializer, de};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        struct Bytes;
        impl<'de> de::Visitor<'de> for Bytes {
            type Value = Vec<u8>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a model file's bytes as a base64 string")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Vec<u8>, E> {
                STANDARD.decode(text).map_err(E::custom)
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
                let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(byte) = seq.next_element()? {
                    bytes.push(byte);
                }
                Ok(bytes)
            }
        }
        deserializer.deserialize_any(Bytes)
    }
}

/// One authenticated dependency-resolution edge captured at explicit import
/// or refresh. Retaining the owning source and written path literal preserves
/// symlink, filesystem case, and search-precedence behavior without consulting
/// the filesystem during a run.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSourceEdge {
    pub owner: PathBuf,
    pub requested_path: String,
    pub target: PathBuf,
}

/// Whether a persisted source identity is absolute on either the current host
/// or one of the other desktop platforms supported by RSpice.
///
/// Projects are portable metadata. A Windows path restored on Unix (or a Unix
/// path restored on Windows) must remain a valid, repairable binding even
/// though it cannot be opened on the current host.
pub fn is_portable_absolute_path(path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }

    let literal = path.to_string_lossy();
    if literal.starts_with('/') {
        return true;
    }

    let normalized = literal.replace('\\', "/");
    let candidate = normalized
        .strip_prefix("//?/")
        .or_else(|| normalized.strip_prefix("//./"))
        .unwrap_or(&normalized);
    let candidate = candidate
        .strip_prefix("UNC/")
        .or_else(|| candidate.strip_prefix("unc/"))
        .unwrap_or(candidate);

    let bytes = candidate.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/')
        || (normalized.starts_with("//")
            && candidate
                .split('/')
                .filter(|component| !component.is_empty())
                .take(2)
                .count()
                == 2)
}

/// Where a model file the project keeps a copy of is listed: a name, the same
/// on every computer, and no place on a disk.
pub(crate) const KEPT_FILES: &str = "/rspice-browser/model-sources/";

/// Whether `path` names a model file the project keeps a copy of. Its text is
/// in the project, so no disk is asked for it.
#[must_use]
pub fn is_kept_source_path(path: &Path) -> bool {
    path.to_string_lossy()
        .replace('\\', "/")
        .starts_with(KEPT_FILES)
}

/// Whether an otherwise-valid absolute identity belongs to another host path
/// syntax and therefore must never be probed by this process.
#[must_use]
pub fn is_foreign_platform_absolute_path(path: &Path) -> bool {
    is_portable_absolute_path(path) && !path.is_absolute() && !is_kept_source_path(path)
}

/// Find the first pinned source that cannot be reached by following captured
/// dependency edges from this library's root.
pub fn first_unreachable_source<'a>(
    root: &Path,
    sources: &'a [ModelSourcePin],
    edges: &[ModelSourceEdge],
) -> Option<&'a Path> {
    let mut reachable = HashSet::<PathBuf>::with_capacity(sources.len());
    reachable.insert(root.to_path_buf());

    loop {
        let before = reachable.len();
        for edge in edges {
            if reachable.contains(&edge.owner) {
                reachable.insert(edge.target.clone());
            }
        }
        if reachable.len() == before {
            break;
        }
    }

    sources
        .iter()
        .map(|source| source.path.as_path())
        .find(|source| !reachable.contains(*source))
}

pub fn subcircuit_interface_key(section: Option<&str>, name: &str) -> String {
    section.map_or_else(
        || name.to_owned(),
        |section| format!("{section}\u{1f}{name}"),
    )
}

/// One definition an import refused while keeping the rest of its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkippedDefinition {
    /// The `.model` or `.subckt` name, or the file name for a file-wide refusal.
    pub name: String,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    /// Why it was refused, as a sentence.
    pub reason: String,
}

/// Exact, source-authenticated public interface of one executable `.SUBCKT`.
///
/// This is intentionally separate from a schematic symbol. Import establishes
/// the ordered terminal and parameter contract; an engineer can then review
/// that contract before creating a governed `X`-instance symbol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSubcircuitInterface {
    pub name: String,
    pub ports: Vec<String>,
    #[serde(default)]
    pub parameter_defaults: BTreeMap<String, String>,
    pub description: Option<String>,
    pub file_path: Option<PathBuf>,
    pub source_line: Option<usize>,
    pub section: Option<String>,
    /// The subcircuits its body calls, by name, each once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<String>,
    /// The power MOSFET it is, when its body is one MOSFET on its pins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_mosfet: Option<crate::SubcircuitMosfet>,
}

/// A PDK model library
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelLibrary {
    /// Library name (e.g., "tsmc180_1p8v")
    pub name: String,
    /// PDK name
    pub pdk_name: String,
    /// Technology node (e.g., "180nm", "65nm")
    pub technology_node: String,
    /// Root execution identity. This is a live filesystem path only for an
    /// external library; project-owned sources use a regenerated virtual path.
    pub root_path: Option<PathBuf>,
    /// Authority that decides whether execution reads the live path or the
    /// retained project bytes.
    pub source_authority: ModelSourceAuthority,
    /// Canonical, deterministic root-plus-transitive-include closure accepted
    /// by the last successful load or refresh. An empty closure is valid only
    /// for an in-memory library or a legacy external binding that has not yet
    /// been explicitly refreshed; unpinned external bindings are never runnable.
    #[serde(default)]
    pub source_closure: Vec<ModelSourcePin>,
    /// Exact bytes corresponding one-for-one with `source_closure`.
    #[serde(default)]
    pub source_contents: Vec<ModelSourceContent>,
    /// Authenticated resolution graph for the accepted source closure.
    #[serde(default)]
    pub source_edges: Vec<ModelSourceEdge>,
    /// Every definition the file holds, for browsing: each section's in the
    /// order the file declares them, then its top level, a name an earlier
    /// one gives kept from it, as a test reading every section in that order
    /// sees them. What a test reads of the file is [`Self::models_reading`]
    /// of the sections it reads.
    pub models: HashMap<String, DeviceModel>,
    /// Complete top-level model namespace retained independently of the active
    /// section so changing corners can rebuild `models` without reparsing or
    /// leaving parameters from the previously selected section behind.
    #[serde(default)]
    pub top_level_models: HashMap<String, DeviceModel>,
    /// Complete model definitions by exact source section name.
    #[serde(default)]
    pub section_models: HashMap<String, HashMap<String, DeviceModel>>,
    /// Exact public interfaces of top-level and section-addressable
    /// subcircuits. Map keys are the exact name at top level and the stable
    /// `section + unit-separator + name` identity inside a `.lib` section.
    #[serde(default)]
    pub subcircuits: HashMap<String, ModelSubcircuitInterface>,
    /// Project-owned typed authoring metadata keyed by exact model name.
    /// External libraries may omit it; its absence is displayed
    /// honestly rather than synthesized.
    #[serde(default)]
    pub model_definition_metadata: HashMap<String, ModelDefinitionMetadata>,
    /// The points read off each part's datasheet, by the part's name. They
    /// are the project's, whoever the file is: reading the file again keeps
    /// them, and no run reads them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub datasheets: BTreeMap<String, Vec<crate::DatasheetCurve>>,
    /// Process corners
    pub corners: HashMap<String, ProcessCorner>,
    /// The sections the file declares, in its own order. A test that says
    /// nothing of the file reads the first of them.
    #[serde(default)]
    pub declared_sections: Vec<String>,
    /// Version string
    pub version: String,
    /// Definitions the last reading of the file left out: broken, duplicated
    /// or encrypted. The project keeps the list with the file, so one that
    /// was read then and cannot be read now is told apart from these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_definitions: Vec<SkippedDefinition>,
}

impl ModelLibrary {
    /// The accepted root pin, when this library has a content-pinned source closure.
    pub fn pinned_root_digest(&self) -> Option<ContentDigest> {
        let root = self.root_path.as_deref()?;
        self.source_closure
            .iter()
            .find(|pin| pin.path == root)
            .map(|pin| pin.digest)
    }

    /// Authenticate the complete retained source graph against this project revision.
    pub fn validate_project_owned_retained_closure(&self) -> Result<(), String> {
        let ModelSourceAuthority::ProjectOwned {
            digest: root_digest,
            ..
        } = self.source_authority
        else {
            return Err(format!(
                "Model file '{}' is not kept in the project",
                self.name
            ));
        };
        let root = self.root_path.as_ref().ok_or_else(|| {
            format!(
                "The project's model file '{}' does not say which file it was read from; add it again",
                self.name
            )
        })?;
        if self.source_closure.is_empty() || self.source_closure.len() != self.source_contents.len()
        {
            return Err(format!(
                "The project does not keep every file its model file '{}' reads; add the file again",
                self.name
            ));
        }
        let mut pins = BTreeMap::new();
        for pin in &self.source_closure {
            if pins.insert(pin.path.clone(), pin.digest).is_some() {
                return Err(format!(
                    "The project's model file '{}' lists '{}' twice; add the file again",
                    self.name,
                    display_source_path(&pin.path)
                ));
            }
        }
        let mut contents = BTreeMap::new();
        for content in &self.source_contents {
            if contents
                .insert(content.path.clone(), &content.bytes)
                .is_some()
            {
                return Err(format!(
                    "The project's model file '{}' keeps the text of '{}' twice; add the file again",
                    self.name,
                    display_source_path(&content.path)
                ));
            }
        }
        if pins.keys().ne(contents.keys()) {
            return Err(format!(
                "The files the project's model file '{}' reads and the text kept of them are not the same files; add the file again",
                self.name
            ));
        }
        for (path, expected) in &pins {
            let bytes = contents
                .get(path)
                .expect("pin/content key equality was checked above");
            let actual = ContentDigest::from_bytes(Sha256::digest(bytes).into());
            if actual != *expected {
                return Err(format!(
                    "The text the project keeps of '{}' is damaged; add the file again",
                    display_source_path(path)
                ));
            }
        }
        if pins.get(root) != Some(&root_digest) {
            return Err(format!(
                "The text the project keeps of the model file '{}' is not its latest version; add the file again",
                self.name
            ));
        }
        if self
            .source_edges
            .iter()
            .any(|edge| !pins.contains_key(&edge.owner) || !pins.contains_key(&edge.target))
            || first_unreachable_source(root, &self.source_closure, &self.source_edges).is_some()
        {
            return Err(format!(
                "The project's model file '{}' does not say which of its files includes which; add the file again",
                self.name
            ));
        }
        Ok(())
    }

    /// What this library is, in the words its own provenance justifies.
    ///
    /// This is the phrase every executed deck seals its model blocks under and
    /// every run receipt attributes a result to, so it has to be the strongest
    /// true statement about where the bytes came from.
    ///
    /// Each library says what it is — authored here or retained — except a file on this machine, which is named by its path
    /// because the path *is* its identity. A retained bundle is addressed by
    /// the digest of its own contents, so its path names bytes rather than an
    /// origin, and is never the label.
    pub fn provenance_label(&self) -> String {
        let origin = match self.source_authority {
            ModelSourceAuthority::ProjectOwned { .. } => "authored in this project",
            ModelSourceAuthority::RetainedImport { .. } => "copied into this project",
            ModelSourceAuthority::External => {
                return self
                    .root_path
                    .as_ref()
                    .map_or_else(|| self.name.clone(), |path| path.display().to_string());
            }
        };
        format!("{origin} · {}", self.name)
    }

    /// Create a new library.
    ///
    /// A new library declares no corners. A corner is a binding to a `.lib`
    /// section, so one can only exist where a source declares a section to
    /// bind: every path that loads, imports, or authors a sectioned source
    /// builds the corner catalog from that source's own section names, and
    /// the Corners page authors the rest. Seeding tt/ff/ss/fs/sf here instead
    /// gave every library five corners bound to nothing, and the Corners page
    /// correctly reported all five as unresolved on a project that had done
    /// nothing wrong.
    ///
    /// It is a linked library with no file until a loader names one, so it
    /// holds only what is put into it and gives a run nothing to read.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pdk_name: String::new(),
            technology_node: String::new(),
            root_path: None,
            source_authority: ModelSourceAuthority::External,
            source_closure: Vec::new(),
            source_contents: Vec::new(),
            source_edges: Vec::new(),
            models: HashMap::new(),
            top_level_models: HashMap::new(),
            section_models: HashMap::new(),
            subcircuits: HashMap::new(),
            model_definition_metadata: HashMap::new(),
            datasheets: BTreeMap::new(),
            corners: HashMap::new(),
            declared_sections: Vec::new(),
            version: String::new(),
            skipped_definitions: Vec::new(),
        }
    }

    /// Whether a run reads anything from this library: a file it links, or
    /// the bytes the project keeps for it. A library made in memory with no
    /// file holds only what was parsed into it, and a Touchstone file holds
    /// no cards: the block that names it reads it.
    #[must_use]
    pub fn has_execution_source(&self) -> bool {
        (self.root_path.is_some() || self.source_authority.uses_retained_bytes())
            && !self.is_touchstone()
    }

    /// Set technology
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_technology(mut self, pdk: impl Into<String>, node: impl Into<String>) -> Self {
        self.pdk_name = pdk.into();
        self.technology_node = node.into();
        self
    }

    /// Add a model
    pub fn add_model(&mut self, model: DeviceModel) {
        self.top_level_models
            .insert(model.name.clone(), model.clone());
        self.models.insert(model.name.clone(), model);
    }

    /// Get a model by name
    pub fn get_model(&self, name: &str) -> Option<&DeviceModel> {
        self.models.get(name)
    }

    /// Rebuild the browsable definition set from the complete section-aware
    /// catalog: what a test reading every section in the file's order sees.
    /// Legacy and synthetic libraries that predate the complete catalog keep
    /// their existing set until they are refreshed from source.
    pub fn refresh_effective_model_projection(&mut self) {
        if self.top_level_models.is_empty() && self.section_models.is_empty() {
            return;
        }
        self.models = self
            .models_reading(&self.sections_in_order())
            .into_iter()
            .map(|model| (model.name.clone(), model.clone()))
            .collect();
    }

    /// The definitions of the section `section`, found ignoring case.
    fn section_named(&self, section: &str) -> Option<&HashMap<String, DeviceModel>> {
        self.section_models
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(section))
            .map(|(_, models)| models)
    }

    /// The sections the file declares, in its order: as it was read, or by
    /// name where it was not read from a file.
    #[must_use]
    pub fn sections_in_order(&self) -> Vec<String> {
        if !self.declared_sections.is_empty() {
            return self.declared_sections.clone();
        }
        let mut names = self.section_models.keys().cloned().collect::<Vec<_>>();
        names.sort_by_key(|name| name.to_ascii_lowercase());
        names
    }

    /// The section a test that says nothing of the file reads, as adding
    /// the file chooses it: the one named `typical`, `tt`, `tm` or `nom`, in
    /// that order, spelled as the file spells it; otherwise the one section
    /// whose name ends in one of them or in `typ`, as IHP's corner files
    /// name theirs `mos_tt` and `cap_typ`. `None` where the file has none of
    /// them, or several, and then a run asks for a section to be chosen.
    #[must_use]
    pub fn typical_section(&self) -> Option<String> {
        TYPICAL_SECTIONS
            .iter()
            .find_map(|typical| {
                self.corners
                    .keys()
                    .find(|corner| corner.eq_ignore_ascii_case(typical))
                    .cloned()
            })
            .or_else(|| {
                let mut typical = self.corners.keys().filter(|corner| {
                    corner.rsplit_once('_').is_some_and(|(_, last)| {
                        TYPICAL_SECTIONS
                            .iter()
                            .chain(&["typ"])
                            .any(|name| last.eq_ignore_ascii_case(name))
                    })
                });
                match (typical.next(), typical.next()) {
                    (Some(only), None) => Some(only.clone()),
                    _ => None,
                }
            })
    }

    /// The definitions a test reading the sections `sections` of the file
    /// sees: each of them in turn, then the top level, a name an earlier one
    /// gives kept from it. A library with no section catalogue gives its own
    /// set whatever is read.
    #[must_use]
    pub fn models_reading(&self, sections: &[String]) -> Vec<&DeviceModel> {
        if self.top_level_models.is_empty() && self.section_models.is_empty() {
            return self.models.values().collect();
        }
        let mut names = HashSet::new();
        self.definitions_read(sections)
            .filter(|model| names.insert(model.name.to_ascii_lowercase()))
            .collect()
    }

    /// The definition named `name` a test reading `sections` of the file
    /// sees, found ignoring case.
    #[must_use]
    pub fn model_reading(&self, name: &str, sections: &[String]) -> Option<&DeviceModel> {
        if self.top_level_models.is_empty() && self.section_models.is_empty() {
            return self
                .models
                .values()
                .find(|model| model.name.eq_ignore_ascii_case(name));
        }
        self.definitions_read(sections)
            .find(|model| model.name.eq_ignore_ascii_case(name))
    }

    /// Every definition of the sections `sections` in turn, then of the top
    /// level: a name more than one of them defines comes once from each.
    fn definitions_read<'a>(
        &'a self,
        sections: &[String],
    ) -> impl Iterator<Item = &'a DeviceModel> {
        sections
            .iter()
            .filter_map(|section| self.section_named(section))
            .flat_map(HashMap::values)
            .chain(self.top_level_models.values())
    }

    /// The subcircuits a test reading the sections `sections` of the file
    /// sees, by name, read as [`Self::models_reading`] reads its models: each
    /// section in turn, then the top level, a name an earlier one gives kept
    /// from it.
    #[must_use]
    pub fn subcircuits_reading(&self, sections: &[String]) -> Vec<&ModelSubcircuitInterface> {
        let mut read = self.subcircuits_read(sections, |_| true);
        read.sort_by_cached_key(|subcircuit| subcircuit.name.to_ascii_lowercase());
        read.dedup_by(|later, first| later.name.eq_ignore_ascii_case(&first.name));
        read
    }

    /// The subcircuits named `name` a test reading `sections` of the file
    /// sees, found ignoring case: each section's in turn, then the top
    /// level's. The first is the one a run uses.
    #[must_use]
    pub fn subcircuits_named(
        &self,
        name: &str,
        sections: &[String],
    ) -> Vec<&ModelSubcircuitInterface> {
        self.subcircuits_read(sections, |subcircuit| {
            subcircuit.name.eq_ignore_ascii_case(name)
        })
    }

    /// The subcircuit named `name`, found ignoring case: the one a test
    /// reading `sections` of the file uses, and where none of those defines
    /// it, the first the file writes, so it can still be read and drawn.
    #[must_use]
    pub fn subcircuit_named(
        &self,
        name: &str,
        sections: &[String],
    ) -> Option<&ModelSubcircuitInterface> {
        self.subcircuits_named(name, sections)
            .into_iter()
            .next()
            .or_else(|| {
                self.subcircuits
                    .values()
                    .filter(|subcircuit| subcircuit.name.eq_ignore_ascii_case(name))
                    .min_by(|left, right| {
                        let place = |subcircuit: &'_ ModelSubcircuitInterface| {
                            (subcircuit.file_path.clone(), subcircuit.source_line)
                        };
                        place(left)
                            .cmp(&place(right))
                            .then_with(|| left.section.cmp(&right.section))
                    })
            })
    }

    /// The text of the definition of `name` a test reading `sections` of the
    /// file uses, in lower case, its spacing made single and its comments left
    /// out, so two files that write it alike agree. `None` when the file does
    /// not define it, or keeps no text of it.
    #[must_use]
    pub fn definition_text(
        &self,
        kind: DefinitionKind,
        name: &str,
        sections: &[String],
    ) -> Option<String> {
        let (path, line) = match kind {
            DefinitionKind::Model => {
                let model = self.model_reading(name, sections)?;
                (model.file_path.as_ref()?, model.source_line?)
            }
            DefinitionKind::Subcircuit => {
                let subcircuit = self.subcircuits_named(name, sections).into_iter().next()?;
                (subcircuit.file_path.as_ref()?, subcircuit.source_line?)
            }
        };
        let content = self
            .source_contents
            .iter()
            .find(|content| content.path == *path)?;
        let text = content.text();
        crate::section_overlap::card_text(&text.lines().collect::<Vec<_>>(), line)
    }

    /// Every subcircuit `wanted` of the sections `sections` in turn, then of
    /// the top level: a name more than one of them defines comes once from
    /// each.
    fn subcircuits_read(
        &self,
        sections: &[String],
        wanted: impl Fn(&ModelSubcircuitInterface) -> bool,
    ) -> Vec<&ModelSubcircuitInterface> {
        let place = |subcircuit: &ModelSubcircuitInterface| match subcircuit.section.as_deref() {
            Some(section) => sections
                .iter()
                .position(|read| read.eq_ignore_ascii_case(section)),
            None => Some(sections.len()),
        };
        let mut read = self
            .subcircuits
            .values()
            .filter(|subcircuit| wanted(subcircuit))
            .filter_map(|subcircuit| Some((place(subcircuit)?, subcircuit)))
            .collect::<Vec<_>>();
        read.sort_by_key(|(place, _)| *place);
        read.into_iter().map(|(_, subcircuit)| subcircuit).collect()
    }

    /// The sections the corner `corner` reads: those it binds, else the
    /// section of its own name.
    #[must_use]
    pub fn sections_of_corner(&self, corner: &str) -> Vec<String> {
        let bound = self
            .corners
            .get(corner)
            .map(|corner| {
                corner
                    .effective_section_bindings()
                    .into_iter()
                    .map(|binding| binding.section)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if bound.is_empty() {
            vec![corner.to_owned()]
        } else {
            bound
        }
    }

    /// Get model count
    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    /// Stable source revision for an editable, project-owned definition.
    #[must_use]
    #[cfg(any(test, feature = "test-support"))]
    pub const fn project_source_revision(&self) -> Option<ObjectRevision> {
        match self.source_authority {
            ModelSourceAuthority::ProjectOwned { revision, .. } => Some(revision),
            ModelSourceAuthority::External | ModelSourceAuthority::RetainedImport { .. } => None,
        }
    }

    /// Get corner count
    pub fn corner_count(&self) -> usize {
        self.corners.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model file's bytes, a Latin-1 µ among them, are saved as one string
    /// and read back exactly; a project that saved them as numbers opens.
    #[test]
    fn a_model_files_bytes_are_saved_as_one_string_and_read_back_exactly() {
        let content = ModelSourceContent {
            path: PathBuf::from("models/opamp.lib"),
            bytes: b".model D1 D (IS=1e-14) * 1 \xb5A\n".to_vec(),
        };
        let saved = serde_json::to_string_pretty(&content).expect("the content saves");
        assert_eq!(saved.lines().count(), 4, "{saved}");
        let read: ModelSourceContent = serde_json::from_str(&saved).expect("the content reads");
        assert_eq!(read, content);

        let older = r#"{"path": "models/opamp.lib", "bytes": [46, 101, 110, 100, 181]}"#;
        let read: ModelSourceContent = serde_json::from_str(older).expect("the older form reads");
        assert_eq!(read.bytes, b".end\xb5");
    }

    #[test]
    fn the_sealed_comments_name_the_model_sources_the_engine_was_given() {
        let deck = format!(
            "run deck\n{SEALED_MODEL_SOURCE_MARKER}copied into this project · opamps\n.model X D\n\
             * an ordinary comment\n  {SEALED_MODEL_SOURCE_MARKER}built into RSpice · functional \n\
             .end\n"
        );
        assert_eq!(
            sealed_model_sources(&deck),
            vec![
                "copied into this project · opamps".to_owned(),
                "built into RSpice · functional".to_owned(),
            ]
        );
        assert!(
            sealed_model_sources("deck\n.end\n").is_empty(),
            "a deck with no sealed block names no model source"
        );
    }

    #[test]
    fn a_files_typical_section_is_named_typical_or_is_its_one_section_ending_so() {
        let file = |sections: &[&str]| {
            let mut library = ModelLibrary::new("kit");
            for section in sections {
                library
                    .corners
                    .insert((*section).to_owned(), ProcessCorner::new(*section));
            }
            library.typical_section()
        };
        assert_eq!(file(&["ff", "TT", "ss"]).as_deref(), Some("TT"));
        // IHP's corner files: one section ends in `_tt` or `_typ`.
        assert_eq!(
            file(&[
                "mos_tt",
                "mos_tt_mismatch",
                "mos_tt_stat",
                "mos_ss",
                "mos_ff"
            ])
            .as_deref(),
            Some("mos_tt")
        );
        assert_eq!(
            file(&["cap_typ", "cap_typ_stat", "cap_bcs", "cap_wcs"]).as_deref(),
            Some("cap_typ")
        );
        // Two such sections say nothing of which is meant.
        assert_eq!(file(&["mos_tt", "dio_tt", "mos_ss"]), None);
        assert_eq!(file(&["fast", "slow"]), None);
    }

    /// A subcircuit two sections and the top level each define is read from
    /// the first section a test names, and from no section it leaves out.
    #[test]
    fn a_subcircuit_is_read_from_the_first_section_that_defines_it() {
        let mut library = ModelLibrary::new("kit");
        for (section, pins) in [
            (Some("tt"), "d g s b"),
            (Some("ss"), "b s g d"),
            (None, "1 2 3 4"),
        ] {
            library.subcircuits.insert(
                subcircuit_interface_key(section, "NFET"),
                ModelSubcircuitInterface {
                    name: "NFET".to_owned(),
                    ports: pins.split(' ').map(str::to_owned).collect(),
                    parameter_defaults: BTreeMap::new(),
                    description: None,
                    file_path: None,
                    source_line: None,
                    section: section.map(str::to_owned),
                    calls: Vec::new(),
                    power_mosfet: None,
                },
            );
        }
        let pins = |sections: &[&str]| {
            let sections = sections
                .iter()
                .map(|section| (*section).to_owned())
                .collect::<Vec<_>>();
            let all = library
                .subcircuits_named("nfet", &sections)
                .into_iter()
                .map(|subcircuit| subcircuit.ports.concat())
                .collect::<Vec<_>>();
            let listed = library.subcircuits_reading(&sections);
            assert_eq!(listed.len(), 1, "one name");
            assert_eq!(listed[0].ports.concat(), all[0], "the one a run uses");
            all
        };
        assert_eq!(pins(&["TT"]), ["dgsb", "1234"]);
        assert_eq!(pins(&["ss"]), ["bsgd", "1234"]);
        assert_eq!(pins(&["ss", "tt"]), ["bsgd", "dgsb", "1234"]);
        assert_eq!(pins(&[]), ["1234"]);
        assert!(library.subcircuits_named("pfet", &[]).is_empty());
    }

    #[test]
    fn project_closure_authenticates_authority_bytes_and_reachability() {
        let mut library = ModelLibrary::new("owned");
        assert!(
            library
                .validate_project_owned_retained_closure()
                .expect_err("only project-owned sources can be edited")
                .contains("is not kept in the project")
        );
        let source_id = ModelSourceId::new();
        let root = project_owned_source_path(source_id);
        let bytes = b".model nch NMOS (LEVEL=1)\n".to_vec();
        let digest = ContentDigest::from_bytes(Sha256::digest(&bytes).into());
        library.root_path = Some(root.clone());
        library.source_authority = ModelSourceAuthority::ProjectOwned {
            source_id,
            revision: ObjectRevision::INITIAL,
            digest,
        };
        library.source_closure.push(ModelSourcePin {
            path: root.clone(),
            digest,
        });
        library.source_contents.push(ModelSourceContent {
            path: root.clone(),
            bytes,
        });
        library
            .validate_project_owned_retained_closure()
            .expect("authenticated root");

        let mut tampered = library.clone();
        tampered.source_contents[0].bytes.push(b' ');
        assert!(
            tampered
                .validate_project_owned_retained_closure()
                .expect_err("retained bytes must match their pin")
                .contains("is damaged")
        );

        let child = root.with_file_name("child.model");
        library.source_closure.push(ModelSourcePin {
            path: child.clone(),
            digest,
        });
        library.source_contents.push(ModelSourceContent {
            path: child.clone(),
            bytes: library.source_contents[0].bytes.clone(),
        });
        assert!(
            library
                .validate_project_owned_retained_closure()
                .expect_err("authenticated but disconnected members must fail")
                .contains("which of its files includes which")
        );
        library.source_edges.push(ModelSourceEdge {
            owner: root,
            requested_path: "child.model".to_owned(),
            target: child,
        });
        library
            .validate_project_owned_retained_closure()
            .expect("connected closure");
    }

    /// Both desktop path syntaxes are absolute identities on every host.
    ///
    /// The two cases cover each other: on Windows the Unix spelling is the one
    /// `Path::is_absolute` rejects, and on macOS and Linux it is the Windows
    /// spelling. Whichever host runs this, one of them is exercising the
    /// syntax-only branch — so a regression that quietly reverts to asking the
    /// running host fails here rather than on one runner in CI.
    #[test]
    fn either_desktop_path_syntax_is_absolute_on_any_host() {
        for absolute in [
            r"C:\models\cmos.lib",
            "C:/models/cmos.lib",
            r"\\?\C:\models\cmos.lib",
            r"\\server\share\models\cmos.lib",
            "/models/cmos.lib",
        ] {
            assert!(
                is_portable_absolute_path(Path::new(absolute)),
                "{absolute} is an absolute identity"
            );
        }

        for relative in ["models/cmos.lib", r"models\cmos.lib", "cmos.lib", ""] {
            assert!(
                !is_portable_absolute_path(Path::new(relative)),
                "{relative} is not an absolute identity"
            );
        }
    }

    /// Every origin says what it is.
    ///
    /// The retained case is the one that matters: its root path is the digest
    /// of the bundle's own contents, so sealing a deck under that path names
    /// bytes and tells a reader nothing about where they came from.
    #[test]
    fn a_library_is_labelled_as_what_its_provenance_says_it_is() {
        let mut library = ModelLibrary::new("proving");
        assert_eq!(
            library.provenance_label(),
            "proving",
            "a library with no file is named by its name"
        );

        library.root_path = Some(PathBuf::from("/models/cmos.lib"));
        assert_eq!(
            library.provenance_label(),
            "/models/cmos.lib",
            "a file on this machine is named by the path that is its identity"
        );

        library.source_authority = ModelSourceAuthority::RetainedImport {
            source_id: rspice_vocabulary::product::ModelSourceId::new(),
            digest: rspice_vocabulary::product::ContentDigest::from_bytes([7; 32]),
        };
        library.root_path = Some(PathBuf::from(
            "/rspice-browser/model-sources/9f2c/models/proving.lib",
        ));
        assert_eq!(
            library.provenance_label(),
            "copied into this project · proving"
        );
    }
}
