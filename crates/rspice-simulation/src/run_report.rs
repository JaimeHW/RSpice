//! What a transient found beyond its rows, in the words a run states it: the
//! steady state its `STEADY` card stopped at, and the efficiency report's
//! summary. The CLI prints these lines, and the application's run log shows
//! the same ones.

use rspice_core::engine::{
    EfficiencyPick, EfficiencyReport, SteadyStateClock, TransientSteadyState,
};

/// What a steady-state run found: when, after how many cycles of what clock,
/// the window it kept and whether the start-up before it was, and the state
/// that settled last with its residual. A run that found none says so, and
/// which state had not settled. The run's warning, when it has one, is the
/// engine's own line.
pub fn steady_state_lines(steady: &TransientSteadyState) -> Vec<String> {
    let period = match (steady.period, steady.switching_frequency()) {
        (Some(period), Some(frequency)) => format!(
            " of {}, a switching frequency of {}",
            si_seconds(period),
            si_hertz(frequency)
        ),
        _ => String::new(),
    };
    let clock = match &steady.clock {
        SteadyStateClock::Sources => "the sources' common period".to_owned(),
        SteadyStateClock::Node(node) => format!("the rising crossings of node {node}"),
    };
    let Some(detected) = steady.detected_at else {
        let mut lines = vec![format!(
            "Steady state not reached: {} cycles{period} counted by {clock}",
            steady.cycles
        )];
        if let Some((element, residual)) = &steady.last_settled {
            lines.push(format!(
                "{element} had not settled: its change over the last cycle was {residual:.3e} \
                 of its swing"
            ));
        }
        return lines;
    };
    let mut lines = vec![format!(
        "Steady state reached at {} after {} cycles{period}, counted by {clock}",
        si_seconds(detected),
        steady.cycles
    )];
    if let Some((start, end)) = steady.window {
        lines.push(format!(
            "Steady-state window: {} to {}{}",
            si_seconds(start),
            si_seconds(end),
            if steady.discarded_startup {
                "; the start-up before it was discarded"
            } else {
                "; the start-up before it is kept"
            }
        ));
    }
    if let Some((element, residual)) = &steady.last_settled {
        lines.push(format!(
            "{element} settled last: its change over the last cycle was {residual:.3e} of its \
             swing"
        ));
    }
    lines
}

/// The efficiency report in one line: its efficiency, and what its input
/// delivers and its load absorbs. The full report is the CLI's, and the
/// efficiency sheet's.
pub fn efficiency_summary(report: &EfficiencyReport) -> String {
    let efficiency = report.efficiency.map_or_else(
        || "not computed".to_owned(),
        |efficiency| format!("{:.4}%", 100.0 * efficiency),
    );
    format!(
        "Efficiency: {efficiency}; input: {}; load: {}",
        side(&report.input, report.input_power, "delivers"),
        side(&report.load, report.output_power, "absorbs"),
    )
}

/// `path` as a person reads it: without the `\\?\` prefix a canonical Windows
/// path carries, wherever the path has a plain spelling. A device path keeps
/// it, since it has no other.
pub fn shown_path(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    match text.strip_prefix(r"\\?\") {
        Some(drive)
            if drive
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                && drive.get(1..3) == Some(":\\") =>
        {
            drive.to_owned()
        }
        _ => text,
    }
}

/// One side of the report: the device and its power, or that it is not
/// settled.
fn side(pick: &EfficiencyPick, power: Option<f64>, verb: &str) -> String {
    match (pick, power) {
        (EfficiencyPick::Device(name), Some(power)) => format!("{name} {verb} {}", si(power, "W")),
        _ => "not settled".to_owned(),
    }
}

/// A time with an SI prefix: `1.25 ms`, `500 us`.
pub fn si_seconds(seconds: f64) -> String {
    if seconds == 0.0 || !seconds.is_finite() {
        return format!("{seconds} s");
    }
    let (scale, unit) = [
        (1.0, "s"),
        (1e-3, "ms"),
        (1e-6, "us"),
        (1e-9, "ns"),
        (1e-12, "ps"),
        (1e-15, "fs"),
    ]
    .into_iter()
    .find(|(scale, _)| seconds.abs() >= *scale * (1.0 - 1e-12))
    .unwrap_or((1e-15, "fs"));
    trimmed(seconds / scale, unit)
}

/// A frequency with an SI prefix: `500 kHz`, `1.25 MHz`.
fn si_hertz(hertz: f64) -> String {
    let (scale, unit) = [(1e9, "GHz"), (1e6, "MHz"), (1e3, "kHz"), (1.0, "Hz")]
        .into_iter()
        .find(|(scale, _)| hertz.abs() >= *scale * (1.0 - 1e-12))
        .unwrap_or((1.0, "Hz"));
    trimmed(hertz / scale, unit)
}

/// `value` to six decimals with its trailing zeros dropped, then `unit`.
fn trimmed(value: f64, unit: &str) -> String {
    let value = format!("{value:.6}");
    let value = value.trim_end_matches('0').trim_end_matches('.');
    format!("{value} {unit}")
}

/// `value` with an SI prefix and four significant digits: `5.94 W`,
/// `-12.3 mJ`, `0 A`.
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
    use super::shown_path;
    use std::path::Path;

    /// A canonical drive or share path reads as it is typed; a device path,
    /// which has no other spelling, and a plain path stay as they are.
    #[test]
    fn a_shown_path_drops_the_verbatim_prefix_where_it_has_a_plain_spelling() {
        let cases = [
            (r"\\?\C:\work\out.wav", r"C:\work\out.wav"),
            (r"\\?\UNC\server\share\out.wav", r"\\server\share\out.wav"),
            (r"\\?\Volume{1}\out.wav", r"\\?\Volume{1}\out.wav"),
            ("/home/work/out.wav", "/home/work/out.wav"),
        ];
        for (path, shown) in cases {
            assert_eq!(shown_path(Path::new(path)), shown, "{path}");
        }
    }
}
