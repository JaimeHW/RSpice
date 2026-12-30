//! A sheet of the host in a guest's window, which several people draw on.
//!
//! The guest sees their own strokes at once. What the host tells goes in
//! beneath them, and those that do not fit any more are taken back.

use std::collections::{HashMap, HashSet, VecDeque};

use rspice_cloud_live::{Content, Refusal};
use rspice_design::schematic::change::{Change, Conflict, Drawing, DrawingView};
use rspice_design::schematic::clipboard::ClipboardData;
use rspice_design::schematic::together::{Answer, GuestDrawing};
use rspice_project::{change_by_another_person, change_for_another_person};

use super::guest::guest;
use super::sheets::{self, Stamp};
use super::{OpenProject, documents};
use crate::services::live_sessions::LiveSession;
use crate::workbench::app_state::Model;

/// What the host's app said about a sheet.
pub(super) enum Heard {
    /// The sheet as a whole. With `taken`, what this window sent is in it.
    Whole { content: Content, taken: bool },
    /// What somebody did to it. With `taken`, that is what came of what this
    /// window sent.
    Change {
        content: Content,
        by: String,
        taken: bool,
    },
    /// What this window sent does not go in.
    Refused(Refusal),
}

/// What the guest drew and the host does not take.
pub(super) struct Lost {
    pub why: String,
    pub circuit: Option<ClipboardData>,
}

#[derive(Default)]
pub(super) struct GuestsSheet {
    /// The drawing as the host has it and as this window shows it, once the
    /// project that it belongs to is open.
    drawing: Option<GuestDrawing>,
    /// The state of the drawing in this window that `drawing` knows of.
    seen: Option<Stamp>,
    heard: VecDeque<Heard>,
    /// This window lost the thread and waits for the sheet as a whole; and
    /// whether the host took meanwhile what this window had sent.
    anew: Option<bool>,
    /// Who changed or removed what, while something of the guest's is without
    /// an answer.
    others: HashMap<u64, (String, &'static str)>,
    /// The guest could draw on it the last time.
    could_edit: bool,
}

impl GuestsSheet {
    pub fn hear(&mut self, heard: Heard) {
        self.heard.push_back(heard);
    }

    pub const fn is_open(&self) -> bool {
        self.drawing.is_some()
    }

    /// The sheet as it came last as a whole, for the project to open with.
    /// What was heard before that is in it.
    pub fn take_whole(&mut self) -> Option<Content> {
        let last = (self.heard.iter()).rposition(|heard| matches!(heard, Heard::Whole { .. }))?;
        match self.heard.drain(..=last).next_back() {
            Some(Heard::Whole { content, .. }) => Some(content),
            _ => None,
        }
    }

    /// The project is open here with the sheet as the host `told` it.
    pub fn open(&mut self, told: Drawing) {
        self.drawing = Some(GuestDrawing::new(told));
        self.seen = None;
    }

    /// The drawing as the host has it.
    pub fn told(&self) -> Option<Drawing> {
        let told = self.drawing.as_ref()?.told();
        Some(Drawing {
            document: told.document.clone(),
            pages: told.pages.clone(),
        })
    }

    /// The drawing as this window shows it.
    pub fn shown(&self) -> Option<DrawingView<'_>> {
        self.drawing.as_ref().map(GuestDrawing::shown)
    }

    /// Whether the guest has drawn something that has not reached the host.
    pub fn is_unsent(&self) -> bool {
        (self.drawing.as_ref()).is_some_and(GuestDrawing::has_open_changes)
    }

