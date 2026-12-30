//! The host's side: it holds the documents, and puts everybody's changes in
//! one order.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ops::Range,
    time::Duration,
};

use rspice_cloud_contract::{LiveFrameClass, LiveRole};

use crate::{
    message::{
        Activity, Answer, Change, DocumentKind, Entry, HostSays, Item, Point, Refusal, Request,
        RunState, Seat, Version, View, Want, decode,
    },
    room::{Heard, Outgoing, Person, Room},
    transfer::{Arrived, Content, Digest, Fetcher, INLINE_BYTES, piece},
};

/// How long the content of a large document stays after the last request.
const KEEP_LENT: Duration = Duration::from_secs(60);
/// The largest change that a guest can make the host's app hold in memory.
const LARGEST_DRAWN: u64 = 64 * 1024 * 1024;
/// A part of the list of documents fills at most half of a message.
const LIST_PART: usize = 256 * 1024;
/// Each app has two to this power of numbers for its new objects.
const IDS_OF_AN_APP: u32 = u32::BITS;

#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
    /// A guest changed a document. Answer with [`Host::change`] or
    /// [`Host::refuse`]: until then nothing more comes of theirs for it.
    Drawn {
        document: String,
        content: Content,
        by: Seat,
    },
    /// Give the document whole with [`Host::provide`], in its present state:
    /// somebody fetches it and only the app holds it, or many changes came
    /// since the last time.
    Needed { document: String },
    /// Somebody asks for a run. Answer with [`Host::answer_run`].
    RunAsked { by: Seat },
    /// Somebody came or went, or may do something else.
    PeopleChanged,
}

struct Document {
    entry: Entry,
    /// The document in the state `entry.version`. `None` while only the host's
    /// app holds it.
    content: Option<Content>,
    /// The app holds it too, so it can go once nobody asks for it.
    lent: bool,
    asked: Duration,
    needed: bool,
    /// The last changes, up to the present state. They go back to the state
    /// `entry.version` at least.
    steps: VecDeque<Step>,
}

struct Step {
    number: u64,
    by: Option<Seat>,
    answers: Option<u64>,
    digest: Digest,
    content: Content,
}

impl Document {
    /// More bytes of changes than this cost more than the document whole.
    fn worth(&self) -> u64 {
        self.entry.version.size.max(INLINE_BYTES as u64)
    }

    /// Bytes of the changes after the state `after`.
    fn bytes_since(&self, after: u64) -> u64 {
        self.steps
            .iter()
            .rev()
            .take_while(|step| step.number > after)
            .map(|step| step.content.len() as u64)
            .sum()
    }

    fn drop_old_steps(&mut self) {
        while self.bytes_since(0) > self.worth()
            && let Some(oldest) = self.steps.front()
            && oldest.number <= self.entry.version.number
        {
            self.entry.steps_from = oldest.number;
            self.steps.pop_front();
        }
    }
}

/// A guest's change that has no answer yet.
struct Open {
    number: u64,
    arrived: bool,
}

pub struct Host {
    room: Room,
    documents: BTreeMap<String, Document>,
    /// How far each document that is gone had counted. It goes on from there
    /// if it comes back.
    counted: HashMap<String, u64>,
    /// Pieces that guests asked for, in order.
    serve: VecDeque<(Seat, Want)>,
    /// What the host fetches from each guest who draws.
    fetchers: HashMap<Seat, Fetcher>,
    open: HashMap<(Seat, String), Open>,
    /// What came of the last change of each guest to each document. Whoever
    /// did not hear it sends the change again, and it must not go in twice.
    answered: HashMap<(Seat, String), (u64, Answer)>,
    /// Every guest's app that was ever here. Its place says which ids are its
    /// own.
    apps: Vec<Seat>,
    /// The host's own. Those of the guests follow.
    ids: Range<u64>,
    run_asks: Vec<Seat>,
    run: Option<RunState>,
    events: VecDeque<HostEvent>,
}

