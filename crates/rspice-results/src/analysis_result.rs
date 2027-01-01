//! Retained analysis data, scalar evidence and cross-field validation.
//!
//! Exact samples have one owner; waveform decoration does not participate in
//! numerical validation or immutable content identity. Hosts supply timestamps.

use crate::analysis_payload::{AnalysisResultPayload, ScalarEvidenceCandidate};
use crate::analysis_type::AnalysisType;
use crate::convergence_attribution::ConvergenceAttribution;
use crate::convergence_quality::TransientConvergenceEvidence;
use crate::family_metadata::AnalysisResultFamilyMetadata;
use crate::noise::NoiseSummary;
use crate::operating_point::DcOpResult;
use crate::provenance::AnalysisResultProvenance;
use crate::result_digest::AnalysisResultDataRef;
use crate::result_import::ResultImportSource;
use crate::saved_output::SavedOutputReceipt;
use crate::sweep_axis::SweepAxis;
use crate::waveform::RetainedWaveform;
use std::collections::BTreeMap;

mod in_memory;
mod native_scalar_units;
mod quasi_periodic;
mod saved_output;
mod validation;

pub const LIVE_TRANSIENT_PARTIAL_MESSAGE: &str =
    "Transient analysis is running; displayed samples are provisional";

/// What a partial result says of a task the reader stopped. What its
/// waveforms leave out, if anything, follows as sentences of its own.
pub const STOPPED_BY_USER_MESSAGE: &str = "Simulation aborted by user";

/// What a run's checks reported beside its results. Like measurements, they
/// are observations of the run, kept and saved with the analysis they were
/// reported after.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunChecks {
    /// The HDL's `$info`, `$warning`, `$error` and `$fatal` records, in
    /// emission order.
    pub hdl: Vec<HdlDiagnostic>,
    /// The deck's `.ASSERT` reports, one per assertion and checked instance.
    pub assertions: Vec<rspice_core::analysis::AssertionReport>,
    /// The `$finish`, `$stop` or `$fatal` that ended the run before its stop
    /// point: the task, its source line, its time and a `$fatal`'s message.
    /// `None` for a run that reached its end.
    pub finish: Option<rspice_core::ModelFinish>,
    /// A transient's verdict on each rule of the plan's SOA limits, judged
    /// over its own solve, by device then parameter.
    pub soa: Vec<crate::soa_evidence::SoaEvaluationEvidence>,
    /// The devices none of those limits applied to, by kind; `None` for an
    /// analysis that carried no limits.
    pub soa_unchecked: Option<Vec<crate::soa_evidence::SoaUnchecked>>,
    /// The checks a transient left undecided by ending before its stop time;
    /// `None` for an analysis that solved all it was to.
    pub cut_short: Option<crate::cut_short::CutShort>,
}

/// How many expected outputs a vector file's report says were due after the
/// stop time: the one warning the evaluator gives them
/// ([`rspice_core::analysis::AssertionReport::after_stop`]). `None` for every
/// other report.
pub fn samples_after_stop(report: &rspice_core::analysis::AssertionReport) -> Option<usize> {
    report.after_stop.map(|late| late.count)
}

/// What a run's checks say of it, worst first in [`RunChecks::verdict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckVerdict {
    /// Nothing failed and nothing warned.
    Passed,
    /// Nothing failed, and a `$warning` or a warning-level `.ASSERT`
    /// violation was reported, a vector file's expected outputs fell after
    /// the stop time and were not checked, an SOA rule came within its
    /// warning margin, or the SOA limits applied to no device.
    Warned,
    /// A `$error` or `$fatal` was reported, a `$fatal` ended the run, an
    /// error-level `.ASSERT` was violated, an assertion could not be
    /// evaluated, or an SOA limit was exceeded. A failed check is never a
    /// clean pass.
    Failed,
}

impl RunChecks {
    pub fn is_empty(&self) -> bool {
        self.hdl.is_empty()
            && self.assertions.is_empty()
            && self.finish.is_none()
            && self.soa.is_empty()
            && self.soa_unchecked.is_none()
            && self.cut_short.is_none()
    }

    /// Why the `.ASSERT` report at `index` is not decided: it held over the
    /// rows the run kept, and reads on past them.
    #[must_use]
    pub fn open_assertion(&self, index: usize) -> Option<String> {
        let report = self.assertions.get(index)?;
        if report.error.is_some() || !report.violations.is_empty() {
            return None;
        }
        self.cut_short
            .as_ref()
            .filter(|cut| cut.assertions.contains(&index))
            .map(crate::cut_short::CutShort::reason)
    }

