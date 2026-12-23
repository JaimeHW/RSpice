//! Images of the code-model instances, at the cost of what was written.
//!
//! A timepoint takes several images of the instances: one of each attempted
//! step, one of each circuit trial and stamp probe, and one of the
//! acceptance. Each held a handle on every instance, so on a gate-level
//! design an edge that reached one gate counted thousands of references up
//! and down again.
//!
//! There are two kinds, because they live differently.
//!
//! A *rollback* spans one trial or one acceptance and is closed at its end,
//! inside whatever rollback was open before it. It holds no handles. While
//! one is open, the first write to an instance saves the handle it had
//! ([`UndoLog`]). Restoring puts the saved ones back; committing drops them,
//! or leaves them to the rollback around it. Every mutable access to the
//! instances goes through [`XspiceInstances::touch`], which is what saves.
//!
//! An [`XspiceInstanceImage`] is part of a whole-circuit snapshot, which its owner
//! may clone, keep past others, put back twice or drop unread. It therefore
//! holds a handle on every instance. Refilling one it took earlier replaces
//! only the handles of instances written since ([`Journal`]).

use std::sync::Arc;

use super::XspiceInstances;
use crate::xspice::{SharedXspiceInstance, XspiceInstance};

/// One rollback that has been opened and not closed.
#[derive(Debug)]
struct OpenRollback {
    id: u64,
    /// How many handles had been saved when it was opened.
    start: usize,
    /// Whether it leaves out the instances whose probes run on the live
    /// instance ([`crate::xspice::XspiceInstance::probes_on_live_instance`]).
    probe: bool,
}

/// An instance's handle as it was before the first write under a rollback.
#[derive(Debug)]
struct Saved {
    index: usize,
    /// What [`UndoLog::latest`] said of the instance before this.
    previous: usize,
    was: SharedXspiceInstance,
}

/// The handles the open rollbacks need to put back.
#[derive(Debug, Default)]
pub(super) struct UndoLog {
    /// Innermost last.
    open: Vec<OpenRollback>,
    /// In the order they were saved. An open rollback owns those from its
    /// `start` on, at most one per instance.
    saved: Vec<Saved>,
    /// Per instance, one past the place of its latest entry in `saved`, or 0.
    latest: Vec<usize>,
    /// The entries of the rollback being closed. Empty between calls, and
    /// kept for its room: a trial closes one or two a step.
    closing: Vec<Saved>,
    opened: u64,
}

/// Where the innermost of `open` that holds `instance` starts. A probe's
/// rollback does not hold one whose probes run on the live instance.
#[inline]
fn holder(open: &[OpenRollback], instance: &XspiceInstance) -> Option<usize> {
    open.iter()
        .rev()
        .find(|rollback| !(rollback.probe && instance.probes_on_live_instance()))
        .map(|rollback| rollback.start)
}

/// A rollback of the instances. Close it with
/// [`XspiceInstances::restore_rollback`] or
/// [`XspiceInstances::commit_rollback`]: left open, it would go on saving.
#[must_use]
#[derive(Debug)]
pub(crate) struct InstanceRollback {
    id: u64,
    /// Where each instance was, to check a restore against.
    #[cfg(debug_assertions)]
    were: Vec<usize>,
    #[cfg(debug_assertions)]
    closed: bool,
}

#[cfg(debug_assertions)]
impl Drop for InstanceRollback {
    fn drop(&mut self) {
        assert!(
            self.closed || std::thread::panicking(),
            "a rollback of the code-model instances was dropped without being closed"
        );
    }
}

/// Which instances were written, in order, for as far back as it goes.
#[derive(Debug, Default)]
pub(super) struct Journal {
    /// Tells this list of instances from a copy of it, which goes on to be
    /// written differently.
    list: Arc<()>,
    /// How many writes came before the first of `writes`.
    before: u64,
    writes: Vec<u32>,
}

impl Journal {
    fn note(&mut self, index: usize, instances: usize) {
        // An image older than this costs a full refill, which this many
        // writes have paid for.
        if self.writes.len() >= instances.max(1024) {
            self.forget();
        }
        self.writes.push(index as u32);
    }

    /// Every instance may have been written.
    pub(super) fn forget(&mut self) {
        self.before += self.writes.len() as u64 + 1;
        self.writes.clear();
    }

    fn now(&self) -> u64 {
        self.before + self.writes.len() as u64
    }

    /// The writes since `then`, if they are all still here.
    fn since(&self, list: &Arc<()>, then: u64) -> Option<&[u32]> {
        if !Arc::ptr_eq(list, &self.list) {
            return None;
        }
        let from = then.checked_sub(self.before)?;
        self.writes.get(from as usize..)
    }
}

