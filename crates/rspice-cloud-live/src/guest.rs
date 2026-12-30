//! A guest's side: it shows what the host shares, and sends what the guest
//! changes.

use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    mem,
    ops::Range,
    time::Duration,
};

use rspice_cloud_contract::{LiveFrameClass, LiveRole};

use crate::{
    message::{
        Activity, Answer, Change, DocumentKind, Entry, HostSays, Item, Point, Refusal, Request,
        RunState, Seat, View, Want, decode,
    },
    room::{Heard, Outgoing, Person, Room},
    transfer::{Arrived, Content, Digest, Fetcher, INLINE_BYTES, piece},
};

/// A result of at most this size comes by itself. Somebody has to ask for a
/// larger one.
pub const AUTOMATIC_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum GuestEvent {
    /// A document is here as a whole. With `taken`, the change that this app
    /// sent is in it.
    Content {
        document: String,
        content: Content,
        taken: bool,
    },
    /// Somebody changed a document, from the state that the last event about
    /// it told. With `taken`, this is what came of the change that this app
    /// sent.
    Changed {
        document: String,
        content: Content,
        by: Option<Seat>,
        taken: bool,
    },
    /// The change that this app sent does not go in.
    Refused {
        document: String,
        refusal: Refusal,
    },
    /// The project no longer has the document. What this app sent and has no
    /// answer to is lost.
    Removed {
        document: String,
    },
    Run(RunState),
    RunAnswered {
        yes: bool,
    },
    /// Somebody came or went, or may do something else.
    PeopleChanged,
}

impl GuestEvent {
    /// Whether an app that has not read `earlier` yet can do without it.
    fn replaces(&self, earlier: &Self) -> bool {
        match (self, earlier) {
            (
                Self::Content { document, .. } | Self::Removed { document },
                Self::Content {
                    document: before, ..
                }
                | Self::Changed {
                    document: before, ..
                },
            ) => document == before,
            (Self::Run(_), Self::Run(RunState::Running { .. }))
            | (Self::PeopleChanged, Self::PeopleChanged) => true,
            _ => false,
        }
    }
}

struct Document {
    entry: Entry,
    /// The state that this app holds.
    have: Option<Have>,
    /// Changes that came and lead on from there, or from a later state.
    ahead: BTreeMap<u64, Step>,
    /// This app asked for the changes that it missed.
    asked: bool,
    mine: Option<Mine>,
}

struct Have {
    number: u64,
    /// `None` once changes came on top of what was fetched.
    digest: Option<Digest>,
}

struct Step {
    by: Option<Seat>,
    taken: bool,
    digest: Digest,
    size: u64,
    /// `None` while its pieces are on their way.
    content: Option<Content>,
}

/// The change that this app sent and has no answer to.
struct Mine {
    number: u64,
    digest: Digest,
    content: Content,
    /// It is in, as the document's change of this number. That one has yet to
    /// come.
    taken: Option<u64>,
}

impl Document {
    const fn new(entry: Entry) -> Self {
        Self {
            entry,
            have: None,
            ahead: BTreeMap::new(),
            asked: false,
            mine: None,
        }
    }

    fn is_current(&self) -> bool {
        (self.have.as_ref()).is_some_and(|have| have.number == self.entry.number)
    }

    fn change(&self, number: u64) -> Item {
        Item {
            document: self.entry.name.clone(),
            change: Some(number),
        }
    }

    fn whole(&self) -> Item {
        Item {
            document: self.entry.name.clone(),
            change: None,
        }
    }

    /// The host shares it again: what this app holds may be just that.
    fn shared(&mut self, entry: Entry) {
        self.entry = entry;
        let version = &self.entry.version;
        if let Some(have) = &mut self.have
            && have.digest == Some(version.digest)
            && version.number == self.entry.number
            && self.mine.is_none()
        {
            have.number = version.number;
        }
    }
}

pub struct Guest {
    room: Room,
    documents: BTreeMap<String, Document>,
    /// Parts of a list that is not complete yet.
    list: Vec<Entry>,
    listed: bool,
    /// The list is from this connection.
    current: bool,
    /// The app that counted the changes.
    counts: Option<Seat>,
    ids: Option<Range<u64>>,
    /// Large results that somebody asked for.
    wanted: HashSet<String>,
    fetcher: Fetcher,
    /// Counts the changes that this app sent.
    drawn: u64,
    /// Pieces that the host asked for.
    serve: VecDeque<Want>,
    looks_at: Option<String>,
    events: VecDeque<GuestEvent>,
}

