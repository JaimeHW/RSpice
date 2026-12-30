//! Adapters for the producers that cannot publish for themselves.
//!
//! The schematic rule checks publish beside their own receipt, and the two
//! source editors keep canonical collections the store reads in place. These
//! two cannot: the simulation controller sits below the shell and must not
//! reach up into it for a record type, and the dispatch checks are a workflow
//! that ran and then finished. Both hand the facts to the session, which is
//! where the records are built.

use rspice_vocabulary::diagnostics::CanonicalDiagnosticMetadata;

use crate::diagnostics::LogAnchor;
use crate::state::ConvergenceAttribution;
use crate::state::{
    CampaignMemberRefusal, DrawnObject, PreflightAdvisory, PreflightIssue, PreflightRemediation,
    PreflightReport,
};

use super::super::model::{Model, SlotFacts};
use super::{
    DiagnosticInputs, DiagnosticLevel, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject,
    FindingKey, mint_canonical,
};

/// The document a run's failures are about: the run, not any file.
const RUN_DOCUMENT: &str = "simulation-run";
/// The document a dispatch finding is about.
const DISPATCH_DOCUMENT: &str = "simulation-dispatch";
/// The document the Netlist page's refusal to build is about.
const GENERATED_NETLIST_DOCUMENT: &str = "generated-netlist";
/// The document an unresolved design's finding is about.
const DESIGN_RESOLUTION_DOCUMENT: &str = "design-resolution";
/// The rule code every dispatch advisory carries.
const ADVISORY_CODE: &str = "RUN-ADVISORY";

/// The engine, when it could say which objects a solve gave up on.
const CONVERGENCE_PRODUCER: &str = "rspice.engine.convergence";
/// The run itself, for a failure the engine attributed to nothing.
const RUN_PRODUCER: &str = "rspice.simulation.run";
/// The checks a run has to pass before it can be dispatched.
const PREFLIGHT_PRODUCER: &str = "rspice.simulation.preflight";
/// Where a model binding failure is repaired.
const MODEL_BINDING_PRODUCER: &str = "rspice.models.binding";
/// The deck the run is generated from.
const NETLIST_PRODUCER: &str = "rspice.netlist.generator";
/// The engine's own build of a dispatched deck, for what it refuses there.
const ENGINE_PRODUCER: &str = "rspice.engine.elaboration";

/// One of the enabled tests that never became a run.
#[derive(Debug, Clone, Copy)]
pub struct RefusedMember<'a> {
    pub campaign: crate::product::SimulationCampaignId,
    /// Its place among the enabled tests, from 1.
    pub index: u32,
    pub test: crate::product::SimulationPlanId,
    /// The test's name.
    pub name: &'a str,
}

impl Model {
    /// One record for a failed analysis, attributed to the objects the engine
    /// named where it named any.
    ///
    /// The Console still records the failure, because a run that failed is an
    /// event in the session and the Console is the session's log. This is the
    /// other statement: the design does not simulate, which is a condition,
    /// and it stands until the inputs it was measured against move.
    pub fn publish_run_failure(
        &mut self,
        analysis: &str,
        message: &str,
        attribution: Option<&ConvergenceAttribution>,
        run_sequence: u64,
        facts: SlotFacts,
    ) {
        let attribution = attribution.filter(|attribution| attribution.describes(message));
        let code = attribution.map_or_else(
            || "RUN-FAILED".to_owned(),
            |attribution| screaming_code("RUN", attribution.class.headline()),
        );
        let producer = if attribution.is_some() {
            CONVERGENCE_PRODUCER
        } else {
            RUN_PRODUCER
        };
        // Keyed by the analysis that failed, in the place the run stands in:
        // a plain run, or one member of a campaign. Not by the run's
        // sequence, which is recorded as the revision — the next run's
        // failure of the same analysis is the same condition, still standing.
        let key = FindingKey::new(producer, code, run_scope(self, run_sequence), analysis);
        let route = attribution.and_then(|attribution| {
            let nets: Vec<String> = attribution.nets().map(str::to_owned).collect();
            let devices: Vec<String> = attribution.devices().map(str::to_owned).collect();
            (!nets.is_empty() || !devices.is_empty()).then_some(DiagnosticRoute::Anchor(
                LogAnchor::Simulation { nets, devices },
            ))
        });
        let subject = DiagnosticSubject::new(
            self.workspace.content.project.id(),
            format!("{analysis} · run {run_sequence}"),
        );
        self.add_run_failure(run_sequence, key, facts, |canonical| {
            DiagnosticRecord::new(canonical, DiagnosticLevel::Error, subject, message)
                .with_details(attribution.map_or_else(String::new, ConvergenceAttribution::summary))
                .with_route(route)
        });
    }

