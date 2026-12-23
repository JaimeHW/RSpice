//! Unified tabular result model shared by `run`, `convert`, and `compare`.
//!
//! Every analysis that honors `--output` routes its tabular results through
//! [`ExportTable`], which renders the same data in any requested
//! [`OutputFormat`]. HDF5 retains a typed table section; analyses with richer
//! HDF5 sections may use their own projections:
//!
//! - `raw` / `ascii`: SPICE rawfile (binary or ASCII values), with
//!   `Flags: complex` and interleaved real/imaginary pairs for AC data
//! - `csv` / `tsv`: one column for the scale plus one (real) or two
//!   (complex, `Re(..)`/`Im(..)`) columns per signal
//! - `json`: a `{"analysis", "scale", "signals"}` document
//!
//! The same structure is what `convert` and `compare` read files back into;
//! see [`crate::commands::waveform_io`]. `vcd` is not among them: a dump
//! carries irregular event timelines rather than grid columns, so it is built
//! by [`crate::commands::vcd_io`] and refused here.

use crate::cli::{CliError, OutputFormat};
use crate::commands::publish;
use crate::commands::run_signals::{ComplexSignal, ScalarSignal};
use rspice_core::io::raw_export;
use rspice_formats::delimited::layout::{ColumnKind, RECORD_MARKER, infer_layout};
use rspice_formats::delimited::metadata::{ColumnMetadata, TableMetadata};
use rspice_vocabulary::signal_name::{device_value, signal_identity};
use std::io::Write;
use std::path::Path;

/// Data for one exported signal column.
#[derive(Clone)]
pub(crate) enum ColumnData {
    NullableReal(Vec<Option<f64>>),
    NullableComplex(Vec<Option<rspice_core::Complex64>>),
    Real(Vec<f64>),
    Complex { real: Vec<f64>, imag: Vec<f64> },
}

impl ColumnData {
    pub(crate) fn optional_real(values: Vec<Option<f64>>) -> Self {
        if values.iter().all(Option::is_some) {
            Self::Real(values.into_iter().flatten().collect())
        } else {
            Self::NullableReal(values)
        }
    }

    pub(crate) fn optional_complex(values: Vec<Option<rspice_core::Complex64>>) -> Self {
        if values.iter().all(Option::is_some) {
            let (real, imag) = values
                .into_iter()
                .flatten()
                .map(|value| (value.re, value.im))
                .unzip();
            Self::Complex { real, imag }
        } else {
            Self::NullableComplex(values)
        }
    }

    pub(crate) fn optional_complex_parts(
        real: Vec<Option<f64>>,
        imag: Vec<Option<f64>>,
    ) -> Result<Self, &'static str> {
        if real.len() != imag.len() {
            return Err("complex component lengths differ");
        }
        // Keep ordinary dense imports on their original two-vector path.
        if real.iter().chain(&imag).all(Option::is_some) {
            return Ok(Self::Complex {
                real: real.into_iter().flatten().collect(),
                imag: imag.into_iter().flatten().collect(),
            });
        }
        let values = real
            .into_iter()
            .zip(imag)
            .map(|(real, imag)| match (real, imag) {
                (Some(real), Some(imag)) => Ok(Some(rspice_core::Complex64::new(real, imag))),
                (None, None) => Ok(None),
                _ => Err("complex real and imaginary samples must have matching availability"),
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self::NullableComplex(values))
    }
}

/// One exported signal column.
#[derive(Clone)]
pub(crate) struct ExportColumn {
    /// Explicit unit symbol, preserving case and prefixes; None is unstated.
    pub(crate) unit: Option<String>,
    /// Display name, e.g. `V(out)` or `onoise_spectrum`
    pub(crate) name: String,
    /// Rawfile variable type, e.g. `voltage`
    pub(crate) var_type: String,
    pub(crate) data: ColumnData,
}

/// A complete result table for one analysis.
#[derive(Clone)]
pub(crate) struct ExportTable {
    /// Explicit unit of the independent coordinate.
    pub(crate) scale_unit: Option<String>,
    /// JSON `analysis` tag, e.g. `ac`
    pub(crate) analysis: String,
    /// Rawfile `Plotname`, e.g. `AC Analysis`
    pub(crate) plot_name: String,
    /// Scale (independent variable) name, e.g. `time` or `frequency`
    pub(crate) scale_name: String,
    /// Rawfile variable type of the scale
    pub(crate) scale_type: String,
    /// The analysis swept the scale by decade or octave, which a rawfile
    /// states as `Flags: log`. `false` when the table does not know how
    /// the scale was swept; it is never inferred from the samples.
    pub(crate) logarithmic: bool,
    pub(crate) scale: Vec<f64>,
    pub(crate) columns: Vec<ExportColumn>,
}

/// The base unit legacy rawfile types imply. Unknown types state no unit.
pub(crate) fn type_unit(var_type: &str) -> Option<&'static str> {
    if var_type.trim() == "S" {
        return Some("S");
    }
    Some(match var_type.trim().to_ascii_lowercase().as_str() {
        "v" | "volt" | "volts" | "voltage" => "V",
        "a" | "amp" | "ampere" | "amperes" | "current" => "A",
        "s" | "sec" | "second" | "seconds" | "time" => "s",
        "hz" | "hertz" | "frequency" => "Hz",
        "rad/s" | "radian_per_second" | "angular_frequency" => "rad/s",
        "pole" | "zero" => "rad/s",
        "ohm" | "ohms" | "resistance" | "impedance" => "ohm",
        "siemens" | "mho" | "conductance" => "S",
        "w" | "watt" | "power" => "W",
        "deg" | "degree" | "degrees" => "deg",
        "rad" | "radian" | "radians" => "rad",
        "1" | "scalar" | "ratio" | "dimensionless" | "index" => "1",
        "logic" | "digital" => "logic",
        _ => return None,
    })
}

pub(crate) fn stated_unit(unit: &rspice_core::execution::SignalUnit) -> Option<String> {
    (unit != &rspice_core::execution::SignalUnit::Unspecified).then(|| unit.symbol())
}