impl Guest {
    #[must_use]
    pub fn new(me: Seat) -> Self {
        Self {
            room: Room::new(me, LiveRole::Looks),
            documents: BTreeMap::new(),
            list: Vec::new(),
            listed: false,
            current: false,
            counts: None,
            ids: None,
            wanted: HashSet::new(),
            fetcher: Fetcher::default(),
            drawn: 0,
            serve: VecDeque::new(),
            looks_at: None,
            events: VecDeque::new(),
        }
    }

    #[must_use]
    pub const fn connected(&self) -> bool {
        self.room.connected()
    }

    #[must_use]
    pub const fn role(&self) -> LiveRole {
        self.room.role()
    }

    #[must_use]
    pub fn host_connected(&self) -> bool {
        self.host().is_some()
    }

    fn host(&self) -> Option<Seat> {
        self.room
            .people()
            .find(|person| person.role == LiveRole::Hosts)
            .map(|person| person.seat)
    }

    pub fn people(&self) -> impl Iterator<Item = &Person> {
        self.room.people()
    }

    /// The host's documents, by name. Empty until the first list arrived.
    pub fn documents(&self) -> impl Iterator<Item = &Entry> {
        self.documents.values().map(|document| &document.entry)
    }

    #[must_use]
    pub fn document(&self, name: &str) -> Option<&Entry> {
        self.documents.get(name).map(|document| &document.entry)
    }

    /// Whether the list of documents has arrived.
    #[must_use]
    pub const fn listed(&self) -> bool {
        self.listed
    }

    /// The numbers for new objects of this app. Nobody else in the session
    /// uses them. They are there once the documents are listed.
    #[must_use]
    pub fn ids(&self) -> Option<Range<u64>> {
        self.ids.clone()
    }

    /// Whether this app holds the present state of a document.
    #[must_use]
    pub fn is_current(&self, name: &str) -> bool {
        self.documents.get(name).is_some_and(Document::is_current)
    }

    /// Bytes received and bytes in all, while a document is on its way.
    #[must_use]
    pub fn progress(&self, name: &str) -> Option<(u64, u64)> {
        self.fetcher.progress(name)
    }

    /// Whether a change of this app has no answer yet.
    #[must_use]
    pub fn unanswered(&self, name: &str) -> bool {
        self.documents
            .get(name)
            .is_some_and(|document| document.mine.is_some())
    }

    pub fn next_event(&mut self) -> Option<GuestEvent> {
        self.events.pop_front()
    }

    /// An app whose window is hidden does not read its events for a while. A
    /// document that comes as a whole then makes the earlier ones superfluous,
    /// except for what they said of this app's own change.
    fn tell(&mut self, mut event: GuestEvent) {
        if let GuestEvent::Content {
            document, taken, ..
        } = &mut event
        {
            *taken |= self.events.iter().any(|earlier| match earlier {
                GuestEvent::Content {
                    document: before,
                    taken,
                    ..
                }
                | GuestEvent::Changed {
                    document: before,
                    taken,
                    ..
                } => *taken && before == document,
                _ => false,
            });
        }
        self.events.retain(|earlier| !event.replaces(earlier));
        self.events.push_back(event);
    }

    /// The next message for the connection. Take it only when the connection
    /// can send it: pieces come after everything else.
    pub fn next_outgoing(&mut self) -> Option<Outgoing> {
        if let Some(outgoing) = self.room.next() {
            return Some(outgoing);
        }
        let want = self.serve.pop_front()?;
        let content = self
            .documents
            .get(&want.item.document)
            .and_then(|document| document.mine.as_ref())
            .filter(|mine| Some(mine.number) == want.item.change && mine.digest == want.digest)
            .map(|mine| mine.content.clone());
        let bytes = content
            .as_deref()
            .and_then(|content| piece(content, want.offset));
        let (change, bytes) = match bytes {
            Some(bytes) => (Change::Piece { want }, bytes),
            None => (Change::NotThere { want }, &[][..]),
        };
        self.room.send(LiveFrameClass::Change, None, &change, bytes);
        self.room.next()
    }

