//! The same ordered cases and waiver policy feed JUnit and TAP.
//! Borrow records so large continuous streams do not need a second copy.
use super::*;
use crate::checks::{AnalysisOutcome, CheckSource, EfficiencyCheck, RunAssertion};
use rspice_core::config::{HdlOutputRecord, HdlSeverity, HdlStream};

#[derive(Clone, Copy)]
pub(super) enum Check<'a> {
    Measurement(&'a MeasurementReport),
    Assertion(&'a RunAssertion),
    Efficiency(&'a EfficiencyCheck),
    Hdl(&'a CheckSource, &'a HdlOutputRecord, HdlSeverity),
    Omitted(&'a crate::console::OmittedHdl),
    Missing(&'a str),
    Nonfinite(&'a AnalysisOutcome),
}

impl SimulationReport {
    pub(super) fn cases(&self) -> impl Iterator<Item = Check<'_>> {
        self.measurements
            .iter()
            .map(Check::Measurement)
            .chain(self.checks.assertions.iter().map(Check::Assertion))
            .chain(self.checks.efficiency.iter().map(Check::Efficiency))
            .chain(
                self.checks
                    .hdl
                    .iter()
                    .filter_map(|(source, r)| match r.stream {
                        HdlStream::Diagnostic { severity } => Some(Check::Hdl(source, r, severity)),
                        _ => None,
                    }),
            )
            .chain(
                self.checks
                    .omitted_hdl
                    .first_failure
                    .as_ref()
                    .map(|_| Check::Omitted(&self.checks.omitted_hdl)),
            )
            .chain(self.checks.missing.iter().map(|text| Check::Missing(text)))
            .chain(
                self.checks
                    .analyses
                    .iter()
                    .filter(|a| a.nonfinite)
                    .map(Check::Nonfinite),
            )
    }

    pub(super) fn case_counts(&self) -> (usize, usize) {
        self.cases()
            .fold((1, usize::from(!self.accepted)), |(n, f), c| {
                (
                    n + 1,
                    f + usize::from(!c.passed() && c.waiver(self).is_none()),
                )
            })
    }

    pub(crate) fn failure_summary(&self) -> String {
        if let Some(message) = &self.error {
            return message.clone();
        }
        let mut failures = self
            .cases()
            .filter(|c| !c.passed() && c.waiver(self).is_none());
        let Some(first) = failures.next() else {
            return "run verification failed".into();
        };
        let mut message = first.failure_text();
        for item in failures.take(9) {
            message.push_str(", ");
            message.push_str(&item.name());
        }
        message
    }
}

impl Check<'_> {
    pub(super) fn passed(self) -> bool {
        match self {
            Self::Measurement(m) => m.passed,
            Self::Assertion(a) => !crate::checks::fails(&a.report),
            Self::Efficiency(e) => e.error.is_none(),
            Self::Hdl(_, _, severity) => {
                !matches!(severity, HdlSeverity::Error | HdlSeverity::Fatal)
            }
            Self::Omitted(_) | Self::Missing(_) | Self::Nonfinite(_) => false,
        }
    }

    pub(super) fn waiver(self, report: &SimulationReport) -> Option<&'static str> {
        match self {
            Self::Measurement(row) if report.checks.allow_failed_meas && row.waivable() => {
                Some("--allow-failed-meas")
            }
            Self::Nonfinite(_) => Some("--allow-nonfinite"),
            _ => None,
        }
    }

    pub(super) fn name(self) -> String {
        match self {
            Self::Measurement(m) => measurement_display_name(m),
            Self::Assertion(a) => format!(".ASSERT {}", a.report.name),
            Self::Efficiency(_) => "energy checksum".into(),
            Self::Hdl(_, record, severity) => {
                format!("HDL {} {}", severity.task(), record.text.trim_end())
            }
            Self::Omitted(summary) => summary.description(),
            Self::Missing(message) => format!("missing evidence: {message}"),
            Self::Nonfinite(a) => format!("non-finite results in {}", a.id),
        }
    }

    pub(super) fn class(self, report: &SimulationReport, index: usize) -> String {
        let source = match self {
            Self::Measurement(row) => row.source.as_ref(),
            Self::Assertion(a) => Some(&a.source),
            Self::Efficiency(e) => Some(&e.source),
            Self::Hdl(source, ..) => Some(source),
            Self::Omitted(_) | Self::Missing(_) | Self::Nonfinite(_) => None,
        };
        if let Some(source) = source {
            format!(
                "{} / {} / {}-{}",
                report.name, source.analysis_id, source.kind, source.occurrence
            )
        } else if matches!(self, Self::Measurement(_)) {
            report.netlist.clone()
        } else {
            format!("{} / check-{index}", report.name)
        }
    }

    pub(super) fn failure_text(self) -> String {
        match self {
            Self::Measurement(m) => format!("measurement(s) failed: {}", m.name),
            Self::Assertion(a) => format!("assertion {} failed", a.report.name),
            Self::Efficiency(_) => "efficiency report failed its energy checksum".into(),
            _ => self.name(),
        }
    }

    pub(super) fn diagnostic(self) -> String {
        match self {
            Self::Measurement(m) => measurement_failure_diagnostics(m),
            Self::Assertion(a) => {
                let r = &a.report;
                let cause = r
                    .error
                    .clone()
                    .unwrap_or_else(|| format!("{} violation(s)", r.violations.len()));
                format!("{} at {}: {} ({})", self.name(), r.origin, cause, r.target)
            }
            Self::Efficiency(e) => e.error.clone().unwrap_or_default(),
            Self::Hdl(_, r, _) => format!(
                "{} at {}:{} ({})",
                self.name(),
                r.origin.file,
                r.origin.line,
                r.origin.scope
            ),
            _ => self.name(),
        }
    }

    pub(super) fn note(self, report: &SimulationReport) -> Option<String> {
        if let Some(option) = self.waiver(report) {
            return Some(format!("waived by {option}: {}", self.diagnostic()));
        }
        if let Self::Measurement(row) = self {
            return continuous_measurement_diagnostics(row);
        }
        None
    }
}
