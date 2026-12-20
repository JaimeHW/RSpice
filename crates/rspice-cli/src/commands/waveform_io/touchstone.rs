//! Touchstone adaptation uses the same v1/v2 parser as the application importer.
use super::*;

pub(super) fn load(
    path: &Path,
    limits: rspice_core::ResourceLimits,
    section: Option<&str>,
) -> Result<ExportTable, CliError> {
    let text = read_utf8_input_limited(path, limits.max_external_data_bytes)?;
    sections(
        path,
        text.as_bytes(),
        limits,
        SectionRequest::Single(section),
    )?
    .into_one()
    .into_table(path)
}

pub(super) fn sections(
    path: &Path,
    bytes: &[u8],
    limits: rspice_core::ResourceLimits,
    request: SectionRequest<'_>,
) -> Result<ImportedSections, CliError> {
    let mut dataset = rspice_formats::read_touchstone_bytes_with_limit(
        &path.to_string_lossy(),
        bytes,
        limits.max_external_data_values,
    )
    .map_err(|error| match error {
        rspice_formats::TouchstoneError::ValueLimit { requested, limit } => resource_limit_error(
            path,
            rspice_core::ResourceKind::ExternalDataValues,
            requested,
            limit,
        ),
        error => conversion_error(path, error),
    })?;
    let (network, noise): (Vec<_>, Vec<_>) = std::mem::take(&mut dataset.signals)
        .into_iter()
        .partition(|signal| signal.signal_type == rspice_formats::SignalType::SParameter);
    let mut names = vec!["network".to_string()];
    let mut sections = vec![network];
    if !noise.is_empty() {
        names.push("noise".into());
        sections.push(noise);
    }
    let reference = dataset
        .metadata
        .get("z0_ports")
        .ok_or_else(|| conversion_error(path, "missing Touchstone port references"))?;
    let references = reference
        .split(',')
        .map(|value| {
            value
                .parse::<f64>()
                .map_err(|error| conversion_error(path, error))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let frequency = dataset
        .x_signal
        .take()
        .ok_or_else(|| conversion_error(path, "missing Touchstone frequency axis"))?
        .data;
    let retained_values = sections
        .iter()
        .enumerate()
        .fold(0usize, |total, (index, signals)| {
            let rows = signals
                .first()
                .and_then(|signal| signal.x_values.as_ref())
                .map_or(frequency.len(), Vec::len);
            signals.iter().fold(
                total.saturating_add(
                    rows.saturating_mul(1 + references.len() + usize::from(index == 1)),
                ),
                |count, signal| count.saturating_add(signal.data.len()),
            )
        });
    enforce_resource_limit(
        path,
        rspice_core::ResourceKind::ExternalDataValues,
        retained_values,
        limits.max_external_data_values,
    )?;
    let noise_scale = sections.get_mut(1).map(|noise| {
        noise[0]
            .x_values
            .take()
            .unwrap_or_else(|| frequency.clone())
    });
    let grids = std::iter::once(frequency).chain(noise_scale);
    ImportedSections::read(
        path,
        names,
        grids.zip(sections),
        request,
        |index, (scale, selected)| table(path, &dataset, &references, index, scale, selected),
    )
}

fn table(
    path: &Path,
    dataset: &rspice_formats::WaveformDataset,
    references: &[f64],
    index: usize,
    scale: Vec<f64>,
    selected: Vec<rspice_formats::WaveformSignal>,
) -> Result<ImportedResult, CliError> {
    let mut columns = Vec::new();
    let mut signals = selected.into_iter().peekable();
    while let Some(signal) = signals.next() {
        if let Some(name) = signal.name.strip_suffix("_RE") {
            let imaginary = signals
                .next()
                .ok_or_else(|| conversion_error(path, "missing Touchstone imaginary column"))?;
            if imaginary.name != format!("{name}_IM") {
                return Err(conversion_error(
                    path,
                    "misordered Touchstone complex columns",
                ));
            }
            columns.push(ExportColumn {
                unit: None,
                name: name.to_owned(),
                var_type: "dimensionless".to_owned(),
                data: ColumnData::Complex {
                    real: signal.data,
                    imag: imaginary.data,
                },
            });
        } else {
            columns.push(ExportColumn {
                unit: None,
                var_type: if signal.name == "Rn" {
                    "impedance"
                } else {
                    "dimensionless"
                }
                .to_owned(),
                name: signal.name,
                data: ColumnData::Real(signal.data),
            });
        }
    }
    // Scattering values depend on these references: include them in comparisons
    // and conversions, even when every coefficient happens to be identical.
    for (port, value) in references.iter().copied().enumerate() {
        columns.push(ExportColumn {
            unit: None,
            name: format!("Z0({})", port + 1),
            var_type: "impedance".to_owned(),
            data: ColumnData::Real(vec![value; scale.len()]),
        });
    }
    if index == 1 {
        let temperature = dataset
            .metadata
            .get("noise_reference_temperature_kelvin")
            .ok_or_else(|| {
                conversion_error(path, "missing Touchstone noise reference temperature")
            })?
            .parse::<f64>()
            .map_err(|error| conversion_error(path, error))?;
        columns.push(ExportColumn {
            unit: None,
            name: "noise_reference_temperature".to_owned(),
            var_type: "temperature".to_owned(),
            data: ColumnData::Real(vec![temperature; scale.len()]),
        });
    }
    let name = if index == 0 { "network" } else { "noise" };
    Ok(ExportTable {
        scale_unit: None,
        analysis: name.to_owned(),
        plot_name: format!("Touchstone {name}"),
        scale_name: "frequency".to_owned(),
        scale_type: "frequency".to_owned(),
        logarithmic: false,
        scale,
        columns,
    }
    .into())
}
