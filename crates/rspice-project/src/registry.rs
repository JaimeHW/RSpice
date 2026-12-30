//! Project-document identities, dirty comparison and canonical fingerprints.

mod canonical;
mod fingerprints;
mod working;
#[cfg(any(test, feature = "document-fingerprint-observation"))]
pub(crate) use fingerprints::observe;
#[cfg(any(test, feature = "document-fingerprint-observation"))]
pub use fingerprints::{DOCUMENT_DIGESTS, DRAWING_DIGESTS, FINGERPRINT_PASSES, PROJECT_CAPTURES};
pub use fingerprints::{
    content_digest, document_digests, document_fingerprints,
    document_fingerprints_with_results_cache, unobserved,
};

pub mod result_fingerprint;
pub use result_fingerprint::ResultFingerprintCache;
pub use working::{ViewRevision, WorkingDocuments, WorkingSource, view_revisions};

use rspice_design::schematic::document::SchematicDocument;
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::product::ContentDigest;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;

/// Stable identity of every project-owned document that participates in
/// Save, Revert, and dirty-state decisions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ProjectDocumentId {
    ProjectConfiguration,
    CellView(CellViewRef),
    SimulationPlan,
    ResultHistory,
    ModelCatalog,
    NetlistSource,
    StimulusLibrary,
}

impl ProjectDocumentId {
    pub fn stable_key(&self) -> String {
        match self {
            Self::ProjectConfiguration => "project/configuration".to_owned(),
            Self::CellView(reference) => format!("design/{}", reference.key()),
            Self::SimulationPlan => "simulation/plan".to_owned(),
            Self::ResultHistory => "results/history".to_owned(),
            Self::ModelCatalog => "models/catalog".to_owned(),
            Self::NetlistSource => "netlist/source".to_owned(),
            Self::StimulusLibrary => "stimulus/library".to_owned(),
        }
    }

    /// The document as a reader names it in a save, close, or revert prompt.
    pub fn label(&self) -> String {
        match self {
            Self::ProjectConfiguration => "Project configuration".to_owned(),
            // Cell and view as the reader knows them, not the persisted
            // library/cell/view key.
            Self::CellView(reference) => format!("{} \u{b7} {}", reference.cell, reference.view),
            Self::SimulationPlan => "Test".to_owned(),
            Self::ResultHistory => "Result history".to_owned(),
            Self::ModelCatalog => "Models".to_owned(),
            Self::NetlistSource => "Netlist source".to_owned(),
            Self::StimulusLibrary => "Stimulus Library".to_owned(),
        }
    }

