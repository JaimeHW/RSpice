//! The circuit's code-model instances, and which of them have been written.
//!
//! Every digital edge is a timepoint of its own, and a timepoint asks four
//! questions of the code models: which are owed an evaluation, which have
//! state to commit, which requested a breakpoint, and which left a static
//! contribution. On a gate-level design a handful of instances answer yes and
//! thousands answer no, so asking all of them made one edge cost as much as
//! the design is large.
//!
//! [`XspiceInstances`] keeps one record that answers all four: the instances
//! written since they were last found at rest. An instance at rest answers no
//! to every question ([`at_rest`]), nothing but a write changes an answer, so
//! an instance outside the record need not be asked.
//!
//! The record is complete by construction. The list reads as a slice, and a
//! read registers nothing. There is no mutable view of the slice: the only
//! ways to reach an instance mutably are the methods here, and each registers
//! what it hands out. A new writer elsewhere in the crate either goes through
//! one of them or does not compile. Debug builds still compare the record with
//! a scan of every instance wherever it is read
//! ([`XspiceInstances::debug_assert_rest_is_settled`]).
//!
//! Going over the list with [`XspiceInstances::iter_mut`] registers every
//! instance, and the next accepted point then visits every one. That is right
//! where all of them are written, which is what building, binding and resuming
//! a circuit do. A path that runs once per step writes by index.
//!
//! The same methods save an instance's handle for the rollbacks open at the
//! time and note the write for the images taken before it; see [`images`].

mod images;
pub(crate) use images::{InstanceRollback, XspiceInstanceImage};
use images::{Journal, UndoLog};

use std::ops::{Deref, Index, IndexMut};
use std::slice::SliceIndex;

use crate::xspice::{SharedXspiceInstance, XspiceInstance};

/// A set of instance registration indices, walked in ascending order.
///
/// Registration order is the order every pass over the instances takes, and a
/// pass can add an instance ahead of itself: an event drained while one gate
/// is visited owes the gates it feeds an evaluation in the same pass when they
/// come later in the order. Hence a bitmap rather than a list: adding while
/// walking lands in order, adding twice is adding once, and nothing is sorted.
///
/// `levels[0]` holds one bit per index. A bit of each further level says
/// whether the word it stands for in the level below holds any, up to a level
/// of one word, so finding the next member reads a few words however far away
/// it is, and an empty set is found empty at once.
#[derive(Debug, Clone, Default)]
pub(crate) struct InstanceSet {
    levels: Vec<Vec<u64>>,
    capacity: usize,
}

impl InstanceSet {
    /// An empty set over the indices below `capacity`.
    pub(crate) fn new(capacity: usize) -> Self {
        let mut levels = Vec::new();
        let mut bits = capacity;
        while bits > 0 {
            let words = bits.div_ceil(64);
            levels.push(vec![0; words]);
            bits = if words == 1 { 0 } else { words };
        }
        Self { levels, capacity }
    }

    /// Empty the set and make it one over the indices below `capacity`.
    pub(crate) fn reset(&mut self, capacity: usize) {
        if self.capacity == capacity {
            self.clear();
        } else {
            *self = Self::new(capacity);
        }
    }

    /// How many instances the set is over, members or not.
    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub(crate) fn insert(&mut self, index: usize) {
        debug_assert!(index < self.capacity);
        let mut index = index;
        for level in &mut self.levels {
            let word = &mut level[index >> 6];
            let held = *word;
            *word = held | (1 << (index & 63));
            // The levels above already say this word holds a member.
            if held != 0 {
                return;
            }
            index >>= 6;
        }
    }

    #[inline]
    pub(crate) fn remove(&mut self, index: usize) {
        debug_assert!(index < self.capacity);
        let mut index = index;
        for level in &mut self.levels {
            let word = &mut level[index >> 6];
            *word &= !(1 << (index & 63));
            if *word != 0 {
                return;
            }
            index >>= 6;
        }
    }

    #[inline]
    pub(crate) fn contains(&self, index: usize) -> bool {
        self.levels
            .first()
            .and_then(|level| level.get(index >> 6))
            .is_some_and(|word| word & (1 << (index & 63)) != 0)
    }

    /// The first member at or after `from`.
    #[inline]
    pub(crate) fn next_from(&self, from: usize) -> Option<usize> {
        let mut index = from;
        for (depth, level) in self.levels.iter().enumerate() {
            let word = level.get(index >> 6).copied().unwrap_or(0) & (!0 << (index & 63));
            if word != 0 {
                let mut found = (index & !63) + word.trailing_zeros() as usize;
                for below in self.levels[..depth].iter().rev() {
                    found = (found << 6) + below[found].trailing_zeros() as usize;
                }
                return Some(found);
            }
            // Nothing in the rest of this word: look past it, a level up.
            index = (index >> 6) + 1;
        }
        None
    }

