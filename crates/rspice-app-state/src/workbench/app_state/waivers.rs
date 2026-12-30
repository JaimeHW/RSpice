//! Waivers on design-rule findings, as the workbench records and states them.
//!
//! The design crate decides what a waiver is and which finding it covers.
//! This is where one is recorded against the cellview that stores it — an
//! edit of that cellview's document, on its own undo stack — where every
//! check takes the waivers it applies, and where every published finding is
//! stated again against the waivers as they now stand.
//!
//! A waiver does not change what a check finds, only whether a finding counts,
//! so the waivers are not an input to a check's digest: recording one leaves
//! every finding current, and the published findings are re-stated in place
//! rather than going stale until somebody re-checks.

use std::sync::{Arc, OnceLock};

use rspice_design::drc::{
    CheckWaivers, DrcResult, DrcViolation, DrcWaiver, DrcWaivers, FindingRow, waiver_site,
};
use rspice_design::schematic::document::SchematicDocument;
use rspice_vocabulary::diagnostics::DiagnosticSuppression;

use super::diagnostic_store::{
    DiagnosticLevel, DiagnosticRecord, DiagnosticSubject, FindingKey, mint_canonical,
};
use super::model::Model;
use crate::state::{CellViewRef, ViewType};
use crate::workbench::app::schematic::edit_authority::ReadOnlyCause;

/// The producer every record about a stored waiver carries.
const WAIVER_PRODUCER: &str = "rspice.design.waivers";

/// Where the waiver of one finding is stored, and what it names there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaiverTarget {
    /// The cellview whose document stores the waiver.
    pub cell_view: CellViewRef,
    /// The code of the rule the finding is an instance of.
    pub rule: Arc<str>,
    /// The object inside that cellview the finding is located at.
    pub object: String,
    /// The rule and object of each further finding waived with it: the other
    /// open pins of the part a row states.
    pub also: Vec<(Arc<str>, String)>,
}

/// What the page may do about a finding's waiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaiverAction {
    /// The finding is not waived and its rule may be: record one.
    Waive(WaiverTarget),
    /// A waiver covers the finding: remove it, so the finding counts again.
    Remove(WaiverTarget),
    /// A stored waiver does nothing — its finding is gone, or its rule may
    /// not be waived or is not one this build has: delete it from the
    /// document that stores it.
    Delete(WaiverTarget),
}

impl WaiverAction {
    /// Where the waiver this acts on is stored, and what it names there.
    pub const fn target(&self) -> &WaiverTarget {
        match self {
            Self::Waive(target) | Self::Remove(target) | Self::Delete(target) => target,
        }
    }
}

impl WaiverTarget {
    /// Where a finding of `subject`'s check is waived, for a rule that may be
    /// waived at all.
    fn of_finding(subject: &CellViewRef, violation: &DrcViolation) -> Option<Self> {
        let rule = violation.violation_type;
        if !rule.rule().waivable {
            return None;
        }
        let (site, object) = waiver_site(&violation.location);
        Some(Self {
            cell_view: site.cloned().unwrap_or_else(|| subject.clone()),
            rule: Arc::from(rule.rule_code()),
            object,
            also: Vec::new(),
        })
    }

    fn of_stored(cell_view: &CellViewRef, waiver: &DrcWaiver) -> Self {
        Self {
            cell_view: cell_view.clone(),
            rule: Arc::from(waiver.rule.as_str()),
            object: waiver.object.clone(),
            also: Vec::new(),
        }
    }
}

/// What the page may do about the waiver of a finding of `subject`'s check:
/// remove the waiver covering it, waive it, or nothing, for a rule that may
/// not be waived.
pub fn finding_waiver_action(
    subject: &CellViewRef,
    violation: &DrcViolation,
) -> Option<WaiverAction> {
    let mut target = WaiverTarget::of_finding(subject, violation)?;
    Some(match &violation.waiver {
        // The waiver as it is stored, which an earlier build may have named
        // otherwise than this finding is keyed.
        Some(waiver) => {
            target.object.clone_from(&waiver.object);
            WaiverAction::Remove(target)
        }
        None => WaiverAction::Waive(target),
    })
}