    /// One record for the `line`, from 1, that stopped the run of `deck`: in
    /// the file `include` the deck reads, or in the deck's own with none.
    ///
    /// Keyed by the line and what is wrong there, not by the analysis: every
    /// analysis of the deck stops at it, and it is one thing to put right.
    pub fn publish_deck_failure(
        &mut self,
        deck: crate::state::DeckId,
        (include, line): (Option<&std::path::Path>, usize),
        message: &str,
        run_sequence: u64,
        facts: SlotFacts,
    ) {
        let file = include.map(|path| path.to_string_lossy());
        let object = format!("{}:{line}: {message}", file.as_deref().unwrap_or_default());
        let scope = run_scope(self, run_sequence);
        let key = FindingKey::new(RUN_PRODUCER, "RUN-FAILED", scope, object);
        let listed = self
            .diagnostics
            .batch(&DiagnosticInputs::Run { run_sequence });
        if listed.is_some_and(|batch| batch.records.iter().any(|record| record.key == key)) {
            return;
        }
        // Placed as the refusal of a deck is: the file, then its line.
        let name = match include {
            Some(path) => path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            None => {
                let run = self.simulation.retained.run_by_sequence(run_sequence);
                let deck = run.and_then(|run| run.deck_name());
                deck.unwrap_or_default().to_owned()
            }
        };
        let subject = DiagnosticSubject::new(self.workspace.content.project.id(), name)
            .on_source_line(Some(format!("line {line}")));
        let route = DiagnosticRoute::DeckPlace {
            deck: Some(deck),
            include: file.as_deref().map(std::sync::Arc::from),
            line,
            column: 1,
        };
        self.add_run_failure(run_sequence, key, facts, |canonical| {
            DiagnosticRecord::new(canonical, DiagnosticLevel::Error, subject, message)
                .with_details(file.as_deref().unwrap_or_default())
                .with_route(Some(route))
        });
    }

    /// Add the failure `key` of the run `run_sequence`, as `record` states it
    /// under the identity minted for it, to those the run has already.
    fn add_run_failure(
        &mut self,
        run_sequence: u64,
        key: FindingKey,
        facts: SlotFacts,
        record: impl FnOnce(CanonicalDiagnosticMetadata) -> DiagnosticRecord,
    ) {
        let inputs = DiagnosticInputs::Run { run_sequence };
        // Every failure in one run stands together. Each analysis that
        // failed is its own record with its own identity; a later failure in
        // the same run is added to the batch rather than replacing it. Both
        // are decided against the design as it was dispatched.
        let opened = self.diagnostics.batch(&inputs);
        let dispatched = opened
            .map(|batch| batch.input_digest)
            .or_else(|| self.diagnostics.run_baselines.get(&run_sequence).copied());
        let mut records: Vec<DiagnosticRecord> = opened
            .map(|batch| batch.records.clone())
            .unwrap_or_default();
        let mut keys: Vec<FindingKey> = records.iter().map(|record| record.key.clone()).collect();
        keys.push(key.clone());
        let Some(canonical) = mint_canonical(
            &keys,
            run_sequence,
            &format!("run:{run_sequence}:{}", key.object),
        )
        .pop() else {
            return;
        };
        records.push(record(canonical).keyed(key));
        let published = match dispatched {
            Some(digest) => self.diagnostics.insert(digest, inputs, records, None),
            None => self.publish_diagnostics(inputs, records, facts),
        };
        self.state_refusal(published);
    }

