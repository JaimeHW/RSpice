//! Selected dense numeric tables. Validate all cells, including discarded
//! channels. Unsupported layouts and structural errors fall back to the
//! authoritative full reader before emitting a verdict.
use super::*;
use crate::commands::waveform_io;
use rspice_core::ResourceLimits;
use rspice_core::io::ltspice_raw::{RawWaveformData, parse_raw_plot_header};
use rspice_formats::delimited::{layout::ColumnKind, metadata::parse_table_record};
use rspice_formats::spice_raw::stream::{RawRowBlock, RawStreamReader, RawStreamStart};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Take};
use std::path::Path;

const BUFFER: usize = 128 * 1024;
const ROWS: usize = 8192;

pub(super) fn compare(
    args: &CompareArgs,
    limits: ResourceLimits,
) -> Result<Option<CompareResult>, CliError> {
    if args.bless || args.section.is_some() || args.variables.is_empty() || args.lossy_table {
        return Ok(None);
    }
    let Some(mut left) = Reader::open(&args.result, limits, &args.variables)? else {
        return Ok(None);
    };
    let Some(mut right) = Reader::open(&args.golden, limits, &args.variables)? else {
        return Ok(None);
    };
    // Interpolation needs arbitrary access to both grids. Multiple probes
    // and fail-fast preserve the original signal-major preview order.
    let chunked = !args.interpolate
        && !args.fail_fast
        && args.policy.is_none()
        && args.report_file.is_none()
        && args.variables.len() == 1;
    let mut report: Option<CompareResult> = None;
    loop {
        let Some(a) = left.read_rows(chunked)? else {
            return Ok(None);
        };
        let Some(b) = right.read_rows(chunked)? else {
            return Ok(None);
        };
        if a == 0 || b == 0 {
            return Ok(if a == b { report } else { None });
        }
        if chunked
            && (a != b
                || left.input.streamed_table().values[0] != right.input.streamed_table().values[0])
        {
            return Ok(None);
        }
        let part = compare_data(&left.input, &right.input, args)?;
        if !chunked {
            return Ok(Some(part));
        }
        if part.num_signals != 1 || !part.problems.is_empty() || part.waived_count != 0 {
            return Ok(None);
        }
        if let Some(total) = &mut report {
            total.append_rows(part);
        } else {
            report = Some(part);
        }
    }
}

impl CompareResult {
    /// Only a single selected series on identical scales reaches this path.
    fn append_rows(&mut self, next: Self) {
        for mut example in next
            .differences
            .into_iter()
            .take(10 - self.differences.len())
        {
            example.index += self.num_points;
            self.differences.push(example);
        }
        self.num_points += next.num_points;
        self.num_differences += next.num_differences;
        self.passed &= next.passed;
        if next.max_abs_diff > self.max_abs_diff {
            self.max_abs_diff = next.max_abs_diff;
            self.max_diff_variable = next.max_diff_variable;
        }
        self.max_rel_diff = self.max_rel_diff.max(next.max_rel_diff);
        if let (Some(range), Some(tail)) =
            (&mut self.coverage.result_range, next.coverage.result_range)
        {
            range[1] = tail[1];
        }
        self.coverage.golden_range = self.coverage.result_range;
        self.sections
            .extend_single(&self.coverage, self.num_points, self.passed);
    }
}

struct Reader<'a> {
    path: &'a Path,
    limits: ResourceLimits,
    file: BufReader<Take<File>>,
    wire: Wire,
    keep: Vec<bool>,
    input: ComparisonInput,
    consumed: usize,
}

enum Wire {
    Text {
        separator: char,
        footer: Option<String>,
        line: String,
    },
    Raw {
        decoder: Box<RawStreamReader>,
        bytes: Vec<u8>,
    },
}

