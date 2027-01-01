//! Live checking: the rules a drawing alone decides, run on the cellview in
//! front of the reader when it is opened and once each edit settles.
//!
//! A live pass is published beside the explicit checks with the coverage of
//! those rules in that cellview, so it takes over their statements of the
//! same findings and they take them back when they run: the newest look at a
//! finding is the one listed, under the one identity its rule and object
//! give it. Waivers apply to it as to any pass.

use std::time::Duration;

use sha2::{Digest, Sha256};

use super::{
    CellViewCheckReceipt, CheckScope, DESIGN_CHECK_DIGEST_DOMAIN, DiagnosticInputs, Model,
    RuleCoverage, SlotFacts, StoredWaivers, check_coverage, design_rule_records, drawn_place,
    owner_key, projected_buffer,
};
use crate::diagnostics::{LogSeverity, LogSource};
use crate::product::ContentDigest;
use crate::state::{CanonicalCellViewOwnerKey, CellViewRef, ViewType};
use crate::time_compat::Instant;
use crate::workbench::preferences::TogglePreference;
use rspice_design::drc::{DrcConfig, DrcResult};

/// How long a drawing stands still before it is checked, so a drag is
/// checked where it ends rather than at every step of it.
const SETTLE: Duration = Duration::from_millis(250);

/// Where the drawing in front of the reader stands against its live check.
#[derive(Debug, Clone, Default)]
pub(super) struct DrawingState {
    /// The drawing seen on the last frame, by cellview and stamp.
    seen: Option<(CanonicalCellViewOwnerKey, u64)>,
    /// An edit not yet checked: the cellview it was made in, and when the
    /// drawing last moved.
    pending: Option<(CellViewRef, Instant)>,
    /// Why the last live check could not run, until one runs.
    failed: Option<String>,
    /// What the drawing was last checked under without an edit of it, so a
    /// check that does not run is not tried again on the next frame.
    tried: Option<ContentDigest>,
}

impl Model {
    /// Keep the live findings of the drawing in front of the reader current.
    ///
    /// Asked every frame. An edit is checked once the drawing has stood still
    /// for [`SETTLE`], and while it waits this says how long until it should
    /// be asked again. A drawing nobody edits is checked at once where no
    /// check describes it as it stands: opened, restored, or changed by
    /// something it reads. Where one does, a frame costs a comparison of
    /// stamps. Leaving a cellview with an edit still settling checks it on
    /// the way out; closing the project drops it, since nothing is left to
    /// check it in.
    pub fn refresh_live_checks(&mut self, now: Instant, facts: SlotFacts) -> Option<Duration> {
        if !self
            .preferences
            .toggle(TogglePreference::IncrementalConnectivityChecks)
        {
            self.withdraw_live_checks(facts);
            return None;
        }
        let open = self.project_open.is_open();
        let drawing = (open
            && matches!(
                self.workspace.content.active_view_type(),
                Some(ViewType::Schematic | ViewType::Testbench)
            ))
        .then(|| {
            let subject = self.workspace.content.active_schematic_reference();
            (owner_key(&subject), self.schematic.content_stamp(), subject)
        });
        let state = &mut self.design_checks.drawing;
        let seen = drawing
            .as_ref()
            .map(|(key, stamp, _)| (key.clone(), *stamp));
        let previous = std::mem::replace(&mut state.seen, seen);
        if let Some((key, stamp, subject)) = &drawing
            && previous
                .as_ref()
                .is_some_and(|(was, then)| was == key && then != stamp)
        {
            state.pending = Some((subject.clone(), now));
        }
        let Some((subject, since)) = state.pending.clone() else {
            let (_, _, subject) = drawing?;
            if self.live_check_is_due(&subject, facts) {
                self.run_live_check_or_say_why(subject, facts);
            }
            return None;
        };
        if !open {
            state.pending = None;
            return None;
        }
        let still_in_front = drawing
            .as_ref()
            .is_some_and(|(key, _, _)| *key == owner_key(&subject));
        let waited = now.saturating_duration_since(since);
        if still_in_front && waited < SETTLE {
            return Some(SETTLE - waited);
        }
        self.design_checks.drawing.pending = None;
        self.run_live_check_or_say_why(subject, facts);
        None
    }

    /// Whether no check describes `subject`, the drawing in front, as it
    /// stands, and none was tried under what it reads now. A design that does
    /// not resolve is said by its own findings, and a drawing under a gesture
    /// is judged at the drop.
    fn live_check_is_due(&mut self, subject: &CellViewRef, facts: SlotFacts) -> bool {
        if self.canvas_gesture_in_progress() {
            return false;
        }
        let inputs = DiagnosticInputs::LiveCheck {
            subject: subject.clone(),
        };
        let Ok(reads) = self.diagnostic_live_digest(&inputs, facts) else {
            return false;
        };
        if self.design_checks.drawing.tried == Some(reads)
            || self.current_live_receipt(subject, facts).is_some()
            || (self.design_check_status(subject, facts).current_receipt()).is_some()
        {
            return false;
        }
        self.design_checks.drawing.tried = Some(reads);
        true
    }

