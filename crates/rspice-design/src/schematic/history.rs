//! Undoable schematic snapshots, bounded committed history, and shared transaction order.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rspice_design_model::design_management::SheetId;

use super::bus::{Bus, BusTap};
use super::component::Component;
use super::design_note::DesignNote;
use super::documentation_shape::DocumentationShape;
use super::net_label::{Junction, NetLabel};
use super::probe::SchematicProbe;
use super::wire::{Wire, WireConnection};

/// Maximum number of undo steps to keep
/// Matches commercial tool defaults (Cadence Virtuoso uses 50-100)
pub const MAX_UNDO_STEPS: usize = 100;

// =============================================================================
// Global undo sequence
// =============================================================================

/// One process-global order over every undo record the session holds.
///
/// Each document owns a history and the project owns another, so no per-stack
/// index can say which of two records the user made last — and Undo has to
/// answer exactly that. A single monotonic counter answers it, and only if
/// every commit boundary draws from it.
///
/// The counter is drawn at every stack transition, not once at authoring
/// time: Undo asks which record moved most recently, so a record that is
/// undone and lands on the redo stack takes a fresh sequence, and so does one
/// that is redone. Comparing the newest sequence across the stacks is then
/// correct in both directions.
pub type UndoSequence = u64;

/// The one value the counter never hands out, so a record carrying it was
/// stamped by nobody.
pub const UNSTAMPED_UNDO_SEQUENCE: UndoSequence = 0;

static NEXT_UNDO_SEQUENCE: AtomicU64 = AtomicU64::new(UNSTAMPED_UNDO_SEQUENCE + 1);

thread_local! {
    /// The sequence every boundary draws while [`one_undo_step`] runs.
    static ONE_STEP: std::cell::Cell<Option<UndoSequence>> = const { std::cell::Cell::new(None) };
}

/// Draw the next global sequence. Every commit boundary — this module's
/// `commit`, `undo` and `redo`, and every project-level transaction
/// record — must call this and nothing else.
pub fn next_undo_sequence() -> UndoSequence {
    ONE_STEP
        .with(std::cell::Cell::get)
        .unwrap_or_else(|| NEXT_UNDO_SEQUENCE.fetch_add(1, Ordering::Relaxed))
}

/// Run `steps` with every boundary inside it drawing one sequence, so the
/// records one gesture commits to several histories (a plan's output and the
/// drawing's flag for it) sit at one place in the global order, where one
/// Undo takes them all back and one Redo puts them all back. A call inside
/// another joins the outer one.
pub fn one_undo_step<R>(steps: impl FnOnce() -> R) -> R {
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            ONE_STEP.with(|held| held.set(None));
        }
    }
    if ONE_STEP.with(std::cell::Cell::get).is_some() {
        return steps();
    }
    let sequence = NEXT_UNDO_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    ONE_STEP.with(|held| held.set(Some(sequence)));
    let _release = Release;
    steps()
}

/// Run `steps` with every boundary inside it drawing `sequence`, the place a
/// gesture's first record already holds in the global order: what the same
/// gesture changes in another history joins that step, so one Undo takes
/// both back. Inside [`one_undo_step`] the outer sequence stands.
pub fn join_undo_step<R>(sequence: UndoSequence, steps: impl FnOnce() -> R) -> R {
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            ONE_STEP.with(|held| held.set(None));
        }
    }
    if ONE_STEP.with(std::cell::Cell::get).is_some() {
        return steps();
    }
    ONE_STEP.with(|held| held.set(Some(sequence)));
    let _release = Release;
    steps()
}

