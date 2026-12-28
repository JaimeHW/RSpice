//! Engineering-notation parsing and formatting ("1k", "10u", "3.3Meg").

use super::parse::spice_suffix_scale;

/// Word forms for the scale factors, tried ahead of the SPICE letters.
///
/// These are a UI convenience rather than SPICE: no deck reader accepts
/// `1micro`. They are matched first because every one of them begins with a
/// scale letter, and unit letters after a scale are ignored — so `micro`
/// would otherwise read as milli followed by the "unit" `icro`.
const WORD_SCALE_FACTORS: &[(&str, f64)] = &[
    ("tera", 1e12),
    ("giga", 1e9),
    ("mega", 1e6),
    ("kilo", 1e3),
    ("milli", 1e-3),
    ("micro", 1e-6),
    ("nano", 1e-9),
    ("pico", 1e-12),
    ("femto", 1e-15),
];

/// [`parse_engineering_value`] for a number typed into a field that keeps the
/// number and not the text: a bare `M` is mega there, as every editor reads it.
pub fn parse_typed_value(input: &str) -> Result<f64, String> {
    let typed = input.trim();
    let mega = typed
        .strip_suffix('M')
        .filter(|number| number.trim_end().parse::<f64>().is_ok());
    match mega {
        Some(number) => parse_engineering_value(&format!("{}Meg", number.trim_end())),
        None => parse_engineering_value(typed),
    }
}

/// Parse an engineering notation value (e.g., "1k", "10u", "3.3meg", "1ns").
///
/// The rule, in order:
///
/// 1. A leading number — digits, one point, a sign, an `e`/`E` exponent.
/// 2. The rest is the suffix, trimmed and read in either case.
/// 3. A word form from [`WORD_SCALE_FACTORS`], then the scale factor the
///    simulator reads at the head of the suffix ([`spice_suffix_scale`]).
/// 4. Whatever follows the scale factor must be alphabetic, and is **ignored**
///    — it is the unit. This is SPICE: `1ns` is one nanosecond, `10kHz` is ten
///    kilohertz, `2.2uF` is 2.2 microfarad.
/// 5. A suffix that is alphabetic but starts with no scale factor is a bare
///    unit and multiplies by one: `5V`, `1A`, `3s`.
/// 6. Anything else is an error: `1k5`, `1N4148`, `12%`, and the empty string.
///
/// Two consequences are SPICE's, and are deliberate rather than defects:
///
/// * SPICE has no case-sensitive `M`: `1M` is 1e-3 and mega is spelled `meg`.
///   Before `Hz` it is mega in either case, so `1MHz` and `1mHz` are both one
///   megahertz.
/// * `1F` is 1e-15, because `f` is femto. A farad has to be written with a
///   scale factor in front of it (`1pF`) to read as a capacitance.
///
/// Returns the numeric value or an error message.
///
/// [`parse_typed_value`] reads what someone types into a field.
pub fn parse_engineering_value(input: &str) -> Result<f64, String> {
    let trimmed = input.trim();

    if trimmed.is_empty() {
        return Err("Empty value".to_string());
    }

    // Find where the number ends and the suffix begins
    let mut numeric_end = 0;
    for (index, character) in trimmed.char_indices() {
        if character.is_ascii_digit() || matches!(character, '.' | '-' | '+' | 'e' | 'E') {
            numeric_end = index + character.len_utf8();
        } else {
            break;
        }
    }

    // Parse the numeric part
    let (numeric_str, suffix) = trimmed.split_at(numeric_end);
    let base_value: f64 = numeric_str
        .parse()
        .map_err(|_| format!("Cannot parse '{}' as number", numeric_str))?;

    let suffix = suffix.trim();
    let (multiplier, _) = scale_and_unit(suffix)
        .ok_or_else(|| format!("'{suffix}' is not a scale factor and a unit"))?;

    Ok(scaled_decimal(numeric_str, base_value, multiplier))
}