    /// One record for an enabled test that never became a run.
    ///
    /// Filed as the tests that ran file their failures (scoped to the test's
    /// place among the enabled tests and named by the test), so the Problems
    /// page lists it beside them, and a later run supersedes it as it
    /// supersedes theirs: a run of the enabled tests with a skipped test never
    /// reads as clean.
    ///
    /// A refusal is an attempt to measure the design all the same, so it
    /// supersedes what earlier runs and campaigns reported before it is
    /// filed: a re-run whose member is refused again replaces the last
    /// refusal rather than colliding with its identity.
    pub fn publish_campaign_member_refusal(
        &mut self,
        member: RefusedMember<'_>,
        refusal: CampaignMemberRefusal,
        error: &str,
        facts: SlotFacts,
    ) {
        let RefusedMember {
            campaign,
            index: member_index,
            test,
            name: member,
        } = member;
        let (code, message) = match refusal {
            CampaignMemberRefusal::Preparation => (
                "RUN-MEMBER-NOT-PREPARED",
                format!("It was skipped: {error}"),
            ),
            CampaignMemberRefusal::Authorization => (
                "RUN-MEMBER-UNAUTHORIZED",
                format!("It could not start: {error}"),
            ),
            CampaignMemberRefusal::Start => (
                "RUN-MEMBER-NOT-STARTED",
                format!("It could not start: {error}"),
            ),
        };
        let key = FindingKey::new(RUN_PRODUCER, code, member_scope(member_index), member);
        let revision = self.workspace.content.project.revision().get();
        let Some(canonical) = mint_canonical(
            std::slice::from_ref(&key),
            revision,
            &format!("campaign:{campaign}:member:{member_index}"),
        )
        .pop() else {
            return;
        };
        let record = DiagnosticRecord::new(
            canonical,
            DiagnosticLevel::Error,
            DiagnosticSubject::new(self.workspace.content.project.id(), member.to_owned()),
            message,
        )
        .keyed(key);
        self.supersede_run_outcomes(None, Some(campaign));
        self.publish_or_state_refusal(
            DiagnosticInputs::CampaignMember {
                campaign,
                member_index,
                test,
            },
            vec![record],
            facts,
        );
    }

    /// Take the digest a dispatched run's failures will be decided against.
    ///
    /// Taken here because this is the design and setup the run solves. Taken
    /// when a failure arrives instead, it was whatever the reader had edited
    /// while the run was solving, and a failure about the design as
    /// dispatched read as current against an edit made after it. Nothing is
    /// published: a run that fails nothing has nothing to list, and an empty
    /// batch would tell the page that checks had run.
    pub fn open_run_outcome(&mut self, run_sequence: u64, facts: SlotFacts) {
        match (DiagnosticInputs::Run { run_sequence }).digest(&super::DigestScope::new(self, facts))
        {
            Ok(digest) => {
                let retained = &self.simulation.retained.runs;
                self.diagnostics
                    .run_baselines
                    .retain(|run, _| retained.iter().any(|kept| kept.id == *run));
                self.diagnostics.run_baselines.insert(run_sequence, digest);
            }
            Err(error) => self.state_refusal(Err(error)),
        }
    }

    /// Everything the dispatch checks found, as records.
    ///
    /// A blocker is an error whose route is the destination it named for
    /// itself; an advisory is a warning the run proceeds through. Both come
    /// from one report, so both expire together when the design, the plan or
    /// the bindings move — which is exactly what the report's own currency
    /// rule already said and what no surface but the report could state.
    pub fn publish_dispatch_diagnostics(&mut self, report: &PreflightReport, facts: SlotFacts) {
        let records = self.dispatch_records(report);
        self.publish_or_state_refusal(DiagnosticInputs::Dispatch, records, facts);
        self.withdraw_what_run_states();
    }

    /// The same records, decided against the dispatch inputs as they stood
    /// when the pass that found them began (`Self::dispatch_inputs_at_press`),
    /// so an edit made while the engine built the decks leaves them stale.
    pub fn publish_dispatch_diagnostics_against(
        &mut self,
        report: &PreflightReport,
        inputs_at_press: crate::product::ContentDigest,
    ) {
        let records = self.dispatch_records(report);
        let published =
            self.diagnostics
                .insert(inputs_at_press, DiagnosticInputs::Dispatch, records, None);
        self.state_refusal(published);
        self.withdraw_what_run_states();
    }