/// A snapshot of the undoable portion of schematic state
///
/// Captures only design data that participates in undo/redo.
/// View state (zoom, pan, selection) is intentionally excluded.
#[derive(Debug, Clone)]
pub struct SchematicSnapshot {
    /// Project-portable editor and connectivity semantics.
    pub document_policy: super::document_policy::SchematicDocumentPolicy,
    /// Canvas spacing derived from the document grid pitch.
    pub grid_size: i32,
    /// All placed components
    pub components: Vec<Component>,
    /// All wires
    pub wires: Vec<Wire>,
    /// Durable bus polylines.
    pub buses: Vec<Bus>,
    /// Typed bus taps.
    pub bus_taps: Vec<BusTap>,
    /// Explicit wire junctions
    pub junctions: Vec<Junction>,
    /// Net labels for naming nodes
    pub net_labels: Vec<NetLabel>,
    /// Durable non-electrical design notes.
    pub design_notes: Vec<DesignNote>,
    /// Durable non-electrical documentation geometry.
    pub documentation_shapes: Vec<DocumentationShape>,
    /// Durable schematic probe flags and their exact output bindings.
    pub probes: Vec<SchematicProbe>,
    /// Wire-to-terminal connections (for rubber-banding)
    pub connections: Vec<WireConnection>,
    /// The design-rule findings accepted as they stand. Recording or removing
    /// one is an edit like any other, and undone like one.
    pub waivers: crate::drc::DrcWaivers,
    /// What each net nobody named is called. It comes back with the drawing
    /// it belongs to and never makes an undo step.
    pub automatic_nets: super::automatic_nets::AutomaticNets,
    /// Which sheet each object sat on while this snapshot was the live design.
    ///
    /// Sheet membership belongs to the project's sheet catalog, not to the
    /// drawing, so it is never restored by [`SchematicSnapshot::apply`] and
    /// never participates in equality — a catalog-only change must not
    /// manufacture an undo step. It is retained here because the catalog is
    /// the one authority that forgets: reconciliation drops the membership of
    /// an object the moment it leaves the drawing, and only this snapshot
    /// still knows where an object undone back into existence used to live.
    ///
    /// Empty until the boundary that owns both authorities states it.
    pub sheet_assignments: BTreeMap<u64, SheetId>,
}

impl SchematicSnapshot {
    /// Create a snapshot from the current schematic state
    pub fn capture(state: &super::document::SchematicDocument) -> Self {
        #[cfg(feature = "work-observation")]
        rspice_design_model::work_tally::record(|work| work.document_snapshots += 1);
        Self {
            document_policy: state.document_policy,
            grid_size: state.grid_size,
            components: state.components.clone(),
            wires: state.wires.clone(),
            buses: state.buses.clone(),
            bus_taps: state.bus_taps.clone(),
            junctions: state.junctions.clone(),
            net_labels: state.net_labels.clone(),
            design_notes: state.design_notes.clone(),
            documentation_shapes: state.documentation_shapes.clone(),
            probes: state.probes.clone(),
            connections: state.connections.clone(),
            waivers: state.waivers.clone(),
            automatic_nets: state.automatic_nets.clone(),
            sheet_assignments: BTreeMap::new(),
        }
    }

    /// Restore undoable document fields and report whether electrical content changed.
    /// The project sheet catalog is not restored.
    pub fn apply(&self, state: &mut super::document::SchematicDocument) -> bool {
        let electrical_changed = self.document_policy != state.document_policy
            || self.grid_size != state.grid_size
            || self.components != state.components
            || self.wires != state.wires
            || self.buses != state.buses
            || self.bus_taps != state.bus_taps
            || self.junctions != state.junctions
            || self.net_labels != state.net_labels
            || self.connections != state.connections;
        state.document_policy = self.document_policy;
        state.grid_size = self.grid_size;
        state.components = self.components.clone();
        state.wires = self.wires.clone();
        state.buses = self.buses.clone();
        state.bus_taps = self.bus_taps.clone();
        state.junctions = self.junctions.clone();
        state.net_labels = self.net_labels.clone();
        state.design_notes = self.design_notes.clone();
        state.documentation_shapes = self.documentation_shapes.clone();
        state.probes = self.probes.clone();
        state.connections = self.connections.clone();
        state.waivers = self.waivers.clone();
        state.automatic_nets.change_to(&self.automatic_nets);

        electrical_changed
    }

