//! Results that are read as a list.

use rspice_app_state::state::AnalysisResult;
use rspice_publication::format::{Cell, Content, Data, Row, Rows, Table, TableColumn};
use rspice_results::ac_mismatch::AcMismatchEvidence;
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::dc_mismatch::DcMismatchEvidence;
use rspice_results::number_format::{fmt_column_reading, fmt_si_significant};
use rspice_results::sensitivity::SensitivityStudyEvidence;
use rspice_results_ui::sensitivity::ac_mismatch::band_label;
use rspice_results_ui::sheet_view::SheetView;
use rspice_results_ui::table::{PrintedTable, printed_operating_point};
use rspice_results_ui::waves::StripModel;
use rspice_results_ui::waves::logic::LogicLevel;

use super::curves::Column;
use super::{Drawn, Spelling, Writer, list, row};
use crate::BuildError;

/// A longer table is a file of its own, so that a page with many of them
/// opens at once.
const ROWS_IN_THE_PAGE: usize = 200;

pub(super) fn number(value: f64) -> Cell {
    if value.is_finite() {
        Cell::Number(value)
    } else {
        Cell::None(())
    }
}

pub(super) fn text_or_nothing(text: &str) -> Cell {
    match text.trim() {
        "" => Cell::None(()),
        text => Cell::Text(text.to_owned()),
    }
}

pub(super) fn words(name: &str) -> TableColumn {
    TableColumn {
        name: name.to_owned(),
        ..TableColumn::default()
    }
}

pub(super) fn numbers(name: &str, unit: &str) -> TableColumn {
    TableColumn {
        numbers: true,
        unit: unit.to_owned(),
        ..words(name)
    }
}

pub(super) fn table(
    part: &'static str,
    columns: Vec<TableColumn>,
    rows: Vec<Row>,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let rows = if rows.len() > ROWS_IN_THE_PAGE {
        Rows::File(out.packer.add_json(&rows)?)
    } else {
        Rows::Here(rows)
    };
    Ok(Drawn {
        part,
        ..Drawn::new(Content::Table(Table {
            columns,
            rows,
            sort: None,
        }))
    })
}

fn sorted_by(mut drawn: Drawn, column: u32) -> Drawn {
    if let Content::Table(table) = &mut drawn.content {
        table.sort = Some(column);
    }
    drawn
}

/// The samples behind the curves shown, one table for each x they have.
pub(super) fn samples(
    view: &SheetView,
    models: &[StripModel],
    out: &mut Writer<'_>,
) -> Result<Vec<Drawn>, BuildError> {
    let model = models
        .iter()
        .find(|model| model.analysis_index == view.analysis)
        .ok_or_else(|| BuildError::nothing("The analysis has no curves."))?;
    let mut groups: Vec<(&Column, Vec<TableColumn>, Vec<Column>)> = Vec::new();
    for trace in model
        .traces
        .iter()
        .filter(|trace| trace.visible && !trace.overlay)
    {
        if trace.x.is_empty() || trace.x.len() != trace.y.len() {
            continue;
        }
        let same = groups
            .iter()
            .position(|(x, ..)| Column::ptr_eq(x, &trace.x));
        let group = same.unwrap_or_else(|| {
            let x = numbers(&model.x_label, &model.x_unit);
            groups.push((&trace.x, vec![x], Vec::new()));
            groups.len() - 1
        });
        let (_, columns, values) = &mut groups[group];
        columns.push(numbers(
            &trace.name,
            trace.unit.as_deref().unwrap_or_default(),
        ));
        values.push(trace.y.clone());
    }
    if groups.is_empty() {
        return Err(BuildError::nothing("No curve is shown."));
    }
    groups
        .into_iter()
        .map(|(x, columns, values)| {
            let data: Data = out.columns(x, &values)?;
            Ok(Drawn::new(Content::Table(Table {
                columns,
                rows: Rows::Samples {
                    data,
                    columns: (0..values.len() as u32).collect(),
                },
                sort: None,
            })))
        })
        .collect()
}

