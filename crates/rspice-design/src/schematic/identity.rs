//! Schematic object identity, reference counters, and deterministic load repair.

use super::{component::Component, component_type::ComponentType, document::SchematicDocument};
use crate::fast_hash::{FastMap, FastSet};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Runtime allocation state for one schematic, independent of its editor.
/// The zero default preserves the loaded-state cursor; allocation starts at one.
#[derive(Debug, Clone, Default)]
pub struct SchematicIdentity {
    next_id: u64,
    /// The ids that new objects get, while several people draw: each has
    /// their own, so that no two give one id.
    range: Option<Range<u64>>,
    /// The highest number given or seen after each prefix, by the prefix in
    /// capitals.
    component_counters: HashMap<String, u32>,
}

/// Live document identities reused when pruning editor references after repair.
pub struct DocumentRepair {
    pub topology_changes: u64,
    pub component_ids: HashSet<u64>,
    pub wire_point_counts: HashMap<u64, usize>,
}

impl SchematicIdentity {
    /// Repair persisted geometry and identities, retaining the
    /// live-object indices needed by callers to reconcile runtime references.
    pub fn repair_document(&mut self, document: &mut SchematicDocument) -> DocumentRepair {
        let wire_count_before_repair = document.wires.len();
        document.wires.retain(|wire| wire.points.len() >= 2);
        document
            .documentation_shapes
            .retain(|shape| shape.validate().is_ok());
        let topology_changes = u64::from(document.wires.len() != wire_count_before_repair)
            .wrapping_add(self.recalculate(document));
        let component_ids: HashSet<u64> = document
            .components
            .iter()
            .map(|component| component.id)
            .collect();
        let wire_point_counts: HashMap<u64, usize> = document
            .wires
            .iter()
            .map(|wire| (wire.id, wire.points.len()))
            .collect();
        DocumentRepair {
            topology_changes,
            component_ids,
            wire_point_counts,
        }
    }

    pub fn with_cursor(next_id: u64) -> Self {
        Self {
            next_id,
            ..Self::default()
        }
    }

    /// Generate a unique ID
    pub fn allocate(&mut self, document: &SchematicDocument) -> u64 {
        self.allocate_unless(|id| live_id_in_use(document, id))
    }

    /// [`Self::allocate`] for a drawing that is being rewritten and has not
    /// been written back yet: `in_use` says which ids it holds.
    pub(crate) fn allocate_unless(&mut self, in_use: impl Fn(u64) -> bool) -> u64 {
        let (first, end) = self.bounds();
        loop {
            let id = self.next_id.max(first);
            self.next_id = following(id, first, end);
            if !in_use(id) {
                return id;
            }
        }
    }

    /// The first id this app gives, and the end of those it gives.
    fn bounds(&self) -> (u64, u64) {
        self.range
            .as_ref()
            .map_or((1, u64::MAX), |range| (range.start.max(1), range.end))
    }

    /// Give new objects ids from `range`, from `next` on; or any free one
    /// again. An id from the range is not given twice, even if its object is
    /// gone: somebody else may still bring that back.
    pub fn give_ids_from(
        &mut self,
        range: Option<Range<u64>>,
        next: u64,
        drawing: &SchematicDocument,
    ) {
        if self.range == range && (range.is_none() || self.next_id >= next) {
            return;
        }
        if self.range != range {
            self.range = range;
            self.next_id = 0;
        }
        self.next_id = self.next_id.max(next);
        self.pass(live_ids(drawing));
    }

    pub const fn range(&self) -> Option<&Range<u64>> {
        self.range.as_ref()
    }

    /// The highest id that an object of `drawing` has or had.
    pub fn highest_id(&self, drawing: &SchematicDocument) -> u64 {
        let live = live_ids(drawing).into_iter().max().unwrap_or_default();
        live.max(self.next_id.saturating_sub(1))
    }

    /// Go on behind the highest of the ids `in_use` that this app gives.
    fn pass(&mut self, in_use: impl IntoIterator<Item = u64>) {
        let (first, end) = self.bounds();
        let highest = in_use
            .into_iter()
            .filter(|id| (first..end).contains(id))
            .max();
        let next = highest.map_or(first, |id| following(id, first, end));
        let given = self.range.is_some() && (first..end).contains(&self.next_id);
        self.next_id = if given { self.next_id.max(next) } else { next };
    }

    /// Current allocator cursor used to key immutable transaction previews.
    /// Reading it never consumes an identity.
    pub const fn cursor(&self) -> u64 {
        self.next_id
    }