    /// Whether the document keeps itself, written as it changes rather
    /// than by a save: the result history on the desktop, where a run's
    /// results and the plots that view them are written to the project
    /// file as they arrive, as a simulator writes its results beside the
    /// design. It never reads as unsaved work.
    pub const fn keeps_itself(&self) -> bool {
        cfg!(not(target_arch = "wasm32")) && matches!(self, Self::ResultHistory)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentRecord {
    pub id: ProjectDocumentId,
    pub dirty: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DocumentRegistry {
    /// In stable-key order.
    records: Vec<DocumentRecord>,
    /// Each record's place in `records`.
    index: HashMap<ProjectDocumentId, usize>,
    /// How many records are dirty.
    dirty: usize,
    comparison_failed: bool,
    /// How many times a recompare rebuilt the order and index.
    #[cfg(test)]
    reindexed: usize,
}

impl DocumentRegistry {
    pub fn records(&self) -> &[DocumentRecord] {
        &self.records
    }

    pub fn is_dirty(&self, id: &ProjectDocumentId) -> bool {
        self.comparison_failed || self.index.get(id).is_some_and(|&at| self.records[at].dirty)
    }

    /// Whether any document differs from the accepted one.
    pub fn any_dirty(&self) -> bool {
        self.dirty > 0
    }

    /// Whether any document a save writes differs from the accepted one:
    /// any but those that keep themselves
    /// ([`ProjectDocumentId::keeps_itself`]).
    pub fn any_unsaved(&self) -> bool {
        let kept = ProjectDocumentId::ResultHistory;
        let kept_dirty = kept.keeps_itself()
            && !self.comparison_failed
            && self
                .index
                .get(&kept)
                .is_some_and(|&at| self.records[at].dirty);
        self.dirty > usize::from(kept_dirty)
    }

    pub fn comparison_failed(&self) -> bool {
        self.comparison_failed
    }

    /// A failed comparison cannot provide evidence that any document is clean,
    /// including documents created since the previous successful comparison.
    pub fn invalidate(&mut self) {
        self.comparison_failed = true;
        for record in &mut self.records {
            record.dirty = true;
        }
        self.dirty = self.records.len();
    }

    pub fn rebuild_from_fingerprints(
        &mut self,
        current: &DocumentFingerprints,
        accepted: Option<&DocumentFingerprints>,
    ) {
        let empty = HashMap::new();
        self.rebuild(
            &current.documents,
            accepted.map_or(&empty, |fingerprints| &fingerprints.documents),
        );
    }

    /// Every document of `current` and `accepted`, dirty where the two differ.
    pub(crate) fn rebuild(
        &mut self,
        current: &HashMap<ProjectDocumentId, ContentDigest>,
        accepted: &HashMap<ProjectDocumentId, ContentDigest>,
    ) {
        let mut ids = current
            .keys()
            .chain(accepted.keys().filter(|id| !current.contains_key(*id)))
            .cloned()
            .collect::<Vec<_>>();
        ids.sort_by_cached_key(ProjectDocumentId::stable_key);
        self.records = ids
            .into_iter()
            .map(|id| DocumentRecord {
                dirty: current.get(&id) != accepted.get(&id),
                id,
            })
            .collect();
        self.reindex();
        self.comparison_failed = false;
    }

    fn reindex(&mut self) {
        self.index = self
            .records
            .iter()
            .enumerate()
            .map(|(at, record)| (record.id.clone(), at))
            .collect();
        self.dirty = self.records.iter().filter(|record| record.dirty).count();
    }

    /// Compare each of `changed` again: dirty where its working and accepted
    /// digests differ, gone where neither holds it, and added where it is
    /// new. The records that come and go are applied together and the order
    /// and index rebuilt once, so a change that moves every document of a
    /// large library (a rename, a delete, their Undo) costs one pass, not one
    /// pass per document.
    pub(crate) fn recompare(
        &mut self,
        changed: &[ProjectDocumentId],
        current: &HashMap<ProjectDocumentId, ContentDigest>,
        accepted: &HashMap<ProjectDocumentId, ContentDigest>,
    ) {
        let mut gone = std::collections::HashSet::new();
        let mut added = HashMap::new();
        for id in changed {
            let (now, then) = (current.get(id), accepted.get(id));
            let dirty = now != then;
            let present = now.is_some() || then.is_some();
            match (self.index.get(id).copied(), present) {
                (Some(at), true) => {
                    let record = &mut self.records[at];
                    if record.dirty != dirty {
                        record.dirty = dirty;
                        if dirty {
                            self.dirty += 1;
                        } else {
                            self.dirty -= 1;
                        }
                    }
                }
                (Some(_), false) => {
                    gone.insert(id);
                }
                (None, true) => {
                    added.insert(id.clone(), dirty);
                }
                (None, false) => {}
            }
        }
        if gone.is_empty() && added.is_empty() {
            return;
        }
        #[cfg(test)]
        {
            self.reindexed += 1;
        }
        self.records.retain(|record| !gone.contains(&record.id));
        self.records.extend(
            added
                .into_iter()
                .map(|(id, dirty)| DocumentRecord { id, dirty }),
        );
        self.records
            .sort_by_cached_key(|record| record.id.stable_key());
        self.reindex();
    }
}

/// The identity of a whole project from its documents' identities.
pub(crate) fn project_content_digest(
    documents: &HashMap<ProjectDocumentId, ContentDigest>,
) -> ContentDigest {
    // Each key is built once: a comparison that built its own two keys
    // cost a project of 5,000 cells about 50 ms per sort.
    let mut ordered = documents
        .iter()
        .map(|(id, digest)| (id.stable_key(), digest))
        .collect::<Vec<_>>();
    ordered.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    let mut hasher = Sha256::new();
    hasher.update(b"rspice-project-content-digest\0v1\0");
    hasher.update((ordered.len() as u64).to_be_bytes());
    for (key, digest) in ordered {
        hasher.update((key.len() as u64).to_be_bytes());
        hasher.update(key.as_bytes());
        hasher.update(digest.as_bytes());
    }
    ContentDigest::from_bytes(hasher.finalize().into())
}

/// [`project_content_digest`] of the documents a save writes: all but those
/// that keep themselves ([`ProjectDocumentId::keeps_itself`]).
pub(crate) fn saved_content_digest(
    documents: &HashMap<ProjectDocumentId, ContentDigest>,
) -> ContentDigest {
    if !ProjectDocumentId::ResultHistory.keeps_itself() {
        return project_content_digest(documents);
    }
    let saved = documents
        .iter()
        .filter(|(id, _)| !id.keeps_itself())
        .map(|(id, digest)| (id.clone(), *digest))
        .collect();
    project_content_digest(&saved)
}

/// Cached identities of one complete, immutable project snapshot.
#[derive(Debug)]
pub struct DocumentFingerprints {
    documents: HashMap<ProjectDocumentId, ContentDigest>,
    content: ContentDigest,
}

impl DocumentFingerprints {
    pub fn from_documents(documents: HashMap<ProjectDocumentId, ContentDigest>) -> Self {
        let content = project_content_digest(&documents);
        Self { documents, content }
    }

    pub fn content_digest(&self) -> ContentDigest {
        self.content
    }

    /// The identity of what a save writes of the snapshot: every document
    /// but those that keep themselves.
    pub fn saved_content_digest(&self) -> ContentDigest {
        saved_content_digest(&self.documents)
    }

    /// Every document's identity.
    pub(crate) fn documents(&self) -> &HashMap<ProjectDocumentId, ContentDigest> {
        &self.documents
    }

    /// Whether the snapshot holds the document at all.
    pub fn contains(&self, id: &ProjectDocumentId) -> bool {
        self.documents.contains_key(id)
    }

    /// The identity of one document, when the snapshot holds it.
    pub fn get(&self, id: &ProjectDocumentId) -> Option<&ContentDigest> {
        self.documents.get(id)
    }

    /// The documents whose identity differs between `self` and `other`,
    /// including any present in only one, in stable-key order.
    pub fn differing_documents(&self, other: &Self) -> Vec<ProjectDocumentId> {
        differing_documents(&self.documents, &other.documents)
    }
}

/// The documents whose identity differs between two projects, including any
/// present in only one, in stable-key order.
fn differing_documents(
    left: &HashMap<ProjectDocumentId, ContentDigest>,
    right: &HashMap<ProjectDocumentId, ContentDigest>,
) -> Vec<ProjectDocumentId> {
    let mut differing = left
        .iter()
        .filter(|(id, digest)| right.get(*id) != Some(*digest))
        .map(|(id, _)| id.clone())
        .chain(right.keys().filter(|id| !left.contains_key(*id)).cloned())
        .collect::<Vec<_>>();
    differing.sort_by_cached_key(ProjectDocumentId::stable_key);
    differing
}

/// Explicit lifecycle projection of a schematic document. Runtime interaction
/// state (selection, wire preview, clipboard, pan/zoom, caches and undo
/// history) is deliberately impossible to
/// serialize through this type.
#[derive(Serialize)]
pub struct SchematicDocumentContent<'a> {
    schema_version: u16,
    grid_size: i32,
    document_policy: rspice_design::schematic::document_policy::SchematicDocumentPolicy,
    components: &'a [rspice_design::schematic::component::Component],
    wires: &'a [rspice_design::schematic::wire::Wire],
    buses: &'a [rspice_design::schematic::bus::Bus],
    bus_taps: &'a [rspice_design::schematic::bus::BusTap],
    net_labels: &'a [rspice_design::schematic::net_label::NetLabel],
    design_notes: &'a [rspice_design::schematic::design_note::DesignNote],
    documentation_shapes: &'a [rspice_design::schematic::documentation_shape::DocumentationShape],
    junctions: &'a [rspice_design::schematic::net_label::Junction],
    probes: &'a [rspice_design::schematic::probe::SchematicProbe],
    waivers: &'a rspice_design::drc::DrcWaivers,
}

impl<'a> From<&'a SchematicDocument> for SchematicDocumentContent<'a> {
    fn from(schematic: &'a SchematicDocument) -> Self {
        let SchematicDocument {
            components,
            wires,
            buses,
            bus_taps,
            design_notes,
            documentation_shapes,
            probes,
            grid_size,
            document_policy,
            net_labels,
            junctions,
            waivers,
            // Follows from the drawing and is no edit of its own.
            automatic_nets: _,
        } = schematic;
        Self {
            schema_version: 6,
            grid_size: *grid_size,
            document_policy: *document_policy,
            components,
            wires,
            buses,
            bus_taps,
            net_labels,
            design_notes,
            documentation_shapes,
            junctions,
            probes,
            waivers,
        }
    }
}

/// Engineering portion of a library view. View metadata owns document
/// content; browser/file bindings, open state, timestamps, and dirty state do
/// not.
#[derive(PartialEq, Serialize)]
pub struct ViewDocumentContent<'a> {
    schema_version: u16,
    name: &'a str,
    view_type: rspice_design::library::ViewType,
    metadata: &'a HashMap<String, String>,
}

