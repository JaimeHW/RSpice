//! Three people draw on one drawing, with delays between them, breaks of the
//! connection, and undo and redo in between.

use std::collections::{BTreeMap, HashSet, VecDeque};

use rspice_design_model::Point;
use rspice_design_model::design_management::SheetId;

use super::*;
use crate::fast_hash::{FastMap, FastSet};
use crate::schematic::bus::{BusDeclaration, BusSlice, BusTapOrientation};
use crate::schematic::bus_edit::BusTapGeometry;
use crate::schematic::change::{DrawnObject, Pages};
use crate::schematic::component::Component;
use crate::schematic::component_edit::ComponentPlacement;
use crate::schematic::component_type::ComponentType;
use crate::schematic::deletion::DeletionSelection;
use crate::schematic::document::SchematicDocument;
use crate::schematic::identity::live_ids;
use crate::schematic::movement::{MoveSelectionMode, MovementSelection};
use crate::schematic::owned::Schematic;
use crate::schematic::rotation::Rotation;

/// Everything by chance, and the same again for the same seed.
struct Chance(u64);

impl Chance {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() % end.max(1) as u64) as usize
    }

    fn one_in(&mut self, times: usize) -> bool {
        self.below(times) == 0
    }

    fn of<T: Clone>(&mut self, items: &[T]) -> Option<T> {
        items.get(self.below(items.len())).cloned()
    }
}

const HOST: usize = 0;
const PEOPLE: usize = 3;

fn page(at: usize) -> SheetId {
    serde_json::from_value(format!("00000000-0000-4000-8000-00000000000{at}").into())
        .expect("the id of a page")
}

fn pins(part: &Component) -> Vec<Point> {
    part.terminal_positions()
        .into_iter()
        .map(|(_, pin)| pin)
        .collect()
}

/// The parts at each end of each wire.
type Ends = BTreeMap<(u64, usize), Vec<u64>>;

fn ends(drawing: &SchematicDocument) -> Ends {
    let mut ends = BTreeMap::new();
    for wire in &drawing.wires {
        for (end, point) in [wire.start(), wire.end()].into_iter().enumerate() {
            let on = (drawing.components.iter())
                .filter(|part| point.is_some_and(|point| pins(part).contains(&point)))
                .map(|part| part.id)
                .collect();
            ends.insert((wire.id, end), on);
        }
    }
    ends
}

/// What can be said of an object one by one, and each as text to compare.
fn says(object: &DrawnObject) -> Vec<(&'static str, String)> {
    let stands = |place: String| ("stands", place);
    match object {
        DrawnObject::Component(part) => vec![
            stands(format!("{:?} {:?}", part.pos, part.rotation)),
            ("name", part.name.clone()),
            ("value", part.value.clone()),
        ],
        DrawnObject::Wire(wire) => vec![stands(format!("{:?}", wire.points))],
        DrawnObject::Bus(bus) => vec![stands(format!("{:?}", bus.points))],
        DrawnObject::BusTap(tap) => vec![
            stands(format!("{:?} {:?}", tap.bus_point, tap.connection_point)),
            ("slice", tap.slice.to_string()),
        ],
        DrawnObject::NetLabel(label) => vec![
            stands(format!("{:?}", label.pos)),
            ("name", label.name.clone()),
        ],
        _ => Vec::new(),
    }
}

/// Who said something of an object, and what.
type Word = (Option<usize>, String);

