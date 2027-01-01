//! The number typed in a field that states its unit.
//!
//! A field shows its unit beside what is typed in it, so the reader may leave
//! the unit out, write it, or write another one of the same quantity: in a
//! field in °C, `27`, `27 °C`, `300 K` and `80 °F` are all temperatures.

use super::parse::{spice_suffix_scale, suffix_of};
use super::typed::{farad_or_femto, known_unit, part_code_spelling, without_name};
use super::{
    QuantityInputError, QuantityInputKind, QuantityPresentationPolicy, UiNumberLocale,
    exact_engineering_value, parse_ui_quantity,
};

/// The unit a field states, and whether its number is a value or the
/// difference between two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatedUnit<'a> {
    unit: &'a str,
    difference: bool,
}

impl<'a> StatedUnit<'a> {
    /// A value in `unit`.
    #[must_use]
    pub const fn of(unit: &'a str) -> Self {
        Self {
            unit,
            difference: false,
        }
    }

    /// The difference between two values in `unit`, such as a tolerance. Five
    /// kelvin of tolerance are five degrees Celsius.
    #[must_use]
    pub const fn difference_in(unit: &'a str) -> Self {
        Self {
            unit,
            difference: true,
        }
    }

    /// The unit as the field states it.
    #[must_use]
    pub const fn unit(self) -> &'a str {
        self.unit
    }

    /// The quantity the field takes.
    #[must_use]
    pub fn kind(self) -> QuantityInputKind {
        match self.unit {
            "s" => QuantityInputKind::Time,
            "Hz" => QuantityInputKind::Frequency,
            "°" | "deg" | "rad" => QuantityInputKind::Angle,
            "°C" | "K" | "°F" if self.difference => QuantityInputKind::TemperatureDelta,
            "°C" | "K" | "°F" => QuantityInputKind::Temperature,
            _ => QuantityInputKind::EngineeringScalar,
        }
    }

    /// What `text` says, in this unit, in a field that is written into a
    /// netlist: `10M` is ten million, as it is typed everywhere else, unless
    /// the reader chose SPICE's spelling.
    pub fn read(
        self,
        text: &str,
        policy: QuantityPresentationPolicy,
        locale: UiNumberLocale,
    ) -> Result<f64, QuantityInputError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(QuantityInputError::Empty);
        }
        if let Some(spelled) = part_code_spelling(text, self.unit) {
            return self.read(&spelled, policy, locale);
        }
        let kind = self.kind();
        if kind == QuantityInputKind::EngineeringScalar {
            return self.read_scalar(text, policy, locale);
        }
        let in_this_unit = match (kind, suffix_of(text)) {
            (QuantityInputKind::Angle, "")
            | (QuantityInputKind::Temperature | QuantityInputKind::TemperatureDelta, "" | "°") => {
                Some(text.trim_end_matches('°'))
            }
            (_, unit) if unit == self.unit => text.strip_suffix(self.unit),
            _ => None,
        };
        let Some(number) = in_this_unit.map(str::trim_end) else {
            return parse_ui_quantity(text, kind, policy, locale)
                .map(|value| self.convert_from_si(value));
        };
        // A number typed in this unit is the value, digit for digit. It is
        // read as the quantity too, which refuses one below absolute zero.
        parse_ui_quantity(&format!("{number}{}", self.unit), kind, policy, locale)?;
        parse_ui_quantity(number, QuantityInputKind::EngineeringScalar, policy, locale)
    }

    /// What `text` says in a unit that only takes a scale in front of it.
    fn read_scalar(
        self,
        text: &str,
        policy: QuantityPresentationPolicy,
        locale: UiNumberLocale,
    ) -> Result<f64, QuantityInputError> {
        let number = self.without_unit(text);
        if self.unit == "F" && number.ends_with('F') {
            let digits = number.trim_end_matches('F').trim_end();
            if digits.contains(['e', 'E']) {
                return parse_ui_quantity(digits, self.kind(), policy, locale);
            }
            if suffix_of(digits).is_empty() {
                return Err(farad_or_femto(digits));
            }
        }
        parse_ui_quantity(number, self.kind(), policy, locale).or_else(|error| {
            // A field that states no unit takes the one that is written.
            match known_unit(text).filter(|_| self.unit.is_empty()) {
                Some(unit) => StatedUnit::of(unit).read(text, policy, locale),
                None => Err(error),
            }
        })
    }

    /// What `text` says, in this unit, in a field that is compared with
    /// results and never written into a netlist: a limit, a goal, a spread.
    /// The unit is understood, so in a field in hertz `10M` is ten megahertz.
    pub fn read_understood(
        self,
        text: &str,
        policy: QuantityPresentationPolicy,
        locale: UiNumberLocale,
    ) -> Result<f64, QuantityInputError> {
        let text = text.trim();
        if let Some(spelled) = part_code_spelling(text, self.unit) {
            return self.read_understood(&spelled, policy, locale);
        }
        match self.kind() {
            QuantityInputKind::EngineeringScalar => {
                let number = without_name(text, self.unit).unwrap_or(text).trim_end();
                parse_ui_quantity(number, self.kind(), policy, locale)
            }
            QuantityInputKind::Time | QuantityInputKind::Frequency => {
                self.read(text, policy, locale).or_else(|error| {
                    self.read(&format!("{text}{}", self.unit), policy, locale)
                        .map_err(|_| error)
                })
            }
            _ => self.read(text, policy, locale),
        }
    }

    /// The text a field in this unit stores `value` as, which the simulator
    /// and [`Self::read`] both take for that value. A part of a hertz is
    /// written out, `0.5`: a frequency field does not take a bare `500m`.
    #[must_use]
    pub fn stored(self, value: f64) -> String {
        if self.kind() == QuantityInputKind::Frequency && (1e-3..1.0).contains(&value.abs()) {
            value.to_string()
        } else {
            exact_engineering_value(value)
        }
    }

    /// `text` without this unit at its end, where the simulator takes the
    /// unit for no more than a unit. It reads the F of `10F` as femto and the
    /// m of `2m` as milli, and so they stay. In a field in teslas a last T is
    /// the unit.
    fn without_unit(self, text: &str) -> &str {
        let Some(number) = without_name(text, self.unit) else {
            return text;
        };
        let scale = |text| spice_suffix_scale(suffix_of(text)).0;
        if self.unit == "T" || scale(text) == scale(number) {
            number.trim_end()
        } else {
            text
        }
    }

    /// `value`, in the SI unit [`parse_ui_quantity`] returns, in this unit.
    fn convert_from_si(self, value: f64) -> f64 {
        let converted = match self.unit {
            "°" | "deg" => value.to_degrees(),
            "°C" if !self.difference => value - 273.15,
            "°F" if !self.difference => (value - 273.15) * 1.8 + 32.0,
            "°F" => value * 1.8,
            _ => return value,
        };
        // 300 K are 26.85 °C, not the 26.850000000000023 the two conversions
        // leave.
        format!("{converted:.12e}").parse().unwrap_or(converted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn understood(text: &str, unit: StatedUnit<'_>) -> Result<f64, String> {
        unit.read_understood(text, Default::default(), Default::default())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn a_limit_is_read_in_the_unit_its_field_states() {
        for (text, unit, expected) in [
            ("10 MHz", "Hz", 10e6),
            ("10MHz", "Hz", 10e6),
            ("10M", "Hz", 10e6),
            ("50k", "Hz", 50e3),
            ("20", "Hz", 20.0),
            ("5 mV", "V", 5e-3),
            ("5m", "V", 5e-3),
            ("1.2 mA", "A", 1.2e-3),
            ("40 dB", "dB", 40.0),
            ("40", "dB", 40.0),
            ("5 ns", "s", 5e-9),
            ("5n", "s", 5e-9),
            ("45", "°", 45.0),
            ("45 deg", "°", 45.0),
            ("27", "°C", 27.0),
            ("27 °C", "°C", 27.0),
            ("27°", "°C", 27.0),
        ] {
            let read = understood(text, StatedUnit::of(unit)).expect(text);
            assert!(
                (read - expected).abs() <= 1e-12 * expected.abs(),
                "{text} in {unit} read as {read}"
            );
        }
        assert!(understood("10 MHz", StatedUnit::of("V")).is_err());
        assert_eq!(
            understood("forty", StatedUnit::of("°C")),
            Err("'forty' is not a number.".to_owned())
        );
    }

    #[test]
    fn a_temperature_is_converted_and_a_difference_of_two_only_scaled() {
        let celsius = |text: &str| understood(text, StatedUnit::of("°C")).expect(text);
        assert_eq!(celsius("300 K"), 26.85);
        assert_eq!(celsius("77 F"), 25.0);
        assert!((celsius("-40") + 40.0).abs() < 1e-9);
        assert!((celsius("\u{2212}40 \u{2103}") + 40.0).abs() < 1e-9);
        assert!(understood("-300", StatedUnit::of("°C")).is_err());
        assert_eq!(understood("5 K", StatedUnit::difference_in("°C")), Ok(5.0));
        assert_eq!(understood("5", StatedUnit::difference_in("°C")), Ok(5.0));
        assert_eq!(understood("9", StatedUnit::difference_in("°F")), Ok(9.0));
    }

    /// A typed M is mega with and without the field's unit after it, and a
    /// unit the simulator would read as a scale is refused.
    #[test]
    fn a_field_written_into_a_netlist_reads_a_typed_mega() {
        let read = |text| {
            StatedUnit::of("Hz")
                .read(text, Default::default(), Default::default())
                .map_err(|error| error.to_string())
        };
        assert_eq!(read("10 MHz"), Ok(10e6));
        let read_in = |text, unit| {
            StatedUnit::of(unit)
                .read(text, Default::default(), Default::default())
                .map_err(|error| error.to_string())
        };
        assert_eq!(read_in("5 mV", "V"), Ok(5e-3));
        assert_eq!(read_in("4.7 kΩ", "Ω"), Ok(4.7e3));
        assert_eq!(read_in("10 uF", "F"), Ok(10e-6));
        assert_eq!(read_in("2m", "m"), Ok(2e-3));
        assert_eq!(read_in("0.4 T", "T"), Ok(0.4));
        assert_eq!(read_in("10MΩ", "Ω"), Ok(10e6));
        assert!(read_in("10F", "F").is_err(), "the simulator reads femto");
        assert_eq!(read_in("4k7", "Ω"), Ok(4.7e3));
        assert_eq!(read_in("10k ohm", "Ω"), Ok(10e3));
        assert_eq!(read_in("4n7", "s"), Ok(4.7e-9));
        assert_eq!(read("10M"), Ok(10e6));
    }

    #[test]
    fn a_decimal_comma_needs_no_unit_either() {
        let locale = UiNumberLocale {
            decimal_separator: Some(','),
        };
        let read =
            |text, unit| StatedUnit::of(unit).read_understood(text, Default::default(), locale);
        assert_eq!(read("3,3 V", "V"), Ok(3.3));
        assert_eq!(read("2,5M", "Hz"), Ok(2.5e6));
        assert!((read("27,5", "°C").expect("a temperature") - 27.5).abs() < 1e-9);
    }
}