/// The decades a scale factor can name, each with the literal it is stored as.
const DECADES: &[(f64, i32)] = &[
    (1e-15, -15),
    (1e-12, -12),
    (1e-9, -9),
    (1e-6, -6),
    (1e-3, -3),
    (1e3, 3),
    (1e6, 6),
    (1e9, 9),
    (1e12, 12),
];

/// `number`, the decimal text `value` was parsed from, scaled by `multiplier`
/// and rounded once.
///
/// `2.2u` written out is 2.2e-6. Multiplying the double nearest 2.2 by the
/// double nearest 1e-6 rounds twice, and about one value in six then lands a
/// unit in the last place away from the double nearest what was written. A
/// power of ten moves the decimal exponent instead, so the written value is
/// parsed once. Any other factor (`mil`) multiplies.
pub(crate) fn scaled_decimal(number: &str, value: f64, multiplier: f64) -> f64 {
    if multiplier == 1.0 {
        return value;
    }
    let Some(&(_, decade)) = DECADES.iter().find(|(literal, _)| *literal == multiplier) else {
        return value * multiplier;
    };
    let (mantissa, exponent) = match number.find(['e', 'E']) {
        Some(at) => (&number[..at], number[at + 1..].parse::<i64>().ok()),
        None => (number, Some(0)),
    };
    exponent
        .and_then(|exponent| exponent.checked_add(i64::from(decade)))
        .and_then(|exponent| format!("{mantissa}e{exponent}").parse().ok())
        .unwrap_or(value * multiplier)
}

/// The scale a suffix names and the unit after it, or `None` when the text is
/// not a scale factor followed by a unit. A bare unit sits on the same decade
/// as the number.
fn scale_and_unit(suffix: &str) -> Option<(f64, &str)> {
    let word = WORD_SCALE_FACTORS.iter().find(|(word, _)| {
        suffix
            .get(..word.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(word))
    });
    let (scale, token) = match word {
        Some((word, scale)) => (*scale, word.len()),
        None => {
            let (scale, _) = spice_suffix_scale(suffix);
            // The simulator takes `MHz` whole; the unit in it is still the Hz.
            let letters = match suffix.get(..3) {
                _ if scale == 1.0 => 0,
                Some(head) if ["meg", "mil"].iter().any(|t| head.eq_ignore_ascii_case(t)) => 3,
                _ => 1,
            };
            let token = suffix.chars().take(letters).map(char::len_utf8).sum();
            (scale, token)
        }
    };
    let unit = &suffix[token..];
    is_unit_text(unit).then_some((scale, unit))
}

/// The unit a value text carries after its number and scale factor, as
/// written: `"Ω"` for `4.7kΩ`, `"F"` for `10uF`, empty for `22k`. `None`
/// when the text is not one engineering value.
pub(super) fn unit_tail(input: &str) -> Option<&str> {
    let trimmed = input.trim();
    let numeric_end = trimmed
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
        .map(|(index, c)| index + c.len_utf8())
        .last()?;
    scale_and_unit(trimmed[numeric_end..].trim()).map(|(_, unit)| unit)
}

/// Whether the text after a scale factor is a unit rather than more value.
///
/// Alphabetic in the Unicode sense, so `1kΩ` reads as a kilohm; a digit,
/// a sign or a symbol makes the whole string a rejection instead, which is
/// what keeps `1k5` and the part number `1N4148` out of the numeric surfaces.
fn is_unit_text(text: &str) -> bool {
    text.chars().all(char::is_alphabetic)
}

/// How much of a mantissa a surface shows.
///
/// The suffix ladder is settled — every surface picks the same decade and
/// spells it the same way. How many digits follow the point is not: a
/// schematic label wants the shortest text that still says the value, an
/// editor field wants a width that does not jump under a keystroke, and a
/// summary of typed data wants the digits back as typed.
///
/// A whole mantissa prints without a point under every policy, so `1k` is
/// never `1.000k`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineeringPrecision {
    /// The fewest decimals that still name the mantissa, up to three:
    /// `4.7k`, `1.25k`, `3.142k`.
    Adaptive,
    /// Always this many decimals: `4.700k`. Values in a column line up.
    Fixed(u8),
    /// At most this many decimals, trailing zeros dropped: `3.14159k`.
    UpTo(u8),
}

