//! Why Run, or Check and netlist, refused a deck, kept for Problems.
//!
//! The check that runs while a deck is written finds what does not parse. A
//! deck that parses can still be refused as its run is prepared: a model
//! nothing defines, a deck with no analysis. That reason is listed as a
//! finding of the deck, at the file and line it is on, and stands until the
//! deck is pressed again; an edit of anything the deck reads leaves it out of
//! date, as it leaves the deck's other findings.
//!
//! The editor marks the line of it, and the line that stopped the deck's last
//! run ([`StoppedAt`]), as it marks those of the check.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rspice_app_runs::simulation::manual_run::StoppedAt;

use super::diagnostics::{ProblemMark, card_mark};
use super::{NetlistCollection, NetlistDocumentState, NetlistTab};
use crate::state::DeckId;
use crate::state::netlist_diagnostics::{Diagnostic, NetlistDiagnosticCollection};
use rspice_vocabulary::diagnostics::DiagnosticSeverity;

/// The one finding a refused deck has of its refusal.
#[derive(Debug, Clone)]
pub(super) struct RunRefusal {
    deck: DeckId,
    finding: Arc<NetlistDiagnosticCollection>,
    /// The revision of the deck's own text it was refused at.
    revision: u64,
    /// The open files the deck is read with, each by its path and the
    /// revision it was refused at, or that it opened at since.
    files: Vec<(PathBuf, u64)>,
    /// The changes found on disk by then.
    reads_changed: u64,
    /// Whether every edit since left what the deck reads as it was.
    current: bool,
}

impl NetlistDocumentState {
    /// List in Problems why the deck `deck` was refused: `finding`, of its
    /// files as they read now. A refusal the deck's own check already lists
    /// at that place is not listed again.
    pub(crate) fn keep_run_refusal(&mut self, deck: DeckId, mut finding: Diagnostic) {
        let Some(text) = self.decks.get(deck).map(|deck| deck.root.text.clone()) else {
            return;
        };
        let revision = text.revision();
        finding.bind_validation(revision, "run-refusal");
        let Ok(finding) = NetlistDiagnosticCollection::try_new(vec![finding], text.as_str()) else {
            return;
        };
        self.run_refusal = Some(RunRefusal {
            deck,
            finding: Arc::new(finding),
            revision,
            files: self.files_read_with(deck).collect(),
            reads_changed: self.reads_changed,
            current: true,
        });
        self.drop_restated_refusal();
    }

    /// Withdraw the refusal: the deck is pressed again.
    pub(crate) fn withdraw_run_refusal(&mut self) {
        self.run_refusal = None;
    }

    /// The refusal as Problems lists it, while its deck is open.
    pub fn refused_run(&self) -> Option<NetlistCollection<'_>> {
        let refusal = self.standing_refusal()?;
        Some(NetlistCollection {
            findings: &refusal.finding,
            revision: refusal.revision,
            validated: Some(refusal.revision),
            current: refusal.stands(self.reads_changed),
        })
    }

    /// The refusal's finding under `id`, with the deck it is of and whether
    /// it stands.
    pub(super) fn refusal_finding(
        &self,
        id: uuid::Uuid,
    ) -> Option<(NetlistTab, &Diagnostic, bool)> {
        let refusal = self.standing_refusal()?;
        let finding = refusal
            .finding
            .iter()
            .find(|finding| finding.canonical.diagnostic_id == id)?;
        Some((
            NetlistTab::Deck(refusal.deck),
            finding,
            refusal.stands(self.reads_changed),
        ))
    }

    fn standing_refusal(&self) -> Option<&RunRefusal> {
        self.run_refusal
            .as_ref()
            .filter(|refusal| self.decks.contains(refusal.deck))
    }

    /// Hold the refusal against what its deck reads now. Asked as the
    /// revision moves, which every edit and change of the front does. A file
    /// the reader opened since reads as it did on disk until it is edited.
    pub(super) fn restamp_refusal(&mut self) {
        let Some(mut refusal) = self.run_refusal.take() else {
            return;
        };
        let Some(root) = self
            .decks
            .get(refusal.deck)
            .map(|deck| deck.root.text.revision())
        else {
            return;
        };
        refusal.current &= root == refusal.revision;
        for (path, revision) in self.files_read_with(refusal.deck) {
            match refusal.files.iter().find(|(kept, _)| *kept == path) {
                Some((_, kept)) => refusal.current &= *kept == revision,
                None => refusal.files.push((path, revision)),
            }
        }
        self.run_refusal = Some(refusal);
    }

    /// Let the refusal go where the deck's own check lists its cause: one
    /// cause is one row.
    pub(super) fn drop_restated_refusal(&mut self) {
        let Some(refusal) = self.standing_refusal() else {
            return;
        };
        let document = NetlistTab::Deck(refusal.deck);
        let listed = if self.front == document {
            (self.diag_revision == Some(self.revision)).then_some(&self.diagnostics)
        } else {
            self.behind
                .iter()
                .find(|behind| behind.document == document && behind.stands(self.reads_changed))
                .map(|behind| &behind.findings)
        };
        let restated = listed.is_some_and(|listed| {
            refusal.finding.iter().any(|refused| {
                listed.iter().any(|finding| {
                    finding.is_current()
                        && finding.severity == DiagnosticSeverity::Error
                        && same_cause(finding, refused)
                })
            })
        });
        if restated {
            self.run_refusal = None;
        }
    }

    fn files_read_with(&self, deck: DeckId) -> impl Iterator<Item = (PathBuf, u64)> + '_ {
        self.decks
            .checked_with(deck)
            .map(|file| (file.path.clone(), file.text.revision()))
    }
}

