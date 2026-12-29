//! One memoized projection of the design that runs, checks, and exports read.
//!
//! Preparing a run, validating before save, exporting a deck, and painting the
//! configuration page all need the same value: every schematic buffer
//! materialized through design management, overlaid with the live editor
//! buffer, paired with the frozen execution plan of the active configuration.
//! Building it per caller re-resolved the whole hierarchy and re-materialized
//! every cell view, several times per frame.
//!
//! The memo is keyed on content rather than on version counters, because no
//! counter in this crate covers every mutation the projection reads. Editing
//! sessions apply property changes live and commit one undo entry when the
//! session ends, so `content_version` moves after the edit is already
//! visible; and `topology_version` deliberately ignores property edits. A
//! counter-keyed memo therefore
//! serves a stale design, which is the one failure this value must not have.
//!
//! So each cell view and each authority is digested, and the digests key both
//! the projection and the per-cell-view materialization. A digest is taken
//! once per [stamp](crate::stamped): every schematic document and every
//! authority is stamped, and a stamp moves on every mutable access, through
//! whichever method or `&mut` borrow made it — which is the coverage no
//! counter had. A call in which nothing was edited therefore digests nothing,
//! one edit digests exactly one cell view, and a project whose authorities
//! cannot be serialized bypasses the cache instead of risking a stale answer.

use std::any::Any;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use sha2::Digest as _;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::configuration_set::ConfigurationSetCatalog;
use crate::hierarchy::{
    ConfigurationExecutionPlan, HierarchyContext, HierarchyDocuments, HierarchyResolution,
    HierarchySchematic, HierarchySourceFiles, ResolvedHierarchyBinding, resolve_hierarchy,
};
use crate::library::LibraryCatalog;
use crate::project_sources::ProjectSourceRegistry;
use crate::schematic::{document::SchematicDocument, owned::Schematic};
use crate::stamped::Stamped;
use rspice_design_model::{
    cell_view::CellViewRef,
    design_management::{DesignManagementCatalog, DesignManagementError},
};
use rspice_vocabulary::product::{ContentDigest, ObjectRevision, ProjectId};

/// The live design and source metadata needed to freeze one schematic.
#[derive(Clone, Copy)]
pub struct SchematicSource<'a> {
    pub schematic: &'a Schematic,
    pub current_file: Option<&'a Path>,
    pub read_only: bool,
    pub modified: bool,
}

impl AsRef<SchematicDocument> for SchematicSource<'_> {
    fn as_ref(&self) -> &SchematicDocument {
        self.schematic.document()
    }
}

impl ProjectionSource for SchematicSource<'_> {
    fn projection_source(&self) -> SchematicSource<'_> {
        *self
    }
}

/// Borrow the metadata associated with each stored design without owning editor state.
pub trait ProjectionSources {
    fn schematic_source<'a>(&'a self, key: &str, schematic: &'a Schematic) -> SchematicSource<'a>;
}

/// Borrow design authority without retaining editor interaction or history.
pub trait ProjectionSource: AsRef<SchematicDocument> {
    fn projection_source(&self) -> SchematicSource<'_>;

    fn materialize(
        &self,
        design_management: &DesignManagementCatalog,
        cell_view_key: &str,
    ) -> Result<ProjectedSchematic, DesignManagementError> {
        let source = self.projection_source();
        let (mut document, repaired) = source
            .schematic
            .materialize_design_management_schematic(design_management, cell_view_key)?;
        // A part left out of simulation reaches no run, check or netlist
        // view, and neither do its connections; the nets it touched stay.
        let left_out = document.drop_parts_excluded_from_simulation();
        Ok(ProjectedSchematic {
            document: Arc::new(document),
            left_out: Arc::new(left_out),
            content_digest: Arc::default(),
            modified: source.modified,
            current_file: source.current_file.map(Path::to_path_buf),
            topology_version: source
                .schematic
                .topology_version()
                .wrapping_add(repaired.topology_changes),
        })
    }
}

/// Immutable execution content, shared by cached projections until its source changes.
#[derive(Debug, Clone)]
pub struct ProjectedSchematic {
    document: Arc<SchematicDocument>,
    /// The parts the author left out of simulation, which `document` no
    /// longer holds: what an output naming one is told about.
    left_out: Arc<Vec<crate::schematic::component::Component>>,
    /// The document's digest, taken on first demand and shared by every
    /// clone of this materialization, so a projection rebuilt around an
    /// unchanged cell view does not digest it again.
    content_digest: Arc<OnceLock<Option<ContentDigest>>>,
    modified: bool,
    current_file: Option<PathBuf>,
    topology_version: u64,
}

impl ProjectedSchematic {
    pub fn document(&self) -> &SchematicDocument {
        &self.document
    }