/// What is said of each object, the last word at the end.
#[derive(Default)]
struct Words {
    said: BTreeMap<(u64, &'static str), Vec<Word>>,
    /// What this person took back. They may say it again while the object is
    /// as they left it then.
    unsaid: BTreeMap<(u64, &'static str), Vec<Unsaid>>,
}

struct Unsaid {
    said: String,
    left: BTreeMap<&'static str, String>,
}

const THERE: &str = "there";

/// What somebody did with their words.
#[derive(Clone, Copy, PartialEq)]
enum How {
    Says,
    TakesBack,
    SaysAgain,
}

impl Words {
    fn changes(change: &Change) -> Vec<(u64, &'static str, String, String)> {
        let mut changed = Vec::new();
        for one in change.objects() {
            let (before, after) = (one.before.as_ref(), one.after.as_ref());
            if (before.iter().chain(&after))
                .any(|placed| matches!(placed.object, DrawnObject::Junction(_)))
            {
                continue;
            }
            if before.is_some() != after.is_some() {
                let is = |placed: Option<_>| placed.is_some().to_string();
                changed.push((one.id, THERE, is(before), is(after)));
            }
            if let (Some(before), Some(after)) = (before, after) {
                for (was, is) in says(&before.object).into_iter().zip(says(&after.object)) {
                    if was != is {
                        changed.push((one.id, was.0, was.1, is.1));
                    }
                }
            }
        }
        changed
    }

    fn note(&mut self, change: &Change, who: usize, how: How) {
        let mut taken_back = Vec::new();
        for (id, what, was, is) in Self::changes(change) {
            let key = (id, what);
            let said = self.said.entry(key).or_insert_with(|| vec![(None, was)]);
            let before = said.len().checked_sub(2).map(|before| &said[before].1);
            if how == How::TakesBack && before == Some(&is) {
                taken_back.extend(said.pop().map(|(_, said)| (key, said)));
            } else {
                said.push((Some(who), is));
            }
        }
        for (key, said) in taken_back {
            let left = self.last_words(key.0);
            self.unsaid
                .entry(key)
                .or_default()
                .push(Unsaid { said, left });
        }
    }

    fn last_words(&self, id: u64) -> BTreeMap<&'static str, String> {
        (self.said.range((id, "")..(id + 1, "")))
            .filter_map(|((_, what), said)| Some((*what, said.last()?.1.clone())))
            .collect()
    }

    /// Whether somebody who makes a step again only says again what they took
    /// back.
    fn says_again(&self, id: u64, what: &'static str, is: &String) -> bool {
        // What was not spoken of by then had its first words later.
        let as_left = |unsaid: &Unsaid, what| {
            let said = &self.said[&(id, what)];
            let left = unsaid.left.get(what).unwrap_or(&said[0].1);
            said.last().is_some_and(|(_, now)| now == left)
        };
        let now = self.last_words(id);
        (self.unsaid.get(&(id, what)).into_iter().flatten()).any(|unsaid| {
            let same = if what == THERE {
                now.keys().all(|what| as_left(unsaid, what))
            } else {
                as_left(unsaid, what)
            };
            unsaid.said == *is && same
        })
    }

    /// What of this takes back what somebody else than `who` said.
    fn taken_from_others(&self, change: &Change, who: usize, how: How) -> Vec<String> {
        let by_another = |id, what| {
            (self.said.get(&(id, what)))
                .and_then(|said| said.last()?.0)
                .is_some_and(|by| by != who)
        };
        let mut taken = Vec::new();
        for (id, what, was, is) in Self::changes(change) {
            if how == How::SaysAgain && self.says_again(id, what, &is) {
                continue;
            }
            if by_another(id, what) {
                taken.push(format!("{what} of {id}: {was} to {is}"));
            }
            if what == THERE && is == "false" {
                for what in ["stands", "name", "value", "slice"] {
                    if by_another(id, what) {
                        taken.push(format!("{id} is gone with its {what}"));
                    }
                }
            }
        }
        taken
    }
}

#[derive(Clone)]
enum ToGuest {
    Changed {
        by: usize,
        change: Change,
        answer: Option<u64>,
    },
    Refused {
        number: u64,
    },
}

#[allow(clippy::large_enum_variant)]
enum Side {
    Host(HostedDrawing),
    Guest(GuestDrawing),
}

struct Person {
    who: usize,
    drawing: Schematic,
    pages: Pages,
    side: Side,
    words: Words,
    /// What the wires that somebody else drew or moved last were put on.
    put: Ends,
    /// The wires as they were when this person last drew each part.
    drawn_beside: BTreeMap<u64, BTreeMap<u64, Vec<Point>>>,
    /// The change that is on its way, with the guest's number for it.
    sent: Option<(u64, Change)>,
    number: u64,
    drawn: usize,
    lost: usize,
    taken: usize,
}

impl Person {
    fn new(who: usize, start: &Drawing) -> Self {
        let mut drawing = Schematic::from_document(start.document.clone());
        drawing.initialize_history();
        let first = if who == HOST { 1 } else { (who as u64) << 32 };
        drawing.give_ids_from(Some(first..(who as u64 + 1) << 32), first);
        drawing.set_live_sheet_assignments(start.pages.clone());
        Self {
            who,
            drawing,
            pages: start.pages.clone(),
            side: if who == HOST {
                Side::Host(HostedDrawing::new(start.clone()))
            } else {
                Side::Guest(GuestDrawing::new(start.clone()))
            },
            words: Words::default(),
            put: Ends::new(),
            drawn_beside: BTreeMap::new(),
            sent: None,
            number: 0,
            drawn: 0,
            lost: 0,
            taken: 0,
        }
    }

