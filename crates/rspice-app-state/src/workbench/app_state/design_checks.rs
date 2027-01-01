//! Runtime design-check evidence keyed by exact project cell/view identity.
//!
//! Interactive checks are derived evidence: they do not dirty project bytes.
//! Each receipt binds the checker profile and
//! everything its check read, so switching documents can never relabel
//! another cell's findings as current, and drawing in a cellview the check
//! never read never stales them.

use std::collections::BTreeMap;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::product::{ContentDigest, ProjectId};
use crate::state::{
    CanonicalCellViewOwnerKey, CellViewRef, ViewType, canonical_cell_view_owner_key,
};
use rspice_design::drc::{
    CheckReach, DrcConfig, DrcLocation, DrcResult, DrcViolation, DrcViolationType, FindingRow,
};
use rspice_design::projection::DesignProjection;
use rspice_design::schematic::design_note::DesignNoteKind;
use rspice_design::schematic::spice_directive::global_card_names;
use rspice_schematic_editor::view::violations::DrawnObjects;

use super::diagnostic_store::DigestStamp;
pub use super::diagnostic_store::{
    DiagnosticInputs, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject, FindingKey,
    FindingVerb, RelatedPlace, mint_canonical,
};
use super::model::{Model, SlotFacts};
use super::waivers;

mod anchor;
pub(crate) mod live;
mod parts_needing_model;
pub use anchor::{model_design_view, model_location_anchor};
pub(in crate::workbench) use live::live_check_digest;

/// Producer identity every schematic and electrical rule finding carries.
pub const DESIGN_RULE_PRODUCER: &str = "rspice.design.rules";

const DESIGN_CHECK_DIGEST_DOMAIN: &[u8] = b"rspice-interactive-design-check/v1\0";

/// A design check worked out and ready to publish: what it found, the
/// records the Problems page lists them by, and the design it checked. One
/// worked out on a copy of the model is published into the model it was
/// copied from only while that model's design is still the one checked.
#[derive(Debug, Clone)]
pub struct WorkedOutDesignCheck {
    subject: CellViewRef,
    scope: CheckScope,
    result: DrcResult,
    input_digest: ContentDigest,
    stamp: DigestStamp,
    records: Vec<DiagnosticRecord>,
    coverage: RuleCoverage,
}

#[derive(Debug, Clone)]
pub struct CellViewCheckReceipt {
    pub(crate) project_id: ProjectId,
    pub(crate) subject: CellViewRef,
    pub(crate) input_digest: ContentDigest,
    pub result: DrcResult,
    /// The open pins and taps a live pass found that no check or run has asked about:
    /// they are marked on the sheet and are no findings yet.
    unwired: Vec<DrcViolation>,
    /// How much of the design the check stated.
    pub(crate) scope: CheckScope,
    /// Where it stands in the order the checks were published in, which is
    /// the order a waiver edit states them again in: a later check took over
    /// the findings it shares with an earlier one, and still does after.
    sequence: u64,
}

/// How much of the design one check states, which is what it takes over from
/// the checks published before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckScope {
    /// The subject's own findings: Check Cellview, and Check and Save.
    Cellview,
    /// The subject and every cellview its walk reaches.
    Hierarchy,
    /// The configured design, walked from the simulation root, and every
    /// schematic of the project's own libraries the walk never reaches:
    /// Check Design.
    Design,
    /// The live rules, on the drawing an author is editing.
    Live,
}

impl CheckScope {
    const fn reach(self) -> CheckReach {
        match self {
            Self::Cellview | Self::Live => CheckReach::Cellview,
            Self::Hierarchy | Self::Design => CheckReach::Hierarchy,
        }
    }
}

/// What one design-rule pass states: for each cellview, the rules whose
/// findings about objects drawn in it the pass decides, and every finding it
/// states.
///
/// A pass published with its coverage takes over every finding an earlier
/// pass states under it, so a finding is listed once, by the newest check
/// that looked at it. That is how Check Cellview, Check Design and the
/// checks beside them compose: a check of `amp` after a check of the whole
/// design states `amp`'s findings itself, and the design check's statements
/// of them at `X1` and `X2` leave the list; a check of the design after that
/// takes them back.
///
/// A pass takes over only what it computed. Where it decides a rule for a
/// cellview, a finding of that rule it does not state is one it looked for
/// and did not find. Where it does not — the rules only the walk from the
/// configured root computes, for every pass narrower than that walk — it
/// takes over the findings it states again and leaves every other standing,
/// because it never looked for them.
#[derive(Debug, Clone, Default)]
pub(in crate::workbench) struct RuleCoverage {
    cellviews: BTreeMap<CanonicalCellViewOwnerKey, RuleScope>,
    /// Each finding the pass states, by rule, the cellview its object is
    /// drawn in, and the object as a waiver names it.
    stated: std::collections::BTreeSet<(String, CanonicalCellViewOwnerKey, String)>,
}

/// Which rules a pass decides about one cellview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleScope {
    /// Every rule a check of the cellview's contents decides: all but
    /// whether the cellview is used, which only a check of the whole design
    /// can say, and the rules only the walk from the configured root
    /// computes.
    Contents,
    /// Every rule.
    Every,
    /// Only whether the cellview is used.
    Use,
    /// The rules checked while the cellview is drawn, less those only the
    /// walk from the configured root computes.
    Live,
}

impl RuleScope {
    fn covers(self, code: &str) -> bool {
        let unused = DrcViolationType::UnusedCellView.rule_code();
        let is = |rules: &[DrcViolationType]| rules.iter().any(|rule| rule.rule_code() == code);
        let walked = is(&rspice_design::drc::HIERARCHY_RULES);
        match self {
            Self::Every => true,
            Self::Contents => code != unused && !walked,
            Self::Use => code == unused,
            Self::Live => is(&rspice_design::drc::LIVE_RULES) && !walked,
        }
    }
}

impl RuleCoverage {
    fn state(&mut self, cell_view: &CellViewRef, scope: RuleScope) {
        self.cellviews.insert(owner_key(cell_view), scope);
    }

    /// Record every finding `result`, a pass of `subject`, states.
    fn restate(&mut self, subject: &CellViewRef, result: &DrcResult) {
        self.stated
            .extend(result.violations().iter().map(|violation| {
                let (drawn_in, object) = rspice_design::drc::waiver_site(&violation.location);
                (
                    violation.violation_type.rule_code().to_owned(),
                    owner_key(drawn_in.unwrap_or(subject)),
                    object,
                )
            }));
    }

    /// Whether this pass states the finding of rule `code` about `object`,
    /// drawn in `drawn_in`.
    fn takes_over(&self, code: &str, drawn_in: &CanonicalCellViewOwnerKey, object: &str) -> bool {
        self.cellviews
            .get(drawn_in)
            .is_some_and(|scope| scope.covers(code))
            || self
                .stated
                .contains(&(code.to_owned(), drawn_in.clone(), object.to_owned()))
    }

    /// Whether this pass states the finding `record` holds.
    pub(in crate::workbench) fn covers(&self, record: &DiagnosticRecord) -> bool {
        let Some(drawn_in) = record.drawn_in.as_ref() else {
            return false;
        };
        match record.drawn_object.as_deref() {
            Some(object) => self.takes_over(&record.canonical.code, drawn_in, object),
            None => self
                .cellviews
                .get(drawn_in)
                .is_some_and(|scope| scope.covers(&record.canonical.code)),
        }
    }
}

