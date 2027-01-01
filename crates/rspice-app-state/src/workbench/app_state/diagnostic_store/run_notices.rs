//! What a run raised and went on past, as records beside its failures.
//!
//! The engine states each advisory in the Console as it happens, and the
//! Console keeps that prose: it is the run's transcript. These records are
//! the other statement, the one an engineer signs off against: a clamped
//! parameter, a convergence aid, a held timestep, time points accepted past
//! the truncation-error tolerance, a measurement that never triggered. Each
//! is one record per condition for the whole run, however
//! many analyses, sweep points or Monte Carlo trials raised it, and it says
//! where it was raised.
//!
//! The records stand in the run's own batch, so they live and die with its
//! failures: the next run of the design supersedes them, and an edit to the
//! design the run was dispatched against makes them stale rather than gone.

use std::collections::HashSet;
use std::hash::Hash;

use rspice_core::ContinuationAid;
use rspice_core::notice::{
    BoundarySupplyKind, EngineNotice, ParameterReplacement, ParameterScope, RecordedNotice,
    held_capacitors_message, microstrip_formulas_message, microstrip_transient_model_message,
    nport_below_data_message, nport_fit_message, nport_no_noise_message, nport_passive_message,
    overlapping_corners_message,
};
use rspice_results::convergence_quality::TransientConvergenceEvidence;
use rspice_results::number_format::grouped_count;
use rspice_simulation_contract::design_configuration::PlanDesign;

use crate::quantity::engineering::{EngineeringPrecision, format_engineering_display_with};
use crate::state::PreflightRemediation;
use crate::state::{CellViewRef, InstancePath, ResultsStorageStop};

use super::super::model::{Model, SlotFacts};
use super::{
    DiagnosticInputs, DiagnosticLevel, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject,
    FindingKey, mint_canonical,
};

/// A model replaced a parameter it could not evaluate.
const MODEL_PRODUCER: &str = "rspice.engine.model";
/// An operating-point solve needed an aid. The same producer the run's
/// convergence failures are reported under.
const CONVERGENCE_PRODUCER: &str = "rspice.engine.convergence";
/// The transient stepper.
const TIMESTEP_PRODUCER: &str = "rspice.engine.timestep";
/// The run's `.MEASURE` evaluation.
const MEASURE_PRODUCER: &str = "rspice.engine.measure";
/// The converters the build inserts on mixed boundaries.
const BOUNDARY_PRODUCER: &str = "rspice.engine.boundary";
/// The engine's own build of the deck it solves.
const ELABORATION_PRODUCER: &str = "rspice.engine.elaboration";
/// The store a run writes its results to, and the waveforms that read it.
const RESULTS_PRODUCER: &str = "rspice.results.store";
/// The converter code models, at the samples they take.
const CONVERTER_PRODUCER: &str = "rspice.engine.converter";

pub const PARAMETER_CODE: &str = "MODEL-PARAMETER-CLAMPED";
pub const AID_CODE: &str = "RUN-CONVERGENCE-AID";
const TIMESTEP_CODE: &str = "RUN-TIMESTEP-FLOOR";
pub const TRUNCATION_CODE: &str = "RUN-TRUNCATION-EXCEEDED";
pub const MEASURE_CODE: &str = "RUN-MEASURE-FAILED";
const SUPPLY_INFERRED_CODE: &str = "RUN-BOUNDARY-SUPPLY-INFERRED";
pub const SUPPLY_DEFAULTED_CODE: &str = "RUN-BOUNDARY-SUPPLY-DEFAULTED";
const SUPPLY_TEMPLATE_CODE: &str = "RUN-BOUNDARY-SUPPLY-TEMPLATE-STATIC";
const DC_INDUCTOR_LOOP_CODE: &str = "RUN-DC-INDUCTOR-LOOP";
const HELD_CAPACITORS_CODE: &str = "RUN-IC-HELD-CAPACITORS";
const OVERLAPPING_CORNERS_CODE: &str = "RUN-PWL-OVERLAPPING-CORNERS";
pub const STORAGE_FULL_CODE: &str = "RUN-RESULTS-STORAGE-FULL";
pub const STORAGE_BUDGET_CODE: &str = "RUN-RESULTS-STORAGE-BUDGET";
pub const COLUMN_UNREADABLE_CODE: &str = "RUN-RESULTS-COLUMN-UNREADABLE";
pub const CONVERTER_REFERENCE_CODE: &str = "RUN-CONVERTER-REFERENCE";
const DEFAULT_INTERFACES_CODE: &str = "RUN-PSPICE-DEFAULT-INTERFACES";
pub const NPORT_FIT_CODE: &str = "RUN-NPORT-FIT";
pub const NPORT_PASSIVE_CODE: &str = "RUN-NPORT-PASSIVE";
pub const NPORT_BELOW_DATA_CODE: &str = "MODEL-NPORT-BELOW-DATA";
pub const NPORT_NO_NOISE_CODE: &str = "MODEL-NPORT-NO-NOISE";
const MICROSTRIP_FORMULAS_CODE: &str = "MODEL-MICROSTRIP-FORMULAS";
const MICROSTRIP_TRANSIENT_MODEL_CODE: &str = "MODEL-MICROSTRIP-TRANSIENT";

/// Every rule code a notice record carries, which is what tells a notice
/// from a failure in the batch they share.
const NOTICE_CODES: [&str; 22] = [
    PARAMETER_CODE,
    AID_CODE,
    TIMESTEP_CODE,
    TRUNCATION_CODE,
    MEASURE_CODE,
    SUPPLY_INFERRED_CODE,
    SUPPLY_DEFAULTED_CODE,
    SUPPLY_TEMPLATE_CODE,
    DC_INDUCTOR_LOOP_CODE,
    HELD_CAPACITORS_CODE,
    OVERLAPPING_CORNERS_CODE,
    STORAGE_FULL_CODE,
    STORAGE_BUDGET_CODE,
    COLUMN_UNREADABLE_CODE,
    CONVERTER_REFERENCE_CODE,
    DEFAULT_INTERFACES_CODE,
    NPORT_FIT_CODE,
    NPORT_PASSIVE_CODE,
    NPORT_BELOW_DATA_CODE,
    NPORT_NO_NOISE_CODE,
    MICROSTRIP_FORMULAS_CODE,
    MICROSTRIP_TRANSIENT_MODEL_CODE,
];

