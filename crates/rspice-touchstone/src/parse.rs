//! The line reader: keywords, the option line, network and noise data.

use crate::mixed_mode::{self, ModeDescriptor};
use crate::noise::NoiseRecord;
use crate::{Complex64, DataFormat, Error, Network, ParameterKind, ReadOptions, Version};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatrixFormat {
    Full,
    Lower,
    Upper,
}

#[derive(Debug, Clone, Copy)]
enum TwoPortOrder {
    TwentyOneTwelve,
    TwelveTwentyOne,
}

#[derive(Debug, Clone)]
struct Options {
    frequency_scale_hz: f64,
    kind: ParameterKind,
    data_format: DataFormat,
    /// One value, or (version 1.1) one per port.
    reference_ohms: Vec<f64>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            frequency_scale_hz: 1.0e9,
            kind: ParameterKind::S,
            data_format: DataFormat::Ma,
            reference_ohms: vec![50.0],
        }
    }
}

pub(crate) fn read(
    source_name: &str,
    bytes: &[u8],
    read_options: &ReadOptions,
) -> Result<Network, Error> {
    let max_values = read_options.max_values;
    let admit = |requested: usize| {
        if requested > max_values {
            Err(Error::ValueLimit {
                requested,
                limit: max_values,
            })
        } else {
            Ok(())
        }
    };
    let mut input_values = 0usize;
    let text = std::str::from_utf8(bytes).map_err(Error::Encoding)?;
    let mut options = Options::default();
    let mut option_line = 0usize;
    let mut saw_option_line = false;
    let mut version = 1_u32;
    let mut minor_version = 0_u32;
    let mut matrix_format = MatrixFormat::Full;
    let mut declared_two_port_order = None;
    // A v2 [Number of Ports] declaration supersedes the filename, which the
    // specification permits to have any extension. Validate the hint only if
    // the source actually uses v1, where it supplies the matrix dimensions.
    let extension_ports = ports_from_extension(source_name);
    let mut declared_ports = extension_ports.as_ref().ok().copied().flatten();
    let mut seen_sections = std::collections::BTreeSet::new();
    let mut declared_frequencies = None;
    let mut declared_noise_frequencies = None;
    let mut noise_records = Vec::new();
    let mut in_noise = false;
    let mut reference_values = None;
    // `[Reference]` arguments may span several lines, so the values collected
    // so far are held here until one per port has been read.
    let mut pending_reference: Option<Vec<f64>> = None;
    let mut expected_reference_len = 0usize;
    // `[Mixed-Mode Order]` arguments may begin on the next line and span
    // several, so its descriptors are gathered until one per port is read.
    let mut pending_mixed: Option<(Vec<ModeDescriptor>, usize)> = None;
    let mut mixed_order: Option<Vec<ModeDescriptor>> = None;
    // Borrow spellings until record dimensions identify the frequency fields.
    // Rounding them first can erase a frequency still representable in Hz.
    let mut numeric_tokens: Vec<&str> = Vec::new();
    let mut saw_network_data = false;
    let mut saw_end = false;
    let mut in_information = false;

    // Touchstone permits LF, CRLF and bare CR. Avoid copying the whole source
    // to normalize it, and count a CRLF pair as one diagnostic line.
    let lines = text
        .split_terminator('\n')
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'));
    for (line_index, raw_line) in lines.enumerate() {
        let line_number = line_index + 1;
        let line = raw_line
            .split_once('!')
            .map_or(raw_line, |(before, _)| before);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if saw_end {
            return Err(format!(
                "Touchstone line {line_number}: content after [End] is not allowed"
            )
            .into());
        }
        if in_information {
            if trimmed.eq_ignore_ascii_case("[End Information]") {
                in_information = false;
            }
            continue;
        }
        // Only the first option line defines the data. The Touchstone
        // specification requires later option lines to be ignored, including
        // between samples or within a continued reference list.
        if saw_option_line && trimmed.starts_with('#') {
            continue;
        }
        // `[Reference]` arguments may begin on the line following the keyword
        // and may span multiple lines, so plain numeric lines belong to it
        // until every port has an impedance. Anything else closes the list and
        // is parsed as the keyword or option line it is.
        if pending_reference.is_some() {
            if trimmed.starts_with('[') || trimmed.starts_with('#') {
                reference_values = pending_reference.take();
            } else {
                let mut values = pending_reference.take().unwrap_or_default();
                values.extend(parse_numeric_values(
                    trimmed,
                    line_number,
                    expected_reference_len - values.len(),
                    &mut input_values,
                    max_values,
                )?);
                if values.len() >= expected_reference_len {
                    reference_values = Some(values);
                } else {
                    pending_reference = Some(values);
                }
                continue;
            }
        }
        if let Some((mut descriptors, ports)) = pending_mixed.take() {
            if trimmed.starts_with('[') || trimmed.starts_with('#') {
                mixed_order = Some(descriptors);
            } else {
                for token in trimmed.split_whitespace() {
                    descriptors.push(mixed_mode::parse_descriptor(token, line_number)?);
                }
                if descriptors.len() >= ports {
                    mixed_order = Some(descriptors);
                } else {
                    pending_mixed = Some((descriptors, ports));
                }
                continue;
            }
        }
        if trimmed.starts_with('#') {
            if saw_network_data || !numeric_tokens.is_empty() {
                return Err(format!(
                    "Touchstone line {line_number}: option line follows network data"
                )
                .into());
            }
            options = parse_option_line(trimmed, line_number, read_options.non_s_data)?;
            option_line = line_number;
            saw_option_line = true;
            continue;
        }
        if trimmed.starts_with('[') {
            let (section, value) = parse_section_line(trimmed, line_number)?;
            if (saw_network_data || !numeric_tokens.is_empty())
                && !(version >= 2 && matches!(section.as_str(), "noise data" | "end"))
            {
                return Err(format!(
                    "Touchstone line {line_number}: [{section}] must precede network data"
                )
                .into());
            }
            if !seen_sections.insert(section.clone()) {
                return Err(format!(
                    "Touchstone line {line_number}: [{section}] may appear only once"
                )
                .into());
            }
            match section.as_str() {
                "version" => {
                    if saw_option_line || seen_sections.len() != 1 {
                        return Err(format!(
                            "Touchstone line {line_number}: [Version] must precede all other declarations"
                        ).into());
                    }
                    let parsed = value.parse::<f64>().map_err(|source| Error::InvalidFloat {
                        detail: format!(
                            "Touchstone line {line_number}: invalid [Version] '{value}'"
                        ),
                        source,
                    })?;
                    if !matches!(parsed, 2.0 | 2.1) {
                        return Err(format!(
                            "Touchstone line {line_number}: unsupported [Version] '{value}'"
                        )
                        .into());
                    }
                    version = 2;
                    minor_version = if parsed == 2.1 { 1 } else { 0 };
                }
                "number of ports" => {
                    let ports = parse_positive_usize(value, line_number, "[Number of Ports]")?;
                    validate_port_count(ports, read_options.max_ports)?;
                    declared_ports = Some(ports);
                }
                "number of frequencies" => {
                    declared_frequencies = Some(parse_positive_usize(
                        value,
                        line_number,
                        "[Number of Frequencies]",
                    )?);
                }
                "matrix format" => {
                    matrix_format = match value.to_ascii_lowercase().as_str() {
                        "full" => MatrixFormat::Full,
                        "lower" => MatrixFormat::Lower,
                        "upper" => MatrixFormat::Upper,
                        _ => {
                            return Err(format!(
                                "Touchstone line {line_number}: unsupported [Matrix Format] '{value}'"
                            ).into());
                        }
                    };
                }
                "two-port data order" => {
                    declared_two_port_order = Some(match value.to_ascii_lowercase().as_str() {
                        "21_12" => TwoPortOrder::TwentyOneTwelve,
                        "12_21" => TwoPortOrder::TwelveTwentyOne,
                        _ => {
                            return Err(format!(
                                "Touchstone line {line_number}: unsupported [Two-Port Data Order] '{value}'"
                            ).into());
                        }
                    });
                }
                "reference" => {
                    // The specification places [Reference] after [Number of
                    // Ports] precisely so the argument count is known here.
                    let ports = declared_ports.filter(|_| seen_sections.contains("number of ports")).ok_or_else(|| {
                        format!(
                            "Touchstone line {line_number}: [Reference] requires a declared port count"
                        )
                    })?;
                    expected_reference_len = ports;
                    let values = if value.is_empty() {
                        Vec::new()
                    } else {
                        parse_numeric_values(
                            value,
                            line_number,
                            ports,
                            &mut input_values,
                            max_values,
                        )?
                    };
                    if values.len() >= ports {
                        reference_values = Some(values);
                    } else {
                        pending_reference = Some(values);
                    }
                }
                "network data" | "begin information" => {
                    if !value.is_empty() {
                        return Err(format!(
                            "Touchstone line {line_number}: [{section}] must not have trailing content"
                        ).into());
                    }
                    if section == "network data" {
                        saw_network_data = true;
                    } else {
                        in_information = true;
                    }
                }
                "end information" => {
                    return Err(format!(
                        "Touchstone line {line_number}: [End Information] has no matching [Begin Information]"
                    ).into());
                }
                "mixed-mode order" => {
                    if !read_options.mixed_mode {
                        return Err(format!(
                            "Touchstone line {line_number}: mixed-mode Touchstone import is not available in this build"
                        ).into());
                    }
                    let ports = declared_ports
                        .filter(|_| seen_sections.contains("number of ports"))
                        .ok_or_else(|| {
                            format!(
                                "Touchstone line {line_number}: [Mixed-Mode Order] requires a declared port count"
                            )
                        })?;
                    let mut descriptors = Vec::new();
                    for token in value.split_whitespace() {
                        descriptors.push(mixed_mode::parse_descriptor(token, line_number)?);
                    }
                    if descriptors.len() >= ports {
                        mixed_order = Some(descriptors);
                    } else {
                        pending_mixed = Some((descriptors, ports));
                    }
                }
                "number of noise frequencies" => {
                    if version < 2 {
                        return Err(format!(
                            "Touchstone line {line_number}: [Number of Noise Frequencies] requires v2"
                        ).into());
                    }
                    declared_noise_frequencies = Some(parse_positive_usize(
                        value,
                        line_number,
                        "[Number of Noise Frequencies]",
                    )?);
                }
                "noise data" => {
                    if version < 2
                        || in_noise
                        || !saw_network_data
                        || numeric_tokens.is_empty()
                        || declared_noise_frequencies.is_none()
                        || !value.is_empty()
                    {
                        return Err(format!(
                            "Touchstone line {line_number}: [Noise Data] requires a preceding network sweep and noise frequency count, and may appear only once without arguments"
                        ).into());
                    }
                    in_noise = true;
                }
                "end" => {
                    if !value.is_empty() {
                        return Err(format!(
                            "Touchstone line {line_number}: [End] must not have trailing content"
                        )
                        .into());
                    }
                    saw_end = true;
                }
                _ => {
                    return Err(format!(
                        "Touchstone line {line_number}: unsupported section '[{section}]'"
                    )
                    .into());
                }
            }
            continue;
        }

        if version >= 2 && !saw_network_data {
            return Err(format!(
                "Touchstone line {line_number}: numeric data precedes [Network Data]"
            )
            .into());
        }
        input_values = input_values.saturating_add(
            trimmed
                .split_whitespace()
                .filter(|token| *token != "+")
                .count(),
        );
        admit(input_values)?;
        let values = trimmed
            .split_whitespace()
            .filter(|token| *token != "+")
            .map(|token| {
                parse_finite_token(token, || {
                    format!("Touchstone line {line_number}: expected a finite numeric token, got '{token}'")
                })?;
                Ok(token)
            })
            .collect::<Result<Vec<_>, Error>>()?;
        // V1 marks the noise boundary by restarting the frequency sweep.
        // Only a complete two-port record can precede a five-column noise line.
        if version == 1
            && !in_noise
            && values.len() == 5
            && declared_ports.is_none_or(|ports| ports == 2)
            && !numeric_tokens.is_empty()
            && numeric_tokens.len().is_multiple_of(9)
            && parse_frequency(values[0], options.frequency_scale_hz)?
                <= parse_frequency(
                    numeric_tokens[numeric_tokens.len() - 9],
                    options.frequency_scale_hz,
                )?
        {
            in_noise = true;
            declared_ports = Some(2);
        }
        if in_noise {
            let record: [&str; 5] = values.try_into().map_err(|_| format!("Touchstone line {line_number}: a noise record requires exactly five values on one line"))?;
            let mut values = [0.0; 5];
            values[0] = parse_frequency(record[0], options.frequency_scale_hz)?;
            for field in 1..5 {
                values[field] = parse_numeric_token(record[field], || {
                    format!("Touchstone line {line_number}: invalid noise field {field}")
                })?;
            }
            noise_records.push(NoiseRecord {
                line: line_number,
                frequency_hz: values[0],
                fmin_db: values[1],
                gamma_magnitude: values[2],
                gamma_angle_degrees: values[3],
                rn: values[4],
            });
        } else {
            numeric_tokens.extend(values);
        }
    }
    if let Some(values) = pending_reference.take() {
        // The file ended mid-list; the per-port count check below reports it.
        reference_values = Some(values);
    }
    if let Some((descriptors, _)) = pending_mixed.take() {
        mixed_order = Some(descriptors);
    }
    if in_information {
        return Err("Touchstone [Begin Information] block is not terminated".into());
    }
    if !saw_option_line {
        return Err("Touchstone source is missing the required option line".into());
    }
    if version >= 2 {
        for required in [
            "Number of Ports",
            "Number of Frequencies",
            "Network Data",
            "End",
        ] {
            if !seen_sections.contains(&required.to_ascii_lowercase()) {
                return Err(format!(
                    "Touchstone v2 source is missing the required [{required}] section"
                )
                .into());
            }
        }
        if options.reference_ohms.len() > 1 {
            return Err(format!(
                "Touchstone line {option_line}: a version 2 option line takes one reference resistance; give one per port with [Reference]"
            )
            .into());
        }
    } else {
        if !seen_sections.is_empty() {
            return Err(
                "Touchstone section keywords require a leading [Version] 2.0 or 2.1 declaration"
                    .into(),
            );
        }
        // Do not infer another network if a v1 filename declared an invalid
        // count. Unlike v2, it has no authoritative in-file dimensions.
        extension_ports?;
    }

    let num_ports = match declared_ports {
        Some(ports) => ports,
        None => infer_ports(&numeric_tokens, matrix_format, read_options.max_ports)?
            .ok_or_else(|| "Unable to determine Touchstone port count".to_owned())?,
    };
    validate_port_count(num_ports, read_options.max_ports)?;
    if matches!(options.kind, ParameterKind::H | ParameterKind::G) && num_ports != 2 {
        return Err(format!(
            "Touchstone line {option_line}: {}-parameters describe two-port networks only, and this file has {num_ports} ports",
            options.kind.letter()
        )
        .into());
    }
    if declared_noise_frequencies.is_some() && noise_records.is_empty() {
        return Err(
            "Touchstone noise frequency count requires a nonempty [Noise Data] block".into(),
        );
    }
    if !noise_records.is_empty() && num_ports != 2 {
        return Err("Touchstone noise data requires exactly two ports".into());
    }
    if let Some(expected) = declared_noise_frequencies
        && expected != noise_records.len()
    {
        return Err(format!(
            "Touchstone [Number of Noise Frequencies]={expected} but parsed {} records",
            noise_records.len()
        )
        .into());
    }
    // The keyword is required of a two-port file and permitted of no other
    // (Touchstone 2.0 specification, "[Two-Port Data Order]").
    if declared_two_port_order.is_some() && num_ports != 2 {
        return Err(format!(
            "[Two-Port Data Order] is permitted only where the file declares two ports, not {num_ports}"
        ).into());
    }
    if version >= 2 && num_ports == 2 && declared_two_port_order.is_none() {
        return Err("Touchstone v2 two-port data requires [Two-Port Data Order]; coefficient ordering cannot be inferred".into());
    }
    let two_port_order = declared_two_port_order.unwrap_or(TwoPortOrder::TwentyOneTwelve);
    // Two-port triangular data carries 11, 21 (=12), 22 for either declared
    // order. Only a full matrix needs the ordering distinction.

    let record_width = values_per_frequency(num_ports, matrix_format)
        .ok_or_else(|| "Touchstone matrix dimensions overflow".to_owned())?;
    if numeric_tokens.is_empty() || !numeric_tokens.len().is_multiple_of(record_width) {
        return Err(format!(
            "Touchstone numeric data length {} is not divisible by record width {record_width}",
            numeric_tokens.len()
        )
        .into());
    }
    let frequency_count = numeric_tokens.len() / record_width;
    if let Some(expected) = declared_frequencies
        && expected != frequency_count
    {
        return Err(format!(
            "Touchstone [Number of Frequencies]={expected} but parsed {frequency_count} records"
        )
        .into());
    }
    let option_reference = options.reference_ohms[0];
    let per_port_option = options.reference_ohms.len() > 1;
    if per_port_option && options.reference_ohms.len() != num_ports {
        return Err(format!(
            "Touchstone line {option_line}: the option line gives {} reference resistances for {num_ports} ports",
            options.reference_ohms.len()
        )
        .into());
    }
    let reference_by_port = if per_port_option {
        options.reference_ohms.clone()
    } else {
        resolve_reference_values(num_ports, option_reference, reference_values.as_deref())?
    };
    let mixed_order = match mixed_order {
        Some(descriptors) => {
            if options.kind != ParameterKind::S
                && options.kind != ParameterKind::Y
                && options.kind != ParameterKind::Z
            {
                return Err(format!(
                    "Touchstone line {option_line}: mixed-mode data must be S, Y or Z parameters"
                )
                .into());
            }
            mixed_mode::validate(&descriptors, num_ports, &reference_by_port, options.kind)?;
            Some(descriptors)
        }
        None => None,
    };

    let expanded_values = num_ports
        .saturating_mul(num_ports)
        .saturating_mul(2)
        .saturating_add(1)
        .saturating_mul(frequency_count)
        .saturating_add(noise_records.len().saturating_mul(8));
    admit(expanded_values)?;
    let size = num_ports * num_ports;
    let mut frequencies = Vec::with_capacity(frequency_count);
    let mut matrices = vec![Complex64::new(0.0, 0.0); size * frequency_count];
    let unit = match (options.kind, options.data_format, mixed_order.is_none()) {
        (ParameterKind::S, DataFormat::Ma, true) => Some(1.0),
        (ParameterKind::S, DataFormat::Db, true) => Some(0.0),
        _ => None,
    };
    let mut unit_waves = Vec::new();
    let positions = matrix_positions(num_ports, matrix_format, two_port_order);
    let mut offset = 0;
    for frequency_index in 0..frequency_count {
        let frequency_hz = parse_frequency(numeric_tokens[offset], options.frequency_scale_hz)?;
        offset += 1;
        if !frequency_hz.is_finite() || frequency_hz < 0.0 {
            return Err(format!(
                "Touchstone frequency point {frequency_index} must be finite and non-negative"
            )
            .into());
        }
        if frequencies
            .last()
            .is_some_and(|previous| *previous >= frequency_hz)
        {
            return Err(format!(
                "Touchstone frequency point {frequency_index} is not strictly increasing"
            )
            .into());
        }
        frequencies.push(frequency_hz);

        let matrix = &mut matrices[frequency_index * size..(frequency_index + 1) * size];
        for &(row, column) in &positions {
            let first = parse_numeric_token(numeric_tokens[offset], || {
                format!("Touchstone frequency point {frequency_index}: invalid coefficient")
            })?;
            let (real, imag) = pair_to_complex(
                first,
                parse_numeric_token(numeric_tokens[offset + 1], || {
                    format!("Touchstone frequency point {frequency_index}: invalid coefficient")
                })?,
                options.data_format,
                options.kind,
            )
            .map_err(|error| format!("Touchstone frequency point {frequency_index}: {error}"))?;
            offset += 2;
            matrix[row * num_ports + column] = Complex64::new(real, imag);
            if unit == Some(first) {
                if unit_waves.is_empty() {
                    unit_waves.resize((size * frequency_count).div_ceil(64), 0_u64);
                }
                let mut mark = |i, j| {
                    let index: usize = frequency_index * size + i * num_ports + j;
                    unit_waves[index / 64] |= 1 << (index % 64);
                };
                mark(row, column);
                if matrix_format != MatrixFormat::Full {
                    mark(column, row);
                }
            }
        }
        if matrix_format != MatrixFormat::Full {
            for row in 0..num_ports {
                for column in 0..num_ports {
                    let absent = match matrix_format {
                        MatrixFormat::Lower => row < column,
                        MatrixFormat::Upper => row > column,
                        MatrixFormat::Full => false,
                    };
                    if absent {
                        matrix[row * num_ports + column] = matrix[column * num_ports + row];
                    }
                }
            }
        }
        if version == 1 && options.kind != ParameterKind::S {
            crate::convert::denormalize(options.kind, matrix, &reference_by_port);
        }
        if let Some(descriptors) = &mixed_order {
            let single = mixed_mode::to_single_ended(options.kind, descriptors, matrix);
            matrix.copy_from_slice(&single);
        }
    }

    let version = match (version, minor_version, per_port_option) {
        (1, _, false) => Version::V1_0,
        (1, _, true) => Version::V1_1,
        (_, 1, _) => Version::V2_1,
        _ => Version::V2_0,
    };
    Ok(Network {
        version,
        kind: options.kind,
        data_format: options.data_format,
        option_line,
        ports: num_ports,
        frequencies_hz: frequencies,
        reference_ohms: reference_by_port,
        option_reference_ohms: option_reference,
        matrices,
        unit_waves,
        mixed_mode_order: mixed_order,
        noise: noise_records,
    })
}