    /// Check if two snapshots have the same content
    ///
    /// Used to prevent creating undo entries when nothing changed.
    pub fn is_equal(&self, other: &Self) -> bool {
        self.document_policy == other.document_policy
            && self.grid_size == other.grid_size
            && self.components == other.components
            && self.wires == other.wires
            && self.buses == other.buses
            && self.bus_taps == other.bus_taps
            && self.junctions == other.junctions
            && self.net_labels == other.net_labels
            && self.design_notes == other.design_notes
            && self.documentation_shapes == other.documentation_shapes
            && self.probes == other.probes
            && self.connections == other.connections
            && self.waivers == other.waivers
    }

    /// Compare the retained design baseline directly with live document data
    /// without allocating another full snapshot. Modal authority checks run on
    /// every preview frame, so an allocation-free comparison is essential for
    /// large schematics.
    pub fn is_equal_document(&self, state: &super::document::SchematicDocument) -> bool {
        self.holds_design_of(state) && self.connections == state.connections
    }

    /// Whether `state` holds the design this snapshot holds: every undoable
    /// field but the wire-to-pin connections. Those are derived from the
    /// wires and the symbols' pins, rebuilt whenever an editor takes a
    /// drawing up, and never saved, so a drawing put back and taken up again
    /// is still the drawing it was.
    pub fn holds_design_of(&self, state: &super::document::SchematicDocument) -> bool {
        self.document_policy == state.document_policy
            && self.grid_size == state.grid_size
            && self.components == state.components
            && self.wires == state.wires
            && self.buses == state.buses
            && self.bus_taps == state.bus_taps
            && self.junctions == state.junctions
            && self.net_labels == state.net_labels
            && self.design_notes == state.design_notes
            && self.documentation_shapes == state.documentation_shapes
            && self.probes == state.probes
            && self.waivers == state.waivers
    }

    /// The objects `document` holds otherwise than this snapshot does: each
    /// object of any kind that one of the two holds alone or with another
    /// value. Order alone is no difference, and the document's policy, grid,
    /// connections and waivers belong to no one object.
    pub fn objects_differing_from(
        &self,
        document: &super::document::SchematicDocument,
    ) -> BTreeSet<u64> {
        let mut differing = BTreeSet::new();
        let out = &mut differing;
        differing_objects(&self.components, &document.components, |o| o.id, out);
        differing_objects(&self.wires, &document.wires, |o| o.id, out);
        differing_objects(&self.buses, &document.buses, |o| o.id, out);
        differing_objects(&self.bus_taps, &document.bus_taps, |o| o.id, out);
        differing_objects(&self.junctions, &document.junctions, |o| o.id, out);
        differing_objects(&self.net_labels, &document.net_labels, |o| o.id, out);
        differing_objects(&self.design_notes, &document.design_notes, |o| o.id, out);
        let shapes = &document.documentation_shapes;
        differing_objects(&self.documentation_shapes, shapes, |o| o.id, out);
        differing_objects(&self.probes, &document.probes, |o| o.id, out);
        differing
    }
}

/// Add to `differing` each object of one kind that `before` and `after`
/// do not hold alike: one of them holds it alone, or each holds it with
/// another value.
fn differing_objects<T: PartialEq>(
    before: &[T],
    after: &[T],
    id: impl Fn(&T) -> u64,
    differing: &mut BTreeSet<u64>,
) {
    if before == after {
        return;
    }
    let after_by_id = after
        .iter()
        .map(|object| (id(object), object))
        .collect::<HashMap<_, _>>();
    let mut held_before = HashSet::with_capacity(before.len());
    for object in before {
        let key = id(object);
        held_before.insert(key);
        if after_by_id.get(&key) != Some(&object) {
            differing.insert(key);
        }
    }
    differing.extend(
        after
            .iter()
            .map(&id)
            .filter(|key| !held_before.contains(key)),
    );
}