/// Format a value with engineering notation, showing the fewest decimals that
/// still name it.
pub fn format_engineering_value(value: f64) -> String {
    format_engineering_value_with(value, EngineeringPrecision::Adaptive)
}

/// Format an engineering value for a reader rather than a SPICE parser.
///
/// Display uses `M` for mega and `µ` for micro; authored deck text keeps
/// the parser-safe `Meg` and `u` spellings. Both use the same rounded digits.
#[must_use]
pub fn format_engineering_display_with(value: f64, precision: EngineeringPrecision) -> String {
    let spice = format_engineering_value_with(value, precision);
    // Longest suffix first, so `Meg` is never read as something shorter.
    for (deck, display) in [("Meg", "M"), ("u", "µ")] {
        if let Some(digits) = spice.strip_suffix(deck) {
            return format!("{digits}{display}");
        }
    }
    spice
}

/// Format an engineering value for display with fixed three-decimal policy.
#[must_use]
pub fn format_engineering_display(value: f64) -> String {
    format_engineering_display_with(value, EngineeringPrecision::Fixed(3))
}

/// Format a value with engineering notation under a chosen decimal policy.
pub fn format_engineering_value_with(value: f64, precision: EngineeringPrecision) -> String {
    let abs_value = value.abs();

    // Zero sits on no decade, so it takes no suffix — and no sign, which is
    // what keeps an arithmetic `-0.0` from reaching a reader as `-0`.
    if abs_value == 0.0 {
        return "0".to_string();
    }
    // Neither does a value that is no number on the scale: `inf`, `-inf`, `NaN`.
    if !abs_value.is_finite() {
        return value.to_string();
    }

    // Below femto the ladder runs out. The decade under it was spelled `a`,
    // which no reader in the toolchain takes any more — not this module's
    // parser, not the deck-bound one in `quantity::spice_value`, not the
    // options one, and never the engine's own lexer, which has no atto at all
    // — so writing it would be writing text nothing can read back. A plain
    // exponent is what every one of them reads, and it is the same under all
    // three decimal policies: there is no decade left for a mantissa to sit
    // on, so there are no decimals to choose.
    if abs_value < 1e-15 {
        return format!("{value:e}");
    }

    let (scaled, suffix) = if abs_value >= 1e12 {
        (value / 1e12, "T")
    } else if abs_value >= 1e9 {
        (value / 1e9, "G")
    } else if abs_value >= 1e6 {
        (value / 1e6, "Meg")
    } else if abs_value >= 1e3 {
        (value / 1e3, "k")
    } else if abs_value >= 1.0 {
        (value, "")
    } else if abs_value >= 1e-3 {
        (value * 1e3, "m")
    } else if abs_value >= 1e-6 {
        (value * 1e6, "u")
    } else if abs_value >= 1e-9 {
        (value * 1e9, "n")
    } else if abs_value >= 1e-12 {
        (value * 1e12, "p")
    } else {
        (value * 1e15, "f")
    };

    // Rescaling by a decade carries rounding error, so "is this whole?" is
    // asked with a tolerance rather than an equality: 3.3e6 / 1e6 is not
    // exactly 3.3, and 3.300000000000000Meg is nobody's reading of it.
    let eps = 1e-9;
    let is_whole = (scaled.round() - scaled).abs() < eps;
    if is_whole {
        return format!("{:.0}{}", scaled.round(), suffix);
    }

    match precision {
        EngineeringPrecision::Adaptive => {
            let is_one_decimal = ((scaled * 10.0).round() - scaled * 10.0).abs() < eps;
            let is_two_decimal = ((scaled * 100.0).round() - scaled * 100.0).abs() < eps;
            if is_one_decimal {
                format!("{:.1}{}", scaled, suffix)
            } else if is_two_decimal {
                format!("{:.2}{}", scaled, suffix)
            } else {
                format!("{:.3}{}", scaled, suffix)
            }
        }
        EngineeringPrecision::Fixed(decimals) => {
            format!("{:.*}{}", usize::from(decimals), scaled, suffix)
        }
        EngineeringPrecision::UpTo(decimals) => {
            let padded = format!("{:.*}", usize::from(decimals), scaled);
            let trimmed = padded.trim_end_matches('0').trim_end_matches('.');
            format!("{}{}", trimmed, suffix)
        }
    }
}