fn validate_port_count(ports: usize, max_ports: Option<usize>) -> Result<(), Error> {
    match max_ports {
        Some(max) if ports == 0 || ports > max => Err(format!(
            "the file declares {ports} ports; a Touchstone import takes 1 to {max}"
        )
        .into()),
        None if ports == 0 => Err("the file declares 0 ports".into()),
        _ => Ok(()),
    }
}

pub(crate) fn ports_from_extension(source_name: &str) -> Result<Option<usize>, Error> {
    let Some(extension) = Path::new(source_name)
        .extension()
        .and_then(|value| value.to_str())
    else {
        return Ok(None);
    };
    let Some(ports) = extension
        .strip_prefix(['s', 'S', 'y', 'Y', 'z', 'Z', 'h', 'H', 'g', 'G'])
        .and_then(|value| value.strip_suffix(['p', 'P']))
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
    else {
        return Ok(None);
    };
    ports
        .parse()
        .map(Some)
        .map_err(|source| Error::InvalidInteger {
            detail: format!("Invalid Touchstone port count in extension '.{extension}'"),
            source,
        })
}

/// The port count and the kind of data stated before the first data line. A
/// `[Number of Ports]` counts over the file name's extension, as in
/// [`read`].
pub(crate) fn header(source_name: &str, bytes: &[u8]) -> Option<(usize, ParameterKind)> {
    let mut ports = ports_from_extension(source_name).ok().flatten();
    let mut kind = None;
    for (index, raw) in bytes
        .split(|byte| matches!(byte, b'\n' | b'\r'))
        .enumerate()
    {
        let raw = String::from_utf8_lossy(raw);
        let line = raw.split('!').next().unwrap_or_default().trim();
        if line.starts_with('#') {
            if kind.is_none() {
                kind = Some(parse_option_line(line, index + 1, true).ok()?.kind);
            }
        } else if let Some((keyword, value)) =
            line.strip_prefix('[').and_then(|line| line.split_once(']'))
        {
            if keyword.trim().eq_ignore_ascii_case("Number of Ports") {
                ports = value.trim().parse().ok();
            } else if keyword.trim().eq_ignore_ascii_case("Network Data") {
                break;
            }
        } else if !line.is_empty() && kind.is_some() && ports.is_some() {
            break;
        }
    }
    Some((ports?, kind?))
}