#[derive(Debug)]
pub enum DesignCheckStatus<'a> {
    NotRun,
    Current(&'a CellViewCheckReceipt),
    Stale(&'a CellViewCheckReceipt),
    Unavailable {
        last: Option<&'a CellViewCheckReceipt>,
        reason: String,
    },
}

impl DesignCheckStatus<'_> {
    pub fn current_receipt(&self) -> Option<&CellViewCheckReceipt> {
        match self {
            Self::Current(receipt) => Some(receipt),
            Self::NotRun | Self::Stale(_) | Self::Unavailable { .. } => None,
        }
    }

    pub fn last_receipt(&self) -> Option<&CellViewCheckReceipt> {
        match self {
            Self::Current(receipt) | Self::Stale(receipt) => Some(receipt),
            Self::Unavailable { last, .. } => *last,
            Self::NotRun => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DesignCheckRuntime {
    receipts: BTreeMap<CanonicalCellViewOwnerKey, CellViewCheckReceipt>,
    /// The live checks' passes, by the cellview each was of.
    pub live: BTreeMap<CanonicalCellViewOwnerKey, CellViewCheckReceipt>,
    /// Where the drawing in front of the reader stands against its live
    /// check.
    drawing: live::DrawingState,
    /// The sequence the next receipt is stored under.
    pub published: u64,
    /// DRC results (cached from last run; surfaced by the schematic view)
    pub drc_results: Option<rspice_design::drc::DrcResult>,
    /// `topology_version` when the last check ran — the ERC pill reads
    /// "stale" once the design changes underneath them.
    pub drc_checked_version: u64,
    /// A stamp no other `drc_results` has had, given whenever they are
    /// written: what the canvas holds of them goes by it.
    pub drc_stamp: u64,
    /// Where each of `drc_results`' findings sat while they were current, in
    /// their order ([`site_fingerprint`]): once the drawing changes, the
    /// canvas keeps the markers of the findings whose sites the edit left
    /// alone.
    ///
    /// [`site_fingerprint`]: rspice_schematic_editor::view::violations::DrawnObjects::site_fingerprint
    pub drc_sites: Vec<u64>,
    /// The pins and bus taps of the active drawing nothing is wired to yet,
    /// which are no findings until a check or a run asks for them, and where
    /// each sat.
    pub unwired: Vec<DrcViolation>,
    pub unwired_sites: Vec<u64>,
    /// The same for the active drawing's cellview check, taken while it was
    /// current, under the receipt's sequence: what keeps its untouched
    /// findings on the canvas beside a live pass once the drawing changes.
    check_sites: Option<(u64, Vec<u64>)>,
}

impl DesignCheckRuntime {
    /// The last check of `subject`, whether or not it still describes it.
    pub fn receipt(&self, subject: &CellViewRef) -> Option<&CellViewCheckReceipt> {
        self.receipts.get(&owner_key(subject))
    }

    fn insert(&mut self, mut receipt: CellViewCheckReceipt) {
        receipt.sequence = self.published;
        self.published = self.published.wrapping_add(1);
        self.receipts.insert(owner_key(&receipt.subject), receipt);
    }

    fn insert_live(&mut self, mut receipt: CellViewCheckReceipt) {
        receipt.sequence = self.published;
        self.published = self.published.wrapping_add(1);
        self.live.insert(owner_key(&receipt.subject), receipt);
    }

    pub(crate) fn clear(&mut self) {
        self.receipts.clear();
        self.live.clear();
        self.drawing = live::DrawingState::default();
    }

    fn clear_subject(&mut self, subject: &CellViewRef) {
        self.receipts.remove(&owner_key(subject));
        self.live.remove(&owner_key(subject));
    }
}

impl Model {
    /// Record how a finished design check came out, as one line naming
    /// `check` and counting its findings as the status bar and the Problems
    /// page count them: Warning when it found errors, Info when it is clean.
    /// Every check the reader can run, by hand or on save, states its outcome
    /// by this one rule. Gives the line.
    pub fn record_check_outcome(&mut self, check: &str, result: &DrcResult) -> String {
        use crate::diagnostics::{LogSeverity, LogSource};

        let summary = result.summary();
        let line = format!(
            "{check}: {}.",
            rspice_ui_kit::accessibility::finding_counts_and_info(
                summary.critical + summary.errors,
                summary.warnings,
                summary.info,
            )
        );
        let severity = if result.passed() {
            LogSeverity::Info
        } else {
            LogSeverity::Warning
        };
        self.record(severity, LogSource::Studio, line.clone());
        line
    }

    /// The findings of the check of `subject` that reached as far as
    /// `scope`, while they still describe the design.
    pub fn current_design_check(
        &self,
        subject: &CellViewRef,
        scope: CheckScope,
        facts: SlotFacts,
    ) -> Option<&DrcResult> {
        match self.design_check_status(subject, facts) {
            DesignCheckStatus::Current(receipt) if receipt.scope == scope => Some(&receipt.result),
            DesignCheckStatus::Current(_)
            | DesignCheckStatus::NotRun
            | DesignCheckStatus::Stale(_)
            | DesignCheckStatus::Unavailable { .. } => None,
        }
    }

    /// The open cellview and every cellview its walk reaches, as
    /// [`Self::run_synced_design_check`] checks them.
    pub fn run_active_design_checks(
        &mut self,
        facts: SlotFacts,
    ) -> (Result<DrcResult, String>, Option<String>) {
        let subject = self.workspace.content.active_schematic_reference();
        self.run_synced_design_check(subject, CheckScope::Hierarchy, facts)
    }

    /// [`Self::run_design_check`], once the open drawing is synced into the
    /// workspace where restoring its annotation failed, so the check reads
    /// what the reader sees. Returns what the sync had to say on the status
    /// bar beside the check's outcome.
    pub fn run_synced_design_check(
        &mut self,
        subject: CellViewRef,
        scope: CheckScope,
        facts: SlotFacts,
    ) -> (Result<DrcResult, String>, Option<String>) {
        // A run reads a linked model file as it is on disk, so it is judged
        // as it is there now.
        self.look_at_model_files();
        (self.run_design_check(subject, scope, facts), None)
    }

    /// Check `subject` as far as `scope` reaches, unless a check of it that
    /// reached exactly as far still describes the design, with what the
    /// drawing sync had to say.
    ///
    /// For a workflow that decides from the checks rather than being one:
    /// Check and Save and the run's preflight read the receipt this leaves
    /// current, and the page lists what that check published, so none of
    /// them can say something else about the same design.
    pub fn ensure_design_check(
        &mut self,
        subject: CellViewRef,
        scope: CheckScope,
        facts: SlotFacts,
    ) -> (Result<(), String>, Option<String>) {
        if self.current_design_check(&subject, scope, facts).is_some() {
            return (Ok(()), None);
        }
        let (outcome, prompt) = self.run_synced_design_check(subject, scope, facts);
        (outcome.map(|_| ()), prompt)
    }

    /// Check `subject` as far as `scope` reaches, and publish what it found.
    ///
    /// The model's part of a check: the drawing's annotation is brought into
    /// the workspace first, by [`Self::run_synced_design_check`], where
    /// restoring it failed.
    pub fn run_design_check(
        &mut self,
        subject: CellViewRef,
        scope: CheckScope,
        facts: SlotFacts,
    ) -> Result<DrcResult, String> {
        let checked = self.work_out_design_check(subject, scope, facts)?;
        self.publish_checked_design(&checked, facts)?;
        Ok(checked.result)
    }

    /// Check `subject` as far as `scope` reaches, as [`Self::run_design_check`]
    /// does, and work out what publishing the check stores without storing
    /// it. A check worked out on a copy of the model, off the frame, is
    /// published into the model by [`Self::publish_worked_out_design_check`].
    ///
    /// On a run's worker, a Stop is heard between the steps of the check and
    /// of what publishing it stores, and ends it with an error.
    pub fn work_out_design_check(
        &self,
        subject: CellViewRef,
        scope: CheckScope,
        facts: SlotFacts,
    ) -> Result<WorkedOutDesignCheck, String> {
        let config = self.design_check_config(&subject);
        // Checks run over the design as configured, not over the editor
        // buffer. That is what makes two sheets with coincident authored
        // coordinates two nets: the projection namespaces the pages apart
        // before anything electrical is read off them.
        let projection = self.checked_projection(&subject)?;
        if_stopped()?;
        let checked = projected_buffer(&projection, &subject)?;
        let hierarchy = rspice_design::hierarchy::HierarchySource::from_design_projection(
            self.library_manager.catalog(),
            &projection,
        );
        let mut result = rspice_design::drc::run_check_of_cellview(
            checked,
            &subject,
            &hierarchy,
            config.clone(),
            scope.reach(),
        );
        if_stopped()?;
        if scope == CheckScope::Design {
            let mut reads = rspice_design::drc::check_reads(checked, &subject, &hierarchy);
            // A drawing another test simulates, or one its design places, is
            // used too.
            for simulated in self.simulated_cells() {
                if owner_key(&simulated) != owner_key(&subject) {
                    reads
                        .reached
                        .extend(reached_cellviews(self, &simulated).unwrap_or_default());
                }
            }
            rspice_design::drc::append_unused_cellviews(
                &mut result,
                &subject,
                project_schematics(self),
                &reads,
                &config,
            );
        }
        self.work_out_publication(subject, config, result, scope, facts)
    }

    /// The design `subject` is checked in, resolved: the one a test
    /// simulates it in, so a check of a test's drawing reads what its run
    /// reads, else the project's.
    fn checked_projection(
        &self,
        subject: &CellViewRef,
    ) -> Result<crate::state::workspace::ConfigurationExecutionProjection, String> {
        let active = &self.workspace.content.active_view;
        match self.checked_design(subject) {
            Some(design) => self.workspace.plan_execution_projection(
                design,
                &self.library_manager,
                active,
                &self.schematic,
            ),
            None => {
                self.workspace
                    .design_projection(&self.library_manager, active, &self.schematic)
            }
        }
        .map_err(|error| error.to_string())
    }

    pub fn publish_active_design_check_result(
        &mut self,
        result: DrcResult,
        facts: SlotFacts,
    ) -> Result<(), String> {
        if !matches!(
            self.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        ) {
            return Err(
                "schematic design-check results can only be published from a schematic or testbench"
                    .to_owned(),
            );
        }
        let subject = self.workspace.content.active_schematic_reference();
        let config = self.design_check_config(&subject);
        self.publish_design_check_result(subject, config, result, CheckScope::Hierarchy, facts)
    }

    /// The configuration the design rules are checked under for the root the
    /// active plan runs — the profile the Check command uses for that cell
    /// view, so a pass run by either is the same evidence, and the one the
    /// run gate judges the root under.
    pub fn configured_root_design_check_config(&self) -> DrcConfig {
        self.design_check_config(&self.plan_root_reference())
    }

    /// Publish `result` as Check Design's findings about the configured
    /// simulation root, for a test that needs findings no drawing produces.
    #[cfg(any(test, feature = "test-support"))]
    pub fn publish_configured_root_design_check_result(
        &mut self,
        result: DrcResult,
        facts: SlotFacts,
    ) -> Result<(), String> {
        let subject = self.plan_root_reference();
        let config = self.design_check_config(&subject);
        self.publish_design_check_result(subject, config, result, CheckScope::Design, facts)
    }

    fn publish_design_check_result(
        &mut self,
        subject: CellViewRef,
        config: DrcConfig,
        result: DrcResult,
        scope: CheckScope,
        facts: SlotFacts,
    ) -> Result<(), String> {
        let checked = self.work_out_publication(subject, config, result, scope, facts)?;
        self.publish_checked_design(&checked, facts)
    }

    /// What publishing `result` as the check of `subject` stores, worked out
    /// without storing it.
    fn work_out_publication(
        &self,
        subject: CellViewRef,
        config: DrcConfig,
        mut result: DrcResult,
        scope: CheckScope,
        facts: SlotFacts,
    ) -> Result<WorkedOutDesignCheck, String> {
        if !result.completed {
            return Err(
                "an incomplete design-check result cannot replace the current results".to_owned(),
            );
        }
        // The waivers as the documents store them now, whoever produced the
        // pass: a check states them itself, and a pass handed in from
        // elsewhere, or re-stated after a waiver changed, is held to the same
        // ones. Applying them again to a pass that already states them
        // changes nothing.
        config.waivers.apply(&mut result);
        let inputs = DiagnosticInputs::DesignCheck {
            subject: subject.clone(),
        };
        let input_digest = self.diagnostic_live_digest(&inputs, facts)?;
        let stamp = self.diagnostic_digest_stamp(&inputs, facts);
        if_stopped()?;
        // Canonical records are derived before anything is stored, because
        // one of them needs to ask the drawing where its object is and both
        // insertions take the state mutably.
        let records = design_rule_records(self, &subject, &result, StoredWaivers::Stated);
        if_stopped()?;
        let coverage = check_coverage(self, &subject, scope, &result)?;
        if_stopped()?;
        Ok(WorkedOutDesignCheck {
            subject,
            scope,
            result,
            input_digest,
            stamp,
            records,
            coverage,
        })
    }

    /// Publish a check [`Self::work_out_design_check`] worked out, on this
    /// model or on a copy of it. Returns whether it was published: one whose
    /// design is no longer this model's is not, since what it found describes
    /// a design the model no longer holds.
    pub fn publish_worked_out_design_check(
        &mut self,
        checked: &WorkedOutDesignCheck,
        facts: SlotFacts,
    ) -> Result<bool, String> {
        let inputs = DiagnosticInputs::DesignCheck {
            subject: checked.subject.clone(),
        };
        if !self.adopt_diagnostic_digest(&inputs, facts, &checked.stamp, checked.input_digest) {
            return Ok(false);
        }
        self.publish_checked_design(checked, facts)?;
        Ok(true)
    }

    fn publish_checked_design(
        &mut self,
        checked: &WorkedOutDesignCheck,
        facts: SlotFacts,
    ) -> Result<(), String> {
        let is_active_subject = owner_key(&checked.subject)
            == owner_key(&self.workspace.content.active_schematic_reference());
        // Published before the receipt is stored, because the store can
        // refuse a batch and the receipt cannot: a receipt stored first would
        // put findings on the canvas and the check pill that the Problems
        // page, refusing them, does not list.
        self.publish_superseding(
            DiagnosticInputs::DesignCheck {
                subject: checked.subject.clone(),
            },
            checked.records.clone(),
            &checked.coverage,
            facts,
        )?;
        self.design_checks.insert(CellViewCheckReceipt {
            project_id: self.workspace.content.project.id(),
            subject: checked.subject.clone(),
            input_digest: checked.input_digest,
            result: checked.result.clone(),
            unwired: Vec::new(),
            scope: checked.scope,
            sequence: 0,
        });
        if is_active_subject {
            self.refresh_active_design_check_projection(facts);
        }
        Ok(())
    }

    /// What the rule findings of the check of `subject` are called, in the
    /// order the check reported them: [`DrcResult::violations`]' own, so a
    /// surface holding the result names the finding at an ordinal.
    ///
    /// Minted from the receipt the way its records were, rather than read
    /// off the subject's batch, because a later check may have taken a
    /// finding over: the identity is structural, so it is the record's
    /// wherever the store now holds it, and the batch no longer lines up with
    /// the result.
    ///
    /// Empty where no check of `subject` is on record. A symbol view's
    /// findings are never among them: they are the pin checks', owned by
    /// [`DiagnosticInputs::SymbolPins`] and named there.
    ///
    /// The canvas names its markers by [`Self::canvas_finding_identities`],
    /// since they may be two passes' findings; this names one pass's.
    #[cfg(any(test, feature = "test-support"))]
    pub fn design_rule_finding_identities(&self, subject: &CellViewRef) -> Vec<uuid::Uuid> {
        let Some(receipt) = self.design_checks.receipt(subject) else {
            return Vec::new();
        };
        let mut identities = vec![uuid::Uuid::nil(); receipt.result.total_count()];
        let rows = receipt.result.rows();
        for (row, identity) in rows
            .iter()
            .zip(finding_identities(&receipt.subject, &receipt.result))
        {
            for place in &row.of {
                identities[*place] = identity;
            }
        }
        identities
    }

    /// What the findings the canvas marks are called, in the order their
    /// [rows](DrcResult::rows) stand. They may be two passes' findings
    /// composed, so they are named from that set rather than from either
    /// pass's receipt.
    pub fn canvas_finding_identities(&self) -> Vec<uuid::Uuid> {
        let Some(result) = &self.design_checks.drc_results else {
            return Vec::new();
        };
        finding_identities(&self.workspace.content.active_schematic_reference(), result)
    }

    /// The other objects the current finding involves that `cell_view` draws,
    /// and how bad the finding is: what the canvas marks beside the finding's
    /// own badge.
    ///
    /// Read through the store's memo of the current finding's places, so a
    /// frame costs that finding's objects and no walk over the others. A
    /// finding whose batch no longer describes the design marks nothing, as
    /// its row offers no jump.
    pub fn current_finding_related_marks(
        &self,
        cell_view: &CellViewRef,
        facts: SlotFacts,
    ) -> Option<(rspice_design::drc::DrcSeverity, Vec<DrcLocation>)> {
        use super::diagnostic_store::DiagnosticLevel;
        use rspice_design::drc::DrcSeverity;

        let current = self.diagnostics.current_places()?;
        let key = cell_view.key();
        let drawn: Vec<DrcLocation> = current
            .places
            .iter()
            .filter(|place| place.cell_view.key().eq_ignore_ascii_case(&key))
            .map(|place| place.location.clone())
            .collect();
        if drawn.is_empty() {
            return None;
        }
        let batch = self.diagnostics.batch_of(&current)?;
        if !self.diagnostic_batch_standing(batch, facts).is_current() {
            return None;
        }
        let severity = match current.level {
            DiagnosticLevel::Critical => DrcSeverity::Critical,
            DiagnosticLevel::Error => DrcSeverity::Error,
            DiagnosticLevel::Warning => DrcSeverity::Warning,
            DiagnosticLevel::Info | DiagnosticLevel::Hint => DrcSeverity::Info,
        };
        Some((severity, drawn))
    }

    /// The worst rule finding published for `subject`, first among equals in
    /// the order the checks reported them — where a worst-first tour starts.
    pub fn worst_design_rule_finding(&self, subject: &CellViewRef) -> Option<uuid::Uuid> {
        let published = DiagnosticInputs::DesignCheck {
            subject: subject.clone(),
        };
        self.diagnostics
            .batch(&published)?
            .records
            .iter()
            .fold(
                None,
                |worst: Option<&DiagnosticRecord>, record| match worst {
                    Some(worst) if worst.level >= record.level => Some(worst),
                    _ => Some(record),
                },
            )
            .map(|record| record.canonical.diagnostic_id)
    }

    pub fn design_check_status(
        &self,
        subject: &CellViewRef,
        facts: SlotFacts,
    ) -> DesignCheckStatus<'_> {
        let last = self.design_checks.receipt(subject);
        let Some(receipt) = last else {
            return DesignCheckStatus::NotRun;
        };
        if receipt.project_id != self.workspace.content.project.id() {
            return DesignCheckStatus::Stale(receipt);
        }
        // Through the store's memo, so the canvas and the status bar asking
        // every frame cost nothing while the design stands still.
        let published = DiagnosticInputs::DesignCheck {
            subject: subject.clone(),
        };
        match self.diagnostic_live_digest(&published, facts) {
            Ok(digest) if digest == receipt.input_digest => DesignCheckStatus::Current(receipt),
            Ok(_) => DesignCheckStatus::Stale(receipt),
            Err(reason) => DesignCheckStatus::Unavailable {
                last: Some(receipt),
                reason,
            },
        }
    }

    pub fn active_design_check_status(&self, facts: SlotFacts) -> DesignCheckStatus<'_> {
        if !matches!(
            self.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        ) {
            return DesignCheckStatus::NotRun;
        }
        self.design_check_status(&self.workspace.content.active_schematic_reference(), facts)
    }

    /// Where Check Design's evidence about the design the active plan runs
    /// stands: the receipt is filed under the cell it walked from.
    pub fn plan_root_design_check_status(&self, facts: SlotFacts) -> DesignCheckStatus<'_> {
        self.design_check_status(&self.plan_root_reference(), facts)
    }

    pub fn clear_active_design_check(&mut self, facts: SlotFacts) {
        if !matches!(
            self.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        ) {
            self.refresh_active_design_check_projection(facts);
            return;
        }
        let subject = self.workspace.content.active_schematic_reference();
        self.design_checks.clear_subject(&subject);
        self.withdraw_diagnostics(&DiagnosticInputs::LiveCheck {
            subject: subject.clone(),
        });
        self.withdraw_diagnostics(&DiagnosticInputs::DesignCheck { subject });
        // What the cleared passes had taken over from the checks still
        // standing is theirs again.
        self.restate_design_checks(facts);
    }

    /// State every current design-rule pass again, in the order the passes
    /// were published: after a waiver is recorded or removed, after an undo
    /// or redo that may have done either, and after a pass is withdrawn.
    ///
    /// Against the waivers as they now stand, each finding says whether it
    /// counts. And each pass takes over again what it took over when it was
    /// published, from the passes still standing: a withdrawn pass — a live
    /// pass when live checking is turned off, a cellview's checks when they
    /// are cleared — had taken findings over from older passes that still
    /// describe the design, and those findings are listed again rather than
    /// leaving the list while the run gate still counts them.
    ///
    /// Only a current pass is re-stated. Its findings still describe the
    /// design, and a waiver changes whether each counts, not what was found,
    /// so the pass keeps its digest and stays current. A stale pass is left
    /// as it is: re-stating it would publish findings about a design that has
    /// moved under the digest of the one in front of the reader.
    pub fn restate_design_checks(&mut self, facts: SlotFacts) {
        // In the order they were published, so each still takes over from the
        // checks before it what it took over then.
        let mut subjects = self
            .design_checks
            .receipts
            .values()
            .map(|receipt| (receipt.sequence, false, receipt.subject.clone()))
            .chain(
                self.design_checks
                    .live
                    .values()
                    .map(|receipt| (receipt.sequence, true, receipt.subject.clone())),
            )
            .collect::<Vec<_>>();
        subjects.sort_by_key(|(sequence, _, _)| *sequence);
        for (_, live, subject) in subjects {
            if live {
                self.restate_live_check(subject, facts);
                continue;
            }
            let DesignCheckStatus::Current(receipt) = self.design_check_status(&subject, facts)
            else {
                continue;
            };
            let result = receipt.result.clone();
            let scope = receipt.scope;
            let config = self.design_check_config(&subject);
            if let Err(error) =
                self.publish_design_check_result(subject, config, result, scope, facts)
            {
                self.record(
                    crate::diagnostics::LogSeverity::Warning,
                    crate::diagnostics::LogSource::Studio,
                    format!("Findings could not be stated again: {error}"),
                );
            }
        }
    }

    pub fn clear_all_design_checks(&mut self) {
        let published: Vec<DiagnosticInputs> =
            self.design_checks
                .receipts
                .values()
                .map(|receipt| DiagnosticInputs::DesignCheck {
                    subject: receipt.subject.clone(),
                })
                .chain(self.design_checks.live.values().map(|receipt| {
                    DiagnosticInputs::LiveCheck {
                        subject: receipt.subject.clone(),
                    }
                }))
                .collect();
        self.design_checks.clear();
        for inputs in &published {
            self.withdraw_diagnostics(inputs);
        }
    }

    /// Forget the checks of every view the catalog no longer holds, with the
    /// findings they published: there is no drawing left to mend.
    pub(in crate::workbench::app_state) fn forget_checks_of_removed_views(&mut self) {
        let mut removed: Vec<CellViewRef> = self
            .design_checks
            .receipts
            .values()
            .chain(self.design_checks.live.values())
            .map(|receipt| receipt.subject.clone())
            .filter(|subject| self.cell_view_type(subject).is_none())
            .collect();
        removed.dedup();
        for subject in removed {
            self.design_checks.clear_subject(&subject);
            self.withdraw_diagnostics(&DiagnosticInputs::LiveCheck {
                subject: subject.clone(),
            });
            self.withdraw_diagnostics(&DiagnosticInputs::DesignCheck { subject });
        }
    }

    /// Keep the legacy interactive DRC projection scoped to the exact active
    /// schematic. Remaining canvas/status consumers can therefore never show
    /// a different cell/view's findings while they are migrated to receipts.
    pub fn refresh_active_design_check_projection(&mut self, facts: SlotFacts) {
        self.design_checks.drc_stamp = rspice_vocabulary::stamped::issue();
        if !matches!(
            self.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        ) {
            self.design_checks.drc_checked_version = 0;
            self.design_checks.drc_results = None;
            self.design_checks.drc_sites.clear();
            self.design_checks.unwired.clear();
            self.design_checks.unwired_sites.clear();
            return;
        }
        let subject = self.workspace.content.active_schematic_reference();
        let document = self.schematic.document();
        let sheets = self.active_sheet_catalog();
        let sites = |violations: &[DrcViolation]| -> Vec<u64> {
            if violations.is_empty() {
                return Vec::new();
            }
            let drawn = DrawnObjects::new(document, sheets);
            violations
                .iter()
                .map(|violation| drawn.site_fingerprint(&violation.location))
                .collect()
        };
        let status = self.design_check_status(&subject, facts);
        let checked = status.current_receipt().map(|check| check.sequence);
        let check_sites = match status {
            DesignCheckStatus::Current(receipt)
                if self
                    .design_checks
                    .check_sites
                    .as_ref()
                    .map(|(sequence, _)| *sequence)
                    != Some(receipt.sequence) =>
            {
                Some((receipt.sequence, sites(receipt.result.violations())))
            }
            _ => None,
        };
        // A check whose sites are taken here is current, and one that is not
        // current is judged by the sites it already has.
        let current = self.current_drawing_findings(&subject, facts);
        let current_sites = (current.as_ref()).map_or_else(Vec::new, |now| sites(now.violations()));
        // A check made since the live pass states every open pin itself.
        let unwired = (self.current_live_receipt(&subject, facts))
            .filter(|live| checked.is_none_or(|check| check < live.sequence))
            .map_or_else(Vec::new, |live| live.unwired.clone());
        let unwired_sites = sites(&unwired);
        let topology = self.schematic.topology_version();
        let checks = &mut self.design_checks;
        if check_sites.is_some() {
            checks.check_sites = check_sites;
        }
        checks.drc_checked_version = current.as_ref().map_or(0, |_| topology);
        checks.drc_sites = current_sites;
        checks.drc_results = current;
        checks.unwired = unwired;
        checks.unwired_sites = unwired_sites;
    }

    /// The findings that stand in `subject`'s drawing: those of every pass of
    /// it that still describes it, the newer pass stating whatever both
    /// cover — the set the page lists as current for the drawing.
    ///
    /// A finding fixed while drawing therefore leaves the canvas with its
    /// row, and one a live pass restated is marked once, where the live pass
    /// found it. A check the drawing has moved away from keeps only the
    /// findings whose sites the edits left alone, until the next check.
    fn current_drawing_findings(
        &self,
        subject: &CellViewRef,
        facts: SlotFacts,
    ) -> Option<DrcResult> {
        let explicit = match self.design_check_status(subject, facts) {
            DesignCheckStatus::Current(receipt) => Some((
                receipt.sequence,
                std::borrow::Cow::Borrowed(&receipt.result),
            )),
            DesignCheckStatus::Stale(receipt) => self
                .untouched_findings(receipt)
                .map(|kept| (receipt.sequence, std::borrow::Cow::Owned(kept))),
            DesignCheckStatus::NotRun | DesignCheckStatus::Unavailable { .. } => None,
        };
        let live = self.current_live_receipt(subject, facts);
        let ((_, explicit), live) = match (explicit, live) {
            (None, None) => return None,
            (Some((_, only)), None) => return Some(only.into_owned()),
            (None, Some(only)) => return Some(only.result.clone()),
            // A check of the cellview states every rule a live pass does.
            (Some((sequence, explicit)), Some(live)) if sequence > live.sequence => {
                return Some(explicit.into_owned());
            }
            (Some(explicit), Some(live)) => (explicit, live),
        };
        // Taken over as the Problems page takes it over: by the rule the live
        // pass decides here, or by the live pass stating the finding again.
        let mut coverage = RuleCoverage::default();
        coverage.state(subject, RuleScope::Live);
        coverage.restate(subject, &live.result);
        let mut composed = DrcResult::new();
        for violation in explicit.violations() {
            let (drawn_in, object) = rspice_design::drc::waiver_site(&violation.location);
            let taken_over = coverage.takes_over(
                violation.violation_type.rule_code(),
                &owner_key(drawn_in.unwrap_or(subject)),
                &object,
            );
            if !taken_over {
                composed.add_violation(violation.clone());
            }
        }
        for violation in live.result.violations() {
            composed.add_violation(violation.clone());
        }
        composed.completed = true;
        composed.duration_ms = live.result.duration_ms;
        Some(composed)
    }

    /// The findings of the active drawing's stale cellview check whose sites
    /// the edits since left alone, as they were while it was current; `None`
    /// when no finding is left or the check was never seen current here.
    fn untouched_findings(&self, receipt: &CellViewCheckReceipt) -> Option<DrcResult> {
        let (sequence, sites) = self.design_checks.check_sites.as_ref()?;
        if *sequence != receipt.sequence {
            return None;
        }
        let drawn = DrawnObjects::new(self.schematic.document(), self.active_sheet_catalog());
        let mut kept = DrcResult::new();
        for (violation, site) in receipt.result.violations().iter().zip(sites) {
            if drawn.site_fingerprint(&violation.location) == *site {
                kept.add_violation(violation.clone());
            }
        }
        kept.completed = true;
        (!kept.violations().is_empty()).then_some(kept)
    }
}

