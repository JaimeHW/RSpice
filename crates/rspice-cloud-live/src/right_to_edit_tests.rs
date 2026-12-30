//! The right to edit a sheet, with both sides joined directly.

use std::time::Duration;

use rspice_cloud_contract::{DeliveredLiveFrame, LiveArrival, LiveFrameClass};

use crate::{DocumentKind, Guest, GuestEvent, Host, LiveRole, Outgoing, Seat, Uuid};

const SHEET: &str = "sheet/top";

struct Session {
    host: Host,
    guest: Guest,
}

const fn seat(number: u128) -> Seat {
    Seat {
        account: Uuid::from_u128(number),
        app: Uuid::from_u128(number + 100),
    }
}
const ADA: Seat = seat(1);
const MAX: Seat = seat(2);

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
        let mut session = Self {
            host: Host::new(ADA),
            guest: Guest::new(MAX),
        };
        session.host_hears(ADA, LiveArrival::Here, LiveRole::Hosts);
        session
            .host
            .share(SHEET, DocumentKind::Sheet, "top", b"empty"[..].into());
        session.guest_connects();
        session.carry();
        session
    }

    fn host_hears(&mut self, who: Seat, how: LiveArrival, role: LiveRole) {
        let arrival = frame(LiveFrameClass::Arrival, who, &[how as u8, role as u8]);
        self.host.receive(&arrival, Duration::ZERO);
    }

    fn guest_connects(&mut self) {
        for (who, role) in [(ADA, LiveRole::Hosts), (MAX, LiveRole::Edits)] {
            let here = [LiveArrival::Here as u8, role as u8];
            (self.guest).receive(&frame(LiveFrameClass::Arrival, who, &here));
        }
        self.host_hears(MAX, LiveArrival::Here, LiveRole::Edits);
    }

    /// Bring everything to the other side. Returns the messages of the host.
    fn carry(&mut self) -> Vec<Outgoing> {
        let mut said = Vec::new();
        loop {
            let before = said.len();
            while let Some(message) = self.host.next_outgoing() {
                (self.guest).receive(&frame(message.class, ADA, &message.content));
                said.push(message);
            }
            let mut asked = false;
            while let Some(message) = self.guest.next_outgoing() {
                let message = frame(message.class, MAX, &message.content);
                self.host.receive(&message, Duration::ZERO);
                asked = true;
            }
            if said.len() == before && !asked {
                return said;
            }
        }
    }

    fn times_allowed(&mut self) -> usize {
        std::iter::from_fn(|| self.guest.next_event())
            .filter(|event| matches!(event, GuestEvent::MayEdit { .. }))
            .count()
    }
}

#[test]
fn whoever_goes_on_before_the_last_strokes_arrived_keeps_the_right() {
    let mut session = Session::open();
    session.guest.edit(SHEET);
    session.carry();
    assert_eq!(session.times_allowed(), 1);

    session.guest.draw(SHEET, b"a resistor"[..].into());
    session.guest.done(SHEET);
    assert!(!session.guest.edits(SHEET));
    session.guest.edit(SHEET);
    assert!(session.guest.edits(SHEET));
    assert_eq!(session.times_allowed(), 1, "the app hears of it");

    session.carry();
    session.host.accept(SHEET);
    session.carry();
    assert!(session.guest.edits(SHEET));
    let editor = session.host.document(SHEET).and_then(|sheet| sheet.editor);
    assert_eq!(editor, Some(MAX));
}

#[test]
fn whoever_asks_again_after_a_break_is_answered_once() {
    let mut session = Session::open();
    session.host.hold(Some(SHEET));
    session.guest.edit(SHEET);
    session.carry();

    session.guest.disconnect();
    session.host_hears(MAX, LiveArrival::Dropped, LiveRole::Edits);
    session.guest_connects();
    session.carry();
    assert!(session.guest.asks_to_edit(SHEET));

    session.host.hold(None);
    let answers = std::iter::from_fn(|| session.host.next_outgoing())
        .filter(|message| message.to == Some(MAX.app))
        .count();
    assert_eq!(answers, 1);
}
