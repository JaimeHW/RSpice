//! Evidence owned by one concrete run. The analysis plan is independent of
//! the results: removing a row can never turn a failure into a pass.

use super::{RunAssertion, fails};
use crate::cli::CliError;
use crate::report::{MeasurementReport, SimulationReport};
use rspice_core::netlist::{AssertAnalysis, Netlist};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Planned,
    Completed,
    Failed,
    Skipped,
    Inapplicable,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct AnalysisOutcome {
    pub id: String,
    pub kind: String,
    pub status: Status,
    pub reason: Option<String>,
    pub measurements: usize,
    pub assertions: usize,
    pub inapplicable_assertions: usize,
    pub nonfinite: bool,
    pub hdl_failures: u32,
}

impl AnalysisOutcome {
    pub(crate) fn skipped(&self) -> bool {
        self.status == Status::Skipped
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct CheckSource {
    pub kind: &'static str,
    pub analysis_id: String,
    pub occurrence: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct EfficiencyCheck {
    pub source: CheckSource,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RunChecks {
    pub allow_failed_meas: bool,
    pub coordinate: Option<String>,
    pub analyses: Vec<AnalysisOutcome>,
    pub assertions: Vec<RunAssertion>,
    pub efficiency: Vec<EfficiencyCheck>,
    pub missing: Vec<String>,
    pub nonfinite: usize,
    pub hdl: Vec<(CheckSource, rspice_core::config::HdlOutputRecord)>,
    pub hdl_failures: u32,
    pub omitted_hdl: crate::console::OmittedHdl,
    pub transcript: Vec<std::sync::Arc<rspice_output::StagedArtifact>>,
    next: usize,
    first_assertion: usize,
    first_measurement: usize,
}

impl RunChecks {
    pub fn plan(&mut self, id: String, kind: &str) {
        self.analyses.push(AnalysisOutcome {
            id,
            kind: kind.into(),
            status: Status::Planned,
            reason: None,
            measurements: 0,
            assertions: 0,
            inapplicable_assertions: 0,
            nonfinite: false,
            hdl_failures: 0,
        });
    }

    pub fn source(&self, kind: &'static str, occurrence: usize) -> CheckSource {
        CheckSource {
            kind,
            analysis_id: self
                .analyses
                .get(self.next)
                .map_or_else(|| "unevaluated".to_owned(), |analysis| analysis.id.clone()),
            occurrence: occurrence + 1,
        }
    }

    /// Standalone HDL has one event-kernel run and no SPICE analysis cards.
    pub(crate) fn digital(console: &crate::console::HdlConsole, failure: Option<String>) -> Self {
        let mut checks = Self::default();
        checks.plan("hdl-001".into(), "hdl");
        checks.next = 1;
        let item = &mut checks.analyses[0];
        item.status = if failure.is_some() {
            Status::Failed
        } else {
            Status::Completed
        };
        item.reason = failure;
        checks.capture_hdl(console);
        checks.finish_hdl(console);
        checks
    }

    /// Count affected analyses, even when the same non-finite point is
    /// visited again in an output projection or a different signal.
    pub fn waive_nonfinite(&mut self) {
        if let Some(item) = self.analyses.get_mut(self.next) {
            if item.nonfinite {
                return;
            }
            item.nonfinite = true;
        }
        self.nonfinite += 1;
    }

    pub fn add_efficiency(&mut self, error: Option<String>) {
        self.efficiency.push(EfficiencyCheck {
            source: self.source("efficiency", self.efficiency.len()),
            error,
        });
    }

    /// Match each required card to evidence produced *by this occurrence*.
    /// Continuous streams and device assertions may yield multiple records.
    pub fn finish(&mut self, deck: &Netlist, rows: &[MeasurementReport], failure: Option<String>) {
        let Some(item) = self.analyses.get_mut(self.next) else {
            self.missing
                .push("analysis was not planned or was finalized twice".into());
            return;
        };
        self.next += 1;
        let assertions = &self.assertions[self.first_assertion..];
        let measurements = &rows[self.first_measurement..];
        self.first_assertion = self.assertions.len();
        self.first_measurement = rows.len();
        item.measurements = measurements.len();
        item.assertions = assertions.len();
        if let Some(reason) = failure {
            item.status = Status::Failed;
            item.reason = Some(reason);
            return;
        }
        let required = required_assertions(deck, &item.kind);
        item.inapplicable_assertions = deck.assertions.len() - required.len();
        let mut missing = unaccounted(
            required.iter().map(|card| card.name.as_str()),
            assertions.iter().map(|row| row.report.name.as_str()),
        )
        .map(|name| format!("{} missing assertion {name}", item.id))
        .collect::<Vec<_>>();
        let required = required_measurements(deck, &item.kind);
        missing.extend(
            unaccounted(
                required.map(|card| card.name.as_str()),
                measurements
                    .iter()
                    .filter(|row| row.record_index.unwrap_or(0) == 0)
                    .map(|row| row.name.as_str()),
            )
            .map(|name| format!("{} missing measurement {name}", item.id)),
        );
        item.reason = missing.first().cloned();
        item.status = if item.nonfinite
            || !missing.is_empty()
            || measurements.iter().any(|row| !row.passed)
            || assertions.iter().any(|row| fails(&row.report))
            || self
                .efficiency
                .iter()
                .any(|row| row.source.analysis_id == item.id && row.error.is_some())
        {
            Status::Failed
        } else {
            Status::Completed
        };
        self.missing.extend(missing);
    }

    /// The solver accepted a model termination before producing a dataset.
    /// Keep any failed measurement or assertion recorded during finalization.
    pub fn ended_before_result(&mut self, reason: &str) {
        if let Some(index) = self.next.checked_sub(1)
            && let Some(item) = self.analyses.get_mut(index)
            && item.status == Status::Completed
        {
            item.status = Status::Skipped;
            item.reason = Some(reason.to_owned());
        }
    }

    /// Take only this analysis's messages, including errors emitted before
    /// the solver produced its first point. The cap on diagnostic retention
    /// must never cap the failure count.
    pub fn capture_hdl(&mut self, console: &crate::console::HdlConsole) {
        console.flush();
        let records = console.take_diagnostics();
        let new_failures = console.failures().saturating_sub(self.hdl_failures);
        self.hdl_failures += new_failures;
        let mut analysis = self
            .next
            .checked_sub(1)
            .and_then(|i| self.analyses.get_mut(i));
        if new_failures > 0
            && let Some(item) = analysis.as_deref_mut()
        {
            item.hdl_failures += new_failures;
            item.status = Status::Failed;
            item.reason
                .get_or_insert_with(|| "HDL verification failed".into());
        }
        for record in records {
            self.hdl.push((
                CheckSource {
                    kind: "hdl",
                    analysis_id: analysis
                        .as_ref()
                        .map_or_else(|| "op-001".into(), |a| a.id.clone()),
                    occurrence: self.hdl.len() + 1,
                },
                record,
            ));
        }
    }

    pub fn finish_hdl(&mut self, console: &crate::console::HdlConsole) {
        console.report_repeats();
        self.omitted_hdl.merge(console.take_omitted());
        self.transcript.extend(console.take_transcript());
    }

    pub fn close(&mut self, stopped: Option<&str>) {
        for item in &mut self.analyses[self.next..] {
            item.status = Status::Skipped;
            item.reason = Some(stopped.unwrap_or("required analysis did not run").into());
            if stopped.is_none() {
                self.missing.push(format!("{} missing analysis", item.id));
            }
        }
        self.next = self.analyses.len();
    }

    pub fn supersede(&mut self, mode: &str) {
        for item in &mut self.analyses {
            item.status = Status::Inapplicable;
            item.reason = Some(format!("superseded by {mode}"));
        }
        self.next = self.analyses.len();
        self.plan(mode.into(), mode);
    }

    /// A control script supplies one dynamically planned dataset at a time.
    pub fn append(&mut self, mut dataset: Self) {
        self.analyses.append(&mut dataset.analyses);
        self.assertions.append(&mut dataset.assertions);
        self.efficiency.append(&mut dataset.efficiency);
        self.missing.append(&mut dataset.missing);
        self.nonfinite += dataset.nonfinite;
        self.hdl.append(&mut dataset.hdl);
        self.hdl_failures += dataset.hdl_failures;
        self.omitted_hdl.merge(dataset.omitted_hdl);
        self.transcript.append(&mut dataset.transcript);
        self.next = self.analyses.len();
    }

    /// Never allow a missing dataset or an unaccounted measurement to
    /// disappear between point evaluation and publication.
    pub fn validate_coverage(&mut self, rows: &[MeasurementReport]) {
        if self.analyses.is_empty() {
            return;
        }
        let mut ids = HashSet::new();
        for analysis in &self.analyses {
            if analysis.status == Status::Planned || !ids.insert(&analysis.id) {
                self.missing
                    .push(format!("invalid analysis occurrence {}", analysis.id));
            }
        }
        let measurements: usize = self.analyses.iter().map(|a| a.measurements).sum();
        let evaluated = rows.iter().filter(|row| !row.unevaluated()).count();
        if measurements != evaluated {
            self.missing.push(format!(
                "expected {measurements} measurements, found {evaluated}"
            ));
        }
        let expected: usize = self.analyses.iter().map(|a| a.assertions).sum();
        if expected != self.assertions.len() {
            self.missing.push(format!(
                "expected {expected} assertions, found {}",
                self.assertions.len()
            ));
        }
    }

    pub fn required_passed(&self) -> bool {
        self.missing.is_empty()
            && self.hdl_failures == 0
            && self.assertions.iter().all(|row| !fails(&row.report))
            && self.efficiency.iter().all(|row| row.error.is_none())
    }
}

/// The same requirements are used for admission receipts and verdicts.
pub(crate) fn required_assertions<'a>(
    deck: &'a Netlist,
    kind: &str,
) -> Vec<&'a rspice_core::netlist::AssertStatement> {
    let analysis = match kind {
        "op" => AssertAnalysis::Op,
        "tran" => AssertAnalysis::Tran,
        "dc" => AssertAnalysis::Dc,
        _ => return Vec::new(),
    };
    rspice_core::analysis::applicable_assertions(deck, analysis)
}

pub(crate) fn required_measurements<'a>(
    deck: &'a Netlist,
    kind: &'a str,
) -> impl Iterator<Item = &'a rspice_core::netlist::measure::MeasureStatement> {
    deck.measurements.iter().filter(move |card| {
        let tag = card
            .analysis
            .strip_suffix("_CONT")
            .unwrap_or(&card.analysis);
        tag.eq_ignore_ascii_case(kind) || (kind == "tran" && tag.eq_ignore_ascii_case("fft"))
    })
}