    fn now(&self) -> DrawingView<'_> {
        DrawingView {
            document: self.drawing.document(),
            pages: &self.pages,
        }
    }

    fn copy(&self) -> Drawing {
        Drawing {
            document: self.drawing.document().clone(),
            pages: self.pages.clone(),
        }
    }

    /// One step of this person, and what it did.
    fn step(&mut self, chance: &mut Chance, log: &str) -> Change {
        let before = self.copy();
        let (how, taken) = match chance.below(10) {
            0 | 1 => (How::TakesBack, self.drawing.undo()),
            2 => (How::SaysAgain, self.drawing.redo()),
            _ => {
                self.draw(chance);
                (How::Says, None)
            }
        };
        let of_history = taken.is_some();
        if of_history {
            self.pages = self.drawing.take_restored_sheet_assignments();
        }
        self.settle();
        let change = Change::between(before.view(), self.now());
        if of_history {
            let taken = self.words.taken_from_others(&change, self.who, how);
            assert!(taken.is_empty(), "{log}: {} took back {taken:#?}", self.who);
            self.assert_wires_hold(&before, log);
        }
        self.words.note(&change, self.who, how);
        let wires: BTreeMap<u64, Vec<Point>> = (self.drawing.document().wires.iter())
            .map(|wire| (wire.id, wire.points.clone()))
            .collect();
        for one in change.objects() {
            self.put.retain(|(wire, _), _| *wire != one.id);
            if how == How::Says {
                self.drawn_beside.insert(one.id, wires.clone());
            }
        }
        change
    }

    /// Each wire that somebody else drew or moved still ends on the parts that
    /// they put it on.
    fn assert_wires_hold(&self, before: &Drawing, log: &str) {
        let now = ends(self.drawing.document());
        let parts: FastSet<u64> = (self.drawing.document().components.iter())
            .map(|part| part.id)
            .collect();
        for (end, on) in ends(&before.document) {
            let (Some(now), Some(put)) = (now.get(&end), self.put.get(&end)) else {
                continue;
            };
            let wire = before.document.wires.iter().find(|wire| wire.id == end.0);
            for part in on {
                // This person put the part on the wire as it is.
                let beside = self
                    .drawn_beside
                    .get(&part)
                    .and_then(|wires| wires.get(&end.0));
                if beside == wire.map(|wire| &wire.points) {
                    continue;
                }
                assert!(
                    !put.contains(&part) || now.contains(&part) || !parts.contains(&part),
                    "{log}: {} took part {part} off the wire {} of somebody else",
                    self.who,
                    end.0
                );
            }
        }
    }