impl<'a> Reader<'a> {
    fn open(
        path: &'a Path,
        limits: ResourceLimits,
        variables: &[String],
    ) -> Result<Option<Self>, CliError> {
        let format = detect_format(path);
        if !matches!(
            format,
            InputFormat::Raw | InputFormat::Csv | InputFormat::Tsv
        ) {
            return Ok(None);
        }
        let (mut file, length) = crate::input_file::open(path, limits.max_external_data_bytes)
            .map_err(|error| error.into_cli_error(path))?;
        let mut bytes = vec![0; length.min(BUFFER)];
        let read_error = |source| CliError::InputReadError {
            path: path.to_owned(),
            source,
        };
        file.read_exact(&mut bytes).map_err(read_error)?;
        let schema = if format == InputFormat::Raw {
            raw_schema(&bytes, length, limits)
        } else {
            let mut tail = vec![0; bytes.len()];
            file.seek(SeekFrom::Start((length - tail.len()) as u64))
                .map_err(read_error)?;
            file.read_exact(&mut tail).map_err(read_error)?;
            text_schema(
                &bytes,
                &tail,
                if format == InputFormat::Csv {
                    ','
                } else {
                    '\t'
                },
            )
        };
        let Some((wire, offset, plot, mut table)) = schema else {
            return Ok(None);
        };
        // Never project typed evidence columns, nullable/complex pairs, or
        // other headers whose validation depends on unselected samples.
        if !matches!(
            table.variables[0].to_ascii_lowercase().as_str(),
            "time" | "time_s" | "frequency" | "freq"
        ) || !table.variables[1..].iter().all(|name| simple_signal(name))
            || table
                .variable_types
                .iter()
                .any(|kind| kind.contains("nullable"))
        {
            return Ok(None);
        }
        let Some(keep) = selection::retained(&table.variables, variables) else {
            return Ok(None);
        };
        table.values = vec![Vec::new(); keep.len()];
        table.validity = vec![None; keep.len()];
        file.seek(SeekFrom::Start(offset as u64))
            .map_err(read_error)?;
        Ok(Some(Self {
            path,
            limits,
            wire,
            keep,
            file: BufReader::with_capacity(BUFFER, file.take((length - offset) as u64 + 1)),
            input: ComparisonInput::streamed(plot, table),
            consumed: 0,
        }))
    }

    fn read_rows(&mut self, chunked: bool) -> Result<Option<usize>, CliError> {
        let table = self.input.streamed_table();
        let values = &mut table.values;
        for column in values.iter_mut() {
            column.clear();
        }
        let budget = if chunked { ROWS } else { usize::MAX };
        let read_error = |source| CliError::InputReadError {
            path: self.path.to_owned(),
            source,
        };
        match &mut self.wire {
            Wire::Text {
                separator,
                line,
                footer,
            } => {
                while values[0].len() < budget {
                    line.clear();
                    let count = match self.file.by_ref().take(BUFFER as u64).read_line(line) {
                        Ok(n) if n < BUFFER => n,
                        _ => return Ok(None),
                    };
                    if count == 0 {
                        if footer.is_some() || self.file.get_ref().limit() != 1 {
                            return Ok(None);
                        }
                        break;
                    }
                    let row = line.strip_suffix('\n').unwrap_or(line);
                    let row = row.strip_suffix('\r').unwrap_or(row);
                    if row.trim().is_empty() && !row.contains(*separator) {
                        continue;
                    }
                    if row.contains('\r') {
                        return Ok(None);
                    }
                    if footer.as_deref() == Some(row) {
                        if !self.file.fill_buf().map_err(read_error)?.is_empty() {
                            return Ok(None);
                        }
                        *footer = None;
                        continue;
                    }
                    let mut fields = row.split(*separator);
                    for (column, keep) in values.iter_mut().zip(&self.keep) {
                        let Some(raw) = fields.next() else {
                            return Ok(None);
                        };
                        let token = raw.trim();
                        let Ok(number) = token.parse::<f64>() else {
                            return Ok(None);
                        };
                        if !number.is_finite()
                            || rspice_formats::numeric::decimal_underflowed(token, number)
                        {
                            return Ok(None);
                        }
                        if *keep {
                            column.push(number);
                        }
                    }
                    if fields.next().is_some() {
                        return Ok(None);
                    }
                    self.consumed = self.consumed.saturating_add(self.keep.len());
                    waveform_io::enforce_table_value_limits(self.path, self.consumed, self.limits)?;
                }
            }
            Wire::Raw { decoder, bytes } => {
                let mut sink = |block: RawRowBlock<'_>| {
                    values[0].extend_from_slice(block.coordinate);
                    for ((dest, selected), src) in
                        values[1..].iter_mut().zip(&self.keep[1..]).zip(block.real)
                    {
                        if *selected {
                            dest.extend_from_slice(src);
                        }
                    }
                    Ok(())
                };
                let mut rows = budget.min(decoder.plot().points - self.consumed);
                self.consumed += rows;
                let stride = decoder.row_bytes();
                while rows > 0 {
                    let n = rows.min((BUFFER / stride).max(1));
                    bytes.resize(n * stride, 0);
                    self.file.read_exact(bytes).map_err(read_error)?;
                    if decoder.feed(bytes, &mut sink).is_err() {
                        return Ok(None);
                    }
                    rows -= n;
                }
                if self.consumed == decoder.plot().points {
                    if !self.file.fill_buf().map_err(read_error)?.is_empty()
                        || decoder.finish(&mut sink).is_err()
                    {
                        return Ok(None);
                    }
                } else if decoder.flush(&mut sink).is_err() {
                    return Ok(None);
                }
            }
        }
        Ok(Some(values[0].len()))
    }
}