pub(crate) fn unaccounted<'a>(
    required: impl Iterator<Item = &'a str>,
    found: impl Iterator<Item = &'a str>,
) -> impl Iterator<Item = &'a str> {
    let mut evidence = HashMap::<_, usize>::new();
    for name in found {
        *evidence.entry(name).or_default() += 1;
    }
    required.filter(move |name| {
        if let Some(count) = evidence.get_mut(name)
            && *count > 0
        {
            *count -= 1;
            false
        } else {
            true
        }
    })
}

pub(crate) fn verify_coordinate_count(
    expected: usize,
    reports: &[SimulationReport],
) -> Result<(), CliError> {
    let ids = reports
        .iter()
        .filter_map(|r| r.checks.coordinate.as_ref())
        .collect::<HashSet<_>>();
    if expected == 0 || reports.len() != expected || ids.len() != expected {
        return Err(CliError::VerificationFailed {
            message: format!(
                "completed {} distinct coordinates of {expected} planned",
                ids.len()
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_occurrence_is_not_hidden_by_a_previous_evaluation() {
        let cards = ["a", "b", "a"];
        assert_eq!(
            unaccounted(cards.into_iter(), ["a", "b"].into_iter()).collect::<Vec<_>>(),
            ["a"]
        );
        assert_eq!(
            unaccounted(cards.into_iter(), ["a", "a"].into_iter()).collect::<Vec<_>>(),
            ["b"]
        );
    }

    #[test]
    fn removed_measurement_and_assertion_fail_even_if_solver_succeeded() {
        let deck = Netlist::parse("* coverage\nV1 out 0 1\nR1 out 0 1k\n.op\n.meas op one param='1'\n.assert rail expr='V(out)' max=2 level=error\n.end\n").unwrap();
        let mut checks = RunChecks::default();
        checks.plan("op-001".into(), "op");
        checks.finish(&deck, &[], None);
        checks.close(None);
        assert!(!checks.required_passed());
        assert_eq!(checks.missing.len(), 2);
        assert!(checks.missing[0].contains("assertion"));
        assert!(checks.missing[1].contains("measurement"));
        assert_eq!(checks.analyses[0].status, Status::Failed);
    }

    #[test]
    fn planned_but_unfinished_work_fails() {
        let mut checks = RunChecks::default();
        checks.plan("tran-001".into(), "tran");
        checks.close(None);
        assert!(!checks.required_passed());
        assert_eq!(checks.analyses[0].status, Status::Skipped);
        assert!(checks.analyses[0].reason.is_some());
    }

    #[test]
    fn nonfinite_waiver_is_counted_per_affected_analysis() {
        let mut checks = RunChecks::default();
        checks.plan("op-001".into(), "op");
        checks.waive_nonfinite();
        checks.waive_nonfinite();
        assert_eq!(checks.nonfinite, 1);
        assert!(checks.analyses[0].nonfinite);
        checks.add_efficiency(Some("unbalanced".into()));
        assert!(!checks.required_passed());
    }

    #[test]
    fn unplanned_or_repeated_evidence_is_rejected() {
        let mut checks = RunChecks::default();
        checks.plan("op-001".into(), "op");
        checks.plan("op-001".into(), "op");
        checks.close(Some("stopped"));
        checks.analyses[0].assertions = 1;
        checks.analyses[0].measurements = 1;
        checks.validate_coverage(&[]);
        assert_eq!(checks.missing.len(), 3);
        assert!(!checks.required_passed());
    }

    #[test]
    fn missing_coordinates_fail() {
        assert!(verify_coordinate_count(1, &[]).is_err());
        assert!(verify_coordinate_count(0, &[]).is_err());
    }
}