    /// Whether the analysis carried SOA limits and none of them applied to a
    /// device of its circuit, so that it checked nothing.
    #[must_use]
    pub fn soa_checked_nothing(&self) -> bool {
        self.soa_unchecked.is_some() && self.soa.is_empty()
    }

    /// Whether the checks left a message for the reader: a `$warning`,
    /// `$error` or `$fatal` record, the `$finish` or `$stop` that ended the
    /// run, an assertion violation with a start, outputs due after the stop
    /// time, or an SOA rule that did not pass. An `$info` record is not one;
    /// the Checks strip marks exactly these.
    pub fn has_messages(&self) -> bool {
        use rspice_core::config::HdlSeverity;
        self.finish.is_some()
            || self.soa.iter().any(|rule| rule.verdict.is_against())
            || self
                .hdl
                .iter()
                .any(|record| record.severity != HdlSeverity::Info)
            || self.assertions.iter().any(|report| {
                samples_after_stop(report).is_some()
                    || (report.error.is_none()
                        && report
                            .violations
                            .iter()
                            .any(|violation| violation.start.is_some()))
            })
    }

    /// The worst thing the checks reported. A `$finish` or `$stop` ends a
    /// run without failing it, as `vvp -n` does; an `$info` and a
    /// notice-level `.ASSERT` are information only.
    pub fn verdict(&self) -> CheckVerdict {
        use rspice_core::config::HdlSeverity;
        use rspice_core::netlist::AssertLevel;
        let hdl = self.hdl.iter().map(|record| match record.severity {
            HdlSeverity::Info => CheckVerdict::Passed,
            HdlSeverity::Warning => CheckVerdict::Warned,
            HdlSeverity::Error | HdlSeverity::Fatal => CheckVerdict::Failed,
        });
        let assertions = self.assertions.iter().enumerate().map(|(index, report)| {
            if report.error.is_some() {
                return CheckVerdict::Failed;
            }
            if self.open_assertion(index).is_some() || samples_after_stop(report).is_some() {
                return CheckVerdict::Warned;
            }
            match (report.level, report.violations.is_empty()) {
                (_, true) | (AssertLevel::Notice, false) => CheckVerdict::Passed,
                (AssertLevel::Warning, false) => CheckVerdict::Warned,
                (AssertLevel::Error, false) => CheckVerdict::Failed,
            }
        });
        let finish = self.finish.iter().map(|finish| {
            if finish.failed() {
                CheckVerdict::Failed
            } else {
                CheckVerdict::Passed
            }
        });
        let soa = self.soa.iter().map(|rule| {
            use crate::soa_evidence::SoaRuleVerdictEvidence;
            match rule.verdict {
                SoaRuleVerdictEvidence::Pass => CheckVerdict::Passed,
                SoaRuleVerdictEvidence::Undecided | SoaRuleVerdictEvidence::Warning => {
                    CheckVerdict::Warned
                }
                SoaRuleVerdictEvidence::Violation | SoaRuleVerdictEvidence::Critical => {
                    CheckVerdict::Failed
                }
            }
        });
        hdl.chain(assertions)
            .chain(finish)
            .chain(soa)
            .chain(self.soa_checked_nothing().then_some(CheckVerdict::Warned))
            .max()
            .unwrap_or(CheckVerdict::Passed)
    }
}

/// One HDL severity-task record. `$display` text is the run's log, not a
/// check, and is not kept here.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HdlDiagnostic {
    pub severity: rspice_core::config::HdlSeverity,
    pub text: String,
    /// When in the analysis it was reported.
    pub point: rspice_core::config::HdlPoint,
    /// The call that reported it.
    pub origin: rspice_core::config::HdlOrigin,
}

