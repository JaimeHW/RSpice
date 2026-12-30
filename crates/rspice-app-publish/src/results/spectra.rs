//! Graphs whose curves are worked out from a result rather than kept with it:
//! spectra, phase noise, distributions, sweeps and an optimizer's history.

use rspice_app_state::state::AnalysisResult;
use rspice_publication::format::{
    Bars, Content, Level, Mark, Rows, Run, Strip, Strips, Table, TableColumn, Trace, TraceStyle,
};
use rspice_results::harmonic_spectrum::settings::CoefficientSettings;
use rspice_results::number_format::{fmt_column_reading, fmt_si_significant};
use rspice_results::optimization::history::OptimizationIndices;
use rspice_results::plot_axis::XScale;
use rspice_results::result_presentation::ResultViewer;
use rspice_results::sweep_table::{SweepTable, SweptValue};
use rspice_results::visualization_document::SignalForm;
use rspice_results_ui::fft::FftState;
use rspice_results_ui::fft::view::build_model;
use rspice_results_ui::harmonic_balance::HarmonicBalanceModel;
use rspice_results_ui::harmonic_balance::sheet::{SpectrumStrip, drawn_strips};
use rspice_results_ui::histogram::view::{bin_width, normal_fit_curve};
use rspice_results_ui::phase_noise::{PhaseNoiseSettings, spot_tag};
use rspice_results_ui::sheet_view::{HistogramSheet, PhaseNoiseCurve, SheetView};
use rspice_results_ui::sweep::DrawnSweep;
use rspice_ui_kit::tokens::Tokens;

use super::curves::{Column, Picture, Sheaves, axis, colour};
use super::strips::{empty_strip, scale};
use super::{Drawn, Spelling, Writer, ink, list, row};
use crate::BuildError;

/// One graph whose curves are held already.
struct Graph {
    data: Sheaves,
    picture: Picture,
    scale: XScale,
}

impl Graph {
    fn new(scale: XScale) -> Self {
        Self {
            data: Sheaves::default(),
            picture: Picture::default(),
            scale,
        }
    }

    fn trace(
        &mut self,
        name: impl Into<String>,
        colour: rspice_publication::format::Colour,
        style: TraceStyle,
        x: &Column,
        y: &Column,
    ) -> Option<Trace> {
        let (data, y_column) = self.data.add(x, y)?;
        self.picture.line(colour, x, y, self.scale);
        Some(Trace {
            name: name.into(),
            net: String::new(),
            colour,
            dash: Vec::new(),
            style,
            runs: vec![Run {
                name: String::new(),
                data,
                y: y_column,
            }],
        })
    }

    async fn finish(
        self,
        x: rspice_publication::format::Axis,
        strips: Vec<Strip>,
        out: &mut Writer<'_>,
    ) -> Result<Drawn, BuildError> {
        let data = self.data.write(out).await?;
        Ok(Drawn {
            picture: self.picture.draw(),
            ..Drawn::new(Content::Strips(Strips {
                x,
                strips,
                data,
                cursors: None,
                network: None,
            }))
        })
    }
}

fn held(samples: &[f64]) -> Column {
    samples.to_vec().into()
}

fn mark((x, y, text): (f64, f64, String)) -> Mark {
    Mark {
        at: [x, y],
        text,
        value: None,
    }
}

/// The least and greatest of the levels whose frequency is in `span`.
fn levels_within(x: &[f64], y: &[f64], span: (f64, f64)) -> Option<(f64, f64)> {
    x.iter()
        .zip(y)
        .filter(|(x, y)| (span.0..=span.1).contains(*x) && y.is_finite())
        .fold(None, |range: Option<(f64, f64)>, (_, y)| {
            let (low, high) = range.unwrap_or((*y, *y));
            Some((low.min(*y), high.max(*y)))
        })
}