/// One canonical record per rule finding.
///
/// Each route is resolved in the drawing the object is drawn in — the live
/// editor when that is the view in front of the reader, the workspace's copy
/// of it otherwise — and names that view and the sheet the object is on, so
/// following it opens the view and brings the sheet forward before it selects
/// anything. A finding about a view that is not open used to be published with
/// no route at all, and one resolved against whichever view was open would
/// have pointed into the wrong coordinate space. Every other object a finding
/// involves is published beside it, routed the same way.
fn design_rule_records(
    model: &Model,
    subject: &CellViewRef,
    result: &DrcResult,
    stored_waivers: StoredWaivers,
) -> Vec<DiagnosticRecord> {
    let project = model.workspace.content.project.id();
    let revision = model.workspace.content.project.revision().get();
    let document_id = subject.key();
    let rows = result.rows();
    let keys = row_keys(subject, &rows);
    let canonicals = mint_canonical(&keys, revision, &format!("design-check:{document_id}"));
    let route_to = |location: &DrcLocation| {
        let (cell_view, location) = drawn_place(subject, location);
        model_location_anchor(model, cell_view, location).map(DiagnosticRoute::Anchor)
    };
    let mut records = rows
        .iter()
        .zip(keys)
        .zip(canonicals)
        .map(|((row, key), mut canonical)| {
            let violation = &row.finding;
            let route = route_to(&violation.location);
            let related_places = violation
                .related
                .iter()
                .map(|related| {
                    let (cell_view, location) = drawn_place(subject, &related.location);
                    RelatedPlace {
                        label: format!(
                            "{} \u{00b7} {}",
                            violation.related_name(related),
                            related.relation.describe()
                        ),
                        cell_view: cell_view.clone(),
                        location: location.clone(),
                        route: route_to(&related.location),
                    }
                })
                .collect::<Vec<_>>();
            canonical.suppression = violation.waiver.as_ref().map(waivers::suppression_of);
            let (drawn_in, object) = rspice_design::drc::waiver_site(&violation.location);
            let drawn_in = drawn_in.unwrap_or(subject);
            // A finding is listed under the cellview it is in, which need not
            // be the one whose check found it.
            let cell_view = match drawn_place(subject, &violation.location) {
                (_, DrcLocation::CellView { reference }) => reference.clone(),
                (place, _) => place.clone(),
            };
            let record = DiagnosticRecord::new(
                canonical,
                violation.severity.into(),
                DiagnosticSubject::new(project, violation.subject()).in_cell_view(cell_view),
                violation.message.clone(),
            )
            .keyed(key)
            .drawn_in(drawn_in)
            .drawn_object(object)
            .with_details(violation.suggested_fix())
            .with_waiver_action(waivers::row_waiver_action(subject, row, result));
            // Several open pins of a part are one row that names them, and a
            // line for each under it would say them again.
            let beside = |record: DiagnosticRecord, places| {
                if row.of.len() > 1 {
                    record.with_marked_places(places)
                } else {
                    record.with_related_places(places)
                }
            };
            // A kind of part that needs a model is one finding however many
            // parts it counts: its verbs reach them, and the canvas marks
            // every one without a line for each under the finding. A pin left
            // open offers to mark it so in its row's menu, and a label named
            // like a supply to be connected to it.
            let mut fixes = no_connect_verbs(subject, violation);
            fixes.extend(supply_verb(model, subject, violation));
            match (violation.parts_needing_model(), route) {
                (Some((requirement, parts)), Some(first)) => record
                    .with_verbs(missing_model_verbs(
                        subject,
                        drawn_place(subject, &violation.location).0,
                        requirement,
                        parts,
                        first,
                    ))
                    .with_marked_places(related_places),
                (Some(_), route) => record.with_route(route).with_marked_places(related_places),
                (None, Some(route)) if !fixes.is_empty() => {
                    let follow = FindingVerb {
                        label: "Follow".to_owned(),
                        description: "Follow this finding to where it is".to_owned(),
                        route,
                    };
                    fixes.insert(0, follow);
                    beside(record.with_verbs(fixes), related_places)
                }
                (None, route) => beside(record.with_route(route), related_places),
            }
        })
        .collect::<Vec<_>>();
    // The subject's own waivers that do not do what they say are stated with
    // the pass that found that out.
    if stored_waivers == StoredWaivers::Stated
        && let Some(stored) = model.schematic_waivers(subject)
    {
        records.extend(
            waivers::stored_waiver_records(model, subject, stored, result)
                .into_iter()
                .map(|record| record.drawn_in(subject)),
        );
    }
    records
}

