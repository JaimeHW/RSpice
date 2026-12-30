//! A quantity typed into a Results field, read as the exact inverse of how
//! Results prints it: `10 MHz` is ten megahertz and `2 mHz` two millihertz,
//! the minus sign is the printed one or a hyphen, and the unit may stand
//! after the number or be left out. A deck's `10meg` reads as well.

use super::{SI_MIN, SI_PREFIXES, fmt_si_significant, reads_at_fixed_places, unit_takes_prefix};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

/// The most significant digits a value is taken to have been typed with.
const TYPED_DIGITS: usize = 12;
/// The significant digits a field shows of a value that was computed.
const COMPUTED_DIGITS: usize = 6;

/// The unit a field prints its value in and reads it back in.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldUnit {
    symbol: String,
    /// How many of the unit one of the stored unit is: 2π where a frequency
    /// kept in hertz is shown in radians per second.
    per_stored: f64,
}

impl FieldUnit {
    /// The unit `symbol`, which the value is stored in as well.
    pub fn new(symbol: impl Into<String>) -> Self {
        Self {
            symbol: symbol.into(),
            per_stored: 1.0,
        }
    }

    /// The unit a value stored in `symbol` is shown in: a frequency in the
    /// one Frequency display chose, any other quantity in its own.
    pub fn shown(symbol: &str, policy: QuantityPresentationPolicy) -> Self {
        if symbol != "Hz" {
            return Self::new(symbol);
        }
        let (per_stored, _, symbol) = policy.frequency_axis_transform();
        Self {
            symbol: symbol.to_owned(),
            per_stored,
        }
    }

    /// The unit a plot's level stored in `symbol` is shown in: an angle in
    /// the one Angle display chose, any other quantity in its own.
    pub fn shown_level(symbol: &str, policy: QuantityPresentationPolicy) -> Self {
        let (per_degree, _, shown) = policy.degree_axis_transform();
        match symbol {
            "\u{b0}" => Self::scaled(shown, per_degree),
            "rad" => Self::scaled(shown, per_degree * 180.0 / std::f64::consts::PI),
            _ => Self::new(symbol),
        }
    }

    /// The unit `symbol`, `per_stored` of which are one of the stored unit.
    pub fn scaled(symbol: impl Into<String>, per_stored: f64) -> Self {
        Self {
            symbol: symbol.into(),
            per_stored,
        }
    }

    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    /// The stored `value` in this unit.
    pub fn of_stored(&self, value: f64) -> f64 {
        value * self.per_stored
    }

    /// The stored `value` as a field shows it: a value that was typed with
    /// all its digits, so that a reader who edits it sees the whole of it,
    /// and one that was computed to six.
    pub fn print(&self, value: f64) -> String {
        let value = value * self.per_stored;
        // A typed value ends well before the digits of a double do.
        let typed = format!("{value:.*e}", TYPED_DIGITS - 1)
            .parse::<f64>()
            .is_ok_and(|short| (short - value).abs() <= value.abs() * 1.0e-14);
        let digits = if typed { TYPED_DIGITS } else { COMPUTED_DIGITS };
        fmt_si_significant(value, &self.symbol, digits)
    }

    /// The stored value that `typed` stands for beside `limit`, a value the
    /// sheet prints: `limit` itself where the two print alike. A limit that
    /// was computed is printed to six digits, and a reader who types what
    /// the sheet says means the limit, not the number its digits round to.
    pub fn as_printed(&self, typed: f64, limit: f64) -> f64 {
        if self.print(typed) == self.print(limit) {
            limit
        } else {
            typed
        }
    }

    /// The stored `values` as a field that holds several shows them: each
    /// with its prefix alone, `10k, 100k, 1M`, the unit left to what stands
    /// beside the field.
    pub fn print_list(&self, values: &[f64]) -> String {
        let bare = |value: &f64| {
            let text = self.print(*value);
            let text = text.strip_suffix(self.symbol.as_str()).unwrap_or(&text);
            text.replace(' ', "")
        };
        values.iter().map(bare).collect::<Vec<_>>().join(", ")
    }

    /// The stored value of what a reader typed: a number, an SI prefix as
    /// the sheets print it, and the unit, the prefix or the unit or
    /// both left out as they like. A frequency may also carry the other of
    /// its two units.
    ///
    /// # Errors
    /// Why the text is not such a value, in a sentence for the reader.
    pub fn read(&self, text: &str) -> Result<f64, String> {
        self.value(text).ok_or_else(|| self.refusal(text))
    }

    /// The stored values of what a reader typed for several, apart by
    /// spaces, commas or semicolons: `10k, 1 MHz`. None were typed in an
    /// empty text.
    ///
    /// # Errors
    /// Why one of them is not such a value, in a sentence for the reader.
    pub fn read_list(&self, text: &str) -> Result<Vec<f64>, String> {
        self.entries(text)
            .into_iter()
            .map(|entry| self.read(entry))
            .collect()
    }