/// Retained analysis evidence with exact waveform storage supplied by its owner.
/// The default stores plain source data. Presentation owners may decorate a
/// waveform while exposing the same canonical samples through `AsRef`.
#[derive(Debug, Clone)]
pub struct AnalysisResult<W = RetainedWaveform> {
    /// Unique ID within the simulation run
    pub id: u64,
    /// Analysis type for viewer selection
    pub analysis_type: AnalysisType,
    /// Human-readable label with parameters (e.g., "AC (1Hz-1GHz)")
    pub label: String,
    /// Unix timestamp when analysis completed
    pub timestamp: f64,
    /// Time-domain or frequency-domain waveforms (for sweep analyses)
    pub waveforms: Vec<W>,
    /// DC operating point data (for DC Op analysis)
    pub dc_op: Option<DcOpResult>,
    /// Per-device operating point report (bias + small-signal parameters,
    /// the Spectre-style OP info), for DC Op analyses.
    pub device_op: Option<rspice_core::circuit::DeviceOpReport>,
    /// Ranked, band-integrated noise contributors, for noise analyses.
    pub noise_summary: Option<NoiseSummary>,
    /// Exact typed metadata for multi-run and advanced result families. This
    /// is source evidence, not presentation state, and must survive project
    /// and session persistence unchanged.
    pub family_metadata: Option<AnalysisResultFamilyMetadata>,
    /// Exact analysis-native evidence such as pole/zero roots, sensitivity
    /// rows, or scalar-only results. This is immutable retained data, not a
    /// viewer cache.
    pub result_payload: Option<AnalysisResultPayload>,
    /// Exact units for native payload scalars. Absent on historical results;
    /// explicit Unknown is distinct from their original numeric semantics.
    pub native_scalar_units: Option<BTreeMap<String, rspice_core::analysis::MeasurementUnit>>,
    /// Last complete accepted continuation state, independent of displayed output.
    pub transient_checkpoint: Option<crate::transient_checkpoint::TransientCheckpointEvidence>,
    /// Evaluated `.MEAS` results for this analysis (specs-matrix rows).
    pub measurements: Vec<rspice_core::MeasureResult>,
    /// What the run's checks reported after this analysis: HDL severity-task
    /// records and `.ASSERT` reports. Empty when it reported none.
    pub checks: RunChecks,
    /// Authenticated application receipts for plan-owned saved-output
    /// contracts. The materialized waveform remains in `waveforms`; the
    /// receipt proves why it exists and records deferred/suppressed outcomes.
    pub saved_output_receipts: Vec<SavedOutputReceipt>,
    /// Whether this analysis completed successfully
    pub success: bool,
    /// Error message if analysis failed
    pub error_message: Option<String>,
    /// The design objects the engine named for this failure, when it could
    /// name any. `None` covers every successful run and every failure the
    /// engine could not attribute — a parse error names no conductor.
    pub failure_attribution: Option<ConvergenceAttribution>,
    /// The capability token when the failure was a deliberate refusal
    /// (`analysis.mixed_signal.discrete_state`). `None` for every success and
    /// every failure that was not a refusal.
    pub failure_capability: Option<String>,
    /// Quality of this result's transient source. Missing historical or
    /// imported evidence stays unknown; it is never inferred from smooth data.
    pub convergence: Option<std::sync::Arc<TransientConvergenceEvidence>>,
    /// Exact prepared-task identity. Missing only for migrated legacy result
    /// history that was written before source instance IDs existed.
    pub provenance: Option<AnalysisResultProvenance>,
    /// External adapter attribution; absent for native and historical unknown sources.
    pub import_source: Option<ResultImportSource>,
    /// What the Monte Carlo trials this result is of drew, quantity by
    /// quantity; `None` where it is of no trial, or its trials drew nothing
    /// they could name.
    pub monte_carlo_draws: Option<crate::monte_carlo_draws::MonteCarloDraws>,
    /// For a transient, the waveforms that read a module instance's variable,
    /// `X1:vdiff`, as the engine's lookup of each instance's module found them,
    /// in sorted order.
    /// Read as the run converts the result, to tell them from the nodes it names
    /// alone; a kept result names its nodes as voltages already, so none is kept.
    pub module_variables: Vec<String>,
}

impl<W> AnalysisResult<W> {
    /// Whether this is the history of a search over many runs, one candidate
    /// to a run, which the best one's run keeps: no task solved it, so it
    /// names none.
    #[must_use]
    pub const fn is_search_history(&self) -> bool {
        self.provenance.is_none()
            && self.import_source.is_none()
            && matches!(self.analysis_type, AnalysisType::Optimization)
    }

    /// A copy of all but the waveforms, holding none, of any kind: what a
    /// copy made a share of the waveforms at a time starts from. Every field
    /// is named, so one added is copied here too.
    #[must_use]
    pub fn without_waveforms<V>(&self) -> AnalysisResult<V> {
        let Self {
            id,
            analysis_type,
            label,
            timestamp,
            waveforms: _,
            dc_op,
            device_op,
            noise_summary,
            family_metadata,
            result_payload,
            native_scalar_units,
            transient_checkpoint,
            measurements,
            checks,
            saved_output_receipts,
            success,
            error_message,
            failure_attribution,
            failure_capability,
            convergence,
            provenance,
            import_source,
            monte_carlo_draws,
            module_variables,
        } = self;
        AnalysisResult {
            id: *id,
            analysis_type: *analysis_type,
            label: label.clone(),
            timestamp: *timestamp,
            waveforms: Vec::new(),
            dc_op: dc_op.clone(),
            device_op: device_op.clone(),
            noise_summary: noise_summary.clone(),
            family_metadata: family_metadata.clone(),
            result_payload: result_payload.clone(),
            native_scalar_units: native_scalar_units.clone(),
            transient_checkpoint: transient_checkpoint.clone(),
            measurements: measurements.clone(),
            checks: checks.clone(),
            saved_output_receipts: saved_output_receipts.clone(),
            success: *success,
            error_message: error_message.clone(),
            failure_attribution: failure_attribution.clone(),
            failure_capability: failure_capability.clone(),
            convergence: convergence.clone(),
            provenance: provenance.clone(),
            import_source: import_source.clone(),
            monte_carlo_draws: monte_carlo_draws.clone(),
            module_variables: module_variables.clone(),
        }
    }