fn simple_signal(name: &str) -> bool {
    let inner = ["V", "I", "D", "E"]
        .into_iter()
        .find_map(|prefix| strip_outer_call(name, prefix))
        .unwrap_or(name);
    !inner.is_empty()
        && inner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

type Schema = (Wire, usize, String, WaveformData);

fn raw_schema(head: &[u8], length: usize, limits: ResourceLimits) -> Option<Schema> {
    let (header, variables, offset) = parse_raw_plot_header(head, limits).ok()?;
    if header.is_complex
        || header.plotname == "Transient FFT"
        || !(header.command.is_empty()
            || header.command.starts_with("RSpiceTableV")
            || header.command.starts_with("LTspice"))
    {
        return None;
    }
    let data = RawWaveformData {
        header,
        variables,
        waveforms: Vec::new(),
    };
    let (external, retained) = data.numeric_value_counts();
    if external > limits.max_external_data_values || retained > limits.max_result_values {
        return None;
    }
    let units = rspice_formats::spice_raw::raw_plot_units(&data).ok()?;
    let RawStreamStart::Streamed(decoder) =
        RawStreamReader::start_table(head, length as u64, limits).ok()?
    else {
        return None;
    };
    let table = WaveformData {
        variables: data.variables.iter().map(|v| v.name.clone()).collect(),
        variable_types: data.variables.into_iter().map(|v| v.var_type).collect(),
        units,
        values: Vec::new(),
        validity: Vec::new(),
    };
    Some((
        Wire::Raw {
            decoder,
            bytes: Vec::new(),
        },
        offset,
        data.header.plotname,
        table,
    ))
}

fn text_schema(head: &[u8], tail: &[u8], separator: char) -> Option<Schema> {
    let offset = head.iter().position(|&b| b == b'\n')?;
    let header = std::str::from_utf8(&head[..offset])
        .ok()?
        .trim_end_matches('\r');
    if header.contains(['\r', '"']) {
        return None;
    }
    let variables = waveform_io::parse_delimited_record(
        header.strip_prefix('\u{feff}').unwrap_or(header),
        separator,
    )
    .ok()?;
    if variables.len() < 2 {
        return None;
    }
    let last = tail.strip_suffix(b"\n").unwrap_or(tail);
    let last = std::str::from_utf8(last.rsplit(|&b| b == b'\n').next()?)
        .ok()?
        .trim_end_matches('\r');
    let footer = last.starts_with('#').then(|| last.to_owned());
    let metadata = if footer.is_some() {
        let fields = waveform_io::parse_delimited_record(last, separator).ok()?;
        let layout = parse_table_record(&variables, &fields).ok()??;
        if !layout.kinds.iter().all(|kind| *kind == ColumnKind::Real) {
            return None;
        }
        layout.metadata
    } else {
        None
    };
    let mut units = Vec::new();
    let mut variable_types = Vec::new();
    for (i, name) in variables.iter().enumerate() {
        let field = metadata.as_ref().map(|m| &m.columns[i]);
        units.push(field.and_then(|m| m.unit.clone()));
        variable_types.push(field.and_then(|m| m.quantity.clone()).unwrap_or_else(|| {
            if i == 0 {
                waveform_io::scale_var_type(name)
            } else {
                waveform_io::signal_var_type(name)
            }
        }));
    }
    Some((
        Wire::Text {
            separator,
            footer,
            line: String::new(),
        },
        offset + 1,
        String::new(),
        WaveformData {
            variables,
            variable_types,
            units,
            values: Vec::new(),
            validity: Vec::new(),
        },
    ))
}