/// A single entry in the undo/redo stack.
///
/// Snapshots are `Arc`-shared: cloning the history (workspace buffering,
/// autosave) bumps refcounts instead of deep-copying up to `MAX_UNDO_STEPS`
/// full copies of the design.
#[derive(Debug, Clone)]
struct UndoEntry {
    /// Snapshot of state BEFORE the operation
    before: Arc<SchematicSnapshot>,
    /// Human-readable description of the operation
    description: String,
    /// Where this entry sits in the one order Undo arbitrates over. Only
    /// [`SchematicHistory::stamped`] produces an entry, so the value is never
    /// [`UNSTAMPED_UNDO_SEQUENCE`].
    sequence: UndoSequence,
    /// The name of the content `before` restores, as the document's owner
    /// gave it when that content was live; `None` when it has none.
    state: Option<u64>,
}

/// What an undo or redo restores: the snapshot, the step's description and
/// the name of the content the snapshot was taken from, when it has one.
#[derive(Debug)]
pub struct Restored {
    pub snapshot: SchematicSnapshot,
    pub description: String,
    pub state: Option<u64>,
}

/// Bounded committed schematic history with shared immutable snapshots.
/// Pending gestures and their cancellation state belong to the editor.
#[derive(Debug, Clone)]
pub struct SchematicHistory {
    /// Undo stack (past operations)
    undo_stack: VecDeque<UndoEntry>,
    /// Redo stack (undone operations available for redo)
    redo_stack: Vec<UndoEntry>,
    /// Maximum undo steps to keep
    max_size: usize,
    /// Whether the history has been initialized
    initialized: bool,
    /// Where the newest step committed here sits in the global order, or
    /// [`UNSTAMPED_UNDO_SEQUENCE`] before the first. Undo and redo only move
    /// records between the stacks, so they leave it as it is.
    committed: UndoSequence,
    /// Sheet membership currently in force for this document, as the boundary
    /// that owns the sheet catalog last stated it. Every snapshot this history
    /// stamps carries a copy, so the membership travels with the design the
    /// snapshot holds.
    live_sheet_assignments: BTreeMap<u64, SheetId>,
    /// Sheet membership carried by the step this history applied last, held
    /// for that same boundary and cleared when it takes it.
    restored_sheet_assignments: BTreeMap<u64, SheetId>,
    /// The newest step dropped from the oldest end of the undo stack, or
    /// [`UNSTAMPED_UNDO_SEQUENCE`] while none has been.
    horizon: UndoSequence,
}

impl Default for SchematicHistory {
    fn default() -> Self {
        Self::new(MAX_UNDO_STEPS)
    }
}

impl SchematicHistory {
    /// Capture membership at the start of an edit, before reconciliation can remove it.
    pub fn capture_sheet_assignments(&self, snapshot: &mut SchematicSnapshot) {
        snapshot
            .sheet_assignments
            .clone_from(&self.live_sheet_assignments);
    }

    /// Create a new undo history with specified max size
    pub fn new(max_size: usize) -> Self {
        Self {
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            max_size,
            initialized: false,
            committed: UNSTAMPED_UNDO_SEQUENCE,
            live_sheet_assignments: BTreeMap::new(),
            restored_sheet_assignments: BTreeMap::new(),
            horizon: UNSTAMPED_UNDO_SEQUENCE,
        }
    }

    /// Initialize the history (call once at startup or after file load)
    pub fn initialize(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.initialized = true;
        self.committed = UNSTAMPED_UNDO_SEQUENCE;
        self.restored_sheet_assignments.clear();
    }