/// Preserve known physical quantities when flattening a typed result descriptor.
pub(crate) fn unit_type<'a>(
    unit: &rspice_core::execution::SignalUnit,
    fallback: &'a str,
) -> &'a str {
    use rspice_core::execution::SignalUnit;
    match unit {
        SignalUnit::Volt => "voltage",
        SignalUnit::Ampere => "current",
        SignalUnit::Ohm => "resistance",
        SignalUnit::Siemens => "conductance",
        SignalUnit::Watt => "power",
        SignalUnit::Hertz => "frequency",
        SignalUnit::Second => "time",
        SignalUnit::Degree => "degrees",
        SignalUnit::Radian => "radians",
        SignalUnit::RadianPerSecond => "angular_frequency",
        SignalUnit::Dimensionless => "dimensionless",
        SignalUnit::Logic => "digital",
        _ => fallback,
    }
}

/// Build a table from real-valued signals (transient, DC sweep, noise, ...).
pub(crate) fn scalar_table(
    analysis: impl Into<String>,
    plot_name: impl Into<String>,
    scale_name: impl Into<String>,
    scale_type: impl Into<String>,
    scale: Vec<f64>,
    signals: &[ScalarSignal],
) -> ExportTable {
    ExportTable {
        scale_unit: None,
        analysis: analysis.into(),
        plot_name: plot_name.into(),
        scale_name: scale_name.into(),
        scale_type: scale_type.into(),
        logarithmic: false,
        scale,
        columns: signals
            .iter()
            .map(|signal| scalar_column(signal, signal.values.clone()))
            .collect(),
    }
}

/// [`scalar_table`] for a caller done with the samples: they move into the
/// table, where a gate-level transient would otherwise hold another copy of
/// tens of millions of values. The signals keep their names and kinds.
pub(crate) fn scalar_table_taking_samples(
    analysis: impl Into<String>,
    plot_name: impl Into<String>,
    scale_name: impl Into<String>,
    scale_type: impl Into<String>,
    scale: Vec<f64>,
    signals: &mut [ScalarSignal],
) -> ExportTable {
    ExportTable {
        scale_unit: None,
        analysis: analysis.into(),
        plot_name: plot_name.into(),
        scale_name: scale_name.into(),
        scale_type: scale_type.into(),
        logarithmic: false,
        scale,
        columns: signals
            .iter_mut()
            .map(|signal| {
                let values = std::mem::take(&mut signal.values);
                scalar_column(signal, values)
            })
            .collect(),
    }
}

fn scalar_column(signal: &ScalarSignal, values: Vec<f64>) -> ExportColumn {
    ExportColumn {
        unit: signal.unit_symbol(),
        name: signal.display_name.clone(),
        var_type: signal.raw_variable_type().to_string(),
        data: ColumnData::Real(values),
    }
}

/// Build a table from complex-valued signals (AC and related sweeps).
pub(crate) fn complex_table(
    analysis: impl Into<String>,
    plot_name: impl Into<String>,
    scale: Vec<f64>,
    signals: &[ComplexSignal],
) -> ExportTable {
    ExportTable {
        scale_unit: None,
        analysis: analysis.into(),
        plot_name: plot_name.into(),
        scale_name: "frequency".to_string(),
        scale_type: "frequency".to_string(),
        logarithmic: false,
        scale,
        columns: signals
            .iter()
            .map(|signal| ExportColumn {
                unit: signal.unit_symbol(),
                name: signal.display_name.clone(),
                var_type: signal.raw_variable_type().to_string(),
                data: signal.column_data(),
            })
            .collect(),
    }
}

/// A table has no HDL symbol table, so the event column carries the
/// resolved spelling of its operand.
pub(super) fn event_operand(name: &str) -> Option<&str> {
    let (operator, rest) = name.trim().split_once('(')?;
    match operator {
        "D" | "d" | "E" | "e" => rest.strip_suffix(')').map(str::trim),
        _ => None,
    }
}

/// SPICE folds case, but HDL operands retain their declared spelling, and a
/// device value the case of its parameter: a Verilog-A module tells `gm` from
/// `GM`.
pub(super) fn quantity_identity(name: &str) -> String {
    let mut key = name.trim().to_owned();
    if event_operand(&key).is_some() {
        key[..1].make_ascii_lowercase();
    } else {
        key = signal_identity(&key);
    }
    key
}

/// Index both full quantity names and their bare operands. Conversion
/// resolves one column, comparison can also resolve a Re/Im pair.
pub(super) struct QuantityIndex<'a> {
    names: Vec<&'a str>,
    aliases: std::collections::HashMap<String, Vec<usize>>,
}

impl<'a> QuantityIndex<'a> {
    pub(super) fn new(names: impl Iterator<Item = &'a str>) -> Self {
        let names: Vec<_> = names.map(str::trim).collect();
        let mut aliases = std::collections::HashMap::<String, Vec<usize>>::new();
        for (index, name) in names.iter().enumerate() {
            let name = name.to_ascii_lowercase();
            // A reason indicator such as "gain:unavailable(gain)" is
            // metadata for the scalar. Its argument is not a probe alias.
            if let Some(inner) = name
                .split_once('(')
                .filter(|(operator, _)| !operator.contains(':'))
                .and_then(|(_, rest)| rest.strip_suffix(')'))
            {
                aliases
                    .entry(inner.trim().to_owned())
                    .or_default()
                    .push(index);
            }
            aliases.entry(name).or_default().push(index);
        }
        Self { names, aliases }
    }

    pub(super) fn matching(&self, want: &str) -> Vec<usize> {
        let name = want.trim().to_ascii_lowercase();
        let qualified = name.contains('(') && name.ends_with(')');
        let mut matches: Vec<_> = self
            .aliases
            .get(&name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&i| !qualified || self.names[i].eq_ignore_ascii_case(&name))
            .collect();
        // An exact HDL spelling disambiguates a folded match. Ordinary
        // collisions, such as voltage and current, stay ambiguous.
        if matches.len() > 1
            && matches
                .iter()
                .all(|&i| event_operand(self.names[i]).is_some())
        {
            let operand = event_operand(want).unwrap_or_else(|| want.trim());
            let exact = |&i: &usize| event_operand(self.names[i]) == Some(operand);
            if matches.iter().any(exact) {
                matches.retain(exact);
            }
        }
        // So does the exact spelling of a module variable.
        if matches.len() > 1
            && matches
                .iter()
                .all(|&i| device_value(self.names[i]).is_some())
        {
            let identity = quantity_identity(want);
            let exact = |&i: &usize| quantity_identity(self.names[i]) == identity;
            if matches.iter().any(exact) {
                matches.retain(exact);
            }
        }
        matches
    }
}