    /// What this analysis's samples are laid out against: the coordinate an
    /// import states, the variable an AC or a noise analysis was swept over,
    /// what a DC sweep swept, or what its kind runs over.
    #[must_use]
    pub fn sweep_axis(&self) -> SweepAxis {
        let of_its_kind = self.analysis_type.sweep_axis();
        let given = |name: &str, unit: Option<&str>, logarithmic: bool| SweepAxis {
            name: name.to_owned(),
            named: true,
            unit: unit.unwrap_or_default().to_owned(),
            logarithmic,
        };
        if let Some(coordinate) = self.imported_coordinate() {
            return given(
                &coordinate.name,
                coordinate.unit.as_deref(),
                of_its_kind.logarithmic,
            );
        }
        match &self.result_payload {
            Some(AnalysisResultPayload::SweptVariable {
                variable,
                logarithmic,
                ..
            }) => {
                if variable.eq_ignore_ascii_case("TEMP") {
                    SweepAxis {
                        named: false,
                        ..given("Temperature", Some("\u{b0}C"), *logarithmic)
                    }
                } else {
                    given(variable, None, *logarithmic)
                }
            }
            Some(AnalysisResultPayload::DcSweep { evidence }) => {
                given(&evidence.source, evidence.unit.as_deref(), false)
            }
            _ => of_its_kind,
        }
    }

    /// Whether an AC or a noise analysis was swept over a variable at one
    /// frequency.
    #[must_use]
    pub const fn sweeps_a_variable(&self) -> bool {
        matches!(
            self.result_payload,
            Some(AnalysisResultPayload::SweptVariable { .. })
        )
    }

    pub fn imported_coordinate(&self) -> Option<&crate::result_import::ResultImportCoordinate> {
        self.import_source.as_ref()?.coordinate.as_ref()
    }

    /// Unit of retained waveform coordinates, with import declarations taking
    /// precedence over analysis defaults (including an explicitly unknown unit).
    pub fn waveform_coordinate_unit(&self) -> Option<&str> {
        if let Some(coordinate) = self.imported_coordinate() {
            return coordinate.unit.as_deref();
        }
        match &self.result_payload {
            Some(AnalysisResultPayload::SweptVariable { variable, .. }) => {
                return variable.eq_ignore_ascii_case("TEMP").then_some("\u{b0}C");
            }
            Some(AnalysisResultPayload::DcSweep { evidence }) => return evidence.unit.as_deref(),
            _ => {}
        }
        if self.analysis_type == AnalysisType::DcSweep {
            // DC can sweep voltage, current, temperature or a parameter.
            return None;
        }
        let unit = self.analysis_type.axis_info().1;
        (!unit.is_empty()).then_some(unit)
    }

    /// The waveforms `pick` takes, with the fields
    /// [`Self::waveform_coordinate_unit`] reads and nothing else of the
    /// analysis: what a worker that reads those waveforms owns. A retained
    /// waveform's samples are shared, never copied.
    pub fn picked_waveforms<V: AsRef<RetainedWaveform>>(
        &self,
        pick: impl FnMut(&W) -> Option<V>,
    ) -> AnalysisResult<V> {
        let mut picked = AnalysisResult::new(
            self.id,
            self.analysis_type,
            self.label.clone(),
            self.timestamp,
        )
        .with_waveforms(self.waveforms.iter().filter_map(pick).collect());
        picked.import_source = self.import_source.clone();
        picked.provenance = self.provenance.clone();
        picked.result_payload = match &self.result_payload {
            Some(payload @ AnalysisResultPayload::DcSweep { .. }) => Some(payload.clone()),
            _ => None,
        };
        picked
    }