    /// Check if history has been initialized
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Retain an actual document change and start a new undo branch.
    /// `before_state` names the content `before_snapshot` was taken from.
    pub fn commit(
        &mut self,
        before_snapshot: SchematicSnapshot,
        before_state: Option<u64>,
        after_snapshot: &SchematicSnapshot,
        description: String,
    ) -> bool {
        // Only create undo entry if state actually changed
        if before_snapshot.is_equal(after_snapshot) {
            return false;
        }

        // Create undo entry with the "before" snapshot
        let entry = Self::stamped(before_snapshot, before_state, description);
        self.committed = entry.sequence;

        self.undo_stack.push_back(entry);

        // Enforce max size
        while self.undo_stack.len() > self.max_size {
            if let Some(dropped) = self.undo_stack.pop_front() {
                self.horizon = self.horizon.max(dropped.sequence);
            }
        }

        // Clear redo stack - new operation invalidates redo
        self.redo_stack.clear();

        true
    }

    /// A step that has just been applied makes its own membership the live
    /// one, and hands it to the boundary that owns the sheet catalog.
    pub fn adopt_restored_sheet_assignments(&mut self, assignments: &BTreeMap<u64, SheetId>) {
        self.live_sheet_assignments.clone_from(assignments);
        self.restored_sheet_assignments.clone_from(assignments);
    }

    /// The only way an [`UndoEntry`] comes into existence, so no stack can
    /// hold one that arbitration would sort as oldest by accident.
    fn stamped(before: SchematicSnapshot, state: Option<u64>, description: String) -> UndoEntry {
        let entry = UndoEntry {
            before: Arc::new(before),
            description,
            sequence: next_undo_sequence(),
            state,
        };
        debug_assert_ne!(
            entry.sequence, UNSTAMPED_UNDO_SEQUENCE,
            "every commit boundary draws a live global sequence"
        );
        entry
    }

    /// Undo the last operation
    ///
    /// # Arguments
    /// * `current_snapshot` - Current state snapshot (for redo)
    /// * `current_state` - The name of the current content, for redo
    ///
    /// # Returns
    /// The snapshot to restore to, the description of what was undone and
    /// the name of the content restored
    pub fn undo(
        &mut self,
        mut current_snapshot: SchematicSnapshot,
        current_state: Option<u64>,
    ) -> Option<Restored> {
        if self.undo_stack.is_empty() {
            return None;
        }
        current_snapshot
            .sheet_assignments
            .clone_from(&self.live_sheet_assignments);
        let entry = self
            .undo_stack
            .pop_back()
            .expect("the non-empty undo stack still holds its newest entry");

        // Save current state for redo. The redo entry takes a fresh sequence:
        // Redo has to reverse the order things were undone in, which is not
        // the order they were authored in.
        self.redo_stack.push(Self::stamped(
            current_snapshot,
            current_state,
            entry.description.clone(),
        ));

        self.adopt_restored_sheet_assignments(&entry.before.sheet_assignments);
        Some(entry.restored())
    }

    /// Redo the last undone operation
    ///
    /// # Arguments
    /// * `current_snapshot` - Current state snapshot (for undo)
    /// * `current_state` - The name of the current content, for undo
    ///
    /// # Returns
    /// The snapshot to restore to, the description of what was redone and
    /// the name of the content restored
    pub fn redo(
        &mut self,
        mut current_snapshot: SchematicSnapshot,
        current_state: Option<u64>,
    ) -> Option<Restored> {
        if self.redo_stack.is_empty() {
            return None;
        }
        current_snapshot
            .sheet_assignments
            .clone_from(&self.live_sheet_assignments);
        let entry = self
            .redo_stack
            .pop()
            .expect("the non-empty redo stack still holds its newest entry");

        // Save current state for undo, freshly stamped for the same reason
        // `undo` restamps: the redone step is now the most recent one.
        self.undo_stack.push_back(Self::stamped(
            current_snapshot,
            current_state,
            entry.description.clone(),
        ));

        self.adopt_restored_sheet_assignments(&entry.before.sheet_assignments);
        Some(entry.restored())
    }

    /// Drop the name of every content this history can restore, for a
    /// document whose content moved outside it: a step restores the drawing
    /// it holds, not what moved beside it, so none returns to exactly the
    /// content it was named after.
    pub fn forget_states(&mut self) {
        for entry in self.undo_stack.iter_mut().chain(self.redo_stack.iter_mut()) {
            entry.state = None;
        }
    }

