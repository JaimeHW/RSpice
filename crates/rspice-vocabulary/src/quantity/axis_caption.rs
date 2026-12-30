//! What an axis says beside its values, on screen and on paper alike.

/// What the gutter says beside an abscissa's values: the quantity, then the
/// unit — "TIME · s", "FREQ · Hz", "TEMP · °C", "VD · V", "XBRIDGE.dR".
/// Time and frequency are named by their unit where the axis gives no name
/// of its own, and a generic quantity word is set in capitals as they are.
/// Any other quantity is a name and keeps the case it was written in: a
/// signal or a function of one ("V(in)", "Re L(jω)"), a parameter, a
/// measure or a source ("bandwidth · Hz"), since a node's name is
/// case-sensitive and `j` is the imaginary unit; a one-letter symbol ("t",
/// "f") names no more than its unit does. A name that already states the
/// unit in brackets at its end ("time (s)", "freq [Hz]") says it once. An
/// axis with a unit but no quantity ("UI", "Re") states the unit alone.
///
/// The tick values themselves are SI-prefixed bare numbers, so the gutter is
/// where the axis states its unit, once, for the whole row. A plot on screen
/// and the same plot printed say it alike.
#[must_use]
pub fn axis_caption(quantity: &str, unit: &str) -> String {
    axis_caption_read_in(quantity, unit, unit)
}

/// [`axis_caption`] of an abscissa stored in `unit` whose values are written
/// in `shown`. The stored unit says what they measure: "f" in hertz is a
/// frequency when it is read in rad/s too.
#[must_use]
pub fn axis_caption_read_in(quantity: &str, unit: &str, shown: &str) -> String {
    let quantity = without_stated_unit(quantity.trim(), unit);
    let named = quantity.chars().count() > 1 && !names_a_generic_quantity(quantity);
    let name = match unit {
        _ if named => quantity.to_owned(),
        "s" => "TIME".to_owned(),
        // A sweep measured from a carrier is not a frequency the circuit
        // runs at: 1 kHz on it is 1 kHz away from the carrier.
        "Hz" if names_an_offset(quantity) => "OFFSET".to_owned(),
        "Hz" => "FREQ".to_owned(),
        // ASCII only: an uppercase σ is Σ, the summation sign.
        _ if names_a_generic_quantity(quantity) => quantity.to_ascii_uppercase(),
        _ => quantity.to_owned(),
    };
    match (name.is_empty(), shown.is_empty()) {
        (true, _) => shown.to_owned(),
        (false, true) => name,
        (false, false) => format!("{name} \u{b7} {shown}"),
    }
}

/// `quantity` without a last bracket that holds exactly `unit`: "time (s)"
/// and "freq [Hz]" as "time" and "freq", where the axis is in seconds and
/// hertz. A bracket that holds another unit, or anything else, stays.
fn without_stated_unit<'a>(quantity: &'a str, unit: &str) -> &'a str {
    if unit.is_empty() {
        return quantity;
    }
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(inner) = quantity.strip_suffix(close)
            && let Some(at) = inner.rfind(open)
            && inner[at + open.len_utf8()..].trim() == unit
        {
            let name = inner[..at].trim_end();
            if !name.is_empty() {
                return name;
            }
        }
    }
    quantity
}

/// The words an abscissa is labelled with when it names a kind of quantity,
/// or the unit it is measured in, rather than a signal, a parameter or a
/// source.
const GENERIC_QUANTITY_WORDS: &[&str] = &[
    "time",
    "frequency",
    "freq",
    "hertz",
    "second",
    "seconds",
    "temperature",
    "temp",
    "iteration",
    "iter",
    "mode",
    "offset",
    "output",
    "probe",
    "parameter",
    "sweep",
    "value",
    "voltage",
    "current",
    "magnitude",
    "phase",
    "trial",
    "sample",
    "index",
];

/// Whether `quantity` is made only of generic quantity words ("temp",
/// "Output frequency"), as against a name a netlist or a reader gave.
fn names_a_generic_quantity(quantity: &str) -> bool {
    !quantity.is_empty()
        && quantity.split_whitespace().all(|word| {
            GENERIC_QUANTITY_WORDS
                .iter()
                .any(|generic| generic.eq_ignore_ascii_case(word))
        })
}