impl ExportTable {
    /// This table, its scale declared as swept by decade or octave when
    /// `logarithmic` is true. Only a caller that knows how the analysis
    /// spaced its scale says so.
    pub(crate) fn swept_logarithmically(mut self, logarithmic: bool) -> Self {
        self.logarithmic = logarithmic;
        self
    }

    /// Dense formats carry nullable columns as an explicitly typed value/validity pair.
    /// Zero padding is meaningful only with the accompanying 0/1 validity column.
    pub(crate) fn dense_encoding(&self) -> std::borrow::Cow<'_, Self> {
        if !self.columns.iter().any(|c| {
            matches!(
                c.data,
                ColumnData::NullableReal(_) | ColumnData::NullableComplex(_)
            )
        }) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut table = self.clone();
        let mut names: std::collections::HashSet<_> =
            self.columns.iter().map(|c| c.name.clone()).collect();
        table.columns = table
            .columns
            .into_iter()
            .flat_map(|column| {
                let (data, validity, representation) = match &column.data {
                    ColumnData::NullableReal(values) => (
                        ColumnData::Real(values.iter().map(|v| v.unwrap_or(0.0)).collect()),
                        values.iter().map(|v| f64::from(v.is_some())).collect(),
                        "nullable_real",
                    ),
                    ColumnData::NullableComplex(values) => (
                        ColumnData::Complex {
                            real: values.iter().map(|v| v.map_or(0.0, |v| v.re)).collect(),
                            imag: values.iter().map(|v| v.map_or(0.0, |v| v.im)).collect(),
                        },
                        values.iter().map(|v| f64::from(v.is_some())).collect(),
                        "nullable_complex",
                    ),
                    _ => return vec![column],
                };
                let base = format!("Valid({})", column.name);
                let mut mask_name = base.clone();
                let mut suffix = 1;
                while !names.insert(mask_name.clone()) {
                    mask_name = format!("{base} [{suffix}]");
                    suffix += 1;
                }
                vec![
                    ExportColumn {
                        name: column.name,
                        var_type: format!("{representation}:{}", column.var_type),
                        unit: column.unit,
                        data,
                    },
                    ExportColumn {
                        name: mask_name,
                        var_type: format!("nullable_validity:{}", column.var_type),
                        unit: Some("1".into()),
                        data: ColumnData::Real(validity),
                    },
                ]
            })
            .collect();
        std::borrow::Cow::Owned(table)
    }

    pub(crate) fn restore_nullable_columns(&mut self) -> Result<(), String> {
        use rspice_formats::numeric::nullable::{
            DenseNumericColumn, decode_dense_validity, nullable_value_type,
        };
        let mut columns = Vec::new();
        let mut encoded = std::mem::take(&mut self.columns).into_iter();
        while let Some(column) = encoded.next() {
            let Some((kind, complex)) = nullable_value_type(&column.var_type) else {
                if column.var_type.starts_with("nullable_validity:") {
                    return Err("nullable validity column has no preceding value column".into());
                }
                columns.push(column);
                continue;
            };
            let validity = encoded
                .next()
                .ok_or("nullable value column has no validity column")?;
            fn numeric(column: &ExportColumn) -> Result<DenseNumericColumn<'_>, String> {
                let (real, imag) = match &column.data {
                    ColumnData::Real(real) => (real.as_slice(), None),
                    ColumnData::Complex { real, imag } => (real.as_slice(), Some(imag.as_slice())),
                    _ => {
                        return Err(
                            "nullable dense column representation does not match its type".into(),
                        );
                    }
                };
                Ok(DenseNumericColumn {
                    kind: &column.var_type,
                    unit: column.unit.as_deref(),
                    real,
                    imag,
                })
            }
            let defined = decode_dense_validity(numeric(&column)?, numeric(&validity)?)?;
            let name = column.name;
            let restore = |values: Vec<f64>| -> Vec<Option<f64>> {
                values
                    .into_iter()
                    .zip(&defined)
                    .map(|(value, &defined)| defined.then_some(value))
                    .collect()
            };
            let data = match (complex, column.data) {
                (false, ColumnData::Real(values)) => ColumnData::optional_real(restore(values)),
                (true, ColumnData::Complex { real, imag }) => {
                    ColumnData::optional_complex_parts(restore(real), restore(imag))?
                }
                _ => {
                    return Err(
                        "nullable dense column representation does not match its type".into(),
                    );
                }
            };
            columns.push(ExportColumn {
                name,
                var_type: kind.to_owned(),
                unit: column.unit,
                data,
            });
        }
        self.columns = columns;
        Ok(())
    }

    pub(crate) fn is_complex(&self) -> bool {
        self.columns.iter().any(|column| {
            matches!(
                column.data,
                ColumnData::Complex { .. } | ColumnData::NullableComplex(_)
            )
        })
    }

    /// Keep only the requested columns, matching names without case sensitivity.
    /// Qualified names select exactly that column; a bare alias must be unique.
    pub(crate) fn select_variables(&mut self, requested: &[String]) -> Result<(), CliError> {
        let Some(keep) = self.selected_columns(requested)? else {
            return Ok(());
        };
        let mut keep = keep.into_iter();
        self.columns.retain(|_| keep.next().unwrap_or(false));
        Ok(())
    }

    /// Which columns [`Self::select_variables`] keeps, or `None` when it keeps them all.
    pub(crate) fn selected_columns(
        &self,
        requested: &[String],
    ) -> Result<Option<Vec<bool>>, CliError> {
        if requested.is_empty() {
            return Ok(None);
        }

        let index = QuantityIndex::new(self.columns.iter().map(|column| column.name.as_str()));
        let mut keep = vec![false; self.columns.len()];
        for want in requested {
            let matches = index.matching(want);
            match matches.as_slice() {
                [] => {
                    return Err(CliError::InvalidArgument {
                        message: format!("variable '{want}' not found in input"),
                        suggestion: Some(format!(
                            "available variables: {}",
                            self.columns
                                .iter()
                                .map(|column| column.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )),
                    });
                }
                [index] => keep[*index] = true,
                _ => {
                    return Err(CliError::InvalidArgument {
                        message: format!("variable selector '{want}' is ambiguous"),
                        suggestion: Some(format!(
                            "use a full column name: {}",
                            matches
                                .iter()
                                .map(|&index| self.columns[index].name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )),
                    });
                }
            }
        }
        Ok(Some(keep))
    }

    /// Keep only rows whose scale value lies within `[start, stop]`.
    pub(crate) fn clip_scale_range(&mut self, start: Option<f64>, stop: Option<f64>) {
        if start.is_none() && stop.is_none() {
            return;
        }
        let lo = start.unwrap_or(f64::NEG_INFINITY);
        let hi = stop.unwrap_or(f64::INFINITY);

        let keep: Vec<bool> = self
            .scale
            .iter()
            .map(|&value| value >= lo && value <= hi)
            .collect();

        fn filter<T>(values: &mut Vec<T>, keep: &[bool]) {
            let mut index = 0;
            values.retain(|_| {
                let kept = keep.get(index).copied().unwrap_or(false);
                index += 1;
                kept
            });
        }

        filter(&mut self.scale, &keep);
        for column in &mut self.columns {
            match &mut column.data {
                ColumnData::NullableReal(values) => filter(values, &keep),
                ColumnData::NullableComplex(values) => filter(values, &keep),
                ColumnData::Real(values) => filter(values, &keep),
                ColumnData::Complex { real, imag } => {
                    filter(real, &keep);
                    filter(imag, &keep);
                }
            }
        }
    }

    /// Write the table to `path` in the requested format.
    ///
    /// VCD is not a table at all — it carries event timelines, which only a
    /// transient captures — so it is refused here rather than flattened.
    pub(crate) fn write(&self, path: &Path, format: OutputFormat) -> Result<(), CliError> {
        self.validate_samples(path)?;
        if format == OutputFormat::Hdf5 {
            return crate::hdf5::write_table(path, self, None);
        }
        if format == OutputFormat::Vcd {
            return Err(crate::commands::vcd_io::unsupported_analysis(
                &self.analysis,
            ));
        }

        publish::artifact(path, |writer| self.write_to(writer, path, format))
            .map_err(|error| crate::cli::map_atomic_output_error(path, error))
    }

    /// Serialize this table into an already staged artifact.
    pub(crate) fn write_to(
        &self,
        writer: &mut dyn Write,
        path: &Path,
        format: OutputFormat,
    ) -> Result<(), CliError> {
        self.validate_samples(path)?;
        match format {
            OutputFormat::Raw => self.write_raw(writer, path, true, false),
            OutputFormat::RawAscii => self.write_raw(writer, path, false, false),
            OutputFormat::Csv => self.write_delimited(writer, path, ','),
            OutputFormat::Tsv => self.write_delimited(writer, path, '\t'),
            OutputFormat::Json => self.write_json(writer, path),
            OutputFormat::Hdf5 => {
                crate::hdf5::write_hdf5_to_writer(writer, &crate::hdf5::table_data(self, None))
                    .map_err(|error| crate::hdf5::map_output_error(path, error))
            }
            OutputFormat::Vcd => Err(crate::commands::vcd_io::unsupported_analysis(
                &self.analysis,
            )),
        }
    }

    /// A real sample may be infinite, as the input impedance `.TF` finds
    /// behind a source that drives only a capacitor is: that is the answer,
    /// written as each format writes infinity. A NaN is no answer at all, and
    /// a complex sample and the coordinate are finite.
    fn validate_samples(&self, path: &Path) -> Result<(), CliError> {
        let expected = self.scale.len();
        let valid = self.scale.iter().all(|v| v.is_finite())
            && self.columns.iter().all(|column| match &column.data {
                ColumnData::Real(values) => {
                    values.len() == expected && values.iter().all(|v| !v.is_nan())
                }
                ColumnData::NullableReal(values) => {
                    values.len() == expected && values.iter().flatten().all(|v| !v.is_nan())
                }
                ColumnData::NullableComplex(values) => {
                    values.len() == expected
                        && values
                            .iter()
                            .flatten()
                            .all(|v| v.re.is_finite() && v.im.is_finite())
                }
                ColumnData::Complex { real, imag } => {
                    real.len() == expected
                        && imag.len() == expected
                        && real.iter().chain(imag).all(|v| v.is_finite())
                }
            });
        if valid {
            Ok(())
        } else {
            Err(invalid_samples(path))
        }
    }

    /// Serialize this table's header and layout around `points` dense real rows read from
    /// `value(row, variable)`, where variable 0 is the scale, instead of from the table's own
    /// samples: the table of a run whose rows stream from a results store. Raw and delimited
    /// formats only, and every column real. The rows are written exactly as the same samples
    /// held in the table would be.
    pub(crate) fn write_streamed_to(
        &self,
        writer: &mut dyn Write,
        path: &Path,
        format: OutputFormat,
        points: usize,
        mut value: impl FnMut(usize, usize) -> f64,
    ) -> Result<(), CliError> {
        if self
            .columns
            .iter()
            .any(|column| !matches!(column.data, ColumnData::Real(_)))
        {
            return Err(CliError::InternalError {
                message: "a streamed table has a column that is not dense real".to_owned(),
            });
        }
        let delimiter = match format {
            OutputFormat::Raw | OutputFormat::RawAscii => {
                let binary = format == OutputFormat::Raw;
                return self.write_raw_rows(
                    writer,
                    path,
                    binary,
                    false,
                    points,
                    |row, variable| (value(row, variable), 0.0),
                );
            }
            OutputFormat::Csv => ',',
            OutputFormat::Tsv => '\t',
            OutputFormat::Json | OutputFormat::Hdf5 | OutputFormat::Vcd => {
                return Err(CliError::InternalError {
                    message: format!("a {format:?} table is not written from streamed rows"),
                });
            }
        };
        let io_err = |e: std::io::Error| CliError::output_error(path, e);
        let record = self.write_delimited_header(writer, path, delimiter)?;
        let columns = self.columns.len();
        for row in 0..points {
            write!(writer, "{:.17e}", value(row, 0)).map_err(io_err)?;
            for column in 1..=columns {
                write!(writer, "{}{:.17e}", delimiter, value(row, column)).map_err(io_err)?;
            }
            writeln!(writer).map_err(io_err)?;
        }
        Self::write_delimited_record(writer, path, delimiter, record)
    }

    /// Value of `column` at row `row` as (real, imag).
    fn value_at(data: &ColumnData, row: usize) -> (f64, f64) {
        match data {
            ColumnData::NullableReal(values) => {
                (values.get(row).copied().flatten().unwrap_or(0.0), 0.0)
            }
            ColumnData::NullableComplex(values) => values
                .get(row)
                .copied()
                .flatten()
                .map_or((0.0, 0.0), |v| (v.re, v.im)),
            ColumnData::Real(values) => (values.get(row).copied().unwrap_or(0.0), 0.0),
            ColumnData::Complex { real, imag } => (
                real.get(row).copied().unwrap_or(0.0),
                imag.get(row).copied().unwrap_or(0.0),
            ),
        }
    }

    pub(super) fn write_stepped_raw(
        &self,
        writer: &mut dyn Write,
        path: &Path,
        binary: bool,
    ) -> Result<(), CliError> {
        self.validate_samples(path)?;
        self.write_raw(writer, path, binary, true)
    }

    fn write_raw<W: Write + ?Sized>(
        &self,
        writer: &mut W,
        path: &Path,
        binary: bool,
        stepped: bool,
    ) -> Result<(), CliError> {
        let encoded = self.dense_encoding();
        if let std::borrow::Cow::Owned(table) = encoded {
            return table.write_raw(writer, path, binary, stepped);
        }
        self.write_raw_rows(
            writer,
            path,
            binary,
            stepped,
            self.scale.len(),
            |row, variable| match variable.checked_sub(1) {
                None => (self.scale[row], 0.0),
                Some(column) => Self::value_at(&self.columns[column].data, row),
            },
        )
    }

    /// A rawfile of `points` rows of this table's variables, each value read from `value(row,
    /// variable)`, where variable 0 is the scale. The table's own samples are not read.
    fn write_raw_rows<W: Write + ?Sized>(
        &self,
        writer: &mut W,
        path: &Path,
        binary: bool,
        stepped: bool,
        points: usize,
        value: impl FnMut(usize, usize) -> (f64, f64),
    ) -> Result<(), CliError> {
        let complex = self.is_complex();
        let io_err = |e: std::io::Error| CliError::output_error(path, e);

        let escaped_plot = self.plot_name.is_empty()
            || self.plot_name.trim() != self.plot_name
            || self.plot_name.chars().any(char::is_control);
        let plot_name = if escaped_plot {
            raw_token(&self.plot_name)
        } else {
            std::borrow::Cow::Borrowed(self.plot_name.as_str())
        };
        let variables = || {
            std::iter::once((self.scale_name.as_str(), self.scale_type.as_str())).chain(
                self.columns
                    .iter()
                    .map(|column| (column.name.as_str(), column.var_type.as_str())),
            )
        };
        let text_metadata = escaped_plot
            || variables()
                .any(|(name, var_type)| needs_raw_escape(name) || needs_raw_escape(var_type));

        let units: Vec<_> = std::iter::once(self.scale_unit.clone())
            .chain(self.columns.iter().map(|column| column.unit.clone()))
            .collect();
        let real_variables = if complex {
            std::iter::once(0)
                .chain(
                    self.columns
                        .iter()
                        .enumerate()
                        .filter_map(|(index, column)| {
                            matches!(column.data, ColumnData::Real(_)).then_some(index + 1)
                        }),
                )
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let labels = text_metadata.then(|| variables().collect::<Vec<_>>());
        let mut options = Vec::new();
        rspice_core::io::ltspice_raw::write_raw_table_layout_metadata(
            &mut options,
            &real_variables,
            &units,
            labels
                .as_ref()
                .map(|variables| (self.plot_name.as_str(), variables.as_slice())),
        )
        .map_err(io_err)?;
        let escaped: Vec<_> = variables()
            .map(|(name, var_type)| (raw_token(name), raw_token(var_type)))
            .collect();
        let declared: Vec<(&str, &str)> = escaped
            .iter()
            .map(|(name, var_type)| (name.as_ref(), var_type.as_ref()))
            .collect();
        let layout = raw_export::RawPlotLayout {
            title: &plot_name,
            date: "Generated by RSpice",
            plot_name: &plot_name,
            options: &options,
            complex,
            logarithmic: self.logarithmic,
            variables: &declared,
            points,
        };
        let format = if binary {
            raw_export::RawFormat::Binary
        } else {
            raw_export::RawFormat::Ascii
        };
        raw_export::write_raw_plot_with_steps(
            writer,
            &layout,
            format,
            stepped,
            raw_export::write_raw_exponent,
            value,
        )
        .map_err(io_err)
    }

    fn write_delimited<W: Write + ?Sized>(
        &self,
        writer: &mut W,
        path: &Path,
        delimiter: char,
    ) -> Result<(), CliError> {
        let record = self.write_delimited_header(writer, path, delimiter)?;
        self.write_delimited_rows(writer, path, delimiter)?;
        Self::write_delimited_record(writer, path, delimiter, record)
    }

    /// A projected run can yield a table per chunk. Keep a single header and
    /// layout record around the rows even when projection fails mid-stream.
    pub(super) fn write_delimited_chunks(
        writer: &mut dyn Write,
        path: &Path,
        delimiter: char,
        mut chunks: impl Iterator<Item = Result<Self, CliError>>,
    ) -> Result<(), CliError> {
        let first = chunks.next().ok_or_else(|| CliError::ConversionError {
            message: "no stored samples to export".into(),
        })??;
        let record = first.write_delimited_header(writer, path, delimiter)?;
        first.write_delimited_rows(writer, path, delimiter)?;
        drop(first);
        for table in chunks {
            table?.write_delimited_rows(writer, path, delimiter)?;
        }
        Self::write_delimited_record(writer, path, delimiter, record)
    }

    fn write_delimited_rows<W: Write + ?Sized>(
        &self,
        writer: &mut W,
        path: &Path,
        delimiter: char,
    ) -> Result<(), CliError> {
        let io_err = |e: std::io::Error| CliError::output_error(path, e);
        for (row, scale_value) in self.scale.iter().enumerate() {
            write!(writer, "{:.17e}", scale_value).map_err(io_err)?;
            for column in &self.columns {
                let (re, im) = Self::value_at(&column.data, row);
                match column.data {
                    ColumnData::NullableReal(ref values) => {
                        write!(writer, "{delimiter}").map_err(io_err)?;
                        if let Some(value) = values[row] {
                            write!(writer, "{value:.17e}").map_err(io_err)?;
                        }
                    }
                    ColumnData::Real(_) => {
                        write!(writer, "{}{:.17e}", delimiter, re).map_err(io_err)?;
                    }
                    ColumnData::NullableComplex(ref values) if values[row].is_none() => {
                        write!(writer, "{delimiter}{delimiter}").map_err(io_err)?;
                    }
                    ColumnData::Complex { .. } | ColumnData::NullableComplex(_) => {
                        write!(writer, "{0}{1:.17e}{0}{2:.17e}", delimiter, re, im)
                            .map_err(io_err)?;
                    }
                }
            }
            writeln!(writer).map_err(io_err)?;
        }
        Ok(())
    }

    /// The header line of a delimited table, and the trailing layout record it needs, if any.
    fn write_delimited_header<W: Write + ?Sized>(
        &self,
        writer: &mut W,
        path: &Path,
        delimiter: char,
    ) -> Result<Option<Vec<String>>, CliError> {
        let io_err = |e: std::io::Error| CliError::output_error(path, e);
        let metadata = self.delimited_metadata();
        let headers = metadata
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>();
        let record = metadata
            .record(&headers)
            .map_err(|error| io_err(std::io::Error::new(std::io::ErrorKind::InvalidData, error)))?;
        // Legacy application readers interpret brackets as units and trim
        // labels. Declare literal names and noncanonical coordinate identities
        // explicitly so a conversion cannot change their meaning.
        let needs_metadata = headers.iter().any(|header| {
            header.contains(['[', ']'])
                || header.trim() != *header
                || header.starts_with('\u{feff}')
        }) || !matches!(self.scale_name.as_str(), "time" | "frequency")
            || self.scale_unit.is_some()
            || self.analysis != "converted"
            || self.plot_name != "Converted Data"
            || self.scale_type != super::waveform_io::scale_var_type(&self.scale_name)
            || self.columns.iter().any(|column| {
                column.unit.is_some()
                    || column.var_type != super::waveform_io::signal_var_type(&column.name)
            });
        let kinds = metadata.columns[1..]
            .iter()
            .map(|column| column.kind)
            .collect::<Vec<_>>();
        let record = if needs_metadata {
            Some(record)
        } else if kinds != infer_layout(&headers[1..]) {
            Some(
                std::iter::once(RECORD_MARKER.to_owned())
                    .chain(kinds.into_iter().map(|kind| kind.as_str().to_owned()))
                    .collect(),
            )
        } else {
            None
        };

        write!(writer, "{}", delimited_cell(&self.scale_name, delimiter)).map_err(io_err)?;
        for column in &self.columns {
            match column.data {
                ColumnData::NullableReal(_) | ColumnData::Real(_) => {
                    write!(
                        writer,
                        "{}{}",
                        delimiter,
                        delimited_cell(&column.name, delimiter)
                    )
                    .map_err(io_err)?;
                }
                ColumnData::Complex { .. } | ColumnData::NullableComplex(_) => {
                    write!(
                        writer,
                        "{}{}{}{}",
                        delimiter,
                        delimited_cell(&format!("Re({})", column.name), delimiter),
                        delimiter,
                        delimited_cell(&format!("Im({})", column.name), delimiter)
                    )
                    .map_err(io_err)?;
                }
            }
        }
        writeln!(writer).map_err(io_err)?;
        Ok(record)
    }

    fn write_delimited_record<W: Write + ?Sized>(
        writer: &mut W,
        path: &Path,
        delimiter: char,
        record: Option<Vec<String>>,
    ) -> Result<(), CliError> {
        let io_err = |e: std::io::Error| CliError::output_error(path, e);
        if let Some(record) = record {
            for (index, field) in record.iter().enumerate() {
                if index > 0 {
                    write!(writer, "{delimiter}").map_err(io_err)?;
                }
                write!(writer, "{}", delimited_cell(field, delimiter)).map_err(io_err)?;
            }
            writeln!(writer).map_err(io_err)?;
        }

        Ok(())
    }

    fn delimited_metadata(&self) -> TableMetadata {
        let mut columns = vec![ColumnMetadata {
            name: self.scale_name.clone(),
            kind: ColumnKind::Real,
            quantity: Some(self.scale_type.clone()),
            unit: self.scale_unit.clone(),
        }];
        for column in &self.columns {
            let mut add = |name, kind| {
                columns.push(ColumnMetadata {
                    name,
                    kind,
                    quantity: Some(column.var_type.clone()),
                    unit: column.unit.clone(),
                })
            };
            match column.data {
                ColumnData::Real(_) | ColumnData::NullableReal(_) => {
                    add(column.name.clone(), ColumnKind::Real)
                }
                ColumnData::Complex { .. } | ColumnData::NullableComplex(_) => {
                    add(format!("Re({})", column.name), ColumnKind::ComplexReal);
                    add(format!("Im({})", column.name), ColumnKind::ComplexImag);
                }
            }
        }
        TableMetadata {
            analysis: Some(self.analysis.clone()),
            title: Some(self.plot_name.clone()),
            columns,
        }
    }

    fn write_json<W: Write + ?Sized>(&self, writer: &mut W, path: &Path) -> Result<(), CliError> {
        let mut writer = writer;
        self.write_json_from(&mut writer, path, self.scale.len(), &mut |array, row| {
            Ok(self.held_sample(array, row))
        })
    }

    /// The table's JSON document, with each sample array's `rows` values read from
    /// `sample(array, row)` an array at a time, in document order, instead of from the table's own
    /// samples: the held table writes its samples through it, and a run whose rows stream from a
    /// results store writes them from the store, so the two documents are one writer's. An error
    /// from `sample` stops the document and is returned.
    pub(crate) fn write_json_from(
        &self,
        writer: &mut dyn Write,
        path: &Path,
        rows: usize,
        sample: &mut dyn FnMut(JsonArray, usize) -> Result<Option<f64>, CliError>,
    ) -> Result<(), CliError> {
        let document = self.json_document();
        let source = JsonSource {
            rows,
            sample: std::cell::RefCell::new(sample),
            failure: std::cell::RefCell::new(None),
        };
        let written = serde_json::to_writer_pretty(
            &mut *writer,
            &WrittenJson {
                node: &document,
                source: &source,
            },
        );
        if let Some(error) = source.failure.take() {
            return Err(error);
        }
        written.map_err(|e| CliError::output_json_error(path, e))?;
        writer
            .write_all(b"\n")
            .map_err(|e| CliError::output_error(path, e))?;
        Ok(())
    }

    /// The JSON document's members: the analysis, the plot name, the scale and every signal, each
    /// sample array left to its source.
    fn json_document(&self) -> JsonNode {
        let text = |value: &str| JsonNode::Held(serde_json::Value::String(value.to_owned()));
        let signals = self
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let mut members = vec![
                    ("name", text(&column.name)),
                    ("type", text(&column.var_type)),
                ];
                match column.data {
                    ColumnData::Real(_) | ColumnData::NullableReal(_) => {
                        members.push(("values", JsonNode::Samples(JsonArray::Values(index))));
                    }
                    ColumnData::Complex { .. } | ColumnData::NullableComplex(_) => {
                        members.push(("real", JsonNode::Samples(JsonArray::Real(index))));
                        members.push(("imag", JsonNode::Samples(JsonArray::Imag(index))));
                    }
                }
                if let Some(unit) = &column.unit {
                    members.push(("unit", text(unit)));
                }
                JsonNode::object(members)
            })
            .collect();
        let mut scale = vec![
            ("name", text(&self.scale_name)),
            ("type", text(&self.scale_type)),
            ("values", JsonNode::Samples(JsonArray::Scale)),
        ];
        if let Some(unit) = &self.scale_unit {
            scale.push(("unit", text(unit)));
        }
        JsonNode::object(vec![
            ("analysis", text(&self.analysis)),
            ("plot_name", text(&self.plot_name)),
            ("scale", JsonNode::object(scale)),
            ("signals", JsonNode::List(signals)),
        ])
    }

    /// The held sample of `array` at `row`, `None` where the column holds none.
    fn held_sample(&self, array: JsonArray, row: usize) -> Option<f64> {
        let data = |column: usize| &self.columns[column].data;
        match array {
            JsonArray::Scale => self.scale.get(row).copied(),
            JsonArray::Values(column) => match data(column) {
                ColumnData::Real(values) => values.get(row).copied(),
                ColumnData::NullableReal(values) => values.get(row).copied().flatten(),
                ColumnData::Complex { .. } | ColumnData::NullableComplex(_) => None,
            },
            JsonArray::Real(column) | JsonArray::Imag(column) => {
                let imaginary = matches!(array, JsonArray::Imag(_));
                match data(column) {
                    ColumnData::Complex { real, imag } => {
                        if imaginary { imag } else { real }.get(row).copied()
                    }
                    ColumnData::NullableComplex(values) => values
                        .get(row)
                        .copied()
                        .flatten()
                        .map(|value| if imaginary { value.im } else { value.re }),
                    ColumnData::Real(_) | ColumnData::NullableReal(_) => None,
                }
            }
        }
    }
}

