//! The efficiency report a transient prints after its steady-state lines: the window it covers,
//! the input, output and drive power, the change in stored energy, the efficiency, each device's
//! RMS and peak current and average dissipation, largest loss first, and the energy checksum.

use std::sync::{Mutex, OnceLock};

use rspice_core::engine::{EfficiencyPick, EfficiencyReport, EfficiencyWindow};

use super::RunContext;
use crate::cli::CliError;

/// The reports whose checksum failed in this invocation, each as its error line says it.
fn failures() -> &'static Mutex<Vec<String>> {
    static FAILURES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    FAILURES.get_or_init(Default::default)
}

/// The failed checksums of every run this invocation printed a report for. Each fails the
/// invocation as a failed check does.
pub(super) fn checksum_failures() -> Vec<String> {
    failures()
        .lock()
        .map(|failures| failures.clone())
        .unwrap_or_default()
}

/// Print `report`. A checksum the Newton tolerance does not explain, or a device family the
/// ledger could not read, is reported on stderr as an error, naming the residual, and fails the
/// invocation.
pub(super) fn report_efficiency(
    ctx: &RunContext<'_>,
    report: &EfficiencyReport,
) -> Result<(), CliError> {
    use crate::console::{line, si_seconds};
    if !report.checksum_holds() {
        let failure = checksum_failure(report);
        crate::observability::diagnostic("energy_checksum", None, format_args!("Error: {failure}"));
        if let Ok(mut failures) = failures().lock() {
            failures.push(failure);
        }
    }
    if ctx.quiet {
        return Ok(());
    }
    let (start, end) = report.window;
    let window = match report.window_kind {
        EfficiencyWindow::SteadyState => "the steady-state window",
        EfficiencyWindow::LastPeriod => "the last whole period of the clock",
        EfficiencyWindow::WholeRun => "the whole run",
        EfficiencyWindow::Chosen => "the chosen window",
    };
    line(format_args!(
        "Efficiency report over {window}, {} to {}:",
        si_seconds(start),
        si_seconds(end)
    ))?;
    match report.efficiency {
        Some(efficiency) => line(format_args!("  Efficiency: {:.4}%", 100.0 * efficiency))?,
        None => line(format_args!(
            "  Efficiency: not computed; {}",
            unsettled(report)
        ))?,
    }
    line(format_args!(
        "  Input: {}; output: {}; drive: {} from the other sources",
        side(&report.input, report.input_power, "delivers"),
        side(&report.load, report.output_power, "absorbs"),
        si(report.drive_power, "W")
    ))?;
    line(format_args!(
        "  Stored energy change: {} ({} over the window)",
        si(report.stored_energy_change, "J"),
        si(report.stored_energy_change / report.span(), "W")
    ))?;
    let name_width = report
        .devices
        .iter()
        .map(|device| device.name.len())
        .chain(["Device".len()])
        .max()
        .unwrap_or(0);
    line(format_args!(
        "  {:<name_width$}  {:>11}  {:>11}  {:>12}",
        "Device", "Irms", "Ipeak", "Dissipation"
    ))?;
    for device in &report.devices {
        line(format_args!(
            "  {:<name_width$}  {:>11}  {:>11}  {:>12}",
            device.name,
            si(device.irms, "A"),
            si(device.ipeak, "A"),
            si(device.dissipation, "W")
        ))?;
    }
    if report.checksum_holds() {
        line(format_args!(
            "  Energy checksum: {}, within the Newton tolerance of {}",
            si(report.checksum, "J"),
            si(report.checksum_tolerance, "J")
        ))?;
    } else {
        line(format_args!(
            "  Energy checksum failed: {}",
            checksum_failure(report)
        ))?;
    }
    Ok(())
}

/// Why the report gives no efficiency: the input or the load the deck must name.
fn unsettled(report: &EfficiencyReport) -> String {
    let mut reasons = Vec::new();
    for (pick, role, option) in [
        (&report.input, "input", "EFFINPUT"),
        (&report.load, "load", "EFFLOAD"),
    ] {
        match pick {
            EfficiencyPick::Device(_) => {}
            EfficiencyPick::Ambiguous(candidates) if candidates.is_empty() => reasons.push(
                format!("no device is the {role}; name it with .OPTIONS {option}=<device>"),
            ),
            EfficiencyPick::Ambiguous(candidates) => reasons.push(format!(
                "the {role} could be any of {}; name one with .OPTIONS {option}=<device>",
                candidates.join(", ")
            )),
        }
    }
    if reasons.is_empty() {
        "the input delivered no more than the reactances stored".to_owned()
    } else {
        reasons.join("; ")
    }
}

fn side(pick: &EfficiencyPick, power: Option<f64>, verb: &str) -> String {
    match (pick, power) {
        (EfficiencyPick::Device(name), Some(power)) => format!("{name} {verb} {}", si(power, "W")),
        _ => "not settled".to_owned(),
    }
}

fn checksum_failure(report: &EfficiencyReport) -> String {
    let mut failure = format!(
        "the devices' energies over the window sum to {}, not to zero within the Newton \
         tolerance of {}",
        si(report.checksum, "J"),
        si(report.checksum_tolerance, "J")
    );
    if !report.uncovered.is_empty() {
        let families: Vec<String> = report
            .uncovered
            .iter()
            .map(|(family, count)| format!("{count} {family}"))
            .collect();
        failure.push_str(&format!(
            "; the ledger cannot read the terminal currents of {}, whose power is missing",
            families.join(", ")
        ));
    }
    failure
}

/// `value` with an SI prefix and four significant digits: `5.94 W`, `-12.3 mJ`, `0 A`.
fn si(value: f64, unit: &str) -> String {
    if value == 0.0 || !value.is_finite() {
        return format!("{value} {unit}");
    }
    let (scale, prefix) = [
        (1e9, "G"),
        (1e6, "M"),
        (1e3, "k"),
        (1.0, ""),
        (1e-3, "m"),
        (1e-6, "u"),
        (1e-9, "n"),
        (1e-12, "p"),
        (1e-15, "f"),
    ]
    .into_iter()
    .find(|(scale, _)| value.abs() >= *scale * (1.0 - 1e-12))
    .unwrap_or((1e-15, "f"));
    let scaled = value / scale;
    let decimals = 3usize.saturating_sub(scaled.abs().log10().floor().max(0.0) as usize);
    let text = format!("{scaled:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    format!("{text} {prefix}{unit}")
}

#[cfg(test)]
mod tests {
    use super::si;

    #[test]
    fn values_print_with_four_significant_digits_and_an_si_prefix() {
        assert_eq!(si(5.94, "W"), "5.94 W");
        assert_eq!(si(-0.012346, "J"), "-12.35 mJ");
        assert_eq!(si(1234.6, "W"), "1.235 kW");
        assert_eq!(si(0.0, "A"), "0 A");
        assert_eq!(si(2.5e-10, "J"), "250 pJ");
    }
}
