//! CI/CD Report Generation
//!
//! Provides machine-readable output formats for automation:
//! - JUnit XML for test framework integration
//! - TAP (Test Anything Protocol) for streaming output
//! - JSON/CSV for measurement results

use crate::cli::{CliError, map_atomic_output_error};
use crate::commands::publish;
use std::fmt;
use std::io::Write;
use std::path::Path;

mod cases;
use cases::Check;
mod encoding;
pub(crate) use encoding::xml_escape;
use encoding::{tap_description, tap_yaml_scalar};
mod budget;
pub(crate) use budget::ReportValueBudget;

#[cfg(test)]
mod encoding_tests;

/// Simulation result for reporting
#[derive(Debug, Clone)]
pub struct SimulationReport {
    pub(crate) checks: crate::checks::RunChecks,
    /// Policy acceptance keeps the underlying raw verdict visible.
    pub(crate) accepted: bool,
    /// Test/simulation name
    pub name: String,
    /// Netlist file path
    pub netlist: String,
    /// Whether simulation passed
    pub passed: bool,
    /// Execution time in seconds
    pub duration_secs: f64,
    /// Error message if failed
    pub error: Option<String>,
    /// Stable error metadata if the simulation failed.
    pub error_details: Option<crate::cli::ErrorDetails>,
    /// Measurements (name, value, passed)
    pub measurements: Vec<MeasurementReport>,
    /// Which code ran the run's analyses; `None` when it built no circuit.
    pub backends: Option<rspice_core::backends::ExecutionBackends>,
}

impl SimulationReport {
    pub(crate) fn waived_measurements(&self, enabled: bool) -> usize {
        if !enabled {
            return 0;
        }
        self.measurements
            .iter()
            .filter(|row| row.waivable())
            .count()
    }

    /// Include placeholder rows in coverage statistics. JUnit and TAP
    /// already issue their failure as a named measurement case.
    pub(crate) fn missing_checks(&self) -> Vec<String> {
        let mut missing = self.checks.missing.clone();
        missing.extend(
            self.measurements
                .iter()
                .filter(|row| row.unevaluated())
                .map(|row| format!("measurement {} has no analysis", row.name)),
        );
        missing
    }

    /// A waiver changes acceptance alone. It cannot mask an absent
    /// evaluation, a simulation error or another check's failure.
    pub(crate) fn finalize(&mut self, allow_failed_meas: bool) {
        self.checks.allow_failed_meas = allow_failed_meas;
        self.checks.validate_coverage(&self.measurements);
        // An unevaluated placeholder is already one named, failing case.
        // Keep missing work unwaivable without emitting a second case.
        let required = self.error.is_none()
            && self.checks.required_passed()
            && !self.measurements.iter().any(MeasurementReport::unevaluated);
        let all_measurements_passed = self.measurements.iter().all(|row| row.passed);
        self.passed = required && self.checks.nonfinite == 0 && all_measurements_passed;
        self.accepted = required && (allow_failed_meas || all_measurements_passed);
    }
}

/// Format like C's `%e` (ngspice's style): six fractional digits and a
/// signed, zero-padded, at-least-two-digit exponent.
///
/// Measurement values must use this rather than fixed-point `{:.6}`, which
/// rounds SPICE-scale magnitudes (e.g. a 219.8ns risetime) to `0.000000`.
pub(crate) fn format_spice_exponent(value: f64) -> String {
    let formatted = format!("{value:.6e}");
    match formatted.split_once('e') {
        Some((mantissa, exponent)) => {
            let (sign, digits) = match exponent.strip_prefix('-') {
                Some(rest) => ('-', rest),
                None => ('+', exponent),
            };
            format!("{mantissa}e{sign}{digits:0>2}")
        }
        None => formatted,
    }
}

/// Measurement result for reporting
#[derive(Debug, Clone, serde::Serialize)]
pub struct MeasurementReport {
    pub(crate) source: Option<crate::checks::CheckSource>,
    pub(crate) unit: Option<&'static str>,
    /// Measurement name
    pub name: String,
    /// Measured value
    pub value: Option<f64>,
    /// Exact dependent measurement value before any output projection.
    pub raw_value: Option<f64>,
    /// Expected value (for comparison)
    pub expected: Option<f64>,
    /// Tolerance for comparison
    pub tolerance: Option<f64>,
    /// Authored Xyce FAILVALUE threshold.
    pub failure_limit: Option<f64>,
    /// Whether the raw measurement magnitude met or exceeded FAILVALUE.
    pub failure_limit_exceeded: bool,
    /// Whether measurement passed
    pub passed: bool,
    /// Error message if failed
    pub error: Option<String>,
    /// Zero-based row index for vector-valued continuous measurements.
    pub record_index: Option<usize>,
    /// Point-event coordinate (time, sweep value, or frequency).
    pub event_axis: Option<f64>,
    /// Trigger coordinate for continuous delay records.
    pub trigger_axis: Option<f64>,
    /// Target coordinate for continuous delay records.
    pub target_axis: Option<f64>,
    /// Declared aggregate policy for a continuous measurement stream.
    pub aggregate_policy: Option<String>,
}

#[derive(serde::Serialize)]
pub(crate) struct MeasurementValue<'a> {
    #[serde(flatten)]
    row: &'a MeasurementReport,
    classification: &'static str,
}