impl<'a> From<&'a rspice_design::library::View> for ViewDocumentContent<'a> {
    fn from(view: &'a rspice_design::library::View) -> Self {
        let rspice_design::library::View {
            name,
            view_type,
            metadata,
            // Where the view is kept, whether it is unsaved and when it was
            // last saved are no part of what it holds.
            file_path: _,
            modified: _,
            saved_at: _,
        } = view;
        Self {
            schema_version: 1,
            name,
            view_type: *view_type,
            metadata,
        }
    }
}

/// Whether two states of one cell hold the same design. A save writes into
/// its views when it ran and where they are kept, which is no edit.
pub fn same_cell_content(
    left: &rspice_design::library::Cell,
    right: &rspice_design::library::Cell,
) -> bool {
    let rspice_design::library::Cell {
        name,
        views,
        description,
        metadata,
    } = left;
    *name == right.name
        && *description == right.description
        && *metadata == right.metadata
        && views.len() == right.views.len()
        && views.iter().all(|(key, view)| {
            let other = right.views.get(key);
            other.is_some_and(|other| {
                ViewDocumentContent::from(view) == ViewDocumentContent::from(other)
            })
        })
}

/// The project descriptor's share of the configuration document. Its path
/// is a persistence binding and its revision a concurrency coordinate:
/// neither is engineering content.
pub(crate) fn project_descriptor_digest(
    project: &crate::ProjectDescriptor,
) -> Result<ContentDigest, String> {
    let mut value = serde_json::to_value(project).map_err(|error| error.to_string())?;
    if let Some(path) = value.pointer_mut("/path") {
        *path = serde_json::Value::Null;
    }
    if let Some(project) = value.as_object_mut() {
        project.remove("revision");
    }
    digest(&value)
}

