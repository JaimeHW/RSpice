//! How a formula writes the name of a stored signal.

use super::ast::CalculatorExpr;
use super::spice_parser::try_parse;

/// The text that reads the signal stored as `name` in a formula: the name
/// itself where it reads back as that one signal, else the name in quotation
/// marks, as `"I(VD) [VG=1.5; point 2]"` or `"gain-1"` need.
///
/// A complex signal is stored as its magnitude, `|V(out)|`, and its phase; a
/// formula reads it whole by its own name, `V(out)`.
#[must_use]
pub fn signal_formula(name: &str) -> String {
    let own = |stored: &str, before: &str, after: &str| {
        stored
            .strip_prefix(before)
            .and_then(|rest| rest.strip_suffix(after))
            .map(str::to_owned)
    };
    if let Some(signal) = own(name, "phase(", ")") {
        return format!("phase({})", signal_formula(&signal));
    }
    let name = own(name, "|", "|").unwrap_or_else(|| name.to_owned());
    if reads(&name, &name) {
        return name;
    }
    let quoted = format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""));
    if reads(&quoted, &name) {
        return quoted;
    }
    // A node may be named like one of the calculator's own words, `time` or
    // `low`: it is read as the voltage there.
    let voltage = format!("V({name})");
    if reads(&voltage, &voltage) {
        voltage
    } else {
        quoted
    }
}

/// Whether the formula `text` is the signal `name` alone.
fn reads(text: &str, name: &str) -> bool {
    matches!(
        try_parse(text),
        Ok(CalculatorExpr::WaveformRef { signal, dataset: None })
            if signal.eq_ignore_ascii_case(name)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calculator::retained::find_waveform;
    use crate::waveform::RetainedWaveform;

    #[test]
    fn a_stored_name_is_written_so_that_it_reads_as_that_signal() {
        for (stored, formula) in [
            ("V(out)", "V(out)"),
            ("I(R1)", "I(R1)"),
            ("out", "out"),
            ("x1.out", "x1.out"),
            ("|V(out)|", "V(out)"),
            ("phase(V(out))", "phase(V(out))"),
            ("D(q[3:0])", "D(q[3:0])"),
            ("I(VD) [VG=1.5; point 2]", "\"I(VD) [VG=1.5; point 2]\""),
            ("V(out) [forward]", "\"V(out) [forward]\""),
            ("@M1[id]", "\"@M1[id]\""),
            ("gain dB", "\"gain dB\""),
            ("gain-1", "\"gain-1\""),
            ("\u{394}V", "\"\u{394}V\""),
            ("a \"b\"", "\"a \\\"b\\\"\""),
            ("time", "V(time)"),
        ] {
            assert_eq!(signal_formula(stored), formula, "{stored}");
            // The calculator finds the stored signal by what was written.
            if !stored.starts_with("phase(") {
                let Ok(CalculatorExpr::WaveformRef { signal, .. }) = try_parse(formula) else {
                    panic!("{formula} is not one signal");
                };
                let waves = [
                    RetainedWaveform::new("other", vec![0.0], vec![0.0]),
                    RetainedWaveform::new(stored, vec![0.0], vec![1.0]),
                ];
                let found = find_waveform(&waves, &signal).expect(stored);
                assert_eq!(found.name, stored);
            }
        }
    }
}