impl MeasurementReport {
    pub(crate) fn scalar(mr: rspice_core::MeasureResult, unit: Option<&'static str>) -> Self {
        Self {
            source: None,
            unit,
            name: mr.name,
            value: mr.value,
            raw_value: mr.raw_value,
            expected: mr.expected,
            tolerance: mr.tolerance,
            failure_limit: mr.failure_limit,
            failure_limit_exceeded: mr.failure_limit_exceeded,
            passed: mr.passed,
            error: mr.error,
            record_index: None,
            event_axis: mr.event_axis,
            trigger_axis: None,
            target_axis: None,
            aggregate_policy: None,
        }
    }

    pub(crate) fn classification(&self) -> &'static str {
        if !self.passed {
            "failed"
        } else if self.expected.is_some() || self.failure_limit.is_some() {
            "verified"
        } else {
            "measured"
        }
    }

    pub(crate) fn output(&self) -> MeasurementValue<'_> {
        MeasurementValue {
            row: self,
            classification: self.classification(),
        }
    }

    pub(crate) fn unevaluated(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.analysis_id == "unevaluated")
    }

    fn waivable(&self) -> bool {
        !self.passed && self.source.is_some() && !self.unevaluated()
    }

    /// Numerical payload retained by this row. Charge at least one value for
    /// a failed/empty row so diagnostics cannot create an unbounded collection.
    pub(crate) fn retained_value_count(&self) -> usize {
        [
            self.value,
            self.raw_value,
            self.expected,
            self.tolerance,
            self.failure_limit,
            self.event_axis,
            self.trigger_axis,
            self.target_axis,
        ]
        .iter()
        .filter(|value| value.is_some())
        .count()
        .max(1)
    }
}

fn measurement_display_name(measurement: &MeasurementReport) -> String {
    measurement.record_index.map_or_else(
        || measurement.name.clone(),
        |index| format!("{}[record {index}]", measurement.name),
    )
}

/// JUnit XML report writer
pub struct JUnitReporter;

impl JUnitReporter {
    /// Write JUnit XML report to file
    pub fn write(reports: &[SimulationReport], path: &Path) -> Result<(), CliError> {
        write_buffered_atomic(path, |writer| write_junit_report(writer, path, reports))
    }
}

fn write_junit_report<W: Write + ?Sized>(
    writer: &mut W,
    path: &Path,
    reports: &[SimulationReport],
) -> Result<(), CliError> {
    let (total_tests, failures, total_time) = reports.iter().fold((0, 0, 0.0), |(n, f, t), r| {
        let (cases, failed) = r.case_counts();
        (n + cases, f + failed, t + r.duration_secs)
    });
    write_line(
        writer,
        path,
        format_args!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"),
    )?;
    write_line(
        writer,
        path,
        format_args!(
            "<testsuites tests=\"{total_tests}\" failures=\"{failures}\" time=\"{total_time:.3}\" run_id=\"{}\">",
            xml_escape(crate::observability::run_id()),
        ),
    )?;
    for report in reports {
        let (tests, failures) = report.case_counts();
        write_line(
            writer,
            path,
            format_args!(
                "  <testsuite name=\"{}\" tests=\"{tests}\" failures=\"{failures}\" time=\"{:.3}\">",
                xml_escape(&report.name),
                report.duration_secs,
            ),
        )?;
        write_line(
            writer,
            path,
            format_args!(
                "    <testcase name=\"simulation\" classname=\"{}\" time=\"{:.3}\">",
                xml_escape(&report.name),
                report.duration_secs,
            ),
        )?;
        if !report.accepted {
            write_line(
                writer,
                path,
                format_args!(
                    "      <failure message=\"Run verification failed\">{}</failure>",
                    xml_escape(&report.failure_summary()),
                ),
            )?;
        }
        write_line(writer, path, format_args!("    </testcase>"))?;
        for (index, check) in report.cases().enumerate() {
            write_line(
                writer,
                path,
                format_args!(
                    "    <testcase name=\"{}\" classname=\"{}\">",
                    xml_escape(&check.name()),
                    xml_escape(&check.class(report, index)),
                ),
            )?;
            if !check.passed() && check.waiver(report).is_none() {
                let reason = if matches!(check, Check::Measurement(_)) {
                    "Measurement failed"
                } else {
                    "Verification failed"
                };
                write_line(
                    writer,
                    path,
                    format_args!(
                        "      <failure message=\"{reason}\">{}</failure>",
                        xml_escape(&check.diagnostic()),
                    ),
                )?;
            }
            if let Some(note) = check.note(report) {
                write_line(
                    writer,
                    path,
                    format_args!("      <system-out>{}</system-out>", xml_escape(&note)),
                )?;
            }
            write_line(writer, path, format_args!("    </testcase>"))?;
        }
        write_line(writer, path, format_args!("  </testsuite>"))?;
    }
    write_line(writer, path, format_args!("</testsuites>"))?;
    Ok(())
}

/// TAP (Test Anything Protocol) report writer
pub struct TapReporter;

impl TapReporter {
    /// Write TAP report to file
    pub fn write(reports: &[SimulationReport], path: &Path) -> Result<(), CliError> {
        write_buffered_atomic(path, |writer| write_tap_report(writer, path, reports))
    }
}