fn parse_positive_usize(value: &str, line: usize, field: &str) -> Result<usize, Error> {
    let parsed = value
        .parse::<usize>()
        .map_err(|source| Error::InvalidInteger {
            detail: format!("Touchstone line {line}: invalid {field} '{value}'"),
            source,
        })?;
    if parsed == 0 {
        Err(format!("Touchstone line {line}: {field} must be positive").into())
    } else {
        Ok(parsed)
    }
}

fn values_per_frequency(ports: usize, matrix: MatrixFormat) -> Option<usize> {
    let pairs = match matrix {
        MatrixFormat::Full => ports.checked_mul(ports)?,
        MatrixFormat::Lower | MatrixFormat::Upper => {
            ports.checked_mul(ports.checked_add(1)?)?.checked_div(2)?
        }
    };
    pairs.checked_mul(2)?.checked_add(1)
}

/// The port counts a version 1 file without a hint could hold: every count
/// whose record width divides the data and puts a non-negative number in
/// every frequency field. The width grows as the square of the count, so the
/// data bound the search.
fn infer_ports(
    tokens: &[&str],
    matrix: MatrixFormat,
    max_ports: Option<usize>,
) -> Result<Option<usize>, Error> {
    let candidates = (1..)
        .take_while(|ports| {
            max_ports.is_none_or(|max| *ports <= max)
                && values_per_frequency(*ports, matrix).is_some_and(|width| width <= tokens.len())
        })
        .filter(|ports| {
            values_per_frequency(*ports, matrix).is_some_and(|width| {
                tokens.len().is_multiple_of(width)
                    && (0..tokens.len() / width).all(|index| {
                        // Syntax and finiteness were checked while reading.
                        parse_finite_token(tokens[index * width], String::new)
                            .is_ok_and(|value| value >= 0.0)
                    })
            })
        })
        .collect::<Vec<_>>();
    match candidates.as_slice() {
        [] => Ok(None),
        [ports] => Ok(Some(*ports)),
        _ => Err(format!(
            "Touchstone port count is ambiguous ({candidates:?}); use an .sNp extension or [Number of Ports]"
        ).into()),
    }
}

