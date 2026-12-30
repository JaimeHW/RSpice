//! Undoable schematic snapshots, committed history, and shared transaction order.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rspice_design_model::design_management::SheetId;

mod others;

use others::Others;

use super::bus::{Bus, BusTap};
use super::change::Change;
use super::change::object::Lists;
use super::component::Component;
use super::design_note::DesignNote;
use super::document::SchematicDocument;
use super::documentation_shape::DocumentationShape;
use super::kept::{ChangedParts, HeldStep, HeldSteps, KeptDrawing, Weighed};
use super::net_label::{Junction, NetLabel};
use super::probe::SchematicProbe;
use super::wire::{Wire, WireConnection};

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

/// The step of a sheet whose placed instances take the pins of their cell as
/// it now stands: its part of the edit that changed the cell.
pub const INSTANCES_UPDATED: &str = "update instances to the cell's pins";

/// The step of a sheet whose wires went with the pins of a symbol it places:
/// its part of the edit that moved them.
pub const WIRES_CARRIED: &str = "move wires with symbol pins";

thread_local! {
    /// The sequence every boundary draws while [`one_undo_step`] runs.
    static ONE_STEP: std::cell::Cell<Option<UndoSequence>> = const { std::cell::Cell::new(None) };
}

/// The newest sequence drawn: the same one again means that no history
/// recorded, undid or redid a step in between.
pub fn newest_undo_sequence() -> UndoSequence {
    NEXT_UNDO_SEQUENCE.load(Ordering::Relaxed) - 1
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
    pub fn capture(state: &SchematicDocument) -> Self {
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
    pub fn apply(&self, state: &mut SchematicDocument) -> bool {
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
    pub fn is_equal_document(&self, state: &SchematicDocument) -> bool {
        self.holds_design_of(state) && self.connections == state.connections
    }

    /// Whether `state` holds the design this snapshot holds: every undoable
    /// field but the wire-to-pin connections. Those are derived from the
    /// wires and the symbols' pins, rebuilt whenever an editor takes a
    /// drawing up, and never saved, so a drawing put back and taken up again
    /// is still the drawing it was.
    pub fn holds_design_of(&self, state: &SchematicDocument) -> bool {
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

    /// Whether somebody who has `other` would see nothing change with this in
    /// its place: the same objects on the same pages, in whatever order.
    fn looks_like(&self, other: &Self) -> bool {
        self.document_policy == other.document_policy
            && self.grid_size == other.grid_size
            && self.waivers == other.waivers
            && self.sheet_assignments == other.sheet_assignments
            && objects_differing(self.into(), other.into()).is_empty()
    }

    /// The objects `document` holds otherwise than this snapshot does: each
    /// object of any kind that one of the two holds alone or with another
    /// value. Order alone is no difference, and the document's policy, grid,
    /// connections and waivers belong to no one object.
    pub fn objects_differing_from(&self, document: &SchematicDocument) -> BTreeSet<u64> {
        objects_differing(self.into(), document.into())
    }
}

/// The objects that the two do not hold alike.
fn objects_differing(before: Lists<'_>, after: Lists<'_>) -> BTreeSet<u64> {
    let mut differing = BTreeSet::new();
    let out = &mut differing;
    differing_objects(before.components, after.components, |o| o.id, out);
    differing_objects(before.wires, after.wires, |o| o.id, out);
    differing_objects(before.buses, after.buses, |o| o.id, out);
    differing_objects(before.bus_taps, after.bus_taps, |o| o.id, out);
    differing_objects(before.junctions, after.junctions, |o| o.id, out);
    differing_objects(before.net_labels, after.net_labels, |o| o.id, out);
    differing_objects(before.design_notes, after.design_notes, |o| o.id, out);
    let shapes = (before.documentation_shapes, after.documentation_shapes);
    differing_objects(shapes.0, shapes.1, |o| o.id, out);
    differing_objects(before.probes, after.probes, |o| o.id, out);
    differing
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
/// Drawings are `Arc`-shared: cloning the history (workspace buffering,
/// autosave) bumps refcounts instead of copying the design.
#[derive(Debug, Clone)]
struct UndoEntry {
    /// The drawing as it was BEFORE the operation
    before: Arc<KeptDrawing>,
    /// What `before` holds in memory, and the part of that the entry under
    /// this one does not hold too.
    whole: usize,
    apart: usize,
    /// Human-readable description of the operation
    description: String,
    /// Where this entry sits in the one order Undo arbitrates over. Only
    /// [`SchematicHistory::stamped`] produces an entry, so the value is never
    /// [`UNSTAMPED_UNDO_SEQUENCE`].
    sequence: UndoSequence,
    /// The name of the content `before` restores, as the document's owner
    /// gave it when that content was live; `None` when it has none.
    state: Option<u64>,
    /// Where `before` stands among the changes of others. What they did after
    /// it is brought in when the step is taken.
    since: u64,
}

impl UndoEntry {
    /// [`SchematicHistory::change_parts`] for this step, which stands on the
    /// one that restores `under`.
    fn change_parts(
        &mut self,
        picked: impl Fn(&Component) -> bool,
        change: impl Fn(&mut Component),
        made: &mut ChangedParts,
        under: Option<&KeptDrawing>,
    ) {
        let Some(before) = self.before.with_parts_changed(picked, change, made) else {
            return;
        };
        self.whole = before.bytes();
        self.apart = under.map_or(self.whole, |under| before.bytes_beside(under));
        self.before = Arc::new(before);
    }
}

/// What an undo or redo restores: the snapshot, the step's description and
/// the name of the content the snapshot was taken from, when it has one.
#[derive(Debug)]
pub struct Restored {
    pub snapshot: SchematicSnapshot,
    pub description: String,
    pub state: Option<u64>,
    /// What others changed since the step.
    pub changed_by_others: crate::fast_hash::FastSet<u64>,
    /// What the step would take back, but stays where it is because somebody
    /// else changed it or connected something to it since.
    pub kept: Vec<u64>,
}

/// Committed schematic history with shared immutable drawings. It has no
/// limit of its own: every history's steps have one together, which drops the
/// oldest of them all through [`Self::forget_steps_through`].
/// Pending gestures and their cancellation state belong to the editor.
#[derive(Debug, Clone, Default)]
pub struct SchematicHistory {
    /// Undo stack (past operations)
    undo_stack: VecDeque<UndoEntry>,
    /// Redo stack (undone operations available for redo)
    redo_stack: Vec<UndoEntry>,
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
    /// What others did to the drawing between the steps held here.
    others: Others,
}

impl SchematicHistory {
    /// Capture membership at the start of an edit, before reconciliation can remove it.
    pub fn capture_sheet_assignments(&self, snapshot: &mut SchematicSnapshot) {
        snapshot
            .sheet_assignments
            .clone_from(&self.live_sheet_assignments);
    }

    /// Initialize the history (call once at startup or after file load)
    pub fn initialize(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.initialized = true;
        self.committed = UNSTAMPED_UNDO_SEQUENCE;
        self.restored_sheet_assignments.clear();
        self.others.clear();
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
        let since = self.others.now();
        let under = self.undo_stack.back();
        let entry = Self::stamped(
            before_snapshot,
            before_state,
            description,
            since,
            under,
            None,
        );
        self.committed = entry.sequence;

        self.undo_stack.push_back(entry);

        // Clear redo stack - new operation invalidates redo
        self.redo_stack.clear();
        self.forget_old_changes_of_others();

        true
    }

    /// A step that has just been applied makes its own membership the live
    /// one, and hands it to the boundary that owns the sheet catalog.
    pub fn adopt_restored_sheet_assignments(&mut self, assignments: &BTreeMap<u64, SheetId>) {
        self.live_sheet_assignments.clone_from(assignments);
        self.restored_sheet_assignments.clone_from(assignments);
    }

    /// The only way an [`UndoEntry`] comes into existence, so no stack can
    /// hold one that arbitration would sort as oldest by accident. It goes on
    /// the stack over `under`; with none there it shares what it can with
    /// `beside`, the step being taken.
    fn stamped(
        before: SchematicSnapshot,
        state: Option<u64>,
        description: String,
        since: u64,
        under: Option<&UndoEntry>,
        beside: Option<&UndoEntry>,
    ) -> UndoEntry {
        let over = under.or(beside).map(|entry| &*entry.before);
        let before = KeptDrawing::keep(before, over);
        let whole = before.bytes();
        let entry = UndoEntry {
            whole,
            apart: under.map_or(whole, |under| before.bytes_beside(&under.before)),
            before: Arc::new(before),
            description,
            sequence: next_undo_sequence(),
            state,
            since,
        };
        debug_assert_ne!(
            entry.sequence, UNSTAMPED_UNDO_SEQUENCE,
            "every commit boundary draws a live global sequence"
        );
        entry
    }

    /// Undo the last operation, and leave what others did since.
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
        let restored = self.bring_up_to_date(&entry, &current_snapshot);

        // Save current state for redo. The redo entry takes a fresh sequence:
        // Redo has to reverse the order things were undone in, which is not
        // the order they were authored in.
        let since = self.others.now();
        self.redo_stack.push(Self::stamped(
            current_snapshot,
            current_state,
            restored.description.clone(),
            since,
            self.redo_stack.last(),
            Some(&entry),
        ));

        self.adopt_restored_sheet_assignments(&restored.snapshot.sheet_assignments);
        self.forget_old_changes_of_others();
        Some(restored)
    }

    /// Redo the last undone operation, and leave what others did since.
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
        let restored = self.bring_up_to_date(&entry, &current_snapshot);

        // Save current state for undo, freshly stamped for the same reason
        // `undo` restamps: the redone step is now the most recent one.
        let since = self.others.now();
        self.undo_stack.push_back(Self::stamped(
            current_snapshot,
            current_state,
            restored.description.clone(),
            since,
            self.undo_stack.back(),
            Some(&entry),
        ));

        self.adopt_restored_sheet_assignments(&restored.snapshot.sheet_assignments);
        self.forget_old_changes_of_others();
        Some(restored)
    }

    /// The step's drawing as if what others did since had always been there.
    fn bring_up_to_date(&mut self, entry: &UndoEntry, current: &SchematicSnapshot) -> Restored {
        let snapshot = entry.before.snapshot();
        let description = entry.description.clone();
        let since = entry.since;
        if !self.others.did_something_since(since) {
            return Restored {
                snapshot,
                description,
                state: entry.state,
                changed_by_others: Default::default(),
                kept: Vec::new(),
            };
        }
        let changed_by_others = self.others.touched_since(since);
        let restored = self.others.bring_up_to_date(snapshot, since, current);
        let kept = restored.kept.objects().iter().map(|one| one.id).collect();
        if !restored.kept.is_empty() {
            // The older steps have to leave it there as well.
            self.note_beside_the_steps(&restored.kept);
        }
        Restored {
            snapshot: restored.drawing,
            description,
            state: None,
            changed_by_others,
            kept,
        }
    }

    /// Bring what somebody else did into every step, as if it had been there
    /// all along: no step takes it back. It is no step of its own.
    pub fn take_in(&mut self, change: &Change, current: &SchematicDocument) {
        for object in change.objects() {
            match object.after.as_ref().map(|after| after.page) {
                Some(Some(page)) => {
                    self.live_sheet_assignments.insert(object.id, page);
                }
                Some(None) => {}
                None => {
                    self.live_sheet_assignments.remove(&object.id);
                }
            }
        }
        if self.undo_stack.is_empty() && self.redo_stack.is_empty() {
            return;
        }
        self.others.note(change);
        self.forget_states();
        let contested = |entry: Option<&UndoEntry>| {
            entry.is_some_and(|entry| Others::may_undo_themselves(change, &entry.before))
        };
        if contested(self.undo_stack.back()) || contested(self.redo_stack.last()) {
            self.drop_empty_steps(current);
        }
    }

    /// Note what came of the step that was just undone or redone beyond what
    /// it restored, so that the older steps do not take it back.
    pub fn note_after_the_step(&mut self, change: &Change, undone: bool) {
        self.note_beside_the_steps(change);
        let since = self.others.now();
        let newest = if undone {
            self.redo_stack.last_mut()
        } else {
            self.undo_stack.back_mut()
        };
        if let Some(newest) = newest {
            newest.since = since;
        }
    }

    fn note_beside_the_steps(&mut self, change: &Change) {
        self.others.now();
        self.others.note(change);
        self.others.now();
    }

    /// Drop the next steps that would change nothing in the drawing
    /// `current`, because of what others did since: an undo that does nothing
    /// helps nobody.
    pub fn drop_empty_steps(&mut self, current: &SchematicDocument) {
        let touched = |entry: &UndoEntry| self.others.did_something_since(entry.since);
        if !self.undo_stack.back().is_some_and(touched)
            && !self.redo_stack.last().is_some_and(touched)
        {
            return;
        }
        let current = self.current_snapshot(current);
        while let Some(entry) = self.undo_stack.back()
            && self.is_empty_step(entry, &current)
        {
            self.undo_stack.pop_back();
        }
        while let Some(entry) = self.redo_stack.last()
            && self.is_empty_step(entry, &current)
        {
            self.redo_stack.pop();
        }
        self.forget_old_changes_of_others();
    }

    fn is_empty_step(&self, entry: &UndoEntry, current: &SchematicSnapshot) -> bool {
        self.others.did_something_since(entry.since) && {
            let step = entry.before.snapshot();
            let step = self.others.bring_up_to_date(step, entry.since, current);
            step.drawing.looks_like(current)
        }
    }

    fn current_snapshot(&self, current: &SchematicDocument) -> SchematicSnapshot {
        let mut current = SchematicSnapshot::capture(current);
        self.capture_sheet_assignments(&mut current);
        current
    }

    fn forget_old_changes_of_others(&mut self) {
        let steps = self.undo_stack.iter().chain(&self.redo_stack);
        let oldest = steps.map(|entry| entry.since).min();
        self.others.forget_before(oldest);
    }

    /// Make `change` to each part `picked` picks in every drawing a step can
    /// restore: what changed is not this drawing's to undo.
    pub fn change_parts(
        &mut self,
        picked: impl Fn(&Component) -> bool,
        change: impl Fn(&mut Component),
    ) {
        let mut made = ChangedParts::default();
        let mut under: Option<Arc<KeptDrawing>> = None;
        for entry in &mut self.undo_stack {
            entry.change_parts(&picked, &change, &mut made, under.as_deref());
            under = Some(Arc::clone(&entry.before));
        }
        under = None;
        for entry in &mut self.redo_stack {
            entry.change_parts(&picked, &change, &mut made, under.as_deref());
            under = Some(Arc::clone(&entry.before));
        }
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

    /// The step that lies over the one carrying `sequence` here, by its
    /// description: the one to take first that way. `None` where that step
    /// is next itself, or is not held here.
    pub fn step_over(&self, sequence: UndoSequence, undo: bool) -> Option<&str> {
        fn over<'a>(
            mut newest_first: impl Iterator<Item = &'a UndoEntry>,
            sequence: UndoSequence,
        ) -> Option<&'a str> {
            let next = newest_first.next()?;
            (next.sequence > sequence
                && newest_first
                    .take_while(|entry| entry.sequence >= sequence)
                    .any(|entry| entry.sequence == sequence))
            .then_some(next.description.as_str())
        }
        if undo {
            over(self.undo_stack.iter().rev(), sequence)
        } else {
            over(self.redo_stack.iter().rev(), sequence)
        }
    }

    /// Whether the next step that way is this drawing's part of an edit made
    /// elsewhere, to a cell it places.
    pub fn next_step_follows_a_cell(&self, undo: bool) -> bool {
        let next = if undo {
            self.undo_description()
        } else {
            self.redo_description()
        };
        next.is_some_and(|step| [INSTANCES_UPDATED, WIRES_CARRIED].contains(&step))
    }

    /// The drawing the next undo puts back in place of `current`, with where
    /// each of its objects sat.
    pub fn undo_snapshot(&self, current: &SchematicDocument) -> Option<SchematicSnapshot> {
        let entry = self.undo_stack.back()?;
        Some(self.up_to_date_snapshot(entry, current))
    }

    /// The drawing the next redo puts back in place of `current`, with where
    /// each of its objects sat.
    pub fn redo_snapshot(&self, current: &SchematicDocument) -> Option<SchematicSnapshot> {
        let entry = self.redo_stack.last()?;
        Some(self.up_to_date_snapshot(entry, current))
    }

    fn up_to_date_snapshot(
        &self,
        entry: &UndoEntry,
        current: &SchematicDocument,
    ) -> SchematicSnapshot {
        let step = entry.before.snapshot();
        if !self.others.did_something_since(entry.since) {
            return step;
        }
        let current = self.current_snapshot(current);
        self.others
            .bring_up_to_date(step, entry.since, &current)
            .drawing
    }

    /// Add what this history's steps hold to `held`.
    pub fn count_steps(&self, held: &mut HeldSteps) {
        held.add(self.undo_stack.iter().map(UndoEntry::held));
        held.add(self.redo_stack.iter().map(UndoEntry::held));
    }

    /// About what this history's steps hold in memory together.
    pub fn bytes(&self) -> usize {
        let mut held = HeldSteps::default();
        self.count_steps(&mut held);
        held.bytes()
    }

    /// Drop every step as old as `horizon` or older. Undo holds one order
    /// over every history, so each drops its own up to the same step: Undo
    /// never takes back a step made before one it can no longer take back,
    /// and Redo never takes one over a step that is gone.
    pub fn forget_steps_through(&mut self, horizon: UndoSequence) {
        self.undo_stack.retain(|entry| entry.sequence > horizon);
        self.redo_stack.retain(|entry| entry.sequence > horizon);
        self.forget_old_changes_of_others();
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
        self.others.clear();
    }

    /// A committed project transaction starts a new branch of this document's
    /// history without discarding the preceding local undo steps.
    pub fn clear_redo(&mut self) {
        self.redo_stack.clear();
        self.forget_old_changes_of_others();
    }
}

impl UndoEntry {
    fn held(&self) -> HeldStep {
        HeldStep {
            sequence: self.sequence,
            whole: self.whole,
            apart: self.apart,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::component_type::ComponentType;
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

    /// No count limits the steps a drawing keeps. Told the oldest step to
    /// drop, it drops those as old or older from both stacks, and each step
    /// left still restores its own drawing.
    #[test]
    fn a_history_keeps_every_step_until_it_is_told_which_to_drop() {
        let mut history = SchematicHistory::default();
        history.initialize();
        let mut sequences = Vec::new();
        for i in 0..150 {
            assert!(history.commit(
                snapshot_with(i),
                None,
                &snapshot_with(i + 1),
                format!("Op {i}")
            ));
            sequences.push(history.undo_sequence().expect("stamped"));
        }
        assert_eq!(history.undo_count(), 150);
        history.undo(snapshot_with(150), None).expect("Op 149");
        let farthest = history.redo_sequence().expect("stamped");
        history.undo(snapshot_with(149), None).expect("Op 148");

        history.forget_steps_through(sequences[4]);
        assert_eq!((history.undo_count(), history.redo_count()), (143, 2));
        for i in (5..148).rev() {
            let restored = history.undo(snapshot_with(i + 1), None).expect("a step");
            assert_eq!(restored.description, format!("Op {i}"));
            assert!(restored.snapshot.is_equal(&snapshot_with(i)));
        }
        assert!(!history.can_undo());

        history.forget_steps_through(farthest);
        for i in 5..149 {
            let restored = history.redo(snapshot_with(i), None).expect("a step");
            assert!(restored.snapshot.is_equal(&snapshot_with(i + 1)));
        }
        assert!(!history.can_redo(), "Op 149 went from the far end");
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