impl Host {
    /// `highest_id` is the highest that any object of the project has.
    #[must_use]
    pub fn new(me: Seat, highest_id: u64) -> Self {
        // Half of all numbers is more than any project gets to use.
        let highest_id = highest_id.min(u64::MAX >> 1);
        let guests = ((highest_id >> IDS_OF_AN_APP) + 2) << IDS_OF_AN_APP;
        Self {
            room: Room::new(me, LiveRole::Hosts),
            documents: BTreeMap::new(),
            counted: HashMap::new(),
            serve: VecDeque::new(),
            fetchers: HashMap::new(),
            open: HashMap::new(),
            answered: HashMap::new(),
            apps: Vec::new(),
            ids: highest_id + 1..guests,
            run_asks: Vec::new(),
            run: None,
            events: VecDeque::new(),
        }
    }

    /// The numbers for new objects of the host. No guest uses them.
    #[must_use]
    pub fn ids(&self) -> Range<u64> {
        self.ids.clone()
    }

    #[must_use]
    pub const fn connected(&self) -> bool {
        self.room.connected()
    }

    pub fn people(&self) -> impl Iterator<Item = &Person> {
        self.room.people()
    }

    /// The documents, by name.
    pub fn documents(&self) -> impl Iterator<Item = &Entry> {
        self.documents.values().map(|document| &document.entry)
    }

    #[must_use]
    pub fn document(&self, name: &str) -> Option<&Entry> {
        self.documents.get(name).map(|document| &document.entry)
    }

    /// Who waits for an answer to their request to run.
    #[must_use]
    pub fn run_asks(&self) -> &[Seat] {
        &self.run_asks
    }

    pub fn next_event(&mut self) -> Option<HostEvent> {
        self.events.pop_front()
    }

    /// The next message for the connection. Take it only when the connection
    /// can send it: pieces come after everything else.
    pub fn next_outgoing(&mut self) -> Option<Outgoing> {
        loop {
            if let Some(outgoing) = self.room.next() {
                return Some(outgoing);
            }
            let ready = self.serve.iter().position(|(_, want)| !self.waits(want))?;
            let (seat, want) = self.serve.remove(ready)?;
            let content = self.content(&want);
            let bytes = content
                .as_deref()
                .and_then(|content| piece(content, want.offset));
            let (change, bytes) = match bytes {
                Some(bytes) => (Change::Piece { want }, bytes),
                None => (Change::NotThere { want }, &[][..]),
            };
            self.room
                .send(LiveFrameClass::Change, Some(seat), &change, bytes);
        }
    }

    /// Whether the app has yet to provide that.
    fn waits(&self, want: &Want) -> bool {
        want.item.change.is_none()
            && self
                .documents
                .get(&want.item.document)
                .is_some_and(|document| {
                    document.content.is_none() && document.entry.version.digest == want.digest
                })
    }

    fn content(&self, want: &Want) -> Option<Content> {
        let document = self.documents.get(&want.item.document)?;
        match want.item.change {
            Some(number) => document
                .steps
                .iter()
                .find(|step| step.number == number && step.digest == want.digest)
                .map(|step| step.content.clone()),
            None if document.entry.version.digest == want.digest => document.content.clone(),
            None => None,
        }
    }

    /// Share a document, or its new content as a whole. Content that has not
    /// changed goes nowhere.
    pub fn share(&mut self, name: &str, kind: DocumentKind, title: &str, content: Content) {
        let digest = Digest::of(&content);
        if self.put(name, kind, title, digest, content.len() as u64) {
            if let Some(document) = self.documents.get_mut(name) {
                document.content = Some(content);
            }
            self.announce(name, None);
        }
    }

    /// Share a document whose content the app keeps until somebody asks for it.
    pub fn share_large(
        &mut self,
        name: &str,
        kind: DocumentKind,
        title: &str,
        digest: Digest,
        size: u64,
    ) {
        if self.put(name, kind, title, digest, size) {
            self.announce(name, None);
        }
    }

