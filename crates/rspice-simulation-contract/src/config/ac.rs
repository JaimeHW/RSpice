//! AC analysis configuration: sweep type, range, and points per decade.

use crate::config::FrequencySweep;

/// The AC sweep is the shared sweep vocabulary; an application test still names it so.
pub type AcSweepType = FrequencySweep;

// AC Analysis Configuration
//=============================================================================

/// AC analysis configuration
#[derive(Debug, Clone)]
pub struct AcAnalysisConfig {
    /// Sweep type
    pub sweep_type: FrequencySweep,
    /// Number of points (per decade/octave, or total for linear)
    pub num_points: usize,
    /// Start frequency (Hz)
    pub start_freq: f64,
    /// Stop frequency (Hz)
    pub stop_freq: f64,
}

/// The row of a band a refusal of [`AcAnalysisConfig::validate`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcBandField {
    Start,
    Stop,
    Points,
}

impl Default for AcAnalysisConfig {
    fn default() -> Self {
        Self {
            sweep_type: FrequencySweep::Decade,
            num_points: 10,
            start_freq: 1.0,
            stop_freq: 1e9,
        }
    }
}

impl AcAnalysisConfig {
    /// Generate SPICE .ac command
    pub fn to_spice(&self) -> String {
        format!(
            ".ac {} {} {} {}",
            self.sweep_type.runner_keyword(),
            self.num_points,
            self.start_freq,
            self.stop_freq
        )
    }

    /// Validate configuration
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let errors: Vec<String> = self
            .band_refusals()
            .into_iter()
            .map(|(_, error)| error)
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Every rule the band breaks, with the row each is about; two ends in
    /// the wrong order are Stop's to put right.
    pub(crate) fn band_refusals(&self) -> Vec<(AcBandField, String)> {
        let mut errors = Vec::new();

        if !self.start_freq.is_finite() {
            errors.push((
                AcBandField::Start,
                "Start frequency must be finite".to_string(),
            ));
        } else if self.start_freq < 0.0
            || (self.start_freq == 0.0 && self.sweep_type != FrequencySweep::Linear)
        {
            errors.push((
                AcBandField::Start,
                "Start frequency must be nonnegative for LIN and positive for DEC/OCT".to_string(),
            ));
        }
        if !self.stop_freq.is_finite() {
            errors.push((
                AcBandField::Stop,
                "Stop frequency must be finite".to_string(),
            ));
        } else if self.stop_freq < 0.0 {
            errors.push((
                AcBandField::Stop,
                "Stop frequency must be nonnegative".to_string(),
            ));
        }
        if self.start_freq.is_finite()
            && self.stop_freq.is_finite()
            && self.start_freq > self.stop_freq
        {
            errors.push((
                AcBandField::Stop,
                "Start frequency must not exceed stop frequency".to_string(),
            ));
        }
        if self.num_points == 0 {
            errors.push((
                AcBandField::Points,
                "Number of points must be positive".to_string(),
            ));
        }
        errors
    }
}

/// AC analysis over a frequency axis the author states point by point.
///
/// This is `.AC DATA=<table>`, and it is a different request from a graded
/// `.AC`: there is no band and no point density, only the exact frequencies to
/// solve at. `table_name` is the `.DATA` table the card refers to — generated
/// beside the card for an authored axis, or the deck's own name when the
/// analysis was read from a hand-written deck.
#[derive(Debug, Clone, PartialEq)]
pub struct AcDataAnalysisConfig {
    /// Name of the `.DATA` table the `.AC` card reads its axis from.
    pub table_name: String,
    /// The exact frequency axis, in solve order.
    pub frequencies: Vec<f64>,
    /// Whether the axis was authored here, or imported with a deck's own table
    /// whose row order and row-local overrides belong to its author.
    pub authored: bool,
    pub parameter_columns: Vec<AcDataParameterColumn>,
}

/// Values applied with each frequency, in the same row order.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcDataParameterColumn {
    pub name: String,
    pub values: Vec<f64>,
}

