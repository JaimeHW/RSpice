//! Waveforms, frequency responses and digital signals: graphs above each
//! other that share their x axis.

use std::collections::HashMap;

use rspice_app_state::state::AnalysisResult;
use rspice_publication::format::{
    Colour, Content, Data, Events, Lane, Mark, Network, NetworkParameter, Run, Strip, Strips,
    Trace, TraceStyle as Style,
};
use rspice_results::analysis_type::AnalysisType;
use rspice_results::plot_axis::XScale;
use rspice_results::result_presentation::ResultViewer;
use rspice_results::sampling::{SampleInterpolation, sample_at_with};
use rspice_results::visualization_document::{TraceDash, TraceDraw, TraceStyle};
use rspice_results_ui::derived::DerivedSeries;
use rspice_results_ui::presentation::PlotView;
use rspice_results_ui::session::ResultViewerState;
use rspice_results_ui::sheet_view::SheetView;
use rspice_results_ui::waves::cursor_values::marker_position;
use rspice_results_ui::waves::dock::marker_label;
use rspice_results_ui::waves::lanes::{
    BusReader, lane_rows, lane_specs, lanes_over, user_bus_lanes,
};
use rspice_results_ui::waves::logic::{LaneRow, LogicLevel};
use rspice_results_ui::waves::pane::ResolvedExpr;
use rspice_results_ui::waves::stack::pane_log_y;
use rspice_results_ui::waves::{
    SHARED_X_SLOT, StripModel, StripTrace, TraceKind, UnitPane, anchor_key,
};
use rspice_schematic_editor::view::cross_probe::wrapped_signal_name;

use super::curves::{Picture, Sheaves, axis, colour};
use super::{Drawn, Writer};
use crate::BuildError;

/// The curves of the analysis `view` shows, among those of its run.
pub(super) fn shown_model<'a>(
    view: &SheetView,
    models: &'a [StripModel],
) -> Option<&'a StripModel> {
    (models.iter()).find(|model| model.analysis_index == view.analysis)
}

/// The graphs of the analysis `view` shows.
pub(super) async fn strips(
    view: &SheetView,
    models: &[StripModel],
    expressions: &[ResolvedExpr],
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let model = shown_model(view, models)
        .ok_or_else(|| BuildError::nothing("The analysis has no curves."))?;
    let session = &*view.session;
    let shown = |slot: usize| -> PlotView {
        session.analysis_plot_view_pane(ResultViewer::Waves, model.analysis_key, slot)
    };
    let mut writing = Writing {
        session,
        expressions,
        model,
        out,
        data: Sheaves::default(),
        picture: Picture::default(),
    };
    let mut strips = Vec::new();
    let lanes = writing.lanes()?;
    if !lanes.is_empty() {
        strips.push(Strip {
            height: (lanes.len() as f32 * 0.16).clamp(0.3, 3.0),
            lanes,
            ..empty_strip()
        });
    }
    for pane in model.unit_panes() {
        let log = pane_log_y(session, model, &pane);
        let mut strip = writing.strip(&pane.traces, &pane.expressions);
        strip.y = axis(
            writing.quantity(&pane.traces),
            pane.axis_unit(),
            scale(log),
            shown(pane.slot).y,
        );
        strip.height = if pane.weight > 0.0 { pane.weight } else { 1.0 };
        strip.marks = writing.marks(&pane);
        strips.push(strip);
        // A second axis is a graph of its own here: one graph has one axis.
        for second in &pane.secondary {
            let mut strip = writing.strip(&second.traces, &second.expressions);
            strip.y = axis(
                writing.quantity(&second.traces),
                second.unit,
                XScale::Linear,
                shown(second.slot).y,
            );
            strips.push(strip);
        }
    }
    strips.retain(|strip| !strip.traces.is_empty() || !strip.lanes.is_empty());
    if strips.is_empty() {
        return Err(BuildError::nothing("No curve is shown."));
    }
    let on_this_strip = session
        .cursor_strip
        .is_none_or(|strip| strip == model.analysis_index);
    let cursors = match (session.cursors.a, session.cursors.b) {
        (Some(a), Some(b)) if on_this_strip => Some([a, b]),
        _ => None,
    };
    let Writing { data, picture, .. } = writing;
    Ok(Drawn {
        picture: picture.draw(),
        ..Drawn::new(Content::Strips(Strips {
            x: axis(
                match model.x_label.as_str() {
                    "t" => "Time",
                    "f" => "Frequency",
                    "x" => "",
                    name => name,
                },
                &model.x_unit,
                model.x_scale,
                shown(SHARED_X_SLOT).x,
            ),
            strips,
            data: data.write(out).await?,
            cursors,
            network: None,
        }))
    })
}

