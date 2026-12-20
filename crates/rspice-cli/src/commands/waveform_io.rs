//! Read simulation results back into an [`ExportTable`] from any format the
//! CLI can write: SPICE rawfile (binary or ASCII), CSV, TSV, JSON, HDF5, and
//! VCD.
//!
//! Used by `convert` and `compare` so every command understands every format.
//! A VCD is not a table on disk; [`crate::commands::vcd_io`] makes one out of
//! it, so a dump reads here like everything else.

#[cfg(test)]
use crate::cli::OutputFormat;
use crate::cli::{CliError, InputFormat};
use crate::commands::export_table::{ColumnData, ExportColumn, ExportTable};
use crate::hdf5::read_hdf5_sections_with_limits;
use rspice_formats::delimited::layout::{ColumnKind, infer_layout};
use rspice_formats::delimited::metadata::parse_table_record;
use std::path::Path;

mod delimited;
mod json;
pub(crate) use json::{Kind as JsonKind, admit_numbers as admit_json_numbers, kind as json_kind};
mod snapshot;
mod stepped;
pub(super) mod study;
pub(crate) use delimited::{parse_record as parse_delimited_record, records as delimited_records};
pub(super) use stepped::StepLog;
mod touchstone;
mod typed;
pub(crate) use snapshot::ResultSnapshot;
pub(super) use typed::append_stability_columns;
pub(super) use typed::result_document_table;

pub(crate) enum ImportedResult {
    Table(ExportTable),
    Fft(crate::commands::run::FftBundle),
}

impl ImportedResult {
    pub(super) fn into_table(self, path: &Path) -> Result<ExportTable, CliError> {
        match self {
            Self::Table(table) => Ok(table),
            Self::Fft(_) => Err(conversion_error(
                path,
                "typed transient FFT artifacts cannot be flattened to a waveform table; use convert to retain the complete FFT document",
            )),
        }
    }
}

impl From<ExportTable> for ImportedResult {
    fn from(table: ExportTable) -> Self {
        Self::Table(table)
    }
}

/// Guess a format from the file extension; rawfile when unknown.
pub(crate) fn detect_format(path: &Path) -> InputFormat {
    if crate::commands::touchstone_name::is_touchstone(path) {
        return InputFormat::Touchstone;
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("csv") => InputFormat::Csv,
        Some("tsv") => InputFormat::Tsv,
        Some("json") => InputFormat::Json,
        Some("h5") | Some("hdf5") => InputFormat::Hdf5,
        Some("vcd") => InputFormat::Vcd,
        Some("rsr") => InputFormat::Rsr,
        _ => InputFormat::Raw,
    }
}

/// Formats whose readers can select one named or indexed result section.
pub(crate) fn supports_sections(format: InputFormat) -> bool {
    matches!(
        format,
        InputFormat::Raw | InputFormat::RawAscii | InputFormat::Hdf5 | InputFormat::Touchstone
    )
}