    fn settle(&mut self) {
        self.drawing.set_live_sheet_assignments(self.pages.clone());
        self.drawing.rebuild_connections();
    }

    fn draw(&mut self, chance: &mut Chance) {
        let document = self.drawing.document();
        let at = Point::new(chance.below(12) as i32 * 80, chance.below(12) as i32 * 80);
        let ids = |ids: Vec<u64>| ids;
        let parts = ids(document.components.iter().map(|part| part.id).collect());
        let wires = ids(document.wires.iter().map(|wire| wire.id).collect());
        let held: HashSet<u64> = live_ids(document).into_iter().collect();
        let action = chance.below(12);
        self.drawing.begin_operation("draw");
        match action {
            0..=2 => {
                let kind = chance
                    .of(&[ComponentType::Resistor, ComponentType::Capacitor])
                    .expect("a kind");
                self.drawing.add_component(
                    kind,
                    ComponentPlacement {
                        position: at,
                        rotation: Rotation::R0,
                        mirror_h: false,
                    },
                    None,
                );
            }
            3 | 4 => {
                let from = chance.of(&parts).and_then(|id| self.pin_of(id, chance));
                let to = chance.of(&parts).and_then(|id| self.pin_of(id, chance));
                if let (Some(from), Some(to)) = (from, to)
                    && from != to
                {
                    self.drawing
                        .add_wire(vec![from, Point::new(to.x, from.y), to]);
                }
            }
            5..=7 => {
                let some = |ids: &[u64], chance: &mut Chance| -> HashSet<u64> {
                    (0..1 + chance.below(3))
                        .filter_map(|_| chance.of(ids))
                        .collect()
                };
                let (components, none) = (some(&parts, chance), HashSet::new());
                let delta = Point::new(
                    (chance.below(5) as i32 - 2) * 20,
                    (chance.below(5) as i32 - 2) * 20,
                );
                let selection = MovementSelection {
                    components: &components,
                    wires: &none,
                    buses: &none,
                    bus_taps: &none,
                    net_labels: &none,
                    design_notes: &none,
                    documentation_shapes: &none,
                    probes: &none,
                };
                let _ = self.drawing.move_selection_with_mode_resolved(
                    selection,
                    delta,
                    MoveSelectionMode::Connected,
                    pins,
                );
            }
            8 => {
                let none = HashSet::new();
                let part: HashSet<u64> = chance.of(&parts).into_iter().collect();
                let wire: HashSet<u64> = chance.of(&wires).into_iter().collect();
                let bus: HashSet<u64> = (self.drawing.document().buses.iter())
                    .filter(|_| chance.one_in(6))
                    .map(|bus| bus.id)
                    .collect();
                let is_part = chance.one_in(2);
                let _ = self.drawing.delete_objects(DeletionSelection {
                    components: if is_part { &part } else { &none },
                    wires: if is_part { &none } else { &wire },
                    junctions: std::iter::empty(),
                    net_labels: &none,
                    buses: &bus,
                    bus_taps: &none,
                    design_notes: &none,
                    documentation_shapes: &none,
                    probes: &none,
                });
            }
            9 | 10 => {
                let mut components = self.drawing.document().components.clone();
                if let Some(part) = chance
                    .of(&parts)
                    .and_then(|id| components.iter_mut().find(|part| part.id == id))
                {
                    part.value = format!("{}k", chance.below(90) + 10);
                }
                self.drawing.put_components(components);
            }
            _ => self.draw_bus(at, chance),
        }
        if chance.one_in(2) {
            self.drawing.update_wire_junctions();
        }
        self.drawing.rebuild_connections();
        self.drawing.end_operation();
        // New objects are on the page that the person looks at.
        let looks_at = page(chance.below(2));
        for id in live_ids(self.drawing.document()) {
            if !held.contains(&id) {
                self.pages.insert(id, looks_at);
            }
        }
        let there: HashSet<u64> = live_ids(self.drawing.document()).into_iter().collect();
        self.pages.retain(|id, _| there.contains(id));
    }

