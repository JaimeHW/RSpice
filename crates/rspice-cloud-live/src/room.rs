//! What both sides keep about the connection and the people on it.

use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use rspice_cloud_contract::{DeliveredLiveFrame, LiveArrival, LiveFrameClass, LiveRole, Uuid};
use serde::Serialize;

use crate::message::{Cursor, Point, Presence, Seat, decode, encode};

/// The least time between two positions of the same pointer.
const CURSOR_INTERVAL: Duration = Duration::from_millis(60);

/// A message for the connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Outgoing {
    pub class: LiveFrameClass,
    /// The one app it is for, or everybody.
    pub to: Option<Uuid>,
    pub content: Vec<u8>,
}

/// An app that is connected to the session.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub seat: Seat,
    pub role: LiveRole,
    /// The document that they look at.
    pub looks_at: Option<String>,
    pub cursor: Option<Point>,
}

pub(crate) struct Room {
    me: Seat,
    connected: bool,
    role: LiveRole,
    people: BTreeMap<Seat, Person>,
    looks_at: Option<String>,
    cursor: Option<Point>,
    cursor_sent: Option<Duration>,
    cursor_waits: bool,
    outgoing: VecDeque<Outgoing>,
}

/// What a message that arrived means for the side that keeps the room.
pub(crate) enum Heard<'a> {
    /// This app is connected, and has heard of everybody else who is.
    Connected,
    Arrived(Seat),
    Dropped(Seat),
    Left(Seat),
    RoleChanged(Seat),
    Message(LiveFrameClass, Seat, &'a [u8]),
    Nothing,
}

impl Room {
    pub fn new(me: Seat, role: LiveRole) -> Self {
        Self {
            me,
            connected: false,
            role,
            people: BTreeMap::new(),
            looks_at: None,
            cursor: None,
            cursor_sent: None,
            cursor_waits: false,
            outgoing: VecDeque::new(),
        }
    }

    pub const fn me(&self) -> Seat {
        self.me
    }

    pub const fn role(&self) -> LiveRole {
        self.role
    }

    pub const fn connected(&self) -> bool {
        self.connected
    }

    pub fn people(&self) -> impl Iterator<Item = &Person> {
        self.people.values()
    }

    pub fn person(&self, seat: Seat) -> Option<&Person> {
        self.people.get(&seat)
    }

    /// The connection is gone, and with it everything that still waited.
    pub fn disconnect(&mut self) {
        self.connected = false;
        self.people.clear();
        self.outgoing.clear();
        self.cursor_waits = false;
    }

    /// Nothing waits for a connection that is not there. Each side says what
    /// still matters once it is back.
    pub fn send<T: Serialize>(
        &mut self,
        class: LiveFrameClass,
        to: Option<Seat>,
        header: &T,
        body: &[u8],
    ) {
        if self.connected {
            self.outgoing.push_back(Outgoing {
                class,
                to: to.map(|seat| seat.app),
                content: encode(header, body),
            });
        }
    }

    pub fn next(&mut self) -> Option<Outgoing> {
        self.outgoing.pop_front()
    }

    pub fn look_at(&mut self, document: Option<&str>) {
        if self.looks_at.as_deref() != document {
            self.looks_at = document.map(str::to_owned);
            self.show_presence();
        }
    }

    fn show_presence(&mut self) {
        let presence = Presence {
            looks_at: self.looks_at.clone(),
        };
        self.send(LiveFrameClass::Presence, None, &presence, &[]);
    }

    pub fn point_at(&mut self, at: Option<Point>, now: Duration) {
        if self.cursor != at {
            self.cursor = at;
            self.cursor_waits = true;
            self.show_cursor(now);
        }
    }

    /// Send the pointer's last position once the interval has passed.
    pub fn show_cursor(&mut self, now: Duration) {
        let early = self
            .cursor_sent
            .is_some_and(|sent| now < sent + CURSOR_INTERVAL);
        if self.cursor_waits && !early {
            self.cursor_waits = false;
            self.cursor_sent = Some(now);
            let cursor = Cursor {
                at: self.cursor.clone(),
            };
            self.send(LiveFrameClass::Cursor, None, &cursor, &[]);
        }
    }

    pub fn receive<'a>(&mut self, bytes: &'a [u8]) -> Heard<'a> {
        let Some(frame) = DeliveredLiveFrame::decode(bytes) else {
            return Heard::Nothing;
        };
        let seat = Seat {
            account: frame.account,
            app: frame.app,
        };
        match frame.class {
            LiveFrameClass::Arrival => self.arrival(seat, frame.content),
            LiveFrameClass::Presence => {
                if let (Some(person), Some((Presence { looks_at }, _))) =
                    (self.people.get_mut(&seat), decode(frame.content))
                {
                    person.looks_at = looks_at;
                }
                Heard::Nothing
            }
            LiveFrameClass::Cursor => {
                if let (Some(person), Some((Cursor { at }, _))) =
                    (self.people.get_mut(&seat), decode(frame.content))
                {
                    person.cursor = at;
                }
                Heard::Nothing
            }
            class => Heard::Message(class, seat, frame.content),
        }
    }

    fn arrival(&mut self, seat: Seat, content: &[u8]) -> Heard<'static> {
        let &[how, role] = content else {
            return Heard::Nothing;
        };
        let (Some(how), Some(role)) = (LiveArrival::from_byte(how), LiveRole::from_byte(role))
        else {
            return Heard::Nothing;
        };
        if seat == self.me {
            self.role = role;
            return match how {
                LiveArrival::Here => {
                    self.connected = true;
                    self.show_presence();
                    Heard::Connected
                }
                LiveArrival::Role => Heard::RoleChanged(seat),
                LiveArrival::Dropped | LiveArrival::Left => Heard::Nothing,
            };
        }
        match how {
            LiveArrival::Here => {
                self.people.insert(
                    seat,
                    Person {
                        seat,
                        role,
                        looks_at: None,
                        cursor: None,
                    },
                );
                // The newcomer has not heard yet where this app is.
                self.show_presence();
                Heard::Arrived(seat)
            }
            LiveArrival::Role => {
                if let Some(person) = self.people.get_mut(&seat) {
                    person.role = role;
                }
                Heard::RoleChanged(seat)
            }
            LiveArrival::Dropped => {
                self.people.remove(&seat);
                Heard::Dropped(seat)
            }
            LiveArrival::Left => {
                self.people.remove(&seat);
                Heard::Left(seat)
            }
        }
    }
}
