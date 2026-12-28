//! A pick on the schematic that another workspace asked for.
//!
//! A field that names a net, a part, a source or a loop probe can take its
//! name from the drawing: the field arms a pick, the schematic takes its next
//! click, names what is under it, and hands the name back to the field that
//! asked, in the workspace that asked. Escape on the schematic gives up the
//! pick. Nothing here is saved: a pick is an intent of this process.

use rspice_app_state::workbench::workspace::Workspace;

/// What a pick names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickKind {
    /// A net, from a wire or a pin: `out`, or `x1.out` inside an instance.
    Net,
    /// What a probe there measures: `V(out)` on a wire or a pin, `I(R1)` on
    /// a part.
    Signal,
    /// An independent voltage or current source.
    Source,
    /// A part.
    Instance,
    /// A resistor.
    Resistor,
    /// A loop probe, or any 0 V source.
    Probe,
}

impl PickKind {
    /// What the reader is asked to click, as the status line says it.
    #[must_use]
    pub const fn what(self) -> &'static str {
        match self {
            Self::Net => "a wire or a pin",
            Self::Signal => "a wire, a pin or a part",
            Self::Source => "a voltage or current source",
            Self::Instance => "a part",
            Self::Resistor => "a resistor",
            Self::Probe => "a loop probe",
        }
    }
}

/// One armed pick: what it names, and who it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickRequest {
    pub kind: PickKind,
    /// Who asked: the page or the analysis whose field takes the answer.
    pub owner: String,
    /// Which of the owner's fields takes the answer.
    pub field: u64,
    /// The field as its row labels it, for the status line.
    pub label: String,
    /// Keep taking clicks, one answer each, until Escape: a page that adds
    /// a row per pick asks for this. A single pick ends at its answer.
    pub repeat: bool,
    /// The workspace the field stands in, which the pick returns to.
    pub return_to: Workspace,
}

/// A name a pick gave, for the field that asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickAnswer {
    pub owner: String,
    pub field: u64,
    pub name: String,
}

/// The armed pick, if any, and the answers its fields have not taken yet.
#[derive(Debug, Clone, Default)]
pub struct SchematicPick {
    armed: Option<PickRequest>,
    answers: Vec<PickAnswer>,
    /// How many names the armed pick has given.
    picked: usize,
}

impl SchematicPick {
    /// Arm `request`, replacing any pick armed before it.
    pub fn arm(&mut self, request: PickRequest) {
        self.armed = Some(request);
        self.picked = 0;
    }

    /// The armed pick.
    #[must_use]
    pub fn armed(&self) -> Option<&PickRequest> {
        self.armed.as_ref()
    }

    /// How many names the armed pick has given so far.
    #[must_use]
    pub const fn picked(&self) -> usize {
        self.picked
    }

    /// Give up the armed pick; returns it.
    pub fn cancel(&mut self) -> Option<PickRequest> {
        self.armed.take()
    }

    /// The armed pick named `name`. Returns the workspace to go back to when
    /// the pick has ended with it, `None` while it keeps taking clicks or
    /// when nothing was armed.
    pub fn answer(&mut self, name: impl Into<String>) -> Option<Workspace> {
        let request = self.armed.as_ref()?;
        self.answers.push(PickAnswer {
            owner: request.owner.clone(),
            field: request.field,
            name: name.into(),
        });
        self.picked += 1;
        if request.repeat {
            return None;
        }
        self.armed.take().map(|request| request.return_to)
    }

    /// Take the answers waiting for `owner`, in the order they were picked.
    pub fn take_answers(&mut self, owner: &str) -> Vec<PickAnswer> {
        let (taken, kept) = std::mem::take(&mut self.answers)
            .into_iter()
            .partition(|answer| answer.owner == owner);
        self.answers = kept;
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(repeat: bool) -> PickRequest {
        PickRequest {
            kind: PickKind::Net,
            owner: "outputs".to_owned(),
            field: 7,
            label: "Output".to_owned(),
            repeat,
            return_to: Workspace::Simulate,
        }
    }

    #[test]
    fn a_single_pick_ends_at_its_answer_and_a_repeated_one_at_escape() {
        let mut pick = SchematicPick::default();
        pick.arm(request(false));
        assert_eq!(pick.answer("out"), Some(Workspace::Simulate));
        assert!(pick.armed().is_none());
        pick.arm(request(true));
        assert_eq!(pick.answer("a"), None);
        assert_eq!(pick.answer("b"), None);
        assert!(pick.cancel().is_some());
        let names: Vec<_> = pick
            .take_answers("outputs")
            .into_iter()
            .map(|answer| answer.name)
            .collect();
        assert_eq!(names, ["out", "a", "b"]);
        assert!(pick.take_answers("outputs").is_empty());
    }
}