    /// Remove every member, at the cost of the words that hold one.
    pub(crate) fn clear(&mut self) {
        while let Some(index) = self.next_from(0) {
            let mut word = index >> 6;
            self.levels[0][word] = 0;
            for level in &mut self.levels[1..] {
                level[word >> 6] &= !(1 << (word & 63));
                if level[word >> 6] != 0 {
                    break;
                }
                word >>= 6;
            }
        }
    }

    /// Add every index below `count`.
    fn fill(&mut self, count: usize) {
        debug_assert!(count <= self.capacity);
        let mut bits = count;
        for level in &mut self.levels {
            level[..bits >> 6].fill(!0);
            if bits & 63 != 0 {
                level[bits >> 6] |= !(!0 << (bits & 63));
            }
            bits = bits.div_ceil(64);
        }
    }
}

/// Whether an instance has nothing to do at a timepoint no event reaches it
/// at: it is owed no evaluation, its commit would write back what it holds,
/// and it has neither a breakpoint request nor a static contribution to hand
/// over.
///
/// An instance the wave evaluates at every timepoint whatever its inputs do
/// ([`super::super::xspice_dispatch::XspiceEventDispatch::always_evaluated`])
/// is owed that evaluation by its place in that set, not by this record, so
/// its input flag, which nothing clears, does not count here.
fn at_rest(instance: &XspiceInstance) -> bool {
    let owed_evaluation = instance.event_inputs_dirty() && instance.supports_event_dirty_dispatch();
    instance.accept_timestep_is_noop()
        && !instance.has_requested_breakpoints()
        && !instance.has_static_deferred_contributions()
        && !owed_evaluation
}

/// The code-model instances of one circuit in registration order, with the
/// record of the written ones; see the module.
#[derive(Debug, Default)]
pub(crate) struct XspiceInstances {
    slots: Vec<SharedXspiceInstance>,
    /// Every instance written since it was last found at rest, and possibly
    /// some that are at rest again.
    written: InstanceSet,
    /// What the open rollbacks put back.
    undo: UndoLog,
    /// What a whole-circuit image has missed since it was taken.
    journal: Journal,
}

/// A copy is a list of its own: no rollback is open on it, and an image taken
/// of the original does not know what was written to it.
impl Clone for XspiceInstances {
    fn clone(&self) -> Self {
        let Self {
            slots,
            written,
            undo: _,
            journal: _,
        } = self;
        Self {
            slots: slots.clone(),
            written: written.clone(),
            undo: UndoLog::default(),
            journal: Journal::default(),
        }
    }
}

impl XspiceInstances {
    /// Register one more instance, behind the ones already here.
    pub(crate) fn push(&mut self, instance: SharedXspiceInstance) {
        let index = self.slots.len();
        self.slots.push(instance);
        if index < self.written.capacity() {
            self.written.insert(index);
        } else {
            // Doubled, so that building a circuit does not rebuild the record
            // once per instance. Every instance is written while it is built.
            self.written = InstanceSet::new(2 * self.slots.len());
            self.written.fill(self.slots.len());
        }
        self.journal.forget();
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut SharedXspiceInstance> {
        if index >= self.slots.len() {
            return None;
        }
        self.touch(index);
        Some(&mut self.slots[index])
    }

    /// Every instance, mutably. Registers all of them: see the module.
    pub(crate) fn iter_mut(&mut self) -> std::slice::IterMut<'_, SharedXspiceInstance> {
        self.touch_all();
        self.slots.iter_mut()
    }

    /// Put `image`, captured from the instance at `index` before a trial, back
    /// in its place. An instance the trial never wrote is still the one the
    /// image shares, and putting it back is no write.
    #[inline]
    pub(crate) fn restore(&mut self, index: usize, image: SharedXspiceInstance) {
        if !images::same_instance(&self.slots[index], &image) {
            self.touch(index);
        }
        self.slots[index].restore(image);
    }

    /// The first instance at or after `from` that may not be at rest.
    #[inline]
    pub(crate) fn next_written(&self, from: usize) -> Option<usize> {
        self.written.next_from(from)
    }