/// The library catalog's share of the configuration document: libraries
/// and cells. Every view entry, including its existence and metadata, is
/// owned by its cell view's document; otherwise saving the configuration
/// could silently accept an unrelated unsaved view, or reverting it discard
/// one. Folder paths are persistence bindings, and the browser's selection
/// and the catalog revision are presentation and coordination.
pub(crate) fn library_catalog_digest(libraries: &impl Serialize) -> Result<ContentDigest, String> {
    let mut value = serde_json::to_value(libraries).map_err(|error| error.to_string())?;
    if let Some(manager) = value.as_object_mut() {
        for key in [
            "selected_library",
            "selected_cell",
            "selected_view",
            "revision",
        ] {
            manager.remove(key);
        }
    }
    if let Some(libraries) = value
        .pointer_mut("/libraries")
        .and_then(|v| v.as_object_mut())
    {
        for library in libraries.values_mut() {
            if let Some(object) = library.as_object_mut() {
                object.remove("path");
            }
            if let Some(cells) = library.get_mut("cells").and_then(|v| v.as_object_mut()) {
                for cell in cells.values_mut() {
                    if let Some(views) = cell.get_mut("views").and_then(|v| v.as_object_mut()) {
                        views.clear();
                    }
                }
            }
        }
    }
    digest(&value)
}