/// One sample array of a table's JSON document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JsonArray {
    /// The scale's values.
    Scale,
    /// The values of the real column at this index among the table's.
    Values(usize),
    /// The real parts of the complex column at this index.
    Real(usize),
    /// The imaginary parts of the complex column at this index.
    Imag(usize),
}

/// A JSON document whose sample arrays are written from a source as it is written.
enum JsonNode {
    Held(serde_json::Value),
    /// Members in the order serde_json's own map keeps them, so the document is the one a
    /// `serde_json::Value` of it would write.
    Object(Vec<(String, JsonNode)>),
    List(Vec<JsonNode>),
    Samples(JsonArray),
}

impl JsonNode {
    fn object(mut members: Vec<(&'static str, JsonNode)>) -> Self {
        let order: serde_json::Map<String, serde_json::Value> = members
            .iter()
            .map(|(key, _)| ((*key).to_owned(), serde_json::Value::Null))
            .collect();
        Self::Object(
            order
                .keys()
                .filter_map(|key| {
                    let at = members.iter().position(|(member, _)| member == key)?;
                    let (key, node) = members.swap_remove(at);
                    Some((key.to_owned(), node))
                })
                .collect(),
        )
    }
}

/// The sample of a JSON document's array at a row.
type JsonSample<'s> = dyn FnMut(JsonArray, usize) -> Result<Option<f64>, CliError> + 's;

/// Where a document's sample arrays come from, and the error that stopped one.
struct JsonSource<'s> {
    rows: usize,
    sample: std::cell::RefCell<&'s mut JsonSample<'s>>,
    failure: std::cell::RefCell<Option<CliError>>,
}

