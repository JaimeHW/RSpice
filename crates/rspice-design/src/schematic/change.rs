//! What one step did to a drawing, so that it can be done to the drawing of
//! somebody who has another state of it.
//!
//! A change says of each object it is about how the object was found and how
//! it was left, and the page that it was on. It goes into a drawing in which
//! each of these objects is as it was found, or already as it was left, and
//! into no other: whoever was first has the object. It goes in whole or not
//! at all.
//!
//! What follows from the objects is not in it: the records of which wire ends
//! on which pin are made anew where the change arrives. The numbers of the
//! nets that nobody named do travel, because each app would otherwise count
//! them for itself; two people who number their nets never get in each
//! other's way.

pub(in crate::schematic) mod object;
mod order;

use std::collections::BTreeMap;

use rspice_design_model::design_management::SheetId;
use serde::{Deserialize, Serialize};

use object::{Drawn, Lists, ListsMut, kinds};
pub use object::{DrawnObject, Placed};
use order::Order;

use super::automatic_nets::NetChange;
use super::component_references::prepare_component_renames;
use super::component_type::ComponentType;
use super::document::SchematicDocument;
use super::document_policy::SchematicDocumentPolicy;
use super::history::SchematicSnapshot;
use crate::drc::DrcWaivers;
use crate::fast_hash::{FastMap, FastSet};

/// The page that each object of a drawing is on. Empty where the project does
/// not count the drawing's pages.
pub type Pages = BTreeMap<u64, SheetId>;

/// A drawing and its pages, as somebody has them.
#[derive(Debug, Clone, Default)]
pub struct Drawing {
    pub document: SchematicDocument,
    pub pages: Pages,
}

impl Drawing {
    pub const fn view(&self) -> DrawingView<'_> {
        DrawingView {
            document: &self.document,
            pages: &self.pages,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DrawingView<'a> {
    pub document: &'a SchematicDocument,
    pub pages: &'a Pages,
}

/// What a drawing says of itself and not of one of its objects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub policy: SchematicDocumentPolicy,
    pub grid_size: i32,
    pub waivers: DrcWaivers,
}

impl Settings {
    pub fn of(document: &SchematicDocument) -> Self {
        Self {
            policy: document.document_policy,
            grid_size: document.grid_size,
            waivers: document.waivers.clone(),
        }
    }

    fn are_those_of(&self, document: &SchematicDocument) -> bool {
        self.policy == document.document_policy
            && self.grid_size == document.grid_size
            && self.waivers == document.waivers
    }
}

/// One object as a change found it and as it left it; `None` where it was not
/// there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectChange {
    pub id: u64,
    pub before: Option<Placed>,
    pub after: Option<Placed>,
    /// Its place in the drawing's list, where it got a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    order: Option<Order>,
    /// Whoever drew it has another part of the same name, and left it so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shares_name: bool,
    /// This is what the host made of the reader's own change, such as a free
    /// name, and not something that somebody else did.
    #[serde(skip)]
    answered: bool,
}

impl ObjectChange {
    /// Whether it is about a port, which the symbol of the cell shows.
    pub fn is_about_a_port(&self) -> bool {
        (self.before.iter().chain(&self.after)).any(|placed| {
            matches!(&placed.object, DrawnObject::Component(part) if part.kind == ComponentType::Port)
        })
    }

    pub const fn new(id: u64, before: Option<Placed>, after: Option<Placed>) -> Self {
        Self {
            id,
            before,
            after,
            order: None,
            shares_name: false,
            answered: false,
        }
    }

    /// Whether somebody else did this.
    pub(super) const fn is_by_another(&self) -> bool {
        !self.answered
    }

    /// A dot marks where wires meet. It follows from them, so nobody has it
    /// for themselves.
    fn is_dot(&self) -> bool {
        (self.before.iter())
            .chain(&self.after)
            .all(|placed| matches!(placed.object, DrawnObject::Junction(_)))
    }
}

/// What one step did to a drawing. See the [module](self).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// Those that are gone, then the others in the order of the drawing, kind
    /// by kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    objects: Vec<ObjectChange>,
    /// The drawing's own settings before and after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<Box<(Settings, Settings)>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    nets: Vec<NetChange>,
    /// The highest number that any net was ever given.
    #[serde(default, skip_serializing_if = "is_zero")]
    nets_given: usize,
}