/// [`finding_waiver_action`] of a row of `result`, which reaches every
/// finding the row stands for.
pub fn row_waiver_action(
    subject: &CellViewRef,
    row: &FindingRow,
    result: &DrcResult,
) -> Option<WaiverAction> {
    let mut action = finding_waiver_action(subject, &row.finding)?;
    if let WaiverAction::Waive(target) = &mut action {
        target.also = (row.of.iter())
            .filter_map(|place| result.violations().get(*place))
            .filter(|finding| finding.location != row.finding.location)
            .filter_map(|finding| WaiverTarget::of_finding(subject, finding))
            .map(|other| (other.rule, other.object))
            .collect();
    }
    Some(action)
}

/// The waiver covering a finding, as the record states it.
pub fn suppression_of(waiver: &DrcWaiver) -> DiagnosticSuppression {
    DiagnosticSuppression {
        rule: waiver.rule.clone(),
        reason: waiver.reason.clone(),
        author: waiver.author.clone(),
        waived_at_ms: waiver.waived_at_ms,
    }
}

/// The operating-system user a waiver is recorded under, read once.
fn waiver_author() -> &'static str {
    static AUTHOR: OnceLock<String> = OnceLock::new();
    AUTHOR.get_or_init(|| {
        ["USERNAME", "USER", "LOGNAME"]
            .into_iter()
            .find_map(|name| {
                std::env::var(name)
                    .ok()
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| "unknown user".to_owned())
    })
}

/// The cellview a workspace schematic buffer key names.
fn cell_view_of_key(key: &str) -> Option<CellViewRef> {
    let mut segments = key.splitn(3, '/');
    let (library, cell, view) = (segments.next()?, segments.next()?, segments.next()?);
    Some(CellViewRef::new(library, cell, view))
}

/// One record per waiver stored with `subject` that does not do what it
/// says: one the stored list could not be read for, one naming a rule this
/// build does not have, one on a rule that may not be waived, and one whose
/// finding is gone from `result`.
///
/// None of them is silently kept or silently deleted. Each says what it is
/// and offers to remove the waiver, except a list this build cannot read,
/// which it keeps as it is.
pub fn stored_waiver_records(
    model: &Model,
    subject: &CellViewRef,
    stored: &DrcWaivers,
    result: &DrcResult,
) -> Vec<DiagnosticRecord> {
    let project = model.workspace.content.project.id();
    let revision = model.workspace.content.project.revision().get();
    let document: Arc<str> = Arc::from(subject.key().as_str());
    let applied = CheckWaivers::for_subject(stored);
    let unmatched = applied.unmatched_in(result);
    let mut findings = Vec::new();
    if let Some(reason) = stored.unread() {
        findings.push(StoredWaiverFinding {
            code: "WAIVER-UNREADABLE",
            waiver: None,
            level: DiagnosticLevel::Warning,
            message: format!(
                "The waivers stored with {} cannot be read ({reason}); none of them is applied, \
                 and they are saved back unchanged.",
                subject.display_path()
            ),
        });
    }
    for waiver in stored.entries() {
        let finding = match waiver.violation_type() {
            None => StoredWaiverFinding {
                code: "WAIVER-UNKNOWN-RULE",
                waiver: Some(waiver),
                level: DiagnosticLevel::Info,
                message: format!(
                    "A waiver names {}, a rule this build does not have; it is kept and not \
                     applied.",
                    waiver.rule
                ),
            },
            Some(rule) if !rule.rule().waivable => StoredWaiverFinding {
                code: "WAIVER-NOT-WAIVABLE",
                waiver: Some(waiver),
                level: DiagnosticLevel::Warning,
                message: format!(
                    "The waiver of {} on {} is ignored: {} may not be waived, so the finding \
                     still counts.",
                    waiver.rule,
                    waiver.object,
                    rule.rule().title
                ),
            },
            Some(_) if unmatched.contains(&waiver) => StoredWaiverFinding {
                code: "WAIVER-UNMATCHED",
                waiver: Some(waiver),
                level: DiagnosticLevel::Info,
                message: format!(
                    "The waiver of {} on {} covers nothing: the finding it was recorded against \
                     is gone.",
                    waiver.rule, waiver.object
                ),
            },
            Some(_) => continue,
        };
        findings.push(finding);
    }
    let keys = findings
        .iter()
        .map(|finding| {
            FindingKey::new(
                WAIVER_PRODUCER,
                finding.code,
                Arc::clone(&document),
                finding.object(),
            )
        })
        .collect::<Vec<_>>();
    let canonicals = mint_canonical(&keys, revision, &format!("waivers:{}", subject.key()));
    findings
        .into_iter()
        .zip(keys)
        .zip(canonicals)
        .map(|((finding, key), canonical)| {
            let object = finding.object();
            DiagnosticRecord::new(
                canonical,
                finding.level,
                DiagnosticSubject::new(
                    project,
                    if object.is_empty() {
                        "Waivers".to_owned()
                    } else {
                        format!("Waiver \u{00b7} {object}")
                    },
                )
                .in_cell_view(subject.clone()),
                finding.message,
            )
            .keyed(key)
            .with_waiver_action(
                finding
                    .waiver
                    .map(|waiver| WaiverAction::Delete(WaiverTarget::of_stored(subject, waiver))),
            )
        })
        .collect()
}

