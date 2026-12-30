//! The model's operations that read the features' state, for a caller
//! holding the whole application state.
//!
//! The model never reaches up into a slot. Each operation here reads what
//! the model needs from the slots — the [`SlotFacts`], the source editors'
//! findings — when it starts, as the model read them before, and hands them
//! down.

use std::time::Duration;

use rspice_design::drc::DrcResult;

use super::AppState;
use rspice_app_state::state::CellViewRef;
use rspice_app_state::time_compat::Instant;
use rspice_app_state::workbench::app_state::design_checks::CheckScope;
#[cfg(test)]
use rspice_app_state::workbench::app_state::design_checks::DesignCheckStatus;
use rspice_app_state::workbench::app_state::diagnostic_store::listing::{
    ListingInputs, ListingSource,
};
#[cfg(test)]
use rspice_app_state::workbench::app_state::diagnostic_store::{BatchStanding, DiagnosticBatch};
#[cfg(test)]
use rspice_app_state::workbench::app_state::diagnostic_store::{
    DiagnosticInputs, DiagnosticRecord,
};
use rspice_app_state::workbench::app_state::model::{Model, SlotFacts};

/// The model a session holds, for the operations that read nothing else and
/// take any holder of it.
impl AsRef<Model> for AppState {
    fn as_ref(&self) -> &Model {
        &self.model
    }
}

impl AppState {
    /// [`Model::apply_schematic_editing_preferences`] for the session's model.
    pub(crate) fn apply_schematic_editing_preferences(&mut self) {
        self.model.apply_schematic_editing_preferences();
    }

    /// What model code reads of the features' state, as it stands now.
    pub(crate) fn slot_facts(&self) -> SlotFacts {
        self.runs.slot_facts()
    }

    // Application half of a model operation; it becomes a request.
    #[cfg(test)]
    pub(crate) fn publish_diagnostics(
        &mut self,
        inputs: DiagnosticInputs,
        records: Vec<DiagnosticRecord>,
    ) -> Result<(), String> {
        let facts = self.slot_facts();
        self.model.publish_diagnostics(inputs, records, facts)
    }

    #[cfg(test)]
    pub(crate) fn diagnostic_batch_standing(&self, batch: &DiagnosticBatch) -> BatchStanding {
        self.model
            .diagnostic_batch_standing(batch, self.slot_facts())
    }

    #[cfg(test)]
    pub(crate) fn publish_run_failure(
        &mut self,
        analysis: &str,
        message: &str,
        attribution: Option<&rspice_app_state::state::ConvergenceAttribution>,
        run_sequence: u64,
    ) {
        let facts = self.slot_facts();
        self.model
            .publish_run_failure(analysis, message, attribution, run_sequence, facts);
    }

    #[cfg(test)]
    pub(crate) fn publish_campaign_member_refusal(
        &mut self,
        campaign: rspice_app_state::product::SimulationCampaignId,
        member_index: u32,
        member: &str,
        refusal: rspice_app_state::state::CampaignMemberRefusal,
        error: &str,
    ) {
        let facts = self.slot_facts();
        let (test, _) = self.model.active_plan_revision().expect("a test is open");
        let member =
            rspice_app_state::workbench::app_state::diagnostic_store::producers::RefusedMember {
                campaign,
                index: member_index,
                test,
                name: member,
            };
        self.model
            .publish_campaign_member_refusal(member, refusal, error, facts);
    }

    #[cfg(test)]
    pub(crate) fn open_run_outcome(&mut self, run_sequence: u64) {
        let facts = self.slot_facts();
        self.model.open_run_outcome(run_sequence, facts);
    }

    #[cfg(test)]
    pub(crate) fn publish_dispatch_diagnostics(
        &mut self,
        report: &rspice_app_state::state::PreflightReport,
    ) {
        let facts = self.slot_facts();
        self.model.publish_dispatch_diagnostics(report, facts);
    }

    #[cfg(test)]
    pub(crate) fn publish_run_notices(
        &mut self,
        analysis: &str,
        notices: Vec<(rspice_core::notice::RecordedNotice, Option<usize>)>,
        transient: Option<(
            &rspice_results::convergence_quality::TransientConvergenceEvidence,
            Option<usize>,
        )>,
        failed_measurements: &[rspice_core::MeasureResult],
        run_sequence: u64,
    ) {
        let facts = self.slot_facts();
        self.model.publish_run_notices(
            analysis,
            notices,
            transient,
            failed_measurements,
            run_sequence,
            facts,
        );
    }

    // Application half of a model operation; it becomes a request.
    pub(crate) fn reconcile_current_finding(&mut self) {
        let sources = self.code.diagnostic_sources();
        self.model.reconcile_current_finding(&sources);
    }

    // Application half of a model operation; it becomes a request.
    pub(crate) fn publish_rule_deck_issues(&mut self) {
        let facts = self.slot_facts();
        self.model.publish_rule_deck_issues(facts);
    }