/// Design management's share of the configuration document: the drawing
/// sheet settings every drawing shares. Each drawing's own sheets are owned
/// by its cell view's document ([`sheets_digest`]), and the catalog's
/// revision is a concurrency coordinate.
pub(crate) fn design_management_digest(
    design_management: &impl Serialize,
) -> Result<ContentDigest, String> {
    let mut value = serde_json::to_value(design_management).map_err(|error| error.to_string())?;
    if let Some(catalog) = value.as_object_mut() {
        catalog.remove("sheet_catalogs");
        catalog.remove("revision");
    }
    digest(&value)
}

/// A drawing's sheets, as its cell view's document holds them: `null` for a
/// drawing with none of its own. Which sheet is in view is where the reader
/// stands, not what the project holds: it is saved with the project, as the
/// library browser's selection is, but moving between sheets leaves the
/// drawing unmodified. How many times the sheets were changed is a
/// concurrency coordinate.
pub(crate) fn sheets_digest(sheets: Option<&impl Serialize>) -> Result<ContentDigest, String> {
    let Some(sheets) = sheets else {
        return digest(&());
    };
    let mut value = serde_json::to_value(sheets).map_err(|error| error.to_string())?;
    if let Some(catalog) = value.as_object_mut() {
        catalog.remove("active_sheet_id");
        catalog.remove("revision");
    }
    digest(&value)
}

/// What the configuration document holds, each share digested on its own, so
/// a change to one leaves the others' digests standing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConfigurationShares {
    pub descriptor: ContentDigest,
    pub catalog: ContentDigest,
    pub configuration_sets: ContentDigest,
    pub design_management: ContentDigest,
    pub design_rules: ContentDigest,
    /// The preferred-value series and the page setups.
    pub settings: ContentDigest,
}

/// The configuration document from its shares.
pub(crate) fn configuration_digest(shares: ConfigurationShares) -> ContentDigest {
    let ConfigurationShares {
        descriptor,
        catalog,
        configuration_sets,
        design_management,
        design_rules,
        settings,
    } = shares;
    composed(
        b"rspice-project-configuration\0v3\0",
        &[
            descriptor,
            catalog,
            configuration_sets,
            design_management,
            design_rules,
            settings,
        ],
    )
}

/// A cell view document from its four shares: the drawing, the view entry,
/// the project source it owns and the drawing's sheets, each digested as the
/// value or `null`. An edit to the drawing leaves the others standing, and an
/// edit to the library leaves the drawing's.
pub(crate) fn cell_view_digest(parts: &[ContentDigest; 4]) -> ContentDigest {
    composed(b"rspice-cell-view-document\0v3\0", parts)
}

fn composed(tag: &[u8], parts: &[ContentDigest]) -> ContentDigest {
    let mut hasher = Sha256::new();
    hasher.update(tag);
    hasher.update((parts.len() as u64).to_be_bytes());
    for part in parts {
        hasher.update(part.as_bytes());
    }
    ContentDigest::from_bytes(hasher.finalize().into())
}

pub fn reference_from_key(key: &str) -> Option<CellViewRef> {
    let mut segments = key.split('/');
    let reference = CellViewRef::new(segments.next()?, segments.next()?, segments.next()?);
    segments.next().is_none().then_some(reference)
}