    fn draw_bus(&mut self, at: Point, chance: &mut Chance) {
        let buses: Vec<_> = self.drawing.document().buses.clone();
        if let Some(bus) = chance.of(&buses).filter(|_| chance.one_in(2)) {
            let from = bus.points[0];
            let slice = BusSlice::parse(&format!("D[{}]", chance.below(8))).expect("a slice");
            let geometry = BusTapGeometry {
                bus_id: bus.id,
                bus_point: from,
                connection_point: Point::new(from.x + 20, from.y + 20),
                orientation: BusTapOrientation::Automatic,
            };
            let _ = self.drawing.place_bus_tap(geometry, slice);
        } else {
            let _ = self.drawing.add_bus(
                vec![at, Point::new(at.x + 160, at.y)],
                Some(BusDeclaration::parse("D[7:0]").expect("a bus")),
            );
        }
    }

    fn pin_of(&self, part: u64, chance: &mut Chance) -> Option<Point> {
        let part = (self.drawing.document().components.iter()).find(|held| held.id == part)?;
        chance.of(&pins(part))
    }

    /// Note where the wires that somebody else changed end.
    fn note_ends(&mut self, change: &Change) {
        let changed: FastSet<u64> = change.objects().iter().map(|one| one.id).collect();
        self.put.extend(
            ends(self.drawing.document())
                .into_iter()
                .filter(|((wire, _), _)| changed.contains(wire)),
        );
    }

    /// Take in what somebody else did.
    fn take_in(&mut self, news: News, by: usize, log: &str) {
        self.lost += news.lost.len();
        let how = if news.lost.is_empty() {
            How::Says
        } else {
            How::TakesBack
        };
        self.words.note(&news.change, by, how);
        self.drawing
            .take_in(&news.change, &mut self.pages)
            .unwrap_or_else(|conflict| panic!("{log}: {} is out of step: {conflict:?}", self.who));
        self.settle();
        self.note_ends(&news.change);
    }
}

struct Room {
    people: Vec<Person>,
    to_guests: Vec<VecDeque<ToGuest>>,
    to_host: Vec<VecDeque<(u64, Change)>>,
    /// What the host last said to each guest's change: it says so again if
    /// the guest asks twice.
    answered: Vec<Option<(u64, Answer)>>,
}

impl Room {
    fn new(start: &Drawing) -> Self {
        Self {
            people: (0..PEOPLE).map(|who| Person::new(who, start)).collect(),
            to_guests: vec![VecDeque::new(); PEOPLE],
            to_host: vec![VecDeque::new(); PEOPLE],
            answered: vec![None; PEOPLE],
        }
    }

    fn tell(&mut self, by: usize, change: &Change, answer: Option<u64>) {
        for guest in 1..PEOPLE {
            self.to_guests[guest].push_back(ToGuest::Changed {
                by,
                change: change.clone(),
                answer: answer.filter(|_| guest == by),
            });
        }
    }

    fn host_tells(&mut self) {
        let host = &mut self.people[HOST];
        let now = DrawingView {
            document: host.drawing.document(),
            pages: &host.pages,
        };
        let Side::Host(told) = &mut host.side else {
            unreachable!("the host hosts");
        };
        if let Some(change) = told.tell(now) {
            self.tell(HOST, &change, None);
        }
    }

    fn step(&mut self, who: usize, chance: &mut Chance, log: &str) {
        self.people[who].step(chance, log);
        if who == HOST {
            self.host_tells();
            return;
        }
        let person = &mut self.people[who];
        let now = DrawingView {
            document: person.drawing.document(),
            pages: &person.pages,
        };
        let Side::Guest(mine) = &mut person.side else {
            unreachable!("a guest");
        };
        let change = Change::between(mine.shown(), now);
        person.drawn += usize::from(mine.draw(change));
        self.send(who);
    }