/// The analyses, or the sweep points, one record names. Past this many, it
/// counts.
const MAX_NAMED: usize = 8;

/// One thing an analysis of a run raised, as the run's batch keeps it.
#[derive(Debug, Clone)]
pub(crate) enum RunNotice {
    Engine(RecordedNotice),
    /// Transient time points the stepper accepted although they failed the
    /// local truncation-error test, and the first time it did.
    TruncationExceeded {
        points: u64,
        first_time: Option<f64>,
    },
    /// A `.MEASURE` that produced no value, in the engine's words.
    MeasureFailed {
        name: String,
        reason: String,
        /// The analysis it measures, without the member of a family that
        /// analysis was solved at.
        analysis: String,
    },
    /// The volume holding the run's results store filled, or the run's
    /// results reached its plan's storage budget: the transient stopped there
    /// and kept the rows it had written.
    StorageFull(ResultsStorageStop),
    /// Samples the run keeps in its results store `store` that could not be
    /// read: those of `signal`, or of its analysis' x axis, which every curve
    /// of the analysis is drawn on.
    SamplesUnreadable {
        signal: Option<String>,
        store: String,
        cause: String,
    },
}

/// One thing an analysis of a run raised, and where the run's log states it.
#[derive(Debug, Clone)]
pub(super) struct RunNoticeFact {
    analysis: String,
    notice: RunNotice,
    /// The line of the run's log that states it, by its position there, where
    /// one does.
    line: Option<usize>,
}

/// Everything one run's analyses raised, in the order they reported it.
pub(super) type RunNoticeFacts = Vec<RunNoticeFact>;

/// Which drawn component the engine named: the occurrence it was solved in,
/// the cell view that draws it, and the component.
///
/// Not where it is: the component was found in the projected design, which
/// lays each sheet a stride along, so its position there is not where any
/// sheet draws it. The route asks the drawing itself.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawnElement {
    pub occurrence: InstancePath,
    pub cell_view: CellViewRef,
    pub component: u64,
    pub name: String,
}

impl DrawnElement {
    /// The component as the reader finds it in the design: `M1` at the root,
    /// `/amp/M1` inside an occurrence. A master placed twice draws one `M1`
    /// that is solved twice, and the two are different conditions.
    fn path(&self) -> String {
        if self.occurrence.is_root() {
            self.name.clone()
        } else {
            format!("{}/{}", self.occurrence, self.name)
        }
    }
}

/// One condition, gathered over every analysis and point that raised it.
struct Gathered<'a> {
    key: FindingKey,
    first: &'a RunNotice,
    occurrences: usize,
    /// By name.
    analyses: Named<String>,
    /// By the identity each analysis's record gives a point.
    points: Named<u64>,
    /// The signals whose samples could not be read.
    signals: Named<String>,
    /// Whether an analysis' x axis could not be read.
    axis_unread: bool,
    /// The line of the run's log that states it: the first that did.
    line: Option<usize>,
}

/// A short list of names and how many more there were.
///
/// Every distinct one is held by what identifies it, so one that two
/// analyses raised is counted once, whether both name it, one names it and
/// the other only counts it, or both only count it.
struct Named<K> {
    names: Vec<String>,
    /// Every one, the named among them.
    every: HashSet<K>,
}

impl<K> Default for Named<K> {
    fn default() -> Self {
        Self {
            names: Vec::new(),
            every: HashSet::new(),
        }
    }
}

impl<K: Eq + Hash> Named<K> {
    /// Name `name` if it is among the first few.
    fn name(&mut self, name: &str) {
        if self.names.len() < MAX_NAMED && !self.names.iter().any(|named| named == name) {
            self.names.push(name.to_owned());
        }
    }

    fn sentence(&self) -> String {
        let mut text = self.names.join(", ");
        let more = self.every.len().saturating_sub(self.names.len());
        if more > 0 {
            text.push_str(&format!(" and {more} more"));
        }
        text
    }
}

impl Named<String> {
    fn add(&mut self, name: &str) {
        self.name(name);
        self.every.insert(name.to_owned());
    }
}

impl Named<u64> {
    /// The points one analysis's record names, and every point it was
    /// raised at, the named among them.
    fn add(&mut self, named: &[String], identities: &[u64]) {
        for name in named {
            self.name(name);
        }
        self.every.extend(identities);
    }
}

impl Model {
    /// Record what one analysis of a run raised and went on past.
    ///
    /// Called for every analysis the run reports, completed or failed: a
    /// clamp is part of the account of a failure too. The run's batch is then
    /// rebuilt from everything its analyses have raised so far, so a clamp
    /// the second analysis raises again is counted on the first one's record
    /// rather than listed twice.
    ///
    /// Each notice comes with the position in the run's log of the line
    /// that stated it, where the log kept one. `transient` is the convergence
    /// evidence of the transient this analysis solved, where it solved one,
    /// with the run's line that says it accepted points past its truncation
    /// tolerance; `failed_measurements` its `.MEASURE` results, of which only
    /// those that produced no value are kept. A measurement's failure is
    /// stated in no line of the log.
    pub fn publish_run_notices(
        &mut self,
        analysis: &str,
        notices: Vec<(RecordedNotice, Option<usize>)>,
        transient: Option<(&TransientConvergenceEvidence, Option<usize>)>,
        failed_measurements: &[rspice_core::MeasureResult],
        run_sequence: u64,
        facts: SlotFacts,
    ) {
        let raised: Vec<(RunNotice, Option<usize>)> = notices
            .into_iter()
            .map(|(notice, line)| (RunNotice::Engine(notice), line))
            .chain(transient.and_then(|(evidence, line)| {
                truncation_exceeded(evidence).map(|notice| (notice, line))
            }))
            .chain(failed_measurements.iter().filter_map(|measure| {
                measure.error.as_ref().map(|reason| {
                    let failed = RunNotice::MeasureFailed {
                        name: measure.name.clone(),
                        reason: reason.clone(),
                        analysis: without_member(analysis).to_owned(),
                    };
                    (failed, None)
                })
            }))
            .collect();
        self.raise_run_notices(analysis, raised, run_sequence, facts);
    }