pub(super) async fn spectrum(
    view: &SheetView,
    fft: &FftState,
    spelling: &Spelling,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let model = build_model(fft, &mut None)
        .ok_or_else(|| BuildError::nothing("The spectrum has not been taken."))?;
    let log = scale(fft.log_frequency);
    let shown = view.session.plot_view(ResultViewer::Fft, 0);
    let opening = model
        .opening_span(fft.log_frequency)
        .ok_or_else(|| BuildError::nothing("The spectrum has no frequency above zero."))?;
    let levels = levels_within(&model.frequency, &model.level, opening)
        .ok_or_else(|| BuildError::nothing("The signal is zero throughout."))?;
    let mut graph = Graph::new(log);
    let trace = graph
        .trace(
            &model.source,
            ink(0),
            TraceStyle::Line,
            &held(&model.frequency),
            &held(&model.level),
        )
        .map(|trace| Trace {
            net: out.net_of(&model.source),
            ..trace
        });
    let strip = Strip {
        y: axis(
            "",
            model.level_unit(),
            XScale::Linear,
            shown.y.or_else(|| Some(model.opening_levels(levels))),
        ),
        traces: trace.into_iter().collect(),
        marks: model.tags(spelling.digits).into_iter().map(mark).collect(),
        ..empty_strip()
    };
    let x = axis("Frequency", "Hz", log, shown.x.or(Some(opening)));
    graph.finish(x, vec![strip], out).await
}

pub(super) async fn coefficients(
    view: &SheetView,
    model: &HarmonicBalanceModel,
    settings: &CoefficientSettings,
    out: &mut Writer<'_>,
) -> Result<Vec<Drawn>, BuildError> {
    // The waveform has time under it and the lines have frequency, so they
    // are two figures.
    let (waveforms, lines): (Vec<_>, Vec<_>) = drawn_strips(model, settings)
        .into_iter()
        .enumerate()
        .partition(|(_, strip)| strip.form == SignalForm::Value);
    let mut figures = Vec::new();
    for (strips, part, name, unit) in [
        (lines, "", "Frequency", "Hz"),
        (waveforms, "waveform", "Time", "s"),
    ] {
        if strips.is_empty() {
            continue;
        }
        let x = strips.iter().find_map(|(index, _)| {
            view.session
                .plot_view(ResultViewer::HarmonicBalance, *index)
                .x
        });
        let mut graph = Graph::new(XScale::Linear);
        let strips = strips
            .iter()
            .map(|(index, strip)| {
                let shown = view
                    .session
                    .plot_view(ResultViewer::HarmonicBalance, *index);
                coefficient_strip(strip, shown.y, &mut graph, out)
            })
            .collect();
        figures.push(Drawn {
            part,
            ..graph
                .finish(axis(name, unit, XScale::Linear, x), strips, out)
                .await?
        });
    }
    Ok(figures)
}

fn coefficient_strip(
    strip: &SpectrumStrip,
    shown: Option<(f64, f64)>,
    graph: &mut Graph,
    out: &Writer<'_>,
) -> Strip {
    let style = if strip.form == SignalForm::Value {
        TraceStyle::Line
    } else {
        TraceStyle::Stems
    };
    let name = if strip.form == SignalForm::Phase {
        "Phase"
    } else {
        ""
    };
    let range = shown.or_else(|| (strip.form == SignalForm::Phase).then_some((-180.0, 180.0)));
    Strip {
        y: axis(name, &strip.unit, XScale::Linear, range),
        traces: strip
            .curves
            .iter()
            .filter_map(|curve| {
                let trace = graph.trace(
                    &curve.name,
                    colour(curve.color),
                    style,
                    &held(&curve.x),
                    &held(&curve.y),
                )?;
                Some(Trace {
                    net: out.net_of(&curve.name),
                    ..trace
                })
            })
            .collect(),
        ..empty_strip()
    }
}