impl RunRefusal {
    const fn stands(&self, reads_changed: u64) -> bool {
        self.current && self.reads_changed == reads_changed
    }
}

/// What the mark of a line was read from: the file in front, its text's
/// revision, and the refusal or the run that names the line.
type MarkKey = (NetlistTab, u64, Option<(uuid::Uuid, bool)>, Option<u64>);

/// The line of the text in front, `text`, that the deck was refused for or
/// that stopped its last run, `stopped`, marked with why. The line of a run
/// is marked while it reads as the run read it. Read once for each text and
/// press, and kept under `id`.
pub(super) fn stopped_mark(
    ctx: &egui::Context,
    id: egui::Id,
    netlist: &NetlistDocumentState,
    stopped: Option<&StoppedAt>,
    text: &crate::state::RevisedText,
) -> Option<ProblemMark> {
    let (deck, include) = super::front_file(&netlist.front)?;
    let refusal = netlist
        .standing_refusal()
        .filter(|refusal| refusal.deck == deck);
    let stopped = stopped.filter(|stopped| stopped.deck == deck);
    let refused = refusal.and_then(|refusal| {
        let finding = refusal.finding.iter().next()?;
        Some((finding, refusal.stands(netlist.reads_changed)))
    });
    if refused.is_none() && stopped.is_none() {
        return None;
    }
    let key: MarkKey = (
        netlist.front.clone(),
        text.revision(),
        refused.map(|(finding, stands)| (finding.canonical.diagnostic_id, stands)),
        stopped.map(|stopped| stopped.run),
    );
    let held = ctx.data(|data| data.get_temp::<(MarkKey, Option<ProblemMark>)>(id));
    if let Some((of, mark)) = held
        && of == key
    {
        return mark;
    }
    let in_front = |path: Option<&Path>| match (path, include) {
        (None, None) => true,
        (Some(path), Some(include)) => same_file(Some(path), Some(Path::new(include))),
        _ => false,
    };
    let of_refusal = refused
        .filter(|(_, stands)| *stands)
        .and_then(|(finding, _)| {
            // Only a line of an included file is not a line of the deck.
            let (path, line) = match finding.line {
                Some(line) => (None, line),
                None => (finding.source_path.as_deref(), finding.source_line?),
            };
            in_front(path)
                .then(|| card_mark(text.as_str(), line, None, &finding.message))
                .flatten()
        });
    let mark = of_refusal.or_else(|| {
        let stopped = stopped.filter(|stopped| in_front(stopped.include.as_deref()))?;
        let line = stopped.line.checked_sub(1)?;
        card_mark(text.as_str(), line, Some(&stopped.text), &stopped.said)
    });
    ctx.data_mut(|data| data.insert_temp(id, (key, mark.clone())));
    mark
}

/// Whether `finding` of the deck's check says why the deck was `refused`: it
/// is on the same line of the same file, the deck's own or one it includes;
/// or, for a refusal that names no line, it says that the deck does not
/// parse, which is the first thing a run is refused for.
fn same_cause(finding: &Diagnostic, refused: &Diagnostic) -> bool {
    match (refused.line, refused.source_line) {
        (Some(line), _) => finding.line == Some(line),
        (None, Some(line)) => {
            finding.line.is_none()
                && finding.source_line == Some(line)
                && same_file(
                    finding.source_path.as_deref(),
                    refused.source_path.as_deref(),
                )
        }
        (None, None) => {
            finding.canonical.code.as_ref() == "SPICE-PARSE-ERROR"
                || finding.message == refused.message
        }
    }
}

fn same_file(left: Option<&Path>, right: Option<&Path>) -> bool {
    use crate::workbench::documents::deck_files::file_identity;
    match (left, right) {
        (Some(left), Some(right)) => left == right || file_identity(left) == file_identity(right),
        (None, None) => true,
        _ => false,
    }
}