    /// Record that the volume holding the run's results store filled, or the
    /// run's results reached its plan's storage budget, and stopped
    /// `stop.analysis`, keeping the rows it had written.
    pub fn publish_results_storage_stop(
        &mut self,
        stop: &ResultsStorageStop,
        run_sequence: u64,
        facts: SlotFacts,
    ) {
        let raised = vec![(RunNotice::StorageFull(stop.clone()), None)];
        self.raise_run_notices(&stop.analysis, raised, run_sequence, facts);
    }

    /// Record that the stored samples of `signal`, or without one of the x
    /// axis of `analysis`, could not be read, in the store's words. One
    /// finding a store: what else of it cannot be read joins the first.
    /// Returns whether Problems holds the finding.
    pub fn publish_unreadable_samples(
        &mut self,
        analysis: &str,
        signal: Option<&str>,
        failure: &rspice_results::waveform::ColumnReadFailure,
        run_sequence: u64,
        facts: SlotFacts,
    ) -> bool {
        let raised = vec![(
            RunNotice::SamplesUnreadable {
                signal: signal.map(str::to_owned),
                store: failure.store.clone(),
                cause: failure.cause.clone(),
            },
            None,
        )];
        self.raise_run_notices(analysis, raised, run_sequence, facts);
        self.diagnostics
            .batch(&DiagnosticInputs::Run { run_sequence })
            .is_some_and(|batch| {
                batch
                    .records
                    .iter()
                    .any(|record| record.canonical.code.as_ref() == COLUMN_UNREADABLE_CODE)
            })
    }

    /// What the last run that fitted `component`'s Touchstone file made of
    /// it: its model's poles, its largest difference from the file as a share
    /// of the file's value, and where that is, in hertz. A block placed in
    /// several occurrences gives the first one's.
    #[must_use]
    pub fn last_nport_fit(
        &self,
        component: &rspice_design::schematic::component::Component,
    ) -> Option<(usize, f64, f64)> {
        let name = component.engine_element_name();
        self.diagnostics
            .run_notices
            .iter()
            .max_by_key(|(run, _)| **run)
            .and_then(|(_, facts)| {
                facts.iter().rev().find_map(|fact| match &fact.notice {
                    RunNotice::Engine(recorded) => match &recorded.notice {
                        EngineNotice::NPortFit {
                            element,
                            poles,
                            difference,
                            frequency_hz,
                            ..
                        } if element
                            .rsplit('.')
                            .next()
                            .is_some_and(|last| last.eq_ignore_ascii_case(&name)) =>
                        {
                            Some((*poles, *difference, *frequency_hz))
                        }
                        _ => None,
                    },
                    _ => None,
                })
            })
    }

    fn raise_run_notices(
        &mut self,
        analysis: &str,
        raised: Vec<(RunNotice, Option<usize>)>,
        run_sequence: u64,
        facts: SlotFacts,
    ) {
        if raised.is_empty() {
            return;
        }
        let retained = &self.simulation.retained.runs;
        self.diagnostics
            .run_notices
            .retain(|run, _| *run == run_sequence || retained.iter().any(|kept| kept.id == *run));
        self.diagnostics
            .run_notices
            .entry(run_sequence)
            .or_default()
            .extend(raised.into_iter().map(|(notice, line)| RunNoticeFact {
                analysis: analysis.to_owned(),
                notice,
                line,
            }));
        self.republish_run_notices(run_sequence, facts);
    }

