//! Two windows in one live session, for tests: what one sends the other has
//! at once, as if the server had passed it on.

use rspice_cloud_client::contract::{DeliveredLiveFrame, LiveArrival, LiveFrameClass, LiveRole};
use rspice_cloud_live::{Guest, Host, Outgoing, Seat, Uuid};

use super::Live;
use crate::product::ProjectId;
use crate::services::live_sessions::{Choices, Facts, Person, Phase, Side, State};

/// No object of a project that a test shares has a higher id.
const HIGHEST_ID: u64 = 10_000;

/// Ada hosts, and Max has joined.
pub struct Together {
    ada: Seat,
    max: Seat,
    choices: Choices,
}

impl Together {
    /// Share `project` from the window of `host` with the window of `guest`.
    pub fn begin(host: &mut Live, guest: &mut Live, project: ProjectId, choices: Choices) -> Self {
        let seat = |account| Seat {
            account: Uuid::from_u128(account),
            app: Uuid::from_u128(account + 100),
        };
        let this = Self {
            ada: seat(1),
            max: seat(2),
            choices,
        };
        host.stand(
            this.state(true, Side::Host(Host::new(this.ada, HIGHEST_ID))),
            project,
        );
        guest.stand(
            this.state(false, Side::Guest(Guest::new(this.max))),
            project,
        );
        this.connect(host, guest);
        this
    }

    fn state(&self, hosting: bool, side: Side) -> State {
        let person = |seat: Seat, name: &str, host: bool| Person {
            account: seat.account,
            name: name.to_owned(),
            place: usize::from(!host),
            host,
            me: host == hosting,
            waits: false,
            may_edit: host || self.choices.guests_edit,
        };
        State {
            phase: Phase::Open,
            hosting,
            facts: Some(Facts {
                code: hosting.then(|| "K7QM-2XPD".to_owned()),
                choices: self.choices,
                people: vec![
                    person(self.ada, "Ada", true),
                    person(self.max, "Max", false),
                ],
                since: None,
            }),
            notice: None,
            side: Some(side),
        }
    }

    /// The guest is connected, for the first time or again.
    pub fn connect(&self, host: &Live, guest: &Live) {
        let role = if self.choices.guests_edit {
            LiveRole::Edits
        } else {
            LiveRole::Looks
        };
        let arrival = |seat, role| delivered(seat, LiveArrival::Here, role);
        give(guest, &arrival(self.ada, LiveRole::Hosts));
        give(guest, &arrival(self.max, role));
        if !connected(host) {
            give(host, &arrival(self.ada, LiveRole::Hosts));
        }
        give(host, &arrival(self.max, role));
    }

    /// The guest's connection breaks. What was under way is lost.
    pub fn disconnect(&self, host: &Live, guest: &Live) {
        with(guest, |side| match side {
            Side::Guest(guest) => guest.disconnect(),
            Side::Host(host) => host.disconnect(),
        });
        give(
            host,
            &delivered(self.max, LiveArrival::Dropped, LiveRole::Edits),
        );
    }

    /// Bring everything that waits to the other side, until neither has
    /// anything more to say.
    pub fn carry(&self, host: &Live, guest: &Live) {
        loop {
            let (from_host, from_guest) = (waiting(host), waiting(guest));
            if from_host.is_empty() && from_guest.is_empty() {
                return;
            }
            for (sent, from, to) in [(from_host, self.ada, guest), (from_guest, self.max, host)] {
                for Outgoing { class, content, .. } in sent {
                    let frame = DeliveredLiveFrame {
                        class,
                        account: from.account,
                        app: from.app,
                        content: &content,
                    };
                    give(to, &frame.encode());
                }
            }
        }
    }

    /// The window of `guest` follows the host.
    pub fn follow(&self, guest: &mut Live) {
        guest.follow(self.ada.account);
    }

    /// The server ended the session of `live`.
    pub fn end(live: &Live, why: &str) {
        if let Some(session) = live.session() {
            session.state().phase = Phase::Over(why.to_owned());
        }
    }
}

fn delivered(seat: Seat, how: LiveArrival, role: LiveRole) -> Vec<u8> {
    DeliveredLiveFrame {
        class: LiveFrameClass::Arrival,
        account: seat.account,
        app: seat.app,
        content: &[how as u8, role as u8],
    }
    .encode()
}

fn with<R>(live: &Live, work: impl FnOnce(&mut Side) -> R) -> Option<R> {
    (live.session()?).with(|state, _| state.side.as_mut().map(work))
}

fn connected(live: &Live) -> bool {
    with(live, |side| side.connected()).unwrap_or_default()
}

fn give(live: &Live, bytes: &[u8]) {
    let Some(session) = live.session() else {
        return;
    };
    session.with(|state, now| match &mut state.side {
        Some(Side::Host(host)) => host.receive(bytes, now),
        Some(Side::Guest(guest)) => guest.receive(bytes),
        None => {}
    });
}

fn waiting(live: &Live) -> Vec<Outgoing> {
    let Some(session) = live.session() else {
        return Vec::new();
    };
    session.with(|state, now| match &mut state.side {
        Some(Side::Host(host)) => {
            host.tick(now);
            std::iter::from_fn(|| host.next_outgoing()).collect()
        }
        Some(Side::Guest(guest)) => {
            guest.tick(now);
            std::iter::from_fn(|| guest.next_outgoing()).collect()
        }
        None => Vec::new(),
    })
}
