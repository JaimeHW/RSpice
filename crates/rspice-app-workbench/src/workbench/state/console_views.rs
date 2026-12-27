//! Transient views the workbench keeps over its own records: which log the
//! Console page shows and what the reader selected in it, the notification
//! centre's filter, and the inspector's inline edit. None of it is durable
//! engineering data.

/// Which log the Console page shows.
///
/// The session's log holds studio events and one start and one end line per
/// run; a run's own log holds everything that run wrote. The reader chooses
/// between them and nothing chooses for them: a run starting never takes the
/// page away from the log being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ConsoleChannel {
    #[default]
    Session,
    /// Every Verilog-A compile the project keeps a record of.
    Compile,
    /// One run's own log, by the run's display sequence.
    Run(u64),
}

/// The Console page's three severity toggles.
///
/// Debug and trace lines count as Info: they are notes, and a fourth toggle
/// would be a control for lines most runs never write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleSeverity {
    Errors,
    Warnings,
    Info,
}

impl ConsoleSeverity {
    pub const ALL: [Self; 3] = [Self::Errors, Self::Warnings, Self::Info];

    pub const fn of(severity: crate::diagnostics::LogSeverity) -> Self {
        use crate::diagnostics::LogSeverity;
        match severity {
            LogSeverity::Error => Self::Errors,
            LogSeverity::Warning => Self::Warnings,
            LogSeverity::Info | LogSeverity::Debug | LogSeverity::Trace => Self::Info,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Errors => "Errors",
            Self::Warnings => "Warnings",
            Self::Info => "Info",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Errors => 0,
            Self::Warnings => 1,
            Self::Info => 2,
        }
    }
}

/// The selected lines of a channel: every shown line from the one the
/// selection started on to the one it was extended to, both included.
///
/// Lines are addressed by the channel's own keys, which only grow down the
/// log, so the range survives lines arriving under it and a filter hiding
/// part of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleSelection {
    pub anchor: u64,
    pub cursor: u64,
}

impl ConsoleSelection {
    pub const fn single(key: u64) -> Self {
        Self {
            anchor: key,
            cursor: key,
        }
    }

    pub fn contains(self, key: u64) -> bool {
        (self.anchor.min(self.cursor)..=self.anchor.max(self.cursor)).contains(&key)
    }
}

/// Where the Console body has been asked to scroll, once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleReveal {
    Line(u64),
    End,
}

/// The reader's place on the Console page: the channel, what it is narrowed
/// to, and what is selected in it.
///
/// Transient. It is a reading position over logs, and a reopened session
/// starts at the end of its own.
#[derive(Debug, Clone, Default)]
pub struct ConsoleView {
    pub channel: ConsoleChannel,
    /// The severities switched off, by [`ConsoleSeverity::index`].
    hidden: [bool; 3],
    /// Case-insensitive text a shown line contains.
    pub find: String,
    pub selection: Option<ConsoleSelection>,
    pub reveal: Option<ConsoleReveal>,
    /// The first line of the session's log the reader has not had in front
    /// of them on the Console page. The Console tab counts the warnings and
    /// errors from here on.
    pub unseen_from: u64,
}

impl ConsoleView {
    /// Show `channel` from its latest line, with nothing selected.
    pub fn open(&mut self, channel: ConsoleChannel) {
        self.channel = channel;
        self.selection = None;
        self.reveal = Some(ConsoleReveal::End);
    }

    /// Select the session line `key` and bring it into view, clearing the
    /// find text and showing its severity, so nothing the reader set earlier
    /// hides the line they were sent to.
    pub fn show_session_line(&mut self, key: u64, severity: crate::diagnostics::LogSeverity) {
        self.show_line(ConsoleChannel::Session, key, severity);
    }

    /// Select line `key` of `channel` and bring it into view, as
    /// [`Self::show_session_line`] does on the session's log.
    pub fn show_line(
        &mut self,
        channel: ConsoleChannel,
        key: u64,
        severity: crate::diagnostics::LogSeverity,
    ) {
        self.channel = channel;
        self.find.clear();
        self.hidden[ConsoleSeverity::of(severity).index()] = false;
        self.selection = Some(ConsoleSelection::single(key));
        self.reveal = Some(ConsoleReveal::Line(key));
    }