    fn ask_host(&mut self, request: &Request) {
        self.room.send(LiveFrameClass::Request, None, request, &[]);
    }

    /// Send a change to a document, as it is after all events that came so far.
    /// The answer is the event that says so. Only then can the next change to
    /// this document go: returns whether this one did.
    pub fn change(&mut self, name: &str, content: Content) -> bool {
        let Some(document) = self.documents.get_mut(name) else {
            return false;
        };
        if document.mine.is_some() {
            return false;
        }
        self.drawn += 1;
        document.mine = Some(Mine {
            number: self.drawn,
            digest: Digest::of(&content),
            content,
            taken: None,
        });
        if self.current {
            self.offer(name);
        }
        true
    }

    /// Send the change to a document that has no answer yet. The server passes
    /// on no change of somebody who only looks, so they ask what came of it.
    fn offer(&mut self, name: &str) {
        let mine = self
            .documents
            .get(name)
            .and_then(|document| document.mine.as_ref())
            .filter(|mine| mine.taken.is_none());
        if let Some(mine) = mine {
            if self.role() == LiveRole::Looks {
                let change = mine.number;
                return self.ask_host(&Request::Answer {
                    document: name.to_owned(),
                    change,
                });
            }
            let inline = mine.content.len() <= INLINE_BYTES;
            let drawn = Change::Drawn {
                document: name.to_owned(),
                number: mine.number,
                digest: mine.digest,
                size: mine.content.len() as u64,
                inline,
            };
            let body = if inline { &mine.content[..] } else { &[] };
            self.room.send(LiveFrameClass::Change, None, &drawn, body);
        }
    }

    /// Fetch a result that is too large to come by itself.
    pub fn get(&mut self, name: &str) {
        self.wanted.insert(name.to_owned());
        self.fetch(name);
    }

    /// Fetch a document as a whole again, because the app cannot go on from
    /// what it holds of it.
    pub fn start_anew(&mut self, name: &str) {
        if let Some(document) = self.documents.get_mut(name) {
            document.have = None;
        }
        self.fetch(name);
    }

    pub fn ask_to_run(&mut self) {
        self.ask_host(&Request::Run);
    }

    /// Say what this person is at. The document that is on screen comes first.
    pub fn be_at(&mut self, activity: Activity, now: Duration) {
        if self.looks_at != activity.looks_at {
            let before = mem::replace(&mut self.looks_at, activity.looks_at.clone());
            for name in [&before, &activity.looks_at].into_iter().flatten() {
                self.fetch(name);
            }
        }
        self.room.be_at(activity, now);
    }

    /// Say where this person's pointer and screen are.
    pub fn place(&mut self, pointer: Option<Point>, view: Option<View>, now: Duration) {
        self.room.place(pointer, view, now);
    }

    /// Call this several times a second.
    pub fn tick(&mut self, now: Duration) {
        self.room.show(now);
    }

    /// The connection is gone. Everything goes on once it is back.
    pub fn disconnect(&mut self) {
        self.room.disconnect();
        self.serve.clear();
        self.current = false;
        self.tell(GuestEvent::PeopleChanged);
    }

    pub fn receive(&mut self, bytes: &[u8]) {
        match self.room.receive(bytes) {
            Heard::Nothing => {}
            Heard::Connected => {
                if self.host_connected() {
                    self.start_over();
                }
                self.tell(GuestEvent::PeopleChanged);
            }
            Heard::Arrived(seat) => {
                if self.host() == Some(seat) && self.connected() {
                    self.start_over();
                }
                self.tell(GuestEvent::PeopleChanged);
            }
            Heard::Dropped(_) | Heard::Left(_) => {
                self.current &= self.host_connected();
                self.tell(GuestEvent::PeopleChanged);
            }
            Heard::RoleChanged => {
                if self.current {
                    let names: Vec<String> = self.documents.keys().cloned().collect();
                    for name in names {
                        self.offer(&name);
                    }
                }
                self.tell(GuestEvent::PeopleChanged);
            }
            Heard::Message(LiveFrameClass::Change, _, content) => {
                if let Some((change, body)) = decode(content) {
                    self.changed(change, body);
                }
            }
            Heard::Message(LiveFrameClass::Host, _, content) => {
                if let Some((says, _)) = decode(content) {
                    self.told(says);
                }
            }
            Heard::Message(..) => {}
        }
    }

