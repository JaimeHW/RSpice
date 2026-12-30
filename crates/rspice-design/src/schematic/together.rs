//! One drawing that several people draw on at once.
//!
//! One of them decides in which order the changes go in: the host. Whoever
//! else draws sees their own strokes at once, and sends each as a change. The
//! host puts it into the drawing as that is by then, or refuses it if somebody
//! else was first, and tells everybody what came of it.
//!
//! So a guest has the drawing twice: as the host last told it, and with the
//! changes in it that the host has not answered yet. Whenever something
//! comes from the host, these go onto the new state again. One that does not
//! fit any more is lost; the guest is told of it.

use std::collections::VecDeque;

use super::change::{Change, Conflict, Drawing, DrawingView};

/// The drawing as the host last told it to the others.
#[derive(Debug, Clone)]
pub struct HostedDrawing {
    told: Drawing,
}

impl HostedDrawing {
    pub const fn new(told: Drawing) -> Self {
        Self { told }
    }

    /// What there is to tell of the drawing as it is `now`.
    pub fn tell(&mut self, now: DrawingView<'_>) -> Option<Change> {
        let change = Change::between(self.told.view(), now);
        if change.is_empty() {
            return None;
        }
        change.put(&mut self.told.document, &mut self.told.pages);
        Some(change)
    }
}

/// The drawing as a guest has it.
#[derive(Debug, Clone)]
pub struct GuestDrawing {
    told: Drawing,
    /// `told` with the open changes in it: what the guest sees.
    shown: Drawing,
    asked: Option<Asked>,
    /// The guest's changes that are still to be sent, oldest first.
    open: VecDeque<Change>,
    /// What the host took and refused since the last [`GuestDrawing::news`].
    taken: Option<Change>,
    refused: Option<Asked>,
}

/// A change that is on its way to the host.
#[derive(Debug, Clone)]
struct Asked {
    change: Change,
    /// Why it does not fit what the host told since. It is out of sight then,
    /// and the host has the last word on it.
    conflict: Option<Conflict>,
}

/// What became of the change that the guest sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// It is in.
    Taken,
    /// Somebody else was first.
    Refused,
}

/// What comes of what the host told.
#[derive(Debug, Default)]
pub struct News {
    /// What changes for the guest's eyes: the drawing that they work on has
    /// to take it in.
    pub change: Change,
    /// The changes of theirs that did not go in, and what somebody else was
    /// first to change. That is empty where the host had another reason.
    pub lost: Vec<(Change, Conflict)>,
}

impl GuestDrawing {
    pub fn new(told: Drawing) -> Self {
        Self {
            shown: told.clone(),
            told,
            asked: None,
            open: VecDeque::new(),
            taken: None,
            refused: None,
        }
    }

    /// What the guest sees, once their own drawing took in all the news.
    pub const fn shown(&self) -> DrawingView<'_> {
        self.shown.view()
    }

    /// The drawing as the host has it.
    pub const fn told(&self) -> DrawingView<'_> {
        self.told.view()
    }

    /// The guest drew: `change` leads from what is [shown](Self::shown) to
    /// their drawing as it is now. Returns whether there is something in it.
    pub fn draw(&mut self, change: Change) -> bool {
        if change.is_empty() {
            return false;
        }
        change.put(&mut self.shown.document, &mut self.shown.pages);
        self.open.push_back(change);
        true
    }

    /// The next change to send to the host, unless one is on its way: the
    /// host answers them one by one.
    pub fn send(&mut self) -> Option<&Change> {
        if self.asked.is_some() {
            return None;
        }
        let change = self.open.pop_front()?;
        let asked = Asked {
            change,
            conflict: None,
        };
        Some(&self.asked.insert(asked).change)
    }

    /// Whether something that the guest drew has not reached the host.
    pub fn has_open_changes(&self) -> bool {
        self.asked.is_some() || !self.open.is_empty()
    }

    /// The host told what somebody changed: with an `answer`, what came of
    /// the guest's own change. An error says that the guest does not have the
    /// drawing that the change starts from.
    pub fn hear(&mut self, change: &Change, answer: Option<Answer>) -> Result<(), Conflict> {
        change.check(self.told.view())?;
        change.put(&mut self.told.document, &mut self.told.pages);
        self.answered(answer);
        Ok(())
    }

    /// The host refused the guest's change.
    pub fn refused(&mut self) {
        self.answered(Some(Answer::Refused));
    }

    /// The host told the whole drawing, and what became of the guest's change
    /// if it was answered in the meantime.
    pub fn start_over(&mut self, told: Drawing, answer: Option<Answer>) {
        self.told = told;
        self.answered(answer);
    }

    fn answered(&mut self, answer: Option<Answer>) {
        let Some(answer) = answer else {
            return;
        };
        match (answer, self.asked.take()) {
            (Answer::Refused, asked) => self.refused = asked,
            (
                Answer::Taken,
                Some(Asked {
                    change,
                    conflict: None,
                }),
            ) => {
                for later in &mut self.open {
                    later.follow(&change, self.told.view());
                }
                self.taken = Some(change);
            }
            (Answer::Taken, _) => {}
        }
    }

    /// Everything of the guest's that the host does not have, for when there
    /// is no host to answer any more.
    pub fn give_up(&mut self) -> Vec<Change> {
        (self.asked.take().into_iter())
            .map(|asked| asked.change)
            .chain(self.open.drain(..))
            .collect()
    }

    /// What comes of everything that was heard since the last time.
    pub fn news(&mut self) -> News {
        let mut lost: Vec<_> = (self.refused.take())
            .map(|asked| (asked.change, asked.conflict.unwrap_or_default()))
            .into_iter()
            .collect();
        let shown = (self.has_open_changes()).then(|| self.with_open_changes(&mut lost));
        let now = shown.as_ref().unwrap_or(&self.told).view();
        let mut change = Change::between(self.shown.view(), now);
        if let Some(taken) = self.taken.take() {
            change.answers(&taken, &self.told.document);
        }
        match shown {
            Some(shown) => self.shown = shown,
            None => change.put(&mut self.shown.document, &mut self.shown.pages),
        }
        News { change, lost }
    }

    /// What the host told with the open changes in it. Those still to be sent
    /// that do not fit any more are `lost`.
    fn with_open_changes(&mut self, lost: &mut Vec<(Change, Conflict)>) -> Drawing {
        let mut shown = self.told.clone();
        let mut waiting = std::mem::take(&mut self.open);
        if let Some(asked) = &mut self.asked {
            for (from, to) in asked.change.number_nets_for(&shown.document) {
                for later in &mut waiting {
                    later.renumber_net(from, to);
                }
            }
            asked.conflict = asked.change.apply(&mut shown).err();
        }
        while let Some(mut change) = waiting.pop_front() {
            for (from, to) in change.number_nets_for(&shown.document) {
                for later in &mut waiting {
                    later.renumber_net(from, to);
                }
            }
            match change.apply(&mut shown) {
                Ok(()) => self.open.push_back(change),
                Err(conflict) => lost.push((change, conflict)),
            }
        }
        shown
    }
}

#[cfg(test)]
mod tests;