    fn republish_run_notices(&mut self, run_sequence: u64, slot_facts: SlotFacts) {
        let Some(facts) = self.diagnostics.run_notices.get(&run_sequence) else {
            return;
        };
        let scope = super::producers::run_scope(self, run_sequence);
        let gathered = gather(facts, &scope);
        let keys: Vec<FindingKey> = gathered
            .iter()
            .map(|condition| condition.key.clone())
            .collect();
        let canonicals =
            mint_canonical(&keys, run_sequence, &format!("run:{run_sequence}:notices"));
        let manual_deck = self
            .simulation
            .retained
            .run_by_sequence(run_sequence)
            .and_then(|run| run.prepared_receipt())
            .is_some_and(|receipt| {
                receipt.source_domain()
                    == rspice_results::provenance::AnalysisResultSourceDomain::ManualDeck
            });
        let project = self.workspace.content.project.id();
        // The run's own test says which drawing its elements are on, not the
        // test that is open.
        let setup = self
            .simulation
            .retained
            .run_by_sequence(run_sequence)
            .and_then(|run| self.run_setup(run.run_id).ok());
        let design = setup.as_ref().map_or_else(
            || self.sim_setup.design(),
            |(_, setup)| setup.document.design(),
        );
        let notice_records: Vec<DiagnosticRecord> = gathered
            .iter()
            .zip(canonicals)
            .map(|(condition, canonical)| {
                self.notice_record(
                    project,
                    condition,
                    canonical,
                    (!manual_deck).then_some(design),
                )
                .with_log_place(
                    condition
                        .line
                        .map(|line| super::RunLogPlace { run_sequence, line }),
                )
            })
            .collect();

        let inputs = DiagnosticInputs::Run { run_sequence };
        let opened = self.diagnostics.batch(&inputs);
        let dispatched = opened
            .map(|batch| batch.input_digest)
            .or_else(|| self.diagnostics.run_baselines.get(&run_sequence).copied());
        // The run's failures stand as they were reported; only the notices
        // are rebuilt.
        let mut records: Vec<DiagnosticRecord> = opened
            .map(|batch| {
                batch
                    .records
                    .iter()
                    .filter(|record| !is_notice(record))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        records.extend(notice_records);
        let published = match dispatched {
            Some(digest) => self.diagnostics.insert(digest, inputs, records, None),
            None => self.publish_diagnostics(inputs, records, slot_facts),
        };
        if let Err(error) = published {
            self.record(
                crate::diagnostics::LogSeverity::Warning,
                crate::diagnostics::LogSource::Studio,
                format!("Findings could not be recorded: {error}"),
            );
        }
    }

    fn notice_record(
        &self,
        project: crate::product::ProjectId,
        condition: &Gathered<'_>,
        canonical: rspice_vocabulary::diagnostics::CanonicalDiagnosticMetadata,
        design: Option<PlanDesign<'_>>,
    ) -> DiagnosticRecord {
        // A manual deck is not the drawing, so nothing it names is looked
        // for there; its notices are repaired in the deck.
        let manual_deck = design.is_none();
        let deck = || DiagnosticRoute::Repair(PreflightRemediation::NetlistSource { line: None });
        let plan = || {
            if manual_deck {
                deck()
            } else {
                DiagnosticRoute::Repair(PreflightRemediation::SimulationPlan { analysis: None })
            }
        };
        let locate = |element: Option<&str>| {
            element
                .zip(design)
                .and_then(|(element, design)| self.locate_engine_element(design, element))
        };
        let (level, object, located, message, fallback) = match condition.first {
            RunNotice::Engine(recorded) => match &recorded.notice {
                EngineNotice::ParameterReplaced(replacement) => {
                    let located = locate(replacement.element.as_deref());
                    let object = match replacement.scope {
                        ParameterScope::Model => format!(
                            "model {}",
                            replacement.model.as_deref().unwrap_or(&replacement.family)
                        ),
                        ParameterScope::Instance => located.as_ref().map_or_else(
                            || replacement.element.clone().unwrap_or_default(),
                            DrawnElement::path,
                        ),
                    };
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (
                        DiagnosticLevel::Warning,
                        object,
                        located,
                        replacement_message(replacement),
                        fallback,
                    )
                }
                EngineNotice::ConvergenceAid(aid) => (
                    DiagnosticLevel::Info,
                    condition.analyses.sentence(),
                    None,
                    format!(
                        "The operating point converged only with {}; the direct solve did not",
                        aid_name(*aid)
                    ),
                    Some(plan()),
                ),
                EngineNotice::TimestepFloor(floor) => {
                    let located = locate(floor.element.as_deref());
                    let object = located.as_ref().map_or_else(
                        || {
                            floor
                                .element
                                .clone()
                                .unwrap_or_else(|| condition.analyses.sentence())
                        },
                        DrawnElement::path,
                    );
                    (
                        DiagnosticLevel::Warning,
                        object,
                        located,
                        format!(
                            "The transient step was held at its minimum, {}s, near t = {}s by \
                             scheduled activations",
                            engineering(floor.floor),
                            engineering(floor.time)
                        ),
                        Some(plan()),
                    )
                }
                EngineNotice::BoundarySupply {
                    boundary,
                    kind,
                    level,
                    from,
                } => (
                    match kind {
                        BoundarySupplyKind::TemplateStatic => DiagnosticLevel::Info,
                        _ => DiagnosticLevel::Warning,
                    },
                    boundary.clone(),
                    None,
                    boundary_supply_message(boundary, *kind, *level, from.as_deref()),
                    Some(plan()),
                ),
                EngineNotice::DcInductorLoop {
                    inductors,
                    resistance,
                } => {
                    let located = locate(inductors.first().map(String::as_str));
                    let names = inductors.join(", ");
                    let message = if inductors.len() == 1 {
                        format!(
                            "Inductor {names} closes a loop of fixed DC voltages, so the DC \
                             operating point treats it as {resistance:e} ohm, as QSPICE does"
                        )
                    } else {
                        format!(
                            "Inductors {names} close a loop of fixed DC voltages, so the DC \
                             operating point treats them as {resistance:e} ohm, as QSPICE does"
                        )
                    };
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (DiagnosticLevel::Warning, names, located, message, fallback)
                }
                EngineNotice::HeldCapacitors {
                    capacitors,
                    nodes,
                    initial_voltages,
                } => {
                    let located = locate(capacitors.first().map(String::as_str));
                    let capacitor_names: Vec<&str> =
                        capacitors.iter().map(String::as_str).collect();
                    let node_names: Vec<&str> = nodes.iter().map(String::as_str).collect();
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (
                        DiagnosticLevel::Warning,
                        capacitor_names.join(", "),
                        located,
                        held_capacitors_message(&capacitor_names, &node_names, *initial_voltages),
                        fallback,
                    )
                }
                EngineNotice::OverlappingCorners {
                    element,
                    input_domain,
                    from,
                    to,
                } => {
                    let located = locate(Some(element));
                    let object = located
                        .as_ref()
                        .map_or_else(|| element.clone(), DrawnElement::path);
                    let message = overlapping_corners_message(&object, *input_domain, *from, *to);
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (DiagnosticLevel::Warning, object, located, message, fallback)
                }
                EngineNotice::MicrostripFormulas { element, choice } => {
                    let located = locate(Some(element));
                    let object = located
                        .as_ref()
                        .map_or_else(|| element.clone(), DrawnElement::path);
                    let message = microstrip_formulas_message(&object, choice);
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (DiagnosticLevel::Warning, object, located, message, fallback)
                }
                EngineNotice::MicrostripTransientModel { element } => {
                    let located = locate(Some(element));
                    let object = located
                        .as_ref()
                        .map_or_else(|| element.clone(), DrawnElement::path);
                    let message = microstrip_transient_model_message(&object);
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (DiagnosticLevel::Warning, object, located, message, fallback)
                }
                EngineNotice::ConverterReference { element, time } => {
                    let located = locate(Some(element));
                    let object = located
                        .as_ref()
                        .map_or_else(|| element.clone(), DrawnElement::path);
                    let message = format!(
                        "{object} sampled with REF+ at or below REF- at {}, so its word clamped \
                         and OVR went high",
                        with_unit(*time, "s")
                    );
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (DiagnosticLevel::Warning, object, located, message, fallback)
                }
                EngineNotice::DefaultInterfaces {
                    devices,
                    missing,
                    unnamed,
                } => {
                    let located = locate(devices.first().map(String::as_str));
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (
                        DiagnosticLevel::Info,
                        devices.join(", "),
                        located,
                        default_interfaces_message(missing, unnamed),
                        fallback,
                    )
                }
                EngineNotice::NPortFit {
                    element,
                    file,
                    poles,
                    order_set,
                    difference,
                    tolerance,
                    frequency_hz,
                } => {
                    let located = locate(Some(element));
                    let object = located
                        .as_ref()
                        .map_or_else(|| element.clone(), DrawnElement::path);
                    let message = nport_fit_message(
                        file,
                        *poles,
                        *order_set,
                        *difference,
                        *tolerance,
                        *frequency_hz,
                    );
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (DiagnosticLevel::Warning, object, located, message, fallback)
                }
                EngineNotice::NPortPassive {
                    element,
                    file,
                    outcome,
                } => {
                    let located = locate(Some(element));
                    let object = located
                        .as_ref()
                        .map_or_else(|| element.clone(), DrawnElement::path);
                    // A change the tolerance covers costs the reader nothing.
                    let level = if outcome.within_tolerance() {
                        DiagnosticLevel::Info
                    } else {
                        DiagnosticLevel::Warning
                    };
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (
                        level,
                        object,
                        located,
                        nport_passive_message(file, *outcome),
                        fallback,
                    )
                }
                EngineNotice::NPortBelowData {
                    element,
                    file,
                    lowest_hz,
                    unwrapped,
                } => {
                    let located = locate(Some(element));
                    let object = located
                        .as_ref()
                        .map_or_else(|| element.clone(), DrawnElement::path);
                    let message = nport_below_data_message(file, *lowest_hz, *unwrapped);
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (DiagnosticLevel::Info, object, located, message, fallback)
                }
                EngineNotice::NPortNoNoise { element, file } => {
                    let located = locate(Some(element));
                    let object = located
                        .as_ref()
                        .map_or_else(|| element.clone(), DrawnElement::path);
                    let message = nport_no_noise_message(file, &object);
                    let fallback = if manual_deck { Some(deck()) } else { None };
                    (DiagnosticLevel::Info, object, located, message, fallback)
                }
            },
            RunNotice::TruncationExceeded { first_time, .. } => (
                DiagnosticLevel::Warning,
                condition.analyses.sentence(),
                None,
                match first_time {
                    Some(time) => format!(
                        "Time points were accepted past the local truncation-error tolerance, \
                         the first near t = {}s",
                        engineering(*time)
                    ),
                    None => "Time points were accepted past the local truncation-error tolerance"
                        .to_owned(),
                },
                Some(plan()),
            ),
            RunNotice::MeasureFailed {
                name,
                reason,
                analysis,
            } => (
                DiagnosticLevel::Warning,
                name.clone(),
                None,
                format!("In {analysis}, {name} produced no value: {reason}"),
                Some(plan()),
            ),
            // Nothing in the design is at fault: the reader frees space on
            // the volume, raises the plan's storage budget, or shortens the
            // run, and runs it again.
            RunNotice::StorageFull(stop) => (
                DiagnosticLevel::Error,
                condition.analyses.sentence(),
                None,
                storage_stop_message(stop),
                None,
            ),
            RunNotice::SamplesUnreadable { cause, .. } => {
                let analyses = condition.analyses.sentence();
                let (object, unread) = if condition.axis_unread {
                    (
                        analyses.clone(),
                        format!(
                            "The stored x axis of {analyses} could not be read, so its curves \
                             show nothing"
                        ),
                    )
                } else {
                    let signals = condition.signals.sentence();
                    let curves = if condition.signals.every.len() == 1 {
                        "its curve shows"
                    } else {
                        "their curves show"
                    };
                    let unread = format!(
                        "The stored samples of {signals} could not be read, so {curves} a gap"
                    );
                    (signals, unread)
                };
                (
                    DiagnosticLevel::Error,
                    object,
                    None,
                    format!("{unread}: {cause}"),
                    None,
                )
            }
        };
        let mut subject = DiagnosticSubject::new(project, object);
        if let Some(drawn) = &located {
            subject = subject.in_cell_view(drawn.cell_view.clone());
        }
        // Resolved where the master draws the component, as a rule finding's
        // route is, so a part on a later sheet brings that sheet forward.
        let route = located
            .and_then(|drawn| {
                crate::workbench::app_state::design_checks::model_location_anchor(
                    self,
                    &drawn.cell_view,
                    &rspice_design::drc::DrcLocation::Component {
                        id: drawn.component,
                        name: drawn.name,
                    },
                )
            })
            .map(DiagnosticRoute::Anchor)
            .or(fallback);
        DiagnosticRecord::new(canonical, level, subject, message)
            .keyed(condition.key.clone())
            .with_details(occurrence_details(condition))
            .with_route(route)
    }

    /// The component the engine names `element`, drawn in `design`, and the
    /// cell view it is drawn in.
    ///
    /// The engine's name carries the written names of every instance above
    /// the element, `XAMP.M1`; the occurrence they spell is found among the
    /// ones the design binds, and the element among the
    /// components its master draws, by the name each writes into the deck.
    pub fn locate_engine_element(
        &self,
        design: PlanDesign<'_>,
        element: &str,
    ) -> Option<DrawnElement> {
        let element = element.trim();
        let scope = rspice_vocabulary::hierarchy_path::ProbeTarget::parse(element)
            .map_or_else(|_| InstancePath::root(), |target| target.scope);
        let projection = self
            .workspace
            .plan_execution_projection(
                design,
                &self.library_manager,
                &self.workspace.content.active_view,
                &self.schematic,
            )
            .ok()?;
        let plan = projection.plan();
        let (occurrence, master) = if scope.is_root() {
            (InstancePath::root(), plan.root().clone())
        } else {
            plan.engine_occurrence(&scope).map(|binding| {
                (
                    binding.instance_path().clone(),
                    binding.resolved_reference().clone(),
                )
            })?
        };
        let key = master.key();
        let (_, schematic) = projection
            .schematic_buffers()
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))?;
        let component = rspice_design::schematic::component::component_for_engine_device(
            &schematic.document().components,
            &occurrence,
            element,
        )?;
        Some(DrawnElement {
            occurrence,
            cell_view: master,
            component: component.id,
            name: component.name.clone(),
        })
    }
}