/// Load a result file into a table.
#[cfg(test)]
pub(crate) fn load_table(
    path: &Path,
    format: impl Into<InputFormat>,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ExportTable, CliError> {
    load_table_selected(path, format, resource_limits, None)
}

/// Select one fully validated container section by exact name or one-based index.
pub(crate) fn load_table_selected(
    path: &Path,
    format: impl Into<InputFormat>,
    resource_limits: rspice_core::ResourceLimits,
    section: Option<&str>,
) -> Result<ExportTable, CliError> {
    load_result_selected(path, format, resource_limits, section)?.into_table(path)
}

pub(super) fn validate_section_selector(
    path: &Path,
    format: InputFormat,
    section: Option<&str>,
) -> Result<(), CliError> {
    if section.is_some() && !supports_sections(format) {
        return Err(CliError::InvalidArgument {
            message: format!(
                "--section is not supported for {format:?} input '{}'",
                path.display()
            ),
            suggestion: Some(
                "omit --section for files without RAW, HDF5 or Touchstone sections".into(),
            ),
        });
    }
    Ok(())
}

pub(crate) fn load_result_selected(
    path: &Path,
    format: impl Into<InputFormat>,
    resource_limits: rspice_core::ResourceLimits,
    section: Option<&str>,
) -> Result<ImportedResult, CliError> {
    load_result(path, format.into(), resource_limits, section, false)
}

/// [`load_result_selected`], with each run of an LTspice stepped rawfile a
/// section of its own: what a conversion reads, so a stepped file is never
/// written as one table whose time runs backwards at every run.
pub(crate) fn load_runs_selected(
    path: &Path,
    format: impl Into<InputFormat>,
    resource_limits: rspice_core::ResourceLimits,
    section: Option<&str>,
) -> Result<ImportedResult, CliError> {
    load_result(path, format.into(), resource_limits, section, true)
}

fn load_result(
    path: &Path,
    format: InputFormat,
    resource_limits: rspice_core::ResourceLimits,
    section: Option<&str>,
    runs: bool,
) -> Result<ImportedResult, CliError> {
    if runs && format == InputFormat::Json {
        let text = read_utf8_input_limited(path, resource_limits.max_external_data_bytes)?;
        let kind = json_kind(path, &text)?;
        if kind == JsonKind::Study {
            return study::export(path, &text, section, resource_limits).map(Into::into);
        }
        validate_section_selector(path, format, section)?;
        let result = parse_json_kind(path, &text, kind, resource_limits)?;
        return validate_result(path, result, resource_limits);
    }
    validate_section_selector(path, format, section)?;
    let result = match format {
        InputFormat::Raw | InputFormat::RawAscii => {
            load_rawfile(path, resource_limits, section, runs)
        }
        InputFormat::Csv => load_delimited(path, ',', resource_limits),
        InputFormat::Tsv => load_delimited(path, '\t', resource_limits),
        InputFormat::Json => load_json(path, resource_limits),
        InputFormat::Hdf5 => load_hdf5(path, resource_limits, section),
        InputFormat::Vcd => {
            crate::commands::vcd_io::load_vcd_table(path, resource_limits).map(Into::into)
        }
        InputFormat::Touchstone => touchstone::load(path, resource_limits, section).map(Into::into),
        InputFormat::Rsr => {
            crate::commands::store_input::load_table(path, resource_limits).map(Into::into)
        }
    }?;
    validate_result(path, result, resource_limits)
}

pub(super) fn validate_result(
    path: &Path,
    result: ImportedResult,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedResult, CliError> {
    match result {
        ImportedResult::Table(table) => {
            validate_table_shape(path, table, resource_limits).map(Into::into)
        }
        fft => Ok(fft),
    }
}

pub(crate) fn conversion_error(path: &Path, message: impl std::fmt::Display) -> CliError {
    CliError::ConversionError {
        message: format!("{}: {}", path.display(), message),
    }
}

fn resource_limit_error(
    path: &Path,
    resource: rspice_core::ResourceKind,
    requested: usize,
    limit: usize,
) -> CliError {
    CliError::ResourceLimit {
        path: path.to_path_buf(),
        source: rspice_core::ResourceLimitError {
            resource,
            requested,
            limit,
        },
    }
}

pub(crate) fn enforce_resource_limit(
    path: &Path,
    resource: rspice_core::ResourceKind,
    requested: usize,
    limit: usize,
) -> Result<(), CliError> {
    if requested <= limit {
        Ok(())
    } else {
        Err(resource_limit_error(path, resource, requested, limit))
    }
}

pub(crate) fn read_utf8_input_limited(path: &Path, limit: usize) -> Result<String, CliError> {
    String::from_utf8(read_input_bytes_limited(path, limit)?).map_err(|error| {
        CliError::InputReadError {
            path: path.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, error.utf8_error()),
        }
    })
}

pub(crate) fn read_input_bytes_limited(path: &Path, limit: usize) -> Result<Vec<u8>, CliError> {
    crate::input_file::read(path, limit).map_err(|error| error.into_cli_error(path))
}

/// The fewest coordinate samples a result may have and still be a result.
///
/// **One.** A `.OP` is a single point by construction, and the command line
/// writes it in every table format and reads every one of them back; so a rule
/// that wanted two would have to make an exception for the one analysis whose
/// result is always one sample, and an export the product refuses to reopen is
/// worse than a small file. A caller who wants two points asks for two points.
///
/// Zero is not a result. An empty coordinate has no row to write, no shape for
/// a column to match, and nothing for `--start`/`--stop` to clip, so it is
/// refused where it is read rather than after a later step fails for a reason
/// that is not the real one.
///
/// The GUI's result *importer* agrees: its own `MIN_RESULT_ROWS` is one, and
/// its doc comment names this constant as the thing it agrees with. One rule,
/// stated on both sides of the boundary a file crosses.
pub(crate) const MIN_RESULT_SAMPLES: usize = 1;

pub(super) fn enforce_table_value_limits(
    path: &Path,
    requested: usize,
    limits: rspice_core::ResourceLimits,
) -> Result<(), CliError> {
    enforce_resource_limit(
        path,
        rspice_core::ResourceKind::ExternalDataValues,
        requested,
        limits.max_external_data_values,
    )?;
    enforce_resource_limit(
        path,
        rspice_core::ResourceKind::ResultValues,
        requested,
        limits.max_result_values,
    )
}

fn validate_table_shape(
    path: &Path,
    mut table: ExportTable,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ExportTable, CliError> {
    if table.scale.len() < MIN_RESULT_SAMPLES {
        return Err(conversion_error(
            path,
            format!(
                "the '{}' coordinate carries no samples, so the file holds no result to convert",
                table.scale_name
            ),
        ));
    }
    let mut retained_values = table.scale.len();
    for column in &table.columns {
        retained_values = retained_values.saturating_add(match &column.data {
            ColumnData::NullableReal(values) => values.len(),
            ColumnData::NullableComplex(values) => values.len().saturating_mul(2),
            ColumnData::Real(values) => values.len(),
            ColumnData::Complex { real, imag } => real.len().saturating_add(imag.len()),
        });
    }
    enforce_table_value_limits(path, retained_values, resource_limits)?;
    table
        .restore_nullable_columns()
        .map_err(|e| conversion_error(path, e))?;
    validate_values(path, &table.scale_name, "scale", &table.scale)?;
    let expected = table.scale.len();
    for column in &table.columns {
        match &column.data {
            ColumnData::NullableReal(values) => {
                validate_series_len(path, &column.name, "values", values.len(), expected)?;
                if values.iter().flatten().any(|v| !v.is_finite()) {
                    return Err(conversion_error(
                        path,
                        "nullable series contains a nonfinite value",
                    ));
                }
            }
            ColumnData::NullableComplex(values) => {
                validate_series_len(path, &column.name, "samples", values.len(), expected)?;
                if values
                    .iter()
                    .flatten()
                    .any(|value| !value.re.is_finite() || !value.im.is_finite())
                {
                    return Err(conversion_error(
                        path,
                        "nullable complex series contains a nonfinite value",
                    ));
                }
            }
            ColumnData::Real(values) => {
                validate_series_len(path, &column.name, "values", values.len(), expected)?;
                validate_values(path, &column.name, "values", values)?;
            }
            ColumnData::Complex { real, imag } => {
                validate_series_len(path, &column.name, "real", real.len(), expected)?;
                validate_series_len(path, &column.name, "imag", imag.len(), expected)?;
                validate_values(path, &column.name, "real", real)?;
                validate_values(path, &column.name, "imag", imag)?;
            }
        }
    }
    Ok(table)
}

fn validate_series_len(
    path: &Path,
    signal: &str,
    part: &str,
    actual: usize,
    expected: usize,
) -> Result<(), CliError> {
    if actual != expected {
        return Err(conversion_error(
            path,
            format!(
                "signal '{}' {} has {} points; expected {} to match the scale",
                signal, part, actual, expected
            ),
        ));
    }
    Ok(())
}

fn validate_values(path: &Path, signal: &str, part: &str, values: &[f64]) -> Result<(), CliError> {
    if let Some((index, value)) = values
        .iter()
        .enumerate()
        .find(|(_, value)| !value.is_finite())
    {
        return Err(conversion_error(
            path,
            format!(
                "non-finite value {} in '{}' {} at point {}",
                value, signal, part, index
            ),
        ));
    }
    Ok(())
}

/// Comparison can consume an entire container. Other readers require one
/// projection, with the historical spectrum default for noise conversion.
#[derive(Clone, Copy)]
enum SectionRequest<'a> {
    Single(Option<&'a str>),
    Compare(Option<&'a str>),
}

pub(crate) struct ImportedSections {
    pub(super) included: Vec<(String, ImportedResult)>,
    pub(super) excluded: Vec<String>,
    pub(super) steps: Option<StepLog>,
}

impl ImportedSections {
    pub(super) fn single(result: ImportedResult) -> Self {
        Self {
            included: vec![(String::new(), result)],
            excluded: Vec::new(),
            steps: None,
        }
    }

    fn into_one(self) -> ImportedResult {
        self.included
            .into_iter()
            .next()
            .expect("selected one result")
            .1
    }

    fn read<T>(
        path: &Path,
        names: Vec<String>,
        sections: impl IntoIterator<Item = T>,
        request: SectionRequest<'_>,
        mut read: impl FnMut(usize, T) -> Result<ImportedResult, CliError>,
    ) -> Result<Self, CliError> {
        let labels: Vec<_> = names.iter().map(String::as_str).collect();
        let selected = match request {
            SectionRequest::Compare(None) if !names.is_empty() => None,
            SectionRequest::Single(None) if spectrum_with_its_totals(&labels).is_some() => Some(0),
            SectionRequest::Single(section) | SectionRequest::Compare(section) => {
                Some(select_section(path, &labels, section)?)
            }
        };
        let mut included = Vec::new();
        let mut excluded = Vec::new();
        for (index, (name, data)) in names.into_iter().zip(sections).enumerate() {
            if selected.is_none_or(|chosen| chosen == index) {
                included.push((name, read(index, data)?));
            } else {
                excluded.push(name);
            }
        }
        Ok(Self {
            included,
            excluded,
            steps: None,
        })
    }
}

/// The default is safe only when the container carries one result. Names are
/// exact; a one-based index can disambiguate repeated names in a RAW file.
pub(super) fn select_section(
    path: &Path,
    names: &[&str],
    selector: Option<&str>,
) -> Result<usize, CliError> {
    if selector.is_none() && names.len() == 1 {
        return Ok(0);
    }
    if let Some(selector) = selector {
        if let Ok(index) = selector.parse::<usize>() {
            if index > 0 && index <= names.len() {
                return Ok(index - 1);
            }
        } else {
            let mut matches = names
                .iter()
                .enumerate()
                .filter(|(_, name)| **name == selector);
            if let Some((index, _)) = matches.next()
                && matches.next().is_none()
            {
                return Ok(index);
            }
        }
    }
    let available = names
        .iter()
        .enumerate()
        .take(100)
        .map(|(index, name)| format!("{}: {name}", index + 1))
        .collect::<Vec<_>>()
        .join(", ");
    Err(conversion_error(
        path,
        format!(
            "{}; use --section with an exact name or one-based index. Available sections: [{available}]",
            selector.map_or_else(
                || format!("file contains {} result sections", names.len()),
                |value| format!("section '{value}' is missing or ambiguous")
            )
        ),
    ))
}

/// The spectrum of an ngspice noise rawfile: the spectral-density plot
/// followed by its one-point "Integrated Noise" totals. The totals summarize
/// that spectrum, so a reader that is not told which section to take reads
/// the spectrum; `--section` still selects either plot.
fn spectrum_with_its_totals(names: &[&str]) -> Option<usize> {
    match names {
        [spectrum, totals]
            if spectrum.eq_ignore_ascii_case("Noise Spectral Density Curves")
                && totals.eq_ignore_ascii_case("Integrated Noise") =>
        {
            Some(0)
        }
        _ => None,
    }
}

fn load_rawfile(
    path: &Path,
    resource_limits: rspice_core::ResourceLimits,
    section: Option<&str>,
    runs: bool,
) -> Result<ImportedResult, CliError> {
    let file = read_rawfile(path, resource_limits)?;
    let file = if runs {
        let steps = StepLog::read(path, &file, resource_limits)?;
        stepped_runs_as_sections(file, steps.as_ref())
    } else {
        file
    };
    raw_result(path, file, section, resource_limits)
}

fn read_rawfile(
    path: &Path,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<rspice_core::io::ltspice_raw::RawFile, CliError> {
    let bytes = read_input_bytes_limited(path, resource_limits.max_external_data_bytes)?;
    rspice_core::io::ltspice_raw::parse_raw_plots_bytes_with_limits(&bytes, resource_limits)
        .map_err(|error| raw_read_error(path, error))
}

/// Keep the original run boundaries when a complete plot is being
/// re-encoded for another RAW reader, including a different wire format.
pub(super) fn raw_for_export(
    path: &Path,
    limits: rspice_core::ResourceLimits,
) -> Result<(ImportedResult, Option<StepLog>), CliError> {
    let file = read_rawfile(path, limits)?;
    let steps = StepLog::read(path, &file, limits)?;
    let result = raw_result(path, file, None, limits)?;
    Ok((validate_result(path, result, limits)?, steps))
}

/// Every run of an LTspice `stepped` plot as a section of its own, as the app
/// imports it: one plot holds every run of a `.step` sweep with the scale
/// restarting for each, and read as one table its time ran backwards at every
/// run. Each run is named for its plot and number, and for the values the
/// log beside the rawfile gives it when that log names every run.
pub(super) fn stepped_runs_as_sections(
    mut file: rspice_core::io::ltspice_raw::RawFile,
    steps: Option<&StepLog>,
) -> rspice_core::io::ltspice_raw::RawFile {
    let Some(steps) = steps else {
        return file;
    };
    let mut plots = Vec::with_capacity(file.plots.len());
    for plot in std::mem::take(&mut file.plots) {
        if !plot.is_stepped() || plot.has_ordinal_axis().unwrap_or(true) {
            plots.push(plot);
            continue;
        }
        let runs = plot.into_stepped_runs();
        let count = runs.len();
        for (index, mut run) in runs.into_iter().enumerate() {
            let values = steps
                .labels
                .get(index)
                .map_or_else(String::new, |values| format!(", {values}"));
            run.header.plotname = format!(
                "{} (run {} of {count}{values})",
                run.header.plotname.trim(),
                index + 1
            );
            plots.push(run);
        }
    }
    file.plots = plots;
    file
}

/// Preserve parser admission and I/O errors for every RAW read path.
pub(crate) fn raw_read_error(path: &Path, error: rspice_core::io::RawParseError) -> CliError {
    match error {
        rspice_core::io::RawParseError::ResourceLimit(source) => CliError::ResourceLimit {
            path: path.to_owned(),
            source,
        },
        rspice_core::io::RawParseError::Io(source) => CliError::InputReadError {
            path: path.to_owned(),
            source,
        },
        error => conversion_error(path, error),
    }
}

/// All table coordinates are real. Validate every plot before selection so
/// discarded imaginary axis values cannot disappear during conversion or bless.
/// Legacy scalar plots have an implicit ordinal axis: their first variable is
/// a signal, whose imaginary values remain part of the result.
pub(crate) fn validate_raw_coordinates(
    path: &Path,
    file: &rspice_core::io::ltspice_raw::RawFile,
) -> Result<(), CliError> {
    for plot in &file.plots {
        plot.validate_real_coordinate()
            .map_err(|error| raw_read_error(path, error))?;
    }
    Ok(())
}

pub(super) fn raw_result(
    path: &Path,
    file: rspice_core::io::ltspice_raw::RawFile,
    section: Option<&str>,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedResult, CliError> {
    raw_sections(path, file, SectionRequest::Single(section), resource_limits)
        .map(ImportedSections::into_one)
}

fn raw_sections(
    path: &Path,
    file: rspice_core::io::ltspice_raw::RawFile,
    request: SectionRequest<'_>,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedSections, CliError> {
    validate_raw_coordinates(path, &file)?;
    rspice_core::execution::decode_event_plots(&file)
        .map_err(|error| conversion_error(path, error))?;
    let mut fft_plots = decode_raw_fft_plots(path, &file, resource_limits)?;
    let names = file
        .plots
        .iter()
        .map(|plot| plot.header.plotname.clone())
        .collect();
    ImportedSections::read(path, names, file.plots, request, |index, data| {
        raw_plot(path, data, fft_plots.remove(&index))
    })
}

fn raw_plot(
    path: &Path,
    data: rspice_core::io::ltspice_raw::RawWaveformData,
    fft: Option<crate::commands::run::FftBundle>,
) -> Result<ImportedResult, CliError> {
    // The units an import of this plot shows: its table metadata's, or the SI unit each
    // declared quantity is.
    let units = rspice_formats::spice_raw::raw_plot_units(&data)
        .map_err(|error| conversion_error(path, error))?;
    if let Some(fft) = fft {
        return Ok(ImportedResult::Fft(fft));
    }

    let coordinate_first = rspice_core::io::ltspice_raw::raw_table_has_coordinate(&data.header)
        .map_err(|error| conversion_error(path, error))?;
    let ordinal_axis = data
        .has_ordinal_axis()
        .map_err(|error| raw_read_error(path, error))?;
    let mut waveforms = data.waveforms.into_iter().peekable();
    let Some(first) = waveforms.peek() else {
        return Err(conversion_error(path, "rawfile contains no variables"));
    };
    let (scale_name, scale_type, scale) = if ordinal_axis {
        (
            "point".to_string(),
            "index".to_string(),
            (0..first.y.len()).map(|index| index as f64).collect(),
        )
    } else {
        let first = waveforms.next().expect("first waveform was checked");
        (
            first.name,
            data.variables
                .first()
                .map(|v| v.var_type.clone())
                .unwrap_or_else(|| "time".to_string()),
            first.y,
        )
    };

    let columns = waveforms
        .zip(data.variables.iter().skip(usize::from(!ordinal_axis)))
        .map(|(waveform, variable)| ExportColumn {
            unit: units[variable.index].clone(),
            name: waveform.name,
            var_type: variable.var_type.clone(),
            data: match waveform.y_imag {
                Some(imag) => ColumnData::Complex {
                    real: waveform.y,
                    imag,
                },
                None => ColumnData::Real(waveform.y),
            },
        })
        .collect();
    // A source that declared its sweep logarithmic keeps saying so.
    let logarithmic = !ordinal_axis
        && data
            .header
            .flags
            .iter()
            .any(|flag| flag.eq_ignore_ascii_case("log"));

    Ok(ExportTable {
        scale_unit: if ordinal_axis { None } else { units[0].clone() },
        analysis: "converted".to_string(),
        plot_name: if data.header.plotname.is_empty() && !coordinate_first {
            "Converted Data".to_string()
        } else {
            data.header.plotname
        },
        scale_name,
        scale_type,
        logarithmic,
        scale,
        columns,
    }
    .into())
}

/// Validate every FFT plot before selecting a table or projecting event traces.
pub(crate) fn decode_raw_fft_plots(
    path: &Path,
    file: &rspice_core::io::ltspice_raw::RawFile,
    limits: rspice_core::ResourceLimits,
) -> Result<std::collections::BTreeMap<usize, crate::commands::run::FftBundle>, CliError> {
    // RAW admission already charged the wire samples and retained coordinate
    // copies. Add embedded FFT metadata to those same whole-file budgets.
    let (mut external, mut retained) =
        file.plots
            .iter()
            .fold((0usize, 0usize), |(external, retained), plot| {
                let (plot_external, plot_retained) = plot.numeric_value_counts();
                (
                    external.saturating_add(plot_external),
                    retained.saturating_add(plot_retained),
                )
            });
    let mut fft_plots = std::collections::BTreeMap::new();
    for (index, plot) in file.plots.iter().enumerate() {
        if plot.header.plotname == "Transient FFT"
            && !rspice_core::io::ltspice_raw::raw_table_has_coordinate(&plot.header)
                .map_err(|error| conversion_error(path, error))?
        {
            let mut remaining = limits;
            remaining.max_external_data_values =
                limits.max_external_data_values.saturating_sub(external);
            remaining.max_result_values = limits.max_result_values.saturating_sub(retained);
            let count =
                admit_json_numbers(path, &plot.header.command, remaining).map_err(|error| {
                    if let CliError::ResourceLimit { path, mut source } = error {
                        match source.resource {
                            rspice_core::ResourceKind::ExternalDataValues => {
                                source.requested = source.requested.saturating_add(external);
                                source.limit = limits.max_external_data_values;
                            }
                            rspice_core::ResourceKind::ResultValues => {
                                source.requested = source.requested.saturating_add(retained);
                                source.limit = limits.max_result_values;
                            }
                            _ => {}
                        }
                        CliError::ResourceLimit { path, source }
                    } else {
                        error
                    }
                })?;
            external = external.saturating_add(count);
            retained = retained.saturating_add(count);
            let decoded = crate::commands::run::decode_fft_raw_plot(plot)
                .and_then(crate::commands::run::FftBundle::from_raw)
                .map_err(|error| conversion_error(path, error))?;
            fft_plots.insert(index, decoded);
        }
    }
    Ok(fft_plots)
}

/// The transposed table an operating point publishes, read back as a table.
///
/// `run -f csv` writes a `.OP` as `signal,value` rows rather than as one wide
/// row, because a single point read down a column is what a reader of an
/// operating point wants. That shape is not a second CSV dialect being
/// invented here: it is the one this command line writes and, before this,
/// could not read — `convert op.csv --to csv` refused its own output with
/// "non-numeric value 'V(IN)' in column 'signal'".
///
/// It comes back as the same table the HDF5 artifact of that run comes back
/// as: one `point` sample at zero, one column per signal. So all six formats
/// an operating point is published in read back to one result.
///
/// `Ok(None)` means this is not that shape, and the ordinary numeric reader
/// takes over. The discriminator is both halves of the header *and* a
/// non-numeric first field: a genuine numeric table whose columns happen to be
/// called `signal` and `value` still reads as a table.
fn load_operating_point_report(
    path: &Path,
    content: &str,
    separator: char,
    header: &[String],
    resource_limits: rspice_core::ResourceLimits,
) -> Result<Option<ExportTable>, CliError> {
    if header.len() != 2
        || !header[0].trim().eq_ignore_ascii_case("signal")
        || !header[1].trim().eq_ignore_ascii_case("value")
    {
        return Ok(None);
    }

    let mut rows = delimited_records(content, separator).skip(1).peekable();
    let Some(&(line_number, first)) = rows.peek() else {
        return Ok(None);
    };
    let first = parse_delimited_record(first, separator)
        .map_err(|message| conversion_error(path, format!("row {line_number}: {message}")))?;
    if first
        .first()
        .is_some_and(|name| name.trim().parse::<f64>().is_ok())
    {
        return Ok(None);
    }

    let mut columns = Vec::new();
    for (line_number, line) in rows {
        let fields = parse_delimited_record(line, separator)
            .map_err(|message| conversion_error(path, format!("row {line_number}: {message}")))?;
        if fields.len() != 2 {
            return Err(conversion_error(
                path,
                format!(
                    "row {line_number} has {} columns; an operating point states one signal and \
                     one value per row",
                    fields.len()
                ),
            ));
        }
        let name = fields[0].as_str();
        if name.trim().is_empty() {
            return Err(conversion_error(
                path,
                format!("row {line_number} names no signal"),
            ));
        }
        let token = fields[1].trim();
        let value = token.parse::<f64>().map_err(|_| {
            conversion_error(
                path,
                format!("non-numeric value '{token}' for signal '{name}', row {line_number}"),
            )
        })?;
        if !value.is_finite() {
            return Err(conversion_error(
                path,
                format!("non-finite value '{token}' for signal '{name}', row {line_number}"),
            ));
        }
        if rspice_formats::numeric::decimal_underflowed(token, value) {
            return Err(conversion_error(
                path,
                format!(
                    "value '{token}' for signal '{name}', row {line_number} underflows to zero"
                ),
            ));
        }
        enforce_table_value_limits(path, columns.len().saturating_add(2), resource_limits)?;
        columns.push(ExportColumn {
            unit: None,
            name: name.to_string(),
            var_type: signal_var_type(name),
            data: ColumnData::Real(vec![value]),
        });
    }

    Ok(Some(ExportTable {
        scale_unit: None,
        analysis: "dc_op".to_string(),
        plot_name: "DC Operating Point".to_string(),
        scale_name: "point".to_string(),
        scale_type: "index".to_string(),
        logarithmic: false,
        scale: vec![0.0],
        columns,
    }))
}

fn load_delimited(
    path: &Path,
    separator: char,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedResult, CliError> {
    let content = read_utf8_input_limited(path, resource_limits.max_external_data_bytes)?;
    parse_delimited(path, &content, separator, resource_limits)
}

fn parse_delimited(
    path: &Path,
    content: &str,
    separator: char,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedResult, CliError> {
    let mut lines = delimited_records(content, separator).peekable();
    let header = parse_delimited_record(
        lines
            .next()
            .ok_or_else(|| conversion_error(path, "empty input file"))?
            .1,
        separator,
    )
    .map_err(|message| conversion_error(path, format!("header row: {message}")))?;
    if header.is_empty() {
        return Err(conversion_error(path, "missing header row"));
    }
    if crate::commands::run::FftBundle::has_delimited_header_prefix(&header) {
        // Header names alone do not declare a typed report. Ordinary numeric
        // tables may use these names, including the complete FFT header.
        let first = lines
            .peek()
            .map(|(line, record)| {
                parse_delimited_record(record, separator)
                    .map_err(|message| conversion_error(path, format!("row {line}: {message}")))
            })
            .transpose()?;
        let numeric_analysis = first
            .as_ref()
            .and_then(|fields| fields.get(1))
            .is_some_and(|field| field.trim().parse::<f64>().is_ok());
        if !numeric_analysis {
            return crate::commands::run::FftBundle::from_delimited(
                path,
                content,
                separator,
                resource_limits,
            )
            .map(ImportedResult::Fft);
        }
    }
    enforce_resource_limit(
        path,
        rspice_core::ResourceKind::ExternalDataValues,
        header.len(),
        resource_limits.max_external_data_values,
    )?;

    if let Some(table) =
        load_operating_point_report(path, content, separator, &header, resource_limits)?
    {
        return Ok(table.into());
    }

    let mut scale = Vec::new();
    let mut series: Vec<Vec<Option<f64>>> = vec![Vec::new(); header.len().saturating_sub(1)];
    let mut parsed_values = 0_usize;
    let mut layout = None;
    for (line_number, line) in lines {
        if layout.is_some() {
            return Err(conversion_error(
                path,
                "the table layout record must be unique and final",
            ));
        }
        let fields = parse_delimited_record(line, separator)
            .map_err(|message| conversion_error(path, format!("row {line_number}: {message}")))?;
        layout = parse_table_record(&header, &fields)
            .map_err(|message| conversion_error(path, format!("row {line_number}: {message}")))?;
        if layout.is_some() {
            continue;
        }
        let parse = |field: &str, column: &str| {
            let token = field.trim();
            let value = token.parse::<f64>().map_err(|_| {
                conversion_error(
                    path,
                    format!(
                        "non-numeric value '{}' in column '{}', row {}",
                        token, column, line_number
                    ),
                )
            })?;
            if !value.is_finite() {
                return Err(conversion_error(
                    path,
                    format!(
                        "non-finite value '{}' in column '{}', row {}",
                        token, column, line_number
                    ),
                ));
            }
            if rspice_formats::numeric::decimal_underflowed(token, value) {
                return Err(conversion_error(
                    path,
                    format!(
                        "value '{token}' in column '{column}', row {line_number} underflows to zero"
                    ),
                ));
            }
            Ok(value)
        };

        if fields.len() != header.len() {
            return Err(conversion_error(
                path,
                format!(
                    "row {} has {} columns; expected {} columns",
                    line_number,
                    fields.len(),
                    header.len()
                ),
            ));
        }

        parsed_values = parsed_values.saturating_add(fields.len());
        enforce_table_value_limits(path, parsed_values, resource_limits)?;

        scale.push(parse(&fields[0], &header[0])?);
        for (i, field) in fields.iter().skip(1).enumerate() {
            series[i].push(if field.trim().is_empty() {
                None
            } else {
                Some(parse(field, &header[i + 1])?)
            });
        }
    }

    let mut columns: Vec<ExportColumn> = Vec::with_capacity(series.len());
    let (kinds, metadata) = layout.map_or_else(
        || (infer_layout(&header[1..]), None),
        |layout| (layout.kinds, layout.metadata),
    );
    let mut iter = header.iter().enumerate().skip(1).zip(series).zip(kinds);
    while let Some((((index, name), values), kind)) = iter.next() {
        let column_metadata = metadata.as_ref().map(|metadata| &metadata.columns[index]);
        if kind == ColumnKind::ComplexReal {
            // Both inferred and explicit layouts validate adjacent pair names.
            let inner = complex_part_name(name, "Re(")
                .ok_or_else(|| conversion_error(path, "invalid complex real header"))?;
            let ((_, imag), _) = iter
                .next()
                .ok_or_else(|| conversion_error(path, "missing complex imaginary column"))?;
            columns.push(ExportColumn {
                unit: column_metadata.and_then(|column| column.unit.clone()),
                var_type: column_metadata
                    .and_then(|column| column.quantity.clone())
                    .unwrap_or_else(|| signal_var_type(&inner)),
                name: inner,
                data: ColumnData::optional_complex_parts(values, imag)
                    .map_err(|error| conversion_error(path, format!("signal '{name}': {error}")))?,
            });
            continue;
        }
        columns.push(ExportColumn {
            unit: column_metadata.and_then(|column| column.unit.clone()),
            name: name.clone(),
            var_type: column_metadata
                .and_then(|column| column.quantity.clone())
                .unwrap_or_else(|| signal_var_type(name)),
            data: ColumnData::optional_real(values),
        });
    }

    let scale_name = header[0].clone();
    Ok(ExportTable {
        scale_unit: metadata
            .as_ref()
            .and_then(|metadata| metadata.columns[0].unit.clone()),
        analysis: metadata
            .as_ref()
            .and_then(|metadata| metadata.analysis.clone())
            .unwrap_or_else(|| "converted".to_owned()),
        plot_name: metadata
            .as_ref()
            .and_then(|metadata| metadata.title.clone())
            .unwrap_or_else(|| "Converted Data".to_owned()),
        scale_type: metadata
            .as_ref()
            .and_then(|metadata| metadata.columns[0].quantity.clone())
            .unwrap_or_else(|| scale_var_type(&scale_name)),
        scale_name,
        logarithmic: false,
        scale,
        columns,
    }
    .into())
}

fn load_json(
    path: &Path,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedResult, CliError> {
    let content = read_utf8_input_limited(path, resource_limits.max_external_data_bytes)?;
    parse_json(path, &content, resource_limits)
}

fn parse_json(
    path: &Path,
    content: &str,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedResult, CliError> {
    // A declared typed schema owns the whole document. Legacy-shaped extra
    // fields must not bypass its version, payload or resource validation.
    parse_json_kind(path, content, json_kind(path, content)?, resource_limits)
}

fn parse_json_kind(
    path: &Path,
    content: &str,
    kind: JsonKind,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedResult, CliError> {
    if kind == JsonKind::Typed {
        let document = parse_typed_document(path, content, resource_limits)?;
        return result_document_table(path, &document, resource_limits).map(Into::into);
    }
    parse_untyped_json(path, content, kind, resource_limits)
}

/// Read the legacy table or FFT dialect after ruling out a typed result schema.
pub(super) fn parse_untyped_json(
    path: &Path,
    content: &str,
    kind: JsonKind,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<ImportedResult, CliError> {
    if kind == JsonKind::Study {
        return Err(conversion_error(
            path,
            "use results inspect or convert --section TASK_ID to read retained study evidence",
        ));
    }
    if kind == JsonKind::FftSubset {
        return Err(conversion_error(
            path,
            "partial FFT evidence cannot supply a complete transform; inspect the subset or use the original FFT artifact",
        ));
    }
    if kind == JsonKind::Fft {
        return crate::commands::run::FftBundle::from_json(path, content, resource_limits)
            .map(ImportedResult::Fft);
    }
    let value = json::parse(path, content, kind, resource_limits)?;
    let read_unit = |object: &serde_json::Value| -> Result<Option<String>, CliError> {
        match object.get("unit") {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(unit)) if !unit.trim().is_empty() => {
                Ok(Some(unit.trim().to_owned()))
            }
            _ => Err(conversion_error(
                path,
                "unit must be a nonempty string or null",
            )),
        }
    };
    let analysis = json::optional_text(path, value.get("analysis"), "analysis")?;

    let parsed_values = std::cell::Cell::new(0_usize);
    let to_f64_vec = |value: &serde_json::Value, what: &str| -> Result<Vec<f64>, CliError> {
        let values = value
            .as_array()
            .ok_or_else(|| conversion_error(path, format!("'{}' is not an array", what)))?;
        let requested = parsed_values.get().saturating_add(values.len());
        enforce_table_value_limits(path, requested, resource_limits)?;
        parsed_values.set(requested);
        values
            .iter()
            .map(|v| {
                v.as_f64().ok_or_else(|| {
                    conversion_error(path, format!("non-numeric entry in '{}'", what))
                })
            })
            .collect()
    };

    let to_optional_f64_vec =
        |value: &serde_json::Value, what: &str| -> Result<Vec<Option<f64>>, CliError> {
            let values = value
                .as_array()
                .ok_or_else(|| conversion_error(path, format!("'{what}' is not an array")))?;
            let requested = parsed_values.get().saturating_add(values.len());
            enforce_table_value_limits(path, requested, resource_limits)?;
            parsed_values.set(requested);
            values
                .iter()
                .map(|value| {
                    if value.is_null() {
                        Ok(None)
                    } else {
                        value
                            .as_f64()
                            .filter(|value| value.is_finite())
                            .map(Some)
                            .ok_or_else(|| {
                                conversion_error(
                                    path,
                                    format!("'{what}' samples must be finite numbers or null"),
                                )
                            })
                    }
                })
                .collect()
        };

    // Preferred schema: {"analysis", "scale": {"name", "values"}, "signals": [...]}
    if let Some(scale_obj) = value.get("scale") {
        if scale_obj.get("real").is_some() || scale_obj.get("imag").is_some() {
            return Err(conversion_error(
                path,
                "scale must use real 'values'; 'real' and 'imag' coordinate fields are not supported",
            ));
        }
        let scale_name = json::optional_text(path, scale_obj.get("name"), "scale.name")?
            .unwrap_or("scale")
            .to_string();
        let scale = to_f64_vec(
            scale_obj
                .get("values")
                .ok_or_else(|| conversion_error(path, "scale has no 'values'"))?,
            "scale.values",
        )?;

        let mut columns = Vec::new();
        for signal in value
            .get("signals")
            .and_then(|v| v.as_array())
            .ok_or_else(|| conversion_error(path, "missing 'signals' array"))?
        {
            let name = signal
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| conversion_error(path, "signal has no 'name'"))?
                .to_string();
            let data = if let Some(values) = signal.get("values") {
                if signal.get("real").is_some() || signal.get("imag").is_some() {
                    return Err(conversion_error(
                        path,
                        format!(
                            "signal '{name}' has conflicting numeric representations: use either 'values' or both 'real' and 'imag'"
                        ),
                    ));
                }
                let values = to_optional_f64_vec(values, &name)?;
                validate_series_len(path, &name, "values", values.len(), scale.len())?;
                ColumnData::optional_real(values)
            } else {
                let real = to_optional_f64_vec(
                    signal.get("real").ok_or_else(|| {
                        conversion_error(path, "signal has no 'values' or 'real'")
                    })?,
                    &format!("{name}.real"),
                )?;
                validate_series_len(path, &name, "real", real.len(), scale.len())?;
                let imag = to_optional_f64_vec(
                    signal
                        .get("imag")
                        .ok_or_else(|| conversion_error(path, "complex signal has no 'imag'"))?,
                    &format!("{name}.imag"),
                )?;
                validate_series_len(path, &name, "imag", imag.len(), scale.len())?;
                ColumnData::optional_complex_parts(real, imag)
                    .map_err(|error| conversion_error(path, format!("signal '{name}': {error}")))?
            };
            columns.push(ExportColumn {
                unit: read_unit(signal)?,
                var_type: json::optional_text(path, signal.get("type"), "signal.type")?
                    .map(str::to_owned)
                    .unwrap_or_else(|| signal_var_type(&name)),
                name,
                data,
            });
        }

        return Ok(ExportTable {
            scale_unit: read_unit(scale_obj)?,
            analysis: analysis.unwrap_or("converted").to_string(),
            plot_name: json::optional_text(path, value.get("plot_name"), "plot_name")?
                .unwrap_or("Converted Data")
                .to_owned(),
            scale_type: json::optional_text(path, scale_obj.get("type"), "scale.type")?
                .map(str::to_owned)
                .unwrap_or_else(|| scale_var_type(&scale_name)),
            scale_name,
            logarithmic: false,
            scale,
            columns,
        }
        .into());
    }

    Err(conversion_error(
        path,
        "unrecognized JSON schema: expected a typed result document, or 'scale' and 'signals'",
    ))
}

/// Decode all retained evidence under the caller's policy before projecting it.
pub(crate) fn parse_typed_document(
    path: &Path,
    content: &str,
    resource_limits: rspice_core::ResourceLimits,
) -> Result<rspice_core::execution::AnalysisResultDocument, CliError> {
    rspice_core::execution::AnalysisResultDocument::from_json_with_limits_and_abort(
        content,
        &resource_limits,
        &crate::abort::ProcessAbort,
        resource_limits.max_external_data_bytes as u64,
    )
    .map_err(|error| match error {
        rspice_core::execution::ResultDocumentError::ResourceLimit(source) => {
            CliError::ResourceLimit {
                path: path.to_owned(),
                source,
            }
        }
        rspice_core::execution::ResultDocumentError::Aborted => CliError::Interrupted,
        error => conversion_error(path, error),
    })
}

fn load_hdf5(
    path: &Path,
    resource_limits: rspice_core::ResourceLimits,
    section: Option<&str>,
) -> Result<ImportedResult, CliError> {
    let readback = read_hdf5_sections_with_limits(path, resource_limits)
        .map_err(|error| hdf5_read_error(path, error))?;

    hdf5_result(path, readback, section)
}

fn hdf5_read_error(path: &Path, error: crate::hdf5::Hdf5Error) -> CliError {
    match error {
        crate::hdf5::Hdf5Error::ResourceLimit(source) => CliError::ResourceLimit {
            path: path.to_owned(),
            source,
        },
        crate::hdf5::Hdf5Error::Backend(rustyhdf5::Error::Io(source)) => CliError::InputReadError {
            path: path.to_owned(),
            source,
        },
        error => conversion_error(path, error),
    }
}

fn hdf5_result(
    path: &Path,
    readback: crate::hdf5::Hdf5Readback,
    section: Option<&str>,
) -> Result<ImportedResult, CliError> {
    hdf5_sections(path, readback, SectionRequest::Single(section)).map(ImportedSections::into_one)
}

fn hdf5_sections(
    path: &Path,
    readback: crate::hdf5::Hdf5Readback,
    request: SectionRequest<'_>,
) -> Result<ImportedSections, CliError> {
    let crate::hdf5::Hdf5Readback { metadata, sections } = readback;
    let (names, entries): (Vec<_>, Vec<_>) = sections.into_iter().unzip();
    ImportedSections::read(path, names, entries, request, |_, mut data| {
        data.title.clone_from(&metadata.title);
        data.identity.clone_from(&metadata.identity);
        if let Some(fft) = data.fft.take() {
            return crate::commands::run::FftBundle::from_section(fft)
                .map(ImportedResult::Fft)
                .map_err(|error| conversion_error(path, error));
        }
        hdf5_table(path, data).map(Into::into)
    })
}

fn hdf5_table(path: &Path, data: crate::hdf5::Hdf5SimulationData) -> Result<ExportTable, CliError> {
    let from_section = |section: crate::hdf5::Hdf5WaveformSection, analysis: &str| ExportTable {
        scale_unit: section.coordinate_unit,
        analysis: analysis.to_string(),
        plot_name: if data.title.is_empty() {
            "Converted Data".to_string()
        } else {
            data.title.clone()
        },
        scale_type: match analysis {
            "transient" => "time".into(),
            "noise" => "frequency".into(),
            "dc_sweep" => "value".into(),
            _ => scale_var_type(&section.independent_name),
        },
        scale_name: section.independent_name,
        logarithmic: false,
        scale: section.independent_values,
        columns: decode_hdf5_columns(section.signals),
    };

    if let Some(table) = data.table {
        return Ok(ExportTable {
            scale_unit: table.waveform.coordinate_unit,
            analysis: table.analysis,
            plot_name: data.title,
            scale_name: table.waveform.independent_name,
            scale_type: table.coordinate_type,
            logarithmic: false,
            scale: table.waveform.independent_values,
            columns: decode_hdf5_columns(table.waveform.signals),
        });
    }
    if data.fft.is_some() {
        return Err(conversion_error(
            path,
            "typed transient FFT HDF5 artifacts cannot be flattened by generic waveform conversion without losing analysis identity, transform metadata, and FFTOUT metrics",
        ));
    }

    if let Some(section) = data.transient.clone() {
        return Ok(from_section(section, "transient"));
    }
    if let Some(section) = data.dc_sweep.clone() {
        return Ok(from_section(section, "dc_sweep"));
    }
    if let Some(section) = data.operating_point.clone() {
        return Ok(from_section(section, "dc_op"));
    }
    if let Some(section) = data.noise.clone() {
        return Ok(from_section(section, "noise"));
    }
    if let Some(distortion) = data.distortion.clone() {
        let mut columns = Vec::new();
        if let Some(ratio) = distortion.f2_over_f1 {
            columns.push(ExportColumn {
                unit: None,
                name: "f2_over_f1".to_string(),
                var_type: "ratio".to_string(),
                data: ColumnData::Real(vec![ratio; distortion.f1_frequency.len()]),
            });
        }
        for series in distortion.series {
            if series.label != "f1" {
                columns.push(ExportColumn {
                    unit: None,
                    name: format!("frequency({})", series.label),
                    var_type: "frequency".to_string(),
                    data: ColumnData::Real(series.physical_frequency),
                });
            }
            for signal in series.signals {
                columns.push(ExportColumn {
                    unit: None,
                    name: format!("peak({}:{})", series.label, signal.name),
                    var_type: signal.var_type.clone(),
                    data: ColumnData::Complex {
                        real: signal.real,
                        imag: signal.imag,
                    },
                });
                columns.push(ExportColumn {
                    unit: None,
                    name: format!("magnitude({}:{})", series.label, signal.name),
                    var_type: signal.var_type,
                    data: ColumnData::Real(signal.magnitude),
                });
                columns.push(ExportColumn {
                    unit: None,
                    name: format!("phase_deg({}:{})", series.label, signal.name),
                    var_type: "phase".to_string(),
                    data: ColumnData::Real(signal.phase_degrees),
                });
                if let Some(ratio) = signal.magnitude_ratio_to_f1 {
                    columns.push(ExportColumn {
                        unit: None,
                        name: format!("magnitude_ratio_to_f1({}:{})", series.label, signal.name),
                        var_type: "ratio".to_string(),
                        data: ColumnData::Real(ratio),
                    });
                }
            }
        }
        return Ok(ExportTable {
            scale_unit: None,
            analysis: "disto".to_string(),
            plot_name: if data.title.is_empty() {
                "Volterra Distortion Analysis".to_string()
            } else {
                data.title.clone()
            },
            scale_name: "frequency(f1)".to_string(),
            scale_type: "frequency".to_string(),
            logarithmic: false,
            scale: distortion.f1_frequency,
            columns,
        });
    }
    if let Some(ac) = data.ac.clone() {
        return Ok(ExportTable {
            scale_unit: ac.coordinate_unit,
            analysis: "ac".to_string(),
            plot_name: if data.title.is_empty() {
                "AC Analysis".to_string()
            } else {
                data.title.clone()
            },
            scale_name: ac.independent_name,
            scale_type: "frequency".to_string(),
            logarithmic: false,
            scale: ac.frequency,
            columns: ac
                .signals
                .into_iter()
                .map(|signal| ExportColumn {
                    unit: signal.unit,
                    var_type: signal_var_type(&signal.name),
                    name: signal.name,
                    data: ColumnData::Complex {
                        real: signal.real,
                        imag: signal.imag,
                    },
                })
                .collect(),
        });
    }

    Err(conversion_error(
        path,
        "HDF5 file did not contain a supported waveform section",
    ))
}

/// A general-coordinate complex conversion stores marked real/imaginary
/// columns in the ordinary waveform schema, without pretending time is hertz.
fn decode_hdf5_columns(signals: Vec<crate::hdf5::Hdf5Signal>) -> Vec<ExportColumn> {
    let mut columns = Vec::new();
    let mut signals = signals.into_iter().peekable();
    while let Some(signal) = signals.next() {
        if let Some(var_type) = signal.var_type.strip_prefix("complex_real:")
            && let Some(name) = complex_part_name(&signal.name, "Re(")
            && signals.peek().is_some_and(|imag| {
                imag.var_type == format!("complex_imag:{var_type}")
                    && imag.unit == signal.unit
                    && complex_part_name(&imag.name, "Im(").as_deref() == Some(&name)
            })
        {
            let imag = signals.next().expect("matching imaginary column");
            columns.push(ExportColumn {
                unit: signal.unit.clone(),
                name,
                var_type: var_type.to_string(),
                data: ColumnData::Complex {
                    real: signal.values,
                    imag: imag.values,
                },
            });
        } else {
            columns.push(ExportColumn {
                unit: signal.unit.clone(),
                var_type: hdf5_signal_var_type(&signal),
                name: signal.name,
                data: ColumnData::Real(signal.values),
            });
        }
    }
    columns
}

/// `Re(x)` / `Im(x)` helper: returns the inner name when `name` starts with
/// the given prefix and ends with `)`.
fn complex_part_name(name: &str, prefix: &str) -> Option<String> {
    let rest = name.strip_prefix(prefix)?;
    rest.strip_suffix(')').map(|inner| inner.to_string())
}

pub(super) fn signal_var_type(name: &str) -> String {
    let upper = name.trim_start().to_ascii_uppercase();
    if upper.starts_with("D(") {
        "digital".to_string()
    } else if upper.starts_with("I(") {
        "current".to_string()
    } else if upper.starts_with("V(") {
        "voltage".to_string()
    } else {
        "value".to_string()
    }
}

fn hdf5_signal_var_type(signal: &crate::hdf5::Hdf5Signal) -> String {
    let var_type = signal.var_type.trim();
    if var_type.is_empty() || var_type.eq_ignore_ascii_case("value") {
        signal_var_type(&signal.name)
    } else {
        var_type.to_string()
    }
}

pub(super) fn scale_var_type(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "frequency" | "freq" | "frequency_hz" | "hz" => "frequency",
        "time" | "time_s" | "t" => "time",
        "point" | "index" | "tuple_index" => "index",
        _ => "value",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempInput(std::path::PathBuf);

    impl TempInput {
        fn new(extension: &str, contents: &str) -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock follows Unix epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "rspice-waveform-limit-{}-{nonce}.{extension}",
                std::process::id()
            ));
            std::fs::write(&path, contents).expect("write bounded waveform fixture");
            Self(path)
        }
    }

    impl Drop for TempInput {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn limits(bytes: usize, values: usize) -> rspice_core::ResourceLimits {
        let mut limits = rspice_core::ResourceLimits::default();
        limits.max_external_data_bytes = bytes;
        limits.max_external_data_values = values;
        limits
    }

    fn assert_limit(
        error: CliError,
        resource: rspice_core::ResourceKind,
        requested: usize,
        limit: usize,
    ) {
        let CliError::ResourceLimit { source, .. } = error else {
            panic!("expected a structured resource-limit error, got {error}");
        };
        assert_eq!(source.resource, resource);
        assert_eq!(source.requested, requested);
        assert_eq!(source.limit, limit);
    }

    /// `convert` and `compare` resolve a file's format from its extension, so
    /// the extension table is the only thing that decides whether a dump is
    /// read as a dump or as a rawfile.
    #[test]
    fn every_written_format_is_recognised_by_the_extension_it_is_written_under() {
        for (extension, expected) in [
            ("csv", OutputFormat::Csv),
            ("CSV", OutputFormat::Csv),
            ("tsv", OutputFormat::Tsv),
            ("json", OutputFormat::Json),
            ("h5", OutputFormat::Hdf5),
            ("hdf5", OutputFormat::Hdf5),
            ("vcd", OutputFormat::Vcd),
            ("VCD", OutputFormat::Vcd),
            ("raw", OutputFormat::Raw),
            ("out", OutputFormat::Raw),
        ] {
            assert_eq!(
                detect_format(Path::new(&format!("result.{extension}"))),
                InputFormat::from(expected),
                "unexpected format for .{extension}"
            );
        }
    }

    #[test]
    fn text_waveform_inputs_enforce_the_configured_byte_limit() {
        for (extension, format, contents) in [
            ("csv", OutputFormat::Csv, "time,out\n0,1\n"),
            (
                "json",
                OutputFormat::Json,
                r#"{"scale":{"name":"time","values":[0]},"signals":[]}"#,
            ),
        ] {
            let input = TempInput::new(extension, contents);
            let limit = contents.len() - 1;
            let error = match load_table(&input.0, format, limits(limit, usize::MAX)) {
                Err(error) => error,
                Ok(_) => panic!("oversized text waveform must fail before parsing"),
            };
            assert_limit(
                error,
                rspice_core::ResourceKind::ExternalDataBytes,
                contents.len(),
                limit,
            );
        }
    }

    #[test]
    fn text_waveform_inputs_enforce_the_configured_value_limit() {
        for (extension, format, contents) in [
            ("csv", OutputFormat::Csv, "time,out\n0,1\n1,2\n"),
            (
                "json",
                OutputFormat::Json,
                r#"{"scale":{"name":"time","values":[0,1]},"signals":[{"name":"out","values":[1,2]}]}"#,
            ),
        ] {
            let input = TempInput::new(extension, contents);
            let error = match load_table(&input.0, format, limits(contents.len(), 3)) {
                Err(error) => error,
                Ok(_) => panic!("four waveform values must exceed a three-value budget"),
            };
            assert_limit(error, rspice_core::ResourceKind::ExternalDataValues, 4, 3);
        }
    }

    #[test]
    fn combined_hdf5_waveform_and_fft_is_rejected_before_flattening() {
        let input = TempInput::new("h5", "placeholder");
        let mut data = crate::hdf5::Hdf5SimulationData::new();
        data.title = "combined waveform and FFT".to_string();
        let mut transient = crate::hdf5::Hdf5WaveformSection::new("time", vec![0.0, 1.0]);
        transient.add_typed_signal("V(out)", "voltage", Some("V".to_string()), vec![0.0, 1.0]);
        data.transient = Some(transient);
        data.fft = Some(crate::hdf5::Hdf5FftSection {
            parent_analysis_id: "tran-001".to_string(),
            coordinate: None,
            results: vec![crate::hdf5::Hdf5FftResult {
                status: rspice_core::engine::TransientFftStatus::Complete,
                analysis_id: "fft-001".to_string(),
                ordinal: 1,
                source_kind: "probe".to_string(),
                source_text: "V(out)".to_string(),
                authored_output: "V(out)".to_string(),
                output_name: "V(out)".to_string(),
                physical_type: "voltage".to_string(),
                value_unit: Some("1".to_string()),
                start_time_s: 0.0,
                stop_time_s: 1.0,
                sample_interval_s: 0.25,
                point_count: 4,
                accurate_sampling: true,
                format: "normalized".to_string(),
                mode: "hspice_compatible".to_string(),
                window: "rectangular".to_string(),
                window_name: "RECT".to_string(),
                alpha: 3.0,
                coherent_gain: 1.0,
                frequency_resolution_hz: 1.0,
                fundamental_bin: 1,
                minimum_metric_bin: 0,
                maximum_metric_bin: 2,
                sfdr_search_minimum_bin: 1,
                bin_indices: vec![0, 1, 2],
                frequency_hz: vec![0.0, 1.0, 2.0],
                real: vec![0.0, 1.0, 0.0],
                imaginary: vec![0.0, 0.0, 0.0],
                magnitude: vec![0.0, 1.0, 0.0],
                phase_degrees: vec![0.0, 0.0, 0.0],
                metrics: None,
            }],
        });
        crate::hdf5::write_hdf5(&input.0, &data).expect("write combined HDF5 fixture");

        let error = match load_hdf5(&input.0, rspice_core::ResourceLimits::default(), None) {
            Err(error) => error,
            Ok(_) => panic!("combined typed FFT data must not be flattened"),
        };
        assert!(
            error.to_string().contains("2 result sections"),
            "unexpected conversion error: {error}"
        );
    }

    #[test]
    fn native_hdf5_signal_units_survive_tabular_import() {
        for complex in [false, true] {
            let input = TempInput::new("h5", "placeholder");
            let mut data = crate::hdf5::Hdf5SimulationData::new();
            data.title = "unit-preserving import".into();
            if complex {
                let mut section = crate::hdf5::Hdf5AcSection::new(vec![1.0, 2.0]);
                section.add_signal("probe", Some("mV".into()), vec![3.0, 4.0], vec![1.0, 2.0]);
                data.ac = Some(section);
            } else {
                let mut section = crate::hdf5::Hdf5WaveformSection::new("time", vec![0.0, 1.0]);
                section.add_typed_signal("probe", "voltage", Some("mV".into()), vec![3.0, 4.0]);
                data.transient = Some(section);
            }
            crate::hdf5::write_hdf5(&input.0, &data).unwrap();
            let table = load_table(
                &input.0,
                OutputFormat::Hdf5,
                rspice_core::ResourceLimits::default(),
            )
            .unwrap();
            assert_eq!(table.columns[0].unit.as_deref(), Some("mV"));
        }
    }
}