    fn send(&mut self, guest: usize) {
        let person = &mut self.people[guest];
        let Side::Guest(mine) = &mut person.side else {
            unreachable!("a guest");
        };
        if let Some(change) = mine.send() {
            person.number += 1;
            person.sent = Some((person.number, change.clone()));
            self.to_host[guest].push_back((person.number, change.clone()));
        }
    }

    fn host_hears(&mut self, from: usize, log: &str) {
        let Some((number, change)) = self.to_host[from].pop_front() else {
            return;
        };
        let before = self.answered[from].filter(|(last, _)| *last == number);
        assert!(before.is_none(), "{log}: it is asked once per connection");
        let host = &mut self.people[HOST];
        let done = host
            .drawing
            .decide_on(&change, &mut host.pages, |drawing, pages| {
                drawing.rebuild_connections();
                drawing.settle_dots(&change, pages, true);
            });
        let Ok(done) = done else {
            self.answered[from] = Some((number, Answer::Refused));
            self.to_guests[from].push_back(ToGuest::Refused { number });
            return;
        };
        // What the guest drew is in, except for a name that was taken.
        let asked = Words::changes(&change);
        let came: BTreeMap<_, _> = (Words::changes(&done).into_iter())
            .map(|(id, what, _, is)| ((id, what), is))
            .collect();
        for (id, what, _, is) in asked {
            if what != "name" {
                let now = says_now(host.drawing.document(), id, what);
                assert_eq!(now, is, "{log}: {what} of {id}, {came:?}");
            }
        }
        host.words.note(&done, from, How::Says);
        host.settle();
        host.note_ends(&done);
        self.answered[from] = Some((number, Answer::Taken));
        let now = DrawingView {
            document: host.drawing.document(),
            pages: &host.pages,
        };
        let Side::Host(told) = &mut host.side else {
            unreachable!("the host hosts");
        };
        let change = told.tell(now).unwrap_or_default();
        self.tell(from, &change, Some(number));
    }

    fn guest_hears(&mut self, guest: usize, log: &str) {
        let Some(word) = self.to_guests[guest].pop_front() else {
            return;
        };
        let person = &mut self.people[guest];
        let Side::Guest(mine) = &mut person.side else {
            unreachable!("a guest");
        };
        let by = match word {
            ToGuest::Changed { by, change, answer } => {
                let sent = person.sent.as_ref().map(|(number, _)| *number);
                assert!(answer.is_none() || answer == sent, "{log}");
                mine.hear(&change, answer.map(|_| Answer::Taken))
                    .unwrap_or_else(|conflict| {
                        panic!("{log}: {guest} has another drawing: {conflict:?}")
                    });
                if answer.is_some() {
                    person.taken += 1;
                    person.sent = None;
                }
                by
            }
            ToGuest::Refused { number } => {
                let sent = person.sent.take().map(|(number, _)| number);
                assert_eq!(Some(number), sent, "{log}");
                mine.refused();
                guest
            }
        };
        let news = mine.news();
        person.take_in(news, by, log);
        self.send(guest);
    }

    /// The guest's connection breaks: what was on its way is gone, and they
    /// get the whole drawing with what became of their change.
    fn break_off(&mut self, guest: usize, log: &str) {
        self.to_guests[guest].clear();
        self.to_host[guest].clear();
        let told = self.people[HOST].copy();
        let person = &mut self.people[guest];
        let answer = (self.answered[guest])
            .filter(|(number, _)| person.sent.as_ref().is_some_and(|sent| sent.0 == *number))
            .map(|(_, answer)| answer);
        let Side::Guest(mine) = &mut person.side else {
            unreachable!("a guest");
        };
        mine.start_over(told, answer);
        let news = mine.news();
        match answer {
            Some(Answer::Taken) => person.taken += 1,
            Some(Answer::Refused) | None => {}
        }
        // What has no answer goes again, under its number.
        match (answer, &person.sent) {
            (None, Some(sent)) => self.to_host[guest].push_back(sent.clone()),
            _ => person.sent = None,
        }
        // Who did what is not known any more: what changed is somebody's.
        let by = if guest == 1 { 2 } else { 1 };
        person.take_in(news, by, log);
        self.send(guest);
    }