/// The words of a table that its window writes out itself.
pub(super) fn printed(
    tables: &[(String, PrintedTable)],
    out: &mut Writer<'_>,
) -> Result<Vec<Drawn>, BuildError> {
    if tables.is_empty() {
        return Err(BuildError::nothing("The sheet lists nothing."));
    }
    tables
        .iter()
        .map(|(title, printed)| {
            let mut drawn = written_out(printed, out)?;
            if !title.trim().is_empty() {
                drawn.lists.push(list("", vec![row("Shows", title)]));
            }
            Ok(drawn)
        })
        .collect()
}

pub(super) fn operating_point(
    analysis: &AnalysisResult,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let printed = printed_operating_point(analysis)
        .ok_or_else(|| BuildError::nothing("The analysis kept no values."))?;
    written_out(&printed, out)
}

fn written_out((heads, lines): &PrintedTable, out: &mut Writer<'_>) -> Result<Drawn, BuildError> {
    let columns = heads.iter().map(|head| words(head)).collect();
    let rows = lines
        .iter()
        .map(|cells| Row {
            part: String::new(),
            cells: cells
                .iter()
                .map(|cell| match cell.parse::<f64>() {
                    Ok(value) if value.is_finite() => Cell::Sorted(cell.clone(), value),
                    _ => text_or_nothing(cell),
                })
                .collect(),
        })
        .collect();
    table("", columns, rows, out)
}

/// What the noise is made of.
pub(super) fn noise(
    analysis: &AnalysisResult,
    spelling: &Spelling,
    out: &mut Writer<'_>,
) -> Result<Option<Drawn>, BuildError> {
    let Some(summary) = analysis
        .noise_summary
        .as_ref()
        .filter(|summary| !summary.rows.is_empty())
    else {
        return Ok(None);
    };
    let columns = vec![
        words("Part"),
        words("Noise"),
        TableColumn {
            optional: true,
            ..numbers("Power", summary.power_unit())
        },
        TableColumn {
            bars: true,
            ..numbers("Share", "%")
        },
    ];
    let rows = summary.rows.iter().map(|source| {
        let part = name_of(&source.device, out);
        Row {
            cells: vec![
                Cell::Text(shown_name(&part, &source.device)),
                text_or_nothing(&source.mechanism),
                number(source.power),
                number(source.share_pct),
            ],
            part,
        }
    });
    let rows = rows.collect();
    let mut drawn = table("sources", columns, rows, out)?;
    let said = |value: f64, unit: &str| fmt_si_significant(value, unit, spelling.digits);
    let mut totals = Vec::new();
    let unit = if summary.is_timing() { "s" } else { "V" };
    totals.extend(
        summary
            .total_rms
            .map(|total| row("At the output, RMS", said(total, unit))),
    );
    totals.extend(
        summary
            .input_rms
            .map(|total| row("At the input, RMS", said(total, summary.input_rms_unit()))),
    );
    let (from, to) = summary.band;
    totals.push(row("From", said(from, "Hz")));
    totals.push(row("To", said(to, "Hz")));
    drawn.lists.push(list("", totals));
    Ok(Some(sorted_by(drawn, 3)))
}