fn write_tap_report<W: Write + ?Sized>(
    writer: &mut W,
    path: &Path,
    reports: &[SimulationReport],
) -> Result<(), CliError> {
    let total_tests: usize = reports.iter().map(|r| r.case_counts().0).sum();
    write_line(writer, path, format_args!("TAP version 13"))?;
    write_line(writer, path, format_args!("1..{total_tests}"))?;
    write_line(
        writer,
        path,
        format_args!("# run_id {}", crate::observability::run_id()),
    )?;
    let mut test_num = 0;
    let mut write_case =
        |name: &str, failure: Option<String>, note: Option<String>| -> Result<(), CliError> {
            test_num += 1;
            let status = if failure.is_none() { "ok" } else { "not ok" };
            write_line(
                writer,
                path,
                format_args!("{status} {test_num} - {}", tap_description(name)),
            )?;
            if let Some(message) = failure {
                write_line(writer, path, format_args!("  ---"))?;
                write_line(
                    writer,
                    path,
                    format_args!("  message: {}", tap_yaml_scalar(&message)),
                )?;
                write_line(writer, path, format_args!("  ..."))?;
            }
            if let Some(note) = note {
                write_line(writer, path, format_args!("  # {}", tap_description(&note)))?;
            }
            Ok(())
        };
    for report in reports {
        let failure = (!report.accepted)
            .then(|| format!("Run verification failed: {}", report.failure_summary()));
        write_case(&report.name, failure, None)?;
        for (index, check) in report.cases().enumerate() {
            let mut description = check.name();
            if let Check::Measurement(row) = check
                && row.passed
                && let Some(value) = row.value
            {
                description.push_str(&format!(" = {}", format_spice_exponent(value)));
            }
            if !matches!(check, Check::Measurement(m) if m.source.is_none()) {
                description.push_str(&format!(" [{}]", check.class(report, index)));
            }
            let failure =
                (!check.passed() && check.waiver(report).is_none()).then(|| check.diagnostic());
            write_case(&description, failure, check.note(report))?;
        }
    }
    Ok(())
}

fn measurement_failure_diagnostics(measurement: &MeasurementReport) -> String {
    let mut diagnostics = Vec::new();
    if let Some(error) = measurement.error.as_deref() {
        diagnostics.push(error.to_string());
    }
    if let (Some(value), Some(expected), Some(tolerance)) = (
        measurement.value,
        measurement.expected,
        measurement.tolerance,
    ) && (value - expected).abs() > tolerance
    {
        diagnostics.push(format!(
            "GOAL failed: published value {} differs from {} by more than {}",
            format_spice_exponent(value),
            format_spice_exponent(expected),
            format_spice_exponent(tolerance)
        ));
    }
    if measurement.failure_limit_exceeded {
        let raw = measurement
            .raw_value
            .map(format_spice_exponent)
            .unwrap_or_else(|| "missing".to_string());
        let limit = measurement
            .failure_limit
            .map(format_spice_exponent)
            .unwrap_or_else(|| "missing".to_string());
        diagnostics.push(format!(
            "FAILVALUE failed: raw magnitude of {raw} meets or exceeds {limit}"
        ));
    }
    if let Some(event_axis) = measurement.event_axis {
        diagnostics.push(format!(
            "coordinate: axis={}",
            format_spice_exponent(event_axis)
        ));
    } else if let (Some(trigger_axis), Some(target_axis)) =
        (measurement.trigger_axis, measurement.target_axis)
    {
        diagnostics.push(format!(
            "coordinate: trigger={}, target={}",
            format_spice_exponent(trigger_axis),
            format_spice_exponent(target_axis)
        ));
    }
    if let Some(contract) = continuous_measurement_diagnostics(measurement) {
        diagnostics.push(contract);
    }
    if diagnostics.is_empty() {
        "Measurement failed without retained diagnostics".to_string()
    } else {
        diagnostics.join(" | ")
    }
}

fn continuous_measurement_diagnostics(measurement: &MeasurementReport) -> Option<String> {
    measurement.record_index?;
    let raw = measurement
        .raw_value
        .map(format_spice_exponent)
        .unwrap_or_else(|| "missing".to_string());
    let failure_limit = measurement
        .failure_limit
        .map(format_spice_exponent)
        .unwrap_or_else(|| "none".to_string());
    let coordinate = if let Some(axis) = measurement.event_axis {
        format!("axis={}", format_spice_exponent(axis))
    } else {
        format!(
            "trigger={},target={}",
            measurement
                .trigger_axis
                .map(format_spice_exponent)
                .unwrap_or_else(|| "missing".to_string()),
            measurement
                .target_axis
                .map(format_spice_exponent)
                .unwrap_or_else(|| "missing".to_string())
        )
    };
    Some(format!(
        "raw_value={raw}; FAILVALUE={failure_limit}; failure_limit_exceeded={}; passed={}; coordinate={coordinate}; aggregate_policy={}",
        measurement.failure_limit_exceeded,
        measurement.passed,
        measurement.aggregate_policy.as_deref().unwrap_or("missing")
    ))
}

/// JSON report for measurements
pub struct JsonMeasReporter;

impl JsonMeasReporter {
    /// Write measurement results to JSON file
    pub fn write(reports: &[SimulationReport], path: &Path) -> Result<(), CliError> {
        write_buffered_atomic(path, |writer| write_measurement_json(writer, path, reports))
    }
}