    /// Check `subject`'s drawing. A failed background job is an Error, and
    /// the Console lifts it into a notice. A drawing that cannot be checked —
    /// a configuration that does not resolve under it — fails the same way at
    /// every edit, so it is recorded when the reason changes, not each time.
    fn run_live_check_or_say_why(&mut self, subject: CellViewRef, facts: SlotFacts) {
        match self.run_live_check(subject, facts) {
            Ok(_) => self.design_checks.drawing.failed = None,
            Err(error) if self.design_checks.drawing.failed.as_ref() == Some(&error) => {}
            Err(error) => {
                self.record(
                    LogSeverity::Error,
                    LogSource::Studio,
                    format!("Live checks could not run: {error}"),
                );
                self.design_checks.drawing.failed = Some(error);
            }
        }
    }

    /// Check the drawing in front again once it settles, as after an edit:
    /// the deck it was checked under changed, so which findings it states,
    /// and at what severity, may have changed with it.
    pub(in crate::workbench::app_state) fn recheck_drawing_in_front(&mut self) {
        if !self.project_open.is_open()
            || !matches!(
                self.workspace.content.active_view_type(),
                Some(ViewType::Schematic | ViewType::Testbench)
            )
        {
            return;
        }
        let subject = self.workspace.content.active_schematic_reference();
        self.design_checks.drawing.pending = Some((subject, Instant::now()));
    }

    /// Check one cellview's drawing against the live rules, and publish it.
    pub fn run_live_check(
        &mut self,
        subject: CellViewRef,
        facts: SlotFacts,
    ) -> Result<DrcResult, String> {
        let config = self.live_check_config(&subject);
        let projection = self
            .workspace
            .design_projection(
                &self.library_manager,
                &self.workspace.content.active_view,
                &self.schematic,
            )
            .map_err(|error| error.to_string())?;
        let checked = projected_buffer(&projection, &subject)?;
        let hierarchy = rspice_design::hierarchy::HierarchySource::from_design_projection(
            self.library_manager.catalog(),
            &projection,
        );
        let result = rspice_design::drc::run_live_check(checked, &subject, &hierarchy, &config);
        self.publish_live_check_result(subject, &config, result.clone(), facts)?;
        Ok(result)
    }

    /// What the live rules are checked under: the deck and the waivers a
    /// check of the cellview uses. Whether it must
    /// reach a ground is not asked, because no live rule asks it.
    fn live_check_config(&self, subject: &CellViewRef) -> DrcConfig {
        DrcConfig {
            severity_overrides: self.workspace.content.design_rules.severity_overrides(),
            waivers: self.check_waivers(subject),
            ..DrcConfig::default()
        }
    }

    fn publish_live_check_result(
        &mut self,
        subject: CellViewRef,
        config: &DrcConfig,
        mut result: DrcResult,
        facts: SlotFacts,
    ) -> Result<(), String> {
        config.waivers.apply(&mut result);
        // A part is placed before it is wired, and a bus is tapped before a
        // wire is drawn from the tap. The open pins and taps are findings
        // once a check or a run has met them; until then the sheet marks
        // them and nothing counts them.
        let asked = self.open_ends_asked_about(&subject);
        let unwired = result.take_where(|finding| {
            finding.counts()
                && finding
                    .open_end()
                    .is_some_and(|(of, pin)| !asked.contains(&(of, pin.map(str::to_owned))))
        });
        let inputs = DiagnosticInputs::LiveCheck {
            subject: subject.clone(),
        };
        let input_digest = self.diagnostic_live_digest(&inputs, facts)?;
        let records = design_rule_records(self, &subject, &result, StoredWaivers::Left);
        let coverage: RuleCoverage = check_coverage(self, &subject, CheckScope::Live, &result)?;
        self.publish_superseding(inputs, records, &coverage, facts)?;
        let is_active_subject =
            owner_key(&subject) == owner_key(&self.workspace.content.active_schematic_reference());
        self.design_checks.insert_live(CellViewCheckReceipt {
            project_id: self.workspace.content.project.id(),
            subject,
            input_digest,
            result,
            unwired,
            scope: CheckScope::Live,
            sequence: 0,
        });
        if is_active_subject {
            self.refresh_active_design_check_projection(facts);
        }
        Ok(())
    }