    /// Bring together what the guest drew and what the host told, unless the
    /// guest is in the middle of a gesture. Returns what is lost of theirs.
    pub fn meet(
        &mut self,
        session: &LiveSession,
        open: &mut OpenProject<'_>,
        view: &str,
        may_edit: bool,
    ) -> Option<Lost> {
        self.drawing.as_ref()?;
        let mine = sheets::settled(open.model, view)?;
        let stamp = sheets::stamp(open.model, view, mine);
        // Whoever only looks draws nothing. What the window keeps up by
        // itself, such as the numbers of the nets, is the host's to say.
        if self.seen != Some(stamp) && (may_edit || self.could_edit) {
            self.seen = Some(stamp);
            self.draw(open.model, view);
        }
        self.could_edit = may_edit;

        let name = documents::sheet_name(view);
        let news = !self.heard.is_empty();
        let refusal = self.listen(session, &name);
        let given_up = if may_edit || !self.is_unsent() || unanswered(session, &name) {
            Vec::new()
        } else {
            self.give_up()
        };
        let mut lost = None;
        if news || !given_up.is_empty() {
            lost = self.take_news(session, open.model, view, refusal, given_up);
        }
        if may_edit {
            self.send(session, &name);
        }
        if !self.is_unsent() {
            self.others.clear();
        }
        lost
    }

    /// See what the guest drew since the last time.
    pub fn draw(&mut self, model: &Model, view: &str) {
        let (Some(drawing), Some(mine)) = (&mut self.drawing, model.drawing_under(view)) else {
            return;
        };
        let shown = drawing.shown();
        let pages = sheets::pages(model, view, shown.pages);
        let now = DrawingView {
            document: mine.document(),
            pages: &pages,
        };
        match change_for_another_person(&Change::between(shown, now)) {
            Ok(change) => {
                drawing.draw(change);
            }
            Err(error) => log::warn!("What was drawn could not be sent: {error}"),
        }
    }

    /// Everything of the guest's that the host does not have.
    pub fn give_up(&mut self) -> Vec<Change> {
        (self.drawing.as_mut()).map_or_else(Vec::new, GuestDrawing::give_up)
    }

    /// Take over what the host told. Returns why it refused what the guest
    /// sent, if it did.
    fn listen(&mut self, session: &LiveSession, name: &str) -> Option<Refusal> {
        let drawing = self.drawing.as_mut()?;
        let mut refused = None;
        while let Some(heard) = self.heard.pop_front() {
            match heard {
                Heard::Refused(refusal) => {
                    drawing.refused();
                    refused = Some(refusal);
                }
                Heard::Whole { content, taken } => match documents::to_sheet(&content) {
                    Ok(sheet) => {
                        let taken = self.anew.take().unwrap_or_default() || taken;
                        let told = sheet.into_drawing();
                        drawing.start_over(told, taken.then_some(Answer::Taken));
                    }
                    Err(why) => log::warn!("A sheet of the host could not be read: {why}"),
                },
                Heard::Change { content, by, taken } => {
                    if let Some(took) = &mut self.anew {
                        *took |= taken;
                        continue;
                    }
                    let answer = taken.then_some(Answer::Taken);
                    let followed = documents::to_change(&content).and_then(|change| {
                        if !taken && drawing.has_open_changes() {
                            self.others.extend(change.objects().iter().map(|one| {
                                let did = one.after.as_ref().map_or("removed", |_| "changed");
                                (one.id, (by.clone(), did))
                            }));
                        }
                        (drawing.hear(&change, answer))
                            .map_err(|conflict| format!("it does not fit: {conflict:?}"))
                    });
                    if let Err(why) = followed {
                        log::warn!("{name} is fetched again, as a change of it was missed: {why}");
                        self.anew = Some(taken);
                        session.with(|state, _| {
                            if let Some(guest) = guest(state) {
                                guest.start_anew(name);
                            }
                        });
                    }
                }
            }
        }
        refused
    }