pub(super) fn empty_strip() -> Strip {
    Strip {
        y: Default::default(),
        height: 1.0,
        from_zero: false,
        traces: Vec::new(),
        lanes: Vec::new(),
        bars: None,
        levels: Vec::new(),
        marks: Vec::new(),
    }
}

pub(super) fn scale(log: bool) -> XScale {
    if log { XScale::Log10 } else { XScale::Linear }
}

struct Writing<'a, 'w> {
    session: &'a ResultViewerState,
    expressions: &'a [ResolvedExpr],
    model: &'a StripModel,
    out: &'a mut Writer<'w>,
    data: Sheaves,
    picture: Picture,
}

impl Writing<'_, '_> {
    /// What the curves of a graph are, where their unit alone does not say
    /// it: decibels are a gain when each is the voltage of a net.
    fn quantity(&self, traces: &[usize]) -> &'static str {
        let mut traces = traces
            .iter()
            .filter_map(|index| self.model.traces.get(*index))
            .filter(|trace| trace.visible && !trace.overlay);
        let Some(first) = traces.next() else {
            return "";
        };
        let is_voltage = |trace: &StripTrace| {
            wrapped_signal_name(trace.source_waveform_name.trim(), 'V').is_some()
        };
        match first.kind {
            TraceKind::GroupDelay => "Group delay",
            TraceKind::PhaseDeg => "Phase",
            TraceKind::MagnitudeDb if is_voltage(first) && traces.all(is_voltage) => "Gain",
            TraceKind::MagnitudeDb => "Magnitude",
            _ if self.model.analysis_type == AnalysisType::Stb
                && self.model.trace_unit(first) == "dB" =>
            {
                "Loop gain"
            }
            // A time against a frequency is a delay.
            _ if self.model.x_unit == "Hz" && self.model.trace_unit(first) == "s" => "Group delay",
            _ => "",
        }
    }

    fn strip(&mut self, traces: &[usize], expressions: &[usize]) -> Strip {
        let mut drawn = Vec::<Trace>::new();
        // The runs of a stepped signal are one trace.
        let mut families = HashMap::<(&str, TraceKind), usize>::new();
        for index in traces {
            let Some(trace) = self.model.traces.get(*index) else {
                continue;
            };
            // A curve of another run is that run's own result.
            if !trace.visible || trace.overlay {
                continue;
            }
            let Some((data, y)) = self.data.add(&trace.x, &trace.y) else {
                continue;
            };
            let run = Run {
                name: run_name(trace).to_owned(),
                data,
                y,
            };
            if trace.family_group_ordinal.is_some() {
                if let Some(family) = families.get(&(trace.base_name.as_str(), trace.kind)) {
                    drawn[*family].runs.push(run);
                    continue;
                }
                families.insert((&trace.base_name, trace.kind), drawn.len());
            }
            let ink = match trace.family_group_ordinal {
                Some(_) => trace.signal_color,
                None => trace.color,
            };
            self.picture
                .line(colour(ink), &trace.x, &trace.y, self.model.x_scale);
            drawn.push(Trace {
                name: match trace.family_group_ordinal {
                    Some(_) => trace.base_name.clone(),
                    None => trace.name.clone(),
                },
                net: self.out.net_of(&trace.source_waveform_name),
                colour: colour(ink),
                dash: dash(&trace.style),
                style: style(&trace.style),
                runs: vec![run],
            });
        }
        let mut routed = HashMap::<usize, usize>::new();
        for expression in self.expressions {
            if !expressions.contains(&expression.slot) {
                continue;
            }
            let Some((data, y)) = self.data.add(&expression.x, &expression.y) else {
                continue;
            };
            let member = expression.family_style.is_some();
            let (name, run) = match expression.label.rsplit_once(" \u{b7} ") {
                Some((name, run)) if member => (name.to_owned(), run.to_owned()),
                _ => (expression.label.clone(), String::new()),
            };
            let run = Run { name: run, data, y };
            if let Some(trace) = routed.get(&expression.slot).filter(|_| member) {
                drawn[*trace].runs.push(run);
                continue;
            }
            routed.insert(expression.slot, drawn.len());
            self.picture.line(
                colour(expression.color),
                &expression.x,
                &expression.y,
                self.model.x_scale,
            );
            drawn.push(Trace {
                name,
                net: String::new(),
                colour: colour(expression.color),
                dash: Vec::new(),
                style: Style::Line,
                runs: vec![run],
            });
        }
        Strip {
            traces: drawn,
            ..empty_strip()
        }
    }

    /// The markers on the curves of `pane`.
    fn marks(&self, pane: &UnitPane<'_>) -> Vec<Mark> {
        self.session
            .strip_markers(self.model.analysis_key)
            .filter_map(|marker| {
                let trace = pane.traces.iter().find_map(|index| {
                    let trace = self.model.traces.get(*index)?;
                    (!trace.overlay
                        && trace.visible
                        && anchor_key(self.model, trace) == *marker.anchor())
                    .then_some(trace)
                })?;
                let (Ok(x) | Err(x)) =
                    marker_position(self.model, marker.anchor(), marker.x(), marker.kind());
                let y = value_at(trace, x)?;
                Some(Mark {
                    at: [x, y],
                    text: marker_label(marker),
                    value: None,
                })
            })
            .collect()
    }

    fn lanes(&mut self) -> Result<Vec<Lane>, BuildError> {
        let layout = self.session.event_lanes.get(&self.model.analysis_key);
        let specs = lane_specs(self.model, layout);
        let everything = (f64::NEG_INFINITY, f64::INFINITY);
        let Some(lanes) = lanes_over(self.model, everything) else {
            return Ok(Vec::new());
        };
        let buses = user_bus_lanes(
            &mut DerivedSeries::default(),
            self.model,
            &lanes,
            &specs,
            BusReader::Lanes,
        );
        lane_rows(&lanes, &specs, &buses)
            .iter()
            .map(|row| self.lane(row))
            .collect()
    }

    fn lane(&mut self, row: &LaneRow<'_>) -> Result<Lane, BuildError> {
        let (name, bits, events, ink, net) = match row {
            LaneRow::Logic { lane, color } => (
                lane.name(),
                1,
                Events {
                    at: lane.times().to_vec(),
                    to: lane
                        .levels()
                        .iter()
                        .map(|level| level.symbol().to_ascii_lowercase())
                        .collect(),
                },
                color,
                self.out.net_named(lane.name()),
            ),
            LaneRow::Bus { lane, color, .. } => {
                let word = |index: usize| -> String {
                    let codes = lane.word(index).unwrap_or_default();
                    codes
                        .iter()
                        .map(|code| {
                            code.and_then(LogicLevel::from_event_code)
                                .unwrap_or(LogicLevel::Unknown)
                                .symbol()
                                .to_ascii_lowercase()
                        })
                        .collect()
                };
                (
                    lane.name(),
                    lane.members().len().max(1) as u32,
                    Events {
                        at: lane.times().to_vec(),
                        to: (0..lane.times().len()).map(word).collect(),
                    },
                    color,
                    String::new(),
                )
            }
        };
        Ok(Lane {
            name: name.to_owned(),
            net,
            colour: colour(*ink),
            bits,
            events: self.out.packer.add_json(&events)?,
        })
    }
}