/// Ownership of a table-driven AC request. Defaults preserve frequency-only plans.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AcDataTableOptions {
    pub from_netlist: bool,
    pub parameter_columns: Vec<AcDataParameterColumn>,
}

impl AcDataTableOptions {
    pub fn config(&self, table_name: &str, frequencies: Vec<f64>) -> AcDataAnalysisConfig {
        AcDataAnalysisConfig {
            table_name: table_name.to_owned(),
            frequencies,
            authored: !self.from_netlist,
            parameter_columns: self.parameter_columns.clone(),
        }
    }
}

impl Default for AcDataAnalysisConfig {
    fn default() -> Self {
        Self {
            table_name: super::frequency_table::AC_FREQUENCY_TABLE.to_owned(),
            frequencies: Vec::new(),
            authored: true,
            parameter_columns: Vec::new(),
        }
    }
}

impl AcDataAnalysisConfig {
    /// The `.AC DATA=` card, followed by the table it reads.
    ///
    /// An imported table is already in the deck under its own name, so only
    /// the card is written; an authored axis carries its table with it.
    #[must_use]
    pub fn to_spice(&self) -> String {
        let table = self.table_name.trim();
        if !self.authored {
            return format!(".ac DATA={table}");
        }
        if self.parameter_columns.is_empty() {
            return format!(
                ".ac DATA={table}\n{}",
                super::frequency_table::explicit_frequency_table(table, &self.frequencies)
            );
        }
        let mut text = format!(".ac DATA={table}\n.DATA {table}\n+ HERTZ");
        for column in &self.parameter_columns {
            text.push_str(&format!(" {}", column.name));
        }
        for row in 0..self.frequencies.len() {
            text.push_str(&format!("\n+ {:.17e}", self.frequencies[row]));
            for column in &self.parameter_columns {
                text.push_str(&format!(" {:.17e}", column.values[row]));
            }
        }
        text.push_str("\n.ENDDATA");
        text
    }

    pub fn authored_table(&self) -> rspice_core::netlist::DataTable {
        rspice_core::netlist::DataTable {
            name: self.table_name.clone(),
            params: std::iter::once("HERTZ".to_owned())
                .chain(
                    self.parameter_columns
                        .iter()
                        .map(|column| column.name.clone()),
                )
                .collect(),
            rows: self
                .frequencies
                .iter()
                .enumerate()
                .map(|(row, frequency)| {
                    std::iter::once(*frequency)
                        .chain(
                            self.parameter_columns
                                .iter()
                                .map(|column| column.values[row]),
                        )
                        .collect()
                })
                .collect(),
        }
    }

