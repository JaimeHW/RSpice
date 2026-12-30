//! A host and three guests who change documents together, joined directly, with
//! delays and breaks of their connections.
//!
//! A document is a list of lines here, and a change adds one. No line is ever
//! written twice, so each shows whether its change went in once, twice or not
//! at all.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::Duration,
};

use rspice_cloud_contract::{DeliveredLiveFrame, LiveArrival, LiveFrameClass};

use crate::{
    Content, DocumentKind, Guest, GuestEvent, Host, HostEvent, INLINE_BYTES, LiveRole, Outgoing,
    PIECE_BYTES, Refusal, Seat, Uuid,
};

const SHEETS: [&str; 2] = ["sheet/top", "sheet/filter"];
const GUESTS: usize = 3;

const fn seat(number: u128) -> Seat {
    Seat {
        account: Uuid::from_u128(number),
        app: Uuid::from_u128(number + 100),
    }
}
const ADA: Seat = seat(1);

const fn guest_seat(at: usize) -> Seat {
    seat(at as u128 + 2)
}

/// Everything by chance, and the same again for the same seed.
struct Chance(u64);

impl Chance {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((value ^ (value >> 31)) % end as u64).expect("below a usize")
    }

    fn one_in(&mut self, times: usize) -> bool {
        self.below(times) == 0
    }

    /// A line that nobody wrote before. Few are large.
    fn line(&mut self, who: &str, number: usize) -> String {
        let length = match self.below(60) {
            0 => PIECE_BYTES + 1000,
            1..=3 => INLINE_BYTES + 1000,
            _ => self.below(200),
        };
        format!("{who} {number} {}", "x".repeat(length))
    }
}

type Papers = BTreeMap<String, Vec<String>>;

fn whole(lines: &[String]) -> Content {
    lines.join("\n").into_bytes().into()
}

fn lines(content: &[u8]) -> Vec<String> {
    let text = std::str::from_utf8(content).expect("text");
    text.split('\n').map(str::to_owned).collect()
}

fn line(content: &[u8]) -> String {
    String::from_utf8(content.to_vec()).expect("text")
}

/// The host's app.
struct Hosting {
    host: Host,
    papers: Papers,
    /// Changes that wait for the end of a gesture.
    waiting: VecDeque<(String, Content, Seat)>,
    refused: BTreeSet<String>,
    /// Every line that ever went in.
    ever: BTreeSet<String>,
}

/// A guest's app.
struct Visiting {
    guest: Guest,
    papers: Papers,
    /// The line that has no answer yet, of each document.
    open: BTreeMap<String, String>,
    taken: BTreeSet<String>,
}

struct Session {
    hosting: Hosting,
    visiting: Vec<Visiting>,
    host_is_there: bool,
    is_there: [bool; GUESTS],
    roles: [LiveRole; GUESTS],
    /// Frames on their way to the host, and to each guest.
    to_host: VecDeque<Vec<u8>>,
    to_guest: Vec<VecDeque<Vec<u8>>>,
    written: usize,
    now: Duration,
    log: String,
}

fn arrival(who: Seat, how: LiveArrival, role: LiveRole) -> Vec<u8> {
    let content = [how as u8, role as u8];
    frame(LiveFrameClass::Arrival, who, &content)
}

fn frame(class: LiveFrameClass, from: Seat, content: &[u8]) -> Vec<u8> {
    DeliveredLiveFrame {
        class,
        account: from.account,
        app: from.app,
        content,
    }
    .encode()
}

impl Session {
    fn open() -> Self {
        let mut hosting = Hosting {
            host: Host::new(ADA, 7),
            papers: Papers::new(),
            waiting: VecDeque::new(),
            refused: BTreeSet::new(),
            ever: BTreeSet::new(),
        };
        for name in SHEETS {
            hosting
                .papers
                .insert(name.to_owned(), vec!["empty".to_owned()]);
            (hosting.host).share(name, DocumentKind::Sheet, name, b"empty"[..].into());
        }
        let visiting = (0..GUESTS)
            .map(|at| Visiting {
                guest: Guest::new(guest_seat(at)),
                papers: Papers::new(),
                open: BTreeMap::new(),
                taken: BTreeSet::new(),
            })
            .collect();
        let mut session = Self {
            hosting,
            visiting,
            host_is_there: false,
            is_there: [false; GUESTS],
            roles: [LiveRole::Edits; GUESTS],
            to_host: VecDeque::new(),
            to_guest: vec![VecDeque::new(); GUESTS],
            written: 0,
            now: Duration::ZERO,
            log: String::new(),
        };
        session.host_connects();
        for at in 0..GUESTS {
            session.guest_connects(at);
        }
        session
    }

