//! Notices the model raises for the reader: a failure, or a warning, of
//! something they asked for.
//!
//! The model writes the Console line itself and queues the notice here. The
//! toasts belong to the workbench, so the shell raises each queued notice as a
//! toast, in the order queued, at fixed points of the frame: at its start, and
//! before anything that shows the toasts or reads what they hold.
//!
//! The queue is runtime state. It is never persisted, and a clone of it is
//! empty, so a state cloned for a project transaction cannot raise a pending
//! notice twice.

/// How a notice reads: a failure, or something that completed, but not the way
/// the reader asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Error,
    Warning,
}

/// What a notice offers to do beside saying what happened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NoticeOffer {
    /// Show the Console line it was lifted from.
    #[default]
    ShowInConsole,
    /// Locate… for the first of the project's model files that is not
    /// where the project links it.
    LocateModelFile,
    /// Save the project.
    Save,
    /// Show Problems, where what the notice says is listed.
    ShowInProblems,
}

/// What a notice is about, where a later outcome of the same thing answers
/// it: a new notice about it takes the place of the one on screen, and what
/// puts it right takes that one away though it says nothing itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NoticeSubject {
    /// Saving this project.
    ProjectSave,
    /// A press of Run or of Check that this deck stopped.
    DeckRefused(crate::state::DeckId),
    /// The runs of the deck a run names, its file or its name.
    DeckRun(String),
    /// A press of Run that did not start this test.
    TestRefused(crate::product::SimulationPlanId),
    /// The runs of this test.
    TestRun(crate::product::SimulationPlanId),
    /// The enabled tests, run together.
    EnabledTests,
}

/// One notice, and the Console line that keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub kind: NoticeKind,
    pub title: String,
    pub detail: String,
    /// The Console line written for this notice. The toast offers to show it,
    /// so the mirrored copy of that line is the same notice, not another.
    pub log_id: u64,
    pub offer: NoticeOffer,
    pub subject: Option<NoticeSubject>,
}

/// Notices raised and not yet shown, oldest first.
#[derive(Debug, Default)]
pub struct NoticeQueue {
    pending: Vec<Notice>,
    /// What has been answered since the last frame: the notices about it on
    /// screen go.
    answered: Vec<NoticeSubject>,
    /// What an edit did beside what it was asked for, for the status bar.
    remark: Option<String>,
}

/// A notice belongs to the state that raised it. A copy of that state, such
/// as a project transaction's candidate, starts with none.
impl Clone for NoticeQueue {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl NoticeQueue {
    /// Queue `notice`. The first about its subject since the last frame takes
    /// the place of those on screen; another says more of the same outcome,
    /// and stands beside it.
    pub(crate) fn push(&mut self, notice: Notice) {
        if let Some(subject) = &notice.subject
            && !self
                .pending
                .iter()
                .any(|held| held.subject == notice.subject)
        {
            self.answered.push(subject.clone());
        }
        self.pending.push(notice);
    }

    /// Take back what has been said about `subject`, shown or not.
    pub(crate) fn withdraw(&mut self, subject: NoticeSubject) {
        self.pending
            .retain(|held| held.subject.as_ref() != Some(&subject));
        self.answered.push(subject);
    }

    pub(crate) fn remark(&mut self, remark: String) {
        self.remark = Some(remark);
    }

    /// What the last edit did beside what it was asked for. An edit that says
    /// itself what it did takes this and says it too; what is left goes on
    /// the status bar.
    pub fn take_remark(&mut self) -> Option<String> {
        self.remark.take()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.answered.is_empty() && self.remark.is_none()
    }

    /// The subjects answered since the last frame, whose notices on screen go
    /// before the pending ones are shown.
    pub fn take_answered(&mut self) -> Vec<NoticeSubject> {
        std::mem::take(&mut self.answered)
    }

    /// Every pending notice, oldest first, leaving the queue empty.
    pub fn take(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.pending)
    }

    /// Put `earlier`, raised before anything queued here, ahead of it, but
    /// for what has been answered here.
    pub fn prepend(&mut self, mut earlier: NoticeQueue) {
        earlier.pending.retain(|held| {
            held.subject
                .as_ref()
                .is_none_or(|subject| !self.answered.contains(subject))
        });
        earlier.pending.append(&mut self.pending);
        self.pending = earlier.pending;
        earlier.answered.append(&mut self.answered);
        self.answered = earlier.answered;
        self.remark = self.remark.take().or(earlier.remark);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(title: &str, log_id: u64) -> Notice {
        Notice {
            kind: NoticeKind::Error,
            title: title.to_owned(),
            detail: "detail".to_owned(),
            log_id,
            offer: NoticeOffer::ShowInConsole,
            subject: None,
        }
    }

    fn save_notice(title: &str, log_id: u64) -> Notice {
        Notice {
            subject: Some(NoticeSubject::ProjectSave),
            ..notice(title, log_id)
        }
    }

    /// What is put right takes the notice about it with it, one not shown
    /// yet too; what the thing that put it right has to say itself stays.
    #[test]
    fn a_notice_is_taken_back_once_its_subject_is_answered() {
        let mut queue = NoticeQueue::default();
        queue.push(notice("other", 1));
        queue.push(save_notice("failed", 2));
        queue.withdraw(NoticeSubject::ProjectSave);
        queue.push(save_notice("library not saved", 3));
        queue.push(save_notice("results not saved", 4));

        assert!(queue.take_answered().contains(&NoticeSubject::ProjectSave));
        let ids: Vec<_> = queue.take().into_iter().map(|n| n.log_id).collect();
        assert_eq!(ids, [1, 3, 4]);

        let mut earlier = NoticeQueue::default();
        earlier.push(save_notice("failed", 5));
        queue.withdraw(NoticeSubject::ProjectSave);
        queue.prepend(earlier);
        assert!(queue.take().is_empty(), "answered in the candidate");
    }

    #[test]
    fn a_clone_holds_no_pending_notice() {
        let mut queue = NoticeQueue::default();
        queue.push(notice("Save failed", 1));

        assert!(queue.clone().is_empty());
        assert!(!queue.is_empty(), "the original keeps its notice");
    }

    #[test]
    fn notices_leave_in_the_order_they_were_raised() {
        let mut queue = NoticeQueue::default();
        queue.push(notice("first", 1));
        queue.push(notice("second", 2));

        let titles: Vec<_> = queue.take().into_iter().map(|n| n.title).collect();
        assert_eq!(titles, ["first", "second"]);
        assert!(queue.is_empty());
    }

    #[test]
    fn earlier_notices_go_ahead_of_later_ones() {
        let mut earlier = NoticeQueue::default();
        earlier.push(notice("live", 1));
        let mut later = NoticeQueue::default();
        later.push(notice("candidate", 2));

        later.prepend(earlier);

        let ids: Vec<_> = later.take().into_iter().map(|n| n.log_id).collect();
        assert_eq!(ids, [1, 2]);
    }
}