/// A handle on every instance, as part of a whole-circuit snapshot.
#[derive(Debug, Clone)]
pub(crate) struct XspiceInstanceImage {
    /// `None` for an instance the image leaves out.
    slots: Vec<Option<SharedXspiceInstance>>,
    /// Whether it holds the instances whose probes run on the live instance.
    holds_live_probes: bool,
    /// The list it was taken of, and how much had been written to it.
    list: Arc<()>,
    taken: u64,
}

impl XspiceInstances {
    /// Record that the instance at `index` is about to be written.
    #[inline]
    pub(super) fn touch(&mut self, index: usize) {
        self.written.insert(index);
        self.journal.note(index, self.slots.len());
        if let Some(innermost) = self.undo.open.last()
            && self.undo.latest[index] <= innermost.start
        {
            self.save(index);
        }
    }

    /// [`Self::touch`] for every instance.
    pub(super) fn touch_all(&mut self) {
        self.written.fill(self.slots.len());
        self.journal.forget();
        if !self.undo.open.is_empty() {
            (0..self.slots.len()).for_each(|index| self.save(index));
        }
    }

    /// Save the handle at `index` if an open rollback holds the instance and
    /// has not saved it yet.
    fn save(&mut self, index: usize) {
        let slot = &self.slots[index];
        let undo = &mut self.undo;
        let previous = undo.latest[index];
        if holder(&undo.open, slot).is_some_and(|start| previous <= start) {
            undo.saved.push(Saved {
                index,
                previous,
                was: slot.clone(),
            });
            undo.latest[index] = undo.saved.len();
        }
    }

    /// Open a rollback of every instance, or of every one a transient probe
    /// does not run on the live instance.
    pub(crate) fn open_rollback(&mut self, probe: bool) -> InstanceRollback {
        let undo = &mut self.undo;
        undo.latest.resize(self.slots.len(), 0);
        undo.opened += 1;
        undo.open.push(OpenRollback {
            id: undo.opened,
            start: undo.saved.len(),
            probe,
        });
        InstanceRollback {
            id: undo.opened,
            #[cfg(debug_assertions)]
            were: self.addresses(),
            #[cfg(debug_assertions)]
            closed: false,
        }
    }

    /// Close `rollback`, returning it as it was opened and leaving the handles
    /// saved since in [`UndoLog::closing`]. One opened inside it and never
    /// closed is committed first.
    fn close(&mut self, rollback: &InstanceRollback) -> OpenRollback {
        assert!(
            self.undo.open.iter().any(|open| open.id == rollback.id),
            "a rollback is closed once, on the instances it was opened on"
        );
        loop {
            let undo = &mut self.undo;
            let innermost = undo.open.pop().expect("it was found open");
            undo.closing.extend(undo.saved.drain(innermost.start..));
            if innermost.id == rollback.id {
                return innermost;
            }
            self.hand_on_closing();
        }
    }

    /// [`Self::hand_on`] for all of [`UndoLog::closing`].
    fn hand_on_closing(&mut self) {
        while let Some(saved) = self.undo.closing.pop() {
            self.hand_on(saved);
        }
    }

    /// Leave `saved` to the rollback around the one just closed, unless there
    /// is none that holds the instance or it saved an earlier handle.
    fn hand_on(&mut self, saved: Saved) {
        let undo = &mut self.undo;
        let index = saved.index;
        undo.latest[index] = saved.previous;
        if holder(&undo.open, &saved.was).is_some_and(|start| saved.previous <= start) {
            undo.saved.push(saved);
            undo.latest[index] = undo.saved.len();
        }
    }

    /// Put every instance `rollback` holds back as it was when it was opened.
    pub(crate) fn restore_rollback(&mut self, rollback: InstanceRollback) {
        let closed = self.close(&rollback);
        // One entry per instance, so the order is of no account.
        while let Some(saved) = self.undo.closing.pop() {
            if closed.probe && saved.was.probes_on_live_instance() {
                self.hand_on(saved);
                continue;
            }
            let Saved {
                index,
                previous,
                was,
            } = saved;
            self.undo.latest[index] = previous;
            if !same_instance(&self.slots[index], &was) {
                self.written.insert(index);
                self.journal.note(index, self.slots.len());
            }
            self.slots[index].restore(was);
        }
        #[cfg(debug_assertions)]
        {
            let mut rollback = rollback;
            rollback.closed = true;
            for (index, (was, is)) in rollback.were.iter().zip(self.addresses()).enumerate() {
                assert!(
                    *was == is || (closed.probe && self.slots[index].probes_on_live_instance()),
                    "code-model instance '{}' was not put back",
                    self.slots[index].name
                );
            }
        }
    }

    /// Keep what was written since `rollback` was opened.
    pub(crate) fn commit_rollback(&mut self, rollback: InstanceRollback) {
        self.close(&rollback);
        self.hand_on_closing();
        #[cfg(debug_assertions)]
        {
            let mut rollback = rollback;
            rollback.closed = true;
        }
    }