/// Whether a record in a run's batch is one of its notices.
pub fn is_notice(record: &DiagnosticRecord) -> bool {
    NOTICE_CODES.contains(&record.canonical.code.as_ref())
}

/// The run's notices, one per condition, in the order first raised.
fn gather<'a>(facts: &'a [RunNoticeFact], scope: &str) -> Vec<Gathered<'a>> {
    let mut gathered: Vec<Gathered<'a>> = Vec::new();
    for RunNoticeFact {
        analysis,
        notice,
        line,
    } in facts
    {
        // A fit within its tolerance is what the reader asked for; the
        // block's sheet says how it came out.
        if let RunNotice::Engine(recorded) = notice
            && let EngineNotice::NPortFit {
                difference,
                tolerance,
                ..
            } = &recorded.notice
            && difference <= tolerance
        {
            continue;
        }
        let key = notice_key(notice, scope);
        let (occurrences, points, identities) = match notice {
            RunNotice::Engine(recorded) => (
                recorded.occurrences,
                recorded.points.as_slice(),
                recorded.point_identities.as_slice(),
            ),
            RunNotice::TruncationExceeded { points, .. } => (
                usize::try_from(*points).unwrap_or(usize::MAX),
                &[][..],
                &[][..],
            ),
            RunNotice::MeasureFailed { .. }
            | RunNotice::StorageFull(_)
            | RunNotice::SamplesUnreadable { .. } => (1, &[][..], &[][..]),
        };
        let index = match gathered.iter().position(|condition| condition.key == key) {
            Some(index) => index,
            None => {
                gathered.push(Gathered {
                    key,
                    first: notice,
                    occurrences: 0,
                    analyses: Named::default(),
                    points: Named::default(),
                    signals: Named::default(),
                    axis_unread: false,
                    line: None,
                });
                gathered.len() - 1
            }
        };
        let condition = &mut gathered[index];
        condition.occurrences = condition.occurrences.saturating_add(occurrences);
        condition.analyses.add(analysis);
        condition.points.add(points, identities);
        if let RunNotice::SamplesUnreadable { signal, .. } = notice {
            match signal {
                Some(signal) => condition.signals.add(signal),
                None => condition.axis_unread = true,
            }
        }
        condition.line = condition.line.or(*line);
    }
    gathered
}