/// Where each network-data pair of one frequency record belongs in the matrix.
///
/// Touchstone arranges network data row-wise: a Full matrix lists every
/// element of matrix row *r* before any element of row *r+1*, a Lower matrix
/// gives row *r* its columns 1..=*r*, and an Upper matrix gives row *r* its
/// columns *r*..=*n* (Touchstone 2.0 specification, "3-port and 4-port
/// Networks" and "5-port and Above Networks").
///
/// A full two-port matrix is the format's one documented exception: it carries
/// N11 N21 N12 N22 unless `[Two-Port Data Order] 12_21` says otherwise.
fn matrix_positions(
    ports: usize,
    matrix: MatrixFormat,
    two_port_order: TwoPortOrder,
) -> Vec<(usize, usize)> {
    if ports == 2 && matrix == MatrixFormat::Full {
        return match two_port_order {
            TwoPortOrder::TwentyOneTwelve => vec![(0, 0), (1, 0), (0, 1), (1, 1)],
            TwoPortOrder::TwelveTwentyOne => vec![(0, 0), (0, 1), (1, 0), (1, 1)],
        };
    }
    let mut positions = Vec::new();
    for row in 0..ports {
        match matrix {
            MatrixFormat::Full => positions.extend((0..ports).map(|column| (row, column))),
            MatrixFormat::Lower => positions.extend((0..=row).map(|column| (row, column))),
            MatrixFormat::Upper => positions.extend((row..ports).map(|column| (row, column))),
        }
    }
    positions
}