    fn host_connects(&mut self) {
        self.host_is_there = true;
        for at in 0..GUESTS {
            if self.is_there[at] {
                let here = arrival(guest_seat(at), LiveArrival::Here, self.roles[at]);
                self.to_host.push_back(here);
                let here = arrival(ADA, LiveArrival::Here, LiveRole::Hosts);
                self.to_guest[at].push_back(here);
            }
        }
        let here = arrival(ADA, LiveArrival::Here, LiveRole::Hosts);
        self.to_host.push_back(here);
    }

    /// Frames that already left still arrive at the others.
    fn host_drops(&mut self) {
        self.host_is_there = false;
        self.hosting.host.disconnect();
        self.to_host.clear();
        for at in 0..GUESTS {
            if self.is_there[at] {
                let gone = arrival(ADA, LiveArrival::Dropped, LiveRole::Hosts);
                self.to_guest[at].push_back(gone);
            }
        }
    }

    fn guest_connects(&mut self, at: usize) {
        self.is_there[at] = true;
        if self.host_is_there {
            let here = arrival(ADA, LiveArrival::Here, LiveRole::Hosts);
            self.to_guest[at].push_back(here);
            let here = arrival(guest_seat(at), LiveArrival::Here, self.roles[at]);
            self.to_host.push_back(here);
        }
        let here = arrival(guest_seat(at), LiveArrival::Here, self.roles[at]);
        self.to_guest[at].push_back(here);
    }

    /// The host lets somebody look only, or edit again.
    fn role_changes(&mut self, at: usize) {
        self.roles[at] = match self.roles[at] {
            LiveRole::Edits => LiveRole::Looks,
            _ => LiveRole::Edits,
        };
        let role = arrival(guest_seat(at), LiveArrival::Role, self.roles[at]);
        if self.host_is_there && self.is_there[at] {
            self.to_host.push_back(role.clone());
        }
        if self.is_there[at] {
            self.to_guest[at].push_back(role);
        }
    }

    fn guest_drops(&mut self, at: usize) {
        self.is_there[at] = false;
        self.visiting[at].guest.disconnect();
        self.to_guest[at].clear();
        if self.host_is_there {
            let gone = arrival(guest_seat(at), LiveArrival::Dropped, self.roles[at]);
            self.to_host.push_back(gone);
        }
    }

    /// The host sends a few messages. The server passes each on.
    fn host_sends(&mut self, most: usize) -> bool {
        let sent: Vec<Outgoing> = std::iter::from_fn(|| self.hosting.host.next_outgoing())
            .take(most)
            .collect();
        for message in &sent {
            let frame = frame(message.class, ADA, &message.content);
            for at in 0..GUESTS {
                let is_for = message.to.is_none_or(|app| app == guest_seat(at).app);
                if is_for && self.is_there[at] {
                    self.to_guest[at].push_back(frame.clone());
                }
            }
        }
        !sent.is_empty()
    }

    fn guest_sends(&mut self, at: usize, most: usize) -> bool {
        let guest = &mut self.visiting[at].guest;
        let sent: Vec<Outgoing> = std::iter::from_fn(|| guest.next_outgoing())
            .take(most)
            .collect();
        for message in &sent {
            let held_back =
                message.class == LiveFrameClass::Change && self.roles[at] == LiveRole::Looks;
            if self.host_is_there && !held_back {
                let frame = frame(message.class, guest_seat(at), &message.content);
                self.to_host.push_back(frame);
            }
        }
        !sent.is_empty()
    }