/// The shortest text of `value` in engineering notation that reads back as
/// the same number: `4.7k`, `1.57542G`, `26.85`. This is the text a number is
/// stored and written into a netlist in, where the formatters above round it
/// for a reader.
#[must_use]
pub fn exact_engineering_value(value: f64) -> String {
    let plain = value.to_string();
    if value == 0.0 {
        return "0".to_owned();
    }
    if !value.is_finite() {
        return plain;
    }
    // The shortest digits that name the double, and the decade of the first.
    let scientific = format!("{value:e}");
    let Some((digits, decade)) = scientific
        .split_once('e')
        .and_then(|(digits, decade)| Some((digits, decade.parse::<i32>().ok()?)))
    else {
        return plain;
    };
    let thousands = decade.div_euclid(3) * 3;
    let suffix = match thousands {
        -15 => "f",
        -12 => "p",
        -9 => "n",
        -6 => "u",
        -3 => "m",
        0 => return plain,
        3 => "k",
        6 => "Meg",
        9 => "G",
        12 => "T",
        _ => return scientific,
    };
    let (sign, digits) = match digits.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", digits),
    };
    let mut digits = digits.replace('.', "");
    let whole = usize::try_from(decade - thousands).unwrap_or(0) + 1;
    while digits.len() < whole {
        digits.push('0');
    }
    let (whole, fraction) = digits.split_at(whole);
    let point = if fraction.is_empty() { "" } else { "." };
    format!("{sign}{whole}{point}{fraction}{suffix}")
}

/// One row per value: the adaptive form the schematic and netlist surfaces
/// show, the three-decimal form the property editor shows, and the
/// up-to-six-decimal form the PWL summary line shows.
///
/// Three copies of the suffix ladder once stood behind those three columns.
/// They now stand behind one, and every string here was measured from the
/// three originals — so a decimal policy cannot drift into another surface
/// without this table saying so.
#[cfg(test)]
pub(crate) const PRECISION_CHARACTERIZATION: &[(f64, &str, &str, &str)] = &[
    (0.0, "0", "0", "0"),
    (1.0, "1", "1", "1"),
    (47.0, "47", "47", "47"),
    (4.7e3, "4.7k", "4.700k", "4.7k"),
    (3141.59, "3.142k", "3.142k", "3.14159k"),
    (3.3e6, "3.3Meg", "3.300Meg", "3.3Meg"),
    (2.5e9, "2.5G", "2.500G", "2.5G"),
    (1e12, "1T", "1T", "1T"),
    (1e15, "1000T", "1000T", "1000T"),
    // Rounding edges: the three-decimal policies carry 999.9995 up a decade
    // in the text while the six-decimal one still shows the digits, and a
    // mantissa that is not quite whole reads as whole at three decimals.
    (999.9995, "1000.000", "1000.000", "999.9995"),
    (1.0004999, "1.000", "1.000", "1.0005"),
    (1.25, "1.25", "1.250", "1.25"),
    (12.3456789, "12.346", "12.346", "12.345679"),
    (0.5, "500m", "500m", "500m"),
    (2.2e-3, "2.2m", "2.200m", "2.2m"),
    (1.5e-6, "1.5u", "1.500u", "1.5u"),
    (100.0e-9, "100n", "100n", "100n"),
    (47.0e-12, "47p", "47p", "47p"),
    (1e-15, "1f", "1f", "1f"),
    // Femto is the last suffix. Under it the value is written as an exponent,
    // which no decimal policy can decorate — and every parser reads back.
    (1e-18, "1e-18", "1e-18", "1e-18"),
    (2.5e-20, "2.5e-20", "2.5e-20", "2.5e-20"),
    (-6.8e3, "-6.8k", "-6.800k", "-6.8k"),
    (-0.25, "-250m", "-250m", "-250m"),
    (-3.3e6, "-3.3Meg", "-3.300Meg", "-3.3Meg"),
];