    /// State why the Netlist page's Generated netlist cannot be built, as Run
    /// states it, or withdraw it once it can: one Error finding for each
    /// cause, whose go-to is where that cause is mended.
    ///
    /// A cause Run's own check lists as it stands is not listed again: one
    /// cause, one finding. A refusal of inputs the design has moved on from
    /// is left to read stale until the page builds the inputs as they stand.
    pub fn publish_generated_netlist_refusal(&mut self, facts: SlotFacts) {
        let inputs = DiagnosticInputs::GeneratedNetlist;
        let causes = match &self.netlist_artifacts.generation_refusal {
            Some(crate::state::GenerationRefusal::Refused { input, causes }) => {
                if input.is_some()
                    && *input != self.netlist_artifacts.current_generation_input_digest
                {
                    return;
                }
                causes
                    .iter()
                    .filter(|cause| {
                        !self.states(&DiagnosticInputs::Dispatch, &cause.observed, facts)
                            && !self.states(
                                &DiagnosticInputs::DesignResolution,
                                &cause.observed,
                                facts,
                            )
                            && !matches!(
                                &cause.remedy,
                                Some(PreflightRemediation::VerilogAModule { bundle, module })
                                    if self.lists_errors_of_module(*bundle, module)
                            )
                    })
                    .collect::<Vec<_>>()
            }
            _ => Vec::new(),
        };
        if causes.is_empty() {
            if self.diagnostics.batch(&inputs).is_some() {
                self.withdraw_diagnostics(&inputs);
            }
            return;
        }
        if self.diagnostics.batch(&inputs).is_some_and(|batch| {
            batch
                .records
                .iter()
                .map(|record| &record.message)
                .eq(causes.iter().map(|cause| &cause.observed))
                && self.diagnostic_batch_standing(batch, facts).is_current()
        }) {
            return;
        }
        let project = self.workspace.content.project.id();
        let revision = self.workspace.content.project.revision().get();
        let keys = causes
            .iter()
            .map(|cause| {
                let (producer, family) = cause
                    .remedy
                    .as_ref()
                    .map_or((NETLIST_PRODUCER, "NETLIST"), remediation_producer);
                FindingKey::new(
                    producer,
                    screaming_code(family, "Cannot build"),
                    GENERATED_NETLIST_DOCUMENT,
                    cause
                        .remedy
                        .as_ref()
                        .map_or_else(String::new, remediation_key),
                )
            })
            .collect::<Vec<_>>();
        let canonicals = mint_canonical(&keys, revision, "generated-netlist");
        let records = causes
            .into_iter()
            .zip(keys)
            .zip(canonicals)
            .map(|((cause, key), canonical)| refused_record(project, key, canonical, cause))
            .collect();
        self.publish_or_state_refusal(inputs, records, facts);
    }

    /// The finding that says why the Generated netlist cannot be built: the
    /// Netlist page's, or Run's own where its check lists the cause. The first
    /// of them, for a build refused for several.
    #[must_use]
    pub fn generated_netlist_refusal_finding(&self) -> Option<uuid::Uuid> {
        let observed = &self
            .netlist_artifacts
            .generation_refusal
            .as_ref()?
            .causes()
            .first()?
            .observed;
        [
            DiagnosticInputs::GeneratedNetlist,
            DiagnosticInputs::DesignResolution,
            DiagnosticInputs::Dispatch,
        ]
        .iter()
        .filter_map(|inputs| self.diagnostics.batch(inputs))
        .flat_map(|batch| &batch.records)
        .find(|record| after_cause(observed, &record.message).is_some())
        .map(|record| record.canonical.diagnostic_id)
    }

    /// State why the configured design does not resolve, one finding for each
    /// of `causes`, or withdraw it once it does. It is said once, here: the
    /// panels that list what the design holds stay empty, and where Run's
    /// check states the same cause that finding stands for both.
    pub(in crate::workbench::app_state) fn publish_design_resolution(
        &mut self,
        mut causes: Vec<String>,
        facts: SlotFacts,
    ) {
        let inputs = DiagnosticInputs::DesignResolution;
        causes.retain(|cause| !self.states(&DiagnosticInputs::Dispatch, cause, facts));
        if causes.is_empty() {
            if self.diagnostics.batch(&inputs).is_some() {
                self.withdraw_diagnostics(&inputs);
            }
            return;
        }
        if self.diagnostics.batch(&inputs).is_some_and(|batch| {
            batch
                .records
                .iter()
                .map(|record| &record.message)
                .eq(&causes)
                && self.diagnostic_batch_standing(batch, facts).is_current()
        }) {
            return;
        }
        let project = self.workspace.content.project.id();
        let revision = self.workspace.content.project.revision().get();
        let keys = causes
            .iter()
            .map(|_| {
                FindingKey::new(
                    PREFLIGHT_PRODUCER,
                    screaming_code("RUN", "Design"),
                    DESIGN_RESOLUTION_DOCUMENT,
                    String::new(),
                )
            })
            .collect::<Vec<_>>();
        let canonicals = mint_canonical(&keys, revision, DESIGN_RESOLUTION_DOCUMENT);
        let root = self.workspace.content.simulation_root_reference();
        let subject = DiagnosticSubject::new(project, root.cell.clone()).in_cell_view(root);
        let records = causes
            .into_iter()
            .zip(keys)
            .zip(canonicals)
            .map(|((cause, key), canonical)| {
                DiagnosticRecord::new(canonical, DiagnosticLevel::Error, subject.clone(), cause)
                    .keyed(key)
            })
            .collect();
        self.publish_or_state_refusal(inputs, records, facts);
    }