    fn host_hears(&mut self, most: usize) -> bool {
        let count = most.min(self.to_host.len());
        for frame in self.to_host.drain(..count) {
            self.hosting.host.receive(&frame, self.now);
        }
        count > 0
    }

    fn guest_hears(&mut self, at: usize, most: usize) -> bool {
        let count = most.min(self.to_guest[at].len());
        for frame in self.to_guest[at].drain(..count) {
            self.visiting[at].guest.receive(&frame);
        }
        count > 0
    }

    fn write(&mut self, who: &str, chance: &mut Chance) -> String {
        self.written += 1;
        chance.line(who, self.written)
    }

    fn host_writes(&mut self, name: &str, chance: &mut Chance) {
        let line = self.write("ada", chance);
        let hosting = &mut self.hosting;
        if let Some(paper) = hosting.papers.get_mut(name) {
            paper.push(line.clone());
            hosting.ever.insert(line.clone());
            hosting.host.change(name, line.into_bytes().into(), None);
        }
    }

    fn guest_writes(&mut self, at: usize, name: &str, chance: &mut Chance) {
        // An app reads what came before it sends something.
        self.guest_app(at);
        let line = self.write(&format!("guest-{at}"), chance);
        let visiting = &mut self.visiting[at];
        if visiting.papers.contains_key(name) && !visiting.open.contains_key(name) {
            let sent = visiting
                .guest
                .change(name, line.clone().into_bytes().into());
            assert!(sent, "{}: guest {at} waits for no answer", self.log);
            visiting.open.insert(name.to_owned(), line);
        }
    }

    /// The host's app reads its events, and decides on what waits unless it is
    /// in the middle of something.
    fn host_app(&mut self, decides: bool, chance: &mut Chance) -> bool {
        let hosting = &mut self.hosting;
        let mut did_something = false;
        while let Some(event) = hosting.host.next_event() {
            did_something = true;
            match event {
                HostEvent::Drawn {
                    document,
                    content,
                    by,
                } => hosting.waiting.push_back((document, content, by)),
                HostEvent::Needed { document } => {
                    let content = whole(&hosting.papers[&document]);
                    hosting.host.provide(&document, content, self.now);
                }
                HostEvent::RunAsked { .. } | HostEvent::PeopleChanged => {}
            }
        }
        while decides && let Some((name, content, by)) = hosting.waiting.pop_front() {
            did_something = true;
            let line = line(&content);
            let Some(paper) = hosting.papers.get_mut(&name) else {
                hosting.host.refuse(&name, by, Refusal::NotThere);
                continue;
            };
            if chance.one_in(5) {
                hosting.refused.insert(line);
                hosting.host.refuse(&name, by, Refusal::TooLate);
            } else {
                let new = hosting.ever.insert(line.clone());
                assert!(new, "{}: {} went in twice", self.log, &line[..20]);
                paper.push(line);
                hosting.host.change(&name, content, Some(by));
            }
        }
        did_something
    }

    fn guest_app(&mut self, at: usize) -> bool {
        let Visiting {
            guest,
            papers,
            open,
            taken: all_taken,
        } = &mut self.visiting[at];
        let log = format!("{}: guest {at}", self.log);
        let mut did_something = false;
        while let Some(event) = guest.next_event() {
            did_something = true;
            let (name, taken) = match event {
                GuestEvent::Content {
                    document,
                    content,
                    taken,
                } => {
                    papers.insert(document.clone(), lines(&content));
                    (document, taken)
                }
                GuestEvent::Changed {
                    document,
                    content,
                    by,
                    taken,
                } => {
                    let line = line(&content);
                    let by_me = by == Some(guest_seat(at));
                    assert_eq!(by_me, line.starts_with(&format!("guest-{at} ")), "{log}");
                    (papers.get_mut(&document).expect("the document before it")).push(line);
                    (document, taken)
                }
                GuestEvent::Refused { document, refusal } => {
                    let line = open.remove(&document).expect("a change that was sent");
                    let too_late = self.hosting.refused.contains(&line);
                    assert_eq!(refusal == Refusal::TooLate, too_late, "{log}");
                    assert!(!self.hosting.ever.contains(&line), "{log}");
                    continue;
                }
                GuestEvent::Removed { document } => {
                    papers.remove(&document);
                    open.remove(&document);
                    continue;
                }
                GuestEvent::Run(_) | GuestEvent::RunAnswered { .. } | GuestEvent::PeopleChanged => {
                    continue;
                }
            };
            // Whoever sent a change hears that it went in once they see it, or
            // the sheet that came after it.
            let paper = &papers[&name];
            let is_in = open.get(&name).is_some_and(|line| paper.contains(line));
            let is_another = paper[0] != "empty";
            assert!(is_in == taken || taken && is_another, "{log}: {name}");
            if taken {
                all_taken.extend(open.remove(&name));
            }
        }
        did_something
    }