#[cfg(test)]
mod tests {
    use super::{
        EngineeringPrecision, PRECISION_CHARACTERIZATION, exact_engineering_value,
        format_engineering_value, format_engineering_value_with, parse_engineering_value,
    };

    /// Zero sits on no decade, and an arithmetic `-0.0` is still zero. The
    /// property editor's own ladder used to let a negative zero reach a
    /// signed format and print `-0`; one entry point gives one answer.
    #[test]
    fn zero_prints_without_a_sign_under_every_precision() {
        for precision in [
            EngineeringPrecision::Adaptive,
            EngineeringPrecision::Fixed(3),
            EngineeringPrecision::UpTo(6),
        ] {
            assert_eq!(format_engineering_value_with(0.0, precision), "0");
            assert_eq!(format_engineering_value_with(-0.0, precision), "0");
        }
    }

    /// Every column of the shared table, read through the policy that names
    /// it. Each surface pins its own column against its own call, in its own
    /// module: the property editor in `state::property_types`, the summary
    /// line in `properties::pwl_editor::data`.
    #[test]
    fn the_displayed_decimals_stay_with_the_policy_that_chose_them() {
        for (value, adaptive, three_decimal, up_to_six) in PRECISION_CHARACTERIZATION {
            assert_eq!(
                &format_engineering_value(*value),
                adaptive,
                "adaptive form of {value}"
            );
            assert_eq!(
                &format_engineering_value_with(*value, EngineeringPrecision::Fixed(3)),
                three_decimal,
                "three-decimal form of {value}"
            );
            assert_eq!(
                &format_engineering_value_with(*value, EngineeringPrecision::UpTo(6)),
                up_to_six,
                "up-to-six-decimal form of {value}"
            );
        }
    }

    /// The suffix ladder every engineering-notation surface in the crate
    /// reads, including the two Unicode micro signs a keyboard or a pasted
    /// datasheet can produce: U+00B5 MICRO SIGN and U+03BC GREEK SMALL LETTER
    /// MU, which look alike and must mean the same decade.
    #[test]
    fn the_suffix_ladder_follows_spice_and_accepts_both_micro_signs() {
        for (text, expected) in [
            ("10", 10.0),
            ("1.5k", 1.5e3),
            ("1.5K", 1.5e3),
            ("2.2u", 2.2e-6),
            ("2.2\u{00B5}", 2.2e-6),
            ("2.2\u{03BC}", 2.2e-6),
            ("2.2micro", 2.2e-6),
            // `m` is milli and `meg` is mega, in any case. SPICE has no
            // case-sensitive `M`, so a value that reads as mega to a human
            // has to be spelled out to be read as mega here.
            ("3m", 3e-3),
            ("3M", 3e-3),
            ("3meg", 3e6),
            ("3Meg", 3e6),
            ("3MEG", 3e6),
            ("1t", 1e12),
            ("1g", 1e9),
            ("1n", 1e-9),
            ("1p", 1e-12),
            ("1f", 1e-15),
            ("1e3", 1e3),
            ("-4.7k", -4.7e3),
        ] {
            let parsed = parse_engineering_value(text)
                .unwrap_or_else(|error| panic!("{text} should parse: {error}"));
            assert!(
                (parsed - expected).abs() <= expected.abs() * 1e-12,
                "{text} parsed as {parsed}, expected {expected}"
            );
        }
    }