    /// The values `text` lists, each as it was typed, with its prefix and
    /// unit: a word that starts no number belongs to the number before it,
    /// unless a comma or a semicolon stands between them.
    fn entries<'a>(&self, text: &'a str) -> Vec<&'a str> {
        // A unit of several words may have a number among them, as
        // `dB re 1 A rms` does; it scales nothing, so it is passed over.
        let words = if self.symbol.contains(' ') {
            text.replace(&self.symbol, &" ".repeat(self.symbol.len()))
        } else {
            text.to_owned()
        };
        let mut entries = Vec::new();
        let mut entry = |from: usize, to: usize| {
            let typed = words[from..to].trim_start();
            let start = to - typed.len();
            let typed = typed.trim_end();
            if !typed.is_empty() {
                entries.push(&text[start..start + typed.len()]);
            }
        };
        let (mut start, mut starts_a_word) = (0, true);
        for (index, character) in words.char_indices() {
            let separates = matches!(character, ',' | ';');
            let starts_a_number =
                character.is_ascii_digit() || matches!(character, '-' | '+' | '.' | '\u{2212}');
            if separates || (starts_a_word && starts_a_number) {
                entry(start, index);
                start = index + usize::from(separates);
            }
            starts_a_word = separates || character.is_whitespace();
        }
        entry(start, words.len());
        entries
    }

    fn value(&self, text: &str) -> Option<f64> {
        let text = spelled(text);
        let (number, exponent, rest) = split_number(&text)?;
        let own = (spelled(&self.symbol), self.per_stored);
        let other = match self.symbol.as_str() {
            "Hz" => Some(("rad/s".to_owned(), std::f64::consts::TAU)),
            "rad/s" => Some(("Hz".to_owned(), self.per_stored / std::f64::consts::TAU)),
            _ => None,
        };
        let (decade, per_stored) = std::iter::once(own)
            .chain(other)
            .find_map(|(symbol, per_stored)| Some((decade_of(rest, &symbol)?, per_stored)))?;
        let value: f64 = format!("{number}e{}", exponent.checked_add(decade)?)
            .parse()
            .ok()?;
        let value = value / per_stored;
        value.is_finite().then_some(value)
    }

    fn refusal(&self, text: &str) -> String {
        let text = text.trim();
        let example = self.example();
        if text.is_empty() {
            format!("Type a value, such as {example}.")
        } else if self.symbol.is_empty() {
            format!("\u{201c}{text}\u{201d} is not a number. Type one such as {example}.")
        } else {
            format!(
                "\u{201c}{text}\u{201d} is not a value in {}. Type one such as {example}.",
                self.symbol
            )
        }
    }

    /// A value of the size such a field usually takes.
    fn example(&self) -> String {
        let value = match self.symbol.as_str() {
            "Hz" | "rad/s" => 1.0e7,
            "" => 0.5,
            symbol if reads_at_fixed_places(symbol) && symbol != "\u{b0}" => {
                return format!("\u{2212}3 {symbol}");
            }
            symbol if unit_takes_prefix(symbol) => 1.0e-2,
            _ => 45.0,
        };
        fmt_si_significant(value, &self.symbol, 3)
    }
}

/// `text` with its spaces left out, and the one spelling this module compares
/// of the minus sign and of micro.
fn spelled(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_whitespace())
        .map(|character| match character {
            '\u{2212}' => '-',
            '\u{3bc}' => '\u{b5}',
            other => other,
        })
        .collect()
}

/// The number `text` starts with, its exponent, and what follows. An `e`
/// with no digits after it is left to what follows: `5E` is five exa.
fn split_number(text: &str) -> Option<(&str, i32, &str)> {
    let bytes = text.as_bytes();
    let digits_from = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let sign = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let whole = digits_from(sign);
    let mut end = sign + whole;
    let mut fraction = 0;
    if bytes.get(end) == Some(&b'.') {
        fraction = digits_from(end + 1);
        end += 1 + fraction;
    }
    if whole + fraction == 0 {
        return None;
    }
    let number = &text[..end];
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let from = end + 1 + usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let count = if from <= bytes.len() {
            digits_from(from)
        } else {
            0
        };
        if count > 0 {
            let exponent = text[end + 1..from + count].parse().ok()?;
            return Some((number, exponent, &text[from + count..]));
        }
    }
    Some((number, 0, &text[end..]))
}