    /// The project loses the sheet, or gets it back.
    fn remove_or_bring_back(&mut self, name: &str) {
        let hosting = &mut self.hosting;
        if hosting.papers.remove(name).is_some() {
            hosting.waiting.retain(|(document, ..)| document != name);
            hosting.host.remove(name);
        } else {
            let paper = vec![format!("anew after {}", self.written)];
            (hosting.host).share(name, DocumentKind::Sheet, name, whole(&paper));
            hosting.papers.insert(name.to_owned(), paper);
        }
    }

    /// Something happens by chance.
    fn step(&mut self, chance: &mut Chance) {
        let at = chance.below(GUESTS);
        let name = SHEETS[chance.below(8) / 7];
        let most = 1 + chance.below(6);
        match chance.below(100) {
            0..=9 => self.host_writes(name, chance),
            10..=29 => self.guest_writes(at, name, chance),
            30..=39 => _ = self.host_sends(most),
            40..=49 => _ = self.guest_sends(at, most),
            50..=59 => _ = self.host_hears(most),
            60..=69 => _ = self.guest_hears(at, most),
            70..=79 => {
                let decides = !chance.one_in(3);
                self.host_app(decides, chance);
            }
            80..=89 => _ = self.guest_app(at),
            90 if self.host_is_there => self.host_drops(),
            91..=93 if self.is_there[at] => self.guest_drops(at),
            90..=92 if !self.host_is_there => self.host_connects(),
            91..=96 if !self.is_there[at] => self.guest_connects(at),
            96 if chance.one_in(3) => self.role_changes(at),
            97 if chance.one_in(3) => self.remove_or_bring_back(SHEETS[1]),
            98 => self.visiting[at].guest.start_anew(name),
            _ => {
                self.now += Duration::from_secs(1);
                self.hosting.host.tick(self.now);
            }
        }
    }

    /// Everybody is there and everything arrives.
    fn settle(&mut self, chance: &mut Chance) {
        if !self.host_is_there {
            self.host_connects();
        }
        for at in 0..GUESTS {
            if !self.is_there[at] {
                self.guest_connects(at);
            }
        }
        for _ in 0..10_000 {
            let mut busy = self.host_sends(usize::MAX);
            busy |= self.host_hears(usize::MAX);
            busy |= self.host_app(true, chance);
            for at in 0..GUESTS {
                busy |= self.guest_hears(at, usize::MAX);
                busy |= self.guest_app(at);
                busy |= self.guest_sends(at, usize::MAX);
            }
            if !busy {
                return;
            }
        }
        panic!("{}: it never comes to rest", self.log);
    }

    fn assert_alike(&self) {
        for (at, visiting) in self.visiting.iter().enumerate() {
            let log = format!("{}: guest {at}", self.log);
            assert!(visiting.open.is_empty(), "{log} has no answer");
            assert!(visiting.papers == self.hosting.papers, "{log} differs");
            for name in self.hosting.papers.keys() {
                assert!(visiting.guest.is_current(name), "{log}: {name}");
            }
            assert!(
                visiting.taken.is_subset(&self.hosting.ever),
                "{log} was told of a change that never went in"
            );
        }
    }
}

#[test]
fn everybody_has_the_same_documents_and_no_change_goes_in_twice_or_gets_lost() {
    for seed in 1..=30 {
        let mut chance = Chance(seed);
        let mut session = Session::open();
        for step in 0..1_500 {
            session.log = format!("seed {seed}, step {step}");
            session.step(&mut chance);
            if step % 250 == 249 {
                session.settle(&mut chance);
                session.assert_alike();
            }
        }
    }
}