    /// Whether that is new.
    fn put(
        &mut self,
        name: &str,
        kind: DocumentKind,
        title: &str,
        digest: Digest,
        size: u64,
    ) -> bool {
        let before = match self.documents.get(name).map(|document| &document.entry) {
            Some(known) => {
                let same = known.version.number == known.number && known.version.digest == digest;
                if same && known.title == title {
                    return false;
                }
                known.number
            }
            None => self.counted.remove(name).unwrap_or(0),
        };
        let number = before + 1;
        let entry = Entry {
            name: name.to_owned(),
            kind,
            title: title.to_owned(),
            number,
            version: Version {
                number,
                digest,
                size,
            },
            steps_from: number,
            by: None,
        };
        self.documents.insert(
            name.to_owned(),
            Document {
                entry,
                content: None,
                lent: false,
                asked: Duration::ZERO,
                needed: false,
                steps: VecDeque::new(),
            },
        );
        true
    }

    /// Tell somebody or everybody what the host holds of a document.
    fn announce(&mut self, name: &str, to: Option<Seat>) {
        if let Some(document) = self.documents.get(name) {
            let content = document
                .content
                .as_deref()
                .filter(|content| content.len() <= INLINE_BYTES);
            let shared = Change::Shared {
                entry: document.entry.clone(),
                inline: content.is_some(),
            };
            let content = content.unwrap_or_default();
            self.room.send(LiveFrameClass::Change, to, &shared, content);
        }
    }

    /// Tell everybody how a document changed. If the change is what came of a
    /// guest's, it is `by` them and answers it.
    pub fn change(&mut self, name: &str, content: Content, by: Option<Seat>) {
        let Some(document) = self.documents.get_mut(name) else {
            return;
        };
        let number = document.entry.number + 1;
        let answers = by.and_then(|seat| {
            let key = (seat, name.to_owned());
            let open = self.open.remove(&key)?;
            self.answered
                .insert(key, (open.number, Answer::Taken(number)));
            Some(open.number)
        });
        document.entry.number = number;
        document.entry.by = by;
        document.steps.push_back(Step {
            number,
            by,
            answers,
            digest: Digest::of(&content),
            content,
        });
        document.drop_old_steps();
        let since = document.bytes_since(document.entry.version.number);
        if since > document.worth() && !document.needed {
            document.needed = true;
            self.events.push_back(HostEvent::Needed {
                document: name.to_owned(),
            });
        }
        self.tell_steps(name, number - 1, None);
    }

    /// Tell somebody or everybody the changes after the state `after`.
    fn tell_steps(&mut self, name: &str, after: u64, to: Option<Seat>) {
        let Some(document) = self.documents.get(name) else {
            return;
        };
        for step in &document.steps {
            if step.number > after {
                let inline = step.content.len() <= INLINE_BYTES;
                let told = Change::Step {
                    document: name.to_owned(),
                    number: step.number,
                    by: step.by,
                    answers: step.answers,
                    digest: step.digest,
                    size: step.content.len() as u64,
                    inline,
                };
                let body = if inline { &step.content[..] } else { &[] };
                self.room.send(LiveFrameClass::Change, to, &told, body);
            }
        }
    }

    /// The change that this guest sent last does not go in.
    pub fn refuse(&mut self, name: &str, seat: Seat, refusal: Refusal) {
        let key = (seat, name.to_owned());
        if let Some(open) = self.open.remove(&key) {
            let answer = Answer::Refused(refusal);
            self.answered.insert(key, (open.number, answer));
            self.answer(seat, name, open.number, answer);
        }
    }

    fn answer(&mut self, seat: Seat, name: &str, change: u64, answer: Answer) {
        let answered = HostSays::Answered {
            document: name.to_owned(),
            change,
            answer,
        };
        self.say(Some(seat), &answered);
    }

