//! A guest's side: it shows what the host shares, and draws when it may.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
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

/// A result of at most this size comes by itself. Somebody has to ask for a
/// larger one.
pub const AUTOMATIC_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum GuestEvent {
    /// The content of a document is here. It is never one that this app edits.
    Content {
        document: String,
        content: Content,
    },
    Removed {
        document: String,
    },
    MayEdit {
        document: String,
    },
    /// The right to edit is refused or gone. `unsent` is what was drawn and
    /// never reached the host. The host's content follows.
    MayNotEdit {
        document: String,
        refusal: Refusal,
        unsent: Option<Content>,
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
                },
            ) => document == before,
            (Self::Run(_), Self::Run(RunState::Running { .. }))
            | (Self::PeopleChanged, Self::PeopleChanged) => true,
            _ => false,
        }
    }
}

/// A sheet that this app edits or asks to edit.
struct Mine {
    /// The state on the host's side that the drawing builds on.
    from: Digest,
    /// The host gave the right at least once.
    given: bool,
    /// The host gave it on this connection.
    confirmed: bool,
    /// On its way to the host, or lost with a connection.
    sent: Option<(Version, Content)>,
    /// Drawn since.
    next: Option<Content>,
    /// Give the right back once everything arrived.
    done: bool,
}

pub struct Guest {
    room: Room,
    documents: BTreeMap<String, Entry>,
    /// Parts of a list that is not complete yet.
    list: Vec<Entry>,
    listed: bool,
    /// The state that this app holds of each document.
    have: HashMap<String, Digest>,
    /// Large results that somebody asked for.
    wanted: HashSet<String>,
    /// Sheets to ask for once their latest state is here.
    ask_later: HashSet<String>,
    fetcher: Fetcher,
    mine: HashMap<String, Mine>,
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
            have: HashMap::new(),
            wanted: HashSet::new(),
            ask_later: HashSet::new(),
            fetcher: Fetcher::default(),
            mine: HashMap::new(),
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
        self.documents.values()
    }

    #[must_use]
    pub fn document(&self, name: &str) -> Option<&Entry> {
        self.documents.get(name)
    }

    /// Whether the list of documents has arrived.
    #[must_use]
    pub const fn listed(&self) -> bool {
        self.listed
    }

    /// Whether this app holds the present state of a document.
    #[must_use]
    pub fn is_current(&self, name: &str) -> bool {
        self.documents
            .get(name)
            .is_some_and(|entry| self.have.get(name) == Some(&entry.version.digest))
    }

    /// Bytes received and bytes in all, while a document is on its way.
    #[must_use]
    pub fn progress(&self, name: &str) -> Option<(u64, u64)> {
        self.fetcher.progress(name)
    }

    /// Whether this app may draw on a sheet. That stays so while a connection
    /// is away.
    #[must_use]
    pub fn edits(&self, name: &str) -> bool {
        self.mine
            .get(name)
            .is_some_and(|mine| mine.given && !mine.done)
    }

    /// Whether the host has not answered yet.
    #[must_use]
    pub fn asks_to_edit(&self, name: &str) -> bool {
        self.ask_later.contains(name) || self.mine.get(name).is_some_and(|mine| !mine.given)
    }

    /// Whether something that was drawn has not reached the host.
    #[must_use]
    pub fn unsent(&self) -> bool {
        self.mine
            .values()
            .any(|mine| mine.sent.is_some() || mine.next.is_some())
    }

    pub fn next_event(&mut self) -> Option<GuestEvent> {
        self.events.pop_front()
    }

    /// An app whose window is hidden does not read its events for a while. It
    /// then finds the present state of each document, not every state since.
    fn tell(&mut self, event: GuestEvent) {
        self.events.retain(|earlier| !event.replaces(earlier));
        self.events.push_back(event);
    }

    /// The next message for the connection. Take it only when the connection
    /// can send it: pieces of documents come after everything else.
    pub fn next_outgoing(&mut self) -> Option<Outgoing> {
        if let Some(outgoing) = self.room.next() {
            return Some(outgoing);
        }
        let want = self.serve.pop_front()?;
        let content = self
            .mine
            .get(&want.document)
            .and_then(|mine| mine.sent.as_ref())
            .filter(|(version, _)| version.digest == want.digest)
            .map(|(_, content)| content.clone());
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

    /// Ask for the right to edit a sheet, or keep it while the last strokes
    /// are still on their way.
    pub fn edit(&mut self, name: &str) {
        if let Some(mine) = self.mine.get_mut(name) {
            if mem::take(&mut mine.done) && mine.given {
                self.tell(GuestEvent::MayEdit {
                    document: name.to_owned(),
                });
            }
            return;
        }
        if !self.is_current(name) {
            self.ask_later.insert(name.to_owned());
            return;
        }
        self.ask_later.remove(name);
        let from = self.have[name];
        self.mine.insert(
            name.to_owned(),
            Mine {
                from,
                given: false,
                confirmed: false,
                sent: None,
                next: None,
                done: false,
            },
        );
        self.ask_host(&Request::Edit {
            document: name.to_owned(),
            from,
            sent: None,
        });
    }

    /// Give the right back. What was drawn still goes to the host first.
    pub fn done(&mut self, name: &str) {
        self.ask_later.remove(name);
        if let Some(mine) = self.mine.get_mut(name) {
            mine.done = true;
            self.finish(name);
        }
    }

    fn finish(&mut self, name: &str) {
        let finished = self
            .mine
            .get(name)
            .is_some_and(|mine| mine.done && mine.sent.is_none() && mine.next.is_none());
        if finished {
            self.mine.remove(name);
            self.give_back(name);
            self.fetch(name);
        }
    }

    fn give_back(&mut self, name: &str) {
        self.ask_host(&Request::Done {
            document: name.to_owned(),
        });
    }

    /// The sheet as it is now, while this app edits it. One change at a time
    /// is on its way, and the newest follows it.
    pub fn draw(&mut self, name: &str, content: Content) {
        let Some(mine) = self.mine.get_mut(name).filter(|mine| mine.given) else {
            return;
        };
        let digest = Digest::of(&content);
        let reaches = mine
            .sent
            .as_ref()
            .map_or(mine.from, |(version, _)| version.digest);
        mine.next = (digest != reaches).then_some(content);
        self.offer(name);
    }

    /// Send the newest drawing, unless one is on its way already.
    fn offer(&mut self, name: &str) {
        let Some(mine) = self.mine.get_mut(name).filter(|mine| mine.confirmed) else {
            return;
        };
        if mine.sent.is_none() {
            let Some(content) = mine.next.take() else {
                return self.finish(name);
            };
            let number = self
                .documents
                .get(name)
                .map_or(0, |entry| entry.version.number);
            let version = Version {
                number: number + 1,
                digest: Digest::of(&content),
                size: content.len() as u64,
            };
            mine.sent = Some((version, content));
            self.show_drawn(name);
        }
    }

    fn show_drawn(&mut self, name: &str) {
        if let Some(mine) = self.mine.get(name)
            && let Some((version, content)) = &mine.sent
        {
            let inline = content.len() <= INLINE_BYTES;
            let drawn = Change::Drawn {
                document: name.to_owned(),
                version: *version,
                from: mine.from,
                inline,
            };
            let body = if inline { &content[..] } else { &[] };
            self.room.send(LiveFrameClass::Change, None, &drawn, body);
        }
    }

    /// Fetch a result that is too large to come by itself.
    pub fn get(&mut self, name: &str) {
        self.wanted.insert(name.to_owned());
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
            Heard::Dropped(_) | Heard::Left(_) | Heard::RoleChanged(_) => {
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

    /// This app or the host was away. Ask for everything that may have
    /// changed, and say what is still wanted.
    fn start_over(&mut self) {
        self.fetcher.start_over();
        self.serve.clear();
        self.list.clear();
        self.ask_host(&Request::Documents);
        let asks: Vec<Request> = self
            .mine
            .iter_mut()
            .map(|(name, mine)| {
                mine.confirmed = false;
                Request::Edit {
                    document: name.clone(),
                    from: mine.from,
                    sent: mine.sent.as_ref().map(|(version, _)| version.digest),
                }
            })
            .collect();
        for ask in asks {
            self.ask_host(&ask);
        }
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
            HostSays::Editing { document, editor } => {
                if let Some(entry) = self.documents.get_mut(&document) {
                    entry.editor = editor;
                }
            }
            HostSays::MayEdit { document, from } => self.may_edit(&document, from),
            HostSays::MayNotEdit { document, refusal } => self.may_not_edit(&document, refusal),
            HostSays::Run { state } => self.tell(GuestEvent::Run(state)),
            HostSays::RunAnswer { yes } => self.tell(GuestEvent::RunAnswered { yes }),
        }
    }

    fn take_list(&mut self) {
        let list = mem::take(&mut self.list);
        let before = mem::take(&mut self.documents);
        self.documents = list
            .into_iter()
            .map(|entry| (entry.name.clone(), entry))
            .collect();
        self.listed = true;
        for name in before.into_keys() {
            if !self.documents.contains_key(&name) {
                self.removed(&name);
            }
        }
        let me = Some(self.room.me());
        let names: Vec<(String, bool)> = self
            .documents
            .values()
            .map(|entry| (entry.name.clone(), entry.editor == me))
            .collect();
        for (name, editor) in names {
            if editor && !self.mine.contains_key(&name) {
                // Given back while the connection was away.
                self.give_back(&name);
            }
            self.want(&name);
        }
        self.request();
    }

    fn removed(&mut self, name: &str) {
        self.documents.remove(name);
        self.have.remove(name);
        self.wanted.remove(name);
        self.ask_later.remove(name);
        self.fetcher.forget(name);
        if self.mine.contains_key(name) {
            self.may_not_edit(name, Refusal::NotThere);
        }
        self.tell(GuestEvent::Removed {
            document: name.to_owned(),
        });
    }

    fn may_edit(&mut self, name: &str, from: Digest) {
        let Some(mine) = self.mine.get_mut(name) else {
            return self.give_back(name);
        };
        let first = !mem::replace(&mut mine.given, true);
        mine.confirmed = true;
        let arrived = mine
            .sent
            .as_ref()
            .is_some_and(|(version, _)| version.digest == from);
        if arrived {
            self.reached_host(name);
        } else if mine.sent.is_some() {
            self.show_drawn(name);
        } else {
            self.offer(name);
        }
        if first && self.edits(name) {
            self.tell(GuestEvent::MayEdit {
                document: name.to_owned(),
            });
        }
    }

    /// The host has the change that was on its way. What is on screen is that
    /// change or a later one, and stays.
    fn reached_host(&mut self, name: &str) {
        if let Some(mine) = self.mine.get_mut(name)
            && let Some((version, _)) = mine.sent.take()
        {
            mine.from = version.digest;
            self.have.insert(name.to_owned(), version.digest);
            self.offer(name);
        }
    }

    fn may_not_edit(&mut self, name: &str, refusal: Refusal) {
        let Some(mine) = self.mine.remove(name) else {
            return;
        };
        let unsent = mine.next.or(mine.sent.map(|(_, content)| content));
        if unsent.is_some() {
            // What is on screen is not the host's any more.
            self.have.remove(name);
        }
        if !mine.given && matches!(refusal, Refusal::Changed { .. }) {
            // The sheet changed while the request was on its way.
            self.ask_later.insert(name.to_owned());
        } else {
            self.tell(GuestEvent::MayNotEdit {
                document: name.to_owned(),
                refusal,
                unsent,
            });
        }
        self.fetch(name);
    }

    fn changed(&mut self, change: Change, body: &[u8]) {
        match change {
            Change::Shared { entry, inline } => {
                let name = entry.name.clone();
                let digest = entry.version.digest;
                let mine = entry.by == Some(self.room.me());
                self.documents.insert(name.clone(), entry);
                if let Some(edited) = self.mine.get(&name) {
                    let sent = edited.sent.as_ref().map(|(version, _)| version.digest);
                    if mine && sent == Some(digest) {
                        self.reached_host(&name);
                    }
                } else if inline && Digest::of(body) == digest {
                    self.fetcher.forget(&name);
                    if self.have.get(&name) != Some(&digest) {
                        self.arrived(&name, digest, body.into());
                    }
                } else {
                    self.fetch(&name);
                }
            }
            Change::Piece { want } => {
                if let Some(Arrived::Complete(content)) = self.fetcher.receive(&want, body) {
                    self.arrived(&want.document, want.digest, content);
                }
                self.request();
            }
            Change::NotThere { want } => {
                self.fetcher.not_there(&want);
                self.request();
            }
            Change::Drawn { .. } => {}
        }
    }

    fn arrived(&mut self, name: &str, digest: Digest, content: Content) {
        self.have.insert(name.to_owned(), digest);
        self.tell(GuestEvent::Content {
            document: name.to_owned(),
            content,
        });
        if self.ask_later.contains(name) {
            self.edit(name);
        }
    }

    fn fetch(&mut self, name: &str) {
        self.want(name);
        self.request();
    }

    /// Note that a document is to be fetched, if this app lacks its present
    /// state.
    fn want(&mut self, name: &str) {
        let Some(entry) = self.documents.get(name) else {
            return;
        };
        let Version { digest, size, .. } = entry.version;
        if self.have.get(name) == Some(&digest) || self.mine.contains_key(name) {
            return self.fetcher.forget(name);
        }
        let rank = match entry.kind {
            DocumentKind::Project => 0,
            _ if self.looks_at.as_deref() == Some(name) => 1,
            DocumentKind::Sheet => 2,
            DocumentKind::File => 3,
            DocumentKind::Result => {
                if size > AUTOMATIC_BYTES && !self.wanted.contains(name) {
                    return;
                }
                4
            }
        };
        self.fetcher.want(name, digest, size, rank);
    }

    fn request(&mut self) {
        if self.host_connected() {
            for of in self.fetcher.requests() {
                self.ask_host(&Request::Pieces { of });
            }
        }
    }
}
