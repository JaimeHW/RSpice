//! An AC or noise analysis swept over the temperature or one of the test's
//! variables at one frequency, instead of over frequency (Spectre's `ac` and
//! `noise` with `param=` and a fixed `freq=`).
//!
//! The engine runs it as a frequency table whose frequency column holds the
//! one frequency on every row and whose second column holds the swept values:
//! each row re-solves the operating point at its value before it linearizes,
//! so the sweep is the analysis at each value, not one bias point reused.

use serde::{Deserialize, Serialize};

use crate::config::AcDataParameterColumn;
use crate::field_refusal::{FieldRefusal, Refusals, sweep_point_label};

/// How the engine spells the temperature as a swept quantity, in degrees
/// Celsius.
pub const TEMPERATURE: &str = "TEMP";

/// The table a noise analysis swept over a variable reads its rows from.
pub const NOISE_TABLE: &str = "rspice_noise_sweep";

/// The frequency a new sweep runs at.
const DEFAULT_FREQUENCY: &str = "1k";

/// A sweep over the temperature or a test variable at one frequency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VariableSweep {
    /// What it steps: [`TEMPERATURE`], or a test variable's name.
    pub variable: String,
    /// The first value, as typed.
    pub start: String,
    /// The last value, as typed.
    pub stop: String,
    /// Points per decade or octave, or the total for a linear spacing.
    pub points: String,
    /// 0 = decade, 1 = octave, 2 = linear: the frequency sweep's spacings.
    pub spacing: usize,
    /// The one frequency every value is solved at, as typed.
    pub frequency: String,
}

/// The linear spacing's index in [`VariableSweep::spacing`].
pub const LINEAR: usize = 2;

impl VariableSweep {
    /// A temperature sweep across the industrial range, every 15 degrees.
    #[must_use]
    pub fn temperature() -> Self {
        Self {
            variable: TEMPERATURE.to_owned(),
            start: "-40".to_owned(),
            stop: "125".to_owned(),
            points: "12".to_owned(),
            spacing: LINEAR,
            frequency: DEFAULT_FREQUENCY.to_owned(),
        }
    }

    /// A sweep of the test variable `name`, whose range is still to be typed.
    #[must_use]
    pub fn of_variable(name: &str) -> Self {
        Self {
            variable: name.to_owned(),
            start: String::new(),
            stop: String::new(),
            points: "11".to_owned(),
            spacing: LINEAR,
            frequency: DEFAULT_FREQUENCY.to_owned(),
        }
    }

    /// Whether it steps the temperature.
    #[must_use]
    pub fn is_temperature(&self) -> bool {
        self.variable.trim().eq_ignore_ascii_case(TEMPERATURE)
    }

    /// The swept values in solve order, or why they do not read.
    pub fn values(&self) -> Result<Vec<f64>, String> {
        let mut refused = Refusals::default();
        let values = self.read_values(&mut refused);
        refused.first(values)
    }

    /// Every refusal of the sweep, each at the row of its form that holds
    /// it: the variable, the two ends, the point count, the frequency.
    #[must_use]
    pub fn refusals(&self, positive_frequency: bool) -> Vec<FieldRefusal> {
        let mut refused = Refusals::default();
        self.read_values(&mut refused);
        refused.read("Frequency", self.frequency_hz(positive_frequency));
        refused.into_vec()
    }