    /// Let Run's check go once the run it let start has spent its report,
    /// where it found nothing. Findings are left to read stale; an empty check
    /// that read stale would say the design has changed when only the run has
    /// started, and Check Design's own findings still say how it stands.
    pub fn settle_spent_dispatch(&mut self) {
        let inputs = DiagnosticInputs::Dispatch;
        if self
            .diagnostics
            .batch(&inputs)
            .is_some_and(|batch| batch.records.is_empty())
        {
            self.withdraw_diagnostics(&inputs);
        }
    }

    /// Whether the findings of `inputs`, as they stand, state `observed`: in
    /// one finding, or in one for each of the causes it joins.
    fn states(&self, inputs: &DiagnosticInputs, observed: &str, facts: SlotFacts) -> bool {
        self.diagnostics.batch(inputs).is_some_and(|batch| {
            let mut unstated = observed;
            while let Some(rest) = batch
                .records
                .iter()
                .find_map(|record| after_cause(unstated, &record.message))
            {
                if rest.is_empty() {
                    return self.diagnostic_batch_standing(batch, facts).is_current();
                }
                unstated = rest;
            }
            false
        })
    }

    /// Withdraw what the Netlist page and an unresolved design state once
    /// Run's check lists every cause of it, so each cause is one finding.
    fn withdraw_what_run_states(&mut self) {
        for inputs in [
            DiagnosticInputs::GeneratedNetlist,
            DiagnosticInputs::DesignResolution,
        ] {
            let restated = self.diagnostics.batch(&inputs).is_some_and(|earlier| {
                self.diagnostics
                    .batch(&DiagnosticInputs::Dispatch)
                    .is_some_and(|dispatch| {
                        earlier.records.iter().all(|record| {
                            dispatch
                                .records
                                .iter()
                                .any(|run| run.message == record.message)
                        })
                    })
            });
            if restated {
                self.withdraw_diagnostics(&inputs);
            }
        }
    }

    fn dispatch_records(&self, report: &PreflightReport) -> Vec<DiagnosticRecord> {
        let project = self.workspace.content.project.id();
        let revision = report.project_revision;
        // A blocker is keyed by what it names as the thing to change, which
        // is the nearest a dispatch check comes to an object; two blockers
        // that name the same destination are told apart by the order the pass
        // reported them in. An advisory is keyed by what it says it is about,
        // so one that names no destination is not told apart from the others
        // by its place in the pass, which another pass need not keep.
        // The design-rule blocker stands for findings the design-rule
        // producer lists under their own identities, and a refused module's
        // for the errors its source lists; as a row of its own each would
        // state them a second time.
        let listed = |issue: &&PreflightIssue| match &issue.remediation {
            PreflightRemediation::DesignRuleErrors => false,
            PreflightRemediation::VerilogAModule { bundle, module } => {
                !self.lists_errors_of_module(*bundle, module)
            }
            _ => true,
        };
        let blocker_keys = report.blockers.iter().filter(listed).map(|issue| {
            let (producer, family) = remediation_producer(&issue.remediation);
            FindingKey::new(
                producer,
                screaming_code(family, &issue.check),
                DISPATCH_DOCUMENT,
                remediation_key(&issue.remediation),
            )
        });
        let advisory_keys = report.advisories.iter().map(|advisory| {
            let (kind, object) = &advisory.about;
            FindingKey::new(
                advisory
                    .remediation
                    .as_ref()
                    .map_or(PREFLIGHT_PRODUCER, |remediation| {
                        remediation_producer(remediation).0
                    }),
                ADVISORY_CODE,
                DISPATCH_DOCUMENT,
                format!("{kind}:{object}"),
            )
        });
        let keys: Vec<FindingKey> = blocker_keys.chain(advisory_keys).collect();
        let mut canonicals =
            mint_canonical(&keys, revision, &format!("dispatch:{revision}")).into_iter();
        let mut keys = keys.into_iter();
        let mut records = Vec::with_capacity(keys.len());
        for issue in report.blockers.iter().filter(listed) {
            if let (Some(key), Some(canonical)) = (keys.next(), canonicals.next()) {
                records.push(blocker_record(project, key, canonical, issue));
            }
        }
        for advisory in &report.advisories {
            if let (Some(key), Some(canonical)) = (keys.next(), canonicals.next()) {
                records.push(advisory_record(project, key, canonical, advisory));
            }
        }
        records
    }