    /// Change the waveform wrapper while retaining every analysis field and exact data owner.
    pub fn map_waveforms<V>(self, map: impl FnMut(W) -> V) -> AnalysisResult<V> {
        let Self {
            id,
            analysis_type,
            label,
            timestamp,
            waveforms,
            dc_op,
            device_op,
            noise_summary,
            family_metadata,
            result_payload,
            native_scalar_units,
            transient_checkpoint,
            measurements,
            checks,
            saved_output_receipts,
            success,
            error_message,
            failure_attribution,
            failure_capability,
            convergence,
            provenance,
            import_source,
            monte_carlo_draws,
            module_variables,
        } = self;
        AnalysisResult {
            id,
            analysis_type,
            label,
            timestamp,
            waveforms: waveforms.into_iter().map(map).collect(),
            dc_op,
            device_op,
            noise_summary,
            family_metadata,
            result_payload,
            native_scalar_units,
            transient_checkpoint,
            measurements,
            checks,
            saved_output_receipts,
            success,
            error_message,
            failure_attribution,
            failure_capability,
            convergence,
            provenance,
            import_source,
            monte_carlo_draws,
            module_variables,
        }
    }
}

impl<W> AsRef<AnalysisResult<W>> for AnalysisResult<W> {
    fn as_ref(&self) -> &AnalysisResult<W> {
        self
    }
}

impl<W> AsMut<AnalysisResult<W>> for AnalysisResult<W> {
    fn as_mut(&mut self) -> &mut AnalysisResult<W> {
        self
    }
}

impl<W: AsRef<RetainedWaveform>> AnalysisResult<W> {
    #[must_use]
    pub fn is_live_partial(&self) -> bool {
        !self.success
            && matches!(
                self.error_message.as_deref(),
                Some(LIVE_TRANSIENT_PARTIAL_MESSAGE)
            )
    }

    /// Whether the reader stopped its task before it finished. What it holds
    /// is what the task had solved by then.
    #[must_use]
    pub fn was_stopped(&self) -> bool {
        !self.success
            && self
                .error_message
                .as_deref()
                .is_some_and(|message| message.starts_with(STOPPED_BY_USER_MESSAGE))
    }

    /// Whether its task has not finished: it still solves, or the reader
    /// stopped it. A part of a solve neither meets a limit nor fails one, so
    /// nothing is judged by it.
    #[must_use]
    pub fn is_unfinished(&self) -> bool {
        self.is_live_partial() || self.was_stopped()
    }

    /// Exact prepared-task provenance for current retained results.
    #[must_use]
    pub fn provenance(&self) -> Option<&AnalysisResultProvenance> {
        self.provenance.as_ref()
    }

    /// The Monte Carlo trial this result was solved as, of a run that solves
    /// each on its own.
    #[must_use]
    pub fn trial(&self) -> Option<crate::provenance::AnalysisResultTrial> {
        self.provenance()?.pvt_point()?.trial()
    }

    /// The Monte Carlo trial or `.STEP` point this result is: the one its
    /// producing task solved, or the run an imported source states.
    #[must_use]
    pub fn family_member(&self) -> Option<&crate::provenance::AnalysisResultFamilyMember> {
        self.provenance
            .as_ref()
            .and_then(AnalysisResultProvenance::family_member)
            .or_else(|| {
                self.import_source
                    .as_ref()
                    .and_then(|source| source.family_member.as_ref())
            })
    }

    /// Exact scalar evidence exposed to specification and result-document
    /// consumers. Explicit `.MEAS` results take precedence over a same-named
    /// analysis-native scalar so one execution cannot be counted twice.
    pub fn scalar_evidence(&self, name: &str) -> Vec<ScalarEvidenceCandidate> {
        let name = name.trim();
        if name.is_empty() {
            return Vec::new();
        }

        let measurements = self
            .measurements
            .iter()
            .filter(|measurement| measurement.name.eq_ignore_ascii_case(name))
            .map(|measurement| ScalarEvidenceCandidate {
                unit: measurement.units.as_ref().map(|units| units.value.clone()),
                value: measurement.value.filter(|value| value.is_finite()),
                passed: measurement.passed && measurement.error.is_none(),
                failure: measurement.error.clone(),
                open: self.open_measurement(measurement),
            })
            .collect::<Vec<_>>();
        if !measurements.is_empty() {
            return measurements;
        }

        self.result_payload
            .as_ref()
            .and_then(|payload| payload.scalar_evidence(name))
            .map(|mut evidence| {
                evidence.unit = self.native_scalar_unit(name);
                evidence
            })
            .into_iter()
            .collect()
    }

    /// Why `measurement`, one of this analysis's `.MEAS` results, is not
    /// decided: it reads past the end of a run that was cut short.
    #[must_use]
    pub fn open_measurement(&self, measurement: &rspice_core::MeasureResult) -> Option<String> {
        self.checks
            .cut_short
            .as_ref()
            .filter(|cut| {
                !measurement.failure_limit_exceeded
                    && cut.leaves_measurement_open(&measurement.name)
            })
            .map(crate::cut_short::CutShort::reason)
    }