    /// The swept values, each problem kept in `refused` at its row.
    fn read_values(&self, refused: &mut Refusals) -> Vec<f64> {
        let name = self.variable.trim();
        if name.is_empty() {
            refused.refuse("Variable", "choose the variable it sweeps");
        } else if !rspice_core::netlist::data_table_parameter_name_is_valid(name) {
            refused.refuse(
                "Variable",
                format!("{name} is not a variable name the engine reads"),
            );
        }
        if !refused.is_empty() {
            return Vec::new();
        }
        let read = |text: &str, what: &str| {
            if text.trim().is_empty() {
                return Err(format!("type the {what} value of {name}"));
            }
            crate::options::parse_si_value(text)
                .ok()
                .filter(|value| value.is_finite())
                .ok_or_else(|| format!("the {what} value {} does not read", text.trim()))
        };
        let start = refused.read("Start", read(&self.start, "start"));
        let stop = refused.read("Stop", read(&self.stop, "stop"));
        let points_label = sweep_point_label(self.spacing);
        let points = refused.read(
            points_label,
            self.points
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|points| *points > 0)
                .ok_or_else(|| "the point count must be a whole number above zero".to_owned()),
        );
        if !refused.is_empty() {
            return Vec::new();
        }
        let values = match self.spacing {
            LINEAR => linear(start, stop, points),
            spacing => {
                let base = if spacing == 0 { 10.0 } else { 2.0 };
                if start <= 0.0 || stop <= 0.0 {
                    refused.refuse(
                        if start <= 0.0 { "Start" } else { "Stop" },
                        format!(
                            "a spacing per {} needs a start and a stop above zero",
                            if spacing == 0 { "decade" } else { "octave" }
                        ),
                    );
                    return Vec::new();
                }
                if stop < start {
                    refused.refuse(
                        "Stop",
                        "the stop value must not be below the start value on a logarithmic \
                         spacing",
                    );
                    return Vec::new();
                }
                logarithmic(start, stop, points, base)
            }
        };
        if self.is_temperature()
            && let Some(cold) = values.iter().find(|value| **value < -273.15)
        {
            refused.refuse(
                if start < -273.15 { "Start" } else { "Stop" },
                format!("{cold} °C is below absolute zero"),
            );
            return Vec::new();
        }
        values
    }

    /// The frequency every value is solved at, in hertz. AC reads zero as
    /// its DC response; `positive` refuses it, as a noise density needs a
    /// bandwidth.
    pub fn frequency_hz(&self, positive: bool) -> Result<f64, String> {
        let text = self.frequency.trim();
        if text.is_empty() {
            return Err("type the frequency it runs at".to_owned());
        }
        let frequency = crate::options::parse_si_value(text)
            .ok()
            .filter(|value| value.is_finite())
            .ok_or_else(|| format!("the frequency {text} does not read"))?;
        if frequency < 0.0 || (positive && frequency == 0.0) {
            return Err(if positive {
                "the frequency must be above zero".to_owned()
            } else {
                "the frequency must not be negative".to_owned()
            });
        }
        Ok(frequency)
    }

    /// The table the engine runs: the one frequency on every row, and the
    /// swept values beside it.
    pub fn table(
        &self,
        positive_frequency: bool,
    ) -> Result<(Vec<f64>, AcDataParameterColumn), String> {
        let values = self.values()?;
        let frequency = self.frequency_hz(positive_frequency)?;
        let column = AcDataParameterColumn {
            name: if self.is_temperature() {
                TEMPERATURE.to_owned()
            } else {
                self.variable.trim().to_owned()
            },
            values,
        };
        Ok((vec![frequency; column.values.len()], column))
    }
}

/// `points` values from `start` to `stop`, both ends included; one point is
/// the start alone.
fn linear(start: f64, stop: f64, points: usize) -> Vec<f64> {
    if points == 1 {
        return vec![start];
    }
    let last = (points - 1) as f64;
    (0..points)
        .map(|index| {
            if index + 1 == points {
                stop
            } else {
                start + (stop - start) * index as f64 / last
            }
        })
        .collect()
}

/// `points` values per factor of `base` from `start`, up to and including
/// `stop` where the grid reaches it, as a `.ac dec` grid steps.
fn logarithmic(start: f64, stop: f64, points: usize, base: f64) -> Vec<f64> {
    let span = (stop / start).log(base) * points as f64;
    // A span that lands on a whole step within rounding reaches the stop.
    let steps = (span + 1e-9).floor() as usize;
    (0..=steps)
        .map(|step| start * base.powf(step as f64 / points as f64))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linear_sweep_includes_both_ends() {
        let sweep = VariableSweep::temperature();
        let values = sweep.values().unwrap();
        assert_eq!(values.len(), 12);
        assert_eq!(values[0], -40.0);
        assert_eq!(values[1], -25.0);
        assert_eq!(values[11], 125.0);
    }

    #[test]
    fn a_decade_sweep_steps_like_an_ac_grid() {
        let sweep = VariableSweep {
            start: "100".to_owned(),
            stop: "100k".to_owned(),
            points: "1".to_owned(),
            spacing: 0,
            ..VariableSweep::of_variable("rload")
        };
        let values = sweep.values().unwrap();
        assert_eq!(values.len(), 4);
        for (value, expected) in values.iter().zip([100.0, 1e3, 1e4, 1e5]) {
            assert!(
                (value / expected - 1.0).abs() < 1e-12,
                "{value} != {expected}"
            );
        }
    }

    #[test]
    fn each_refusal_says_what_to_change() {
        let refusal = |sweep: VariableSweep| sweep.values().unwrap_err();
        assert_eq!(
            refusal(VariableSweep::of_variable("")),
            "choose the variable it sweeps"
        );
        assert_eq!(
            refusal(VariableSweep::of_variable("rload")),
            "type the start value of rload"
        );
        assert_eq!(
            refusal(VariableSweep {
                start: "-300".to_owned(),
                ..VariableSweep::temperature()
            }),
            "-300 °C is below absolute zero"
        );
        assert_eq!(
            refusal(VariableSweep {
                start: "0".to_owned(),
                stop: "1k".to_owned(),
                spacing: 0,
                ..VariableSweep::of_variable("rload")
            }),
            "a spacing per decade needs a start and a stop above zero"
        );
        assert_eq!(
            VariableSweep {
                frequency: "0".to_owned(),
                ..VariableSweep::temperature()
            }
            .frequency_hz(true)
            .unwrap_err(),
            "the frequency must be above zero"
        );
    }

    #[test]
    fn the_table_holds_the_one_frequency_on_every_row() {
        let (frequencies, column) = VariableSweep {
            variable: "temp".to_owned(),
            ..VariableSweep::temperature()
        }
        .table(false)
        .unwrap();
        assert_eq!(frequencies, vec![1e3; 12]);
        assert_eq!(column.name, TEMPERATURE);
        assert_eq!(column.values.len(), 12);
    }
}