/// How much each part's value changes the result.
pub(super) fn contributions(
    analysis: &AnalysisResult,
    spelling: &Spelling,
    out: &mut Writer<'_>,
) -> Result<Vec<Drawn>, BuildError> {
    match &analysis.result_payload {
        Some(AnalysisResultPayload::Sensitivity { output, rows, .. }) => {
            let columns = vec![
                words("Part"),
                TableColumn {
                    optional: true,
                    ..words("Value")
                },
                TableColumn {
                    bars: true,
                    ..numbers(&format!("Change of {output}, normalized"), "")
                },
                TableColumn {
                    optional: true,
                    ..numbers("Change per unit", "")
                },
            ];
            let rows = rows
                .iter()
                .map(|change| {
                    let (part, value) = of_parameter(&change.parameter, out);
                    Row {
                        cells: vec![
                            Cell::Text(change.parameter.clone()),
                            text_or_nothing(&value),
                            change.normalized.value().map_or(Cell::None(()), number),
                            change.raw.value().map_or(Cell::None(()), number),
                        ],
                        part,
                    }
                })
                .collect();
            Ok(vec![sorted_by(table("", columns, rows, out)?, 2)])
        }
        Some(AnalysisResultPayload::SensitivityStudy { evidence }) => {
            Ok(vec![study(evidence, out)?])
        }
        Some(AnalysisResultPayload::DcMismatch { evidence }) => {
            Ok(vec![mismatch(evidence, spelling, out)?])
        }
        Some(AnalysisResultPayload::AcMismatch { evidence }) => {
            let mut drawn = super::spectra::spread(evidence, out)?;
            let band = band_label(evidence, &spelling.quantities);
            drawn.lists.push(list("", vec![row("Band", band)]));
            Ok(vec![drawn, ac_contributors(evidence, out)?])
        }
        _ => Err(BuildError::nothing("The analysis kept no contributions.")),
    }
}

fn study(evidence: &SensitivityStudyEvidence, out: &mut Writer<'_>) -> Result<Drawn, BuildError> {
    let swept = evidence.frequency_at(0).is_some();
    let mut columns = vec![words("Part")];
    if swept {
        columns.push(numbers("Frequency", "Hz"));
    }
    columns.push(TableColumn {
        bars: true,
        ..numbers(&format!("Change of {}, normalized", evidence.output), "")
    });
    columns.push(TableColumn {
        optional: true,
        ..numbers("Change per unit", "")
    });
    if swept {
        columns.push(TableColumn {
            optional: true,
            ..numbers("Phase", "\u{b0}")
        });
    }
    let mut rows = Vec::new();
    for point in 0..evidence.point_count() {
        for change in &evidence.rows {
            let (part, _) = of_parameter(&change.parameter, out);
            let of = |values: &[rspice_results::sensitivity::SensitivityValue<f64>]| {
                let value = values.get(point).and_then(|value| value.value());
                value.map_or(Cell::None(()), number)
            };
            let mut cells = vec![Cell::Text(change.parameter.clone())];
            cells.extend(evidence.frequency_at(point).map(number));
            cells.push(of(&change.normalized));
            cells.push(of(&change.raw));
            if swept {
                cells.push(of(&change.phase));
            }
            rows.push(Row { part, cells });
        }
    }
    let drawn = table("", columns, rows, out)?;
    Ok(if swept { drawn } else { sorted_by(drawn, 1) })
}

fn mismatch(
    evidence: &DcMismatchEvidence,
    spelling: &Spelling,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let columns = vec![
        words("Part"),
        words("Parameter"),
        TableColumn {
            optional: true,
            ..words("Varies")
        },
        numbers("Contribution", &evidence.output_unit),
        TableColumn {
            bars: true,
            ..numbers("Share", "%")
        },
    ];
    let rows = evidence
        .contributors
        .iter()
        .map(|source| {
            let part = name_of(&source.instance, out);
            Row {
                cells: vec![
                    Cell::Text(shown_name(&part, &source.instance)),
                    text_or_nothing(&source.parameter),
                    text_or_nothing(source.scope.tag()),
                    number(source.contribution),
                    number(source.share * 100.0),
                ],
                part,
            }
        })
        .collect();
    let mut drawn = table("", columns, rows, out)?;
    let said = |value: f64| fmt_si_significant(value, &evidence.output_unit, spelling.digits);
    drawn.lists.push(list(
        &evidence.output,
        vec![
            row("Nominal value", said(evidence.nominal_value)),
            row("Standard deviation", said(evidence.sigma_total)),
            row("From mismatch", said(evidence.sigma_mismatch)),
            row("From the process", said(evidence.sigma_process)),
            row(
                format!("{} \u{3c3}", evidence.sigma_multiplier),
                said(evidence.quoted_sigma()),
            ),
        ],
    ));
    Ok(sorted_by(drawn, 4))
}