    #[cfg(debug_assertions)]
    fn addresses(&self) -> Vec<usize> {
        self.slots
            .iter()
            .map(|slot| std::ptr::from_ref::<XspiceInstance>(slot) as usize)
            .collect()
    }

    /// A handle on every instance, leaving out the ones whose probes run on
    /// the live instance unless `hold_live_probes`.
    pub(crate) fn image(&self, hold_live_probes: bool) -> XspiceInstanceImage {
        XspiceInstanceImage {
            slots: self
                .slots
                .iter()
                .map(|slot| held(slot, hold_live_probes))
                .collect(),
            holds_live_probes: hold_live_probes,
            list: Arc::clone(&self.journal.list),
            taken: self.journal.now(),
        }
    }

    /// Make `image` what [`Self::image`] would return.
    pub(crate) fn refill(&self, image: &mut XspiceInstanceImage, hold_live_probes: bool) {
        let written = (image.holds_live_probes == hold_live_probes)
            .then(|| self.journal.since(&image.list, image.taken))
            .flatten()
            .filter(|written| written.len() < self.slots.len());
        if let Some(written) = written {
            for &index in written {
                let index = index as usize;
                image.slots[index] = held(&self.slots[index], hold_live_probes);
            }
        } else {
            image.slots.clear();
            image
                .slots
                .extend(self.slots.iter().map(|slot| held(slot, hold_live_probes)));
            image.holds_live_probes = hold_live_probes;
            if !Arc::ptr_eq(&image.list, &self.journal.list) {
                image.list = Arc::clone(&self.journal.list);
            }
        }
        image.taken = self.journal.now();
        #[cfg(debug_assertions)]
        for (slot, image) in self.slots.iter().zip(&image.slots) {
            let same = match image {
                Some(image) => same_instance(slot, image),
                None => !hold_live_probes && slot.probes_on_live_instance(),
            };
            assert!(
                same,
                "a refilled image holds code-model instance '{}' as it was before a write",
                slot.name
            );
        }
    }

    /// Put back every instance `image` holds.
    pub(crate) fn restore_image(&mut self, image: XspiceInstanceImage) {
        for (index, image) in image.slots.into_iter().enumerate() {
            if let Some(image) = image {
                self.restore(index, image);
            }
        }
    }
}

/// Whether two handles share one instance, so that neither was written since
/// one was cloned from the other.
#[inline]
pub(super) fn same_instance(left: &SharedXspiceInstance, right: &SharedXspiceInstance) -> bool {
    std::ptr::eq::<XspiceInstance>(&**left, &**right)
}