/// The power of ten `rest`, the text after a number, scales it by, when it
/// is a prefix, `symbol`, both or nothing. The unit is looked for first, so
/// that `5 m` along a length is five metres and `5 T` in a field five tesla.
fn decade_of(rest: &str, symbol: &str) -> Option<i32> {
    if rest.is_empty() || rest == symbol {
        return Some(0);
    }
    prefixed(rest, |unit| unit.is_empty() || unit == symbol)
        .or_else(|| same_unit(rest, symbol).then_some(0))
        .or_else(|| prefixed(rest, |unit| same_unit(unit, symbol)))
}

/// The decade of the prefix `rest` starts with, when what follows it is a
/// unit `is_unit` takes.
fn prefixed(rest: &str, is_unit: impl Fn(&str) -> bool) -> Option<i32> {
    if let Some(head) = rest.get(..3)
        && head.eq_ignore_ascii_case("meg")
        && is_unit(&rest[3..])
    {
        return Some(6);
    }
    let first = rest.chars().next()?;
    let index = match first {
        'u' => Some(2 + SI_PREFIXES.iter().position(|prefix| *prefix == "p")?),
        'K' => SI_PREFIXES.iter().position(|prefix| *prefix == "k"),
        _ => SI_PREFIXES
            .iter()
            .position(|prefix| prefix.chars().eq([first])),
    }?;
    is_unit(&rest[first.len_utf8()..]).then(|| 3 * (SI_MIN + index as i32))
}

/// Whether `text` names `symbol` in another common spelling: in small
/// letters, an ohm or a degree in words, or a level in decibels without what
/// it is referred to.
fn same_unit(text: &str, symbol: &str) -> bool {
    text.eq_ignore_ascii_case(symbol)
        || match symbol {
            "\u{3a9}" => text.eq_ignore_ascii_case("ohm") || text.eq_ignore_ascii_case("ohms"),
            "\u{b0}" => text.eq_ignore_ascii_case("deg"),
            _ => text == "dB" && reads_at_fixed_places(symbol) && symbol.starts_with("dB"),
        }
}

#[cfg(test)]
mod tests {
    use super::super::{fmt_column_reading, fmt_reading};
    use super::*;
    use rspice_vocabulary::quantity::FrequencyDisplay;

    fn read(text: &str, unit: &str) -> Option<f64> {
        FieldUnit::new(unit).read(text).ok()
    }