    /// Show what came of what was heard.
    fn take_news(
        &mut self,
        session: &LiveSession,
        model: &mut Model,
        view: &str,
        refusal: Option<Refusal>,
        given_up: Vec<Change>,
    ) -> Option<Lost> {
        let drawing = self.drawing.as_mut()?;
        let pages = sheets::pages(model, view, drawing.shown().pages);
        let news = drawing.news();
        if !news.change.is_empty() {
            let mine = model.drawing_under(view)?.document();
            let shown = change_by_another_person(news.change, mine)
                .map_err(|error| error.to_string())
                .and_then(|change| {
                    (model.take_in_change(view, &change, pages))
                        .map_err(|conflict| format!("{conflict:?}"))
                });
            if let Err(why) = shown {
                log::warn!("The sheet {view} is shown anew: {why}");
                if let Err(why) = sheets::show(model, view, drawing.shown()) {
                    log::warn!("A sheet of the host could not be shown: {why}");
                }
            }
            self.seen =
                (model.drawing_under(view)).map(|drawing| sheets::stamp(model, view, drawing));
        }
        if !given_up.is_empty() {
            return Some(Lost {
                why: format!("{} lets you look, but not edit.", session.host()),
                circuit: sheets::circuit(&given_up),
            });
        }
        if news.lost.is_empty() {
            return None;
        }
        let why = match refusal {
            Some(Refusal::NotAllowed) => {
                format!("{} lets you look, but not edit.", session.host())
            }
            Some(Refusal::NotReadable) => {
                format!(
                    "{}\u{2019}s app could not read your last change.",
                    session.host()
                )
            }
            Some(Refusal::NotThere) => format!("{} removed this sheet.", session.host()),
            Some(Refusal::TooLate) | None => self.who_was_first(session, &news.lost),
        };
        let changes: Vec<Change> = news.lost.into_iter().map(|(change, _)| change).collect();
        Some(Lost {
            why,
            circuit: sheets::circuit(&newly_drawn(&changes)),
        })
    }

    /// Who changed what the guest was changing too, as a sentence.
    fn who_was_first(&self, session: &LiveSession, lost: &[(Change, Conflict)]) -> String {
        let first = lost.iter().find_map(|(change, conflict)| {
            let theirs = |id: &u64| Some((*id, self.others.get(id)?));
            (conflict.objects.iter().find_map(theirs))
                .or_else(|| change.objects().iter().find_map(|one| theirs(&one.id)))
                .map(|(id, who)| (change, id, who.clone()))
        });
        let Some((change, id, (who, did))) = first else {
            return format!(
                "Somebody changed the same as you first, so {} has theirs.",
                session.host()
            );
        };
        let object = sheets::name_of(change, id);
        format!(
            "{who} {did} {} first, so your change was taken back.",
            object.as_deref().unwrap_or("the same as you")
        )
    }

    /// Send the next change of the guest, unless one is on its way.
    fn send(&mut self, session: &LiveSession, name: &str) {
        let Some(change) = (self.drawing.as_mut()).and_then(GuestDrawing::send) else {
            return;
        };
        match documents::from_change(change) {
            Ok(content) => session.with(|state, _| {
                if let Some(guest) = guest(state) {
                    guest.change(name, content);
                }
            }),
            Err(why) => {
                log::warn!("What was drawn could not be sent: {why}");
                self.heard.push_back(Heard::Refused(Refusal::NotReadable));
            }
        }
    }
}

fn unanswered(session: &LiveSession, name: &str) -> bool {
    session.with(|state, _| guest(state).is_some_and(|guest| guest.unanswered(name)))
}

/// What of `changes` is about objects that the guest drew themselves. The
/// others are still there, as somebody else left them.
fn newly_drawn(changes: &[Change]) -> Vec<Change> {
    let new: HashSet<u64> = (changes.iter().flat_map(Change::objects))
        .filter(|one| one.before.is_none())
        .map(|one| one.id)
        .collect();
    (changes.iter())
        .map(|change| {
            let objects = change.objects().iter();
            Change::of_objects(
                objects
                    .filter(|one| new.contains(&one.id))
                    .cloned()
                    .collect(),
            )
        })
        .collect()
}