fn write_measurement_json<W: Write + ?Sized>(
    writer: &mut W,
    path: &Path,
    reports: &[SimulationReport],
) -> Result<(), CliError> {
    #[derive(serde::Serialize)]
    struct MeasurementRow<'a> {
        run: &'a str,
        netlist: &'a str,
        #[serde(flatten)]
        measurement: MeasurementValue<'a>,
    }

    let mut results = Vec::new();

    for report in reports {
        for meas in &report.measurements {
            results.push(MeasurementRow {
                run: &report.name,
                netlist: &report.netlist,
                measurement: meas.output(),
            });
        }
    }

    let json = serde_json::json!({
        "measurements": results,
        "total": results.len(),
        "accepted": !reports.is_empty() && reports.iter().all(|r| r.accepted),
        "raw_passed": !reports.is_empty() && reports.iter().all(|r| r.passed),
        "verified": results.iter().filter(|r| r.measurement.classification == "verified").count(),
        "measured": results.iter().filter(|r| r.measurement.classification == "measured").count(),
        "waived": reports.iter().map(|r| r.waived_measurements(r.checks.allow_failed_meas)).sum::<usize>(),
        "runs": reports.iter().map(|r|serde_json::json!({
            "name":r.name, "passed":r.passed, "accepted": r.accepted,
            "error":r.error, "error_details":r.error_details,
            "waived_measurements": r.waived_measurements(r.checks.allow_failed_meas),
            "failures":r.cases().filter(|case| !case.passed() && case.waiver(r).is_none())
                .map(|case|case.name()).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "passed": results.iter().filter(|r| r.measurement.row.passed).count(),
        "failed": results.iter().filter(|r| !r.measurement.row.passed).count(),
    });
    let json = crate::observability::envelope("rspice.measurements", json);

    serde_json::to_writer_pretty(&mut *writer, &json)
        .map_err(|e| CliError::output_json_error(path, e))?;
    writer
        .write_all(b"\n")
        .map_err(|e| CliError::output_error(path, e))?;
    Ok(())
}

/// CSV report for measurements
pub struct CsvMeasReporter;

impl CsvMeasReporter {
    /// Write measurement results to CSV file
    pub fn write(reports: &[SimulationReport], path: &Path) -> Result<(), CliError> {
        write_buffered_atomic(path, |writer| write_measurement_csv(writer, path, reports))
    }
}

fn write_measurement_csv<W: Write + ?Sized>(
    writer: &mut W,
    path: &Path,
    reports: &[SimulationReport],
) -> Result<(), CliError> {
    write_line(
        writer,
        path,
        format_args!(
            "netlist,name,value,expected,tolerance,passed,error,run,raw_value,failure_limit,failure_limit_exceeded,record_index,event_axis,trigger_axis,target_axis,aggregate_policy,analysis_id,occurrence,classification,unit,waived,run_accepted,run_id"
        ),
    )?;

    for report in reports {
        for meas in &report.measurements {
            write_line(
                writer,
                path,
                format_args!(
                    "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                    csv_escape(&report.netlist),
                    csv_escape(&meas.name),
                    meas.value
                        .map(|v| format!("{:.17e}", v))
                        .unwrap_or_default(),
                    meas.expected
                        .map(|v| format!("{:.17e}", v))
                        .unwrap_or_default(),
                    meas.tolerance
                        .map(|v| format!("{:.17e}", v))
                        .unwrap_or_default(),
                    meas.passed,
                    csv_escape(meas.error.as_deref().unwrap_or("")),
                    csv_escape(&report.name),
                    meas.raw_value
                        .map(|v| format!("{:.17e}", v))
                        .unwrap_or_default(),
                    meas.failure_limit
                        .map(|v| format!("{:.17e}", v))
                        .unwrap_or_default(),
                    meas.failure_limit_exceeded,
                    meas.record_index
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                    meas.event_axis
                        .map(|value| format!("{value:.17e}"))
                        .unwrap_or_default(),
                    meas.trigger_axis
                        .map(|value| format!("{value:.17e}"))
                        .unwrap_or_default(),
                    meas.target_axis
                        .map(|value| format!("{value:.17e}"))
                        .unwrap_or_default(),
                    csv_escape(meas.aggregate_policy.as_deref().unwrap_or("")),
                    csv_escape(meas.source.as_ref().map_or("", |s| s.analysis_id.as_str())),
                    meas.source
                        .as_ref()
                        .map(|s| s.occurrence.to_string())
                        .unwrap_or_default(),
                    meas.classification(),
                    meas.unit.unwrap_or(""),
                    report.checks.allow_failed_meas && meas.waivable(),
                    report.accepted,
                    csv_escape(crate::observability::run_id()),
                ),
            )?;
        }
    }

    Ok(())
}

/// Render the same ordered checks used for the comparison verdict, including
/// waived probes, failures outside the numeric samples, and early stops.
pub(crate) fn write_comparison_junit(
    path: &Path,
    checks: &[crate::commands::compare::Check],
) -> Result<(), CliError> {
    use crate::commands::compare::Status;
    let failed = checks
        .iter()
        .filter(|check| check.status == Status::Failed)
        .count();
    let skipped = checks
        .iter()
        .filter(|check| matches!(check.status, Status::Skipped | Status::Waived))
        .count();
    let totals = format!(
        r#"tests="{}" failures="{failed}" errors="0" skipped="{skipped}""#,
        checks.len()
    );
    let run_id = xml_escape(crate::observability::run_id());
    write_buffered_atomic(path, |writer| {
        write_line(
            writer,
            path,
            format_args!(r#"<?xml version="1.0" encoding="UTF-8"?>"#),
        )?;
        write_line(
            writer,
            path,
            format_args!(
                r#"<testsuites {totals}><testsuite name="rspice.compare" {totals} run_id="{run_id}">"#
            ),
        )?;
        for check in checks {
            write_line(
                writer,
                path,
                format_args!(
                    r#"<testcase classname="section-{}.{}.check-{}" name="{}">"#,
                    check.section_index,
                    xml_escape(&check.section),
                    check.id,
                    xml_escape(&check.signal)
                ),
            )?;
            match check.status {
                Status::Passed => {}
                Status::Failed => {
                    let reason = check.reason.clone().unwrap_or_else(|| {
                        format!("{} difference(s) in {}", check.differences, check.signal)
                    });
                    write_line(
                        writer,
                        path,
                        format_args!(r#"<failure message="{}"/>"#, xml_escape(&reason)),
                    )?;
                }
                Status::Skipped | Status::Waived => {
                    let reason = check.reason.as_deref().unwrap_or("not evaluated");
                    write_line(
                        writer,
                        path,
                        format_args!(r#"<skipped message="{}"/>"#, xml_escape(reason)),
                    )?;
                }
            }
            let details =
                serde_json::to_string(check).map_err(|error| CliError::InternalError {
                    message: format!("could not serialize comparison check: {error}"),
                })?;
            write_line(
                writer,
                path,
                format_args!(
                    "<system-out>{}</system-out></testcase>",
                    xml_escape(&details)
                ),
            )?;
        }
        write_line(writer, path, format_args!("</testsuite></testsuites>"))
    })
}

fn write_buffered_atomic(
    path: &Path,
    write: impl FnOnce(&mut dyn Write) -> Result<(), CliError>,
) -> Result<(), CliError> {
    publish::artifact(path, write).map_err(|error| map_atomic_output_error(path, error))
}

/// Quote a CSV field if it contains separators, quotes, or newlines
fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

fn write_line<W: Write + ?Sized>(
    writer: &mut W,
    path: &Path,
    args: fmt::Arguments<'_>,
) -> Result<(), CliError> {
    writer
        .write_fmt(args)
        .map_err(|e| CliError::output_error(path, e))?;
    writer
        .write_all(b"\n")
        .map_err(|e| CliError::output_error(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spice_exponent_preserves_sub_microsecond_magnitudes() {
        assert_eq!(format_spice_exponent(2.198108e-7), "2.198108e-07");
        assert_eq!(format_spice_exponent(-3.5e-12), "-3.500000e-12");
        assert_eq!(format_spice_exponent(0.0), "0.000000e+00");
        assert_eq!(format_spice_exponent(4.999773), "4.999773e+00");
        assert_eq!(format_spice_exponent(1.5e123), "1.500000e+123");
    }

    pub(super) fn report_with_measurement(value: Option<f64>) -> SimulationReport {
        SimulationReport {
            checks: Default::default(),
            accepted: value.is_some(),
            backends: None,
            name: "rc".into(),
            netlist: "rc.sp".into(),
            passed: true,
            duration_secs: 0.01,
            error: None,
            error_details: None,
            measurements: vec![MeasurementReport {
                source: None,
                unit: None,
                name: "risetime".into(),
                value,
                raw_value: value,
                expected: None,
                tolerance: None,
                failure_limit: None,
                failure_limit_exceeded: false,
                passed: value.is_some(),
                error: None,
                record_index: None,
                event_axis: None,
                trigger_axis: None,
                target_axis: None,
                aggregate_policy: None,
            }],
        }
    }

    #[test]
    fn atomic_csv_report_preserves_the_streamed_format_when_replacing() {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
        let reports = [report_with_measurement(Some(2.198108e-7))];
        let mut expected = Vec::new();
        write_measurement_csv(&mut expected, Path::new("measurement.csv"), &reports)
            .expect("serialize expected measurement CSV");

        for preexisting in [false, true] {
            let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let directory = std::env::temp_dir()
                .join(format!("rspice-report-atomic-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&directory);
            std::fs::create_dir(&directory).expect("create report test directory");
            let destination = directory.join("measurement.csv");
            if preexisting {
                std::fs::write(&destination, b"old complete report").expect("seed existing report");
            }

            CsvMeasReporter::write(&reports, &destination).expect("publish measurement CSV");
            assert_eq!(
                std::fs::read(&destination).expect("read published measurement CSV"),
                expected
            );
            assert!(
                rspice_output::stale_artifacts(&destination)
                    .expect("inspect report staging artifacts")
                    .is_empty()
            );
            std::fs::remove_dir_all(directory).expect("remove report test directory");
        }
    }

    #[test]
    fn tap_report_keeps_sub_microsecond_measurement_visible() {
        let reports = [report_with_measurement(Some(2.198108e-7))];
        let mut buf = Vec::new();
        write_tap_report(&mut buf, Path::new("test.tap"), &reports).expect("write tap");
        let tap = String::from_utf8(buf).expect("utf8 tap");
        assert!(
            tap.contains("ok 2 - risetime = 2.198108e-07"),
            "TAP output should carry the scientific-notation value: {tap}"
        );
        assert!(
            !tap.contains("0.000000"),
            "TAP output must not round the measurement to zero: {tap}"
        );
    }

    #[test]
    fn measurement_reports_preserve_raw_failvalue_verdicts() {
        let mut report = report_with_measurement(Some(20.0));
        let measurement = &mut report.measurements[0];
        measurement.raw_value = Some(5.0);
        measurement.failure_limit = Some(4.0);
        measurement.failure_limit_exceeded = true;
        measurement.passed = false;
        measurement.error = Some("FAILVALUE exceeded".to_string());
        let reports = [report];

        let mut json_bytes = Vec::new();
        write_measurement_json(&mut json_bytes, Path::new("measurement.json"), &reports)
            .expect("write measurement JSON");
        let json: serde_json::Value =
            serde_json::from_slice(&json_bytes).expect("parse measurement JSON");
        assert_eq!(json["measurements"][0]["value"], 20.0);
        assert_eq!(json["measurements"][0]["raw_value"], 5.0);
        assert_eq!(json["measurements"][0]["failure_limit"], 4.0);
        assert_eq!(json["measurements"][0]["failure_limit_exceeded"], true);

        let path = std::env::temp_dir().join(format!(
            "rspice_failvalue_measurement_{}.csv",
            std::process::id()
        ));
        CsvMeasReporter::write(&reports, &path).expect("write measurement CSV");
        let csv = std::fs::read_to_string(&path).expect("read measurement CSV");
        assert!(
            csv.starts_with(
                "netlist,name,value,expected,tolerance,passed,error,run,raw_value,failure_limit,failure_limit_exceeded"
            ),
            "{csv}"
        );
        assert!(
            csv.contains(",5.00000000000000000e0,4.00000000000000000e0,true"),
            "{csv}"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn junit_and_tap_disclose_simultaneous_goal_and_failvalue_failures() {
        let mut report = report_with_measurement(Some(12.0));
        report.passed = false;
        report.accepted = false;
        let measurement = &mut report.measurements[0];
        measurement.raw_value = Some(-5.0);
        measurement.expected = Some(10.0);
        measurement.tolerance = Some(1.0);
        measurement.failure_limit = Some(4.0);
        measurement.failure_limit_exceeded = true;
        measurement.passed = false;
        measurement.error = Some("value misses GOAL".to_string());
        let reports = [report];

        let mut junit_bytes = Vec::new();
        write_junit_report(&mut junit_bytes, Path::new("measurement.xml"), &reports)
            .expect("write JUnit report");
        let junit = String::from_utf8(junit_bytes).expect("JUnit is UTF-8");
        assert!(junit.contains("GOAL failed"), "{junit}");
        assert!(junit.contains("FAILVALUE failed"), "{junit}");
        assert!(junit.contains("-5.000000e+00"), "{junit}");

        let mut tap_bytes = Vec::new();
        write_tap_report(&mut tap_bytes, Path::new("measurement.tap"), &reports)
            .expect("write TAP report");
        let tap = String::from_utf8(tap_bytes).expect("TAP is UTF-8");
        assert!(tap.contains("GOAL failed"), "{tap}");
        assert!(tap.contains("FAILVALUE failed"), "{tap}");
        assert!(tap.contains("-5.000000e+00"), "{tap}");
    }

    #[test]
    fn continuous_records_remain_distinct_in_json_csv_junit_and_tap() {
        let mut report = report_with_measurement(Some(0.5));
        report.passed = false;
        report.accepted = false;
        report.measurements = vec![
            MeasurementReport {
                source: None,
                unit: None,
                name: "crossings".into(),
                value: Some(0.5),
                raw_value: Some(0.5),
                expected: None,
                tolerance: None,
                failure_limit: Some(1.0),
                failure_limit_exceeded: false,
                passed: true,
                error: None,
                record_index: Some(0),
                event_axis: Some(0.5),
                trigger_axis: None,
                target_axis: None,
                aggregate_policy: Some("all_records_must_pass".into()),
            },
            MeasurementReport {
                source: None,
                unit: None,
                name: "crossings".into(),
                value: Some(1.5),
                raw_value: Some(1.5),
                expected: None,
                tolerance: None,
                failure_limit: Some(1.0),
                failure_limit_exceeded: true,
                passed: false,
                error: Some(
                    "continuous measurement magnitude 1.5e0 meets or exceeds FAILVALUE 1e0".into(),
                ),
                record_index: Some(1),
                event_axis: Some(1.5),
                trigger_axis: None,
                target_axis: None,
                aggregate_policy: Some("all_records_must_pass".into()),
            },
        ];
        let reports = [report];

        let mut json_bytes = Vec::new();
        write_measurement_json(&mut json_bytes, Path::new("continuous.json"), &reports)
            .expect("write continuous JSON");
        let json: serde_json::Value =
            serde_json::from_slice(&json_bytes).expect("parse continuous JSON");
        assert_eq!(json["total"], 2);
        assert_eq!(json["passed"], 1);
        assert_eq!(json["failed"], 1);
        assert_eq!(json["measurements"][0]["record_index"], 0);
        assert_eq!(json["measurements"][0]["event_axis"], 0.5);
        assert_eq!(json["measurements"][1]["raw_value"], 1.5);
        assert_eq!(json["measurements"][1]["failure_limit"], 1.0);
        assert_eq!(json["measurements"][1]["failure_limit_exceeded"], true);
        assert_eq!(
            json["measurements"][1]["aggregate_policy"],
            "all_records_must_pass"
        );

        let mut csv_bytes = Vec::new();
        write_measurement_csv(&mut csv_bytes, Path::new("continuous.csv"), &reports)
            .expect("write continuous CSV");
        let csv = String::from_utf8(csv_bytes).expect("CSV is UTF-8");
        let rows = parse_measurement_csv(&csv);
        assert_eq!(rows.len(), 2, "{csv}");
        assert_eq!(rows[0]["name"], "crossings");
        assert_eq!(rows[0]["record_index"], "0");
        assert_eq!(rows[0]["value"], "5.00000000000000000e-1");
        assert_eq!(rows[0]["passed"], "true");
        assert_eq!(rows[0]["aggregate_policy"], "all_records_must_pass");
        assert_eq!(rows[1]["record_index"], "1");
        assert_eq!(rows[1]["raw_value"], "1.50000000000000000e0");
        assert_eq!(rows[1]["failure_limit"], "1.00000000000000000e0");
        assert_eq!(rows[1]["failure_limit_exceeded"], "true");
        assert_eq!(rows[1]["passed"], "false");
        assert_eq!(rows[1]["aggregate_policy"], "all_records_must_pass");

        let mut junit_bytes = Vec::new();
        write_junit_report(&mut junit_bytes, Path::new("continuous.xml"), &reports)
            .expect("write continuous JUnit");
        let junit = String::from_utf8(junit_bytes).expect("JUnit is UTF-8");
        let cases = parse_junit_testcases(&junit);
        let record_case = |index: usize| {
            cases
                .iter()
                .find(|case| case.name == format!("crossings[record {index}]"))
                .unwrap_or_else(|| panic!("JUnit testcase for record {index}: {junit}"))
        };
        let first = record_case(0);
        assert!(first.failures.is_empty(), "{junit}");
        assert!(
            first
                .system_out
                .iter()
                .any(|line| line.contains("aggregate_policy=all_records_must_pass")),
            "{junit}"
        );
        let second = record_case(1);
        assert_eq!(second.failures.len(), 1, "{junit}");
        assert!(second.failures[0].contains("FAILVALUE failed"), "{junit}");
        assert!(
            second.failures[0].contains("coordinate: axis=1.500000e+00"),
            "{junit}"
        );
        let contract = second.system_out.join(" ");
        assert!(contract.contains("raw_value=1.500000e+00"), "{junit}");
        assert!(contract.contains("FAILVALUE=1.000000e+00"), "{junit}");
        assert!(
            contract.contains("aggregate_policy=all_records_must_pass"),
            "{junit}"
        );

        let mut tap_bytes = Vec::new();
        write_tap_report(&mut tap_bytes, Path::new("continuous.tap"), &reports)
            .expect("write continuous TAP");
        let tap = String::from_utf8(tap_bytes).expect("TAP is UTF-8");
        let results = parse_tap_results(&tap);
        let tap_case = |index: usize| {
            results
                .iter()
                .find(|result| {
                    result
                        .description
                        .starts_with(&format!("crossings[record {index}]"))
                })
                .unwrap_or_else(|| panic!("TAP result for record {index}: {tap}"))
        };
        let first = tap_case(0);
        assert!(first.ok, "{tap}");
        assert_eq!(first.number, 2, "{tap}");
        assert!(
            first
                .diagnostics
                .iter()
                .any(|line| line.contains("raw_value=5.000000e-01")
                    && line.contains("aggregate_policy=all_records_must_pass")),
            "{tap}"
        );
        let second = tap_case(1);
        assert!(!second.ok, "{tap}");
        assert_eq!(second.number, 3, "{tap}");
        let diagnostics = second.diagnostics.join(" ");
        assert!(diagnostics.contains("FAILVALUE failed"), "{tap}");
        assert!(
            diagnostics.contains("aggregate_policy=all_records_must_pass"),
            "{tap}"
        );
    }

    /// Split the measurement CSV this module writes into header-keyed rows.
    ///
    /// The reader is the RFC 4180 subset `csv_escape` can produce: comma
    /// separators, optional double quoting, and a doubled quote inside a
    /// quoted field.
    fn parse_measurement_csv(source: &str) -> Vec<std::collections::HashMap<String, String>> {
        let mut records: Vec<Vec<String>> = Vec::new();
        let mut fields: Vec<String> = Vec::new();
        let mut field = String::new();
        let mut quoted = false;
        let mut characters = source.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '"' if quoted => {
                    if characters.peek() == Some(&'"') {
                        characters.next();
                        field.push('"');
                    } else {
                        quoted = false;
                    }
                }
                '"' => quoted = true,
                ',' if !quoted => fields.push(std::mem::take(&mut field)),
                '\r' if !quoted => {}
                '\n' if !quoted => {
                    fields.push(std::mem::take(&mut field));
                    records.push(std::mem::take(&mut fields));
                }
                other => field.push(other),
            }
        }
        assert!(!quoted, "CSV ends inside a quoted field");
        if !field.is_empty() || !fields.is_empty() {
            fields.push(field);
            records.push(fields);
        }

        let (header, rows) = records.split_first().expect("CSV has a header row");
        rows.iter()
            .map(|row| {
                assert_eq!(
                    row.len(),
                    header.len(),
                    "CSV row has the wrong arity: {row:?}"
                );
                header.iter().cloned().zip(row.iter().cloned()).collect()
            })
            .collect()
    }

    #[derive(Debug)]
    struct JUnitTestCase {
        name: String,
        failures: Vec<String>,
        system_out: Vec<String>,
    }

    /// Read the JUnit document this module writes as testcases with the text
    /// of their `failure` and `system-out` children.
    fn parse_junit_testcases(source: &str) -> Vec<JUnitTestCase> {
        let mut cases: Vec<JUnitTestCase> = Vec::new();
        for line in source.lines().map(str::trim) {
            if let Some(attributes) = line.strip_prefix("<testcase ") {
                cases.push(JUnitTestCase {
                    name: xml_attribute(attributes, "name"),
                    failures: Vec::new(),
                    system_out: Vec::new(),
                });
            } else if line.starts_with("<failure ") {
                let text = xml_element_text(line, "failure");
                cases
                    .last_mut()
                    .expect("<failure> appears inside a testcase")
                    .failures
                    .push(text);
            } else if line.starts_with("<system-out>") {
                let text = xml_element_text(line, "system-out");
                cases
                    .last_mut()
                    .expect("<system-out> appears inside a testcase")
                    .system_out
                    .push(text);
            }
        }
        assert!(
            source.trim_end().ends_with("</testsuites>"),
            "JUnit document is unterminated: {source}"
        );
        cases
    }

    fn xml_attribute(source: &str, name: &str) -> String {
        let key = format!("{name}=\"");
        let start = source
            .find(&key)
            .unwrap_or_else(|| panic!("attribute {name} in {source}"))
            + key.len();
        let end = start
            + source[start..]
                .find('"')
                .unwrap_or_else(|| panic!("closing quote for {name} in {source}"));
        xml_unescape(&source[start..end])
    }

    fn xml_element_text(source: &str, tag: &str) -> String {
        let open = source
            .find('>')
            .unwrap_or_else(|| panic!("opening tag in {source}"))
            + 1;
        let close = source
            .rfind(&format!("</{tag}>"))
            .unwrap_or_else(|| panic!("closing </{tag}> in {source}"));
        xml_unescape(&source[open..close])
    }

    fn xml_unescape(source: &str) -> String {
        source
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    }

    #[derive(Debug)]
    struct TapResult {
        number: usize,
        ok: bool,
        description: String,
        diagnostics: Vec<String>,
    }

    /// Read the TAP 13 document this module writes as numbered results with
    /// the diagnostic lines attached to each.
    fn parse_tap_results(source: &str) -> Vec<TapResult> {
        let mut lines = source.lines();
        assert_eq!(lines.next(), Some("TAP version 13"), "{source}");
        let plan = lines.next().expect("TAP document has a plan line");
        let planned: usize = plan
            .strip_prefix("1..")
            .unwrap_or_else(|| panic!("TAP plan line: {plan}"))
            .parse()
            .expect("TAP plan names a test count");

        assert_eq!(
            lines.next(),
            Some(format!("# run_id {}", crate::observability::run_id()).as_str())
        );
        let mut results: Vec<TapResult> = Vec::new();
        for line in lines {
            let trimmed = line.trim_start();
            if trimmed == "---" || trimmed == "..." {
                continue;
            }
            if let Some(diagnostic) = trimmed
                .strip_prefix("# ")
                .or_else(|| trimmed.strip_prefix("message: "))
            {
                results
                    .last_mut()
                    .expect("a TAP diagnostic follows a result")
                    .diagnostics
                    .push(diagnostic.trim_matches('\'').to_string());
                continue;
            }
            let (ok, rest) = if let Some(rest) = line.strip_prefix("not ok ") {
                (false, rest)
            } else if let Some(rest) = line.strip_prefix("ok ") {
                (true, rest)
            } else {
                panic!("unexpected TAP line: {line}");
            };
            let (number, description) = rest
                .split_once(" - ")
                .unwrap_or_else(|| panic!("TAP result names its test: {line}"));
            results.push(TapResult {
                number: number.trim().parse().expect("TAP result number"),
                ok,
                description: description.to_string(),
                diagnostics: Vec::new(),
            });
        }
        assert_eq!(
            results.len(),
            planned,
            "TAP plan disagrees with its results"
        );
        results
    }

    #[test]
    fn cancellation_run_status_is_failed_in_measurement_json_and_csv() {
        let reports = [SimulationReport {
            checks: Default::default(),
            accepted: false,
            backends: None,
            name: "deck [timed-out]".into(),
            netlist: "deck.cir".into(),
            passed: false,
            duration_secs: 0.0,
            error: Some("Simulation timed out after 1s".into()),
            error_details: None,
            measurements: vec![MeasurementReport {
                source: None,
                unit: None,
                name: "__rspice_run_status__".into(),
                value: None,
                raw_value: None,
                expected: None,
                tolerance: None,
                failure_limit: None,
                failure_limit_exceeded: false,
                passed: false,
                error: Some("Simulation timed out after 1s".into()),
                record_index: None,
                event_axis: None,
                trigger_axis: None,
                target_axis: None,
                aggregate_policy: None,
            }],
        }];

        let mut json_bytes = Vec::new();
        write_measurement_json(&mut json_bytes, Path::new("measurement.json"), &reports)
            .expect("write measurement JSON");
        let json: serde_json::Value =
            serde_json::from_slice(&json_bytes).expect("parse measurement JSON");
        assert_eq!(json["failed"], 1);
        assert_eq!(json["measurements"][0]["name"], "__rspice_run_status__");
        assert_eq!(json["measurements"][0]["passed"], false);
        assert_eq!(json["measurements"][0]["run"], "deck [timed-out]");

        let path = std::env::temp_dir().join(format!(
            "rspice_cancel_measurement_{}.csv",
            std::process::id()
        ));
        CsvMeasReporter::write(&reports, &path).expect("write measurement CSV");
        let csv = std::fs::read_to_string(&path).expect("read measurement CSV");
        assert!(csv.contains("__rspice_run_status__"), "{csv}");
        assert!(
            csv.contains(",false,Simulation timed out after 1s,deck [timed-out]"),
            "{csv}"
        );
        let _ = std::fs::remove_file(path);
    }
}