    /// The parts the author left out of simulation, which
    /// [`Self::document`] no longer holds.
    pub fn parts_left_out_of_simulation(&self) -> &[crate::schematic::component::Component] {
        &self.left_out
    }

    /// The design-content digest of the document as projected — the drawing
    /// a check reads, after design management placed its pages — or `None`
    /// where it cannot be digested.
    ///
    /// Design content is the drawing and its policy, not the waivers stored
    /// beside it or the probes. A waiver changes whether a finding counts,
    /// not what was found, so recording one leaves a check's findings
    /// current.
    pub fn content_digest(&self) -> Option<ContentDigest> {
        *self.content_digest.get_or_init(|| {
            #[cfg(any(test, feature = "schematic-test-fixtures"))]
            PROJECTED_DIGESTS.with(|count| count.set(count.get().wrapping_add(1)));
            DesignContent::of(&self.document).digest()
        })
    }

    pub fn current_file(&self) -> Option<&Path> {
        self.current_file.as_deref()
    }

    pub const fn topology_version(&self) -> u64 {
        self.topology_version
    }
}

/// What a check reads of a drawing, borrowed from it so that digesting it
/// copies nothing: the drawing and its policy, in the order the document
/// holds them. Which wire end follows which terminal as parts are moved is
/// left out: the editor derives it from the rest, anew as it opens a
/// drawing, and nothing else reads it.
#[derive(serde::Serialize)]
struct DesignContent<'a> {
    grid_size: i32,
    document_policy: crate::schematic::document_policy::SchematicDocumentPolicy,
    components: &'a [crate::schematic::component::Component],
    wires: &'a [crate::schematic::wire::Wire],
    buses: &'a [crate::schematic::bus::Bus],
    bus_taps: &'a [crate::schematic::bus::BusTap],
    junctions: &'a [crate::schematic::net_label::Junction],
    net_labels: &'a [crate::schematic::net_label::NetLabel],
    design_notes: &'a [crate::schematic::design_note::DesignNote],
    documentation_shapes: &'a [crate::schematic::documentation_shape::DocumentationShape],
}

impl<'a> DesignContent<'a> {
    fn of(document: &'a SchematicDocument) -> Self {
        Self {
            grid_size: document.grid_size,
            document_policy: document.document_policy,
            components: &document.components,
            wires: &document.wires,
            buses: &document.buses,
            bus_taps: &document.bus_taps,
            junctions: &document.junctions,
            net_labels: &document.net_labels,
            design_notes: &document.design_notes,
            documentation_shapes: &document.documentation_shapes,
        }
    }

    fn digest(&self) -> Option<ContentDigest> {
        let bytes = serde_json::to_vec(self).ok()?;
        Some(ContentDigest::from_bytes(
            sha2::Sha256::digest(&bytes).into(),
        ))
    }
}

impl AsRef<SchematicDocument> for ProjectedSchematic {
    fn as_ref(&self) -> &SchematicDocument {
        self.document()
    }
}

/// Derived design data; cloning shares immutable content, never live edits.
#[derive(Debug, Clone, Default)]
pub struct DesignProjectionCache {
    /// The design last projected, once for each root it was read from.
    projections: RefCell<Vec<Arc<DesignProjection>>>,
    materialized: RefCell<HashMap<String, (BufferMemoKey, ProjectedSchematic)>>,
    /// The last measurement of every input, reused whole while no stamp it
    /// was taken at has moved.
    inputs: RefCell<Option<Arc<DesignInputs>>>,
    /// The authorities' digest, by the stamps it was taken at.
    authority: RefCell<Option<([u64; 2], ContentDigest)>>,
    /// Each cell view's digest, by the stamp it was taken at.
    cell_views: RefCell<HashMap<String, (CellViewStamp, ContentDigest)>>,
}

impl DesignProjectionCache {
    pub fn invalidate(&mut self) {
        self.projections.get_mut().clear();
    }

    #[cfg(any(test, feature = "schematic-test-fixtures"))]
    pub fn clear(&self) {
        self.projections.borrow_mut().clear();
        self.materialized.borrow_mut().clear();
        self.inputs.borrow_mut().take();
        self.authority.borrow_mut().take();
        self.cell_views.borrow_mut().clear();
    }
}

/// Borrowed authorities required to materialize and resolve a design.
pub struct ProjectionContext<'a, M, F> {
    pub schematic_buffers: &'a HashMap<String, Schematic>,
    pub sources: M,
    pub configuration_sets: &'a Stamped<ConfigurationSetCatalog>,
    pub design_management: &'a Stamped<DesignManagementCatalog>,
    pub project_id: ProjectId,
    pub project_revision: ObjectRevision,
    pub project_sources: &'a ProjectSourceRegistry,
    pub root: CellViewRef,
    pub source_files: &'a F,
    pub cache: &'a DesignProjectionCache,
}