    /// Commit the state of every instance written since the last commit, and
    /// retire from the record the ones at rest.
    ///
    /// An instance is retired at the first commit that finds nothing to
    /// commit, so one that runs at every timepoint is never asked whether it
    /// is at rest, and one an event reached once is asked at the next point.
    pub(crate) fn accept_timestep(&mut self) {
        self.debug_assert_rest_is_settled();
        let mut from = 0;
        while let Some(index) = self.written.next_from(from) {
            from = index + 1;
            // Re-advancing an instance nothing evaluated since its last commit
            // writes the same bytes back and is not worth a copy.
            if !self.slots[index].accept_timestep_is_noop() {
                self[index].make_mut().accept_timestep();
            } else if at_rest(&self.slots[index]) {
                self.written.remove(index);
            }
        }
    }

    /// Debug-build comparison of the record with a scan of every instance:
    /// one outside it that is not at rest was written past the record.
    #[inline]
    pub(crate) fn debug_assert_rest_is_settled(&self) {
        #[cfg(debug_assertions)]
        for (index, instance) in self.slots.iter().enumerate() {
            assert!(
                self.written.contains(index) || at_rest(instance),
                "code-model instance '{}' was written without being registered: a pass over the \
                 written instances would skip it",
                instance.name
            );
        }
    }
}

impl From<Vec<SharedXspiceInstance>> for XspiceInstances {
    fn from(slots: Vec<SharedXspiceInstance>) -> Self {
        let mut written = InstanceSet::new(slots.len());
        written.fill(slots.len());
        Self {
            slots,
            written,
            undo: UndoLog::default(),
            journal: Journal::default(),
        }
    }
}

impl Deref for XspiceInstances {
    type Target = [SharedXspiceInstance];

    #[inline]
    fn deref(&self) -> &[SharedXspiceInstance] {
        &self.slots
    }
}

impl<I: SliceIndex<[SharedXspiceInstance]>> Index<I> for XspiceInstances {
    type Output = I::Output;

    #[inline]
    fn index(&self, index: I) -> &I::Output {
        &self.slots[index]
    }
}

impl IndexMut<usize> for XspiceInstances {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut SharedXspiceInstance {
        self.touch(index);
        &mut self.slots[index]
    }
}

impl<'a> IntoIterator for &'a XspiceInstances {
    type Item = &'a SharedXspiceInstance;
    type IntoIter = std::slice::Iter<'a, SharedXspiceInstance>;

    fn into_iter(self) -> Self::IntoIter {
        self.slots.iter()
    }
}

impl<'a> IntoIterator for &'a mut XspiceInstances {
    type Item = &'a mut SharedXspiceInstance;
    type IntoIter = std::slice::IterMut<'a, SharedXspiceInstance>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::circuit::CircuitData;
    use crate::xspice::{AnalysisType, DigitalValue, EventValue};
    use std::collections::BTreeSet;

    const NONE: [usize; 0] = [];

    fn members(set: &InstanceSet) -> Vec<usize> {
        let mut found = Vec::new();
        while let Some(index) = set.next_from(found.last().map_or(0, |last| last + 1)) {
            found.push(index);
        }
        found
    }

    /// Against an ordered set, over sizes that need one, two, three and four
    /// levels and that end on, before and past a word.
    #[test]
    fn a_set_holds_and_walks_what_an_ordered_set_does() {
        for capacity in [0, 1, 63, 64, 65, 4096, 4097, 262_144, 262_145] {
            let mut set = InstanceSet::new(capacity);
            let mut expected = BTreeSet::new();
            let mut draw = 12_345_u64;
            for _ in 0..3 {
                for _ in 0..if capacity == 0 { 0 } else { 300 } {
                    draw = draw
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    let index = (draw >> 33) as usize % capacity;
                    if draw >> 32 & 3 == 0 {
                        set.remove(index);
                        expected.remove(&index);
                    } else {
                        set.insert(index);
                        expected.insert(index);
                    }
                    assert_eq!(set.contains(index), expected.contains(&index));
                }
                assert_eq!(members(&set), Vec::from_iter(expected.iter().copied()));
                for from in [0, 1, 63, 64, capacity / 2, capacity, capacity + 1] {
                    assert_eq!(
                        set.next_from(from),
                        expected.range(from..).next().copied(),
                        "from {from} of {capacity}"
                    );
                }
                set.clear();
                expected.clear();
                assert!(set.levels.iter().flatten().all(|&word| word == 0));
            }
            for count in [0, 1, capacity / 2, capacity] {
                let count = count.min(capacity);
                set.fill(count);
                assert_eq!(members(&set), Vec::from_iter(0..count));
                set.reset(capacity);
            }
            set.reset(capacity + 1);
            assert_eq!(set.capacity(), capacity + 1);
            assert_eq!(set.next_from(0), None);
        }
    }