thread_local! {
    /// The buffer the last digest on this thread encoded into, kept so a
    /// drawing of thousands of parts is not grown from nothing every time.
    static ENCODING: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The identity of `value`'s canonical JSON encoding: its keys in byte
/// order, no whitespace, numbers and strings as `serde_json` writes them.
pub fn digest(value: &impl Serialize) -> Result<ContentDigest, String> {
    let mut canonical = ENCODING.with(|buffer| std::mem::take(&mut *buffer.borrow_mut()));
    canonical.clear();
    let written = canonical::write(value, &mut canonical).map_err(|error| error.to_string());
    let digest = written.map(|()| {
        let mut hasher = Sha256::new();
        hasher.update(b"rspice-canonical-json-digest\0v1\0");
        hasher.update((canonical.len() as u64).to_be_bytes());
        hasher.update(&canonical);
        ContentDigest::from_bytes(hasher.finalize().into())
    });
    ENCODING.with(|buffer| *buffer.borrow_mut() = canonical);
    digest
}

fn write_canonical_json(value: &serde_json::Value, out: &mut Vec<u8>) -> Result<(), String> {
    match value {
        serde_json::Value::Null => out.extend_from_slice(b"null"),
        serde_json::Value::Bool(value) => {
            out.extend_from_slice(if *value { b"true" } else { b"false" })
        }
        serde_json::Value::Number(number) => out.extend_from_slice(number.to_string().as_bytes()),
        serde_json::Value::String(string) => {
            serde_json::to_writer(&mut *out, string).map_err(|error| error.to_string())?;
        }
        serde_json::Value::Array(values) => {
            out.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    out.push(b',');
                }
                write_canonical_json(value, out)?;
            }
            out.push(b']');
        }
        serde_json::Value::Object(values) => {
            out.push(b'{');
            let mut entries = values.iter().collect::<Vec<_>>();
            entries.sort_unstable_by_key(|(key, _)| *key);
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index != 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, key).map_err(|error| error.to_string())?;
                out.push(b':');
                write_canonical_json(value, out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(name: &str) -> ProjectDocumentId {
        ProjectDocumentId::CellView(CellViewRef::new("lib", name, "schematic"))
    }

    /// A rename of a large library takes every cell away and adds every
    /// renamed one: the registry comes out as a whole rebuild would make it,
    /// in one pass rather than one per document (10,001 moved documents
    /// reindexed one at a time froze a release build for 5.5-8.3 s).
    #[test]
    fn recomparing_a_library_rename_rebuilds_the_index_once_and_matches_a_rebuild() {
        let before = (0..5_000)
            .map(|n| (cell(&format!("old{n:05}")), digest(&n).unwrap()))
            .chain([(
                ProjectDocumentId::ProjectConfiguration,
                digest(&"cfg").unwrap(),
            )])
            .collect::<HashMap<_, _>>();
        let mut registry = DocumentRegistry::default();
        registry.rebuild(&before, &before);
        assert!(!registry.any_dirty());

        let mut after = (0..5_000)
            .map(|n| (cell(&format!("new{n:05}")), digest(&n).unwrap()))
            .collect::<HashMap<_, _>>();
        after.insert(
            ProjectDocumentId::ProjectConfiguration,
            digest(&"cfg2").unwrap(),
        );
        let changed = before
            .keys()
            .chain(after.keys())
            .cloned()
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        registry.recompare(&changed, &after, &before);

        let mut rebuilt = DocumentRegistry::default();
        rebuilt.rebuild(&after, &before);
        assert_eq!(registry.records(), rebuilt.records());
        assert_eq!(registry.dirty, rebuilt.dirty);
        assert_eq!(registry.reindexed, 1, "one rebuild of the order and index");
        assert!(
            registry.is_dirty(&cell("old00042")),
            "a cell gone since the save"
        );
        assert!(
            registry.is_dirty(&cell("new00042")),
            "a cell new since the save"
        );

        // Undo: the old names come back, and nothing differs from the save.
        registry.recompare(&changed, &before, &before);
        assert!(!registry.any_dirty());
        assert_eq!(registry.records().len(), before.len());
        assert_eq!(registry.reindexed, 2);
        registry.recompare(&[ProjectDocumentId::ProjectConfiguration], &before, &before);
        assert_eq!(registry.reindexed, 2, "a flag change needs no reindex");
    }

    #[test]
    fn canonical_digest_is_independent_of_map_insertion_order() {
        let mut first = HashMap::new();
        first.insert("alpha", 1_u32);
        first.insert("beta", 2_u32);
        let mut second = HashMap::new();
        second.insert("beta", 2_u32);
        second.insert("alpha", 1_u32);

        assert_eq!(digest(&first).unwrap(), digest(&second).unwrap());
    }

    /// The encoding written straight from a value is byte for byte the one
    /// its JSON value tree writes, so no saved file's digest moves.
    #[test]
    fn canonical_encoding_matches_the_json_value_tree() {
        use serde::ser::{SerializeMap as _, Serializer};
        use std::collections::BTreeMap;

        #[derive(Serialize)]
        struct Unit;
        #[derive(Serialize)]
        struct Wrapped(u8);
        #[derive(Serialize)]
        struct Pair(i32, &'static str);
        #[derive(Serialize)]
        enum Shape {
            Point,
            Circle(f64),
            Line(i64, i64),
            Box { width: f32, height: f32 },
        }
        #[derive(Serialize)]
        struct Inner {
            zeta: Option<u32>,
            alpha: Vec<Shape>,
        }
        #[derive(Serialize)]
        struct Outer {
            name: String,
            #[serde(flatten)]
            inner: Inner,
            by_number: BTreeMap<i64, char>,
            by_flag: BTreeMap<bool, Unit>,
            wrapped: Wrapped,
            pair: Pair,
            wide: (i128, u128),
            nothing: (),
            floats: Vec<f64>,
            narrow: f32,
        }
        struct Bytes;
        impl Serialize for Bytes {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_bytes(&[0, 7, 255])
            }
        }
        /// A map that names one key twice and keys others by floats.
        struct Repeated;
        impl Serialize for Repeated {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("b", &1)?;
                map.serialize_entry("a", &2)?;
                map.serialize_entry("b", &3)?;
                map.serialize_entry(&1.5_f64, &4)?;
                map.serialize_entry(&0.1_f32, &5)?;
                map.end()
            }
        }

        let outer = Outer {
            name: "quote \" slash \\ line\n tab\t bell\u{7} \u{e9} \u{1f600}".to_owned(),
            inner: Inner {
                zeta: None,
                alpha: vec![
                    Shape::Point,
                    Shape::Circle(0.1),
                    Shape::Line(-3, i64::MAX),
                    Shape::Box {
                        width: 0.1,
                        height: 2.0,
                    },
                ],
            },
            by_number: BTreeMap::from([(-1, 'x'), (10, '"'), (2, '\u{0}')]),
            by_flag: BTreeMap::from([(true, Unit), (false, Unit)]),
            wrapped: Wrapped(9),
            pair: Pair(-7, ""),
            wide: (i128::from(i64::MIN), u128::from(u64::MAX)),
            nothing: (),
            floats: vec![
                1.0,
                -0.0,
                1e300,
                1e-7,
                123456789.125,
                f64::NAN,
                f64::INFINITY,
            ],
            narrow: 16_777_217.0,
        };
        let oracle = |value: &dyn erased::Value| {
            let tree = value.tree()?;
            let mut bytes = Vec::new();
            write_canonical_json(&tree, &mut bytes)?;
            Ok::<_, String>(bytes)
        };
        let streamed = |value: &dyn erased::Value| value.stream();
        let values: [&dyn erased::Value; 6] = [
            &outer,
            &Bytes,
            &Repeated,
            &Shape::Point,
            &vec![BTreeMap::<String, u8>::new()],
            &Some(Wrapped(1)),
        ];
        for value in values {
            let expected = oracle(value).unwrap();
            assert_eq!(
                String::from_utf8(streamed(value).unwrap()).unwrap(),
                String::from_utf8(expected).unwrap(),
            );
        }

        // What JSON cannot hold, neither can encode.
        let failing: [&dyn erased::Value; 3] = [
            &BTreeMap::from([(vec![1_u8], 1_u8)]),
            &(u128::from(u64::MAX) + 1),
            &BTreeMap::from([(Some(1_u8), 1_u8)]),
        ];
        for value in failing {
            assert!(oracle(value).is_err());
            assert!(streamed(value).is_err());
        }
    }

    mod erased {
        use serde::Serialize;

        pub(super) trait Value {
            fn tree(&self) -> Result<serde_json::Value, String>;
            fn stream(&self) -> Result<Vec<u8>, String>;
        }

        impl<T: Serialize> Value for T {
            fn tree(&self) -> Result<serde_json::Value, String> {
                serde_json::to_value(self).map_err(|error| error.to_string())
            }

            fn stream(&self) -> Result<Vec<u8>, String> {
                let mut bytes = Vec::new();
                super::super::canonical::write(self, &mut bytes)
                    .map_err(|error| error.to_string())?;
                Ok(bytes)
            }
        }
    }
}