    /// Why what `receipt` read on this analysis is not decided, as
    /// [`Self::open_measurement`] says of a `.MEAS` result.
    #[must_use]
    pub fn open_output(&self, receipt: &crate::saved_output::SavedOutputReceipt) -> Option<String> {
        self.checks
            .cut_short
            .as_ref()
            .filter(|cut| {
                cut.leaves_output_open(&receipt.source_expression, receipt.value().is_some())
            })
            .map(crate::cut_short::CutShort::reason)
    }

    /// The value the run kept for the plan output `output` on this analysis,
    /// as specification evidence: one candidate for each time the output was
    /// written here, without a value, and with the reason, where its
    /// expression evaluated to no one number.
    pub fn saved_output_evidence(
        &self,
        output: rspice_vocabulary::product::SavedOutputId,
    ) -> Vec<ScalarEvidenceCandidate> {
        self.saved_output_receipts
            .iter()
            .filter(|receipt| receipt.output_id == output)
            .map(|receipt| ScalarEvidenceCandidate {
                unit: receipt.scalar_unit.clone(),
                value: receipt
                    .value()
                    .map(crate::saved_output::ScalarOutputValue::value),
                passed: receipt.value().is_some(),
                failure: no_value_reason(receipt),
                open: self.open_output(receipt),
            })
            .collect()
    }

    /// Canonical discoverable scalar names for the active retained dataset.
    /// These are evidence keys, not synthesized stability booleans.
    pub fn scalar_evidence_names(&self) -> Vec<String> {
        let mut names = self
            .measurements
            .iter()
            .map(|measurement| measurement.name.clone())
            .collect::<Vec<_>>();
        if let Some(payload) = &self.result_payload {
            names.extend(payload.scalar_evidence_names());
        }
        names
    }

    /// Create a new successful analysis result
    pub fn new(
        id: u64,
        analysis_type: AnalysisType,
        label: impl Into<String>,
        timestamp: f64,
    ) -> Self {
        Self {
            id,
            analysis_type,
            label: label.into(),
            timestamp,
            waveforms: Vec::new(),
            dc_op: None,
            device_op: None,
            noise_summary: None,
            family_metadata: None,
            result_payload: None,
            native_scalar_units: None,
            transient_checkpoint: None,
            measurements: Vec::new(),
            checks: RunChecks::default(),
            saved_output_receipts: Vec::new(),
            success: true,
            error_message: None,
            failure_attribution: None,
            failure_capability: None,
            convergence: None,
            provenance: None,
            import_source: None,
            monte_carlo_draws: None,
            module_variables: Vec::new(),
        }
    }

    /// Create a failed analysis result
    pub fn failed(
        id: u64,
        analysis_type: AnalysisType,
        label: impl Into<String>,
        error: impl Into<String>,
        timestamp: f64,
    ) -> Self {
        Self {
            id,
            analysis_type,
            label: label.into(),
            timestamp,
            waveforms: Vec::new(),
            dc_op: None,
            device_op: None,
            noise_summary: None,
            family_metadata: None,
            result_payload: None,
            native_scalar_units: None,
            transient_checkpoint: None,
            measurements: Vec::new(),
            checks: RunChecks::default(),
            saved_output_receipts: Vec::new(),
            success: false,
            error_message: Some(error.into()),
            failure_attribution: None,
            failure_capability: None,
            convergence: None,
            provenance: None,
            import_source: None,
            monte_carlo_draws: None,
            module_variables: Vec::new(),
        }
    }

    /// Add waveform data to this analysis
    pub fn with_waveforms(mut self, waveforms: Vec<W>) -> Self {
        self.waveforms = waveforms;
        self
    }

    /// Add DC operating point data
    pub fn with_dc_op(mut self, dc_op: DcOpResult) -> Self {
        self.dc_op = Some(dc_op);
        self
    }

    /// Attach the per-device operating-point report.
    pub fn with_device_op(mut self, report: rspice_core::circuit::DeviceOpReport) -> Self {
        if !report.is_empty() {
            self.device_op = Some(report);
        }
        self
    }

    /// Attach the ranked noise-contributor summary.
    pub fn with_noise_summary(mut self, summary: NoiseSummary) -> Self {
        // An empty contributor table is meaningful for the `SummaryOnly`
        // retention policy. The integrated totals and exact analysis band are
        // still authoritative result evidence and must survive conversion and
        // project persistence even when individual contributors were omitted.
        self.noise_summary = Some(summary);
        self
    }