/// What makes two notices one condition: the kind, the run's place, and the
/// object — the card or the element, and the parameter.
fn notice_key(notice: &RunNotice, scope: &str) -> FindingKey {
    let (producer, code, object) = match notice {
        RunNotice::Engine(recorded) => match &recorded.notice {
            EngineNotice::ParameterReplaced(replacement) => {
                let owner = match replacement.scope {
                    ParameterScope::Model => {
                        format!("model:{}", replacement.model.as_deref().unwrap_or_default())
                    }
                    ParameterScope::Instance => replacement.element.clone().unwrap_or_default(),
                };
                (
                    MODEL_PRODUCER,
                    PARAMETER_CODE,
                    format!(
                        "{}\u{1f}{}\u{1f}{}",
                        replacement.family,
                        owner.to_ascii_uppercase(),
                        replacement.parameter
                    ),
                )
            }
            EngineNotice::ConvergenceAid(aid) => {
                (CONVERGENCE_PRODUCER, AID_CODE, format!("{aid:?}"))
            }
            EngineNotice::TimestepFloor(floor) => (
                TIMESTEP_PRODUCER,
                TIMESTEP_CODE,
                floor
                    .element
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_uppercase(),
            ),
            EngineNotice::BoundarySupply { boundary, kind, .. } => (
                BOUNDARY_PRODUCER,
                match kind {
                    BoundarySupplyKind::Inferred => SUPPLY_INFERRED_CODE,
                    BoundarySupplyKind::Defaulted => SUPPLY_DEFAULTED_CODE,
                    BoundarySupplyKind::TemplateStatic => SUPPLY_TEMPLATE_CODE,
                },
                boundary.to_ascii_uppercase(),
            ),
            EngineNotice::DcInductorLoop { inductors, .. } => (
                ELABORATION_PRODUCER,
                DC_INDUCTOR_LOOP_CODE,
                inductors.join("\u{1f}").to_ascii_uppercase(),
            ),
            EngineNotice::HeldCapacitors { capacitors, .. } => (
                TIMESTEP_PRODUCER,
                HELD_CAPACITORS_CODE,
                capacitors.join("\u{1f}").to_ascii_uppercase(),
            ),
            EngineNotice::OverlappingCorners { element, .. } => (
                MODEL_PRODUCER,
                OVERLAPPING_CORNERS_CODE,
                element.to_ascii_uppercase(),
            ),
            EngineNotice::MicrostripFormulas { element, choice } => (
                MODEL_PRODUCER,
                MICROSTRIP_FORMULAS_CODE,
                format!("{}\u{1f}{}", element.to_ascii_uppercase(), choice.choice),
            ),
            EngineNotice::MicrostripTransientModel { element } => (
                MODEL_PRODUCER,
                MICROSTRIP_TRANSIENT_MODEL_CODE,
                element.to_ascii_uppercase(),
            ),
            EngineNotice::ConverterReference { element, .. } => (
                CONVERTER_PRODUCER,
                CONVERTER_REFERENCE_CODE,
                element.to_ascii_uppercase(),
            ),
            EngineNotice::DefaultInterfaces { devices, .. } => (
                BOUNDARY_PRODUCER,
                DEFAULT_INTERFACES_CODE,
                devices.join("\u{1f}").to_ascii_uppercase(),
            ),
            EngineNotice::NPortFit { element, .. } => {
                (MODEL_PRODUCER, NPORT_FIT_CODE, element.to_ascii_uppercase())
            }
            EngineNotice::NPortPassive { element, .. } => (
                MODEL_PRODUCER,
                NPORT_PASSIVE_CODE,
                element.to_ascii_uppercase(),
            ),
            EngineNotice::NPortBelowData { element, .. } => (
                MODEL_PRODUCER,
                NPORT_BELOW_DATA_CODE,
                element.to_ascii_uppercase(),
            ),
            EngineNotice::NPortNoNoise { element, .. } => (
                MODEL_PRODUCER,
                NPORT_NO_NOISE_CODE,
                element.to_ascii_uppercase(),
            ),
        },
        // One condition of the run's stepping, however many analyses and
        // points it covers: the record counts them.
        RunNotice::TruncationExceeded { .. } => (TIMESTEP_PRODUCER, TRUNCATION_CODE, String::new()),
        RunNotice::MeasureFailed { name, analysis, .. } => (
            MEASURE_PRODUCER,
            MEASURE_CODE,
            failed_measurement(analysis, name),
        ),
        RunNotice::StorageFull(stop) => (
            RESULTS_PRODUCER,
            if stop.budget.is_some() {
                STORAGE_BUDGET_CODE
            } else {
                STORAGE_FULL_CODE
            },
            stop.folder.clone(),
        ),
        RunNotice::SamplesUnreadable { store, .. } => {
            (RESULTS_PRODUCER, COLUMN_UNREADABLE_CODE, store.clone())
        }
    };
    FindingKey::new(producer, code, scope, object)
}