    /// The content of a document that was asked for with
    /// [`HostEvent::Needed`].
    pub fn provide(&mut self, name: &str, content: Content, now: Duration) {
        let Some(document) = self.documents.get_mut(name) else {
            return;
        };
        document.needed = false;
        let digest = Digest::of(&content);
        let entry = &mut document.entry;
        if entry.number > entry.version.number {
            entry.version = Version {
                number: entry.number,
                digest,
                size: content.len() as u64,
            };
            document.content = Some(content);
            document.drop_old_steps();
            self.announce(name, None);
        } else if digest == entry.version.digest {
            document.content = Some(content);
            document.lent = true;
            document.asked = now;
        }
    }

    /// The document is no longer part of the project.
    pub fn remove(&mut self, name: &str) {
        if let Some(document) = self.documents.remove(name) {
            self.counted.insert(name.to_owned(), document.entry.number);
            self.open.retain(|(_, open), _| open != name);
            self.events.retain(|event| match event {
                HostEvent::Drawn { document, .. } | HostEvent::Needed { document } => {
                    document != name
                }
                HostEvent::RunAsked { .. } | HostEvent::PeopleChanged => true,
            });
            for fetcher in self.fetchers.values_mut() {
                fetcher.forget_document(name);
            }
            let removed = HostSays::Removed {
                document: name.to_owned(),
            };
            self.say(None, &removed);
        }
    }

    fn say(&mut self, to: Option<Seat>, says: &HostSays) {
        self.room.send(LiveFrameClass::Host, to, says, &[]);
    }

    pub fn answer_run(&mut self, seat: Seat, yes: bool) {
        self.run_asks.retain(|asks| *asks != seat);
        self.say(Some(seat), &HostSays::RunAnswer { yes });
    }

    /// Tell everybody how the run stands.
    pub fn show_run(&mut self, state: RunState) {
        self.say(
            None,
            &HostSays::Run {
                state: state.clone(),
            },
        );
        self.run = Some(state);
    }

    /// Say what the host is at.
    pub fn be_at(&mut self, activity: Activity, now: Duration) {
        self.room.be_at(activity, now);
    }

    /// Say where the host's pointer and screen are.
    pub fn place(&mut self, pointer: Option<Point>, view: Option<View>, now: Duration) {
        self.room.place(pointer, view, now);
    }

    /// Call this several times a second.
    pub fn tick(&mut self, now: Duration) {
        self.room.show(now);
        for (name, document) in &mut self.documents {
            let idle = now >= document.asked + KEEP_LENT
                && !self
                    .serve
                    .iter()
                    .any(|(_, want)| want.item.document == *name);
            if document.lent && idle {
                document.content = None;
            }
        }
    }

    /// The connection is gone. Everything goes on once it is back.
    pub fn disconnect(&mut self) {
        self.room.disconnect();
        self.serve.clear();
        self.run_asks.clear();
        self.events.push_back(HostEvent::PeopleChanged);
    }

    pub fn receive(&mut self, bytes: &[u8], now: Duration) {
        match self.room.receive(bytes) {
            Heard::Nothing => {}
            Heard::Connected | Heard::RoleChanged => {
                self.events.push_back(HostEvent::PeopleChanged);
            }
            Heard::Arrived(seat) => {
                // It starts over: whatever it asked for before is lost.
                self.serve.retain(|(asks, _)| *asks != seat);
                if let Some(fetcher) = self.fetchers.get_mut(&seat) {
                    fetcher.start_over();
                }
                self.events.push_back(HostEvent::PeopleChanged);
            }
            Heard::Dropped(seat) => {
                self.forget_requests(seat);
                self.events.push_back(HostEvent::PeopleChanged);
            }
            Heard::Left(seat) => {
                self.forget_requests(seat);
                // What arrived in full counts, and the app still decides on
                // it. Nobody waits for the answer.
                self.fetchers.remove(&seat);
                self.open.retain(|(by, _), _| *by != seat);
                self.answered.retain(|(by, _), _| *by != seat);
                self.events.push_back(HostEvent::PeopleChanged);
            }
            Heard::Message(LiveFrameClass::Request, seat, content) => {
                if let Some((request, _)) = decode(content) {
                    self.requested(seat, request, now);
                }
            }
            Heard::Message(LiveFrameClass::Change, seat, content) => {
                if let Some((change, body)) = decode(content) {
                    self.changed(seat, change, body);
                }
            }
            Heard::Message(..) => {}
        }
    }