/// What a finding about `parts` parts of `requirement`'s kind that have no
/// model offers in place of Follow: Show first, along `first`, the route to
/// the first of them, and where there are several, Select all, which selects
/// every one on the first one's sheet of `cell_view`, the view it is drawn
/// in.
fn missing_model_verbs(
    subject: &CellViewRef,
    cell_view: &CellViewRef,
    requirement: rspice_design::schematic::component::ModelRequirement,
    parts: usize,
    first: DiagnosticRoute,
) -> Vec<FindingVerb> {
    let mut verbs = vec![FindingVerb {
        label: "Show first".to_owned(),
        description: format!(
            "Select and frame the first {} that has no model",
            requirement.singular()
        ),
        route: first,
    }];
    if parts > 1 {
        verbs.push(FindingVerb {
            label: "Select all".to_owned(),
            description: format!(
                "Select every {} that has no model on the sheet of the first",
                requirement.singular()
            ),
            route: DiagnosticRoute::PartsNeedingModel {
                subject: subject.clone(),
                cell_view: cell_view.clone(),
                requirement,
                choose: false,
            },
        });
    }
    verbs.push(FindingVerb {
        label: "Choose model\u{2026}".to_owned(),
        description: if parts > 1 {
            format!(
                "Choose one model for every {} that has no model on the sheet of the first",
                requirement.singular()
            )
        } else {
            format!("Choose a model for the {}", requirement.singular())
        },
        route: DiagnosticRoute::PartsNeedingModel {
            subject: subject.clone(),
            cell_view: cell_view.clone(),
            requirement,
            choose: true,
        },
    });
    verbs.push(FindingVerb {
        label: "Add model file\u{2026}".to_owned(),
        description: format!(
            "Add the model file that holds a model for the {}",
            if parts > 1 {
                requirement.plural()
            } else {
                requirement.singular()
            }
        ),
        route: DiagnosticRoute::AddModelFile,
    });
    verbs
}