    #[cfg(test)]
    pub(crate) fn design_check_status(&self, subject: &CellViewRef) -> DesignCheckStatus<'_> {
        self.model.design_check_status(subject, self.slot_facts())
    }

    #[cfg(test)]
    pub(crate) fn active_design_check_status(&self) -> DesignCheckStatus<'_> {
        self.model.active_design_check_status(self.slot_facts())
    }

    #[cfg(test)]
    pub(in crate::workbench) fn current_design_check(
        &self,
        subject: &CellViewRef,
        scope: rspice_app_state::workbench::app_state::design_checks::CheckScope,
    ) -> Option<&DrcResult> {
        self.model
            .current_design_check(subject, scope, self.slot_facts())
    }

    // Application half of a model operation; it becomes a request.
    #[cfg(test)]
    pub(crate) fn publish_active_design_check_result(
        &mut self,
        result: DrcResult,
    ) -> Result<(), String> {
        let facts = self.slot_facts();
        self.model.publish_active_design_check_result(result, facts)
    }

    // Application half of a model operation; it becomes a request.
    #[cfg(test)]
    pub(in crate::workbench) fn publish_configured_root_design_check_result(
        &mut self,
        result: DrcResult,
    ) -> Result<(), String> {
        let facts = self.slot_facts();
        self.model
            .publish_configured_root_design_check_result(result, facts)
    }

    // Application half of a model operation; it becomes a request.
    #[cfg(test)]
    pub(crate) fn clear_active_design_check(&mut self) {
        let facts = self.slot_facts();
        self.model.clear_active_design_check(facts);
    }

    /// [`Model::ensure_design_check`] with the slots' facts, stating what its
    /// drawing sync had to say.
    ///
    /// [`Model::ensure_design_check`]: rspice_app_state::workbench::app_state::model::Model::ensure_design_check
    pub(in crate::workbench) fn ensure_design_check(
        &mut self,
        subject: CellViewRef,
        scope: CheckScope,
    ) -> Result<(), String> {
        let facts = self.slot_facts();
        let (outcome, prompt) = self.model.ensure_design_check(subject, scope, facts);
        if let Some(prompt) = prompt {
            self.prompt(prompt);
        }
        outcome
    }

    /// [`Model::run_active_design_checks`] with the slots' facts, stating
    /// what its drawing sync had to say.
    ///
    /// [`Model::run_active_design_checks`]: rspice_app_state::workbench::app_state::model::Model::run_active_design_checks
    pub(crate) fn run_active_design_checks(&mut self) -> Result<DrcResult, String> {
        let facts = self.slot_facts();
        let (outcome, prompt) = self.model.run_active_design_checks(facts);
        if let Some(prompt) = prompt {
            self.prompt(prompt);
        }
        outcome
    }

    // Application half of a model operation; it becomes a request.
    pub(in crate::workbench) fn restate_design_checks(&mut self) {
        let facts = self.slot_facts();
        self.model.restate_design_checks(facts);
    }

    // Application half of a model operation; it becomes a request.
    #[cfg(test)]
    pub(crate) fn refresh_active_design_check_projection(&mut self) {
        let facts = self.slot_facts();
        self.model.refresh_active_design_check_projection(facts);
    }

    // Application half of a model operation; it becomes a request.
    pub(crate) fn refresh_live_checks(&mut self, now: Instant) -> Option<Duration> {
        let facts = self.slot_facts();
        self.model.refresh_lettering(facts);
        self.model.refresh_sheet_overflow(facts);
        self.model.refresh_design_resolution(facts);
        rspice_app_design::workbench::surfaces::stimulus::refresh_problems(
            &mut self.model,
            &self.design.property_registry,
            &mut self.design.stimulus_readings,
            facts,
        );
        let published = self.model.diagnostics.generation();
        let wait = self.model.refresh_live_checks(now, facts);
        // A schematic checked as it settles has the symbol drawn by hand
        // beside it checked too: a port change can leave it behind.
        if self.model.diagnostics.generation() != published {
            rspice_app_design::workbench::app::actions::workspace::symbol_document::check_drawn_symbol_beside_schematic(
                &mut self.model,
                facts,
            );
        }
        wait
    }

    // Application half of a model operation; it becomes a request.
    #[cfg(test)]
    pub(crate) fn run_live_check(&mut self, subject: CellViewRef) -> Result<DrcResult, String> {
        let facts = self.slot_facts();
        self.model.run_live_check(subject, facts)
    }

    #[cfg(test)]
    pub(crate) fn current_live_receipt(
        &self,
        subject: &CellViewRef,
    ) -> Option<&rspice_app_state::workbench::app_state::design_checks::CellViewCheckReceipt> {
        self.model.current_live_receipt(subject, self.slot_facts())
    }
}

impl ListingSource for AppState {
    fn listing_inputs(&self) -> ListingInputs<'_> {
        ListingInputs {
            model: &self.model,
            sources: self.code.diagnostic_sources(),
            facts: self.slot_facts(),
        }
    }
}