struct ProjectedDocuments<'a>(&'a HashMap<String, ProjectedSchematic>);

impl HierarchyDocuments for ProjectedDocuments<'_> {
    fn find_schematic(&self, reference: &CellViewRef) -> Option<HierarchySchematic<'_>> {
        self.0
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&reference.key()))
            .map(|(_, schematic)| HierarchySchematic {
                document: schematic.document(),
                modified: schematic.modified,
            })
    }
}

/// Frozen live-buffer projection paired with its configuration plan. Holding
/// both in one value prevents a caller from resolving one hierarchy and
/// accidentally netlisting a different editor buffer.
///
/// The value is immutable once built. Callers share it through an [`Arc`], so
/// a projection that is still current costs a reference count rather than a
/// hierarchy walk.
pub struct DesignProjection {
    root: CellViewRef,
    schematic_buffers: HashMap<String, ProjectedSchematic>,
    plan: ConfigurationExecutionPlan,
    resolution: HierarchyResolution,
    /// Inputs this projection was built from, or `None` when they could not be
    /// digested. A keyless projection is never cached.
    key: Option<DesignProjectionKey>,
    /// One cell view's net summary, keyed by folded cell-view key.
    ///
    /// The slot is type-erased because the net summary belongs to the
    /// generator that extracts it, which sits above this module: naming that
    /// type here would point the design model back up the architecture. A
    /// `Mutex` rather than a `RefCell` keeps a frozen projection `Send +
    /// Sync`, so handing one to a worker never forces a rebuild.
    nets: Mutex<HashMap<String, Arc<dyn Any + Send + Sync>>>,
    /// Every occurrence path of each master asked about, keyed by folded
    /// cell-view key.
    occurrences: Mutex<HashMap<String, Arc<[String]>>>,
    /// The digest of what the design holds, taken on first demand.
    content: OnceLock<Option<ContentDigest>>,
    /// The Verilog-A sources the design runs, gathered on first demand.
    veriloga_sources: OnceLock<Arc<[ReadVerilogASource]>>,
}

/// A Verilog-A source of the project that a design runs, as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadVerilogASource {
    pub id: crate::project_sources::ProjectSourceId,
    /// The module the design runs of it.
    pub module: String,
    /// The digest of its text and of every file it includes.
    pub digest: ContentDigest,
}

/// The projection under the name the execution paths have always used for it.
pub type ConfigurationExecutionProjection = Arc<DesignProjection>;

/// Written by hand because the memo slot holds `dyn Any`, which has no
/// `Debug`. Its size is reported instead of its contents.
impl std::fmt::Debug for DesignProjection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DesignProjection")
            .field("root", &self.root)
            .field("schematic_buffers", &self.schematic_buffers)
            .field("plan", &self.plan)
            .field("resolution", &self.resolution)
            .field("key", &self.key)
            .field(
                "memoized_nets",
                &self
                    .nets
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len(),
            )
            .finish()
    }
}

impl DesignProjection {
    pub const fn root(&self) -> &CellViewRef {
        &self.root
    }

    /// The identity of the design as projected, for what is derived from it
    /// in memory: equal ones, the same design. It counts where each drawing
    /// stands in this session's history, so it says nothing in another
    /// session or after an undo; what a run keeps is
    /// [`Self::content_digest`]. `None` where the design could not be
    /// digested.
    pub fn design_digest(&self) -> Option<ContentDigest> {
        self.key.as_ref().map(|key| key.design_epoch)
    }

    /// The digest of what the design holds: every drawing its hierarchy
    /// reaches, and the view each of its cells runs with what the library
    /// gives that view. A drawing the design does not reach, the files the
    /// drawings were read from and their place in this session's history are
    /// no part of it, so an edit taken back, or a project saved and opened
    /// again, comes to the same digest. The Verilog-A it runs is read apart,
    /// by [`Self::veriloga_sources`]. Each drawing is digested once until it
    /// changes. `None` where one could not be digested.
    pub fn content_digest(&self) -> Option<ContentDigest> {
        *self.content.get_or_init(|| self.digest_content())
    }