/// Mark no-connect, for a finding about one pin left open: the pin of a
/// placed part that the check says nothing reaches, marked where it is drawn.
fn no_connect_verbs(subject: &CellViewRef, finding: &DrcViolation) -> Vec<FindingVerb> {
    let (cell_view, location) = drawn_place(subject, &finding.location);
    let DrcLocation::Terminal { component_id, .. } = location else {
        return Vec::new();
    };
    let pins = finding.open_pins();
    let verb = |label: String, description: String, pins: &[&str]| FindingVerb {
        label,
        description,
        route: DiagnosticRoute::MarkNoConnect {
            cell_view: cell_view.clone(),
            component_id: *component_id,
            pins: pins.iter().map(|pin| (*pin).to_owned()).collect(),
        },
    };
    if let [_] = pins.as_slice() {
        let name = location.object_name(None);
        let says = format!("Mark pin {name} as meant to stay open");
        return vec![verb("Mark no-connect".to_owned(), says, &pins)];
    }
    if pins.is_empty() {
        return Vec::new();
    }
    let all = format!("Mark all {} pins as meant to stay open", pins.len());
    let mut verbs = vec![verb("Mark all no-connect".to_owned(), all, &pins)];
    if pins.len() <= NO_CONNECT_VERBS {
        verbs.extend(pins.iter().map(|pin| {
            let says = format!("Mark pin {pin} as meant to stay open");
            verb(format!("Mark {pin} no-connect"), says, &[*pin])
        }));
    }
    verbs
}