    /// The next free reference name for a new part of `kind` in `document`.
    pub fn generate_name(&mut self, document: &SchematicDocument, kind: ComponentType) -> String {
        self.next_name(document, kind.spice_prefix())
    }

    /// The next free name that starts with `prefix`.
    ///
    /// A number written by a rename or an import counts as used, so the next
    /// name follows the highest one present, and a name already present in
    /// any letter case is never handed out again.
    fn next_name(&mut self, document: &SchematicDocument, prefix: &str) -> String {
        let highest = document
            .components
            .iter()
            .filter_map(|component| numbered_name(&component.name))
            .filter(|(letters, _)| letters.eq_ignore_ascii_case(prefix))
            .map(|(_, number)| number)
            .max()
            .unwrap_or(0);
        self.next_name_after(prefix, highest, |candidate| {
            document
                .components
                .iter()
                .any(|component| component.name.trim().eq_ignore_ascii_case(candidate))
        })
    }

    /// [`Self::next_name`] in a drawing whose highest number after `prefix`
    /// is `highest`; `taken` says whether a part there has a name.
    fn next_name_after(
        &mut self,
        prefix: &str,
        highest: u32,
        taken: impl Fn(&str) -> bool,
    ) -> String {
        if prefix.is_empty() {
            return String::new();
        }
        self.record_component_number(prefix, highest);
        let counter = self.counter(prefix);
        loop {
            *counter = counter.saturating_add(1);
            let candidate = format!("{prefix}{counter}");
            if !taken(&candidate) || *counter == u32::MAX {
                return candidate;
            }
        }
    }

    fn counter(&mut self, prefix: &str) -> &mut u32 {
        let prefix = prefix.to_ascii_uppercase();
        self.component_counters.entry(prefix).or_insert(0)
    }

    pub fn record_component_number(&mut self, prefix: &str, number: u32) {
        let counter = self.counter(prefix);
        *counter = (*counter).max(number);
    }

    pub fn commit_array(&mut self, document: &SchematicDocument, next_id: u64) {
        self.next_id = next_id;
        self.count_reference_names(document);
    }

    /// Count the number of every part's name in `document` as used, so none
    /// is given again while some of the parts are out of reach.
    pub fn count_reference_names(&mut self, document: &SchematicDocument) {
        for component in &document.components {
            if let Some((prefix, number)) = numbered_name(&component.name) {
                self.record_component_number(prefix, number);
            }
        }
    }

