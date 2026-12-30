//! What both sides keep about the connection and the people on it.

use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use rspice_cloud_contract::{DeliveredLiveFrame, LiveArrival, LiveFrameClass, LiveRole, Uuid};
use serde::Serialize;

use crate::message::{Activity, Place, Point, Seat, View, decode, encode};

/// The least time between two messages of one app about where it is, and
/// between two about what it is at.
const INTERVAL: Duration = Duration::from_millis(60);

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
    pub activity: Activity,
    pub pointer: Option<Point>,
    pub view: Option<View>,
}

/// Something that the others should know the latest state of, and not every
/// state in between.
#[derive(Default)]
struct Latest<T> {
    value: T,
    sent: Option<Duration>,
    waits: bool,
}

impl<T: PartialEq> Latest<T> {
    fn set(&mut self, value: T) {
        if self.value != value {
            self.value = value;
            self.waits = true;
        }
    }

    /// The value, if it is to be sent now.
    fn due(&mut self, now: Duration) -> Option<&T> {
        let early = self.sent.is_some_and(|sent| now < sent + INTERVAL);
        if !self.waits || early {
            return None;
        }
        self.waits = false;
        self.sent = Some(now);
        Some(&self.value)
    }
}

pub(crate) struct Room {
    me: Seat,
    connected: bool,
    role: LiveRole,
    people: BTreeMap<Seat, Person>,
    activity: Latest<Activity>,
    place: Latest<Place>,
    outgoing: VecDeque<Outgoing>,
}

/// What a message that arrived means for the side that keeps the room.
pub(crate) enum Heard<'a> {
    /// This app is connected, and has heard of everybody else who is.
    Connected,
    Arrived(Seat),
    Dropped(Seat),
    Left(Seat),
    RoleChanged,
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
            activity: Latest::default(),
            place: Latest::default(),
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

    pub fn be_at(&mut self, activity: Activity, now: Duration) {
        self.activity.set(activity);
        self.show(now);
    }

    pub fn place(&mut self, at: Option<Point>, view: Option<View>, now: Duration) {
        self.place.set(Place { at, view });
        self.show(now);
    }

    /// Send what changed about this app, once the interval has passed.
    pub fn show(&mut self, now: Duration) {
        if !self.connected {
            return;
        }
        if let Some(activity) = self.activity.due(now).cloned() {
            self.send(LiveFrameClass::Presence, None, &activity, &[]);
        }
        if let Some(place) = self.place.due(now).cloned() {
            self.send(LiveFrameClass::Cursor, None, &place, &[]);
        }
    }

    /// Somebody new has not heard yet where this app is.
    fn show_again(&mut self) {
        self.activity.waits = true;
        self.place.waits = true;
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
                if let (Some(person), Some((activity, _))) =
                    (self.people.get_mut(&seat), decode(frame.content))
                {
                    person.activity = activity;
                }
                Heard::Nothing
            }
            LiveFrameClass::Cursor => {
                if let (Some(person), Some((Place { at, view }, _))) =
                    (self.people.get_mut(&seat), decode(frame.content))
                {
                    person.pointer = at;
                    person.view = view;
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
                    self.show_again();
                    Heard::Connected
                }
                LiveArrival::Role => Heard::RoleChanged,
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
                        activity: Activity::default(),
                        pointer: None,
                        view: None,
                    },
                );
                self.show_again();
                Heard::Arrived(seat)
            }
            LiveArrival::Role => {
                if let Some(person) = self.people.get_mut(&seat) {
                    person.role = role;
                }
                Heard::RoleChanged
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

#[cfg(test)]
mod tests {
    use super::*;

    const fn seat(number: u128) -> Seat {
        Seat {
            account: Uuid::from_u128(number),
            app: Uuid::from_u128(number + 100),
        }
    }

    fn arrives(room: &mut Room, who: Seat) {
        let content = [LiveArrival::Here as u8, LiveRole::Edits as u8];
        give(room, LiveFrameClass::Arrival, who, &content);
    }

    fn give(room: &mut Room, class: LiveFrameClass, from: Seat, content: &[u8]) {
        let frame = DeliveredLiveFrame {
            class,
            account: from.account,
            app: from.app,
            content,
        };
        room.receive(&frame.encode());
    }

    #[test]
    fn the_others_see_the_latest_of_what_somebody_is_at() {
        let (ada, max) = (seat(1), seat(2));
        let mut here = Room::new(ada, LiveRole::Hosts);
        let mut there = Room::new(max, LiveRole::Edits);
        let millis = Duration::from_millis;
        let at = |x| {
            Some(Point {
                document: "sheet/top".to_owned(),
                x,
                presses: 1,
                ..Point::default()
            })
        };
        let activity = |selected: &[u64]| Activity {
            looks_at: Some("sheet/top".to_owned()),
            selected: selected.to_vec(),
            ..Activity::default()
        };
        here.be_at(activity(&[7]), millis(0));
        assert_eq!(here.next(), None, "nobody is there to hear it");

        arrives(&mut here, ada);
        arrives(&mut there, max);
        arrives(&mut there, ada);
        for x in 0_u8..5 {
            here.place(at(f32::from(x)), None, millis(u64::from(x)));
            here.be_at(activity(&[u64::from(x)]), millis(u64::from(x)));
        }
        let first = std::iter::from_fn(|| here.next()).count();
        assert_eq!(first, 2);
        here.show(millis(60));
        for message in std::iter::from_fn(|| here.next()) {
            give(&mut there, message.class, ada, &message.content);
        }
        let seen = there.person(ada).expect("Ada is there");
        assert_eq!(seen.activity, activity(&[4]));
        assert_eq!(seen.pointer, at(4.0));

        here.show(millis(200));
        assert_eq!(here.next(), None, "nothing changed");
        arrives(&mut here, seat(3));
        here.show(millis(300));
        assert_eq!(std::iter::from_fn(|| here.next()).count(), 2);
    }
}