    fn digest_content(&self) -> Option<ContentDigest> {
        let mut hasher = sha2::Sha256::new();
        hasher.update(b"rspice.design-content/v1");
        let mut reached = std::collections::BTreeSet::new();
        for context in self.plan.contexts() {
            let reference = context.resolved_reference().key().to_ascii_lowercase();
            // What a Verilog-A source gives its cell names the source by its
            // digest, which is read apart.
            let cell = context
                .materialized_binding()
                .filter(|_| context.project_veriloga().is_none())
                .cloned()
                .map(|mut cell| {
                    cell.source_path = None;
                    cell
                });
            hash_serialized(
                &mut hasher,
                &(
                    context.instance_path().to_string(),
                    &reference,
                    context.resolved_view_type().display_name(),
                    context.stop_boundary(),
                    cell,
                ),
            )?;
            reached.insert(reference);
        }
        let mut drawings = self
            .schematic_buffers
            .iter()
            .map(|(key, drawing)| (key.to_ascii_lowercase(), drawing))
            .filter(|(key, _)| reached.contains(key))
            .collect::<Vec<_>>();
        drawings.sort_by(|(left, _), (right, _)| left.cmp(right));
        for (key, drawing) in drawings {
            hasher.update((key.len() as u64).to_le_bytes());
            hasher.update(key.as_bytes());
            hasher.update(drawing.content_digest()?.as_bytes());
        }
        Some(ContentDigest::from_bytes(hasher.finalize().into()))
    }

    /// Each Verilog-A source of the project the design runs, once, in the
    /// order the design first reaches them.
    pub fn veriloga_sources(&self) -> &Arc<[ReadVerilogASource]> {
        self.veriloga_sources.get_or_init(|| {
            let mut sources = Vec::<ReadVerilogASource>::new();
            for source in self
                .plan
                .contexts()
                .filter_map(|context| context.project_veriloga())
            {
                if sources
                    .iter()
                    .all(|read| read.id != source.source_bundle_id())
                {
                    sources.push(ReadVerilogASource {
                        id: source.source_bundle_id(),
                        module: source.selected_module().to_owned(),
                        digest: source.source_closure_digest(),
                    });
                }
            }
            sources.into()
        })
    }

    pub fn root_schematic(&self) -> Option<&ProjectedSchematic> {
        self.schematic_buffers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&self.root.key()))
            .map(|(_, schematic)| schematic)
    }

    pub const fn schematic_buffers(&self) -> &HashMap<String, ProjectedSchematic> {
        &self.schematic_buffers
    }

    /// The execution plan this projection was resolved into.
    ///
    /// Every projection carries one, configured or not: a configuration decides
    /// which view each occurrence binds to, never whether the hierarchy has an
    /// execution authority at all. So a caller holding a projection holds a
    /// plan, and no surface has to state what it would show without one.
    pub const fn plan(&self) -> &ConfigurationExecutionPlan {
        &self.plan
    }

    /// Every occurrence `master` is instantiated at, in path order: the
    /// instance path of each binding the plan resolves to it. Derived on
    /// first demand and retained for the life of the projection, so a
    /// surface that states it every frame walks the bindings once per
    /// design change.
    pub fn occurrences_of(&self, master: &CellViewRef) -> Arc<[String]> {
        let folded = master.key().to_ascii_lowercase();
        let memo = || {
            self.occurrences
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if let Some(paths) = memo().get(&folded) {
            return Arc::clone(paths);
        }
        let paths: Arc<[String]> = self
            .plan
            .bindings()
            .filter(|binding| {
                binding
                    .resolved_reference()
                    .key()
                    .eq_ignore_ascii_case(&folded)
            })
            .map(|binding| binding.instance_path().to_string())
            .collect();
        memo().insert(folded, Arc::clone(&paths));
        paths
    }

    /// Diagnostics from the same materialized hierarchy that owns the plan.
    /// Inspection retains unresolved bindings so a UI can explain why this
    /// circuit cannot execute without resolving a different authored design.
    pub const fn hierarchy_resolution(&self) -> &HierarchyResolution {
        &self.resolution
    }

    /// Admit an inspected projection through the existing execution contract.
    /// Unconfigured missing instances retain their generator diagnostics;
    /// configured circuits require their complete hierarchy to resolve.
    pub fn into_execution(self: Arc<Self>) -> Result<Arc<Self>, ConfigurationExecutionPlanError> {
        if self.plan.configuration_id().is_some() && !self.resolution.is_valid() {
            let diagnostics = self
                .resolution
                .bindings
                .iter()
                .filter(|binding| !binding.status.is_resolved())
                .map(ResolvedHierarchyBinding::why_unresolved)
                .collect();
            return Err(ConfigurationExecutionPlanError::Unresolved(diagnostics));
        }
        Ok(self)
    }

    /// One cell view's net summary, extracted on first demand and retained
    /// for the life of the projection.
    ///
    /// The caller owns the type and the extraction; the projection owns only
    /// the slot, so the design model never names a generator type. The
    /// extractor lives beside the generator, as
    /// `simulation::netlist_gen::projection_nets`.
    pub fn memo_nets(
        &self,
        cell_view_key: &str,
        build: impl FnOnce() -> Arc<dyn Any + Send + Sync>,
    ) -> Arc<dyn Any + Send + Sync> {
        let folded = cell_view_key.to_ascii_lowercase();
        {
            let memo = self.nets.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(nets) = memo.get(&folded) {
                return Arc::clone(nets);
            }
        }
        let nets = build();
        // A build told to stop may have ended early; what it made is handed
        // back to the work that stopped, never kept.
        if !crate::interrupt::interrupted() {
            self.nets
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(folded, Arc::clone(&nets));
        }
        nets
    }
}