    /// Rebuild allocation state and repair live object identities after loading.
    /// Returns the original number of electrical topology invalidations.
    pub fn recalculate(&mut self, document: &mut SchematicDocument) -> u64 {
        let mut topology_changes = 0;
        self.pass(live_ids(document));

        // Repair duplicate component IDs left behind by earlier counter
        // collisions: later duplicates get fresh IDs. Their wire
        // connections were ambiguous (keyed by the shared ID) and stay
        // with the first occurrence.
        let mut seen = std::collections::HashSet::with_capacity(document.components.len());
        let duplicates: Vec<usize> = document
            .components
            .iter()
            .enumerate()
            .filter(|(_, component)| !seen.insert(component.id))
            .map(|(index, _)| index)
            .collect();
        for index in duplicates {
            document.components[index].id = self.allocate(document);
        }

        // Repair duplicate live wire IDs as well. Wire operations are keyed by
        // ID, so keeping duplicates would make edits apply inconsistently.
        let mut seen = HashSet::with_capacity(document.wires.len());
        let duplicates: Vec<usize> = document
            .wires
            .iter()
            .enumerate()
            .filter(|(_, wire)| !seen.insert(wire.id))
            .map(|(index, _)| index)
            .collect();
        if !duplicates.is_empty() {
            for index in duplicates {
                document.wires[index].id = self.allocate(document);
            }
            topology_changes += 1;
        }

        // Every sheet of a cell view lives in this one document and shares its
        // coordinates, so two junction records at one position can be dots on
        // two sheets. Neither may be dropped here: this repair runs on every
        // undo and redo and cannot see which sheet holds which record, and a
        // dropped dot disconnects the crossing it marked. Two records at one
        // point on the same sheet still mean one junction, and the sheet's
        // next junction maintenance rebuilds its dots. Repair duplicate IDs
        // only, so ID-based removal can never remove two markers at once.
        let junction_count_before_repair = document.junctions.len();
        let mut seen_ids = HashSet::with_capacity(document.junctions.len());
        let duplicate_junction_ids: Vec<usize> = document
            .junctions
            .iter()
            .enumerate()
            .filter(|(_, junction)| !seen_ids.insert(junction.id))
            .map(|(index, _)| index)
            .collect();
        let junctions_repaired = document.junctions.len() != junction_count_before_repair
            || !duplicate_junction_ids.is_empty();
        for index in duplicate_junction_ids {
            let replacement_id = self.allocate(document);
            document.junctions[index].id = replacement_id;
        }
        if junctions_repaired {
            topology_changes += 1;
        }

        // Net labels are edited and selected by stable ID. Components, wires,
        // and junctions are retained first in the document-wide namespace;
        // repair colliding labels and later label duplicates deterministically.
        let mut occupied_label_ids: HashSet<u64> = document
            .components
            .iter()
            .map(|item| item.id)
            .chain(document.wires.iter().map(|item| item.id))
            .chain(document.junctions.iter().map(|item| item.id))
            .collect();
        let mut seen_label_ids = HashSet::with_capacity(document.net_labels.len());
        let colliding_label_ids: Vec<usize> = document
            .net_labels
            .iter()
            .enumerate()
            .filter(|(_, label)| {
                !seen_label_ids.insert(label.id) || occupied_label_ids.contains(&label.id)
            })
            .map(|(index, _)| index)
            .collect();
        if !colliding_label_ids.is_empty() {
            for index in colliding_label_ids {
                let replacement = self.allocate(document);
                document.net_labels[index].id = replacement;
                occupied_label_ids.insert(replacement);
            }
            topology_changes += 1;
        }

        // Bus and tap IDs share the document-wide identity namespace. Repair
        // collisions with legacy object IDs and update tap ownership when the
        // first occurrence of a bus ID is reassigned.
        let mut occupied_ids: HashSet<u64> = document
            .components
            .iter()
            .map(|item| item.id)
            .chain(document.wires.iter().map(|item| item.id))
            .chain(document.junctions.iter().map(|item| item.id))
            .chain(document.net_labels.iter().map(|item| item.id))
            .collect();
        let mut seen_bus_ids = HashSet::with_capacity(document.buses.len());
        let mut bus_id_remap = HashMap::new();
        let mut bus_ids_repaired = false;
        for index in 0..document.buses.len() {
            let old_id = document.buses[index].id;
            let first_bus_with_id = seen_bus_ids.insert(old_id);
            if occupied_ids.insert(old_id) {
                continue;
            }
            let replacement = self.allocate(document);
            occupied_ids.insert(replacement);
            document.buses[index].id = replacement;
            if first_bus_with_id {
                bus_id_remap.insert(old_id, replacement);
            }
            bus_ids_repaired = true;
        }
        for tap in &mut document.bus_taps {
            if let Some(replacement) = bus_id_remap.get(&tap.bus_id) {
                tap.bus_id = *replacement;
            }
        }

        for index in 0..document.bus_taps.len() {
            let id = document.bus_taps[index].id;
            if !occupied_ids.insert(id) {
                let replacement = self.allocate(document);
                occupied_ids.insert(replacement);
                document.bus_taps[index].id = replacement;
                bus_ids_repaired = true;
            }
        }
        if bus_ids_repaired {
            topology_changes += 1;
        }

        // Documentation IDs share the same stable document namespace but do
        // not alter electrical topology. Repair collisions deterministically.
        let mut occupied_ids: HashSet<u64> = document
            .components
            .iter()
            .map(|item| item.id)
            .chain(document.wires.iter().map(|item| item.id))
            .chain(document.junctions.iter().map(|item| item.id))
            .chain(document.net_labels.iter().map(|item| item.id))
            .chain(document.buses.iter().map(|item| item.id))
            .chain(document.bus_taps.iter().map(|item| item.id))
            .collect();
        for index in 0..document.design_notes.len() {
            let id = document.design_notes[index].id;
            if !occupied_ids.insert(id) {
                let replacement = self.allocate(document);
                occupied_ids.insert(replacement);
                document.design_notes[index].id = replacement;
            }
        }
        for note in &mut document.design_notes {
            note.settle_text();
        }
        document.design_notes.retain(|note| !note.text.is_empty());

        for index in 0..document.documentation_shapes.len() {
            let id = document.documentation_shapes[index].id;
            if !occupied_ids.insert(id) {
                let replacement = self.allocate(document);
                occupied_ids.insert(replacement);
                document.documentation_shapes[index].id = replacement;
            }
        }
        for index in 0..document.probes.len() {
            let id = document.probes[index].id;
            if !occupied_ids.insert(id) {
                let replacement = self.allocate(document);
                occupied_ids.insert(replacement);
                document.probes[index].id = replacement;
            }
        }
        document.probes.retain(|probe| probe.validate().is_ok());

        // Rebuild component counters from existing component names
        self.component_counters.clear();
        self.count_reference_names(document);

        topology_changes
    }
}

