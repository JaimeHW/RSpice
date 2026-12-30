//! Who is in the live session, as this window shows them: each in a colour of
//! their own, and with what they are at.

use std::collections::HashMap;

use rspice_cloud_live::{Seat, Uuid};

use super::whereabouts::says;
use crate::services::live_sessions::{Facts, Person, Side, State};
use crate::ui::people::{PersonColor, initials};
use crate::workbench::app_state::Model;

/// Somebody who has joined, or waits to be let in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Member {
    pub account: Uuid,
    pub name: String,
    pub initials: String,
    pub color: PersonColor,
    pub host: bool,
    pub me: bool,
    pub waits: bool,
    pub may_edit: bool,
    pub here: bool,
    /// The window of theirs that shows what they are at.
    pub seat: Option<Seat>,
    /// What they are at, or were before the connection broke.
    pub at: Option<String>,
}

/// The people of the session, and what of them outlasts one look.
#[derive(Default)]
pub(super) struct People {
    colors: HashMap<Uuid, PersonColor>,
    pub members: Vec<Member>,
}

/// Everybody else who is connected, a window each.
pub(super) fn windows(side: &Side) -> Vec<&rspice_cloud_live::Person> {
    match side {
        Side::Host(host) => host.people().collect(),
        Side::Guest(guest) => guest.people().collect(),
    }
}

impl People {
    /// Take over who is in the session. `mine` is what this person is at, and
    /// `model` has the project of the session while that `is_open`.
    pub fn follow(&mut self, state: &State, model: &Model, is_open: bool, mine: Option<String>) {
        let Some(Facts { people, .. }) = &state.facts else {
            self.members.clear();
            return;
        };
        self.give_colors(people);
        let connected = state.side.as_ref().is_some_and(Side::connected);
        let windows = state.side.as_ref().map(windows).unwrap_or_default();
        let before = std::mem::take(&mut self.members);
        self.members = (people.iter())
            .map(|person| {
                let theirs = (windows.iter())
                    .filter(|window| window.seat.account == person.account)
                    .max_by_key(|window| window.activity.looks_at.is_some());
                let at = if person.me {
                    mine.clone()
                } else if connected {
                    theirs.and_then(|window| says(&window.activity, model, is_open))
                } else {
                    (before.iter())
                        .find(|member| member.account == person.account)
                        .and_then(|member| member.at.clone())
                };
                Member {
                    account: person.account,
                    name: person.name.clone(),
                    initials: initials(&person.name),
                    color: self.color(person.account),
                    host: person.host,
                    me: person.me,
                    waits: person.waits,
                    may_edit: person.may_edit,
                    here: connected && (person.me || theirs.is_some()),
                    seat: theirs.map(|window| window.seat),
                    at,
                }
            })
            .collect();
        self.members.sort_by_key(|member| !member.host);
    }

    pub fn color(&self, account: Uuid) -> PersonColor {
        self.colors.get(&account).copied().unwrap_or_default()
    }

    /// A colour comes with the place at which somebody joined, so that every
    /// window gives them the same one, and they keep it while others come and
    /// go. Whoever finds it taken gets the next free one.
    fn give_colors(&mut self, people: &[Person]) {
        self.colors
            .retain(|account, _| people.iter().any(|person| person.account == *account));
        let mut newcomers: Vec<_> = (people.iter())
            .filter(|person| !self.colors.contains_key(&person.account))
            .collect();
        newcomers.sort_by_key(|person| person.place);
        for person in newcomers {
            let own = PersonColor::of_place(person.place);
            let free = std::iter::successors(Some(own), |color| Some(color.next()))
                .take(PersonColor::COUNT)
                .find(|color| !self.colors.values().any(|taken| taken == color));
            self.colors.insert(person.account, free.unwrap_or(own));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(place: usize) -> Person {
        Person {
            account: Uuid::from_u128(place as u128),
            name: format!("Person {place}"),
            place,
            host: place == 0,
            me: false,
            waits: false,
            may_edit: false,
        }
    }

    fn colors(people: &People, of: &[Person]) -> Vec<PersonColor> {
        of.iter()
            .map(|person| people.color(person.account))
            .collect()
    }

    #[test]
    fn a_person_keeps_their_colour_and_shares_it_with_nobody() {
        let everybody: Vec<_> = (0..PersonColor::COUNT + 1).map(person).collect();
        let mut first = People::default();
        first.give_colors(&everybody[..4]);
        let before = colors(&first, &everybody[..4]);

        // The second one leaves, and more come than there were places for.
        let mut now = everybody.clone();
        now.remove(1);
        first.give_colors(&now);
        let given = colors(&first, &now);
        assert_eq!(given[0], before[0]);
        assert_eq!(given[1..3], before[2..4]);
        for (at, color) in given.iter().enumerate() {
            assert!(!given[..at].contains(color), "two people in {color:?}");
        }

        // A window that joins now shows everybody in the same colours,
        // whatever order it hears of them in.
        let mut late = People::default();
        let mut shuffled = now.clone();
        shuffled.reverse();
        late.give_colors(&shuffled);
        assert_eq!(colors(&late, &now), given);
    }
}