    fn forget_requests(&mut self, seat: Seat) {
        self.serve.retain(|(asks, _)| *asks != seat);
        self.run_asks.retain(|asks| *asks != seat);
    }

    fn requested(&mut self, seat: Seat, request: Request, now: Duration) {
        match request {
            Request::Documents => self.welcome(seat),
            Request::Pieces { of } => {
                for want in of {
                    if self.waits(&want)
                        && let Some(document) = self.documents.get_mut(&want.item.document)
                        && !document.needed
                    {
                        document.needed = true;
                        self.events.push_back(HostEvent::Needed {
                            document: want.item.document.clone(),
                        });
                    }
                    if let Some(document) = self.documents.get_mut(&want.item.document) {
                        document.asked = now;
                    }
                    self.serve.push_back((seat, want));
                }
            }
            Request::Steps { document, after } => {
                let there = self
                    .document(&document)
                    .is_some_and(|entry| (entry.steps_from..=entry.number).contains(&after));
                if there {
                    self.tell_steps(&document, after, Some(seat));
                } else {
                    self.announce(&document, Some(seat));
                }
            }
            Request::Answer { document, change } => self.account_for(seat, &document, change),
            Request::Run => {
                if !self.run_asks.contains(&seat) {
                    self.run_asks.push(seat);
                    self.events.push_back(HostEvent::RunAsked { by: seat });
                }
            }
        }
    }

    /// Say what came of a change. One that never arrived does not go in.
    fn account_for(&mut self, seat: Seat, name: &str, number: u64) {
        let key = (seat, name.to_owned());
        let answer = match self.answered.get(&key) {
            Some((last, answer)) if *last == number => *answer,
            _ => {
                let waits = self
                    .open
                    .get(&key)
                    .is_some_and(|open| open.number == number && open.arrived);
                if waits {
                    return;
                }
                self.open.remove(&key);
                if let Some(fetcher) = self.fetchers.get_mut(&seat) {
                    fetcher.forget(&Item {
                        document: name.to_owned(),
                        change: Some(number),
                    });
                }
                let answer = Answer::Refused(Refusal::NotAllowed);
                self.answered.insert(key, (number, answer));
                answer
            }
        };
        self.answer(seat, name, number, answer);
    }

    /// Somebody is here for the first time or again. What came of their
    /// changes goes first: the documents may have them in.
    fn welcome(&mut self, seat: Seat) {
        let place = match self.apps.iter().position(|app| *app == seat) {
            Some(place) => place,
            None => {
                self.apps.push(seat);
                self.apps.len() - 1
            }
        };
        let from = self.ids.end + ((place as u64) << IDS_OF_AN_APP);
        let ids = HostSays::Ids {
            from,
            to: from + (1 << IDS_OF_AN_APP),
        };
        self.say(Some(seat), &ids);
        let answers: Vec<(String, u64, Answer)> = self
            .answered
            .iter()
            .filter(|((by, _), _)| *by == seat)
            .map(|((_, name), (change, answer))| (name.clone(), *change, *answer))
            .collect();
        for (name, change, answer) in answers {
            self.answer(seat, &name, change, answer);
        }
        self.list(seat);
    }