/// The id behind `id`, or the first one again behind the last.
fn following(id: u64, first: u64, end: u64) -> u64 {
    id.checked_add(1).filter(|&id| id < end).unwrap_or(first)
}

/// Fresh ids and names for the many objects one step adds to a drawing. What
/// the drawing uses is gathered once: asked again for each object, a block
/// would take the time of its size multiplied by the drawing's.
pub(crate) struct FreshIdentities<'a> {
    identity: &'a mut SchematicIdentity,
    highest_id: u64,
    names: Option<NamesInUse>,
}

/// The names of the parts of a drawing, in capitals.
struct NamesInUse {
    all: FastSet<String>,
    /// The highest number after each prefix.
    highest: FastMap<String, u32>,
}

impl NamesInUse {
    fn of(document: &SchematicDocument) -> Self {
        let mut highest = FastMap::default();
        let parts = &document.components;
        for (prefix, number) in parts.iter().filter_map(|part| numbered_name(&part.name)) {
            let held = highest.entry(prefix.to_ascii_uppercase()).or_insert(0);
            *held = number.max(*held);
        }
        let all = parts.iter().map(|part| part.name.trim());
        Self {
            all: all.map(str::to_ascii_uppercase).collect(),
            highest,
        }
    }
}

impl<'a> FreshIdentities<'a> {
    pub(crate) fn of(identity: &'a mut SchematicIdentity, document: &SchematicDocument) -> Self {
        Self {
            identity,
            highest_id: live_ids(document).last().copied().unwrap_or(0),
            names: None,
        }
    }

    /// The next free id of `document`, the drawing this was made for with
    /// what the step has added to it.
    pub(crate) fn id(&mut self, document: &SchematicDocument) -> u64 {
        let highest = self.highest_id;
        self.identity
            .allocate_unless(|id| id <= highest && live_id_in_use(document, id))
    }

    /// The next free reference name for a copy of `part` in `document`, to
    /// which the step has added no part yet.
    pub(crate) fn name_of_copy(
        &mut self,
        document: &SchematicDocument,
        part: &Component,
    ) -> String {
        let names = (self.names).get_or_insert_with(|| NamesInUse::of(document));
        let prefix = part.name_prefix();
        let highest = names.highest.get(&prefix.to_ascii_uppercase());
        self.identity
            .next_name_after(&prefix, highest.copied().unwrap_or(0), |name| {
                names.all.contains(&name.to_ascii_uppercase())
            })
    }
}

/// The letters and the number of a reference name such as `R10` or `r10`.
fn numbered_name(name: &str) -> Option<(&str, u32)> {
    let name = name.trim();
    let end = name.find(|character: char| !character.is_ascii_alphabetic())?;
    let (letters, number) = name.split_at(end);
    let number = number.parse().ok()?;
    (!letters.is_empty()).then_some((letters, number))
}

pub(crate) fn live_id_in_use(document: &SchematicDocument, id: u64) -> bool {
    document.components.iter().any(|item| item.id == id)
        || document.wires.iter().any(|item| item.id == id)
        || document.junctions.iter().any(|item| item.id == id)
        || document.net_labels.iter().any(|item| item.id == id)
        || document.buses.iter().any(|item| item.id == id)
        || document.bus_taps.iter().any(|item| item.id == id)
        || document.design_notes.iter().any(|item| item.id == id)
        || document
            .documentation_shapes
            .iter()
            .any(|item| item.id == id)
        || document.probes.iter().any(|item| item.id == id)
}