fn parse_option_line(line: &str, line_number: usize, non_s_data: bool) -> Result<Options, Error> {
    let mut fields = line[1..].split_whitespace().peekable();
    let mut options = Options::default();
    let mut seen = [false; 4];
    while let Some(field) = fields.next() {
        // Fields may appear in any order; only the values after R are
        // positional, and a list of them (version 1.1) ends the line.
        let lower = field.to_ascii_lowercase();
        let (slot, name) = match lower.as_str() {
            "hz" | "khz" | "mhz" | "ghz" => {
                options.frequency_scale_hz = match lower.as_str() {
                    "hz" => 1.0,
                    "khz" => 1.0e3,
                    "mhz" => 1.0e6,
                    _ => 1.0e9,
                };
                (0, "frequency unit")
            }
            "s" | "y" | "z" | "h" | "g" => {
                if lower != "s" && !non_s_data {
                    return Err(format!(
                        "Touchstone line {line_number}: only S-parameter data is supported (found '{field}')"
                    ).into());
                }
                options.kind = match lower.as_str() {
                    "s" => ParameterKind::S,
                    "y" => ParameterKind::Y,
                    "z" => ParameterKind::Z,
                    "h" => ParameterKind::H,
                    _ => ParameterKind::G,
                };
                (1, "parameter type")
            }
            "ri" | "ma" | "db" => {
                options.data_format = match lower.as_str() {
                    "ri" => DataFormat::Ri,
                    "ma" => DataFormat::Ma,
                    _ => DataFormat::Db,
                };
                (2, "data format")
            }
            "r" => {
                let value = fields.next().ok_or_else(|| {
                    format!("Touchstone line {line_number}: R requires a reference impedance")
                })?;
                let mut references = vec![parse_reference(value, line_number)?];
                // Version 1.1: the per-port list runs to the end of the line.
                while let Some(next) = fields.peek() {
                    if parse_finite_token(next, String::new).is_err() {
                        break;
                    }
                    references.push(parse_reference(next, line_number)?);
                    fields.next();
                }
                if references.len() > 1 && fields.peek().is_some() {
                    return Err(format!(
                        "Touchstone line {line_number}: a per-port reference list must end the option line"
                    )
                    .into());
                }
                options.reference_ohms = references;
                (3, "reference impedance")
            }
            _ => {
                return Err(format!(
                    "Touchstone line {line_number}: unknown option field '{field}'"
                )
                .into());
            }
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err(
                format!("Touchstone line {line_number}: option line repeats the {name}").into(),
            );
        }
    }
    Ok(options)
}