/// The open pins of a part up to which each has a menu entry of its own. A
/// longer list is worked through on the sheet.
const NO_CONNECT_VERBS: usize = 8;

/// Connect to the supply, for a finding about labels that only share the name
/// of one. A `.global` card that lists the name joins its labels on every
/// drawing of the design, and these would leave the others, so none is
/// offered there.
fn supply_verb(
    model: &Model,
    subject: &CellViewRef,
    violation: &DrcViolation,
) -> Option<FindingVerb> {
    if violation.violation_type != DrcViolationType::SupplyNamedLabel {
        return None;
    }
    let (cell_view, DrcLocation::NetLabel { name }) = drawn_place(subject, &violation.location)
    else {
        return None;
    };
    let mut cards = (model.workspace.content.schematic_buffers.values())
        .flat_map(|drawing| &drawing.document().design_notes)
        .filter(|note| note.kind == DesignNoteKind::SpiceDirective)
        .flat_map(|note| global_card_names(&note.text));
    if cards.any(|shared| shared.eq_ignore_ascii_case(name)) {
        return None;
    }
    Some(FindingVerb {
        label: "Connect to the supply".to_owned(),
        description: format!("Make the {name} label a supply symbol"),
        route: DiagnosticRoute::ConnectToSupply {
            cell_view: cell_view.clone(),
            name: name.clone(),
        },
    })
}