pub(super) async fn phase_noise(
    view: &SheetView,
    curves: &[PhaseNoiseCurve],
    settings: &PhaseNoiseSettings,
    spelling: &Spelling,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let shown = view.session.plot_view(ResultViewer::PhaseNoise, 0);
    let mut graph = Graph::new(XScale::Log10);
    let mut marks = Vec::new();
    let mut traces = Vec::new();
    for (index, curve) in curves.iter().enumerate() {
        let (offset, level) = (&*curve.offset_hz, &*curve.level_dbc_per_hz);
        traces.extend(graph.trace(
            &curve.label,
            ink(index),
            TraceStyle::Line,
            &held(offset),
            &held(level),
        ));
        marks.extend(settings.spots.iter().filter_map(|spot| {
            let (at, text) = spot_tag(offset, level, *spot, &spelling.quantities, spelling.digits)?;
            Some(mark((*spot, at, text)))
        }));
    }
    let carriers = curves.iter().map(|curve| {
        let hertz = fmt_si_significant(curve.carrier_frequency_hz, "Hz", spelling.digits);
        row(&curve.label, format!("Carrier at {hertz}"))
    });
    let carriers = list("", carriers.collect());
    let strip = Strip {
        y: axis("Phase noise", "dBc/Hz", XScale::Linear, shown.y),
        traces,
        marks,
        ..empty_strip()
    };
    let x = axis("Offset from the carrier", "Hz", XScale::Log10, shown.x);
    let mut drawn = graph.finish(x, vec![strip], out).await?;
    drawn.lists.push(carriers);
    Ok(drawn)
}

pub(super) async fn histogram(
    view: &SheetView,
    sheet: &HistogramSheet,
    spelling: &Spelling,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let shown = view.session.plot_view(ResultViewer::Hist, 0);
    let (histogram, display, unit) = (&*sheet.histogram, &*sheet.display, &*sheet.unit);
    let digits = spelling.digits;
    let limits = sheet.limits.as_ref();
    let limits = limits.map_or([None, None], |limits| [limits.lower, limits.upper]);
    let mut graph = Graph::new(XScale::Linear);
    let mut strip = Strip {
        y: axis(
            display.mode.label(),
            &display.mode.ordinate_unit(unit),
            XScale::Linear,
            shown.y,
        ),
        from_zero: true,
        ..empty_strip()
    };
    let width = bin_width(histogram);
    let (first, last) = match (histogram.bins.first(), histogram.bins.last()) {
        (Some(first), Some(last)) => (first.lower, last.upper),
        _ => (histogram.data_min, histogram.data_max),
    };
    if let Some(cdf) = &display.cdf {
        strip.traces.extend(graph.trace(
            &histogram.name,
            ink(0),
            TraceStyle::Line,
            &held(&cdf.x),
            &held(&cdf.y),
        ));
    } else {
        let bars = histogram.bins.iter().zip(&display.ordinates);
        let bars: Vec<[f64; 3]> = bars
            .map(|(bin, height)| [bin.lower, bin.upper, *height])
            .filter(|bar| bar.iter().all(|value| value.is_finite()))
            .collect();
        let outline = bars
            .iter()
            .flat_map(|[from, to, height]| {
                [[*from, 0.0], [*from, *height], [*to, *height], [*to, 0.0]]
            })
            .collect();
        graph.picture.points(ink(0), outline);
        strip.bars = Some(Bars {
            colour: ink(0),
            bars,
            limits: limits.into_iter().flatten().collect(),
        });
    }
    let fit = sheet
        .moments
        .filter(|_| sheet.normal_fit)
        .and_then(|moments| normal_fit_curve(moments, display.mode, width, (first, last)));
    if let Some((x, y)) = fit {
        let text = colour(Tokens::default().color.text);
        strip.traces.extend(graph.trace(
            "Normal distribution",
            text,
            TraceStyle::Line,
            &x.into(),
            &y.into(),
        ));
    }
    let said = |value: f64| fmt_si_significant(value, unit, digits);
    let mut rows = vec![row("Samples", histogram.total_count.to_string())];
    if let Some(method) = &sheet.method {
        let runs = format!("{} of {}", method.runs_completed, method.runs_requested);
        rows.push(row("Runs completed", runs));
    }
    if let Some(moments) = &sheet.moments {
        rows.push(row("Mean", said(moments.mean)));
        rows.push(row("Standard deviation", said(moments.std_dev)));
        rows.push(row("Lowest", said(moments.min)));
        rows.push(row("Highest", said(moments.max)));
    }
    for (name, limit) in ["Lower limit", "Upper limit"].into_iter().zip(limits) {
        rows.extend(limit.map(|limit| row(name, said(limit))));
    }
    if let Some(count) = &sheet.yield_count {
        let passing = format!("{} of {}", count.passing, count.total);
        rows.push(row("Within the limits", passing));
    }
    let x = axis(&histogram.name, unit, XScale::Linear, shown.x);
    let mut drawn = graph.finish(x, vec![strip], out).await?;
    drawn.lists.push(list("", rows));
    Ok(drawn)
}