/// What tells this member of a family from the others: `R1 = 2k`.
fn run_name(trace: &StripTrace) -> &str {
    if trace.family_group_ordinal.is_none() {
        return "";
    }
    trace
        .name
        .strip_prefix(&trace.base_name)
        .map_or(trace.name.as_str(), |rest| {
            rest.trim_start_matches([' ', '\u{b7}'])
        })
}

fn value_at(trace: &StripTrace, at: f64) -> Option<f64> {
    let (mut low, mut high) = (0, trace.x.len().checked_sub(1)?);
    let falling = trace.x.sample(high)? < trace.x.sample(low)?;
    while high - low > 1 {
        let middle = usize::midpoint(low, high);
        if (trace.x.sample(middle)? <= at) == falling {
            high = middle;
        } else {
            low = middle;
        }
    }
    let ends = [low, high];
    let x = [trace.x.sample(ends[0])?, trace.x.sample(ends[1])?];
    let y = [trace.y.sample(ends[0])?, trace.y.sample(ends[1])?];
    let value = sample_at_with(&x, &y, at, SampleInterpolation::Linear);
    value.is_finite().then_some(value)
}

fn style(style: &TraceStyle) -> Style {
    match style.draw {
        TraceDraw::Line => Style::Line,
        TraceDraw::Points => Style::Dots,
        TraceDraw::Steps => Style::Steps,
        TraceDraw::Stems => Style::Stems,
    }
}