/// An analysis' name without the member of a family it was solved at: a card
/// solved at every point of a sweep is one card.
fn without_member(analysis: &str) -> &str {
    analysis
        .split_once(" \u{b7} ")
        .map_or(analysis, |(name, _)| name)
}

/// What makes two measurements without a value one finding: `name`, and the
/// analysis it measures, each analysis of a run having a value of its own.
/// Every point of a sweep that `analysis` was solved at is that analysis.
/// Problems lists, and the run's log counts, one finding for each.
pub fn failed_measurement(analysis: &str, name: &str) -> String {
    format!(
        "{}\u{1f}{}",
        without_member(analysis),
        name.to_ascii_uppercase()
    )
}

/// The points a transient accepted past its truncation-error tolerance, if
/// it accepted any: its own and its periodic initialization's, and the
/// earliest time on its own axis, which the evidence keeps in source order.
fn truncation_exceeded(evidence: &TransientConvergenceEvidence) -> Option<RunNotice> {
    evidence
        .has_lte_exceptions()
        .then(|| RunNotice::TruncationExceeded {
            points: evidence.transient.force_accepted_points.saturating_add(
                evidence
                    .initialization
                    .as_ref()
                    .map_or(0, |initialization| {
                        initialization.report.force_accepted_points
                    }),
            ),
            first_time: evidence
                .transient
                .time_basis
                .as_ref()
                .and_then(|basis| basis.force_accepted_times_s.first().copied()),
        })
}

/// `BSIM4 pbs = 50m is below 100m; every device of the card uses 100m`.
///
/// A replacement with no bound is a value the model resets for another's
/// sake (A1, when A2 is out of range) or because it is not positive, so it
/// is said to be replaced and nothing more.
pub fn replacement_message(replacement: &ParameterReplacement) -> String {
    let requested = engineering(replacement.requested);
    let crossing = match replacement.limit {
        Some(limit) if replacement.requested < limit => format!("is below {}", engineering(limit)),
        Some(limit) if replacement.requested > limit => format!("is above {}", engineering(limit)),
        Some(limit) => format!("is at its limit {}", engineering(limit)),
        None => "is replaced".to_owned(),
    };
    let applied = engineering(replacement.applied);
    let parameter = &replacement.parameter;
    match replacement.scope {
        ParameterScope::Model => format!(
            "{} {parameter} = {requested} {crossing}; every device of the card uses {applied}",
            replacement.family
        ),
        ParameterScope::Instance => format!(
            "{} {parameter} = {requested} {crossing}; the model uses {applied}",
            replacement.family
        ),
    }
}