    /// Attach exact source metadata for an advanced result family.
    #[must_use]
    pub fn with_family_metadata(mut self, metadata: AnalysisResultFamilyMetadata) -> Self {
        debug_assert!(metadata.validate_for(self.analysis_type).is_ok());
        self.family_metadata = Some(metadata);
        self
    }

    /// What to call this result where a reader sees its analysis named.
    ///
    /// A recorded `.FFT` is retained in the Fourier family, because that is
    /// the family the Results contract already defines for a retained
    /// coefficient spectrum. The family is not the analysis, though, and a
    /// reader must never be told an FFT was a `.four`: the payload is what
    /// says which request produced the result, so it is what answers here.
    #[must_use]
    pub fn kind_display_name(&self) -> &'static str {
        match &self.result_payload {
            Some(AnalysisResultPayload::FftSpectrum { .. }) => "FFT",
            _ => self.analysis_type.display_name(),
        }
    }

    /// The SPICE card a reader would author to reproduce this result.
    #[must_use]
    pub fn spice_card(&self) -> &'static str {
        match &self.result_payload {
            Some(AnalysisResultPayload::FftSpectrum { .. }) => ".fft",
            _ => self.analysis_type.spice_command(),
        }
    }

    /// Attach exact analysis-native result evidence.
    #[must_use]
    pub fn with_result_payload(mut self, payload: AnalysisResultPayload) -> Self {
        debug_assert!(payload.validate_for(self.analysis_type).is_ok());
        self.result_payload = Some(payload);
        self
    }

    /// Attach evaluated `.MEAS` results.
    pub fn with_measurements(mut self, measurements: Vec<rspice_core::MeasureResult>) -> Self {
        self.measurements = measurements;
        self
    }

    /// Attach the exact prepared task that produced this result.
    #[must_use]
    pub fn with_provenance(mut self, provenance: AnalysisResultProvenance) -> Self {
        self.provenance = Some(provenance);
        self
    }

    /// Borrow exact evidence for canonical identity and retention accounting.
    pub fn result_data_ref(
        &self,
    ) -> AnalysisResultDataRef<'_, impl ExactSizeIterator<Item = &RetainedWaveform> + Clone> {
        AnalysisResultDataRef {
            analysis_type: self.analysis_type,
            success: self.success,
            error_message: self.error_message.as_deref(),
            import_source: self.import_source.as_ref(),
            convergence: self.convergence.as_deref(),
            waveforms: self.waveforms.iter().map(AsRef::as_ref),
            dc_op: self.dc_op.as_ref(),
            device_op: self.device_op.as_ref(),
            noise_summary: self.noise_summary.as_ref(),
            family_metadata: self.family_metadata.as_ref(),
            result_payload: self.result_payload.as_ref(),
            measurements: &self.measurements,
            checks: &self.checks,
            saved_output_receipts: &self.saved_output_receipts,
            transient_checkpoint: self.transient_checkpoint.as_ref(),
            native_scalar_units: self.native_scalar_units.as_ref(),
        }
    }
}

/// Why an output kept no number on an analysis, in the words of the measure
/// that gave none (`phaseMargin finds no frequency in the sweep at which the
/// loop gain crosses 0 dB`); `None` when it kept one.
fn no_value_reason(receipt: &crate::saved_output::SavedOutputReceipt) -> Option<String> {
    use crate::saved_output::SavedOutputMaterializationStatus;
    match &receipt.status {
        SavedOutputMaterializationStatus::Evaluated { .. }
        | SavedOutputMaterializationStatus::Materialized { value: Some(_), .. } => None,
        SavedOutputMaterializationStatus::Unavailable { reason } => Some(reason.trim().to_owned()),
        SavedOutputMaterializationStatus::Materialized { .. }
        | SavedOutputMaterializationStatus::MaterializedDcFamily { .. }
        | SavedOutputMaterializationStatus::Deferred => Some(format!(
            "{} is a waveform, not one number; measure it, for example {}",
            receipt.name,
            crate::saved_output::peak_of(&receipt.source_expression)
        )),
    }
}

#[cfg(test)]
mod verdict_tests {
    use super::{CheckVerdict, HdlDiagnostic, RunChecks};
    use rspice_core::analysis::{AssertViolation, AssertionReport};
    use rspice_core::config::{HdlOrigin, HdlPoint, HdlSeverity};
    use rspice_core::netlist::{AssertAnalysis, AssertLevel, NetlistSourceLocation};

    fn record(severity: HdlSeverity) -> HdlDiagnostic {
        HdlDiagnostic {
            severity,
            text: "note".into(),
            point: HdlPoint::Transient { time: 1e-9 },
            origin: HdlOrigin {
                scope: "xtb".into(),
                file: "tb.v".into(),
                line: 3,
                card: None,
            },
        }
    }

