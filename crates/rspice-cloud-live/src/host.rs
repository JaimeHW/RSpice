//! The host's side: it holds the documents, and decides who edits which sheet.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    mem,
    time::Duration,
};

use rspice_cloud_contract::{LiveFrameClass, LiveRole};

use crate::{
    message::{
        Activity, Change, DocumentKind, Entry, HostSays, Point, Refusal, Request, RunState, Seat,
        Version, View, Want, decode,
    },
    room::{Heard, Outgoing, Person, Room},
    transfer::{Arrived, Content, Digest, Fetcher, INLINE_BYTES, piece},
};

/// How long the right to edit waits for somebody whose connection broke.
pub const COME_BACK: Duration = Duration::from_secs(60);
/// How long the content of a large document stays after the last request.
const KEEP_LENT: Duration = Duration::from_secs(60);
/// The largest sheet that a guest can make the host's app hold in memory.
const LARGEST_DRAWN: u64 = 64 * 1024 * 1024;
/// A part of the list of documents fills at most half of a message.
const LIST_PART: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
    /// A guest changed a sheet. Read the content into the project, and answer
    /// with [`Host::accept`] or [`Host::refuse`].
    Drawn {
        document: String,
        content: Content,
        by: Seat,
    },
    /// Somebody else edits a sheet now, or nobody but the host does.
    EditorChanged {
        document: String,
        editor: Option<Seat>,
    },
    /// Somebody fetches a document whose content the host's app holds. Answer
    /// with [`Host::provide`].
    Needed { document: String },
    /// Somebody asks for a run. Answer with [`Host::answer_run`].
    RunAsked { by: Seat },
    /// Somebody came or went, or may do something else.
    PeopleChanged,
}

struct Document {
    entry: Entry,
    /// `None` while only the host's app holds it.
    content: Option<Content>,
    /// The app holds it too, so it can go once nobody asks for it.
    lent: bool,
    asked: Duration,
    needed: bool,
}

struct Ask {
    seat: Seat,
    document: String,
    from: Digest,
    sent: Option<Digest>,
}

pub struct Host {
    room: Room,
    documents: BTreeMap<String, Document>,
    /// Pieces that guests asked for, in order.
    serve: VecDeque<(Seat, Want)>,
    /// What the host fetches from each guest who draws.
    fetchers: HashMap<Seat, Fetcher>,
    /// Changes that arrived and wait for the app's answer.
    drawn: HashMap<String, (Seat, Content, Digest)>,
    /// Editors whose connection broke, and when.
    dropped: HashMap<Seat, Duration>,
    /// The sheet that the host has in hand this moment, and who asked for it.
    in_hand: Option<String>,
    waiting: Vec<Ask>,
    run_asks: Vec<Seat>,
    run: Option<RunState>,
    events: VecDeque<HostEvent>,
}