/// Every input a [`DesignProjection`] is derived from, in the cheapest exact
/// form each one has. Two projections built from equal keys are equal values.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DesignProjectionKey {
    root: CellViewRef,
    active_key: String,
    /// Digest over the project authorities and the content of every cell
    /// view, with the live editor buffer already overlaid.
    design_epoch: ContentDigest,
    library_revision: u64,
    project_revision: ObjectRevision,
    // Resolution binds source closures. A header or table edit can change
    // those bindings without changing any schematic or library interface.
    project_sources_stamp: u64,
}

impl DesignProjectionKey {
    /// Whether `other` is of the same design, whatever root it is read from.
    fn same_design(&self, other: &Self) -> bool {
        self.design_epoch == other.design_epoch
            && self.active_key == other.active_key
            && self.library_revision == other.library_revision
            && self.project_revision == other.project_revision
            && self.project_sources_stamp == other.project_sources_stamp
    }
}

/// The digested inputs, retained across one call so the projection key and
/// every per-cell-view memo key are read from the same measurement, and
/// across calls for as long as every stamp it was taken at stands.
#[derive(Debug)]
struct DesignInputs {
    /// The stamps of the configuration and design-management authorities,
    /// in that order.
    authority: [u64; 2],
    /// Digest over the configuration and design-management authorities.
    authority_epoch: ContentDigest,
    /// Content digest per cell view, keyed exactly as the projection keys its
    /// buffers and ordered so the fold over them is deterministic.
    cell_views: BTreeMap<String, ContentDigest>,
    /// What each cell view's digest was taken at, under the same keys.
    stamps: HashMap<String, CellViewStamp>,
    /// Buffer spelling the live editor overlay occupies.
    active_key: String,
    /// The fold of the authorities and every cell view.
    design_epoch: ContentDigest,
}

impl DesignInputs {
    fn fold(
        authority_epoch: ContentDigest,
        cell_views: &BTreeMap<String, ContentDigest>,
    ) -> ContentDigest {
        let mut hasher = sha2::Sha256::new();
        hasher.update(authority_epoch.as_bytes());
        for (cell_view_key, digest) in cell_views {
            hasher.update((cell_view_key.len() as u64).to_le_bytes());
            hasher.update(cell_view_key.as_bytes());
            hasher.update(digest.as_bytes());
        }
        ContentDigest::from_bytes(hasher.finalize().into())
    }

    /// Whether this measurement still describes the design: the same
    /// authorities, the same overlay, and the same cell views at the same
    /// stamps, origins and read-only markers.
    fn stands<'s>(
        &self,
        authority: [u64; 2],
        active_key: &str,
        mut sources: impl ExactSizeIterator<Item = (&'s str, SchematicSource<'s>)>,
    ) -> bool {
        self.authority == authority
            && self.active_key == active_key
            && sources.len() == self.stamps.len()
            && sources.all(|(key, source)| {
                self.stamps
                    .get(key)
                    .is_some_and(|stamp| stamp.matches(&source))
            })
    }

    fn memo_key(&self, cell_view_key: &str) -> Option<BufferMemoKey> {
        Some(BufferMemoKey {
            source_epoch: *self.cell_views.get(cell_view_key)?,
            authority_epoch: self.authority_epoch,
        })
    }
}

/// What one cell view's digest was taken at: the document's stamp and the
/// two runtime fields the digest covers beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CellViewStamp {
    stamp: u64,
    current_file: Option<PathBuf>,
    read_only: bool,
}

impl CellViewStamp {
    fn of(source: &SchematicSource<'_>) -> Self {
        Self {
            stamp: source.schematic.content_stamp(),
            current_file: source.current_file.map(Path::to_path_buf),
            read_only: source.read_only,
        }
    }

    fn matches(&self, source: &SchematicSource<'_>) -> bool {
        self.stamp == source.schematic.content_stamp()
            && self.current_file.as_deref() == source.current_file
            && self.read_only == source.read_only
    }
}

/// Identity of one materialized cell view: the source document it was
/// projected from, and the design-management authority that projected it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BufferMemoKey {
    source_epoch: ContentDigest,
    authority_epoch: ContentDigest,
}

/// Serialize `value` into `hasher` without an intermediate buffer. `None`
/// means the value could not be serialized, which every caller reads as
/// "this projection cannot be memoized".
fn hash_serialized<T: serde::Serialize>(hasher: &mut sha2::Sha256, value: &T) -> Option<()> {
    struct Sink<'a>(&'a mut sha2::Sha256);

    impl std::io::Write for Sink<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    serde_json::to_writer(Sink(hasher), value).ok()
}