/// An image's entry for `slot`.
#[inline]
fn held(slot: &SharedXspiceInstance, hold_live_probes: bool) -> Option<SharedXspiceInstance> {
    (hold_live_probes || !slot.probes_on_live_instance()).then(|| slot.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::circuit::CircuitData;
    use crate::xspice::settle_cost;

    /// Gates, and between them DAC bridges, whose probes run on the live
    /// instance.
    fn instances() -> XspiceInstances {
        let mut deck = String::from("* images\nv1 vdd 0 1\nr1 vdd 0 1k\n");
        deck.push_str(".model gate d_buffer\n.model dac dac_bridge\n");
        for pair in 0..4 {
            deck.push_str(&format!("ag{pair} in{pair} out{pair} gate\n"));
            deck.push_str(&format!(
                "al{pair} [out{pair}] [level{pair}] dac\nrl{pair} level{pair} 0 1k\n"
            ));
        }
        deck.push_str(".end\n");
        let netlist = crate::Netlist::parse(&deck).expect("deck parses");
        let circuit: CircuitData = crate::engine::Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");
        let instances = circuit.xspice_instances.clone();
        let live = instances
            .iter()
            .filter(|slot| slot.probes_on_live_instance())
            .count();
        assert_eq!((instances.len(), live), (8, 4));
        instances
    }

    fn draw(state: &mut u64, below: usize) -> usize {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (*state >> 33) as usize % below
    }

    fn write(instances: &mut XspiceInstances, index: usize) {
        instances[index].make_mut().mark_event_inputs_dirty();
    }

    /// Nested rollbacks, opened, restored and committed at random with writes
    /// between, against a handle on every instance kept for each.
    #[test]
    fn a_rollback_puts_back_what_a_handle_on_every_instance_would() {
        let mut instances = instances();
        let mut open: Vec<(InstanceRollback, bool, Vec<SharedXspiceInstance>)> = Vec::new();
        let mut state = 7;
        let (mut restored, mut committed) = (0, 0);
        for _ in 0..20_000 {
            match draw(&mut state, 8) {
                0 if open.len() < 4 => {
                    let probe = draw(&mut state, 2) == 0;
                    let handles = instances.to_vec();
                    open.push((instances.open_rollback(probe), probe, handles));
                }
                1 => {
                    if let Some((rollback, probe, handles)) = open.pop() {
                        let before = instances.to_vec();
                        instances.restore_rollback(rollback);
                        for (index, slot) in instances.iter().enumerate() {
                            let left = probe && slot.probes_on_live_instance();
                            let expected = if left { &before } else { &handles };
                            assert!(same_instance(slot, &expected[index]), "instance {index}");
                        }
                        restored += 1;
                    }
                }
                2 => {
                    if let Some((rollback, ..)) = open.pop() {
                        let before = instances.to_vec();
                        instances.commit_rollback(rollback);
                        let kept = instances.iter().zip(&before);
                        assert!(kept.into_iter().all(|(slot, was)| same_instance(slot, was)));
                        committed += 1;
                    }
                }
                3 => {
                    let _ = instances.iter_mut().count();
                }
                _ => {
                    let index = draw(&mut state, instances.len());
                    write(&mut instances, index);
                }
            }
            if open.is_empty() {
                assert!(instances.undo.saved.is_empty());
                assert!(instances.undo.latest.iter().all(|&latest| latest == 0));
            }
        }
        assert!(restored > 500 && committed > 500, "{restored} {committed}");
        while let Some((rollback, ..)) = open.pop() {
            instances.commit_rollback(rollback);
        }
    }

    /// A rollback copies each instance the first time it is written and no
    /// other time, and once it is closed the writes after it copy nothing.
    #[test]
    fn a_closed_rollback_shares_no_instance() {
        let mut instances = instances();
        let closings: [fn(&mut XspiceInstances, InstanceRollback); 2] = [
            XspiceInstances::commit_rollback,
            XspiceInstances::restore_rollback,
        ];
        for close in closings {
            let outer = instances.open_rollback(false);
            write(&mut instances, 2);
            let inner = instances.open_rollback(false);
            settle_cost::reset();
            write(&mut instances, 2);
            write(&mut instances, 2);
            write(&mut instances, 4);
            assert_eq!(settle_cost::counts().instance_deep_copies, 2);
            close(&mut instances, inner);
            close(&mut instances, outer);
            settle_cost::reset();
            for index in 0..instances.len() {
                write(&mut instances, index);
            }
            assert_eq!(settle_cost::counts().instance_deep_copies, 0);
        }
    }

    /// A probe writes its live instances in place: nothing holds them unless
    /// a rollback around the probe does.
    #[test]
    fn a_probe_copies_no_live_instance_of_its_own() {
        let mut instances = instances();
        let live = (0..instances.len())
            .find(|&index| instances[..][index].probes_on_live_instance())
            .expect("the bridges probe live");
        for around in [false, true] {
            let outer = around.then(|| instances.open_rollback(false));
            let probe = instances.open_rollback(true);
            settle_cost::reset();
            write(&mut instances, live);
            assert_eq!(
                settle_cost::counts().instance_deep_copies,
                u64::from(around)
            );
            instances.restore_rollback(probe);
            if let Some(outer) = outer {
                instances.restore_rollback(outer);
            }
        }
    }

    /// Several images of one list and of a copy of it, refilled at random
    /// between writes: each refill leaves what a new image would hold.
    #[test]
    fn a_refilled_image_is_a_new_image() {
        let mut lists = [instances(), instances()];
        lists[1] = lists[0].clone();
        let mut images: Vec<_> = (0..4).map(|at| lists[0].image(at % 2 == 0)).collect();
        let mut state = 11;
        for _ in 0..20_000 {
            let list = draw(&mut state, 2);
            let list = &mut lists[list];
            match draw(&mut state, 8) {
                0 | 1 => {
                    let at = draw(&mut state, images.len());
                    let hold = draw(&mut state, 4) != 0;
                    list.refill(&mut images[at], hold);
                    let new = list.image(hold);
                    for (image, new) in images[at].slots.iter().zip(&new.slots) {
                        match (image, new) {
                            (Some(image), Some(new)) => assert!(same_instance(image, new)),
                            (None, None) => {}
                            _ => panic!("an image holds what a new one leaves out"),
                        }
                    }
                }
                2 => {
                    let at = draw(&mut state, images.len());
                    images[at] = images[(at + 1) % 4].clone();
                }
                3 => {
                    let at = draw(&mut state, images.len());
                    list.restore_image(images[at].clone());
                }
                4 => {
                    let _ = list.iter_mut().count();
                }
                _ => {
                    let index = draw(&mut state, list.len());
                    write(list, index);
                }
            }
        }
    }

    /// A rollback nobody closes would keep every later write's old handle.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "was dropped without being closed")]
    fn a_rollback_must_be_closed() {
        let mut instances = instances();
        drop(instances.open_rollback(false));
    }
}
