//! A drawing that somebody else draws on as well.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use rspice_design_model::Point;
use rspice_design_model::design_management::SheetId;

use super::super::automatic_nets::AutomaticNets;
use super::super::change::{
    Change, Conflict, Drawing, DrawingView, DrawnObject, ObjectChange, Pages, Placed,
    objects_between,
};
use super::super::component_references::prepare_component_renames;
use super::super::document::SchematicDocument;
use super::Schematic;
use crate::fast_hash::{FastMap, FastSet};

impl Schematic {
    /// Give new objects ids from `range`, from `next` on, while others draw
    /// too; or any free one again.
    pub fn give_ids_from(&mut self, range: Option<Range<u64>>, next: u64) {
        self.identity.give_ids_from(range, next, &self.document);
    }

    pub fn gives_ids_from(&self, range: Option<&Range<u64>>) -> bool {
        self.identity.range() == range
    }

    /// No object of the drawing has a higher id, and none that it had.
    pub fn highest_id(&self) -> u64 {
        self.identity.highest_id(&self.document)
    }

    /// Put in what somebody else did, whole or not at all. It is no step of
    /// this history, and none of its steps takes it back.
    pub fn take_in(&mut self, change: &Change, pages: &mut Pages) -> Result<(), Conflict> {
        change.check(DrawingView {
            document: &self.document,
            pages,
        })?;
        let _ = self.name_current();
        change.put(&mut self.document, pages);
        self.changed_by_somebody_else(change);
        Ok(())
    }

    /// The objects that the operation under way has changed or taken away so
    /// far, with the wires that moved along.
    pub fn being_changed(&self) -> Vec<u64> {
        let Some(found) = self.history.found() else {
            return Vec::new();
        };
        let pages = Pages::new();
        objects_between(found.into(), self.document().into(), &pages, &pages)
            .into_iter()
            .filter(|one| one.before.is_some())
            .map(|one| one.id)
            .collect()
    }

    /// [`Self::take_in`] for whoever decides what the drawing is: a new part
    /// or net whose name somebody else was first to give gets the next free
    /// one, and `upkeep` does what every edit of the drawing ends with, such
    /// as [`Self::settle_dots`]. Returns what came of the change.
    pub fn decide_on(
        &mut self,
        change: &Change,
        pages: &mut Pages,
        upkeep: impl FnOnce(&mut Self, &mut Pages),
    ) -> Result<Change, Conflict> {
        let mut change = change.clone();
        change.number_nets_for(&self.document);
        change.check(DrawingView {
            document: &self.document,
            pages,
        })?;
        let _ = self.name_current();
        let before = Drawing {
            document: self.document().clone(),
            pages: pages.clone(),
        };
        change.put(&mut self.document, pages);
        self.settle_names(&change.newly_named().collect(), |_| true);
        upkeep(self, pages);
        let done = Change::between(
            before.view(),
            DrawingView {
                document: &self.document,
                pages,
            },
        );
        self.changed_by_somebody_else(&done);
        Ok(done)
    }

    fn changed_by_somebody_else(&mut self, change: &Change) {
        self.history.committed.take_in(change, &self.document);
        self.content_version = self.content_version.wrapping_add(1);
        self.invalidate_topology();
        self.stand_unnamed();
    }

    /// What others did since the counters stood at `content` and `topology`
    /// is of no concern to what was begun here.
    pub fn pass_over(&mut self, content: u64, topology: u64) {
        let passed = &mut self.by_others;
        passed.content += self.content_version.wrapping_sub(content);
        passed.topology += self.topology_version.wrapping_sub(topology);
    }

    /// The same for the revision of the drawing's pages, which moved by
    /// `pages`.
    pub fn pass_over_pages(&mut self, pages: u64) {
        self.by_others.pages += pages;
    }

    /// Keep where the pins are of the parts whose symbol only a library has, so
    /// that a step taken back leaves what somebody else drew to one of those.
    /// `terminals` are the pins of all parts.
    pub fn know_pins(&mut self, terminals: &[(u64, Point)]) {
        let mut pins: FastMap<u64, Vec<Point>> = FastMap::default();
        for &(part, pin) in terminals {
            pins.entry(part).or_default().push(pin);
        }
        for part in &self.document.components {
            let own = part.terminal_positions().into_iter().map(|(_, pin)| pin);
            let Some(there) = pins.get_mut(&part.id) else {
                continue;
            };
            if own.eq(there.iter().copied()) {
                pins.remove(&part.id);
                continue;
            }
            for pin in there {
                *pin = part.untransform_point(Point::new(
                    pin.x.saturating_sub(part.pos.x),
                    pin.y.saturating_sub(part.pos.y),
                ));
            }
        }
        self.history.committed.know_pins(pins);
    }