/// Digest one cell view's document.
///
/// The persisted content is the projection's input, plus the two runtime
/// fields the materialized clone carries into execution: the document's
/// native origin, which relative `.include` paths resolve against, and its
/// read-only marker.
/// What one cell view's source is known by in a projection key: where its
/// drawing stands in its history, when the history named it, else the digest
/// of its content. Equal names are equal drawings, so a drawing an edit or an
/// undo moved is keyed without being digested; content the history cannot
/// name is digested.
fn cell_view_identity(source: &SchematicSource<'_>) -> Option<ContentDigest> {
    let Some(state) = source.schematic.history_state() else {
        return cell_view_digest(source);
    };
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"rspice.projection.history-position");
    hasher.update(state.to_le_bytes());
    hasher.update([0xff]);
    hash_serialized(&mut hasher, &source.current_file)?;
    hasher.update([u8::from(source.read_only)]);
    Some(ContentDigest::from_bytes(hasher.finalize().into()))
}

fn cell_view_digest(schematic: &impl ProjectionSource) -> Option<ContentDigest> {
    #[cfg(any(test, feature = "schematic-test-fixtures"))]
    CELL_VIEW_DIGESTS.with(|count| count.set(count.get().wrapping_add(1)));
    let source = schematic.projection_source();
    let mut hasher = sha2::Sha256::new();
    hash_serialized(&mut hasher, source.schematic.document())?;
    hasher.update([0xff]);
    hash_serialized(&mut hasher, &source.current_file)?;
    hasher.update([u8::from(source.read_only)]);
    Some(ContentDigest::from_bytes(hasher.finalize().into()))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigurationExecutionPlanError {
    /// Why each cell the design places and cannot run does not resolve, one
    /// sentence each.
    #[error("{}", .0.join("; "))]
    Unresolved(Vec<String>),
    #[error("The project has no schematic of {0}")]
    MissingRoot(String),
    /// A drawing's sheets do not make one circuit, in words that name the
    /// part whose connection is broken where there is one.
    #[error("{0}")]
    DesignManagement(String),
    /// The simulation plan names a configuration that cannot be run, in
    /// words that say which and what to do.
    #[error("{0}")]
    PlanConfiguration(String),
    /// The hierarchy places a cell of a library the project could not read:
    /// the library is what is missing, in words that say which and where it
    /// is repaired.
    #[error("{0}")]
    LibraryUnavailable(String),
}

impl ConfigurationExecutionPlanError {
    /// Each thing to mend, in a sentence of its own.
    #[must_use]
    pub fn causes(&self) -> Vec<String> {
        match self {
            Self::Unresolved(causes) => causes.clone(),
            error => vec![error.to_string()],
        }
    }
}

// Count of cell-view materializations performed since the last reset, so a
// test can assert that one edit re-materializes one cell view.
#[cfg(any(test, feature = "schematic-test-fixtures"))]
thread_local! {
    static MATERIALIZATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "schematic-test-fixtures"))]
pub fn reset_materialization_count() {
    MATERIALIZATIONS.with(|count| count.set(0));
}

#[cfg(any(test, feature = "schematic-test-fixtures"))]
pub fn materialization_count() -> u64 {
    MATERIALIZATIONS.with(std::cell::Cell::get)
}