    /// The pins and bus taps of `subject`'s drawing the last checks and runs
    /// over it found open, as [`DrcViolation::open_end`] names them.
    ///
    /// [`DrcViolation::open_end`]: rspice_design::drc::DrcViolation::open_end
    fn open_ends_asked_about(
        &self,
        subject: &CellViewRef,
    ) -> std::collections::HashSet<(u64, Option<String>)> {
        let here = owner_key(subject);
        let mut asked = std::collections::HashSet::new();
        for check in self.design_checks.receipts.values() {
            for finding in check.result.violations() {
                let Some((of, pin)) = finding.open_end() else {
                    continue;
                };
                if owner_key(drawn_place(&check.subject, &finding.location).0) == here {
                    asked.insert((of, pin.map(str::to_owned)));
                }
            }
        }
        asked
    }

    /// The live pass of `subject`, while it still describes the drawing.
    pub fn current_live_receipt(
        &self,
        subject: &CellViewRef,
        facts: SlotFacts,
    ) -> Option<&CellViewCheckReceipt> {
        let receipt = self.design_checks.live.get(&owner_key(subject))?;
        let current = receipt.project_id == self.workspace.content.project.id()
            && self
                .diagnostic_live_digest(
                    &DiagnosticInputs::LiveCheck {
                        subject: subject.clone(),
                    },
                    facts,
                )
                .is_ok_and(|digest| digest == receipt.input_digest);
        current.then_some(receipt)
    }

    /// State a live pass again against the waivers as they now stand, where
    /// it still describes the drawing.
    pub(super) fn restate_live_check(&mut self, subject: CellViewRef, facts: SlotFacts) {
        let Some(receipt) = self.current_live_receipt(&subject, facts) else {
            return;
        };
        let mut result = receipt.result.clone();
        for finding in &receipt.unwired {
            result.add_violation(finding.clone());
        }
        let config = self.live_check_config(&subject);
        if let Err(error) = self.publish_live_check_result(subject, &config, result, facts) {
            self.record(
                LogSeverity::Warning,
                LogSource::Studio,
                format!("Findings could not be stated again: {error}"),
            );
        }
    }

    /// Withdraw every live pass, for live checking turned off: its findings
    /// would otherwise stand on the list with nothing keeping them current.
    /// What each had taken over from an explicit check that still describes
    /// the design is that check's again.
    fn withdraw_live_checks(&mut self, facts: SlotFacts) {
        if self.design_checks.live.is_empty() {
            return;
        }
        let subjects = std::mem::take(&mut self.design_checks.live)
            .into_values()
            .map(|receipt| receipt.subject)
            .collect::<Vec<_>>();
        self.design_checks.drawing = DrawingState::default();
        for subject in subjects {
            self.withdraw_diagnostics(&DiagnosticInputs::LiveCheck { subject });
        }
        self.restate_design_checks(facts);
        self.refresh_active_design_check_projection(facts);
    }
}

/// The digest of what a live check of `subject` reads: its drawing as the
/// configured design projects it, the cellview every instance in it names —
/// whose interface decides what its pins are — with what the library says of
/// its cell, the deck's global nodes, the rule deck and the nets the deck
/// reads by name.
///
/// Narrower than a check of the cellview's, which reads the whole walk below
/// it: an edit two levels down changes nothing a live finding says.
pub(in crate::workbench) fn live_check_digest(
    model: &Model,
    subject: &CellViewRef,
) -> Result<ContentDigest, String> {
    // Through a canvas gesture, the findings stand as they stood before
    // it, and are judged again at the drop.
    let projection = model
        .design_projection_through_gesture()
        .map_err(|error| error.to_string())?;
    let digest_of = |key: &str| -> Result<Option<ContentDigest>, String> {
        projection
            .schematic_buffers()
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
            .map(|(_, schematic)| {
                schematic
                    .content_digest()
                    .ok_or_else(|| format!("could not digest schematic {key}"))
            })
            .transpose()
    };
    let checked = projected_buffer(&projection, subject)?;
    let drawing = digest_of(&subject.key())?;
    let named = rspice_design::drc::live_check_reads(checked);
    let cells = super::library_cells(model, named.iter().chain([&subject.key()]));
    let masters = named
        .into_iter()
        .map(|key| Ok((digest_of(&key)?, key)))
        .collect::<Result<Vec<_>, String>>()?;
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_design_projection(
        model.library_manager.catalog(),
        &projection,
    );
    let mut globals = hierarchy
        .global_net_names()
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    globals.sort();
    let mut overrides = model
        .workspace
        .content
        .design_rules
        .severity_overrides()
        .iter()
        .map(|(kind, severity)| format!("{kind:?}:{severity:?}"))
        .collect::<Vec<_>>();
    overrides.sort();
    let material = serde_json::to_vec(&(
        "live",
        model.workspace.content.project.id(),
        owner_key(subject).to_string(),
        drawing,
        masters,
        globals,
        cells,
        overrides,
        super::deck_reads(model, subject),
    ))
    .map_err(|error| format!("could not encode live-check inputs: {error}"))?;
    let mut digest = Sha256::new();
    digest.update(DESIGN_CHECK_DIGEST_DOMAIN);
    digest.update(material);
    Ok(ContentDigest::from_bytes(digest.finalize().into()))
}