    /// Take away the dots that mark no meeting of wires any more, on the pages
    /// that `change` is about, and with `automatic` mark every new one.
    pub fn settle_dots(&mut self, change: &Change, pages: &mut Pages, automatic: bool) {
        let mut new = Vec::new();
        let mut gone = Vec::new();
        self.on_each_page(change, pages, |drawing, page| {
            let dots = |drawing: &Self| -> FastSet<u64> {
                (drawing.document.junctions.iter())
                    .map(|dot| dot.id)
                    .collect()
            };
            let before = dots(drawing);
            if automatic {
                drawing.update_wire_junctions();
            } else {
                drawing.remove_orphan_junctions();
            }
            let now = dots(drawing);
            gone.extend(before.difference(&now).copied());
            if let Some(page) = page {
                new.extend(now.difference(&before).map(|dot| (*dot, page)));
            }
        });
        pages.retain(|id, _| !gone.contains(id));
        pages.extend(new);
    }

    /// Do `work` with each page that `change` is about, while the drawing
    /// holds nothing of the others.
    fn on_each_page(
        &mut self,
        change: &Change,
        pages: &Pages,
        mut work: impl FnMut(&mut Self, Option<SheetId>),
    ) {
        if pages.is_empty() {
            work(self, None);
            return;
        }
        let about: BTreeSet<Option<SheetId>> = (change.objects().iter())
            .flat_map(|one| {
                let now = pages.get(&one.id).copied();
                let then = (one.before.as_ref()).map(|placed| placed.page.or(now));
                [then, one.after.as_ref().map(|_| now)]
            })
            .flatten()
            .collect();
        for page in about {
            let others = self.take_hidden_wire_topology(|id| pages.get(&id).copied() != page);
            work(self, page);
            others.restore(self);
        }
    }

    pub(super) fn part_names(&self) -> FastMap<u64, String> {
        (self.document.components.iter())
            .map(|part| (part.id, part.name.clone()))
            .collect()
    }

    /// Finish a step that was taken back or made again after others drew: a
    /// part that comes back under a name that one of theirs has by now gets
    /// the next free one. `names` are those from before the step.
    pub(super) fn settle_step_beside_others(
        &mut self,
        names: &FastMap<u64, String>,
        others: &FastSet<u64>,
        undone: bool,
    ) {
        let back = (self.document.components.iter())
            .filter(|part| names.get(&part.id) != Some(&part.name))
            .map(|part| part.id)
            .collect();
        if let Some(renamed) = self.settle_names(&back, |id| others.contains(&id)) {
            self.history.committed.note_after_the_step(&renamed, undone);
            self.invalidate_topology();
            self.stand_unnamed();
        }
        self.history.committed.drop_empty_steps(&self.document);
    }

    /// Give each part of `parts` whose name another part has the next free
    /// one. `counts` says whose names are taken.
    fn settle_names(
        &mut self,
        parts: &FastSet<u64>,
        counts: impl Fn(u64) -> bool,
    ) -> Option<Change> {
        if parts.is_empty() {
            return None;
        }
        let key = |name: &str| name.trim().to_ascii_lowercase();
        let mut taken: FastSet<String> = (self.document.components.iter())
            .filter(|part| !parts.contains(&part.id) && counts(part.id))
            .map(|part| key(&part.name))
            .collect();
        let mut renamed = BTreeMap::new();
        let mut before = Vec::new();
        for at in 0..self.document.components.len() {
            let part = &self.document.components[at];
            if !parts.contains(&part.id)
                || part.kind.spice_prefix().is_empty()
                || part.name.trim().is_empty()
                || taken.insert(key(&part.name))
            {
                continue;
            }
            before.push(part.clone());
            let (id, kind) = (part.id, part.kind);
            let name = self.identity.generate_name(&self.document, kind);
            taken.insert(key(&name));
            self.document.components[at].name.clone_from(&name);
            renamed.insert(id, name);
        }
        if renamed.is_empty() {
            return None;
        }
        self.follow_new_names(parts, &before, &renamed);
        let now: FastMap<u64, _> = (self.document.components.iter())
            .map(|part| (part.id, part))
            .collect();
        let placed = |part| Placed {
            object: DrawnObject::Component(Box::new(part)),
            page: None,
        };
        let changes = (before.into_iter())
            .filter_map(|part| {
                let after = (*now.get(&part.id)?).clone();
                let id = part.id;
                Some(ObjectChange::new(
                    id,
                    Some(placed(part)),
                    Some(placed(after)),
                ))
            })
            .collect();
        Some(Change::of_objects(changes))
    }

    /// What came with the renamed parts and names them follows: a coupling
    /// among the inductors of one pasted transformer.
    fn follow_new_names(
        &mut self,
        parts: &FastSet<u64>,
        before: &[super::super::component::Component],
        renamed: &BTreeMap<u64, String>,
    ) {
        let mut group: Vec<_> = (self.document.components.iter())
            .filter(|part| parts.contains(&part.id))
            .cloned()
            .collect();
        for part in &mut group {
            if let Some(before) = before.iter().find(|before| before.id == part.id) {
                part.name.clone_from(&before.name);
            }
        }
        let group = SchematicDocument {
            components: group,
            automatic_nets: AutomaticNets::default(),
            ..SchematicDocument::default()
        };
        // A text that cannot be read keeps the names it has.
        let Ok(followed) = prepare_component_renames(&group, renamed) else {
            return;
        };
        let mut followed: FastMap<u64, _> =
            followed.into_iter().map(|part| (part.id, part)).collect();
        for part in &mut self.document.components {
            if let Some(followed) = followed.remove(&part.id) {
                *part = followed;
            }
        }
    }
}