#[test]
fn whoever_missed_changes_gets_those_and_not_the_document_again() {
    let mut chance = Chance(0);
    let mut session = Session::open();
    session.settle(&mut chance);
    session.guest_drops(0);
    session.host_writes(SHEETS[0], &mut Chance(1));
    session.host_writes(SHEETS[0], &mut Chance(1));
    session.guest_connects(0);
    session.host_sends(usize::MAX);
    session.host_hears(usize::MAX);
    session.guest_hears(0, usize::MAX);
    session.guest_sends(0, usize::MAX);
    session.host_hears(usize::MAX);
    session.host_sends(usize::MAX);
    session.guest_hears(0, usize::MAX);
    session.guest_sends(0, usize::MAX);
    session.host_hears(usize::MAX);
    session.host_sends(usize::MAX);
    session.guest_hears(0, usize::MAX);
    let guest = &mut session.visiting[0].guest;
    let changes = std::iter::from_fn(|| guest.next_event())
        .filter(|event| !matches!(event, GuestEvent::PeopleChanged))
        .map(|event| matches!(event, GuestEvent::Changed { .. }))
        .collect::<Vec<_>>();
    assert_eq!(changes, [true, true]);
}

#[test]
fn a_change_that_comes_back_only_with_the_whole_document_is_answered_too() {
    let mut chance = Chance(3);
    let mut session = Session::open();
    session.settle(&mut chance);
    let line = format!("guest-0 1 {}", "x".repeat(2 * INLINE_BYTES));
    let visiting = &mut session.visiting[0];
    let content = line.clone().into_bytes().into();
    assert!(visiting.guest.change(SHEETS[0], content));
    visiting.open.insert(SHEETS[0].to_owned(), line.clone());
    for _ in 0..2 {
        session.host_sends(usize::MAX);
        session.guest_hears(0, usize::MAX);
        session.guest_sends(0, usize::MAX);
        session.host_hears(usize::MAX);
    }
    session.host_app(true, &mut chance);
    assert!(session.hosting.ever.contains(&line), "the host takes it");
    // It is so large that the host gives the document whole, and lets go of the
    // change with the next one, before the guest has fetched it.
    session.host_app(true, &mut chance);
    session.host_writes(SHEETS[0], &mut chance);
    session.settle(&mut chance);
    session.assert_alike();
}

#[test]
fn nobody_who_only_looks_changes_a_document() {
    let mut chance = Chance(0);
    let mut session = Session::open();
    session.settle(&mut chance);
    session.role_changes(0);
    session.guest_hears(0, usize::MAX);
    session.guest_writes(0, SHEETS[0], &mut chance);
    session.guest_sends(0, usize::MAX);
    session.host_hears(usize::MAX);
    session.host_sends(usize::MAX);
    session.guest_hears(0, usize::MAX);
    let guest = &mut session.visiting[0].guest;
    let refused = std::iter::from_fn(|| guest.next_event()).find_map(|event| match event {
        GuestEvent::Refused { refusal, .. } => Some(refusal),
        _ => None,
    });
    assert_eq!(refused, Some(Refusal::NotAllowed));
}

#[test]
fn every_app_has_ids_of_its_own_and_keeps_them_over_a_break() {
    let mut chance = Chance(0);
    let mut session = Session::open();
    session.settle(&mut chance);
    let ids = |session: &Session| -> Vec<_> {
        (session.visiting.iter())
            .map(|visiting| visiting.guest.ids().expect("ids"))
            .collect()
    };
    let before = ids(&session);
    let mut all = vec![session.hosting.host.ids()];
    all.extend(before.clone());
    all.sort_by_key(|ids| ids.start);
    assert!(all[0].start > 7, "above the project's");
    for pair in all.windows(2) {
        assert!(pair[0].end <= pair[1].start, "{pair:?}");
    }
    session.guest_drops(1);
    session.guest_drops(0);
    session.guest_connects(1);
    session.settle(&mut chance);
    assert_eq!(ids(&session), before);
}
