//! What the steps of Undo keep, held once where it did not change from one
//! step to the next, and how much memory every step holds together.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use rspice_design_model::design_management::SheetId;
use serde::Serialize;

use super::automatic_nets::AutomaticNets;
use super::bus::{Bus, BusTap};
use super::change::DrawnObject;
use super::change::object::Drawn;
use super::component::Component;
use super::design_note::DesignNote;
use super::document::SchematicDocument;
use super::document_policy::SchematicDocumentPolicy;
use super::documentation_shape::DocumentationShape;
use super::history::{SchematicSnapshot, UndoSequence};
use super::net_label::{Junction, NetLabel};
use super::probe::SchematicProbe;
use super::wire::{Wire, WireConnection};
use crate::drc::DrcWaivers;
use crate::fast_hash::{FastMap, FastSet};

/// About how many bytes `value` holds: the length of its JSON, which counts
/// every string, list and number it owns.
pub fn held_bytes(value: &(impl Serialize + ?Sized)) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // A value JSON cannot spell is counted as far as it got.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

/// [`held_bytes`] of a value that is never stored, by its debug text.
pub fn spelled_bytes(value: &impl std::fmt::Debug) -> usize {
    struct Count(usize);
    impl std::fmt::Write for Count {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0 += text.len();
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = std::fmt::write(&mut count, format_args!("{value:?}"));
    count.0
}

#[derive(Debug)]
struct Object<T> {
    value: T,
    /// About what it holds in memory.
    bytes: usize,
}

/// A list a step keeps. Each object that did not change since the list it was
/// kept over is that list's own copy.
#[derive(Debug)]
pub struct Kept<T>(Arc<[Arc<Object<T>>]>);

impl<T> Clone for Kept<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// The objects [`Kept::changed`] changed, by where each was, beside what it
/// was, held so that nothing else comes to stand there, and what it became.
type ChangedObjects<T> = HashMap<*const Object<T>, (Arc<Object<T>>, Arc<Object<T>>)>;

/// The parts changed so far in a history's drawings.
#[derive(Default)]
pub struct ChangedParts(ChangedObjects<Component>);

impl<T: Clone + PartialEq> Kept<T> {
    /// Keep `objects` over an earlier list, telling an object that moved in
    /// the list by its `key`; `held` counts what one owns beside its own size.
    pub fn keep<K: Eq + Hash>(
        objects: Vec<T>,
        over: Option<&Self>,
        key: impl Fn(&T) -> K,
        held: impl Fn(&T) -> usize,
    ) -> Self {
        let earlier = over.map_or(&[][..], |over| &over.0);
        if let Some(over) = over
            && over.holds(&objects)
        {
            return over.clone();
        }
        let mut by_key: Option<HashMap<K, &Arc<Object<T>>>> = None;
        let kept = objects.into_iter().enumerate().map(|(at, value)| {
            let same = earlier
                .get(at)
                .filter(|earlier| earlier.value == value)
                .or_else(|| {
                    let by_key = by_key.get_or_insert_with(|| {
                        let keyed = earlier.iter().map(|earlier| (key(&earlier.value), earlier));
                        keyed.collect()
                    });
                    let earlier = by_key.get(&key(&value)).copied();
                    earlier.filter(|earlier| earlier.value == value)
                });
            same.map_or_else(
                || {
                    let bytes = std::mem::size_of::<Object<T>>() + held(&value);
                    Arc::new(Object { value, bytes })
                },
                Arc::clone,
            )
        });
        Self(kept.collect())
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.0.iter().map(|object| &object.value)
    }

    pub fn to_vec(&self) -> Vec<T> {
        self.iter().cloned().collect()
    }

    /// This list with `change` made to each object `picked` picks, or `None`
    /// where it has none. `made` holds each object changed so far beside what
    /// it became, so lists that shared one before go on sharing it.
    fn changed(
        &self,
        picked: impl Fn(&T) -> bool,
        change: impl Fn(&mut T),
        held: impl Fn(&T) -> usize,
        made: &mut ChangedObjects<T>,
    ) -> Option<Self> {
        if !self.iter().any(&picked) {
            return None;
        }
        let objects = self.0.iter().map(|object| {
            if !picked(&object.value) {
                return Arc::clone(object);
            }
            let (_, became) = made.entry(Arc::as_ptr(object)).or_insert_with(|| {
                let mut value = object.value.clone();
                change(&mut value);
                let bytes = std::mem::size_of::<Object<T>>() + held(&value);
                (Arc::clone(object), Arc::new(Object { value, bytes }))
            });
            Arc::clone(became)
        });
        Some(Self(objects.collect()))
    }

    /// Whether these are exactly `objects`, in their order.
    fn holds(&self, objects: &[T]) -> bool {
        self.0.len() == objects.len() && self.iter().eq(objects)
    }
}

/// What one step keeps, which can be counted alone or beside another.
pub trait Weighed {
    /// About what it holds in memory.
    fn bytes(&self) -> usize;
    /// About what it holds that `other` does not hold with it.
    fn bytes_beside(&self, other: &Self) -> usize;
}

impl<T> Weighed for Kept<T> {
    fn bytes(&self) -> usize {
        let objects = self.0.iter().map(|object| object.bytes).sum::<usize>();
        objects + std::mem::size_of_val(&*self.0)
    }

    fn bytes_beside(&self, other: &Self) -> usize {
        if Arc::ptr_eq(&self.0, &other.0) {
            return 0;
        }
        let mut others: Option<HashSet<*const Object<T>>> = None;
        let mut shared = |at: usize, object: &Arc<Object<T>>| {
            let there = other.0.get(at);
            there.is_some_and(|there| Arc::ptr_eq(there, object))
                || others
                    .get_or_insert_with(|| other.0.iter().map(Arc::as_ptr).collect())
                    .contains(&Arc::as_ptr(object))
        };
        let objects = self.0.iter().enumerate();
        let own = objects.filter(|(at, object)| !shared(*at, object));
        own.map(|(_, object)| object.bytes).sum::<usize>() + std::mem::size_of_val(&*self.0)
    }
}

/// A [`SchematicSnapshot`] as a step keeps it: what did not change since the
/// drawing it was kept over is held with it, so a step that changed one part
/// costs about that part.
#[derive(Debug, Clone)]
pub struct KeptDrawing {
    document_policy: SchematicDocumentPolicy,
    grid_size: i32,
    components: Kept<Component>,
    wires: Kept<Wire>,
    buses: Kept<Bus>,
    bus_taps: Kept<BusTap>,
    junctions: Kept<Junction>,
    net_labels: Kept<NetLabel>,
    design_notes: Kept<DesignNote>,
    documentation_shapes: Kept<DocumentationShape>,
    probes: Kept<SchematicProbe>,
    connections: Kept<WireConnection>,
    /// Each of these is one object.
    waivers: Kept<DrcWaivers>,
    automatic_nets: Kept<AutomaticNets>,
    sheet_assignments: Kept<BTreeMap<u64, SheetId>>,
}

impl KeptDrawing {
    pub fn keep(drawing: SchematicSnapshot, over: Option<&Self>) -> Self {
        macro_rules! keep {
            ($list:ident, $key:expr) => {
                Kept::keep(
                    drawing.$list,
                    over.map(|over| &over.$list),
                    $key,
                    held_bytes,
                )
            };
        }
        Self {
            document_policy: drawing.document_policy,
            grid_size: drawing.grid_size,
            components: keep!(components, |object| object.id),
            wires: keep!(wires, |object| object.id),
            buses: keep!(buses, |object| object.id),
            bus_taps: keep!(bus_taps, |object| object.id),
            junctions: keep!(junctions, |object| object.id),
            net_labels: keep!(net_labels, |object| object.id),
            design_notes: keep!(design_notes, |object| object.id),
            documentation_shapes: keep!(documentation_shapes, |object| object.id),
            probes: keep!(probes, |object| object.id),
            connections: keep!(connections, |end| (
                end.wire_id,
                end.point_index,
                end.component_id
            )),
            waivers: Kept::keep(
                vec![drawing.waivers],
                over.map(|over| &over.waivers),
                |_| (),
                spelled_bytes,
            ),
            automatic_nets: Kept::keep(
                vec![drawing.automatic_nets],
                over.map(|over| &over.automatic_nets),
                |_| (),
                held_bytes,
            ),
            sheet_assignments: Kept::keep(
                vec![drawing.sheet_assignments],
                over.map(|over| &over.sheet_assignments),
                |_| (),
                held_bytes,
            ),
        }
    }

    /// This drawing with `change` made to each part `picked` picks, or `None`
    /// where it has none; `made` as the drawings before it left it.
    pub fn with_parts_changed(
        &self,
        picked: impl Fn(&Component) -> bool,
        change: impl Fn(&mut Component),
        made: &mut ChangedParts,
    ) -> Option<Self> {
        let components = self
            .components
            .changed(picked, change, held_bytes, &mut made.0)?;
        Some(Self {
            components,
            ..self.clone()
        })
    }

    /// The drawing, as a copy of its own.
    pub fn snapshot(&self) -> SchematicSnapshot {
        SchematicSnapshot {
            document_policy: self.document_policy,
            grid_size: self.grid_size,
            components: self.components.to_vec(),
            wires: self.wires.to_vec(),
            buses: self.buses.to_vec(),
            bus_taps: self.bus_taps.to_vec(),
            junctions: self.junctions.to_vec(),
            net_labels: self.net_labels.to_vec(),
            design_notes: self.design_notes.to_vec(),
            documentation_shapes: self.documentation_shapes.to_vec(),
            probes: self.probes.to_vec(),
            connections: self.connections.to_vec(),
            waivers: self.waivers.iter().next().cloned().unwrap_or_default(),
            automatic_nets: self
                .automatic_nets
                .iter()
                .next()
                .cloned()
                .unwrap_or_default(),
            sheet_assignments: self
                .sheet_assignments
                .iter()
                .next()
                .cloned()
                .unwrap_or_default(),
        }
    }

    /// The objects with the `wanted` ids, as the step has them.
    pub(in crate::schematic) fn find(&self, wanted: &FastSet<u64>) -> FastMap<u64, DrawnObject> {
        fn add<T: Drawn>(
            kept: &Kept<T>,
            wanted: &FastSet<u64>,
            found: &mut FastMap<u64, DrawnObject>,
        ) {
            for object in kept.iter().filter(|object| wanted.contains(&object.id())) {
                found.insert(object.id(), object.clone().wrap());
            }
        }
        let mut found = FastMap::default();
        add(&self.components, wanted, &mut found);
        add(&self.wires, wanted, &mut found);
        add(&self.buses, wanted, &mut found);
        add(&self.bus_taps, wanted, &mut found);
        add(&self.junctions, wanted, &mut found);
        add(&self.net_labels, wanted, &mut found);
        add(&self.design_notes, wanted, &mut found);
        add(&self.documentation_shapes, wanted, &mut found);
        add(&self.probes, wanted, &mut found);
        found
    }

    /// [`SchematicSnapshot::holds_design_of`], without a copy.
    pub fn holds_design_of(&self, document: &SchematicDocument) -> bool {
        self.document_policy == document.document_policy
            && self.grid_size == document.grid_size
            && self.components.holds(&document.components)
            && self.wires.holds(&document.wires)
            && self.buses.holds(&document.buses)
            && self.bus_taps.holds(&document.bus_taps)
            && self.junctions.holds(&document.junctions)
            && self.net_labels.holds(&document.net_labels)
            && self.design_notes.holds(&document.design_notes)
            && self
                .documentation_shapes
                .holds(&document.documentation_shapes)
            && self.probes.holds(&document.probes)
            && self.waivers.iter().eq([&document.waivers])
    }
}

impl Weighed for KeptDrawing {
    fn bytes(&self) -> usize {
        self.components.bytes()
            + self.wires.bytes()
            + self.buses.bytes()
            + self.bus_taps.bytes()
            + self.junctions.bytes()
            + self.net_labels.bytes()
            + self.design_notes.bytes()
            + self.documentation_shapes.bytes()
            + self.probes.bytes()
            + self.connections.bytes()
            + self.waivers.bytes()
            + self.automatic_nets.bytes()
            + self.sheet_assignments.bytes()
    }

    fn bytes_beside(&self, other: &Self) -> usize {
        self.components.bytes_beside(&other.components)
            + self.wires.bytes_beside(&other.wires)
            + self.buses.bytes_beside(&other.buses)
            + self.bus_taps.bytes_beside(&other.bus_taps)
            + self.junctions.bytes_beside(&other.junctions)
            + self.net_labels.bytes_beside(&other.net_labels)
            + self.design_notes.bytes_beside(&other.design_notes)
            + self
                .documentation_shapes
                .bytes_beside(&other.documentation_shapes)
            + self.probes.bytes_beside(&other.probes)
            + self.connections.bytes_beside(&other.connections)
            + self.waivers.bytes_beside(&other.waivers)
            + self.automatic_nets.bytes_beside(&other.automatic_nets)
            + self
                .sheet_assignments
                .bytes_beside(&other.sheet_assignments)
    }
}

/// What one step keeps of one thing it restores.
#[derive(Debug, Clone, Copy)]
pub struct HeldStep {
    pub sequence: UndoSequence,
    /// About what it holds in memory by itself.
    pub whole: usize,
    /// The part of that the step before it in its chain does not hold too.
    pub apart: usize,
}

/// What every step every history holds keeps in memory, for the one limit
/// they have together.
#[derive(Debug, Default)]
pub struct HeldSteps {
    /// The steps of one thing on one stack, oldest first, which share what
    /// did not change from one to the next.
    chains: Vec<Vec<HeldStep>>,
}

impl HeldSteps {
    pub fn add(&mut self, chain: impl IntoIterator<Item = HeldStep>) {
        let chain = chain.into_iter().collect::<Vec<_>>();
        if !chain.is_empty() {
            self.chains.push(chain);
        }
    }

    /// About what they hold together.
    pub fn bytes(&self) -> usize {
        let chain = |chain: &Vec<HeldStep>| {
            chain[0].whole + chain[1..].iter().map(|step| step.apart).sum::<usize>()
        };
        self.chains.iter().map(chain).sum()
    }

    /// The step up to which every history forgets its own, the oldest first,
    /// so that the rest hold no more than `budget` bytes. `None` where they
    /// hold no more already. What one gesture recorded in several histories
    /// goes together, and the newest step stays whatever it holds.
    pub fn oldest_to_forget(&self, budget: usize) -> Option<UndoSequence> {
        let mut held = self.bytes();
        let steps = self.chains.iter().flatten().map(|step| step.sequence);
        let newest = steps.max()?;
        let mut oldest = self
            .chains
            .iter()
            .enumerate()
            .map(|(at, chain)| Reverse((chain[0].sequence, at, 0)))
            .collect::<BinaryHeap<_>>();
        let mut forgotten = None;
        while let Some(&Reverse((sequence, at, step))) = oldest.peek() {
            let next_step = forgotten != Some(sequence);
            if sequence == newest || (next_step && held <= budget) {
                break;
            }
            oldest.pop();
            forgotten = Some(sequence);
            let chain = &self.chains[at];
            held = held.saturating_sub(chain[step].whole);
            if let Some(next) = chain.get(step + 1) {
                held += next.whole.saturating_sub(next.apart);
                oldest.push(Reverse((next.sequence, at, step + 1)));
            }
        }
        forgotten
    }
}

#[cfg(test)]
mod tests {
    use super::super::component_type::ComponentType;
    use super::*;
    use rspice_design_model::Point;

    fn drawing(parts: i32) -> SchematicSnapshot {
        SchematicSnapshot::capture(&SchematicDocument {
            components: (0..parts)
                .map(|at| Component::new(at as u64, ComponentType::Resistor, Point::new(at, 0)))
                .collect(),
            ..SchematicDocument::default()
        })
    }

    /// A step that changed one part of a drawing holds that part and shares
    /// every other with the step before it, wherever in the list each sits.
    #[test]
    fn a_step_shares_what_did_not_change_with_the_one_before_it() {
        let before = KeptDrawing::keep(drawing(200), None);
        let mut renamed = drawing(200);
        renamed.components[7].name = "Rload".to_owned();
        renamed.components.remove(3);
        let after = KeptDrawing::keep(renamed.clone(), Some(&before));

        assert!(after.snapshot().is_equal(&renamed));
        assert!(before.snapshot().is_equal(&drawing(200)));
        let list = std::mem::size_of_val(&*after.components.0);
        assert_eq!(
            after.bytes_beside(&before),
            after.components.0[6].bytes + list,
            "one part and the list that names them all"
        );
        assert!(after.bytes_beside(&before) * 20 < after.bytes());
        let again = KeptDrawing::keep(renamed, Some(&after));
        assert_eq!(again.bytes_beside(&after), 0);
    }

    /// The oldest steps go first whichever history holds them, and those of
    /// one gesture together. What a step shares with a forgotten one before
    /// it is its own from then on.
    #[test]
    fn the_oldest_steps_go_first_until_the_rest_fit() {
        let step = |sequence, whole, apart| HeldStep {
            sequence,
            whole,
            apart,
        };
        let mut steps = HeldSteps::default();
        steps.add([step(1, 100, 100), step(4, 101, 2), step(6, 102, 3)]);
        steps.add([step(2, 10, 10), step(4, 10, 10)]);
        steps.add([step(3, 5, 5)]);
        steps.add([]);
        assert_eq!(steps.bytes(), 105 + 20 + 5);
        assert_eq!(steps.oldest_to_forget(130), None);
        // Step 1 leaves the first chain holding 104.
        assert_eq!(steps.oldest_to_forget(129), Some(1));
        assert_eq!(steps.oldest_to_forget(128), Some(2));
        assert_eq!(steps.oldest_to_forget(118), Some(3));
        assert_eq!(steps.oldest_to_forget(113), Some(4), "both parts of it");
        assert_eq!(steps.oldest_to_forget(0), Some(4), "the newest stays");
        assert_eq!(HeldSteps::default().oldest_to_forget(0), None);
    }
}