    /// A suffix that is not a scale factor followed by a unit is a parse
    /// failure. What makes a part number a rejection is the digits inside it:
    /// `1N4148` is nano followed by `4148`, and `4148` is not a unit, so the
    /// text is refused rather than read as 1e-9.
    #[test]
    fn a_suffix_that_is_not_a_scale_and_a_unit_is_an_error() {
        for text in [
            "", "1N4148", "2N3904", "abc", "1k5", "1.5.2", "12%", "1u/s", "1k-2",
        ] {
            assert!(
                parse_engineering_value(text).is_err(),
                "{text:?} must not parse as an engineering value"
            );
        }
    }

    /// SPICE reads the letters after a scale factor as the unit and ignores
    /// them, and a UI field that refused them refused what a deck accepts: a
    /// source authored `5V` reached the Excitations page as a family name with
    /// no value at all.
    ///
    /// Two rows here look wrong and are not. `1mHz` is one megahertz, because
    /// the simulator reads the three letters together in either case, and
    /// `1F` is one femto-something, because `f` is femto.
    #[test]
    fn a_unit_after_the_scale_factor_is_ignored_the_way_spice_ignores_it() {
        for (text, expected) in [
            ("5V", 5.0),
            ("1ns", 1e-9),
            ("10kHz", 1e4),
            ("3.3meg", 3.3e6),
            ("10MHz", 1e7),
            ("1mHz", 1e6),
            ("10 MHz", 1e7),
            ("2.4GHz", 2.4e9),
            ("1x", 1e6),
            ("1X", 1e6),
            ("1A", 1.0),
            ("2.2uF", 2.2e-6),
            ("1F", 1e-15),
            ("1\u{00B5}s", 1e-6),
            ("100mV", 0.1),
            ("47pF", 47e-12),
            ("1megohm", 1e6),
            ("1kohm", 1e3),
            ("5 volts", 5.0),
            ("2.5s", 2.5),
            ("1millisecond", 1e-3),
            // `mil` is one thousandth of an inch, as it is in the engine's own
            // deck lexer, and the word `milli` still has to beat it.
            ("1mil", 25.4e-6),
            ("2milli", 2e-3),
            // Atto is gone: `a` is an ordinary unit letter, so a one-ampere
            // source reads as one ampere rather than as 1e-18.
            ("1a", 1.0),
            ("1atto", 1.0),
            ("1e3", 1e3),
            ("-4.7k", -4.7e3),
        ] {
            let parsed = parse_engineering_value(text)
                .unwrap_or_else(|error| panic!("{text} should parse: {error}"));
            assert!(
                (parsed - expected).abs() <= expected.abs() * 1e-12,
                "{text} parsed as {parsed}, expected {expected}"
            );
        }
    }

    /// The formatter no longer writes an `a` for the decade below femto: it
    /// writes a plain exponent, which this parser, the deck-bound one, the
    /// options one and the engine's own lexer all read back as the same
    /// number. The suffix it used to write survived only as a spelling nothing
    /// could read, which cost the netlist hover its engineering notation and
    /// would have cost a saved option its value.
    ///
    /// `1a` still parses — as one of something, on the number's own decade,
    /// because `a` is the unit letter of an ampere.
    #[test]
    fn the_decade_below_femto_is_written_as_an_exponent_every_parser_reads() {
        for precision in [
            EngineeringPrecision::Adaptive,
            EngineeringPrecision::Fixed(3),
            EngineeringPrecision::UpTo(6),
        ] {
            assert_eq!(format_engineering_value_with(1e-18, precision), "1e-18");
            assert_eq!(
                format_engineering_value_with(-2.5e-20, precision),
                "-2.5e-20"
            );
        }
        assert_eq!(parse_engineering_value("1e-18").unwrap(), 1e-18);
        assert_eq!(format_engineering_value(1e-15), "1f", "femto still has one");
        assert_eq!(parse_engineering_value("1a").unwrap(), 1.0);
    }