    fn deliver_all(&mut self, log: &str) {
        while (1..PEOPLE)
            .any(|guest| !self.to_guests[guest].is_empty() || !self.to_host[guest].is_empty())
        {
            for guest in 1..PEOPLE {
                self.host_hears(guest, log);
                self.guest_hears(guest, log);
            }
        }
    }

    fn assert_alike(&self, log: &str) {
        let host = &self.people[HOST];
        let mut ids = live_ids(host.drawing.document());
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "{log}: an id is there twice");
        for guest in &self.people[1..] {
            let Side::Guest(mine) = &guest.side else {
                unreachable!("a guest");
            };
            assert!(!mine.has_open_changes(), "{log}");
            for (whose, view) in [("told", mine.told()), ("seen", guest.now())] {
                let differs = Change::between(host.now(), view);
                assert!(
                    differs.is_empty(),
                    "{log}: what {} has {whose} differs: {differs:#?}",
                    guest.who
                );
            }
            assert_eq!(
                guest.drawn,
                guest.taken + guest.lost,
                "{log}: {}",
                guest.who
            );
        }
    }
}

fn says_now(document: &SchematicDocument, id: u64, what: &str) -> String {
    let empty = Drawing::default();
    let now = Drawing {
        document: document.clone(),
        pages: Pages::default(),
    };
    let there: FastMap<u64, DrawnObject> = (Change::between(empty.view(), now.view()).objects())
        .iter()
        .filter_map(|one| Some((one.id, one.after.clone()?.object)))
        .collect();
    let object = there.get(&id);
    if what == THERE {
        return object.is_some().to_string();
    }
    object
        .and_then(|object| says(object).into_iter().find(|(says, _)| *says == what))
        .map_or_else(String::new, |(_, value)| value)
}

/// A drawing with something on each of its two pages.
fn start() -> Drawing {
    let mut drawing = Schematic::default();
    let mut pages = Pages::default();
    for at in 0..10 {
        drawing.add_component(
            ComponentType::Resistor,
            ComponentPlacement {
                position: Point::new(at % 5 * 160, at / 5 * 160),
                rotation: Rotation::R0,
                mirror_h: false,
            },
            None,
        );
        for id in live_ids(drawing.document()) {
            pages.entry(id).or_insert_with(|| page(at as usize / 5));
        }
    }
    drawing.rebuild_connections();
    Drawing {
        document: drawing.into_document(),
        pages,
    }
}

fn draw_together(seed: u64, steps: usize) {
    let mut chance = Chance(seed);
    let mut room = Room::new(&start());
    for step in 0..steps {
        let log = format!("seed {seed}, step {step}");
        match chance.below(20) {
            0..=8 => {
                let who = chance.below(PEOPLE);
                room.step(who, &mut chance, &log);
            }
            9..=13 => room.host_hears(1 + chance.below(PEOPLE - 1), &log),
            14..=18 => room.guest_hears(1 + chance.below(PEOPLE - 1), &log),
            _ if chance.one_in(4) => room.break_off(1 + chance.below(PEOPLE - 1), &log),
            _ => {}
        }
        if step % 97 == 0 {
            room.deliver_all(&log);
            room.assert_alike(&log);
        }
    }
    let log = format!("seed {seed}, at the end");
    room.deliver_all(&log);
    room.assert_alike(&log);
}

#[test]
fn three_people_draw_on_one_drawing() {
    for seed in 1..=5 {
        draw_together(seed, 600);
    }
}
