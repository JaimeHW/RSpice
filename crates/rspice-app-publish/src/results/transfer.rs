//! The transfer function, written on the schematic between its input and its
//! output.

use rspice_app_state::state::AnalysisResult;
use rspice_publication::format::{Cell, Content, InfoRow, OnCircuit, Row, Rows, Table};
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::number_format::fmt_column_reading;
use rspice_results_ui::transfer_function::{TransferFunctionView, gain_unit, scalar_text};
use rspice_schematic_editor::view::cross_probe::wrapped_signal_name;

use super::tables::words;
use super::{Drawn, Spelling, list, row};
use crate::BuildError;
use crate::badges::{Notes, Sheets};

pub(super) fn on_circuit(
    analysis: &AnalysisResult,
    spelling: &Spelling,
    sheets: &Sheets<'_>,
) -> Result<Drawn, BuildError> {
    let Some(AnalysisResultPayload::TransferFunction {
        input_source,
        output_expression,
        input_quantity,
        output_quantity,
        input_unit,
        output_unit,
        normalization,
        accuracy,
        gain,
        input_resistance,
        output_resistance,
        nominal_input,
        nominal_output,
    }) = &analysis.result_payload
    else {
        return Err(BuildError::nothing(
            "The analysis kept no transfer function.",
        ));
    };
    let view = TransferFunctionView {
        input_source,
        output_expression,
        input_quantity: *input_quantity,
        output_quantity: *output_quantity,
        input_unit,
        output_unit,
        normalization: *normalization,
        accuracy: *accuracy,
        gain: *gain,
        input_resistance: *input_resistance,
        output_resistance: *output_resistance,
        nominal_input: *nominal_input,
        nominal_output: *nominal_output,
    };
    let digits = spelling.digits;
    let explained = |name: &str, value: String, about: String| InfoRow {
        about,
        ..row(name, value)
    };
    let mut rows = Vec::new();
    rows.extend(gain.map(|gain| {
        explained(
            "Gain",
            scalar_text(gain, gain_unit(&view), digits),
            format!("How far {output_expression} moves for a small change of {input_source}."),
        )
    }));
    rows.extend(input_resistance.map(|resistance| {
        explained(
            "Input resistance",
            scalar_text(resistance, "\u{3a9}", digits),
            format!("What {input_source} sees."),
        )
    }));
    rows.extend(output_resistance.map(|resistance| {
        explained(
            "Output resistance",
            scalar_text(resistance, "\u{3a9}", digits),
            format!("What a load at {output_expression} sees."),
        )
    }));
    for (name, value, unit) in [
        (input_source, nominal_input, input_unit),
        (output_expression, nominal_output, output_unit),
    ] {
        rows.extend(value.map(|value| row(name, fmt_column_reading(value, unit, digits))));
    }

    let circuit = sheets.circuit;
    let source = circuit.part(input_source);
    let output = wrapped_signal_name(output_expression, 'V')
        .into_iter()
        .flat_map(|nets| nets.split(','))
        .filter_map(|net| circuit.net(net.trim()))
        .find(|net| *net != "0");
    let mut notes = Notes::default();
    if let Some(source) = source {
        notes.parts.insert(source.name.clone(), "Input".to_owned());
    }
    if let Some(output) = output {
        notes.nets.insert(output.to_owned(), "Output".to_owned());
    }
    let notes = sheets.write(&notes);
    // Without a schematic to write on, the values are a table.
    if notes.is_empty() {
        let rows = rows.into_iter().map(|row| Row {
            part: String::new(),
            cells: vec![
                Cell::Text(row.name),
                Cell::Text(row.value),
                Cell::Text(row.about),
            ],
        });
        return Ok(Drawn::new(Content::Table(Table {
            columns: vec![words("Quantity"), words("Value"), words("What it is")],
            rows: Rows::Here(rows.collect()),
            sort: None,
        })));
    }
    Ok(Drawn {
        lists: vec![list("", rows)],
        on_circuit: OnCircuit {
            notes,
            lit_parts: source.map(|part| part.name.clone()).into_iter().collect(),
            lit_nets: output.map(str::to_owned).into_iter().collect(),
            ..OnCircuit::default()
        },
        ..Drawn::new(Content::Circuit {})
    })
}