/// The cellview a location in a check of `subject` is drawn in, and where it
/// is there: one stated inside an instance is drawn in that instance's master.
fn drawn_place<'a>(
    subject: &'a CellViewRef,
    location: &'a DrcLocation,
) -> (&'a CellViewRef, &'a DrcLocation) {
    match location {
        DrcLocation::InsideInstance { view, inner, .. } => drawn_place(view, inner),
        _ => (subject, location),
    }
}

/// Whether a pass states the subject's own waivers that cover nothing.
///
/// A live pass checks a few rules, so a waiver of any other rule covers none
/// of its findings without being unmatched: it is left to the checks that
/// state every rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoredWaivers {
    Stated,
    Left,
}

/// What each finding in `result` is about, in its order: the key its
/// record's identity is minted from.
pub fn finding_keys(subject: &CellViewRef, result: &DrcResult) -> Vec<FindingKey> {
    row_keys(subject, &result.rows())
}

fn row_keys(subject: &CellViewRef, rows: &[FindingRow]) -> Vec<FindingKey> {
    let producer: Arc<str> = Arc::from(DESIGN_RULE_PRODUCER);
    let document: Arc<str> = Arc::from(subject.key().as_str());
    rows.iter()
        .map(|row| {
            FindingKey::new(
                Arc::clone(&producer),
                row.finding.violation_type.rule_code(),
                Arc::clone(&document),
                location_key(&row.finding.location),
            )
        })
        .collect()
}

/// What each [row](DrcResult::rows) of `result`, a pass of `subject`, is
/// called, in their order: the identity its record was minted with.
pub fn finding_identities(subject: &CellViewRef, result: &DrcResult) -> Vec<uuid::Uuid> {
    mint_canonical(&finding_keys(subject, result), 0, "")
        .into_iter()
        .map(|canonical| canonical.diagnostic_id)
        .collect()
}

/// The cellview `subject` names, as the configured design projects it.
fn projected_buffer<'p>(
    projection: &'p rspice_design::projection::DesignProjection,
    subject: &CellViewRef,
) -> Result<&'p rspice_design::projection::ProjectedSchematic, String> {
    projection
        .schematic_buffers()
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(&subject.key()))
        .map(|(_, schematic)| schematic)
        .ok_or_else(|| {
            format!(
                "{} is not part of the configured design.",
                subject.display_path()
            )
        })
}

/// Every schematic in the project's own libraries.
///
/// A reference or technology library is attached read-only, which is how the
/// project tells it from its own everywhere else — what a cell may be created
/// in, copied to or edited in — and a cellview in one is never unused: the
/// project borrows what it needs from it and owes nothing for the rest. A
/// testbench is a root of its own, not a cell waiting to be placed.
fn project_schematics(model: &Model) -> Vec<CellViewRef> {
    model
        .library_manager
        .catalog()
        .libraries_by_key()
        .filter(|(_, library)| !library.read_only)
        .flat_map(|(_, library)| {
            library.cells.values().flat_map(move |cell| {
                cell.views
                    .values()
                    .filter(|view| view.view_type == ViewType::Schematic)
                    .map(move |view| CellViewRef::new(&library.name, &cell.name, &view.name))
            })
        })
        .collect()
}

/// What a pass of `scope` over `subject`, which found `result`, states: the
/// rules it decides, read off the same projected design and walk the check
/// took, and every finding it states.
fn check_coverage(
    model: &Model,
    subject: &CellViewRef,
    scope: CheckScope,
    result: &DrcResult,
) -> Result<RuleCoverage, String> {
    let mut coverage = RuleCoverage::default();
    coverage.restate(subject, result);
    match scope {
        CheckScope::Cellview => {
            coverage.state(subject, RuleScope::Contents);
            return Ok(coverage);
        }
        CheckScope::Live => {
            coverage.state(subject, RuleScope::Live);
            return Ok(coverage);
        }
        CheckScope::Hierarchy | CheckScope::Design => {}
    }
    let walked = reached_cellviews(model, subject)?;
    let reached = if scope == CheckScope::Design {
        // Whether a cellview is used is decided for every schematic of the
        // project's own: the ones the walk reached by being reached, and the
        // rest by being reported.
        for candidate in project_schematics(model) {
            coverage.state(&candidate, RuleScope::Use);
        }
        RuleScope::Every
    } else {
        RuleScope::Contents
    };
    coverage.state(subject, reached);
    for cell_view in &walked {
        coverage.state(cell_view, reached);
    }
    Ok(coverage)
}

/// The cellviews a check of `subject` descends into, `subject` among them,
/// read off the same projected design and walk the check takes.
fn reached_cellviews(model: &Model, subject: &CellViewRef) -> Result<Vec<CellViewRef>, String> {
    let projection = model.checked_projection(subject)?;
    let checked = projected_buffer(&projection, subject)?;
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_design_projection(
        model.library_manager.catalog(),
        &projection,
    );
    Ok(rspice_design::drc::check_reads(checked, subject, &hierarchy).reached)
}

/// A stable key of the object a rule finding is located at: the design
/// crate's, which a waiver is keyed by too.
pub use rspice_design::drc::location_key;

fn owner_key(subject: &CellViewRef) -> CanonicalCellViewOwnerKey {
    canonical_cell_view_owner_key(&subject.library, &subject.cell, &subject.view)
}

impl Model {
    /// The configuration `subject` is checked under in this project.
    ///
    /// The one authority for it. The Check command, the digest that decides
    /// whether its findings are current, preflight, hierarchy extraction and
    /// the run gate all take their configuration from here. Each used to build its own, so the
    /// project's rule deck changed what the Problems page said and not what
    /// the run refused, and the gate checked every root under the shipped
    /// defaults whatever the project had decided.
    ///
    /// It carries the project's rule deck and the waivers stored with the
    /// subject and every schematic it may instantiate, so a waived error is
    /// waived for the run gate as it is on the page, and asks for a ground
    /// where the subject is a design of its own.
    pub fn design_check_config(&self, subject: &CellViewRef) -> DrcConfig {
        DrcConfig {
            check_missing_ground: asks_for_ground(self, subject),
            severity_overrides: self.workspace.content.design_rules.severity_overrides(),
            waivers: self.check_waivers(subject),
            deck_reads: deck_reads(self, subject),
            subcircuit_models: self.kit_transistor_models(),
            pin_order_changes: self.pin_order_changes(),
            ..DrcConfig::default()
        }
    }
}

/// The nets the run's deck reads by name at its top, which a check of the
/// design the deck is written from is about: the supplies the run's connect
/// rules track. Another cellview's nodes are its own, whatever their names.
fn deck_reads(model: &Model, subject: &CellViewRef) -> std::collections::BTreeSet<String> {
    let Some(block) = model.sim_setup.options.written_connect_rule_block() else {
        return std::collections::BTreeSet::new();
    };
    if owner_key(subject) != owner_key(&model.plan_root_reference()) {
        return std::collections::BTreeSet::new();
    }
    block.supply_nets().map(str::to_owned).collect()
}