    /// `count` buffers on nets of their own, evaluated once and committed
    /// until every one is at rest.
    fn gates_at_rest(count: usize) -> CircuitData {
        let mut deck = String::from("* gates\nv1 vdd 0 1\nr1 vdd 0 1k\n.model g d_buffer\n");
        for gate in 0..count {
            deck.push_str(&format!("a{gate} in{gate} out{gate} g\n"));
        }
        deck.push_str(".end\n");
        let netlist = crate::Netlist::parse(&deck).expect("deck parses");
        let mut circuit = crate::engine::Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");
        settle(&mut circuit, 1.0e-9);
        for _ in 0..2 {
            circuit.accept_xspice_timestep();
        }
        assert_eq!(written(&circuit), NONE);
        circuit
    }

    fn settle(circuit: &mut CircuitData, time: crate::Value) {
        let solution = vec![0.0; circuit.num_nodes()];
        circuit
            .try_evaluate_xspice_with_analysis(time, 1.0e-9, &solution, AnalysisType::Transient)
            .expect("the gates settle");
    }

    fn written(circuit: &CircuitData) -> Vec<usize> {
        members(&circuit.xspice_instances.written)
    }

    /// What one edge costs is what it reaches: of many gates, the one it is
    /// wired to is evaluated, committed and retired, and no other is touched.
    #[test]
    fn an_event_registers_the_instance_it_reaches_and_no_other() {
        let mut circuit = gates_at_rest(200);
        let net = circuit.get_node_by_name("in130").expect("the gate's net");
        circuit.scheduler.xspice_event_queue.make_mut().schedule(
            2.0e-9,
            net,
            "out",
            "edge",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        settle(&mut circuit, 2.0e-9);
        assert_eq!(written(&circuit), [130]);
        circuit.accept_xspice_timestep();
        let times = |circuit: &CircuitData| -> Vec<crate::Value> {
            circuit
                .xspice_instances
                .iter()
                .map(|instance| instance.checkpoint_state().context.time)
                .collect()
        };
        for (gate, time) in times(&circuit).into_iter().enumerate() {
            assert_eq!(
                time,
                if gate == 130 { 2.0e-9 } else { 1.0e-9 },
                "gate {gate}"
            );
        }
        circuit.accept_xspice_timestep();
        assert_eq!(written(&circuit), NONE);
    }

    /// Reads register nothing, and every way there is to write registers what
    /// it hands out.
    #[test]
    fn every_way_to_write_an_instance_registers_it() {
        let circuit = gates_at_rest(3);
        let rest = &circuit.xspice_instances;
        let after = |write: &dyn Fn(&mut XspiceInstances)| {
            let mut instances = rest.clone();
            write(&mut instances);
            members(&instances.written)
        };
        assert_eq!(
            after(&|instances| {
                let _ = &instances[1];
                let _ = instances.get(2);
                let _ = instances.iter().count();
                instances.restore(1, rest[1].clone());
            }),
            NONE
        );
        assert_eq!(
            after(&|instances| {
                instances[1].make_mut();
            }),
            [1]
        );
        assert_eq!(
            after(&|instances| {
                instances.get_mut(2).expect("three gates").make_mut();
            }),
            [2]
        );
        assert_eq!(
            after(&|instances| {
                let mut image = rest[1].clone();
                image.make_mut().mark_event_inputs_dirty();
                instances.restore(1, image);
            }),
            [1]
        );
        assert_eq!(after(&|instances| drop(instances.iter_mut())), [0, 1, 2]);
        assert_eq!(after(&|instances| instances.push(rest[0].clone())), [3]);
        assert_eq!(
            after(&|instances| *instances = rest.to_vec().into()),
            [0, 1, 2]
        );
    }

    /// A writer that reaches an instance past the record would be skipped by
    /// the commit, and debug builds say so.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "was written without being registered")]
    fn a_commit_catches_a_write_past_the_record() {
        let mut circuit = gates_at_rest(3);
        circuit.xspice_instances.slots[1]
            .make_mut()
            .mark_event_inputs_dirty();
        circuit.accept_xspice_timestep();
    }

    /// The same writer would leave its instance unevaluated.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "is owed an evaluation the opening pass skips")]
    fn a_settle_catches_a_write_past_the_record() {
        let mut circuit = gates_at_rest(3);
        circuit.xspice_instances.slots[1]
            .make_mut()
            .mark_event_inputs_dirty();
        settle(&mut circuit, 2.0e-9);
    }
}
