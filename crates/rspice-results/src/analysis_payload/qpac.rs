//! Exact QPAC display traces derived from retained complex MNA responses.
use super::*;
use rspice_core::engine::{QpacAnalysisResult, QpacInputQuantity, QpacOutput, QpacResultMetadata};

type Trace = (String, &'static str, Vec<rspice_core::Complex64>);

impl AnalysisResultPayload {
    /// The traces a QPAC run plots against its probe offsets.
    ///
    /// A run that names an output lists every node and branch at its output
    /// tuple, `V(n) [k=[1, -1]]`, then the output itself and its transfer. A
    /// run that names none lists every node and branch at every sideband
    /// tuple it reports, `V(n)[sb=(1,-1)]`, as the result document names them.
    pub fn qpac_display_traces(result: &QpacAnalysisResult) -> Result<Vec<Trace>, String> {
        let grid = result
            .validate_retained_payload_with_abort(
                &rspice_core::ResourceLimits::default(),
                &rspice_core::NoAbort,
            )
            .map_err(|e| e.to_string())?;
        let metadata = &result.metadata;
        let drive = metadata.drive();
        let row_name = |row: usize| {
            if row < metadata.node_names.len() {
                (format!("V({})", metadata.node_names[row]), "V")
            } else {
                (
                    format!(
                        "I({})",
                        metadata.branch_names[row - metadata.node_names.len()]
                    ),
                    "A",
                )
            }
        };
        let rows = metadata.node_names.len() + metadata.branch_names.len();
        let at_tuple = |row: usize, index: usize| -> Result<Vec<_>, String> {
            let values: Vec<_> = result
                .unit_solutions
                .iter()
                .map(|s| s.spectra[row][index] * drive)
                .collect();
            if values
                .iter()
                .any(|v| !v.re.is_finite() || !v.im.is_finite() || !v.norm().is_finite())
            {
                return Err("QPAC displayed response overflowed at the authored drive".into());
            }
            Ok(values)
        };
        let QpacOutput::Named {
            node,
            reference,
            lattice: tuple,
        } = &metadata.request.output
        else {
            let mut traces = Vec::new();
            for index in metadata.sideband_tuples() {
                for row in 0..rows {
                    let (name, unit) = row_name(row);
                    traces.push((
                        QpacResultMetadata::sideband_name(&name, &metadata.tuples[index]),
                        unit,
                        at_tuple(row, index)?,
                    ));
                }
            }
            return Ok(traces);
        };
        let index = grid.index_of(tuple).expect("validated QPAC tuple");
        let suffix = format!(" [k={tuple:?}]");
        let mut traces = Vec::new();
        for row in 0..rows {
            let (name, unit) = row_name(row);
            traces.push((format!("{name}{suffix}"), unit, at_tuple(row, index)?));
        }
        let output = format!("V({node},{reference})");
        let (input_unit, gain_unit) = match metadata.input_quantity {
            QpacInputQuantity::Voltage => ("V", "1"),
            QpacInputQuantity::Current => ("I", "Ω"),
        };
        traces.push((
            format!("{output}{suffix}"),
            "V",
            result.output_response.clone(),
        ));
        traces.push((
            format!(
                "H({output}/{input_unit}({})) [in={:?}; out={tuple:?}]",
                metadata.request.input_source, metadata.request.input_lattice
            ),
            gain_unit,
            result.output_transfer.clone(),
        ));
        if traces
            .iter()
            .flat_map(|(_, _, values)| values)
            .any(|v| !v.norm().is_finite())
        {
            return Err("QPAC displayed magnitude overflowed".into());
        }
        Ok(traces)
    }
}