    /// Publish, and say so in the Console if the store refuses.
    ///
    /// A refusal here is a defect in the producer — an identity minted twice,
    /// or inputs that cannot be digested — and it costs the reader the
    /// findings. Swallowing it would leave an empty Problems page as the only
    /// symptom of a bug in the thing that fills it.
    fn publish_or_state_refusal(
        &mut self,
        inputs: DiagnosticInputs,
        records: Vec<DiagnosticRecord>,
        facts: SlotFacts,
    ) {
        let published = self.publish_diagnostics(inputs, records, facts);
        self.state_refusal(published);
    }

    fn state_refusal(&mut self, published: Result<(), String>) {
        if let Err(error) = published {
            self.record(
                crate::diagnostics::LogSeverity::Warning,
                crate::diagnostics::LogSource::Studio,
                format!("Findings could not be recorded: {error}"),
            );
        }
    }
}

/// Where a run stands, for keying its failures: a plain run, or one member of
/// the campaign it belongs to.
///
/// A campaign's members are dispatched one after another and their outcomes
/// stand together, so each member is its own place; a plain run's outcome is
/// superseded by the next run's, so every plain run is the same place.
pub(super) fn run_scope(model: &Model, run_sequence: u64) -> String {
    model
        .simulation
        .retained
        .run_by_sequence(run_sequence)
        .and_then(|run| run.campaign_membership())
        .map_or_else(
            || RUN_DOCUMENT.to_owned(),
            |membership| member_scope(membership.member_index()),
        )
}

/// The place one campaign member stands in, whether it ran or was refused.
fn member_scope(member_index: u32) -> String {
    format!("{RUN_DOCUMENT}/member-{member_index}")
}

/// A stable key of the destination a dispatch finding names.
///
/// A deck line is left out: it is a position in a generated deck, which moves
/// with every edit upstream of it, and the finding is about the deck. An
/// analysis is kept: its instance identity survives every edit to it, and two
/// analyses that fail the same check are two findings, not one told apart by
/// the order they were reported in.
fn remediation_key(remediation: &PreflightRemediation) -> String {
    match remediation {
        PreflightRemediation::DesignChecks | PreflightRemediation::DesignRuleErrors => {
            "design-checks".to_owned()
        }
        PreflightRemediation::VerilogAModule { bundle, module } => {
            format!("veriloga-module:{bundle}:{module}")
        }
        PreflightRemediation::SimulationPlan { analysis: None } => "simulation-plan".to_owned(),
        PreflightRemediation::SimulationPlan {
            analysis: Some(analysis),
        } => format!("simulation-plan:{analysis}"),
        PreflightRemediation::AnalysisField { analysis, field } => {
            format!("analysis-field:{analysis}:{field}")
        }
        PreflightRemediation::ConnectRules => "connect-rules".to_owned(),
        PreflightRemediation::TestStimuli => "test-stimuli".to_owned(),
        PreflightRemediation::SoaLimits => "soa-limits".to_owned(),
        PreflightRemediation::DropTestStimulus { source } => format!(
            "test-stimulus:{}#{}",
            source.cell_view.key().to_ascii_lowercase(),
            source.component
        ),
        PreflightRemediation::NetlistSource { .. } => "netlist-source".to_owned(),
        PreflightRemediation::RuleSetup => "rule-setup".to_owned(),
        PreflightRemediation::Specification { measurement: None } => {
            "specification-acceptance".to_owned()
        }
        PreflightRemediation::Specification {
            measurement: Some(measurement),
        } => format!("specification:{}", measurement.to_ascii_lowercase()),
        PreflightRemediation::SavedOutput { name } => format!(
            "saved-output:{}",
            name.as_deref().unwrap_or_default().to_ascii_lowercase()
        ),
        PreflightRemediation::RunSet { dimension, .. } => {
            format!("run-set:{}", dimension.as_deref().unwrap_or_default())
        }
        PreflightRemediation::PlanModels { library } => format!(
            "plan-models:{}",
            library.as_deref().unwrap_or_default().to_ascii_lowercase()
        ),
        // The drawn object, in the view that draws it: two engine refusals
        // about one net are one place, wherever the deck spelled it.
        PreflightRemediation::Drawing { cell_view, object } => match object {
            DrawnObject::Component { id, .. } | DrawnObject::UnwrittenPart { id, .. } => {
                format!("drawing:{}:component:{id}", cell_view.key())
            }
            DrawnObject::Net { name, .. } => format!(
                "drawing:{}:net:{}",
                cell_view.key(),
                name.to_ascii_lowercase()
            ),
            DrawnObject::Note { id, line } => {
                format!("drawing:{}:note:{id}:{line}", cell_view.key())
            }
        },
    }
}