    /// Validate the complete, executable table-driven configuration.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if !super::noise::is_single_spice_identifier_token(&self.table_name) {
            errors.push("AC DATA table name must be a single SPICE identifier".to_owned());
        }
        if self.authored || !self.frequencies.is_empty() {
            errors.extend(super::frequency_table::validate_ac_frequencies(
                &self.frequencies,
            ));
        }
        if !self.authored && !self.parameter_columns.is_empty() {
            errors.push("A netlist-owned table cannot also have authored parameter columns".into());
        }
        let mut names = std::collections::BTreeSet::from(["FREQ".to_owned(), "HERTZ".to_owned()]);
        for column in &self.parameter_columns {
            if !rspice_core::netlist::data_table_parameter_name_is_valid(&column.name) {
                errors.push(format!("Invalid AC DATA parameter name '{}'", column.name));
            }
            if !names.insert(column.name.to_ascii_uppercase()) {
                errors.push(format!(
                    "Duplicate or reserved AC DATA column '{}'",
                    column.name
                ));
            }
            if column.values.len() != self.frequencies.len() {
                errors.push(format!(
                    "AC DATA column '{}' needs one value per frequency ({} values)",
                    column.name,
                    self.frequencies.len()
                ));
            }
            if column.values.iter().any(|value| !value.is_finite()) {
                errors.push(format!(
                    "AC DATA column '{}' must contain finite values",
                    column.name
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_rejects_non_finite_frequency_bounds() {
        for (start_freq, stop_freq) in [
            (f64::NAN, 1.0),
            (f64::INFINITY, 1.0),
            (f64::NEG_INFINITY, 1.0),
            (1.0, f64::NAN),
            (1.0, f64::INFINITY),
            (1.0, f64::NEG_INFINITY),
        ] {
            let config = AcAnalysisConfig {
                start_freq,
                stop_freq,
                ..AcAnalysisConfig::default()
            };
            assert!(
                config.validate().is_err(),
                "accepted start={start_freq}, stop={stop_freq}"
            );
        }
    }

    #[test]
    fn validation_keeps_finite_positive_ordered_bounds() {
        assert!(AcAnalysisConfig::default().validate().is_ok());
    }

    /// The two analyses that sweep an authored frequency axis have to write the
    /// same table for the same axis. They did not always: the noise writer
    /// owned the column keyword, the decimal format and the `.ENDDATA` line on
    /// its own, so an AC copy of them could have drifted by any one of the
    /// three and produced a deck that swept a different axis than the form.
    #[test]
    fn the_noise_and_ac_frequency_tables_share_one_writer() {
        let frequencies = vec![10.0, 1.0e3, 1.0 / 3.0e-6];
        let ac = AcDataAnalysisConfig {
            frequencies: frequencies.clone(),
            ..AcDataAnalysisConfig::default()
        };
        let noise = crate::config::NoiseAnalysisConfig {
            output_node: "out".to_owned(),
            input_source: "V1".to_owned(),
            explicit_frequencies: Some(frequencies.clone()),
            ..crate::config::NoiseAnalysisConfig::default()
        };

        let table_body = |deck: &str| {
            deck.lines()
                .skip_while(|line| !line.starts_with(".DATA "))
                .skip(1)
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(table_body(&ac.to_spice()), table_body(&noise.to_spice()));
        assert!(table_body(&ac.to_spice()).starts_with("+ HERTZ\n"));

        // Each analysis still names its own generated table, and each card
        // refers to the table it wrote.
        assert!(
            ac.to_spice()
                .starts_with(".ac DATA=rspice_ac_frequency\n.DATA rspice_ac_frequency\n")
        );
        assert!(noise.to_spice().starts_with(
            ".noise V(out) V1 DATA=rspice_noise_frequency\n.DATA rspice_noise_frequency\n"
        ));
    }

    #[test]
    fn an_imported_table_is_referenced_and_not_rewritten() {
        let imported = AcDataAnalysisConfig {
            table_name: "pts".to_owned(),
            frequencies: vec![10.0, 1.0],
            authored: false,
            parameter_columns: Vec::new(),
        };
        assert_eq!(imported.to_spice(), ".ac DATA=pts");
        assert!(
            imported.validate().is_ok(),
            "a deck's own table keeps its author's row order"
        );
    }

    #[test]
    fn an_ac_axis_requires_finite_nonnegative_values_and_preserves_order() {
        for frequencies in [vec![], vec![-1.0], vec![f64::NAN], vec![f64::INFINITY]] {
            let config = AcDataAnalysisConfig {
                frequencies,
                ..AcDataAnalysisConfig::default()
            };
            assert!(config.validate().is_err(), "{config:?}");
        }
        let config = AcDataAnalysisConfig {
            frequencies: vec![100.0, 0.0, 10.0, 10.0],
            ..AcDataAnalysisConfig::default()
        };
        assert!(config.validate().is_ok());
    }
}

#[cfg(test)]
mod single_frequency_tests {
    use super::*;

    #[test]
    fn zero_frequency_remains_invalid_on_a_logarithmic_axis() {
        for kind in [FrequencySweep::Decade, FrequencySweep::Octave] {
            assert!(
                AcAnalysisConfig {
                    sweep_type: kind,
                    start_freq: 0.0,
                    ..Default::default()
                }
                .validate()
                .is_err()
            );
        }
    }
}