/// Whether the generic name `quantity` says its sweep is an offset from a
/// carrier ("Offset", "Probe offset", "Offset Frequency").
fn names_an_offset(quantity: &str) -> bool {
    quantity
        .split_whitespace()
        .any(|word| word.eq_ignore_ascii_case("offset"))
}

#[cfg(test)]
mod tests {
    use super::{axis_caption, axis_caption_read_in};

    #[test]
    fn a_frequency_read_in_radians_per_second_is_still_named_as_one() {
        let caption = |quantity| axis_caption_read_in(quantity, "Hz", "rad/s");
        assert_eq!(caption("f"), "FREQ \u{b7} rad/s");
        assert_eq!(caption("Offset frequency"), "OFFSET \u{b7} rad/s");
        assert_eq!(caption("bandwidth [Hz]"), "bandwidth \u{b7} rad/s");
    }

    #[test]
    fn the_gutter_names_the_quantity_with_its_unit() {
        assert_eq!(axis_caption("t", "s"), "TIME \u{b7} s");
        assert_eq!(axis_caption("", "Hz"), "FREQ \u{b7} Hz");
        assert_eq!(axis_caption("f", "Hz"), "FREQ \u{b7} Hz");
        assert_eq!(axis_caption("frequency", "Hz"), "FREQ \u{b7} Hz");
        // HSPICE names an AC file's abscissa by its unit.
        assert_eq!(axis_caption("HERTZ", "Hz"), "FREQ \u{b7} Hz");
        assert_eq!(axis_caption("bandwidth", "Hz"), "bandwidth \u{b7} Hz");
        assert_eq!(axis_caption("settling time", "s"), "settling time \u{b7} s");
        assert_eq!(axis_caption("VD", "V"), "VD \u{b7} V");
        assert_eq!(axis_caption("temp", "\u{b0}C"), "TEMP \u{b7} \u{b0}C");
        assert_eq!(axis_caption("Temperature", "C"), "TEMPERATURE \u{b7} C");
        assert_eq!(axis_caption("iteration", ""), "ITERATION");
        assert_eq!(axis_caption("Probe offset", ""), "PROBE OFFSET");
        // A sweep measured from a carrier says so; an absolute one does not.
        assert_eq!(axis_caption("Offset", "Hz"), "OFFSET \u{b7} Hz");
        assert_eq!(axis_caption("Probe offset", "Hz"), "OFFSET \u{b7} Hz");
        assert_eq!(axis_caption("Offset Frequency", "Hz"), "OFFSET \u{b7} Hz");
        assert_eq!(axis_caption("Output frequency", "Hz"), "FREQ \u{b7} Hz");
        // A name keeps its own spelling: its case is data.
        assert_eq!(axis_caption("Ibias", "A"), "Ibias \u{b7} A");
        assert_eq!(axis_caption("XBRIDGE.dR", ""), "XBRIDGE.dR");
        assert_eq!(axis_caption("V(out)", "V"), "V(out) \u{b7} V");
        assert_eq!(axis_caption("z", ""), "z");
        assert_eq!(axis_caption("σ", "rad/s"), "σ · rad/s");
        // An axis with a unit but no quantity states the unit alone, and an
        // axis with neither says nothing.
        assert_eq!(axis_caption("", "UI"), "UI");
        assert_eq!(axis_caption("Re L(j\u{3c9})", ""), "Re L(j\u{3c9})");
        assert_eq!(axis_caption("V(in)", "V"), "V(in) \u{b7} V");
        assert_eq!(axis_caption("", ""), "");
    }

    #[test]
    fn a_unit_the_name_states_in_brackets_is_said_once() {
        assert_eq!(axis_caption("Time (s)", "s"), "TIME \u{b7} s");
        assert_eq!(axis_caption("freq [Hz]", "Hz"), "FREQ \u{b7} Hz");
        assert_eq!(axis_caption("bandwidth [Hz]", "Hz"), "bandwidth \u{b7} Hz");
        assert_eq!(axis_caption("Vin (V)", "V"), "Vin \u{b7} V");
        // A bracket that holds another unit, or a node, is part of the name.
        assert_eq!(axis_caption("delay (ns)", "s"), "delay (ns) \u{b7} s");
        assert_eq!(axis_caption("V(out)", "V"), "V(out) \u{b7} V");
        assert_eq!(axis_caption("bus[3]", ""), "bus[3]");
    }
}