    pub fn shows(&self, severity: ConsoleSeverity) -> bool {
        !self.hidden[severity.index()]
    }

    pub fn toggle(&mut self, severity: ConsoleSeverity) {
        let hidden = &mut self.hidden[severity.index()];
        *hidden = !*hidden;
    }

    /// The severities switched off, by [`ConsoleSeverity::index`].
    pub fn hidden(&self) -> [bool; 3] {
        self.hidden
    }
}

/// Which instance field an inspector inline edit is editing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum InlineEditField {
    /// The reference designator. Validated against the SPICE designator
    /// rules and case-insensitive uniqueness before it is ever applied.
    Instance,
    /// The instance value.
    Value,
    /// The complete free-form instance-parameter override string used by
    /// component families that do not publish a typed parameter contract.
    Parameters,
    /// One `key=value` instance parameter.
    Parameter(String),
}

/// The document and occurrence that authorized an isolated inspector draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineEditAuthority {
    pub project: crate::product::ProjectId,
    pub document: crate::state::CellViewRef,
    pub occurrence: Option<crate::state::workspace::DocumentOccurrence>,
    pub design_epoch: u64,
    pub document_epoch: u64,
}

/// One field's expected component and validated candidate. No design snapshot
/// is needed until the application publishes the completed edit.
#[derive(Debug, Clone)]
pub struct InlineEditSession {
    pub expected: crate::state::Component,
    pub field: InlineEditField,
    pub authority: InlineEditAuthority,
    pub description: String,
    pub buffer: String,
    pub candidate: Option<crate::state::Component>,
    pub error: Option<String>,
    pub widget: Option<egui::Id>,
}

/// A value typed in a field several selected parts share, held for the parts
/// it was typed for until it is written to them or given up.
#[derive(Debug, Clone)]
pub struct SharedEdit {
    /// The parts, in the document's order.
    pub parts: Vec<u64>,
    /// The property's key.
    pub field: String,
    /// What the field is called.
    pub label: String,
    pub authority: InlineEditAuthority,
    pub buffer: String,
    /// Each part as it stood and as the text leaves it, or why the parts
    /// refuse the text.
    pub candidate: Result<Vec<(crate::state::Component, crate::state::Component)>, String>,
    /// Why the text was refused once the field was left, said under it.
    pub refusal: Option<String>,
}

/// An inspector field remains a draft until Enter or a successful focus change.
/// Escape discards it without mutating the design or its history.
///
/// A field whose text was refused does not hold the reader there: moving on
/// to another field sets its draft aside, still outlined in its own field
/// with its reason, until it is corrected or discarded.
#[derive(Debug, Clone, Default)]
pub struct InlineEdit {
    session: Option<InlineEditSession>,
    refused: Vec<InlineEditSession>,
    shared: Vec<SharedEdit>,
}

impl InlineEdit {
    /// The open session or set-aside refusal for `component`'s `field`.
    fn draft_for(&self, component: u64, field: &InlineEditField) -> Option<&InlineEditSession> {
        let edits = |session: &&InlineEditSession| {
            session.expected.id == component && session.field == *field
        };
        self.session
            .as_ref()
            .filter(edits)
            .or_else(|| self.refused.iter().find(edits))
    }

    /// The buffer for `target`, or `None` when it holds neither the session
    /// nor a refused draft.
    pub fn buffer_for(&self, component: u64, field: &InlineEditField) -> Option<&str> {
        self.draft_for(component, field)
            .map(|session| session.buffer.as_str())
    }