/// Every id [`live_id_in_use`] reports in use, sorted.
pub(crate) fn live_ids(document: &SchematicDocument) -> Vec<u64> {
    let mut ids = document
        .components
        .iter()
        .map(|item| item.id)
        .chain(document.wires.iter().map(|item| item.id))
        .chain(document.junctions.iter().map(|item| item.id))
        .chain(document.net_labels.iter().map(|item| item.id))
        .chain(document.buses.iter().map(|item| item.id))
        .chain(document.bus_taps.iter().map(|item| item.id))
        .chain(document.design_notes.iter().map(|item| item.id))
        .chain(document.documentation_shapes.iter().map(|item| item.id))
        .chain(document.probes.iter().map(|item| item.id))
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

#[cfg(test)]
mod tests {
    use super::super::{
        component_edit::{ComponentPlacement, add_component},
        rotation::Rotation,
    };
    use super::*;
    use rspice_design_model::Point;

    fn place_resistor(document: &mut SchematicDocument, identity: &mut SchematicIdentity) -> u64 {
        add_component(
            document,
            identity,
            ComponentType::Resistor,
            ComponentPlacement {
                position: Point::origin(),
                rotation: Rotation::R0,
                mirror_h: false,
            },
            None,
        )
    }

    /// A note read from a file keeps its text whatever its lines hold, its
    /// ends trimmed and its line ends one kind; only a blank one goes. The
    /// check of the drawing names the line the netlist cannot take.
    #[test]
    fn a_directive_note_with_a_line_the_run_refuses_keeps_its_text() {
        use crate::drc::{DrcLocation, DrcViolationType};
        use crate::schematic::design_note::{DesignNote, DesignNoteKind};

        let note = |id, text: &str| DesignNote {
            text: text.to_owned(),
            ..DesignNote::new(
                id,
                Point::new(40, 80),
                DesignNoteKind::SpiceDirective,
                ".param a=1",
            )
            .expect("a directive note")
        };
        let mut document = SchematicDocument {
            design_notes: vec![
                note(1, "* start\r\n.tran 1u 1m\r\n"),
                note(2, "+ b=2"),
                note(3, ".param c=3\n"),
                note(4, " \n"),
            ],
            ..SchematicDocument::default()
        };

        SchematicIdentity::default().repair_document(&mut document);

        let kept = document
            .design_notes
            .iter()
            .map(|note| (note.id, note.text.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            kept,
            [(1, "* start\n.tran 1u 1m"), (2, "+ b=2"), (3, ".param c=3")]
        );
        let libraries = crate::library::LibraryCatalog::default();
        let views =
            std::collections::HashMap::from([("work/top/schematic".to_owned(), document.clone())]);
        let checked = crate::drc::run_live_check(
            &document,
            &rspice_design_model::cell_view::CellViewRef::new("work", "top", "schematic"),
            &crate::hierarchy::HierarchySource::from_workspace(&libraries, &views),
            &crate::drc::DrcConfig::default(),
        );
        let refused = checked
            .errors()
            .iter()
            .filter(|finding| finding.violation_type == DrcViolationType::RefusedDirective)
            .map(|finding| finding.message.as_str())
            .collect::<Vec<_>>();
        assert_eq!(refused.len(), 2, "{refused:?}");
        assert!(
            refused[0].starts_with("SPICE directive, line 2: "),
            "{refused:?}"
        );
        assert!(
            refused[1].starts_with("SPICE directive, line 1: "),
            "{refused:?}"
        );
        assert!(checked.errors().iter().all(|finding| {
            finding.violation_type != DrcViolationType::RefusedDirective
                || finding.location == DrcLocation::Point { x: 40.0, y: 80.0 }
        }));
    }

    /// Place R1 and R2, rename R2 to R10, then place eight more: the
    /// counter used to walk straight into R10 a second time. A renamed
    /// number counts as used, and no placement takes a name already there.
    #[test]
    fn a_new_part_never_takes_a_name_already_in_use() {
        let mut document = SchematicDocument::default();
        let mut identity = SchematicIdentity::default();
        place_resistor(&mut document, &mut identity);
        let second = place_resistor(&mut document, &mut identity);
        document
            .components
            .iter_mut()
            .find(|component| component.id == second)
            .expect("R2")
            .name = "R10".to_owned();

        for _ in 0..8 {
            place_resistor(&mut document, &mut identity);
        }

        let mut names: Vec<String> = document
            .components
            .iter()
            .map(|component| component.name.to_ascii_uppercase())
            .collect();
        names.sort();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count, "a name was handed out twice: {names:?}");
        assert_eq!(document.components.last().expect("placed").name, "R18");
    }

    /// A name written by hand in another case is still the same SPICE name.
    #[test]
    fn a_name_in_use_in_another_case_is_skipped() {
        let mut document = SchematicDocument::default();
        let mut identity = SchematicIdentity::default();
        let mut taken =
            super::super::component::Component::new(50, ComponentType::Resistor, Point::origin());
        taken.name = "r1".to_owned();
        document.components.push(taken);

        let id = place_resistor(&mut document, &mut identity);

        let placed = document
            .components
            .iter()
            .find(|component| component.id == id)
            .expect("placed");
        assert_eq!(placed.name, "R2");
    }
}