    /// This app or the host was away. The list says what is to be fetched and
    /// sent again.
    fn start_over(&mut self) {
        self.fetcher.start_over();
        self.serve.clear();
        self.list.clear();
        self.current = false;
        let host = self.host();
        for document in self.documents.values_mut() {
            document.asked = false;
            if self.counts != host {
                // Another app counts anew.
                if let Some(have) = &mut document.have {
                    have.number = 0;
                }
                document.ahead.clear();
            }
        }
        self.counts = host;
        self.ask_host(&Request::Documents);
    }

    fn told(&mut self, says: HostSays) {
        match says {
            HostSays::Documents {
                entries,
                first,
                last,
            } => {
                if first {
                    self.list.clear();
                }
                self.list.extend(entries);
                if last {
                    self.take_list();
                }
            }
            HostSays::Removed { document } => self.removed(&document),
            HostSays::Pieces { of } => self.serve.extend(of),
            HostSays::Answered {
                document,
                change,
                answer,
            } => self.answered(&document, change, answer),
            HostSays::Ids { from, to } => self.ids = Some(from..to),
            HostSays::Run { state } => self.tell(GuestEvent::Run(state)),
            HostSays::RunAnswer { yes } => self.tell(GuestEvent::RunAnswered { yes }),
        }
    }

    fn take_list(&mut self) {
        let list = mem::take(&mut self.list);
        let names: HashSet<&str> = list.iter().map(|entry| entry.name.as_str()).collect();
        let gone: Vec<String> = self
            .documents
            .keys()
            .filter(|name| !names.contains(name.as_str()))
            .cloned()
            .collect();
        for name in gone {
            self.removed(&name);
        }
        self.listed = true;
        self.current = true;
        let mut names = Vec::with_capacity(list.len());
        for entry in list {
            names.push(entry.name.clone());
            self.take_entry(entry);
        }
        for name in names {
            self.offer(&name);
            self.catch_up(&name);
        }
        self.request();
    }

    fn take_entry(&mut self, entry: Entry) {
        if let Some(document) = self.documents.get_mut(&entry.name) {
            document.shared(entry);
        } else {
            self.documents
                .insert(entry.name.clone(), Document::new(entry));
        }
    }

    fn removed(&mut self, name: &str) {
        self.wanted.remove(name);
        self.fetcher.forget_document(name);
        if self.documents.remove(name).is_some() {
            self.tell(GuestEvent::Removed {
                document: name.to_owned(),
            });
        }
    }

    fn answered(&mut self, name: &str, change: u64, answer: Answer) {
        let Some(document) = self.documents.get_mut(name) else {
            return;
        };
        let Some(mine) = document.mine.as_mut().filter(|mine| mine.number == change) else {
            return;
        };
        match answer {
            Answer::Taken(number) => mine.taken = Some(number),
            Answer::Refused(refusal) => {
                document.mine = None;
                self.tell(GuestEvent::Refused {
                    document: name.to_owned(),
                    refusal,
                });
            }
        }
    }

    fn changed(&mut self, change: Change, body: &[u8]) {
        match change {
            Change::Shared { entry, inline } => {
                let name = entry.name.clone();
                let version = entry.version;
                self.take_entry(entry);
                if inline && self.current && Digest::of(body) == version.digest {
                    self.arrived(&name, version.digest, body.into());
                }
                self.fetch(&name);
            }
            Change::Step {
                document,
                number,
                by,
                answers,
                digest,
                size,
                inline,
            } => {
                let me = self.room.me();
                let Some(known) = self.documents.get_mut(&document) else {
                    return;
                };
                if number > known.entry.number {
                    known.entry.number = number;
                    known.entry.by = by;
                }
                let content = (inline && Digest::of(body) == digest).then(|| body.into());
                if known.have.as_ref().is_none_or(|have| have.number < number) {
                    let mine = known.mine.as_ref().map(|mine| mine.number);
                    let taken = by == Some(me) && answers.is_some() && answers == mine;
                    let step = Step {
                        by,
                        taken,
                        digest,
                        size,
                        content,
                    };
                    known.ahead.insert(number, step);
                }
                self.fetch(&document);
            }
            Change::Piece { want } => {
                if let Some(Arrived::Complete(content)) = self.fetcher.receive(&want, body) {
                    let Item { document, change } = want.item;
                    if let Some(number) = change {
                        if let Some(known) = self.documents.get_mut(&document)
                            && let Some(step) = known.ahead.get_mut(&number)
                        {
                            step.content = Some(content);
                        }
                    } else {
                        self.arrived(&document, want.digest, content);
                    }
                    self.catch_up(&document);
                }
                self.request();
            }
            Change::NotThere { want } => {
                self.fetcher.not_there(&want);
                if let Some(known) = self.documents.get_mut(&want.item.document)
                    && let Some(number) = want.item.change
                    && let Some(step) = known.ahead.remove(&number)
                {
                    // The document that comes instead has this app's change in.
                    if step.taken
                        && let Some(mine) = &mut known.mine
                    {
                        mine.taken = Some(number);
                    }
                    // Without it the later changes lead nowhere.
                    known.have = None;
                    self.catch_up(&want.item.document);
                }
                self.request();
            }
            Change::Drawn { .. } => {}
        }
    }