/// Lengths in pixels, drawn and left out in turn.
fn dash(style: &TraceStyle) -> Vec<u8> {
    match style.dash {
        None | Some(TraceDash::Solid) => Vec::new(),
        Some(TraceDash::Dashed) => vec![6, 4],
        Some(TraceDash::Dotted) => vec![2, 3],
        Some(TraceDash::DashDot) => vec![7, 3, 2, 3],
    }
}

/// Adds the network's parameters, for the numbers at the pointer.
pub(super) async fn with_network(
    mut drawn: Drawn,
    analysis: &AnalysisResult,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    if let Content::Strips(strips) = &mut drawn.content {
        // The curve of a parameter's magnitude is "|S21|".
        let traces = strips.strips.iter().flat_map(|strip| &strip.traces);
        let drawn: Vec<_> = traces
            .map(|trace| (trace.name.trim_matches('|').to_owned(), trace.colour))
            .collect();
        strips.network = network(analysis, &drawn, &mut strips.data, out).await?;
    }
    Ok(drawn)
}

/// The scattering parameters of `analysis`, each in the colour that `drawn`
/// has for it, with their samples added to `data`.
pub(super) async fn network(
    analysis: &AnalysisResult,
    drawn: &[(String, Colour)],
    data: &mut Vec<Data>,
    out: &mut Writer<'_>,
) -> Result<Option<Network>, BuildError> {
    let Some(first) = analysis
        .waveforms
        .iter()
        .find(|wave| wave.complex.is_some())
    else {
        return Ok(None);
    };
    let mut columns = Vec::new();
    let mut parameters = Vec::new();
    for wave in &analysis.waveforms {
        let Some(complex) = &wave.complex else {
            continue;
        };
        let name = match complex.source_name.trim() {
            "" => wave.name.as_str(),
            name => name,
        };
        let whole = wave.x.len() == first.x.len()
            && complex.real.len() == wave.x.len()
            && complex.imag.len() == wave.x.len();
        if !whole || !is_parameter(name) {
            continue;
        }
        let real = columns.len() as u32;
        columns.push(complex.real.clone());
        columns.push(complex.imag.clone());
        parameters.push(NetworkParameter {
            name: name.to_owned(),
            colour: (drawn.iter().find(|(drawn, _)| drawn == name))
                .map_or_else(|| super::ink(parameters.len()), |(_, colour)| *colour),
            real,
            imaginary: real + 1,
        });
    }
    if parameters.is_empty() {
        return Ok(None);
    }
    data.push(out.columns(&first.x, &columns).await?);
    Ok(Some(Network {
        data: data.len() as u32 - 1,
        parameters,
    }))
}

/// Whether `name` is an S-parameter: `S21`, `S(2,1)`, `S2_1`.
pub(super) fn is_parameter(name: &str) -> bool {
    name.strip_prefix(['S', 's']).is_some_and(|ports| {
        ports.starts_with(|first: char| first.is_ascii_digit() || first == '(')
    })
}