pub(super) async fn sweep(
    view: &SheetView,
    table: &SweepTable,
    values: &[Option<f64>],
    out: &mut Writer<'_>,
) -> Result<Vec<Drawn>, BuildError> {
    let mut figures = Vec::new();
    if let Some(sweep) = DrawnSweep::of(table, values, &view.session.sweep) {
        let shown = view.session.plot_view(ResultViewer::Sweep, 0);
        let log = scale(sweep.logarithmic);
        let mut graph = Graph::new(log);
        let mut traces = Vec::new();
        for (curve, (x, y)) in sweep.curves.iter().zip(&sweep.points) {
            let name = if curve.label.is_empty() {
                &sweep.head
            } else {
                &curve.label
            };
            let style = if x.len() > 1 {
                TraceStyle::Line
            } else {
                TraceStyle::Dots
            };
            let colour = ink(curve.levels.first().copied().unwrap_or(0));
            let trace = graph.trace(name, colour, style, &held(x), &held(y));
            traces.extend(trace.map(|trace| Trace {
                dash: DASHES[curve.levels.get(1).copied().unwrap_or(0) % DASHES.len()].to_vec(),
                ..trace
            }));
        }
        let strip = Strip {
            y: axis(&sweep.head, &sweep.output.unit, XScale::Linear, shown.y),
            traces,
            ..empty_strip()
        };
        let x = axis(&sweep.x.name, &sweep.x.unit, log, shown.x);
        figures.push(graph.finish(x, vec![strip], out).await?);
    }
    figures.push(swept_values(table, values, view, out)?);
    Ok(figures)
}

/// What tells the curves of a second swept quantity apart.
const DASHES: [&[u8]; 4] = [&[], &[6, 4], &[2, 3], &[7, 3, 2, 3]];

/// Every point of the family with its value.
fn swept_values(
    table: &SweepTable,
    values: &[Option<f64>],
    view: &SheetView,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    use rspice_publication::format::{Cell, Row};
    let head = DrawnSweep::of(table, values, &view.session.sweep)
        .map(|sweep| (sweep.head, sweep.output.unit.clone()))
        .or_else(|| {
            let output = table.outputs.first()?;
            Some((output.name.clone(), output.unit.clone()))
        });
    let (name, unit) =
        head.ok_or_else(|| BuildError::nothing("No value was measured at the points."))?;
    let mut columns: Vec<TableColumn> = table
        .axes
        .iter()
        .map(|axis| TableColumn {
            name: axis.name.clone(),
            unit: axis.unit.clone(),
            numbers: axis.is_numeric(),
            ..TableColumn::default()
        })
        .collect();
    columns.push(TableColumn {
        name,
        unit,
        numbers: true,
        ..TableColumn::default()
    });
    let rows = values.iter().enumerate().map(|(index, value)| {
        let swept = table.axes.iter().map(|axis| match axis.values.get(index) {
            Some(SweptValue::Number(value)) => super::tables::number(*value),
            Some(SweptValue::Text(text)) => Cell::Text(text.clone()),
            None => Cell::None(()),
        });
        let value = value.map_or(Cell::None(()), super::tables::number);
        Row {
            part: String::new(),
            cells: swept.chain([value]).collect(),
        }
    });
    super::tables::table("points", columns, rows.collect(), out)
}