    /// A document is here as a whole.
    fn arrived(&mut self, name: &str, digest: Digest, content: Content) {
        let Some(document) = self.documents.get_mut(name) else {
            return;
        };
        let version = document.entry.version;
        let newer = document
            .have
            .as_ref()
            .is_none_or(|have| have.number < version.number);
        if version.digest != digest || !newer {
            return;
        }
        document.have = Some(Have {
            number: version.number,
            digest: Some(digest),
        });
        let later = document.ahead.split_off(&(version.number + 1));
        let in_it = mem::replace(&mut document.ahead, later);
        document.asked = false;
        let taken = in_it.values().any(|step| step.taken)
            || document
                .mine
                .as_ref()
                .is_some_and(|mine| mine.taken.is_some_and(|number| number <= version.number));
        if taken {
            document.mine = None;
        }
        self.fetcher.forget(&document.whole());
        self.tell(GuestEvent::Content {
            document: name.to_owned(),
            content,
            taken,
        });
    }

    fn fetch(&mut self, name: &str) {
        self.catch_up(name);
        self.request();
    }

    /// Go on to the present state as far as what is here leads, and note what
    /// is missing for the rest.
    fn catch_up(&mut self, name: &str) {
        while let Some(event) = self.next_change(name) {
            self.tell(event);
        }
        let Some(document) = self.documents.get_mut(name).filter(|_| self.current) else {
            return;
        };
        if document.is_current() {
            return self.fetcher.forget(&document.whole());
        }
        let rank = match document.entry.kind {
            DocumentKind::Project => 0,
            _ if self.looks_at.as_deref() == Some(name) => 1,
            DocumentKind::Sheet => 2,
            DocumentKind::File => 3,
            DocumentKind::Result => 4,
        };
        if let Some(have) = document.have.as_ref().map(|have| have.number) {
            if let Some(next) = document.ahead.get(&(have + 1)) {
                let item = document.change(have + 1);
                return self.fetcher.want(item, next.digest, next.size, rank);
            }
            if have >= document.entry.steps_from {
                if !mem::replace(&mut document.asked, true) {
                    self.ask_host(&Request::Steps {
                        document: name.to_owned(),
                        after: have,
                    });
                }
                return;
            }
        }
        let version = document.entry.version;
        let large = document.entry.kind == DocumentKind::Result && version.size > AUTOMATIC_BYTES;
        if !large || self.wanted.contains(name) {
            let item = document.whole();
            self.fetcher.want(item, version.digest, version.size, rank);
        }
    }

    /// The change that leads on from what this app holds, if it is here.
    fn next_change(&mut self, name: &str) -> Option<GuestEvent> {
        let document = self.documents.get_mut(name)?;
        let have = document.have.as_mut()?;
        let number = have.number + 1;
        let content = document.ahead.get_mut(&number)?.content.take()?;
        let step = document.ahead.remove(&number)?;
        *have = Have {
            number,
            digest: None,
        };
        if step.taken {
            document.mine = None;
        }
        Some(GuestEvent::Changed {
            document: name.to_owned(),
            content,
            by: step.by,
            taken: step.taken,
        })
    }

    fn request(&mut self) {
        if self.host_connected() {
            for of in self.fetcher.requests() {
                self.ask_host(&Request::Pieces { of });
            }
        }
    }
}