    /// Whether `component`'s `field` holds the open session.
    pub fn is_editing(&self, component: u64, field: &InlineEditField) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.expected.id == component && session.field == *field)
    }

    /// Which of `component`'s fields holds the open session, if any.
    ///
    /// The inspector asks so a group of editable rows can reserve its
    /// validation strip for exactly as long as one of its own fields is being
    /// typed into, rather than permanently.
    pub fn editing_field(&self, component: u64) -> Option<&InlineEditField> {
        self.session
            .as_ref()
            .filter(|session| session.expected.id == component)
            .map(|session| &session.field)
    }

    /// Why the field's text was rejected, if it was.
    pub fn error_for(&self, component: u64, field: &InlineEditField) -> Option<&str> {
        self.draft_for(component, field)
            .and_then(|session| session.error.as_deref())
    }

    /// The refused drafts the reader has moved on from, oldest first.
    pub fn refused(&self) -> &[InlineEditSession] {
        &self.refused
    }

    /// Whether anything typed is still waiting: the open session, a refused
    /// draft, or a value typed for several parts.
    pub fn is_open(&self) -> bool {
        self.session.is_some() || !self.refused.is_empty() || !self.shared.is_empty()
    }

    /// The values typed for several parts and not written to them yet,
    /// oldest first.
    pub fn shared(&self) -> &[SharedEdit] {
        &self.shared
    }

    /// What is typed for `parts` in the field `field`, if anything.
    pub fn shared_for(&self, parts: &[u64], field: &str) -> Option<&SharedEdit> {
        self.shared
            .iter()
            .find(|edit| edit.parts == parts && edit.field == field)
    }

    /// Hold `edit` in place of what its field held for its parts before.
    pub fn set_shared(&mut self, edit: SharedEdit) {
        self.end_shared(&edit.parts, &edit.field);
        self.shared.push(edit);
    }

    /// Release what is typed for `parts` in the field `field`: written to
    /// them, or given up.
    pub fn end_shared(&mut self, parts: &[u64], field: &str) {
        self.shared
            .retain(|edit| edit.parts != parts || edit.field != field);
    }

    /// Keep only the values typed for several parts that `keep` accepts.
    pub fn retain_shared(&mut self, keep: impl FnMut(&SharedEdit) -> bool) {
        self.shared.retain(keep);
    }

    /// Set the open session's refused draft aside, so another field can be
    /// typed into while this one stays outlined with its reason.
    pub fn set_aside(&mut self) {
        if let Some(session) = self.session.take() {
            self.refused.retain(|refused| {
                refused.expected.id != session.expected.id || refused.field != session.field
            });
            self.refused.push(session);
        }
    }

    /// Take back the refused draft of `component`'s `field`, to resume it.
    pub fn take_refused(
        &mut self,
        component: u64,
        field: &InlineEditField,
    ) -> Option<InlineEditSession> {
        let at = self
            .refused
            .iter()
            .position(|session| session.expected.id == component && session.field == *field)?;
        Some(self.refused.remove(at))
    }

    /// Keep only the refused drafts `keep` accepts.
    pub fn retain_refused(&mut self, keep: impl FnMut(&InlineEditSession) -> bool) {
        self.refused.retain(keep);
    }

    pub fn session(&self) -> Option<&InlineEditSession> {
        self.session.as_ref()
    }

    pub fn begin(&mut self, session: InlineEditSession) {
        self.session = Some(session);
    }

    /// The host supplies either a validated complete candidate or its rejection.
    pub fn set_draft(&mut self, text: String, candidate: Result<crate::state::Component, String>) {
        if let Some(session) = &mut self.session {
            session.buffer = text;
            match candidate {
                Ok(candidate) => {
                    session.candidate = Some(candidate);
                    session.error = None;
                }
                Err(error) => {
                    session.candidate = None;
                    session.error = Some(error);
                }
            }
        }
    }

    /// Record why the typed text was not applied, or clear the rejection.
    pub fn set_error(&mut self, error: Option<String>) {
        if let Some(session) = &mut self.session {
            session.error = error;
        }
    }

    pub fn set_widget(&mut self, widget: egui::Id) {
        if let Some(session) = &mut self.session {
            session.widget = Some(widget);
        }
    }

    /// Release a committed or explicitly cancelled draft.
    pub fn end(&mut self) {
        self.session = None;
    }

    /// Discard the open draft, every refused one and every value typed for
    /// several parts.
    pub fn discard_all(&mut self) {
        self.session = None;
        self.refused.clear();
        self.shared.clear();
    }
}