/// One stored waiver, or the whole stored list, that does not do what it
/// says.
struct StoredWaiverFinding<'a> {
    code: &'static str,
    /// The waiver, where the finding is about one rather than the list.
    waiver: Option<&'a DrcWaiver>,
    level: DiagnosticLevel,
    message: String,
}

impl StoredWaiverFinding<'_> {
    /// What the finding is about, as its identity is keyed: the waiver's
    /// rule and object, or nothing for the list as a whole.
    fn object(&self) -> String {
        self.waiver
            .map(|waiver| format!("{} on {}", waiver.rule, waiver.object))
            .unwrap_or_default()
    }
}

impl Model {
    /// The view in front of the reader, where it is a schematic.
    fn active_schematic_view(&self) -> Option<CellViewRef> {
        matches!(
            self.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        )
        .then(|| self.workspace.content.active_view.clone())
    }

    /// Every schematic document the workspace holds, by cellview, the view in
    /// front of the reader read from its live editor.
    pub(crate) fn schematic_documents(&self) -> Vec<(CellViewRef, &SchematicDocument)> {
        let active = self.active_schematic_view();
        let mut documents = Vec::new();
        if let Some(active) = &active {
            documents.push((active.clone(), self.schematic.document()));
        }
        for (key, design) in &self.workspace.content.schematic_buffers {
            if active
                .as_ref()
                .is_some_and(|active| active.key().eq_ignore_ascii_case(key))
            {
                continue;
            }
            if let Some(cell_view) = cell_view_of_key(key) {
                documents.push((cell_view, design.document()));
            }
        }
        documents
    }

    /// The waivers stored with the schematic `cell_view`, where the
    /// workspace holds it.
    pub(in crate::workbench) fn schematic_waivers(
        &self,
        cell_view: &CellViewRef,
    ) -> Option<&DrcWaivers> {
        let key = cell_view.key();
        self.schematic_documents()
            .into_iter()
            .find(|(held, _)| held.key().eq_ignore_ascii_case(&key))
            .map(|(_, document)| &document.waivers)
    }

