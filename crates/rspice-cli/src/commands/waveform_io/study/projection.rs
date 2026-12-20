//! One sampled table per representable task. Native event histories, checks,
//! checkpoints and noise summaries stay in the retained study document.
use super::super::{ColumnData, ExportColumn, signal_var_type, validate_table_shape};
use super::{CliError, ExportTable, Path, ResourceLimits, Task, conversion_error};
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::dc_sweep::DcSweepFamily;
use rspice_results::waveform::{RetainedWaveform, WaveformValues};

impl Task {
    pub(in crate::commands) fn table(
        &self,
        path: &Path,
        limits: ResourceLimits,
    ) -> Result<Option<ExportTable>, CliError> {
        let a = &self.analysis;
        if !a.success || self.has_parameter_axis {
            return Ok(None);
        }
        let (analysis, plot, scale_name, scale_type, scale_unit) = match a.analysis_type {
            AnalysisType::DcOp => ("dc_op", "DC Operating Point", "point", "index", None),
            AnalysisType::Transient => {
                ("transient", "Transient Analysis", "time", "time", Some("s"))
            }
            AnalysisType::Ac => ("ac", "AC Analysis", "frequency", "frequency", Some("Hz")),
            AnalysisType::Noise => (
                "noise",
                "Noise Spectral Density",
                "frequency",
                "frequency",
                Some("Hz"),
            ),
            AnalysisType::DcSweep => {
                let Some(AnalysisResultPayload::DcSweep { evidence }) = a.result_payload.as_ref()
                else {
                    return Ok(None);
                };
                if !matches!(evidence.family, DcSweepFamily::Single) {
                    return Ok(None);
                }
                let (kind, unit) = match evidence.source.as_bytes().first() {
                    Some(b'V' | b'v') => ("voltage", Some("V")),
                    Some(b'I' | b'i') => ("current", Some("A")),
                    _ => ("value", None),
                };
                (
                    "dc_sweep",
                    "DC transfer characteristic",
                    evidence.source.as_str(),
                    kind,
                    unit,
                )
            }
            _ => return Ok(None),
        };
        let (scale, columns) = if a.analysis_type == AnalysisType::DcOp {
            let Some(dc) = &a.dc_op else { return Ok(None) };
            let columns = dc
                .node_voltages
                .iter()
                .chain(&dc.branch_currents)
                .chain(&dc.power_dissipation)
                .map(|p| ExportColumn {
                    name: p.name.clone(),
                    unit: Some(p.unit.clone()),
                    var_type: signal_var_type(&p.name),
                    data: ColumnData::Real(vec![p.value]),
                })
                .collect::<Vec<_>>();
            (vec![0.0], columns)
        } else {
            let Some(first) = a.waveforms.first() else {
                return Ok(None);
            };
            if a.waveforms.iter().any(|w| w.x != first.x) {
                return Err(conversion_error(
                    path,
                    format!("task '{}' has multiple sample grids", self.id),
                ));
            }
            let scale = read(path, &first.x)?;
            let columns = a
                .waveforms
                .iter()
                .map(|w| column(path, w))
                .collect::<Result<Vec<_>, _>>()?;
            (scale, columns)
        };
        if columns.is_empty() {
            return Ok(None);
        }
        let table = validate_table_shape(
            path,
            ExportTable {
                analysis: analysis.into(),
                plot_name: plot.into(),
                scale_name: scale_name.into(),
                scale_unit: scale_unit.map(String::from),
                scale_type: scale_type.into(),
                logarithmic: self.logarithmic,
                scale,
                columns,
            },
            limits,
        )?;
        crate::commands::convert::refuse_what_readers_refuse(path, &table, false)?;
        Ok(Some(table))
    }
}

fn read(path: &Path, values: &WaveformValues) -> Result<Vec<f64>, CliError> {
    values
        .read_whole()
        .map(|v| v.into_owned())
        .map_err(|e| conversion_error(path, e))
}

fn column(path: &Path, w: &RetainedWaveform) -> Result<ExportColumn, CliError> {
    // An unavailable sample is a gap. Infinities fail validation.
    let nullable = |values: Vec<f64>| {
        values
            .into_iter()
            .map(|v| (!v.is_nan()).then_some(v))
            .collect()
    };
    let (name, data) = if let Some(c) = &w.complex {
        // A display magnitude carries the exact components of the source.
        let real = read(path, &c.real)?;
        let imag = read(path, &c.imag)?;
        let data = if real.iter().chain(&imag).any(|v| v.is_nan()) {
            ColumnData::optional_complex_parts(nullable(real), nullable(imag))
                .map_err(|e| conversion_error(path, e))?
        } else {
            ColumnData::Complex { real, imag }
        };
        (&c.source_name, data)
    } else {
        let values = read(path, &w.y)?;
        let data = if values.iter().any(|v| v.is_nan()) {
            ColumnData::NullableReal(nullable(values))
        } else {
            ColumnData::Real(values)
        };
        (&w.name, data)
    };
    // Retained transient node traces have bare names. Use the same probe
    // spelling as direct CLI tables, so a bare alias still resolves too.
    let label = if w.unit.as_deref() == Some("V") && !name.contains('(') {
        format!("V({name})")
    } else {
        name.clone()
    };
    Ok(ExportColumn {
        var_type: signal_var_type(&label),
        name: label,
        unit: w.unit.clone(),
        data,
    })
}