// Counts of the documents digested since the last reset — the source
// documents a projection is keyed on, and the projected documents a check's
// evidence is keyed on — so a test can assert that a call with nothing edited
// digests none, and that one edit digests one.
#[cfg(any(test, feature = "schematic-test-fixtures"))]
thread_local! {
    static CELL_VIEW_DIGESTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PROJECTED_DIGESTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The source and projected documents digested on this thread since the
/// last reset.
#[cfg(any(test, feature = "schematic-test-fixtures"))]
pub fn document_digest_counts() -> (u64, u64) {
    (
        CELL_VIEW_DIGESTS.with(std::cell::Cell::get),
        PROJECTED_DIGESTS.with(std::cell::Cell::get),
    )
}

#[cfg(any(test, feature = "schematic-test-fixtures"))]
pub fn reset_document_digest_counts() {
    CELL_VIEW_DIGESTS.with(|count| count.set(0));
    PROJECTED_DIGESTS.with(|count| count.set(0));
}

impl<M: ProjectionSources, F: HierarchySourceFiles> ProjectionContext<'_, M, F> {
    /// Inspect the materialized circuit even when its configured hierarchy
    /// cannot execute. The receipt and execution route share this cache;
    /// structural materialization errors still refuse the entire projection.
    pub fn inspect_design_projection(
        &self,
        libraries: &LibraryCatalog,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Result<Arc<DesignProjection>, ConfigurationExecutionPlanError> {
        let inputs = self.design_inputs(active_reference, active_schematic);
        let key = inputs
            .as_ref()
            .map(|inputs| self.projection_key(libraries, inputs));
        if let Some(key) = key.as_ref() {
            let cached = self.cache.projections.borrow();
            if let Some(projection) = cached
                .iter()
                .find(|projection| projection.key.as_ref() == Some(key))
            {
                return Ok(Arc::clone(projection));
            }
        }
        let projection = Arc::new(self.build_design_projection(
            libraries,
            active_reference,
            active_schematic,
            inputs.as_deref(),
            key,
        )?);
        if let Some(key) = &projection.key {
            // What an edit has left behind goes; the same design read from
            // another root stays.
            let mut held = self.cache.projections.borrow_mut();
            held.retain(|held| {
                held.key
                    .as_ref()
                    .is_some_and(|held| held.root != key.root && held.same_design(key))
            });
            held.push(Arc::clone(&projection));
        }
        Ok(projection)
    }

    /// Exact in-memory design authority for derived presentation caches.
    /// Callers must also include any inputs their own derived value adds.
    /// A non-serializable authority cannot acquire a cache identity.
    pub fn design_projection_key(
        &self,
        libraries: &LibraryCatalog,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Option<DesignProjectionKey> {
        self.design_inputs(active_reference, active_schematic)
            .map(|inputs| self.projection_key(libraries, &inputs))
    }

    fn projection_key(
        &self,
        libraries: &LibraryCatalog,
        inputs: &DesignInputs,
    ) -> DesignProjectionKey {
        DesignProjectionKey {
            root: self.root.clone(),
            active_key: inputs.active_key.clone(),
            design_epoch: inputs.design_epoch,
            library_revision: libraries.revision(),
            project_revision: self.project_revision,
            project_sources_stamp: self.project_sources.stamp(),
        }
    }

    fn build_design_projection(
        &self,
        libraries: &LibraryCatalog,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
        inputs: Option<&DesignInputs>,
        key: Option<DesignProjectionKey>,
    ) -> Result<DesignProjection, ConfigurationExecutionPlanError> {
        let root = self.root.clone();
        // The live editor buffer replaces its persisted copy under whichever
        // spelling the workspace already holds, so a case-different tab cannot
        // introduce a second master for the same cell view.
        let active_key = self.active_buffer_key(active_reference);
        let mut schematic_buffers = HashMap::with_capacity(self.schematic_buffers.len() + 1);
        for (cell_view_key, schematic) in self.schematic_buffers {
            if *cell_view_key == active_key {
                continue;
            }
            let memo_key = inputs.and_then(|inputs| inputs.memo_key(cell_view_key));
            let materialized = self.materialized_cell_view(
                cell_view_key,
                &self.sources.schematic_source(cell_view_key, schematic),
                memo_key,
            )?;
            schematic_buffers.insert(cell_view_key.clone(), materialized);
        }
        let memo_key = inputs.and_then(|inputs| inputs.memo_key(&active_key));
        let materialized = self.materialized_cell_view(&active_key, active_schematic, memo_key)?;
        schematic_buffers.insert(active_key, materialized);
        self.cache
            .materialized
            .borrow_mut()
            .retain(|cell_view_key, _| schematic_buffers.contains_key(cell_view_key));

        // Resolve the exact circuit that the netlister receives: the projected
        // documents, their pages laid apart and their annotation applied.
        let documents = ProjectedDocuments(&schematic_buffers);
        let (resolution, plan) = resolve_hierarchy(
            HierarchyContext {
                documents: &documents,
                libraries,
                project_id: self.project_id,
                project_sources: self.project_sources,
                source_files: self.source_files,
            },
            root.clone(),
            self.configuration_sets.active(),
        );

        let projection = DesignProjection {
            root,
            schematic_buffers,
            plan,
            resolution,
            key,
            nets: Mutex::new(HashMap::new()),
            occurrences: Mutex::new(HashMap::new()),
            content: OnceLock::new(),
            veriloga_sources: OnceLock::new(),
        };
        if projection.root_schematic().is_none() {
            return Err(ConfigurationExecutionPlanError::MissingRoot(
                projection.root.display_path(),
            ));
        }
        Ok(projection)
    }

    /// One cell view's design-management projection, reused while its source
    /// document and the design-management authority both stand still. This is
    /// what keeps a single component edit from re-materializing the whole
    /// design.
    fn materialized_cell_view(
        &self,
        cell_view_key: &str,
        source: &impl ProjectionSource,
        memo_key: Option<BufferMemoKey>,
    ) -> Result<ProjectedSchematic, ConfigurationExecutionPlanError> {
        if let Some(memo_key) = memo_key.as_ref() {
            let memo = self.cache.materialized.borrow();
            if let Some((cached_key, cached)) = memo.get(cell_view_key)
                && cached_key == memo_key
            {
                return Ok(cached.clone());
            }
        }
        #[cfg(any(test, feature = "schematic-test-fixtures"))]
        MATERIALIZATIONS.with(|count| count.set(count.get().wrapping_add(1)));
        let materialized = source
            .materialize(self.design_management, cell_view_key)
            .map_err(|error| {
                ConfigurationExecutionPlanError::DesignManagement(format!(
                    "The sheets of {cell_view_key} cannot be joined: {error}."
                ))
            })?;
        if let Some(memo_key) = memo_key {
            self.cache
                .materialized
                .borrow_mut()
                .insert(cell_view_key.to_owned(), (memo_key, materialized.clone()));
        }
        Ok(materialized)
    }

    /// Buffer spelling the live editor overlay occupies: the persisted one
    /// when the workspace already holds this cell view under any casing, so a
    /// case-different tab cannot introduce a second master.
    fn active_buffer_key(&self, active_reference: &CellViewRef) -> String {
        self.schematic_buffers
            .keys()
            .find(|candidate| candidate.eq_ignore_ascii_case(&active_reference.key()))
            .cloned()
            .unwrap_or_else(|| active_reference.key())
    }

    /// Every cell view the projection is made of, under the key it is
    /// projected under: each stored buffer, with the live editor buffer in
    /// place of its stored copy.
    fn cell_view_sources<'s>(
        &'s self,
        active_key: &'s str,
        active: SchematicSource<'s>,
    ) -> std::vec::IntoIter<(&'s str, SchematicSource<'s>)> {
        let mut sources = Vec::with_capacity(self.schematic_buffers.len() + 1);
        for (cell_view_key, schematic) in self.schematic_buffers {
            if cell_view_key != active_key {
                sources.push((
                    cell_view_key.as_str(),
                    self.sources.schematic_source(cell_view_key, schematic),
                ));
            }
        }
        sources.push((active_key, active));
        sources.into_iter()
    }

    /// Digest every input the projection is derived from. `None` means one of
    /// them could not be serialized, which the caller reads as "this
    /// projection cannot be memoized".
    ///
    /// Each digest is taken once per stamp: a call in which no stamp moved
    /// returns the last measurement whole, and one in which a cell view was
    /// edited digests that cell view and folds the rest from memory.
    fn design_inputs(
        &self,
        active_reference: &CellViewRef,
        active_schematic: &impl ProjectionSource,
    ) -> Option<Arc<DesignInputs>> {
        let authority = [
            self.configuration_sets.stamp(),
            self.design_management.stamp(),
        ];
        let active_key = self.active_buffer_key(active_reference);
        let active = active_schematic.projection_source();
        if let Some(last) = self.cache.inputs.borrow().as_ref()
            && last.stands(
                authority,
                &active_key,
                self.cell_view_sources(&active_key, active),
            )
        {
            return Some(Arc::clone(last));
        }

        let remembered = *self.cache.authority.borrow();
        let authority_epoch = match remembered {
            Some((stamps, epoch)) if stamps == authority => epoch,
            _ => {
                let mut hasher = sha2::Sha256::new();
                hash_serialized(&mut hasher, &**self.configuration_sets)?;
                hasher.update([0xff]);
                hash_serialized(&mut hasher, &**self.design_management)?;
                let epoch = ContentDigest::from_bytes(hasher.finalize().into());
                *self.cache.authority.borrow_mut() = Some((authority, epoch));
                epoch
            }
        };

        let mut remembered = self.cache.cell_views.borrow_mut();
        let mut cell_views = BTreeMap::new();
        let mut stamps = HashMap::new();
        for (cell_view_key, source) in self.cell_view_sources(&active_key, active) {
            let digest = match remembered.get(cell_view_key) {
                Some((stamp, digest)) if stamp.matches(&source) => *digest,
                _ => {
                    let digest = cell_view_identity(&source)?;
                    remembered.insert(
                        cell_view_key.to_owned(),
                        (CellViewStamp::of(&source), digest),
                    );
                    digest
                }
            };
            cell_views.insert(cell_view_key.to_owned(), digest);
            stamps.insert(cell_view_key.to_owned(), CellViewStamp::of(&source));
        }
        remembered.retain(|cell_view_key, _| cell_views.contains_key(cell_view_key));

        let inputs = Arc::new(DesignInputs {
            authority,
            authority_epoch,
            design_epoch: DesignInputs::fold(authority_epoch, &cell_views),
            cell_views,
            stamps,
            active_key,
        });
        *self.cache.inputs.borrow_mut() = Some(Arc::clone(&inputs));
        Some(inputs)
    }
}