    /// Check if undo is available
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Check if redo is available
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Where the next undo step sits in the global order, for arbitration
    /// against the project history.
    pub fn undo_sequence(&self) -> Option<UndoSequence> {
        self.undo_stack.back().map(|entry| entry.sequence)
    }

    /// Where the next redo step sits in the global order.
    pub fn redo_sequence(&self) -> Option<UndoSequence> {
        self.redo_stack.last().map(|entry| entry.sequence)
    }

    /// The drawing the next undo puts back, with where each of its objects
    /// sat.
    pub fn undo_snapshot(&self) -> Option<&SchematicSnapshot> {
        self.undo_stack.back().map(|entry| &*entry.before)
    }

    /// The drawing the next redo puts back, with where each of its objects
    /// sat.
    pub fn redo_snapshot(&self) -> Option<&SchematicSnapshot> {
        self.redo_stack.last().map(|entry| &*entry.before)
    }

    /// The newest step this history dropped from its oldest end, or `None`
    /// while it has dropped none. Undo holds one order over every history,
    /// so it has one horizon: the project's history drops its own steps as
    /// old or older.
    pub fn horizon(&self) -> Option<UndoSequence> {
        (self.horizon != UNSTAMPED_UNDO_SEQUENCE).then_some(self.horizon)
    }

    /// Drop every undo step as old as `horizon` or older: the newest step
    /// another history in the one order dropped, which Undo can no longer
    /// take back, so it never takes back one made before it.
    pub fn forget_steps_through(&mut self, horizon: UndoSequence) {
        let mut dropped = UNSTAMPED_UNDO_SEQUENCE;
        self.undo_stack.retain(|entry| {
            let kept = entry.sequence > horizon;
            if !kept {
                dropped = dropped.max(entry.sequence);
            }
            kept
        });
        self.horizon = self.horizon.max(dropped);
    }

    /// Where the newest step committed here sits in the global order. A
    /// redo step another history took back before then is no longer the
    /// way forward: this newer step replaced it.
    pub fn commit_sequence(&self) -> Option<UndoSequence> {
        (self.committed != UNSTAMPED_UNDO_SEQUENCE).then_some(self.committed)
    }

    /// Get description of the next undo operation
    pub fn undo_description(&self) -> Option<&str> {
        self.undo_stack.back().map(|e| e.description.as_str())
    }

    /// Get description of the next redo operation
    pub fn redo_description(&self) -> Option<&str> {
        self.redo_stack.last().map(|e| e.description.as_str())
    }

    /// Get the number of available undo steps
    #[cfg(any(test, feature = "test-support"))]
    pub fn undo_count(&self) -> usize {
        self.undo_stack.len()
    }

    /// Get the number of available redo steps
    #[cfg(test)]
    pub fn redo_count(&self) -> usize {
        self.redo_stack.len()
    }

    /// State the sheet membership now in force, so every later snapshot
    /// carries it. Stamping the membership as the design is captured — rather
    /// than editing a committed entry — keeps a synchronization from deep
    /// copying an already shared snapshot.
    pub fn set_live_sheet_assignments(&mut self, assignments: BTreeMap<u64, SheetId>) {
        self.live_sheet_assignments = assignments;
    }

    /// Take the sheet membership the last applied step carried. Consuming it
    /// keeps a later reconciliation from re-stating a membership that has
    /// already been honored once.
    pub fn take_restored_sheet_assignments(&mut self) -> BTreeMap<u64, SheetId> {
        std::mem::take(&mut self.restored_sheet_assignments)
    }

    /// Clear all history
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.initialized = false;
        self.committed = UNSTAMPED_UNDO_SEQUENCE;
        self.restored_sheet_assignments.clear();
    }

    /// A committed project transaction starts a new branch of this document's
    /// history without discarding the preceding local undo steps.
    pub fn clear_redo(&mut self) {
        self.redo_stack.clear();
    }
}