/// What a boundary converts against, where the deck did not say.
fn boundary_supply_message(
    boundary: &str,
    kind: BoundarySupplyKind,
    level: f64,
    from: Option<&str>,
) -> String {
    let level = with_unit(level, "V");
    let choose =
        "Set the bridge supply parameter (normally .param vcc) or specify vsup in connectrules.";
    match kind {
        BoundarySupplyKind::Inferred => format!(
            "Logic conversion on {boundary} uses {level} inferred from {}. {choose}",
            from.unwrap_or("the one rail that reaches it")
        ),
        BoundarySupplyKind::Defaulted => format!(
            "Logic conversion on {boundary} uses the default {level} supply because no rail \
             reaches this net. {choose}"
        ),
        BoundarySupplyKind::TemplateStatic => format!(
            "Logic conversion on {boundary} uses a fixed {level} from template {}. \
             The conversion level stays fixed as the supply changes.",
            from.unwrap_or("its auto-bridge template")
        ),
    }
}

/// Why the pins of PSpice U-devices at analog nodes convert through RSpice's
/// default converters rather than the interfaces PSpice would put there.
/// The subject names the devices and the details say how their pins convert,
/// so the sentence stays short enough to read whole in the table.
fn default_interfaces_message(missing: &[String], unnamed: &[String]) -> String {
    let listed = |names: &[String], conjunction: &str| match names {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} {conjunction} {last}", first.join(", ")),
    };
    let mut reasons = Vec::new();
    if !missing.is_empty() {
        reasons.push(format!(
            "the deck does not define {}",
            listed(missing, "or")
        ));
    }
    if !unnamed.is_empty() {
        reasons.push(format!(
            "{} {} no I/O model",
            listed(unnamed, "and"),
            if unnamed.len() == 1 { "names" } else { "name" }
        ));
    }
    format!(
        "Default converters are used because {}",
        reasons.join(", and ")
    )
}

/// Where and how often the condition was raised, and the engine's own name
/// for the element it was raised on.
fn occurrence_details(condition: &Gathered<'_>) -> String {
    let times = match condition.occurrences {
        0 | 1 => "Raised once".to_owned(),
        count => format!("Raised {count} times"),
    };
    let mut details = format!("{times} in {}", condition.analyses.sentence());
    if !condition.points.names.is_empty() {
        details.push_str(&format!(" · at {}", condition.points.sentence()));
    }
    if let RunNotice::Engine(recorded) = condition.first
        && let EngineNotice::DefaultInterfaces { devices, .. } = &recorded.notice
    {
        details.push_str(if devices.len() == 1 {
            " · the device's pins at analog nodes convert at its DPWR supply"
        } else {
            " · the devices' pins at analog nodes convert at each device's DPWR supply"
        });
    }
    if let RunNotice::Engine(recorded) = condition.first
        && let EngineNotice::ParameterReplaced(replacement) = &recorded.notice
        && let Some(element) = &replacement.element
    {
        details.push_str(&match replacement.scope {
            ParameterScope::Model => format!(" · card first bound by {element}"),
            ParameterScope::Instance => format!(" · engine element {element}"),
        });
    }
    details
}

fn aid_name(aid: ContinuationAid) -> &'static str {
    match aid {
        ContinuationAid::GminStepping => "gmin stepping",
        ContinuationAid::SourceStepping => "source stepping",
        ContinuationAid::PseudoTransient => "pseudo-transient continuation",
        ContinuationAid::GateGenerationStepping => "gate generation stepping",
        _ => "a convergence aid",
    }
}

/// `Stopped at t = 2.31ms: the volume holding /tmp/rspice-results/… filled;
/// 2,310,004 points kept (1.1 GiB), 84 MiB free`; `Not kept: …; 0 points kept` when the store
/// kept none of the run; or, when the plan's
/// storage limit stopped it, `Stopped at t = 2.31ms: results reached the
/// run's 1 GiB storage limit; 1 GiB written, Run Set point TT · 27 °C`.
pub fn storage_stop_message(stop: &ResultsStorageStop) -> String {
    use rspice_simulation_contract::run_set::format_bytes;
    let at = stop
        .at
        .map(|at| format!(" at t = {}s", engineering(at)))
        .unwrap_or_default();
    if let Some(budget) = &stop.budget {
        let point = budget
            .point
            .as_deref()
            .map(|point| format!(", point {point}"))
            .unwrap_or_default();
        return format!(
            "Stopped{at}: results reached the run's {} storage limit; {} written{point}",
            format_bytes(budget.budget),
            format_bytes(budget.written)
        );
    }
    let free = stop
        .free
        .map(|free| format!(", {} free", format_bytes(free)))
        .unwrap_or_default();
    // A browser keeps a project's results in the storage it gives the page, not on a volume.
    let filled = if let Some(reason) = &stop.refused {
        format!("{} did not take it ({reason})", stop.folder)
    } else if cfg!(target_arch = "wasm32") {
        format!("{} is full", stop.folder)
    } else {
        format!("the volume holding {} filled", stop.folder)
    };
    // The store kept none of the run: the page holds its samples, and a save offers them to the
    // store again.
    if stop.kept_nothing() {
        return if cfg!(target_arch = "wasm32") {
            format!(
                "Not kept: {filled}. Only this page holds this run's results: keep it open and \
                 save the project again, or export them."
            )
        } else {
            format!("Not kept: {filled}; 0 points kept{free}")
        };
    }
    format!(
        "Stopped{at}: {filled}; {} points kept ({}){free}",
        grouped_count(usize::try_from(stop.rows).unwrap_or(usize::MAX)),
        format_bytes(stop.bytes)
    )
}

fn engineering(value: f64) -> String {
    format_engineering_display_with(value, EngineeringPrecision::Adaptive)
}

/// Keep the engineering prefix with the unit, as in `12.5 µs` or `900 mV`.
fn with_unit(value: f64, unit: &str) -> String {
    let text = engineering(value);
    let digits = text.trim_end_matches(char::is_alphabetic);
    format!("{digits} {}{unit}", &text[digits.len()..])
}