fn parse_reference(value: &str, line_number: usize) -> Result<f64, Error> {
    let reference = parse_numeric_token(value, || {
        format!("Touchstone line {line_number}: invalid reference impedance '{value}'")
    })?;
    if reference <= 0.0 {
        return Err(
            format!("Touchstone line {line_number}: reference impedance must be positive").into(),
        );
    }
    Ok(reference)
}

fn parse_section_line(line: &str, line_number: usize) -> Result<(String, &str), Error> {
    let end = line.find(']').ok_or_else(|| {
        format!("Touchstone line {line_number}: malformed section header '{line}'")
    })?;
    let section = line[1..end].trim().to_ascii_lowercase();
    if section.is_empty() {
        return Err(format!("Touchstone line {line_number}: empty section header").into());
    }
    Ok((section, line[end + 1..].trim()))
}

fn parse_numeric_values(
    value: &str,
    line_number: usize,
    remaining_references: usize,
    input_values: &mut usize,
    max_values: usize,
) -> Result<Vec<f64>, Error> {
    let tokens = value
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|token| !token.is_empty());
    let count = tokens.clone().count();
    let requested = input_values.saturating_add(count);
    if requested > max_values {
        return Err(Error::ValueLimit {
            requested,
            limit: max_values,
        });
    }
    if count > remaining_references {
        return Err(format!(
            "Touchstone line {line_number}: [Reference] count exceeds the declared port count"
        )
        .into());
    }
    *input_values = requested;
    let values = tokens
        .map(|token| {
            parse_numeric_token(token, || {
                format!("Touchstone line {line_number}: invalid numeric value '{token}'")
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if values.is_empty() {
        Err(
            format!("Touchstone line {line_number}: [Reference] requires at least one value")
                .into(),
        )
    } else {
        Ok(values)
    }
}

pub(crate) fn parse_numeric_token(
    token: &str,
    detail: impl FnOnce() -> String,
) -> Result<f64, Error> {
    let value = parse_finite_token(token, detail)?;
    reject_underflow(token, value)?;
    Ok(value)
}

fn parse_frequency(token: &str, scale: f64) -> Result<f64, Error> {
    let parsed = parse_finite_token(token, || format!("Invalid Touchstone frequency '{token}'"))?;
    let value = decimal_power_scaled(token, scale).unwrap_or(parsed * scale);
    reject_underflow(token, value)?;
    Ok(value)
}

/// A decimal spelling scaled by a power of ten without the rounding a
/// binary multiply adds: `1.1` GHz is read as the decimal `1.1e9`.
fn decimal_power_scaled(value: &str, scale: f64) -> Option<f64> {
    let scale_exponent = [(1.0, 0), (1e3, 3), (1e6, 6), (1e9, 9)]
        .into_iter()
        .find_map(|(candidate, exponent)| (scale == candidate).then_some(exponent))?;
    let (mantissa, source_exponent) = if let Some(separator) = value.find(['e', 'E', 'd', 'D']) {
        (
            &value[..separator],
            value[separator + 1..].parse::<i32>().ok()?,
        )
    } else {
        (value, 0_i32)
    };
    let combined_exponent = source_exponent.checked_add(scale_exponent)?;
    format!("{mantissa}e{combined_exponent}")
        .parse::<f64>()
        .ok()
}

/// Whether a decimal with a non-zero digit read as zero.
fn decimal_underflowed(decimal: &str, value: f64) -> bool {
    value == 0.0
        && decimal
            .split(['e', 'E', 'd', 'D'])
            .next()
            .is_some_and(|mantissa| mantissa.bytes().any(|digit| matches!(digit, b'1'..=b'9')))
}

fn reject_underflow(token: &str, value: f64) -> Result<(), Error> {
    if decimal_underflowed(token, value) {
        Err(format!("Touchstone numeric value '{token}' underflows at binary64 precision").into())
    } else {
        Ok(())
    }
}

pub(crate) fn parse_finite_token(
    token: &str,
    detail: impl FnOnce() -> String,
) -> Result<f64, Error> {
    match token.replace(['D', 'd'], "e").parse::<f64>() {
        Ok(parsed) if parsed.is_finite() => Ok(parsed),
        Ok(_) => Err(Error::InvalidData(detail())),
        Err(source) => Err(Error::InvalidFloat {
            detail: detail(),
            source,
        }),
    }
}

fn resolve_reference_values(
    ports: usize,
    default: f64,
    declared: Option<&[f64]>,
) -> Result<Vec<f64>, Error> {
    let values = match declared {
        Some(values) if values.len() == ports => values.to_vec(),
        Some(values) => {
            return Err(format!(
                "Touchstone [Reference] count {} does not match port count {ports}",
                values.len()
            )
            .into());
        }
        None => vec![default; ports],
    };
    if values
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err("Touchstone reference impedances must be finite and positive".into());
    }
    Ok(values)
}

fn pair_to_complex(
    first: f64,
    second: f64,
    format: DataFormat,
    kind: ParameterKind,
) -> Result<(f64, f64), Error> {
    let pair = match format {
        DataFormat::Ri => (first, second),
        DataFormat::Ma => {
            if first < 0.0 {
                return Err(format!(
                    "negative MA magnitude {first} is invalid; magnitude must be non-negative"
                )
                .into());
            }
            let angle = second.to_radians();
            (first * angle.cos(), first * angle.sin())
        }
        DataFormat::Db => {
            let magnitude = 10.0_f64.powf(first / 20.0);
            if magnitude == 0.0 {
                return Err(format!(
                    "{}-parameter magnitude {first} dB underflows at binary64 precision",
                    kind.letter()
                )
                .into());
            }
            let angle = second.to_radians();
            (magnitude * angle.cos(), magnitude * angle.sin())
        }
    };
    if pair.0.is_finite() && pair.1.is_finite() {
        Ok(pair)
    } else {
        Err(format!(
            "{}-parameter conversion produced a non-finite value",
            kind.letter()
        )
        .into())
    }
}
