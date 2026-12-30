//! Whether each kept run still stands for its test as the test is now.
//!
//! A run keeps the setup it ran, the design it ran on and what its models
//! held. While the open test computes as that setup does, on that design and
//! with those models, the run is what a run now would be, however many edits
//! came and went in between: an edit taken back, or the setup restored from
//! the run, leaves it current. The judgement is made again only when the
//! test, the design, the models or the kept runs change, and never saved: a
//! loaded project judges it again. It is the one answer to whether a run is
//! out of date: Results, Verify and the schematic all read it.

use std::collections::HashMap;
use std::sync::Arc;

use rspice_results::run_setup::{RunSource, RunSourceKind};

use crate::product::{ContentDigest, RunId};
use rspice_design::projection::ReadVerilogASource;

/// What has changed since a run: nothing, for a run that computes what a run
/// of its test would now.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunChanges {
    /// The circuit differs: a drawing, a cell it runs or a stimulus.
    pub circuit: bool,
    /// The test computes otherwise.
    pub test: bool,
    /// The sources of models that no longer hold what the run read.
    pub models: Vec<RunSource>,
}

impl RunChanges {
    /// Whether nothing has changed.
    #[must_use]
    pub fn is_none(&self) -> bool {
        !self.of_the_design() && !self.test
    }

    /// Whether the circuit or a model it uses differs, whatever became of
    /// the test: the values the run left on the drawing are then of another
    /// circuit.
    #[must_use]
    pub fn of_the_design(&self) -> bool {
        self.circuit || !self.models.is_empty()
    }

    /// What has changed since `run`, in a sentence: `The circuit has changed
    /// since Run 7.` `None` when nothing has.
    #[must_use]
    pub fn sentence(&self, run: &str) -> Option<String> {
        let mut changed = Vec::new();
        if self.circuit {
            changed.push("the circuit".to_owned());
        }
        if self.test {
            changed.push("the test".to_owned());
        }
        match self.models.as_slice() {
            [] => {}
            [model] => changed.push(source_named(model)),
            several => changed.push(format!("{} of its models", several.len())),
        }
        let several = changed.len() > 1 || self.models.len() > 1;
        let last = changed.pop()?;
        let mut words = if changed.is_empty() {
            last
        } else {
            format!("{} and {last}", changed.join(", "))
        };
        if let Some(first) = words.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        let have = if several { "have" } else { "has" };
        Some(format!("{words} {have} changed since {run}."))
    }
}

/// `source` as a sentence names it.
fn source_named(source: &RunSource) -> String {
    let name = &source.name;
    match source.kind {
        RunSourceKind::ModelFile => format!("the model file {name}"),
        RunSourceKind::ProjectModel | RunSourceKind::LibraryDevice => format!("the model {name}"),
        RunSourceKind::VerilogA => format!("the Verilog-A module {name}"),
    }
}

/// Where everything a judgement of the kept runs reads stood: the stamp each
/// part of the project issues on every edit. A frame compares this first, and
/// reads the setup and the design only once it has moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JudgedAt {
    /// Everything the project holds but the parts below.
    pub(crate) content: u64,
    pub(crate) drawing: u64,
    /// The libraries' content, then the folders they are read from.
    pub(crate) libraries: (u64, u64),
    pub(crate) models: u64,
    pub(crate) tests: u64,
    /// The last look at the table files that found one changed.
    pub(crate) tables: u64,
    /// The runs that keep a setup, in order.
    pub(crate) runs: Vec<RunId>,
}

/// What the judgements of the kept runs were made against.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct JudgedAgainst {
    /// A hash of the open test's setup.
    pub(crate) setup: u64,
    pub(crate) design: Option<ContentDigest>,
    /// The stamp of the project's models.
    pub(crate) models: u64,
    pub(crate) veriloga: Option<Arc<[ReadVerilogASource]>>,
    /// The runs judged, in order.
    pub(crate) runs: Vec<RunId>,
}

/// The kept runs of the open test, each with what has changed since.
#[derive(Debug, Clone, Default)]
pub struct KeptSetups {
    at: Option<JudgedAt>,
    against: Option<JudgedAgainst>,
    changes: HashMap<RunId, RunChanges>,
}

impl KeptSetups {
    /// Whether the run `run` computes what a run of the open test would now.
    /// `None` for a run that kept no setup, as a deck's run keeps none, or a
    /// run of another test.
    #[must_use]
    pub fn is_current(&self, run: RunId) -> Option<bool> {
        self.changes(run).map(RunChanges::is_none)
    }

    /// What has changed since the run `run`; `None` where
    /// [`Self::is_current`] says nothing of it.
    #[must_use]
    pub fn changes(&self, run: RunId) -> Option<&RunChanges> {
        self.changes.get(&run)
    }

    /// Every judgement: the runs of the open test that kept a setup.
    #[must_use]
    pub const fn judgements(&self) -> &HashMap<RunId, RunChanges> {
        &self.changes
    }

    /// Whether these judgements were made, or last found to stand, with
    /// everything where `at` says.
    pub(crate) fn made_at(&self, at: &JudgedAt) -> bool {
        self.at.as_ref() == Some(at)
    }

    /// These judgements stand with everything where `at` says.
    pub(crate) fn stand_at(&mut self, at: JudgedAt) {
        self.at = Some(at);
    }

    /// No run to judge, or no test to judge one against.
    pub(crate) fn nothing_to_judge(at: JudgedAt) -> Self {
        Self {
            at: Some(at),
            ..Self::default()
        }
    }

    /// Whether these judgements were made against `against`.
    pub(crate) fn made_against(&self, against: &JudgedAgainst) -> bool {
        self.against.as_ref() == Some(against)
    }

    /// The judgements `changes`, made against `against` with everything
    /// where `at` says.
    pub(crate) fn judged(
        at: JudgedAt,
        against: JudgedAgainst,
        changes: HashMap<RunId, RunChanges>,
    ) -> Self {
        Self {
            at: Some(at),
            against: Some(against),
            changes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(kind: RunSourceKind, name: &str) -> RunSource {
        RunSource {
            kind,
            name: name.to_owned(),
            id: None,
            digest: ContentDigest::from_bytes([1; 32]),
        }
    }

    #[test]
    fn what_changed_since_a_run_is_one_sentence() {
        let none = RunChanges::default();
        assert_eq!(none.sentence("Run 7"), None);
        let circuit = RunChanges {
            circuit: true,
            ..RunChanges::default()
        };
        assert_eq!(
            circuit.sentence("Run 7").as_deref(),
            Some("The circuit has changed since Run 7.")
        );
        let all = RunChanges {
            circuit: true,
            test: true,
            models: vec![changed(RunSourceKind::ModelFile, "nmos.lib")],
        };
        assert_eq!(
            all.sentence("Run 7").as_deref(),
            Some("The circuit, the test and the model file nmos.lib have changed since Run 7.")
        );
        let models = RunChanges {
            models: vec![
                changed(RunSourceKind::ProjectModel, "qx"),
                changed(RunSourceKind::VerilogA, "amp"),
            ],
            ..RunChanges::default()
        };
        assert_eq!(
            models.sentence("Run 7").as_deref(),
            Some("2 of its models have changed since Run 7.")
        );
    }
}