/// A finding that the Generated netlist cannot be built for `cause`.
fn refused_record(
    project: crate::product::ProjectId,
    key: FindingKey,
    canonical: CanonicalDiagnosticMetadata,
    cause: &crate::state::RefusedCause,
) -> DiagnosticRecord {
    let remedy = cause.remedy.as_ref();
    let subject = DiagnosticSubject::new(
        project,
        remedy.map_or_else(|| "Generated netlist".to_owned(), remediation_subject),
    );
    // Located where it points: the drawing that holds the part, net or
    // note that cannot be netlisted, else the Generated netlist itself.
    let subject = match remedy {
        Some(PreflightRemediation::Drawing { cell_view, .. }) => {
            subject.in_cell_view(cell_view.clone())
        }
        _ => subject.on_source_line(Some("Generated netlist".to_owned())),
    };
    DiagnosticRecord::new(
        canonical,
        DiagnosticLevel::Error,
        subject,
        cause.observed.clone(),
    )
    .keyed(key)
    .with_details(cause.required.clone().unwrap_or_default())
    .with_route(remedy.cloned().map(DiagnosticRoute::Repair))
}

fn blocker_record(
    project: crate::product::ProjectId,
    key: FindingKey,
    canonical: CanonicalDiagnosticMetadata,
    issue: &PreflightIssue,
) -> DiagnosticRecord {
    let subject = DiagnosticSubject::new(project, remediation_subject(&issue.remediation));
    let subject = match &issue.remediation {
        PreflightRemediation::Drawing { cell_view, .. } => subject.in_cell_view(cell_view.clone()),
        _ => subject,
    };
    DiagnosticRecord::new(
        canonical,
        DiagnosticLevel::Error,
        subject,
        issue.observed.clone(),
    )
    .keyed(key)
    .with_details(issue.required.clone().unwrap_or_default())
    .with_route(Some(DiagnosticRoute::Repair(issue.remediation.clone())))
}

fn advisory_record(
    project: crate::product::ProjectId,
    key: FindingKey,
    canonical: CanonicalDiagnosticMetadata,
    advisory: &PreflightAdvisory,
) -> DiagnosticRecord {
    let remediation = advisory.remediation.as_ref();
    DiagnosticRecord::new(
        canonical,
        DiagnosticLevel::Warning,
        DiagnosticSubject::new(
            project,
            remediation.map_or_else(|| "Check".to_owned(), remediation_subject),
        ),
        advisory.message.clone(),
    )
    .keyed(key)
    .with_route(remediation.map(|remediation| DiagnosticRoute::Repair(remediation.clone())))
}