    #[test]
    fn an_exact_value_is_the_shortest_text_that_reads_back_as_it() {
        for (value, text) in [
            (0.0, "0"),
            (3.3, "3.3"),
            (47.0, "47"),
            (4.7e3, "4.7k"),
            (4700.5, "4.7005k"),
            (1.575_42e9, "1.57542G"),
            (13.567_89e6, "13.56789Meg"),
            (100e-9, "100n"),
            (2.2e-6, "2.2u"),
            (-1.234_56e-3, "-1.23456m"),
            (1e-18, "1e-18"),
            (1e15, "1e15"),
        ] {
            assert_eq!(exact_engineering_value(value), text);
        }
        for exponent in -20..=16 {
            for mantissa in [1.0, 1.234_567_890_123_456_7, 3.2, 9.999_999_999_999_998] {
                let value: f64 = mantissa * 10_f64.powi(exponent);
                let text = exact_engineering_value(value);
                assert_eq!(
                    parse_engineering_value(&text).map(f64::to_bits),
                    Ok(value.to_bits()),
                    "{value:e} was written {text}"
                );
            }
        }
    }

    #[test]
    fn formatting_round_trips_through_the_parser_at_every_decade() {
        for value in [
            3.3e6, 4.7e3, 1.0, 2.2e-3, 1.5e-6, 100.0e-9, 47.0e-12, 1.0e-15, 1.0e-18, 2.5e-20, 0.0,
            -6.8e3,
        ] {
            let formatted = format_engineering_value(value);
            let parsed = parse_engineering_value(&formatted)
                .unwrap_or_else(|error| panic!("{formatted} should parse back: {error}"));
            assert!(
                (parsed - value).abs() <= value.abs() * 1e-9,
                "{value} formatted as {formatted}, which parsed back as {parsed}"
            );
        }
    }

    /// A prefixed value is the double nearest what was written. `2.2u`
    /// written out is 2.2e-6, and multiplying the double nearest 2.2 by the
    /// double nearest 1e-6 rounds twice: about one value in six then lands a
    /// unit in the last place away from it, so a copied value pasted back
    /// into a field was not the value that was copied.
    #[test]
    fn a_prefixed_value_reads_as_the_double_nearest_what_was_written() {
        let prefixes = [
            ("f", -15),
            ("p", -12),
            ("n", -9),
            ("u", -6),
            ("m", -3),
            ("k", 3),
            ("meg", 6),
            ("g", 9),
            ("t", 12),
            ("nano", -9),
        ];
        let mut misses = Vec::new();
        for exponent in -290..=290 {
            for mantissa in [
                1.0,
                1.234_567_890_123_456_7,
                3.2,
                8.738_147_087_027_245,
                9.999_999_999_999_998,
            ] {
                for sign in [1.0, -1.0] {
                    let value: f64 = sign * mantissa * 10_f64.powi(exponent);
                    let written = format!("{value:e}");
                    let (digits, power) = written.split_once('e').expect("an exponent");
                    let power: i32 = power.parse().expect("an integer exponent");
                    for (token, decade) in prefixes {
                        let text = format!("{digits}e{}{token}", power - decade);
                        let parsed = parse_engineering_value(&text).expect("a prefixed value");
                        if parsed.to_bits() != value.to_bits() {
                            misses.push(format!("{text} read as {parsed:e}, not {value:e}"));
                        }
                    }
                }
            }
        }
        assert!(
            misses.is_empty(),
            "{} misses, the first {:?}",
            misses.len(),
            misses.first()
        );
        assert_eq!(
            parse_engineering_value("8.73814708702724471m").map(f64::to_bits),
            Ok(0.008_738_147_087_027_245_f64.to_bits())
        );
    }
}