    /// The waivers a check of `subject` applies: its own, and each other
    /// schematic's, for the findings it states inside an instance of that
    /// schematic.
    pub(in crate::workbench) fn check_waivers(&self, subject: &CellViewRef) -> CheckWaivers {
        let subject_key = subject.key();
        let documents = self.schematic_documents();
        let empty = DrcWaivers::default();
        let own = documents
            .iter()
            .find(|(cell_view, _)| cell_view.key().eq_ignore_ascii_case(&subject_key))
            .map_or(&empty, |(_, document)| &document.waivers);
        documents
            .iter()
            .filter(|(cell_view, _)| !cell_view.key().eq_ignore_ascii_case(&subject_key))
            .fold(
                CheckWaivers::for_subject(own),
                |waivers, (cell_view, document)| {
                    waivers.instantiating(cell_view, &document.waivers)
                },
            )
    }

    /// Every waiver the documents open for editing store: each schematic's,
    /// and the symbol's in front of the reader. Taken before an undo or redo
    /// and compared after it, it says whether the step recorded or took
    /// away a waiver.
    pub fn stored_waivers(&self) -> StoredWaivers {
        StoredWaivers {
            schematics: self
                .schematic_documents()
                .into_iter()
                .map(|(cell_view, document)| (cell_view.key(), document.waivers.clone()))
                .collect(),
            symbol: (self.workspace.content.active_view_type() == Some(ViewType::Symbol))
                .then(|| self.load_active_symbol_document().ok())
                .flatten()
                .map(|document| document.waivers),
        }
    }

    /// Why the waivers stored with `cell_view` cannot be changed here, or
    /// `None` where they can.
    ///
    /// The one answer to it: the page offers Waive and Remove by it, and
    /// [`Self::edit_held_waivers`] edits by it, so a verb is never offered
    /// that the edit then refuses. A waiver is an edit of the document that
    /// stores it, so it is refused wherever any other edit of that document
    /// is, and the document has to be one the workbench edits: the view in
    /// front of the reader, or a schematic the project holds open.
    pub fn waiver_edit_refusal(&self, cell_view: &CellViewRef) -> Option<String> {
        if let Some(cause) = self.view_read_only_cause(cell_view) {
            let view = cell_view.display_path();
            return Some(match cause {
                ReadOnlyCause::Project => "The project is read-only".to_owned(),
                ReadOnlyCause::LiveSession => {
                    let why = self.live_session_refusal(cell_view).unwrap_or_default();
                    why.trim_end_matches('.').to_owned()
                }
                ReadOnlyCause::HierarchyReference => {
                    format!("{view} is open as a read-only reference")
                }
                ReadOnlyCause::LockedElsewhere => {
                    self.view_locked_elsewhere(cell_view).map_or_else(
                        || format!("{view} is being edited elsewhere"),
                        |lock| format!("{view} is being edited by {}", lock.holder()),
                    )
                }
                ReadOnlyCause::ChangedOnDisk => {
                    format!("{view} changed on disk since it was opened here")
                }
                ReadOnlyCause::FileMarkedReadOnly => {
                    format!("The file of {view} is marked read-only")
                }
                ReadOnlyCause::FileNotWritable => {
                    format!("You have no right to write the file of {view}")
                }
                ReadOnlyCause::ReadOnlyLibrary => format!("{} is read-only", cell_view.library),
            });
        }
        let key = cell_view.key();
        let active = self
            .workspace
            .content
            .active_view
            .key()
            .eq_ignore_ascii_case(&key);
        let editable = match self.workspace.content.active_view_type() {
            Some(ViewType::Schematic | ViewType::Testbench | ViewType::Symbol) if active => true,
            _ => self
                .workspace
                .content
                .schematic_buffers
                .keys()
                .any(|held| held.eq_ignore_ascii_case(&key)),
        };
        (!editable).then(|| format!("Open {} to change its waivers", cell_view.display_path()))
    }