    fn report(level: AssertLevel, violated: bool) -> AssertionReport {
        AssertionReport {
            name: "a".into(),
            analysis: AssertAnalysis::Tran,
            target: "V(out)".into(),
            instance: None,
            level,
            message: None,
            origin: NetlistSourceLocation::in_memory(4),
            violations: if violated {
                vec![AssertViolation {
                    start: Some(1e-9),
                    end: None,
                    extreme: Some(1.0),
                    at: Some(2e-9),
                }]
            } else {
                Vec::new()
            },
            unknown_stretches: 0,
            error: None,
            after_stop: None,
        }
    }

    fn finish(task: rspice_core::ModelFinishTask) -> rspice_core::ModelFinish {
        rspice_core::ModelFinish {
            instance: "xtb".into(),
            model: "tb".into(),
            site: 1,
            point: rspice_core::ModelFinishPoint::Transient { time: 5e-9 },
            diagnostic_level: 1,
            task,
            source: None,
            message: (task == rspice_core::ModelFinishTask::Fatal).then(|| "boom".into()),
        }
    }

    #[test]
    fn a_failing_check_is_never_a_clean_pass() {
        use rspice_core::ModelFinishTask;
        let verdict = |checks: RunChecks| checks.verdict();
        assert_eq!(verdict(RunChecks::default()), CheckVerdict::Passed);
        for (severity, expected) in [
            (HdlSeverity::Info, CheckVerdict::Passed),
            (HdlSeverity::Warning, CheckVerdict::Warned),
            (HdlSeverity::Error, CheckVerdict::Failed),
            (HdlSeverity::Fatal, CheckVerdict::Failed),
        ] {
            let checks = RunChecks {
                hdl: vec![record(HdlSeverity::Info), record(severity)],
                ..RunChecks::default()
            };
            assert_eq!(verdict(checks), expected, "{severity:?}");
        }
        for (level, violated, expected) in [
            (AssertLevel::Error, false, CheckVerdict::Passed),
            (AssertLevel::Notice, true, CheckVerdict::Passed),
            (AssertLevel::Warning, true, CheckVerdict::Warned),
            (AssertLevel::Error, true, CheckVerdict::Failed),
        ] {
            let checks = RunChecks {
                assertions: vec![report(level, violated)],
                ..RunChecks::default()
            };
            assert_eq!(verdict(checks), expected, "{level:?} {violated}");
        }
        let unevaluated = RunChecks {
            assertions: vec![AssertionReport {
                error: Some("V(nope) is not in the result".into()),
                ..report(AssertLevel::Notice, false)
            }],
            ..RunChecks::default()
        };
        assert_eq!(verdict(unevaluated), CheckVerdict::Failed);
        for (task, expected) in [
            (ModelFinishTask::Finish, CheckVerdict::Passed),
            (ModelFinishTask::Stop, CheckVerdict::Passed),
            (ModelFinishTask::Fatal, CheckVerdict::Failed),
        ] {
            let checks = RunChecks {
                hdl: vec![record(HdlSeverity::Warning)],
                finish: Some(finish(task)),
                ..RunChecks::default()
            };
            let expected = expected.max(CheckVerdict::Warned);
            assert_eq!(verdict(checks), expected, "{task:?}");
        }
    }

    /// The vector file's one warning for expected outputs after the stop
    /// time is counted and warns, by its typed field; a passing card whose
    /// message reads like one is no such warning.
    #[test]
    fn samples_after_the_stop_time_are_counted_and_warn() {
        let late = AssertionReport {
            level: AssertLevel::Warning,
            message: Some(
                "2 expected-output samples after the transient's stop time 2e-8 s are not \
                 checked; the first is on the row at late.vec:11"
                    .into(),
            ),
            after_stop: Some(rspice_core::analysis::SamplesAfterStop {
                count: 2,
                first_time: 25.0e-9,
            }),
            ..report(AssertLevel::Warning, false)
        };
        assert_eq!(super::samples_after_stop(&late), Some(2));
        let checks = RunChecks {
            assertions: vec![late],
            ..RunChecks::default()
        };
        assert_eq!(checks.verdict(), CheckVerdict::Warned);
        let noted = AssertionReport {
            message: Some(
                "3 expected-output samples after the transient's stop time are what p counts"
                    .into(),
            ),
            ..report(AssertLevel::Warning, false)
        };
        assert_eq!(super::samples_after_stop(&noted), None);
        let checks = RunChecks {
            assertions: vec![noted],
            ..RunChecks::default()
        };
        assert_eq!(checks.verdict(), CheckVerdict::Passed);
    }
}