pub(super) async fn optimization(
    analysis: &AnalysisResult,
    out: &mut Writer<'_>,
) -> Result<Vec<Drawn>, BuildError> {
    let view = OptimizationIndices::locate(analysis, true)
        .and_then(|indices| indices.view(analysis))
        .ok_or_else(|| BuildError::nothing("The run kept no history of its candidates."))?;
    let iterations = held(view.iterations);
    let histories: Vec<(&str, &str, &Column)> = std::iter::once(("Cost", "", &view.cost.y))
        .chain(
            view.variables
                .iter()
                .chain(&view.goals)
                .map(|(name, wave)| (*name, wave.unit.as_deref().unwrap_or_default(), &wave.y)),
        )
        .collect();
    let mut graph = Graph::new(XScale::Linear);
    let best = view.best_index;
    let strips = histories
        .iter()
        .enumerate()
        .map(|(index, (name, unit, values))| Strip {
            y: axis(name, unit, XScale::Linear, None),
            traces: graph
                .trace(*name, ink(index), TraceStyle::Line, &iterations, values)
                .into_iter()
                .collect(),
            marks: iterations
                .sample(best)
                .zip(values.sample(best))
                .map(|(x, y)| mark((x, y, "Best".to_owned())))
                .into_iter()
                .collect(),
            ..empty_strip()
        })
        .collect();
    let mut drawn = graph
        .finish(axis("Iteration", "", XScale::Linear, None), strips, out)
        .await?;
    drawn.lists.push(list(
        "",
        vec![
            row("Iterations", view.iterations.len().to_string()),
            row(
                "Ended",
                if view.converged {
                    "Converged"
                } else {
                    "Stopped before it converged"
                },
            ),
            row("Best cost", fmt_column_reading(view.best_cost, "", 6)),
        ],
    ));
    let columns: Vec<Column> = histories.iter().map(|(_, _, y)| (*y).clone()).collect();
    let data = out.columns(&iterations, &columns).await?;
    let heads = std::iter::once(("Iteration", ""))
        .chain(histories.iter().map(|(name, unit, _)| (*name, *unit)));
    let candidates = Table {
        columns: heads
            .map(|(name, unit)| TableColumn {
                name: name.to_owned(),
                unit: unit.to_owned(),
                numbers: true,
                ..TableColumn::default()
            })
            .collect(),
        rows: Rows::Samples {
            data,
            columns: (0..columns.len() as u32).collect(),
        },
        sort: None,
    };
    Ok(vec![
        drawn,
        Drawn {
            part: "candidates",
            ..Drawn::new(Content::Table(candidates))
        },
    ])
}

/// The error rate of an eye against where it is sampled.
pub(super) async fn bathtub(
    drawn: rspice_results_ui::eye_diagram::view::DrawnBathtub,
    rate: f64,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let mut graph = Graph::new(XScale::Linear);
    let (measured_x, measured_y) = drawn.measured;
    let (fitted_x, fitted_y) = drawn.fitted;
    let traces = [
        graph.trace(
            "Fitted",
            ink(1),
            TraceStyle::Line,
            &fitted_x.into(),
            &fitted_y.into(),
        ),
        graph.trace(
            "Counted",
            ink(0),
            TraceStyle::Dots,
            &measured_x.into(),
            &measured_y.into(),
        ),
    ];
    let strip = Strip {
        y: axis("Error rate", "", XScale::Log10, Some((drawn.floor, 1.0))),
        traces: traces.into_iter().flatten().collect(),
        levels: vec![Level {
            at: rate,
            text: format!("{rate:e}"),
        }],
        ..empty_strip()
    };
    let x = axis("Sampled at", "UI", XScale::Linear, Some((0.0, 1.0)));
    Ok(Drawn {
        part: "bathtub",
        ..graph.finish(x, vec![strip], out).await?
    })
}

/// The spread of an AC response over its band.
pub(super) async fn spread(
    evidence: &rspice_results::ac_mismatch::AcMismatchEvidence,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let log = scale(
        evidence
            .frequencies
            .first()
            .is_some_and(|first| *first > 0.0),
    );
    let mut graph = Graph::new(log);
    let trace = graph.trace(
        format!("Standard deviation of {}", evidence.output),
        ink(0),
        TraceStyle::Line,
        &held(&evidence.frequencies),
        &held(&evidence.sigma_deviation),
    );
    let strip = Strip {
        y: axis("\u{3c3}", &evidence.output_unit, XScale::Linear, None),
        from_zero: true,
        traces: trace.into_iter().collect(),
        ..empty_strip()
    };
    graph
        .finish(axis("Frequency", "Hz", log, None), vec![strip], out)
        .await
}