    /// Apply `edit` to the schematic that stores the waivers of `cell_view`,
    /// refused where [`Self::waiver_edit_refusal`] refuses.
    ///
    /// The symbol in front of the reader stores its waivers through its
    /// editor, so for it the edit is handed back, unapplied, for the editor
    /// to make.
    pub fn edit_held_waivers(
        &mut self,
        cell_view: &CellViewRef,
        edit: StoredWaiverEdit,
    ) -> Result<Option<StoredWaiverEdit>, String> {
        if *cell_view != self.workspace.content.active_view {
            self.read_lock(cell_view);
        }
        if let Some(refusal) = self.waiver_edit_refusal(cell_view) {
            return Err(format!("{refusal}."));
        }
        let key = cell_view.key();
        let active = self
            .workspace
            .content
            .active_view
            .key()
            .eq_ignore_ascii_case(&key);
        match self.workspace.content.active_view_type() {
            Some(ViewType::Schematic | ViewType::Testbench) if active => {
                edit.apply_to_schematic(&mut self.schematic)?;
            }
            Some(ViewType::Symbol) if active => return Ok(Some(edit)),
            _ => {
                let held = self
                    .workspace
                    .content
                    .schematic_buffers
                    .keys()
                    .find(|held| held.eq_ignore_ascii_case(&key))
                    .cloned()
                    .ok_or_else(|| {
                        format!("Open {} to change its waivers.", cell_view.display_path())
                    })?;
                let mut editor = self
                    .workspace
                    .schematic_editor_mut(&held)
                    .ok_or_else(|| format!("{} could not be edited.", cell_view.display_path()))?;
                edit.apply_to_schematic(&mut editor.editor)?;
            }
        }
        Ok(None)
    }
}

/// The waivers the documents open for editing store, as
/// [`Model::stored_waivers`] takes them.
#[derive(Debug, PartialEq, Eq)]
pub struct StoredWaivers {
    schematics: Vec<(String, DrcWaivers)>,
    symbol: Option<DrcWaivers>,
}

impl StoredWaivers {
    /// Whether the symbol's waivers differ from what they were in `before`.
    pub fn symbol_changed_since(&self, before: &Self) -> bool {
        self.symbol != before.symbol
    }

    /// Whether any schematic's waivers differ from what they were in
    /// `before`.
    pub fn schematics_changed_since(&self, before: &Self) -> bool {
        self.schematics != before.schematics
    }
}

/// One change to the waivers a document stores.
pub enum StoredWaiverEdit {
    Waive(Vec<DrcWaiver>),
    Remove { rule: String, object: String },
}

impl StoredWaiverEdit {
    /// Waive the finding at `target` for `reason`, stamped now.
    pub fn waive(target: &WaiverTarget, reason: &str) -> Result<Self, String> {
        let waived_at_ms = crate::time_compat::checked_unix_time_ms()
            .map_err(|error| format!("The waiver was not recorded: {error}."))?;
        let own = std::iter::once((&target.rule, &target.object));
        let also = target.also.iter().map(|(rule, object)| (rule, object));
        let waiver = |(rule, object): (&Arc<str>, &String)| DrcWaiver {
            rule: rule.to_string(),
            object: object.clone(),
            reason: reason.to_owned(),
            author: waiver_author().to_owned(),
            waived_at_ms,
        };
        Ok(Self::Waive(own.chain(also).map(waiver).collect()))
    }

    /// Remove the waiver stored at `target`.
    pub fn remove(target: &WaiverTarget) -> Self {
        Self::Remove {
            rule: target.rule.to_string(),
            object: target.object.clone(),
        }
    }

    pub fn apply(self, waivers: &mut DrcWaivers) -> Result<(), String> {
        match self {
            Self::Waive(added) => added.into_iter().try_for_each(|waiver| {
                let waived = waivers.waive(waiver);
                waived.map(drop).map_err(|refusal| refusal.to_string())
            }),
            Self::Remove { rule, object } => waivers
                .remove(&rule, &object)
                .map(drop)
                .map_err(|refusal| refusal.to_string()),
        }
    }

    fn apply_to_schematic(
        self,
        schematic: &mut crate::state::SchematicState,
    ) -> Result<(), String> {
        match self {
            Self::Waive(added) => schematic.waive(added),
            Self::Remove { rule, object } => schematic.remove_waiver(&rule, &object).map(drop),
        }
    }
}