impl Host {
    #[must_use]
    pub fn new(me: Seat) -> Self {
        Self {
            room: Room::new(me, LiveRole::Hosts),
            documents: BTreeMap::new(),
            serve: VecDeque::new(),
            fetchers: HashMap::new(),
            drawn: HashMap::new(),
            dropped: HashMap::new(),
            in_hand: None,
            waiting: Vec::new(),
            run_asks: Vec::new(),
            run: None,
            events: VecDeque::new(),
        }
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
    /// can send it: pieces of documents come after everything else.
    pub fn next_outgoing(&mut self) -> Option<Outgoing> {
        loop {
            if let Some(outgoing) = self.room.next() {
                return Some(outgoing);
            }
            let ready = self.serve.iter().position(|(_, want)| {
                self.documents.get(&want.document).is_none_or(|document| {
                    document.content.is_some() || document.entry.version.digest != want.digest
                })
            })?;
            let (seat, want) = self.serve.remove(ready)?;
            let content = self
                .documents
                .get(&want.document)
                .filter(|document| document.entry.version.digest == want.digest)
                .and_then(|document| document.content.clone());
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

    /// Share a document, or its new content. Content that has not changed goes
    /// nowhere.
    pub fn share(&mut self, name: &str, kind: DocumentKind, title: &str, content: Content) {
        let digest = Digest::of(&content);
        if self.put(name, kind, title, digest, content.len() as u64) {
            if let Some(document) = self.documents.get_mut(name) {
                document.content = Some(content);
            }
            self.announce(name);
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
            self.announce(name);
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
        let known = self.documents.get(name);
        let number = match known {
            Some(known) if known.entry.version.digest == digest && known.entry.title == title => {
                return false;
            }
            Some(known) => known.entry.version.number + 1,
            None => 1,
        };
        let changed = known.is_some_and(|known| known.entry.version.digest != digest);
        if changed {
            self.release(name, Some(Refusal::Changed { by: None }));
        }
        let editor = self
            .documents
            .get(name)
            .and_then(|known| known.entry.editor);
        let entry = Entry {
            name: name.to_owned(),
            kind,
            title: title.to_owned(),
            version: Version {
                number,
                digest,
                size,
            },
            by: None,
            editor,
        };
        self.documents.insert(
            name.to_owned(),
            Document {
                entry,
                content: None,
                lent: false,
                asked: Duration::ZERO,
                needed: false,
            },
        );
        true
    }

    /// Tell everybody about a document's present state.
    fn announce(&mut self, name: &str) {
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
            self.room
                .send(LiveFrameClass::Change, None, &shared, content);
        }
    }

    /// The content of a document that was asked for. Content that is not what
    /// was shared is ignored.
    pub fn provide(&mut self, name: &str, content: Content, now: Duration) {
        if let Some(document) = self.documents.get_mut(name) {
            document.needed = false;
            if Digest::of(&content) == document.entry.version.digest {
                document.content = Some(content);
                document.lent = true;
                document.asked = now;
            }
        }
    }

    /// The document is no longer part of the project.
    pub fn remove(&mut self, name: &str) {
        self.release(name, Some(Refusal::NotThere));
        if self.documents.remove(name).is_some() {
            let removed = HostSays::Removed {
                document: name.to_owned(),
            };
            self.say(None, &removed);
        }
    }

    fn say(&mut self, to: Option<Seat>, says: &HostSays) {
        self.room.send(LiveFrameClass::Host, to, says, &[]);
    }

    /// The host is in the middle of a gesture on this sheet. Nobody gets the
    /// right to edit it before the gesture ends.
    pub fn hold(&mut self, document: Option<&str>) {
        if self.in_hand.as_deref() != document {
            self.in_hand = document.map(str::to_owned);
            for ask in mem::take(&mut self.waiting) {
                self.ask(ask);
            }
        }
    }

    /// The host edits the sheet again.
    pub fn take_over(&mut self, document: &str) {
        self.release(document, Some(Refusal::TakenBack));
    }

    /// The content that arrived with [`HostEvent::Drawn`] is in the project.
    pub fn accept(&mut self, name: &str) {
        let Some((seat, content, digest)) = self.drawn.remove(name) else {
            return;
        };
        if let Some(document) = self.documents.get_mut(name) {
            document.entry.version = Version {
                number: document.entry.version.number + 1,
                digest,
                size: content.len() as u64,
            };
            document.entry.by = Some(seat);
            document.content = Some(content);
            document.lent = false;
            self.announce(name);
        }
    }

    /// The app could not read that content.
    pub fn refuse(&mut self, name: &str) {
        self.release(name, Some(Refusal::NotReadable));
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
        let late: Vec<Seat> = self
            .dropped
            .iter()
            .filter(|(_, since)| now >= **since + COME_BACK)
            .map(|(seat, _)| *seat)
            .collect();
        for seat in late {
            self.gone(seat);
        }
        for (name, document) in &mut self.documents {
            let idle = now >= document.asked + KEEP_LENT
                && !self.serve.iter().any(|(_, want)| want.document == *name);
            if document.lent && idle {
                document.content = None;
            }
        }
    }

    /// The connection is gone. Everything goes on once it is back.
    pub fn disconnect(&mut self) {
        self.room.disconnect();
        self.serve.clear();
        // Who comes back is only known once the host is back.
        self.dropped.clear();
        self.run_asks.clear();
        self.waiting.clear();
        self.events.push_back(HostEvent::PeopleChanged);
    }

    pub fn receive(&mut self, bytes: &[u8], now: Duration) {
        match self.room.receive(bytes) {
            Heard::Nothing => {}
            Heard::Connected => {
                let editors: Vec<Seat> = self
                    .documents()
                    .filter_map(|entry| entry.editor)
                    .filter(|editor| self.room.person(*editor).is_none())
                    .collect();
                for editor in editors {
                    self.dropped.insert(editor, now);
                }
                self.events.push_back(HostEvent::PeopleChanged);
            }
            Heard::Arrived(seat) => {
                // It starts over: whatever it asked for before is lost.
                self.serve.retain(|(asks, _)| *asks != seat);
                self.dropped.remove(&seat);
                if let Some(fetcher) = self.fetchers.get_mut(&seat) {
                    fetcher.start_over();
                }
                self.events.push_back(HostEvent::PeopleChanged);
            }
            Heard::Dropped(seat) => {
                self.forget_requests(seat);
                self.dropped.insert(seat, now);
                self.events.push_back(HostEvent::PeopleChanged);
            }
            Heard::Left(seat) => {
                self.gone(seat);
                self.events.push_back(HostEvent::PeopleChanged);
            }
            Heard::RoleChanged(seat) => {
                let looks = self
                    .room
                    .person(seat)
                    .is_some_and(|person| person.role == LiveRole::Looks);
                if looks {
                    self.release_all(seat, Some(Refusal::NotAllowed));
                }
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
        self.waiting.retain(|ask| ask.seat != seat);
        self.run_asks.retain(|asks| *asks != seat);
    }

    /// Somebody left, or did not come back in time.
    fn gone(&mut self, seat: Seat) {
        self.forget_requests(seat);
        self.dropped.remove(&seat);
        self.fetchers.remove(&seat);
        self.release_all(seat, None);
    }

    fn release_all(&mut self, seat: Seat, refusal: Option<Refusal>) {
        let edited: Vec<String> = self
            .documents()
            .filter(|entry| entry.editor == Some(seat))
            .map(|entry| entry.name.clone())
            .collect();
        for name in edited {
            self.release(&name, refusal);
        }
    }

    /// Nobody but the host edits the sheet from now on. The editor hears why
    /// if there is a reason that they do not know.
    fn release(&mut self, name: &str, refusal: Option<Refusal>) {
        let editor = self
            .documents
            .get_mut(name)
            .and_then(|document| document.entry.editor.take());
        let Some(editor) = editor else {
            return;
        };
        self.drawn.remove(name);
        if let Some(fetcher) = self.fetchers.get_mut(&editor) {
            fetcher.forget(name);
        }
        if let Some(refusal) = refusal {
            self.may_not_edit(editor, name, refusal);
        }
        self.show_editor(name, None);
    }

    fn may_not_edit(&mut self, seat: Seat, name: &str, refusal: Refusal) {
        let answer = HostSays::MayNotEdit {
            document: name.to_owned(),
            refusal,
        };
        self.say(Some(seat), &answer);
    }

    fn show_editor(&mut self, name: &str, editor: Option<Seat>) {
        let editing = HostSays::Editing {
            document: name.to_owned(),
            editor,
        };
        self.say(None, &editing);
        self.events.push_back(HostEvent::EditorChanged {
            document: name.to_owned(),
            editor,
        });
    }

    fn requested(&mut self, seat: Seat, request: Request, now: Duration) {
        match request {
            Request::Documents => self.list(seat),
            Request::Pieces { of } => {
                for want in of {
                    if let Some(document) = self.documents.get_mut(&want.document) {
                        document.asked = now;
                        let here = document.entry.version.digest == want.digest;
                        if here && document.content.is_none() && !document.needed {
                            document.needed = true;
                            self.events.push_back(HostEvent::Needed {
                                document: want.document.clone(),
                            });
                        }
                    }
                    self.serve.push_back((seat, want));
                }
            }
            Request::Edit {
                document,
                from,
                sent,
            } => self.ask(Ask {
                seat,
                document,
                from,
                sent,
            }),
            Request::Done { document } => {
                self.waiting
                    .retain(|ask| ask.seat != seat || ask.document != document);
                let edits = self
                    .document(&document)
                    .is_some_and(|entry| entry.editor == Some(seat));
                if edits {
                    self.release(&document, None);
                }
            }
            Request::Run => {
                if !self.run_asks.contains(&seat) {
                    self.run_asks.push(seat);
                    self.events.push_back(HostEvent::RunAsked { by: seat });
                }
            }
        }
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

    fn ask(&mut self, ask: Ask) {
        let Some(person) = self.room.person(ask.seat) else {
            return;
        };
        let looks = person.role == LiveRole::Looks;
        let entry = self
            .documents
            .get(&ask.document)
            .map(|document| &document.entry)
            .filter(|entry| entry.kind == DocumentKind::Sheet);
        let refusal = match entry {
            _ if looks => Refusal::NotAllowed,
            None => Refusal::NotThere,
            Some(Entry {
                editor: Some(editor),
                ..
            }) if *editor != ask.seat => Refusal::Busy { editor: *editor },
            Some(_) if self.in_hand.as_ref() == Some(&ask.document) => {
                // Whoever comes back asks again, and is answered once.
                self.waiting.retain(|earlier| {
                    (earlier.seat, &earlier.document) != (ask.seat, &ask.document)
                });
                self.waiting.push(ask);
                return;
            }
            Some(entry) => {
                let digest = entry.version.digest;
                if ask.from == digest || ask.sent == Some(digest) {
                    self.grant(ask.seat, &ask.document, digest);
                    return;
                }
                let by = entry.by;
                self.release_if_editor(ask.seat, &ask.document);
                Refusal::Changed { by }
            }
        };
        self.may_not_edit(ask.seat, &ask.document, refusal);
    }

    /// Somebody who held the right built on another state than the present one.
    fn release_if_editor(&mut self, seat: Seat, name: &str) {
        let edits = self
            .document(name)
            .is_some_and(|entry| entry.editor == Some(seat));
        if edits {
            self.release(name, None);
        }
    }

    fn grant(&mut self, seat: Seat, name: &str, from: Digest) {
        let may_edit = HostSays::MayEdit {
            document: name.to_owned(),
            from,
        };
        self.say(Some(seat), &may_edit);
        if let Some(document) = self.documents.get_mut(name)
            && document.entry.editor.replace(seat) != Some(seat)
        {
            self.show_editor(name, Some(seat));
        }
    }

    fn changed(&mut self, seat: Seat, change: Change, body: &[u8]) {
        match change {
            Change::Drawn {
                document,
                version,
                from,
                inline,
            } => self.offered(seat, &document, version, from, inline.then_some(body)),
            Change::Piece { want } => {
                let arrived = self
                    .fetchers
                    .get_mut(&seat)
                    .and_then(|fetcher| fetcher.receive(&want, body));
                match arrived {
                    Some(Arrived::Complete(content)) => {
                        self.arrived(seat, &want.document, content, want.digest);
                    }
                    Some(Arrived::Damaged) => self.refuse(&want.document),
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
            Change::Shared { .. } => {}
        }
    }

    fn offered(
        &mut self,
        seat: Seat,
        name: &str,
        version: Version,
        from: Digest,
        content: Option<&[u8]>,
    ) {
        let Some(entry) = self.document(name) else {
            return self.may_not_edit(seat, name, Refusal::NotThere);
        };
        if entry.editor != Some(seat) {
            // They lost the right while this was on its way.
            let refusal = match entry.editor {
                Some(editor) => Refusal::Busy { editor },
                None => Refusal::Changed { by: entry.by },
            };
            return self.may_not_edit(seat, name, refusal);
        }
        if entry.version.digest != from {
            let by = entry.by;
            return self.release(name, Some(Refusal::Changed { by }));
        }
        if version.size > LARGEST_DRAWN {
            return self.refuse(name);
        }
        match content {
            Some(content) if Digest::of(content) == version.digest => {
                self.arrived(seat, name, content.into(), version.digest);
            }
            Some(_) => self.refuse(name),
            None => {
                self.fetchers
                    .entry(seat)
                    .or_default()
                    .want(name, version.digest, version.size, 0);
                self.fetch(seat);
            }
        }
    }

    fn arrived(&mut self, seat: Seat, name: &str, content: Content, digest: Digest) {
        self.drawn
            .insert(name.to_owned(), (seat, content.clone(), digest));
        self.events.push_back(HostEvent::Drawn {
            document: name.to_owned(),
            content,
            by: seat,
        });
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
