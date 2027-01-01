//! Persisted run checks, introduced in result schema v45: the HDL's
//! severity-task records and the deck's `.ASSERT` reports, saved with the
//! analysis they were reported after, the `$finish`, `$stop` or `$fatal`
//! that ended the run, and a transient's verdicts on the plan's SOA limits.

use super::*;
use rspice_core::analysis::{AssertViolation, AssertionReport, SamplesAfterStop};
use rspice_core::netlist::{AssertAnalysis, AssertLevel, NetlistSourceLocation};
use rspice_results::analysis_result::{HdlDiagnostic, RunChecks};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectRunChecks {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hdl: Vec<HdlDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assertions: Vec<ProjectAssertionReport>,
    /// The `$finish`, `$stop` or `$fatal` that ended the run before its stop
    /// point; absent for a run that reached its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish: Option<rspice_core::ModelFinish>,
    /// A transient's verdict on each rule of the plan's SOA limits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub soa: Vec<rspice_results::soa_evidence::SoaEvaluationEvidence>,
    /// The devices none of those limits applied to; absent for an analysis
    /// that carried no limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soa_unchecked: Option<Vec<rspice_results::soa_evidence::SoaUnchecked>>,
    /// The checks a transient left undecided by ending before its stop time;
    /// absent for an analysis that solved all it was to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_short: Option<rspice_results::cut_short::CutShort>,
}

/// One `.ASSERT` report for one checked instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectAssertionReport {
    pub name: String,
    /// `op`, `dc` or `tran`.
    pub analysis: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// `notice`, `warning` or `error`.
    pub level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The deck file the card was written in; absent for an in-memory deck.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub line: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<ProjectAssertViolation>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unknown_stretches: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// A vector file's expected outputs after the stop time: how many, and
    /// the first of their times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_stop: Option<ProjectSamplesAfterStop>,
}

/// [`rspice_core::analysis::SamplesAfterStop`], persisted.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSamplesAfterStop {
    pub count: usize,
    pub first_time: f64,
}

/// One violation: absent `start` and `end` at an operating point, an absent
/// `end` for a transient violation still open at the stop time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectAssertViolation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extreme: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<f64>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl From<&RunChecks> for ProjectRunChecks {
    fn from(checks: &RunChecks) -> Self {
        Self {
            hdl: checks.hdl.clone(),
            assertions: checks
                .assertions
                .iter()
                .map(ProjectAssertionReport::from)
                .collect(),
            finish: checks.finish.clone(),
            soa: checks.soa.clone(),
            soa_unchecked: checks.soa_unchecked.clone(),
            cut_short: checks.cut_short.clone(),
        }
    }
}

impl From<&AssertionReport> for ProjectAssertionReport {
    fn from(report: &AssertionReport) -> Self {
        Self {
            name: report.name.clone(),
            analysis: report.analysis.to_string(),
            target: report.target.clone(),
            instance: report.instance.clone(),
            level: report.level.to_string(),
            message: report.message.clone(),
            file: report
                .origin
                .path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            line: report.origin.line,
            violations: report
                .violations
                .iter()
                .map(|violation| ProjectAssertViolation {
                    start: violation.start,
                    end: violation.end,
                    extreme: violation.extreme,
                    at: violation.at,
                })
                .collect(),
            unknown_stretches: report.unknown_stretches,
            error: report.error.clone(),
            after_stop: report.after_stop.map(|late| ProjectSamplesAfterStop {
                count: late.count,
                first_time: late.first_time,
            }),
        }
    }
}

impl ProjectRunChecks {
    pub(super) fn into_checks(self) -> Result<RunChecks, String> {
        Ok(RunChecks {
            hdl: self.hdl,
            assertions: self
                .assertions
                .into_iter()
                .map(ProjectAssertionReport::into_report)
                .collect::<Result<_, _>>()?,
            finish: self.finish,
            soa: self.soa,
            soa_unchecked: self.soa_unchecked,
            cut_short: self.cut_short,
        })
    }