struct WrittenJson<'n, 's> {
    node: &'n JsonNode,
    source: &'n JsonSource<'s>,
}

impl serde::Serialize for WrittenJson<'_, '_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error, SerializeMap, SerializeSeq};
        let source = self.source;
        match self.node {
            JsonNode::Held(value) => value.serialize(serializer),
            JsonNode::Object(members) => {
                let mut map = serializer.serialize_map(Some(members.len()))?;
                for (key, node) in members {
                    map.serialize_entry(key, &WrittenJson { node, source })?;
                }
                map.end()
            }
            JsonNode::List(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for node in items {
                    seq.serialize_element(&WrittenJson { node, source })?;
                }
                seq.end()
            }
            JsonNode::Samples(array) => {
                let mut seq = serializer.serialize_seq(Some(source.rows))?;
                let mut sample = source.sample.borrow_mut();
                for row in 0..source.rows {
                    match sample(*array, row) {
                        Ok(value) => seq.serialize_element(&value)?,
                        Err(error) => {
                            *source.failure.borrow_mut() = Some(error);
                            return Err(S::Error::custom("a sample could not be read"));
                        }
                    }
                }
                seq.end()
            }
        }
    }
}

/// A table whose samples are not all numbers on the coordinate is not
/// published.
pub(crate) fn invalid_samples(path: &Path) -> CliError {
    CliError::output_error(
        path,
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "table columns must match the coordinate length; no present value may be NaN, and \
             the coordinate and complex values must be finite",
        ),
    )
}