const fn is_zero(number: &usize) -> bool {
    *number == 0
}

/// Somebody else was first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    /// The objects that are not as the change found them.
    pub objects: Vec<u64>,
    /// The drawing's own settings are not as the change found them.
    pub settings: bool,
}

impl Change {
    /// What leads from `before` to `after`.
    pub fn between(before: DrawingView<'_>, after: DrawingView<'_>) -> Self {
        let (from, to) = (Lists::from(before.document), Lists::from(after.document));
        let mut objects = objects_between(from, to, before.pages, after.pages);
        note_shared_names(&mut objects, after.document);
        let (from, to) = (before.document, after.document);
        let nets = from.automatic_nets.changes_to(&to.automatic_nets);
        let given = to.automatic_nets.given();
        Self {
            objects,
            settings: (from.document_policy != to.document_policy
                || from.grid_size != to.grid_size
                || from.waivers != to.waivers)
                .then(|| Box::new((Settings::of(from), Settings::of(to)))),
            nets_given: if nets.is_empty() && given == from.automatic_nets.given() {
                0
            } else {
                given
            },
            nets,
        }
    }

    /// The change that did just this to these objects.
    pub fn of_objects(objects: Vec<ObjectChange>) -> Self {
        Self {
            objects,
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
            && self.settings.is_none()
            && self.nets.is_empty()
            && self.nets_given == 0
    }

    /// Let go of what is after the change as it was before.
    pub fn drop_unchanged(&mut self) {
        (self.objects).retain(|one| one.before != one.after || one.order.is_some());
        self.settings.take_if(|settings| settings.0 == settings.1);
    }

    /// The objects that the change is about, as `drawing` has them.
    pub fn found_in(&self, drawing: &SchematicDocument) -> FastMap<u64, DrawnObject> {
        Lists::from(drawing).find(&self.ids())
    }

    pub fn objects(&self) -> &[ObjectChange] {
        &self.objects
    }

    pub fn objects_mut(&mut self) -> &mut [ObjectChange] {
        &mut self.objects
    }

    pub fn settings(&self) -> Option<&(Settings, Settings)> {
        self.settings.as_deref()
    }

    pub fn settings_mut(&mut self) -> Option<&mut (Settings, Settings)> {
        self.settings.as_deref_mut()
    }

    fn ids(&self) -> FastSet<u64> {
        self.objects.iter().map(|object| object.id).collect()
    }

    /// Whether the change can go into this drawing.
    pub fn check(&self, drawing: DrawingView<'_>) -> Result<(), Conflict> {
        let lists = Lists::from(drawing.document);
        let current = lists.find(&self.ids());
        let mut conflict = Conflict::default();
        let mut buses_gone = FastSet::default();
        let mut buses_new = FastSet::default();
        let mut taps = FastSet::default();
        for change in &self.objects {
            let now = current.get(&change.id);
            let page = drawing.pages.get(&change.id).copied();
            let is = |placed: &Option<Placed>| match (now, placed) {
                (None, None) => true,
                (Some(now), Some(placed)) => {
                    *now == placed.object
                        && (page.is_none() || placed.page.is_none() || page == placed.page)
                }
                _ => false,
            };
            let only_its_order = change.before == change.after;
            let soft =
                change.is_dot() && now.is_none_or(|now| matches!(now, DrawnObject::Junction(_)));
            if !only_its_order && !soft && !is(&change.before) && !is(&change.after) {
                conflict.objects.push(change.id);
            }
            match (&change.before, &change.after) {
                (Some(before), None) if matches!(before.object, DrawnObject::Bus(_)) => {
                    buses_gone.insert(change.id);
                }
                (_, Some(after)) => match &after.object {
                    DrawnObject::Bus(_) => {
                        buses_new.insert(change.id);
                    }
                    DrawnObject::BusTap(_) => {
                        taps.insert(change.id);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        self.check_taps(lists, &buses_gone, &buses_new, &taps, &mut conflict);
        conflict.settings = self.settings.as_deref().is_some_and(|(before, after)| {
            !before.are_those_of(drawing.document) && !after.are_those_of(drawing.document)
        });
        if conflict.objects.is_empty() && !conflict.settings {
            Ok(())
        } else {
            conflict.objects.sort_unstable();
            conflict.objects.dedup();
            Err(conflict)
        }
    }

    /// A tap is nothing without its bus, so the bus has to be there with the
    /// change in, and none may go that somebody put a tap on.
    fn check_taps(
        &self,
        lists: Lists<'_>,
        buses_gone: &FastSet<u64>,
        buses_new: &FastSet<u64>,
        taps: &FastSet<u64>,
        conflict: &mut Conflict,
    ) {
        if !buses_gone.is_empty() {
            let changed = self.ids();
            let left_hanging = (lists.bus_taps.iter())
                .filter(|tap| buses_gone.contains(&tap.bus_id) && !changed.contains(&tap.id))
                .map(|tap| tap.bus_id);
            conflict.objects.extend(left_hanging);
        }
        if taps.is_empty() {
            return;
        }
        for change in &self.objects {
            let Some(DrawnObject::BusTap(tap)) = change.after.as_ref().map(|placed| &placed.object)
            else {
                continue;
            };
            let bus = tap.bus_id;
            let there = buses_new.contains(&bus)
                || (!buses_gone.contains(&bus) && lists.buses.iter().any(|held| held.id == bus));
            if !there {
                conflict.objects.push(change.id);
            }
        }
    }

    /// Put the change into a drawing, whole or not at all.
    pub fn apply(&self, drawing: &mut Drawing) -> Result<(), Conflict> {
        self.check(drawing.view())?;
        self.put(&mut drawing.document, &mut drawing.pages);
        Ok(())
    }

    /// Put the change into a drawing that [`Self::check`] let it into.
    pub(super) fn put(&self, document: &mut SchematicDocument, pages: &mut Pages) {
        self.put_objects(ListsMut::from(&mut *document), pages);
        if let Some((_, after)) = self.settings.as_deref() {
            document.document_policy = after.policy;
            document.grid_size = after.grid_size;
            document.waivers = after.waivers.clone();
        }
        document
            .automatic_nets
            .take_over(&self.nets, self.nets_given);
    }

    fn put_objects(&self, lists: ListsMut<'_>, pages: &mut Pages) {
        macro_rules! put {
            ($($kind:ident $variant:ident $list:ident,)+) => {
                $(put(lists.$list, &self.objects);)+
            };
        }
        kinds!(put);
        for change in &self.objects {
            let page = |placed: &Option<Placed>| placed.as_ref().and_then(|placed| placed.page);
            match page(&change.after) {
                Some(page) => {
                    pages.insert(change.id, page);
                }
                None if change.after.is_none() || page(&change.before).is_some() => {
                    pages.remove(&change.id);
                }
                None => {}
            }
        }
    }

    /// Do what the change did to a state of the drawing that is older than
    /// it, or that was drawn on since. What nobody else touched stays as it
    /// is there. Returns the objects that were not as the change found them,
    /// and that it moved or left where that state has none.
    pub(super) fn settle_into(&self, state: &mut SchematicSnapshot) -> Vec<u64> {
        let current = Lists::from(&*state).find(&self.ids());
        let mut contested = Vec::new();
        let mut settled = Vec::with_capacity(self.objects.len());
        for change in &self.objects {
            let now = current.get(&change.id).map(|object| Placed {
                object: object.clone(),
                page: state.sheet_assignments.get(&change.id).copied(),
            });
            if change.answered && now.is_none() {
                continue;
            }
            let mut left = change.after.clone();
            let found = change.before.as_ref();
            let as_found = now.as_ref().map(|now| &now.object) == found.map(|found| &found.object);
            if !as_found && let Some(after) = &change.after {
                let moved = found.is_none_or(|found| !found.object.stands_like(&after.object));
                if !change.answered && (now.is_none() || moved) {
                    contested.push(change.id);
                }
                if let (Some(now), Some(found)) = (&now, found) {
                    let mut kept = now.clone();
                    kept.object.take_over(&found.object, &after.object);
                    if found.page != after.page {
                        kept.page = after.page;
                    }
                    left = Some(kept);
                }
            }
            settled.push(ObjectChange {
                id: change.id,
                before: now,
                after: left,
                order: change.order,
                shares_name: false,
                answered: false,
            });
        }
        let settled = Self::of_objects(settled);
        let mut pages = std::mem::take(&mut state.sheet_assignments);
        settled.put_objects(ListsMut::from(&mut *state), &mut pages);
        state.sheet_assignments = pages;
        if let Some((before, after)) = self.settings.as_deref() {
            if before.policy != after.policy {
                state.document_policy = after.policy;
            }
            if before.grid_size != after.grid_size {
                state.grid_size = after.grid_size;
            }
            if before.waivers != after.waivers {
                state.waivers = after.waivers.clone();
            }
        }
        state.automatic_nets.take_over(&self.nets, self.nets_given);
        contested
    }

    /// Make this and the `later` change one, where nobody else drew between
    /// the two.
    pub(super) fn then(&mut self, later: &Self) {
        let mut at: FastMap<u64, usize> = (self.objects.iter().enumerate())
            .map(|(at, change)| (change.id, at))
            .collect();
        for change in &later.objects {
            if let Some(&at) = at.get(&change.id) {
                let earlier = &mut self.objects[at];
                earlier.after.clone_from(&change.after);
                earlier.order = change.order.or(earlier.order);
                earlier.answered &= change.answered;
            } else {
                at.insert(change.id, self.objects.len());
                self.objects.push(change.clone());
            }
        }
        self.objects
            .retain(|change| change.before != change.after || change.order.is_some());
        self.objects
            .retain(|change| change.before.is_some() || change.after.is_some());
        match (self.settings.as_deref_mut(), later.settings.as_deref()) {
            (Some((_, after)), Some((_, later))) => after.clone_from(later),
            (None, Some(_)) => self.settings.clone_from(&later.settings),
            (_, None) => {}
        }
        NetChange::then(&mut self.nets, &later.nets);
        self.nets_given = self.nets_given.max(later.nets_given);
    }

    /// Start from what became of the change before this one. That change was
    /// `asked` for, and `now` is the drawing with it in: a part in it can have
    /// got another name there, and a net another number.
    pub(super) fn follow(&mut self, asked: &Self, now: DrawingView<'_>) {
        let mine = self.ids();
        let common: FastSet<u64> = (asked.objects.iter())
            .map(|change| change.id)
            .filter(|id| mine.contains(id))
            .collect();
        if !common.is_empty() {
            let current = Lists::from(now.document).find(&common);
            let wanted: FastMap<u64, &Placed> = (asked.objects.iter())
                .filter_map(|change| Some((change.id, change.after.as_ref()?)))
                .collect();
            for change in &mut self.objects {
                let (Some(wanted), Some(got)) = (wanted.get(&change.id), current.get(&change.id))
                else {
                    continue;
                };
                if wanted.object == *got {
                    continue;
                }
                let Some(before) = change.before.as_mut().filter(|found| *found == *wanted) else {
                    continue;
                };
                before.object = got.clone();
                if let Some(after) = &mut change.after {
                    let left = std::mem::replace(&mut after.object, got.clone());
                    after.object.take_over(&wanted.object, &left);
                }
            }
        }
        for (from, to) in NetChange::renumbered(&asked.nets, &now.document.automatic_nets) {
            self.renumber_net(from, to);
        }
    }

    /// Note where this is only what the host made of the `asked` change. In
    /// the drawing `now`, such an object is as it was asked for, except for the
    /// names and numbers that the host gave.
    pub(super) fn answers(&mut self, asked: &Self, now: &SchematicDocument) {
        let told = Lists::from(now).find(&asked.ids());
        let asked = asked.with_names_of(&told, now);
        for change in &asked.objects {
            let wanted = change.after.as_ref().map(|placed| &placed.object);
            if let Some(told) = told.get(&change.id)
                && wanted == Some(told)
                && let Some(here) = self.objects.iter_mut().find(|here| here.id == change.id)
            {
                here.answered = here.before.is_some() && here.after.is_some();
            }
        }
    }

    /// This change with the names that its parts and nets have in the drawing
    /// `now`, of which `told` are the objects it is about.
    fn with_names_of(&self, told: &FastMap<u64, DrawnObject>, now: &SchematicDocument) -> Self {
        let mut named = self.clone();
        for (from, to) in NetChange::renumbered(&self.nets, &now.automatic_nets) {
            named.renumber_net(from, to);
        }
        let mut parts = Vec::new();
        let mut renamed = BTreeMap::new();
        for change in &self.objects {
            if let Some(Placed {
                object: DrawnObject::Component(part),
                ..
            }) = &change.after
            {
                if let Some(DrawnObject::Component(told)) = told.get(&part.id)
                    && told.name != part.name
                {
                    renamed.insert(part.id, told.name.clone());
                }
                parts.push((**part).clone());
            }
        }
        if renamed.is_empty() {
            return named;
        }
        let group = SchematicDocument {
            components: parts,
            ..SchematicDocument::default()
        };
        let mut parts: FastMap<u64, _> = (prepare_component_renames(&group, &renamed).ok())
            .into_iter()
            .flatten()
            .map(|part| (part.id, part))
            .collect();
        for change in &mut named.objects {
            if let (Some(after), Some(part)) = (&mut change.after, parts.remove(&change.id)) {
                after.object = DrawnObject::Component(Box::new(part));
            }
        }
        named
    }

    /// Take the numbers for the change's new nets that are free in `drawing`,
    /// where somebody else was first to give one of them. Returns each number
    /// that changed, with the one in its place.
    pub(super) fn number_nets_for(&mut self, drawing: &SchematicDocument) -> Vec<(usize, usize)> {
        let clashes = NetChange::clashes(&self.nets, &drawing.automatic_nets);
        for &(from, to) in &clashes {
            self.renumber_net(from, to);
        }
        clashes
    }

    /// Call the net with the number `from` by the number `to`.
    pub(super) fn renumber_net(&mut self, from: usize, to: usize) {
        if NetChange::renumber(&mut self.nets, from, to) {
            self.nets_given = self.nets_given.max(to);
        }
        let (from, to) = (format!("net{from}"), format!("net{to}"));
        for change in &mut self.objects {
            if let Some(DrawnObject::Probe(probe)) =
                change.after.as_mut().map(|placed| &mut placed.object)
            {
                probe.reference = with_name(&probe.reference, &from, &to);
                if let Some(expression) = &mut probe.source_expression {
                    *expression = with_name(expression, &from, &to);
                }
            }
        }
    }

    /// The parts that got a name in this change that nobody in the author's
    /// drawing had.
    pub(super) fn newly_named(&self) -> impl Iterator<Item = u64> + '_ {
        self.objects.iter().filter_map(|change| {
            let name = |placed: &Option<Placed>| match placed.as_ref().map(|placed| &placed.object)
            {
                Some(DrawnObject::Component(part)) => Some(part.name.clone()),
                _ => None,
            };
            let named = name(&change.after)?;
            (!change.shares_name && name(&change.before) != Some(named)).then_some(change.id)
        })
    }
}

/// `text` with the name `from` written as `to`, wherever it stands by itself.
fn with_name(text: &str, from: &str, to: &str) -> String {
    let within = |character: char| character.is_alphanumeric() || "_$.:#".contains(character);
    let mut written = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(from) {
        let end = at + from.len();
        let alone = !rest[..at].ends_with(within)
            && !(at == 0 && written.ends_with(within))
            && !rest[end..].starts_with(within);
        written.push_str(&rest[..at]);
        written.push_str(if alone { to } else { from });
        rest = &rest[end..];
    }
    written.push_str(rest);
    written
}

/// What leads from the objects of one document to those of another.
pub(super) fn objects_between(
    from: Lists<'_>,
    to: Lists<'_>,
    pages_before: &Pages,
    pages_after: &Pages,
) -> Vec<ObjectChange> {
    let mut objects = Vec::new();
    let pages_differ = pages_before != pages_after;
    let page_before = |id| pages_before.get(&id).copied();
    let page_after = |id| pages_after.get(&id).copied();
    macro_rules! compare {
        ($($kind:ident $variant:ident $list:ident,)+) => {
            $(compare(
                from.$list, to.$list, pages_differ, &page_before, &page_after, &mut objects,
            );)+
        };
    }
    kinds!(compare);
    objects
}

/// Note what leads from the list `before` to the list `after`.
fn compare<T: Drawn>(
    before: &[T],
    after: &[T],
    pages_differ: bool,
    page_before: &impl Fn(u64) -> Option<SheetId>,
    page_after: &impl Fn(u64) -> Option<SheetId>,
    out: &mut Vec<ObjectChange>,
) {
    let alike = |(before, after): &(&T, &T)| {
        before == after && (!pages_differ || page_before(before.id()) == page_after(after.id()))
    };
    let start = before.iter().zip(after).take_while(alike).count();
    let (was, is) = (&before[start..], &after[start..]);
    let end = (was.iter().rev().zip(is.iter().rev()))
        .take_while(alike)
        .count();
    let (was, is) = (&was[..was.len() - end], &is[..is.len() - end]);
    if was.is_empty() && is.is_empty() {
        return;
    }
    let mut places: FastMap<u64, usize> = (was.iter().enumerate())
        .map(|(at, object)| (object.id(), at))
        .collect();
    let stayed: Vec<Option<usize>> = is
        .iter()
        .map(|object| places.remove(&object.id()))
        .collect();
    let in_order = order::longest_rising(&stayed);
    let before_of = |object: &T| Placed {
        object: object.clone().wrap(),
        page: page_before(object.id()),
    };
    for object in was {
        if places.contains_key(&object.id()) {
            out.push(ObjectChange::new(
                object.id(),
                Some(before_of(object)),
                None,
            ));
        }
    }
    for (at, object) in is.iter().enumerate() {
        let id = object.id();
        let found = stayed[at].map(|at| &was[at]);
        let new_place = !in_order[at];
        if !new_place && found.is_some_and(|found| alike(&(found, object))) {
            continue;
        }
        out.push(ObjectChange {
            id,
            before: found.map(before_of),
            after: Some(Placed {
                object: object.clone().wrap(),
                page: page_after(id),
            }),
            order: new_place.then(|| match (start + at).checked_sub(1) {
                Some(previous) => Order::After(after[previous].id()),
                None => Order::First,
            }),
            shares_name: false,
            answered: false,
        });
    }
}

fn note_shared_names(objects: &mut [ObjectChange], drawing: &SchematicDocument) {
    let part = |placed: &Option<Placed>| match placed.as_ref().map(|placed| &placed.object) {
        Some(DrawnObject::Component(part)) if !part.kind.spice_prefix().is_empty() => {
            Some(part.name.trim().to_ascii_lowercase())
        }
        _ => None,
    };
    let mut held: Option<FastMap<String, usize>> = None;
    for change in objects {
        let Some(name) = part(&change.after) else {
            continue;
        };
        if part(&change.before).as_ref() == Some(&name) {
            continue;
        }
        let held = held.get_or_insert_with(|| {
            let mut held = FastMap::default();
            for part in &drawing.components {
                *held
                    .entry(part.name.trim().to_ascii_lowercase())
                    .or_default() += 1;
            }
            held
        });
        change.shares_name = held.get(&name).is_some_and(|&held| held > 1);
    }
}

/// Bring one list of a drawing to where `changes` leave it.
fn put<T: Drawn>(list: &mut Vec<T>, changes: &[ObjectChange]) {
    let own = |placed: &'_ Option<Placed>| {
        placed
            .as_ref()
            .is_some_and(|placed| T::unwrap_ref(&placed.object).is_some())
    };
    let mine: FastMap<u64, &ObjectChange> = (changes.iter())
        .filter(|change| own(&change.before) || own(&change.after))
        .map(|change| (change.id, change))
        .collect();
    if mine.is_empty() {
        return;
    }
    let mut there = FastSet::default();
    let mut taken_out: FastMap<u64, T> = FastMap::default();
    list.retain_mut(|object| {
        let id = object.id();
        let Some(change) = mine.get(&id) else {
            return true;
        };
        there.insert(id);
        let Some(after) = (change.after.as_ref()).and_then(|after| T::unwrap_ref(&after.object))
        else {
            return false;
        };
        if change.before != change.after {
            *object = after.clone();
        }
        if change.order.is_some() {
            taken_out.insert(id, object.clone());
            return false;
        }
        true
    });
    let mut placed = Vec::new();
    for change in changes {
        let Some(after) = (change.after.as_ref()).and_then(|after| T::unwrap_ref(&after.object))
        else {
            continue;
        };
        let object = if let Some(object) = taken_out.remove(&change.id) {
            object
        } else if there.contains(&change.id) || change.before == change.after {
            continue;
        } else {
            after.clone()
        };
        placed.push((change.order, object));
    }
    order::put_in_order(list, placed);
}

#[cfg(test)]
mod tests;