impl UndoEntry {
    fn restored(self) -> Restored {
        Restored {
            snapshot: unwrap_snapshot(self.before),
            description: self.description,
            state: self.state,
        }
    }
}

/// Take the snapshot out of its `Arc` — zero-copy when this history holds
/// the only reference (the common case; clones exist only in workspace
/// buffers).
fn unwrap_snapshot(snapshot: Arc<SchematicSnapshot>) -> SchematicSnapshot {
    Arc::try_unwrap(snapshot).unwrap_or_else(|shared| (*shared).clone())
}

#[cfg(test)]
mod tests {
    use super::super::component_type::ComponentType;
    use super::super::document::SchematicDocument;
    use super::*;
    use rspice_design_model::Point;

    fn snapshot_with(n: usize) -> SchematicSnapshot {
        SchematicSnapshot::capture(&SchematicDocument {
            grid_size: 10,
            components: (0..n)
                .map(|i| {
                    super::super::component::Component::new(
                        i as u64,
                        ComponentType::Resistor,
                        Point::new(i as i32, 0),
                    )
                })
                .collect(),
            ..SchematicDocument::default()
        })
    }

    #[test]
    fn undo_returns_before_snapshot_and_arms_redo() {
        let mut history = SchematicHistory::default();
        history.initialize();

        history.commit(snapshot_with(0), None, &snapshot_with(1), "Add R1".into());

        let Restored {
            snapshot: restored,
            description: desc,
            ..
        } = history.undo(snapshot_with(1), None).expect("undo entry");
        assert!(restored.is_equal(&snapshot_with(0)));
        assert_eq!(desc, "Add R1");
        assert_eq!(history.undo_count(), 0);
        assert_eq!(history.redo_count(), 1);
        assert_eq!(history.redo_description(), Some("Add R1"));
    }

    #[test]
    fn redo_returns_after_snapshot_and_rearms_undo() {
        let mut history = SchematicHistory::default();
        history.initialize();

        history.commit(snapshot_with(0), None, &snapshot_with(1), "Add R1".into());
        let restored = history.undo(snapshot_with(1), None).unwrap().snapshot;

        let Restored {
            snapshot: redone,
            description: desc,
            ..
        } = history.redo(restored, None).expect("redo entry");
        assert!(redone.is_equal(&snapshot_with(1)));
        assert_eq!(desc, "Add R1");
        assert_eq!(history.undo_count(), 1);
        assert_eq!(history.redo_count(), 0);
    }

    #[test]
    fn new_operation_after_undo_clears_redo_stack() {
        let mut history = SchematicHistory::default();
        history.initialize();

        history.commit(snapshot_with(0), None, &snapshot_with(1), "Add R1".into());
        history.undo(snapshot_with(1), None).unwrap();
        assert!(history.can_redo());

        history.commit(snapshot_with(0), None, &snapshot_with(2), "Add C1".into());

        assert!(!history.can_redo());
        assert_eq!(history.undo_count(), 1);
        assert_eq!(history.undo_description(), Some("Add C1"));
    }

    #[test]
    fn undo_on_empty_history_is_a_noop() {
        let mut history = SchematicHistory::default();
        history.initialize();

        assert!(history.undo(snapshot_with(0), None).is_none());
        assert!(history.redo(snapshot_with(0), None).is_none());
        // A failed undo must not pollute the redo stack.
        assert_eq!(history.redo_count(), 0);
        assert_eq!(history.undo_count(), 0);
    }

    #[test]
    fn history_is_capped_at_max_undo_steps() {
        let mut history = SchematicHistory::default();
        history.initialize();

        // Push 105 distinct operations; the 5 oldest must be evicted.
        for i in 0..105 {
            assert!(history.commit(
                snapshot_with(i),
                None,
                &snapshot_with(i + 1),
                format!("Op {i}")
            ));
        }
        assert_eq!(history.undo_count(), MAX_UNDO_STEPS);
        assert_eq!(history.undo_description(), Some("Op 104"));

        // Unwind the full depth; the oldest surviving entry is op 5.
        let mut last = None;
        for _ in 0..MAX_UNDO_STEPS {
            last = history.undo(snapshot_with(0), None);
            assert!(last.is_some());
        }
        let Restored {
            snapshot: oldest,
            description: desc,
            ..
        } = last.unwrap();
        assert_eq!(desc, "Op 5");
        assert!(oldest.is_equal(&snapshot_with(5)));
        assert!(!history.can_undo());
        assert_eq!(history.redo_count(), MAX_UNDO_STEPS);
    }