    #[test]
    fn a_field_reads_back_every_value_it_prints() {
        const UNITS: [&str; 16] = [
            "",
            "V",
            "A",
            "Hz",
            "s",
            "\u{3a9}",
            "F",
            "K",
            "m",
            "T",
            "\u{b0}C",
            "\u{b0}",
            "dB",
            "dB re 1 A rms",
            "V\u{b2}/Hz",
            "nV/\u{221a}Hz",
        ];
        for unit in UNITS {
            let field = FieldUnit::new(unit);
            for decade in -27..=27 {
                for mantissa in [1.0, -2.5, 9.9996, -7.123_456_789_012_345] {
                    let value = mantissa * 10_f64.powi(decade);
                    for digits in [3, 4, 9, TYPED_DIGITS] {
                        for print in [fmt_reading, fmt_si_significant, fmt_column_reading] {
                            let printed = print(value, unit, digits);
                            let back = field.read(&printed).unwrap_or_else(|why| panic!("{why}"));
                            // What was read is what the text says: printed
                            // once more it is that number still.
                            let again = print(back, unit, digits);
                            assert_eq!(field.read(&again), Ok(back), "{printed}, then {again}");
                        }
                    }
                    let whole = field.read(&fmt_si_significant(value, unit, 17));
                    let whole = whole.unwrap_or_else(|why| panic!("{why}"));
                    assert!(
                        (whole - value).abs() <= value.abs() * 1.0e-15,
                        "{value:e} {unit} came back as {whole:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_prefix_means_what_it_does_in_print() {
        for (text, unit, value) in [
            ("10 MHz", "Hz", 1.0e7),
            ("10M", "Hz", 1.0e7),
            ("10meg", "Hz", 1.0e7),
            ("12 MEGhz", "Hz", 1.2e7),
            ("2 mHz", "Hz", 2.0e-3),
            ("2.2u", "s", 2.2e-6),
            ("3 \u{3bc}s", "s", 3.0e-6),
            ("\u{2212}500 mV", "V", -0.5),
            ("-1.25e-3", "V", -1.25e-3),
            ("4.1e\u{2212}12", "", 4.1e-12),
            ("4 s", "s", 4.0),
            ("5E", "V", 5.0e18),
            ("5E3", "V", 5.0e3),
            ("5 m", "m", 5.0),
            ("5 mm", "m", 5.0e-3),
            ("5 F", "F", 5.0),
            ("5f", "F", 5.0e-15),
            ("300 K", "K", 300.0),
            ("4k7", "\u{3a9}", f64::NAN),
            ("50 ohm", "\u{3a9}", 50.0),
            ("\u{2212}50 dB", "dB re 1 A rms", -50.0),
            (".5", "", 0.5),
            ("ten", "s", f64::NAN),
            ("", "s", f64::NAN),
            ("5 V", "s", f64::NAN),
            ("1 X", "Hz", f64::NAN),
            ("1e400", "V", f64::NAN),
            ("inf", "V", f64::NAN),
        ] {
            assert_eq!(
                read(text, unit),
                (!value.is_nan()).then_some(value),
                "{text:?} in {unit:?}"
            );
        }
    }

    #[test]
    fn a_frequency_is_read_in_the_unit_it_is_shown_in() {
        let policy = QuantityPresentationPolicy {
            frequency_display: FrequencyDisplay::RadiansPerSecond,
            ..Default::default()
        };
        let field = FieldUnit::shown("Hz", policy);
        let hertz = 7.0e3 / std::f64::consts::TAU;
        assert_eq!(field.print(hertz), "7 krad/s");
        let close = |text: &str, value: f64| {
            let read = field.read(text).expect("a frequency");
            assert!((read - value).abs() <= value * 1.0e-15, "{text}: {read}");
        };
        close("7 krad/s", hertz);
        close("7k", hertz);
        close("7 kHz", 7.0e3);
        assert_eq!(FieldUnit::shown("V", policy), FieldUnit::new("V"));
        // An angle is shown in the one chosen, however it is stored.
        let radians = QuantityPresentationPolicy {
            angle_display: rspice_vocabulary::quantity::AngleDisplay::Radians,
            ..QuantityPresentationPolicy::default()
        };
        let quarter = std::f64::consts::FRAC_PI_2;
        for (stored, policy, value, shown, symbol) in [
            ("\u{b0}", policy, 90.0, 90.0, "\u{b0}"),
            ("rad", policy, quarter, 90.0, "\u{b0}"),
            ("\u{b0}", radians, 90.0, quarter, "rad"),
            ("rad", radians, quarter, quarter, "rad"),
        ] {
            let field = FieldUnit::shown_level(stored, policy);
            assert_eq!(field.symbol(), symbol);
            assert!((field.of_stored(value) - shown).abs() < 1.0e-12, "{stored}");
        }
    }

    #[test]
    fn a_field_shows_every_digit_typed_and_six_of_a_computed_value() {
        for (typed, unit) in [
            ("1.23456 V", "V"),
            ("12.3456 kHz", "Hz"),
            ("\u{2212}3.0103 dB", "dB"),
            ("1.23456789012 \u{b5}s", "s"),
        ] {
            let field = FieldUnit::new(unit);
            assert_eq!(field.print(field.read(typed).expect("a value")), typed);
        }
        assert_eq!(FieldUnit::new("s").print(1.0e-9 / 3.0), "333.333 ps");
    }

    #[test]
    fn several_values_are_told_apart_with_their_units() {
        let hertz = FieldUnit::new("Hz");
        let values = Ok(vec![1.0e4, 9.0e5, 1.0e6]);
        for text in ["10k, 900k, 1M", "10 kHz 900 kHz 1 MHz", "10k; .9 MHz,1meg"] {
            assert_eq!(hertz.read_list(text), values, "{text}");
        }
        assert_eq!(hertz.print_list(&[1.0e4, 9.0e5, 1.0e6]), "10k, 900k, 1M");
        assert_eq!(hertz.read_list(" "), Ok(Vec::new()));
        // A refusal quotes the value that does not read, as it was typed.
        for (text, quoted) in [
            ("10k, fast", "fast"),
            ("2 V 8 kHz", "2 V"),
            ("1M;  7  V , 2M", "7  V"),
        ] {
            let why = hertz.read_list(text).expect_err(text);
            assert!(
                why.starts_with(&format!("\u{201c}{quoted}\u{201d} ")),
                "{why}"
            );
        }
        let level = FieldUnit::new("dB re 1 A rms");
        assert_eq!(
            level.read_list("\u{2212}100 \u{2212}50 dB re 1 A rms"),
            Ok(vec![-100.0, -50.0])
        );
    }

    #[test]
    fn a_text_that_does_not_read_is_answered_with_one_that_does() {
        for unit in ["", "V", "Hz", "rad/s", "s", "\u{b0}", "\u{b0}C", "dB", "%"] {
            let field = FieldUnit::new(unit);
            let why = field.read("ten").expect_err("not a number");
            let example = why
                .rsplit_once("such as ")
                .and_then(|(_, rest)| rest.strip_suffix('.'))
                .expect("the sentence ends in an example");
            assert!(field.read(example).is_ok(), "{why}");
        }
    }
}