    pub(super) fn validate(&self, prefix: &str) -> Result<(), String> {
        if self.hdl.is_empty()
            && self.assertions.is_empty()
            && self.finish.is_none()
            && self.soa.is_empty()
            && self.soa_unchecked.is_none()
            && self.cut_short.is_none()
        {
            return Err(format!(
                "{prefix} is empty; a result without checks omits the field"
            ));
        }
        for (index, record) in self.hdl.iter().enumerate() {
            let at = format!("{prefix}.hdl[{index}]");
            match record.point {
                rspice_core::config::HdlPoint::DcSweep { value } => {
                    require_finite(value, &format!("{at}.point"))?;
                }
                rspice_core::config::HdlPoint::Transient { time } => {
                    require_finite(time, &format!("{at}.point"))?;
                }
                rspice_core::config::HdlPoint::Initialization
                | rspice_core::config::HdlPoint::OperatingPoint => {}
            }
        }
        // The SOA verdicts are a transient's alone now, so the stored checks
        // hold them to everything an evaluation must satisfy.
        rspice_results::soa_evidence::SoaEvaluationEvidence::validate_all(&self.soa)
            .map_err(|error| format!("{prefix}.soa: {error}"))?;
        if let Some(finish) = &self.finish {
            let at = format!("{prefix}.finish");
            match finish.point {
                rspice_core::ModelFinishPoint::Transient { time: value }
                | rspice_core::ModelFinishPoint::DcSweep { value }
                | rspice_core::ModelFinishPoint::Frequency { frequency: value } => {
                    require_finite(value, &format!("{at}.point"))?;
                }
                rspice_core::ModelFinishPoint::Initialization
                | rspice_core::ModelFinishPoint::OperatingPoint => {}
            }
            if finish.message.is_some() != finish.failed() {
                return Err(format!("{at}: only a $fatal finish carries a message"));
            }
        }
        for (index, report) in self.assertions.iter().enumerate() {
            let at = format!("{prefix}.assertions[{index}]");
            analysis(&report.analysis).map_err(|error| format!("{at}: {error}"))?;
            level(&report.level).map_err(|error| format!("{at}: {error}"))?;
            for (number, violation) in report.violations.iter().enumerate() {
                let field = |name: &str| format!("{at}.violations[{number}].{name}");
                require_optional_finite(violation.start, &field("start"))?;
                require_optional_finite(violation.end, &field("end"))?;
                require_optional_finite(violation.extreme, &field("extreme"))?;
                require_optional_finite(violation.at, &field("at"))?;
            }
            if let Some(late) = report.after_stop {
                require_finite(late.first_time, &format!("{at}.after_stop.first_time"))?;
            }
        }
        Ok(())
    }
}

impl ProjectAssertionReport {
    fn into_report(self) -> Result<AssertionReport, String> {
        Ok(AssertionReport {
            analysis: analysis(&self.analysis)?,
            level: level(&self.level)?,
            name: self.name,
            target: self.target,
            instance: self.instance,
            message: self.message,
            origin: NetlistSourceLocation {
                path: self.file.map(std::path::PathBuf::from),
                line: self.line,
            },
            violations: self
                .violations
                .into_iter()
                .map(|violation| AssertViolation {
                    start: violation.start,
                    end: violation.end,
                    extreme: violation.extreme,
                    at: violation.at,
                })
                .collect(),
            unknown_stretches: self.unknown_stretches,
            error: self.error,
            after_stop: self.after_stop.map(|late| SamplesAfterStop {
                count: late.count,
                first_time: late.first_time,
            }),
        })
    }
}

fn analysis(text: &str) -> Result<AssertAnalysis, String> {
    match text {
        "op" => Ok(AssertAnalysis::Op),
        "dc" => Ok(AssertAnalysis::Dc),
        "tran" => Ok(AssertAnalysis::Tran),
        other => Err(format!("unknown assertion analysis '{other}'")),
    }
}

fn level(text: &str) -> Result<AssertLevel, String> {
    match text {
        "notice" => Ok(AssertLevel::Notice),
        "warning" => Ok(AssertLevel::Warning),
        "error" => Ok(AssertLevel::Error),
        other => Err(format!("unknown assertion level '{other}'")),
    }
}