    /// The step the limit drops is the history's horizon, and a horizon
    /// another history states drops every step as old or older here.
    #[test]
    fn a_dropped_step_is_the_horizon_and_another_horizon_drops_older_steps() {
        let mut history = SchematicHistory::new(2);
        history.initialize();
        let mut sequences = Vec::new();
        for i in 0..3 {
            assert!(history.commit(
                snapshot_with(i),
                None,
                &snapshot_with(i + 1),
                format!("Op {i}")
            ));
            sequences.push(history.undo_sequence().expect("stamped"));
        }
        assert_eq!(history.horizon(), Some(sequences[0]), "Op 0 went");

        history.forget_steps_through(sequences[1]);
        assert_eq!(history.undo_count(), 1);
        assert_eq!(history.undo_description(), Some("Op 2"));
        assert_eq!(history.horizon(), Some(sequences[1]));
    }

    #[test]
    fn every_commit_boundary_draws_a_live_global_sequence() {
        let mut history = SchematicHistory::default();
        history.initialize();

        assert!(history.commit(snapshot_with(0), None, &snapshot_with(1), "Add R1".into()));
        let commit = history.undo_sequence().expect("the commit is stamped");
        assert_ne!(commit, UNSTAMPED_UNDO_SEQUENCE);

        assert!(history.commit(snapshot_with(1), None, &snapshot_with(2), "Add C1".into()));
        let later = history
            .undo_sequence()
            .expect("the second commit is stamped");
        assert!(
            later > commit,
            "a later commit must sort after an earlier one"
        );
    }

    #[test]
    fn undo_and_redo_restamp_so_the_step_that_moved_last_sorts_newest() {
        let mut history = SchematicHistory::default();
        history.initialize();

        history.commit(snapshot_with(0), None, &snapshot_with(1), "Add R1".into());
        let committed = history.undo_sequence().expect("commit");

        history.undo(snapshot_with(1), None).expect("undo entry");
        let undone = history.redo_sequence().expect("the redo entry is stamped");
        assert!(
            undone > committed,
            "the record that just moved to the redo stack is the newest one"
        );

        history.redo(snapshot_with(0), None).expect("redo entry");
        let redone = history.undo_sequence().expect("the undo entry is stamped");
        assert!(
            redone > undone,
            "the record that just moved back is newer than when it was undone"
        );
    }

    #[test]
    fn undo_and_redo_return_the_name_of_the_content_they_restore() {
        let mut history = SchematicHistory::default();
        history.initialize();
        history.commit(
            snapshot_with(0),
            Some(10),
            &snapshot_with(1),
            "Add R1".into(),
        );

        let undone = history
            .undo(snapshot_with(1), Some(20))
            .expect("undo entry");
        assert_eq!(undone.state, Some(10), "undo returns to the content before");
        let redone = history
            .redo(snapshot_with(0), Some(10))
            .expect("redo entry");
        assert_eq!(redone.state, Some(20), "redo returns to the content after");

        history.forget_states();
        let undone = history
            .undo(snapshot_with(1), Some(20))
            .expect("undo entry");
        assert_eq!(undone.state, None, "a forgotten name is not restored");
    }

    #[test]
    fn snapshot_equality_detects_component_value_edit() {
        let mut a = snapshot_with(1);
        let b = snapshot_with(1);
        assert!(a.is_equal(&b));

        a.components[0].value = "10k".to_string();
        assert!(!a.is_equal(&b));
    }
}