fn ac_contributors(
    evidence: &AcMismatchEvidence,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let columns = vec![
        words("Part"),
        words("Parameter"),
        TableColumn {
            optional: true,
            ..words("Varies")
        },
        TableColumn {
            bars: true,
            ..numbers("Largest share", "%")
        },
    ];
    let rows = evidence
        .contributors
        .iter()
        .map(|source| {
            let part = name_of(&source.instance, out);
            Row {
                cells: vec![
                    Cell::Text(shown_name(&part, &source.instance)),
                    text_or_nothing(&source.parameter),
                    text_or_nothing(source.scope.tag()),
                    number(source.peak_share() * 100.0),
                ],
                part,
            }
        })
        .collect();
    Ok(sorted_by(table("contributors", columns, rows, out)?, 3))
}

/// Every change of the digital and real-valued signals, and what the models
/// said while they ran.
pub(super) fn events(analysis: &AnalysisResult, out: &mut Writer<'_>) -> Result<Drawn, BuildError> {
    let mut rows = Vec::<(f64, Row)>::new();
    let mut add = |time: f64, name: &str, value: Cell| {
        rows.push((
            time,
            Row {
                part: String::new(),
                cells: vec![number(time), Cell::Text(name.to_owned()), value],
            },
        ));
    };
    if let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        real_traces,
        ..
    }) = &analysis.result_payload
    {
        for trace in digital_traces {
            let name = shown_name(&out.net_named(&trace.node_name), &trace.node_name);
            for point in trace.points.iter() {
                let level =
                    LogicLevel::from_event_code(point.value_code).unwrap_or(LogicLevel::Unknown);
                let level = level.symbol().to_ascii_lowercase();
                add(point.time_s, &name, Cell::Text(level));
            }
        }
        for trace in real_traces {
            let name = shown_name(&out.net_named(&trace.node_name), &trace.node_name);
            for point in trace.points.iter() {
                add(point.time_s, &name, number(point.value));
            }
        }
    }
    rows.sort_by(|(left, _), (right, _)| left.total_cmp(right));
    if rows.is_empty() {
        return Err(BuildError::nothing("No signal changed during the run."));
    }
    let columns = vec![numbers("Time", "s"), words("Signal"), words("Changes to")];
    let rows = rows.into_iter().map(|(_, row)| row).collect();
    table("", columns, rows, out)
}

/// The full name of the part the simulator calls `engine`, or nothing.
fn name_of(engine: &str, out: &Writer<'_>) -> String {
    out.circuit
        .part(engine)
        .map(|part| part.name.clone())
        .unwrap_or_default()
}

fn shown_name(name: &str, engine: &str) -> String {
    if name.is_empty() { engine } else { name }.to_owned()
}

/// The part that `parameter`, such as `R1` or `M1:w`, belongs to, and its
/// value when the parameter is the part's own.
fn of_parameter(parameter: &str, out: &Writer<'_>) -> (String, String) {
    let part = |engine: &str| out.circuit.part(engine);
    if let Some(part) = part(parameter) {
        return (part.name.clone(), part.value.clone());
    }
    let owner = parameter
        .rsplit_once([':', '.', '['])
        .and_then(|(engine, _)| part(engine.trim_start_matches('@')));
    let name = owner.map(|part| part.name.clone());
    (name.unwrap_or_default(), String::new())
}

pub(super) fn plain(value: f64, digits: usize) -> String {
    fmt_column_reading(value, "", digits)
}