fn needs_raw_escape(value: &str) -> bool {
    value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '%')
}

/// RAW declarations have no quoting convention. Escape unsafe UTF-8 bytes and
/// the escape introducer so distinct labels stay distinct even in readers that
/// ignore the exact text metadata. A lone '%' represents the empty label.
fn raw_token(value: &str) -> std::borrow::Cow<'_, str> {
    if !needs_raw_escape(value) {
        return std::borrow::Cow::Borrowed(value);
    }
    use std::fmt::Write as _;
    let mut token = String::new();
    for ch in value.chars() {
        if ch.is_whitespace() || ch.is_control() || ch == '%' {
            for byte in ch.encode_utf8(&mut [0; 4]).bytes() {
                write!(token, "%{byte:02X}").expect("writing to String cannot fail");
            }
        } else {
            token.push(ch);
        }
    }
    if token.is_empty() {
        token.push('%');
    }
    std::borrow::Cow::Owned(token)
}

pub(crate) fn delimited_cell(value: &str, delimiter: char) -> String {
    // An empty single-column header must remain a record. Quote authored
    // leading U+FEFF too so it cannot become a file-level signature.
    if value.is_empty()
        || value.starts_with('\u{feff}')
        || value.contains(delimiter)
        || value.contains('"')
        || value.contains('\n')
        || value.contains('\r')
        || value.trim() != value
    {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_row_table() -> ExportTable {
        ExportTable {
            scale_unit: None,
            analysis: "tran".to_string(),
            plot_name: "Transient Analysis".to_string(),
            scale_name: "time".to_string(),
            scale_type: "time".to_string(),
            logarithmic: false,
            scale: vec![0.0],
            columns: vec![ExportColumn {
                unit: None,
                name: "V(out)".to_string(),
                var_type: "voltage".to_string(),
                data: ColumnData::Real(vec![1.25]),
            }],
        }
    }

    #[test]
    fn a_table_taking_samples_moves_each_column_instead_of_copying_it() {
        let values = vec![1.0, 2.0, 3.0];
        let samples = values.as_ptr();
        let mut signals = [ScalarSignal {
            display_name: "V(out)".to_string(),
            raw_name: "out".to_string(),
            kind: crate::commands::run_signals::SignalKind::Voltage,
            values,
            units: None,
            told_apart_by_case: false,
        }];
        let table = scalar_table_taking_samples(
            "transient",
            "Transient Analysis",
            "time",
            "time",
            vec![0.0, 1.0, 2.0],
            &mut signals,
        );
        let ColumnData::Real(column) = &table.columns[0].data else {
            panic!("a scalar signal makes a real column");
        };
        assert_eq!(column.as_ptr(), samples);
        assert_eq!(column.as_slice(), [1.0, 2.0, 3.0]);
        assert_eq!(table.columns[0].name, "V(out)");
        assert!(signals[0].values.is_empty());
    }

    #[test]
    fn csv_publication_replaces_only_with_the_complete_format() {
        for preexisting in [false, true] {
            let directory = std::env::temp_dir().join(format!(
                "rspice-export-table-csv-{}-{preexisting}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&directory);
            std::fs::create_dir(&directory).expect("create CSV export test directory");
            let destination = directory.join("result.csv");
            if preexisting {
                std::fs::write(&destination, b"old complete artifact")
                    .expect("seed CSV destination");
            }

            one_row_table()
                .write(&destination, OutputFormat::Csv)
                .expect("publish CSV table");

            let expected = format!("time,V(out)\n{:.17e},{:.17e}\n", 0.0_f64, 1.25_f64);
            let actual = std::fs::read_to_string(&destination).expect("read published CSV");
            assert!(actual.starts_with(&expected));
            let records = csv::ReaderBuilder::new()
                .has_headers(false)
                .from_reader(actual.as_bytes())
                .records()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(records.len(), 3);
            let layout = rspice_formats::delimited::metadata::parse_table_record(
                &records[0].iter().collect::<Vec<_>>(),
                &records[2].iter().collect::<Vec<_>>(),
            )
            .unwrap()
            .unwrap();
            let metadata = layout.metadata.unwrap();
            assert_eq!(metadata.analysis.as_deref(), Some("tran"));
            assert_eq!(metadata.title.as_deref(), Some("Transient Analysis"));
            assert_eq!(metadata.columns[1].quantity.as_deref(), Some("voltage"));
            assert!(metadata.columns.iter().all(|column| column.unit.is_none()));
            assert!(
                rspice_output::stale_artifacts(&destination)
                    .expect("inspect CSV staging artifacts")
                    .is_empty()
            );
            std::fs::remove_dir_all(directory).expect("remove CSV export test directory");
        }
    }

    #[test]
    fn invalid_hdf5_table_rejection_does_not_touch_existing_destination() {
        let directory = std::env::temp_dir().join(format!(
            "rspice-export-table-hdf5-rejection-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create export table test directory");
        let destination = directory.join("result.h5");
        std::fs::write(&destination, b"old complete artifact")
            .expect("seed export table destination");
        let table = ExportTable {
            scale_unit: None,
            analysis: "test".to_string(),
            plot_name: "test".to_string(),
            scale_name: "time".to_string(),
            scale_type: "time".to_string(),
            logarithmic: false,
            scale: vec![f64::NAN],
            columns: Vec::new(),
        };

        let error = table
            .write(&destination, OutputFormat::Hdf5)
            .expect_err("non-finite HDF5 data must be rejected");
        assert!(error.to_string().contains("finite"), "{error}");
        assert_eq!(
            std::fs::read(&destination).expect("read preserved destination"),
            b"old complete artifact"
        );

        let _ = std::fs::remove_dir_all(directory);
    }
}