    fn list(&mut self, seat: Seat) {
        let mut parts = vec![Vec::new()];
        let mut filled = 0;
        for entry in self.documents() {
            // Names and titles twice for escapes, and the rest of an entry.
            let size = 2 * (entry.name.len() + entry.title.len()) + 512;
            if filled + size > LIST_PART && filled > 0 {
                parts.push(Vec::new());
                filled = 0;
            }
            filled += size;
            if let Some(part) = parts.last_mut() {
                part.push(entry.clone());
            }
        }
        let last = parts.len() - 1;
        for (number, entries) in parts.into_iter().enumerate() {
            let part = HostSays::Documents {
                entries,
                first: number == 0,
                last: number == last,
            };
            self.say(Some(seat), &part);
        }
        if let Some(state) = self.run.clone() {
            self.say(Some(seat), &HostSays::Run { state });
        }
    }

    fn changed(&mut self, seat: Seat, change: Change, body: &[u8]) {
        match change {
            Change::Drawn {
                document,
                number,
                digest,
                size,
                inline,
            } => self.offered(seat, document, number, digest, size, inline.then_some(body)),
            Change::Piece { want } => {
                let arrived = self
                    .fetchers
                    .get_mut(&seat)
                    .and_then(|fetcher| fetcher.receive(&want, body));
                match arrived {
                    Some(Arrived::Complete(content)) => {
                        self.arrived(seat, &want.item.document, content);
                    }
                    Some(Arrived::Damaged) => {
                        self.refuse(&want.item.document, seat, Refusal::NotReadable);
                    }
                    Some(Arrived::Part) | None => {}
                }
                self.fetch(seat);
            }
            Change::NotThere { want } => {
                if let Some(fetcher) = self.fetchers.get_mut(&seat) {
                    fetcher.not_there(&want);
                }
                self.fetch(seat);
            }
            Change::Shared { .. } | Change::Step { .. } => {}
        }
    }

    fn offered(
        &mut self,
        seat: Seat,
        name: String,
        number: u64,
        digest: Digest,
        size: u64,
        content: Option<&[u8]>,
    ) {
        let key = (seat, name);
        if let Some((last, answer)) = self.answered.get(&key).copied()
            && number <= last
        {
            if number == last {
                self.answer(seat, &key.1, number, answer);
            }
            return;
        }
        let name = key.1.clone();
        let again = self
            .open
            .get(&key)
            .is_some_and(|open| open.number == number && open.arrived);
        if again {
            return;
        }
        let arrived = false;
        self.open.insert(key, Open { number, arrived });
        let looks = self
            .room
            .person(seat)
            .is_none_or(|person| person.role == LiveRole::Looks);
        if looks {
            self.refuse(&name, seat, Refusal::NotAllowed);
        } else if !self.documents.contains_key(&name) {
            self.refuse(&name, seat, Refusal::NotThere);
        } else if size > LARGEST_DRAWN {
            self.refuse(&name, seat, Refusal::NotReadable);
        } else if let Some(content) = content {
            if Digest::of(content) == digest {
                self.arrived(seat, &name, content.into());
            } else {
                self.refuse(&name, seat, Refusal::NotReadable);
            }
        } else {
            let item = Item {
                document: name,
                change: Some(number),
            };
            self.fetchers
                .entry(seat)
                .or_default()
                .want(item, digest, size, 0);
            self.fetch(seat);
        }
    }

    fn arrived(&mut self, seat: Seat, name: &str, content: Content) {
        if let Some(open) = self.open.get_mut(&(seat, name.to_owned())) {
            open.arrived = true;
            self.events.push_back(HostEvent::Drawn {
                document: name.to_owned(),
                content,
                by: seat,
            });
        }
    }

    fn fetch(&mut self, seat: Seat) {
        let requests = self
            .fetchers
            .get_mut(&seat)
            .map(Fetcher::requests)
            .unwrap_or_default();
        for of in requests {
            self.say(Some(seat), &HostSays::Pieces { of });
        }
    }
}