/// Who reported a dispatch finding, and the family its rule code belongs to.
///
/// A dispatch blocker is not always the dispatch checks' own finding: a
/// corner with no section is the model bindings' finding and a deck that
/// will not parse is the generator's. Naming the real producer is what lets
/// the grid group by it and the rule deck address it.
const fn remediation_producer(remediation: &PreflightRemediation) -> (&'static str, &'static str) {
    match remediation {
        PreflightRemediation::PlanModels { .. } => (MODEL_BINDING_PRODUCER, "MODEL"),
        PreflightRemediation::NetlistSource { .. }
        | PreflightRemediation::Drawing {
            object: DrawnObject::Note { .. } | DrawnObject::UnwrittenPart { .. },
            ..
        } => (NETLIST_PRODUCER, "NETLIST"),
        // The engine's refusal, whose remedy is one of the plan's options.
        PreflightRemediation::Drawing { .. } | PreflightRemediation::ConnectRules => {
            (ENGINE_PRODUCER, "ENGINE")
        }
        PreflightRemediation::DesignChecks
        | PreflightRemediation::DesignRuleErrors
        | PreflightRemediation::VerilogAModule { .. }
        | PreflightRemediation::TestStimuli
        | PreflightRemediation::DropTestStimulus { .. }
        | PreflightRemediation::SoaLimits
        | PreflightRemediation::SimulationPlan { .. }
        | PreflightRemediation::AnalysisField { .. }
        | PreflightRemediation::RuleSetup
        | PreflightRemediation::Specification { .. }
        | PreflightRemediation::SavedOutput { .. }
        | PreflightRemediation::RunSet { .. } => (PREFLIGHT_PRODUCER, "RUN"),
    }
}

/// The object a dispatch finding is about, which for a dispatch finding is
/// the thing that has to change.
fn remediation_subject(remediation: &PreflightRemediation) -> String {
    match remediation {
        PreflightRemediation::DesignChecks | PreflightRemediation::DesignRuleErrors => {
            "Design checks".to_owned()
        }
        PreflightRemediation::VerilogAModule { module, .. } => module.clone(),
        PreflightRemediation::SimulationPlan { .. }
        | PreflightRemediation::AnalysisField { .. } => "Analyses".to_owned(),
        PreflightRemediation::ConnectRules => "Connect rules".to_owned(),
        PreflightRemediation::TestStimuli | PreflightRemediation::DropTestStimulus { .. } => {
            "Stimuli".to_owned()
        }
        PreflightRemediation::SoaLimits => "Safe operating area limits".to_owned(),
        PreflightRemediation::NetlistSource { line: Some(line) } => {
            format!("Generated netlist · line {line}")
        }
        PreflightRemediation::NetlistSource { line: None } => "Generated netlist".to_owned(),
        PreflightRemediation::RuleSetup => "Rule deck".to_owned(),
        PreflightRemediation::Drawing {
            object: DrawnObject::Note { line, .. },
            ..
        } => format!("SPICE directive · line {line}"),
        PreflightRemediation::Drawing { object, .. } => object.name().to_owned(),
        PreflightRemediation::Specification {
            measurement: Some(measurement),
        } => format!("Specification {measurement}"),
        PreflightRemediation::Specification { measurement: None } => {
            "Specification acceptance".to_owned()
        }
        PreflightRemediation::SavedOutput { name: Some(name) } => format!("Output {name}"),
        PreflightRemediation::SavedOutput { name: None } => "Outputs".to_owned(),
        PreflightRemediation::RunSet {
            dimension: Some(_), ..
        } => "Corners & sweeps".to_owned(),
        PreflightRemediation::RunSet { mode, .. } => mode.label().to_owned(),
        PreflightRemediation::PlanModels {
            library: Some(library),
        } => library.clone(),
        PreflightRemediation::PlanModels { library: None } => "Models".to_owned(),
    }
}

/// A rule code from a label a human wrote: `Model bindings` in the `MODEL`
/// family becomes `MODEL-MODEL-BINDINGS`.
///
/// Derived rather than authored beside each check so a new check cannot ship
/// without a code, and stable because the labels are authored constants.
pub fn screaming_code(family: &str, label: &str) -> String {
    let mut code = String::with_capacity(family.len() + label.len() + 1);
    code.push_str(family);
    let mut separated = true;
    for character in label.chars() {
        if character.is_ascii_alphanumeric() {
            if separated {
                code.push('-');
                separated = false;
            }
            code.push(character.to_ascii_uppercase());
        } else {
            separated = true;
        }
    }
    code
}

/// What follows `cause` in `observed`, a sentence that opens with it and joins
/// any others to it with semicolons, or `None` where it opens with another.
fn after_cause<'a>(observed: &'a str, cause: &str) -> Option<&'a str> {
    let rest = observed.strip_prefix(cause).filter(|_| !cause.is_empty())?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix("; ").filter(|rest| !rest.is_empty())
    }
}
