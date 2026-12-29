//! The sheet's strips for a printed page: the lines, the levels and the
//! ranges the sheet draws, on the stretches the reader left them on.

use super::{HarmonicBalanceModel, HarmonicTrace, recorded_fft, sheet};
use crate::presentation::PlotView;
use rspice_results::display_preferences::CursorInterpolation;
use rspice_results::drawn_strip::{
    DrawnAbscissa, DrawnAxis, DrawnCurve, DrawnJoin, DrawnPane, DrawnStrip,
};
use rspice_results::harmonic_spectrum::settings::CoefficientSettings;
use rspice_results::harmonic_spectrum::waveform::rebuilt_span;
use rspice_results::visualization_document::{SignalForm, Strip};

/// What the sheet draws of `model`, in its colours, each strip on the
/// viewport `views` keeps under its index. Strips over one stretch of
/// frequency or of time stand on one page; one with nothing to draw is left
/// off.
#[must_use]
pub fn drawn_strips(
    model: &HarmonicBalanceModel,
    settings: &CoefficientSettings,
    views: &[PlotView],
    analysis_id: u64,
) -> Vec<DrawnStrip> {
    let view = |index: usize| views.get(index).copied().unwrap_or_default();
    let drawn: Vec<(DrawnAbscissa, DrawnAxis)> = if super::draws_magnitudes(model) {
        magnitudes(model, view(0)).into_iter().collect()
    } else {
        sheet::strips(model, settings)
            .iter()
            .enumerate()
            .filter_map(|(index, strip)| lines(model, strip, settings, view(index)))
            .collect()
    };
    let mut pages: Vec<DrawnStrip> = Vec::new();
    for (abscissa, axis) in drawn {
        let pane = DrawnPane { axes: vec![axis] };
        if let Some(page) = pages.iter_mut().find(|page| page.abscissa == abscissa) {
            page.panes.push(pane);
            continue;
        }
        pages.push(DrawnStrip {
            analysis_id,
            title: if abscissa.unit == "s" {
                format!("{} \u{b7} waveform", model.label)
            } else {
                model.label.clone()
            },
            abscissa,
            lanes: Vec::new(),
            panes: vec![pane],
            interpolation: CursorInterpolation::default(),
            cursors: [None, None],
            markers: Vec::new(),
            notes: Vec::new(),
        });
    }
    pages
}

/// `trace` as a curve with no samples yet.
fn curve(trace: &HarmonicTrace, part: &str, join: DrawnJoin) -> DrawnCurve {
    DrawnCurve {
        identity: format!("{part}:{}", trace.name),
        label: trace.name.clone(),
        family: Some(trace.name.clone()),
        ink: [trace.color.r(), trace.color.g(), trace.color.b()],
        dash: None,
        join,
        x: Vec::new().into(),
        y: Vec::new().into(),
        sum_of: Vec::new(),
    }
}

/// The dots of `trace` at `x` and `y`, each on its stem.
fn dots_on_stems(
    trace: &HarmonicTrace,
    (x, y): (Vec<f64>, Vec<f64>),
    join: DrawnJoin,
) -> [DrawnCurve; 2] {
    let stems = DrawnCurve {
        x: x.into(),
        y: y.into(),
        ..curve(trace, "stems", join)
    };
    let dots = DrawnCurve {
        x: stems.x.clone(),
        y: stems.y.clone(),
        ..curve(trace, "lines", DrawnJoin::Points)
    };
    [stems, dots]
}

fn over_frequency(window: (f64, f64)) -> DrawnAbscissa {
    DrawnAbscissa {
        quantity: "Frequency".to_owned(),
        unit: "Hz".to_owned(),
        logarithmic: false,
        window,
    }
}

/// One strip of lines, or of the waveform they add up to.
fn lines(
    model: &HarmonicBalanceModel,
    strip: &Strip,
    settings: &CoefficientSettings,
    view: PlotView,
) -> Option<(DrawnAbscissa, DrawnAxis)> {
    let (form, traces) = sheet::drawn_in(model, strip);
    let axis = |range: Option<(f64, f64)>, curves: Vec<DrawnCurve>| DrawnAxis {
        key: strip.key.clone(),
        unit: strip
            .axes
            .first()
            .map_or_else(String::new, |axis| axis.unit.clone()),
        logarithmic: false,
        range,
        curves,
    };
    if form == SignalForm::Value {
        let reach = traces
            .iter()
            .filter_map(|trace| rebuilt_span(&trace.lines))
            .reduce(f64::max)?;
        let curves = traces
            .iter()
            .map(|trace| DrawnCurve {
                sum_of: trace.lines.to_vec(),
                ..curve(trace, "waveform", DrawnJoin::Line)
            })
            .collect();
        let abscissa = DrawnAbscissa {
            quantity: "Time".to_owned(),
            unit: "s".to_owned(),
            logarithmic: false,
            window: view.x.unwrap_or(sheet::fitted_x(form, reach)),
        };
        return Some((abscissa, axis(view.y, curves)));
    }
    let readings: Vec<_> = traces
        .iter()
        .map(|trace| (*trace, sheet::readings(trace, form, settings)))
        .collect();
    let extent = readings
        .iter()
        .filter_map(|(_, (_, y))| sheet::finite_extent(y))
        .reduce(sheet::wider)?;
    let reach = readings
        .iter()
        .filter_map(|(_, (x, _))| x.last().copied())
        .fold(0.0_f64, f64::max);
    let decibels = sheet::in_decibels(form, settings);
    let range = view
        .y
        .unwrap_or_else(|| sheet::fitted_y(form, decibels, extent));
    let join = if decibels {
        DrawnJoin::StemsFromFoot
    } else {
        DrawnJoin::Stems
    };
    let curves = readings
        .into_iter()
        .flat_map(|(trace, readings)| dots_on_stems(trace, readings, join))
        .collect();
    let window = view.x.unwrap_or(sheet::fitted_x(form, reach));
    Some((over_frequency(window), axis(Some(range), curves)))
}

/// The magnitudes of a recorded `.FFT`, a curve over its stems on decades, or
/// of lines kept without their phase, each a dot on its stem.
fn magnitudes(model: &HarmonicBalanceModel, view: PlotView) -> Option<(DrawnAbscissa, DrawnAxis)> {
    let window = view.x.or_else(|| super::automatic_x_range(model))?;
    let range = view.y.or_else(|| super::automatic_y_range(model))?;
    let decades = super::decades(model).map(|axis| (axis.min, axis.max));
    let join = if decades.is_some() {
        DrawnJoin::StemsFromFoot
    } else {
        DrawnJoin::Stems
    };
    let stemmed = model.retained_frequency_count <= recorded_fft::MAX_STEMMED_COEFFICIENTS;
    let curves = model
        .traces
        .iter()
        .flat_map(|trace| {
            let read = (trace.frequency.to_vec(), trace.magnitude.to_vec());
            let [stems, dots] = dots_on_stems(trace, read, join);
            let joined = if model.fft.is_some() {
                DrawnCurve {
                    join: DrawnJoin::Line,
                    ..dots
                }
            } else {
                dots
            };
            stemmed.then_some(stems).into_iter().chain([joined])
        })
        .collect();
    let axis = DrawnAxis {
        key: "magnitude".to_owned(),
        unit: String::new(),
        logarithmic: decades.is_some(),
        range: Some(decades.unwrap_or(range)),
        curves,
    };
    Some((over_frequency(window), axis))
}