/// Whether `subject` is a design of its own, which must reach a reference.
///
/// The project's top cell and every cell a test simulates always are. Any
/// other cellview the root's
/// walk places is a cell, which takes its reference from whatever places it,
/// and so is one that presents an interface: its ground arrives through its
/// ports. One the root does not place, that presents no interface or is a
/// testbench, is a design of its own and is asked.
///
/// Read cheapest first: the common subject, a cell with ports, is decided
/// without resolving the configured hierarchy.
fn asks_for_ground(model: &Model, subject: &CellViewRef) -> bool {
    let subject_key = owner_key(subject);
    if model
        .simulated_cells()
        .iter()
        .any(|simulated| owner_key(simulated) == subject_key)
    {
        return true;
    }
    let testbench = model
        .library_manager
        .catalog()
        .get_library(&subject.library)
        .and_then(|library| library.get_cell(&subject.cell))
        .and_then(|cell| cell.get_view(&subject.view))
        .is_some_and(|view| view.view_type == ViewType::Testbench);
    if !testbench && subject_has_interface(model, subject) {
        return false;
    }
    // A hierarchy that does not resolve places nothing that can be found, so
    // the subject is asked: the stricter answer, where the looser one would
    // pass a design nobody could tell was grounded.
    let active = &model.workspace.content.active_view;
    let places = |projection: Arc<DesignProjection>| {
        projection
            .hierarchy_resolution()
            .bindings
            .iter()
            .any(|binding| {
                binding.status.is_resolved() && owner_key(&binding.reference) == subject_key
            })
    };
    let placed = model
        .workspace
        .inspect_design_projection(&model.library_manager, active, &model.schematic)
        .is_ok_and(places)
        || model.sim_setup.designs().any(|design| {
            model
                .workspace
                .plan_inspect_design_projection(
                    design,
                    &model.library_manager,
                    active,
                    &model.schematic,
                )
                .is_ok_and(places)
        });
    !placed
}

/// Whether the drawing behind `subject` declares any port, read from the live
/// editor where the subject is the view in front of the reader.
fn subject_has_interface(model: &Model, subject: &CellViewRef) -> bool {
    let key = subject.key();
    if model
        .workspace
        .content
        .active_view
        .key()
        .eq_ignore_ascii_case(&key)
    {
        return model.schematic.document().has_interface();
    }
    model
        .workspace
        .content
        .schematic_buffers
        .iter()
        .find(|(buffer, _)| buffer.eq_ignore_ascii_case(&key))
        .is_none_or(|(_, schematic)| schematic.document().has_interface())
}

/// An error once the check has been told to stop (see
/// [`rspice_design::interrupt`]), so a design check on a run's worker ends at
/// the next step.
fn if_stopped() -> Result<(), String> {
    if rspice_design::interrupt::interrupted() {
        return Err("the design check was stopped before it finished".to_owned());
    }
    Ok(())
}

/// The digest of everything one cell view's checks read, as it stands now.
///
/// Exposed because the canonical diagnostic store decides the currency of
/// every producer by comparing input digests, and the check findings must be
/// decided by exactly the digest their receipt is decided by. Two functions
/// computing "the same" digest is how a receipt and the Problems page come to
/// disagree about whether the same findings are current.
pub(in crate::workbench) fn live_input_digest(
    model: &Model,
    subject: &CellViewRef,
) -> Result<ContentDigest, String> {
    let config = model.design_check_config(subject);
    design_check_input_digest(model, subject, &config)
}

/// What the library says of one cell a check read. Whether a view is saved
/// is no part of it.
#[derive(serde::Serialize)]
struct ReadCell {
    metadata: BTreeMap<String, String>,
    views: Vec<ReadView>,
}

#[derive(serde::Serialize)]
struct ReadView {
    name: String,
    kind: ViewType,
    file: Option<std::path::PathBuf>,
    metadata: BTreeMap<String, String>,
}

/// The cells the cellviews of `keys` are of, as the library has them. A cell
/// no library has is there as none, so one that appears is as much a change
/// as one that is edited.
fn library_cells<'k>(
    model: &Model,
    keys: impl IntoIterator<Item = &'k String>,
) -> BTreeMap<String, Option<ReadCell>> {
    use rspice_design::hierarchy::{find_cell, find_library};
    let libraries = model.library_manager.catalog();
    let read = |cell: &crate::state::Cell| ReadCell {
        metadata: cell.metadata.clone().into_iter().collect(),
        views: (cell.views_sorted().into_iter())
            .map(|view| ReadView {
                name: view.name.clone(),
                kind: view.view_type,
                file: view.file_path.clone(),
                metadata: view.metadata.clone().into_iter().collect(),
            })
            .collect(),
    };
    keys.into_iter()
        .filter_map(|key| CellViewRef::from_key(key))
        .map(|named| {
            let cell = find_library(libraries, &named.library)
                .and_then(|library| find_cell(library, &named.cell));
            let key = format!("{}/{}", named.library, named.cell).to_ascii_lowercase();
            (key, cell.map(read))
        })
        .collect()
}

/// The digest of exactly what a check of `subject` reads.
///
/// The cellviews its walk reaches and every cellview an instance in them
/// names, each as the configured design projects it; how the plan bound the
/// instances the walk followed it at; the deck's global nodes; what the
/// library says of the cells it read; and the rule deck. Read off the same
/// projection and the same walk the check takes, so an edit to a cellview the
/// check never read leaves its findings current, and an edit to one it read,
/// or to a binding that decided where it went, stales them.
fn design_check_input_digest(
    model: &Model,
    subject: &CellViewRef,
    config: &DrcConfig,
) -> Result<ContentDigest, String> {
    // Through a canvas gesture, the findings stand as they stood before
    // it, and are judged again at the drop.
    let projection = model
        .checked_design_through_gesture(subject)
        .map_err(|error| error.to_string())?;
    let buffer = |key: &str| {
        projection
            .schematic_buffers()
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
            .map(|(_, schematic)| schematic)
    };
    let checked = buffer(&subject.key()).ok_or_else(|| {
        format!(
            "{} is not part of the configured design.",
            subject.display_path()
        )
    })?;
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_design_projection(
        model.library_manager.catalog(),
        &projection,
    );
    let reads = rspice_design::drc::check_reads(checked, subject, &hierarchy);
    let cellviews = reads
        .cellviews
        .iter()
        .map(|key| {
            let digest = buffer(key)
                .map(|schematic| {
                    schematic
                        .content_digest()
                        .ok_or_else(|| format!("could not digest schematic {key}"))
                })
                .transpose()?;
            Ok((key.as_str(), digest))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let mut overrides = config
        .severity_overrides
        .iter()
        .map(|(kind, severity)| format!("{kind:?}:{severity:?}"))
        .collect::<Vec<_>>();
    overrides.sort();
    let profile = (
        config.check_floating_nodes,
        config.check_unconnected_pins,
        config.check_missing_ground,
        config.check_duplicate_names,
        config.check_component_parameters,
        config.check_unknown_components,
        config.check_shorted_outputs,
        config.min_connections,
        overrides,
        &config.deck_reads,
        &config.subcircuit_models,
        &config.pin_order_changes,
        // Which cellviews are used is judged against each of these.
        model.simulated_cells(),
    );
    // Which of the project's schematics no design uses is one of a check's
    // findings, so each that comes or goes is read too.
    let mut schematics = (project_schematics(model).iter())
        .map(|schematic| schematic.key().to_ascii_lowercase())
        .collect::<Vec<_>>();
    schematics.sort();
    // Each cellview is digested as projected, not as stored: a page
    // assignment changes what was checked without touching a single
    // schematic, and only the cellviews read carry theirs in. The
    // configuration enters through the bindings it decided.
    let material = serde_json::to_vec(&(
        model.workspace.content.project.id(),
        owner_key(subject).to_string(),
        cellviews,
        &reads.bindings,
        &reads.globals,
        library_cells(model, &reads.cellviews),
        schematics,
        profile,
    ))
    .map_err(|error| format!("could not encode design-check inputs: {error}"))?;
    let mut digest = Sha256::new();
    digest.update(DESIGN_CHECK_DIGEST_DOMAIN);
    digest.update(material);
    Ok(ContentDigest::from_bytes(digest.finalize().into()))
}
