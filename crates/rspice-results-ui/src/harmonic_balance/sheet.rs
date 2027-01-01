//! The coefficient spectrum's strips: the levels of each quantity's lines,
//! their phase, and the waveform they add up to.
//!
//! The strips follow the stack's rule for a sheet the reader never arranged,
//! one strip per unit, written as the view's strip model writes a waveform
//! pane's: a voltage and a current are never read against one axis.

use super::rebuilt;
use super::{HarmonicBalanceModel, HarmonicTrace, SpectrumResponse};
use crate::fft::view::phase_axis;
use crate::presentation::{PlotView, frequency_readout, well_hint};
use crate::strip::{self, LegendChip};
use crate::waves::ReadoutPolicy;
use egui::Ui;
use rspice_results::harmonic_spectrum::lines::carrier;
use rspice_results::harmonic_spectrum::settings::{
    CoefficientQuantity, CoefficientScale, CoefficientSettings,
};
use rspice_results::harmonic_spectrum::waveform::waveform_at;
use rspice_results::result_presentation::ResultPart;
use rspice_results::visualization_document::{SignalForm, Strip, StripAxis, StripMember};
use rspice_ui_kit::plot::{self, Axis, DrawMode, PlotSpec, Trace, XScale, fmt_column_reading};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;
use std::sync::Arc;

/// The quantities in the order their strips stand, top to bottom.
pub const QUANTITIES: [CoefficientQuantity; 3] = [
    CoefficientQuantity::Voltage,
    CoefficientQuantity::Current,
    CoefficientQuantity::Other,
];

/// One strip of the spectrum with the points each of its curves draws.
pub struct SpectrumStrip {
    pub form: SignalForm,
    pub unit: String,
    pub curves: Vec<SpectrumCurve>,
}

pub struct SpectrumCurve {
    pub name: String,
    pub color: egui::Color32,
    pub x: Arc<[f64]>,
    pub y: Arc<[f64]>,
}

/// The strips the sheet draws for `model` at `settings`.
#[must_use]
pub fn drawn_strips(
    model: &HarmonicBalanceModel,
    settings: &CoefficientSettings,
) -> Vec<SpectrumStrip> {
    strips(model, settings)
        .iter()
        .map(|strip| {
            let (form, curves) = curves(&rebuilt::whole, model, strip, settings);
            SpectrumStrip {
                form,
                unit: strip
                    .axes
                    .first()
                    .map_or_else(String::new, |axis| axis.unit.clone()),
                curves: curves
                    .into_iter()
                    .map(|curve| SpectrumCurve {
                        name: curve.trace.name.clone(),
                        color: curve.trace.color,
                        x: curve.x,
                        y: curve.y,
                    })
                    .collect(),
            }
        })
        .collect()
}

/// The strips the sheet draws: per quantity present, its levels, then its
/// phase and its waveform when the reader asked for them.
pub(super) fn strips(model: &HarmonicBalanceModel, settings: &CoefficientSettings) -> Vec<Strip> {
    let mut strips = Vec::new();
    for quantity in QUANTITIES {
        let names = model
            .traces
            .iter()
            .filter(|trace| trace.quantity() == quantity)
            .map(|trace| trace.name.clone())
            .collect::<Vec<_>>();
        if names.is_empty() {
            continue;
        }
        let mut push = |form: SignalForm, unit: &str| {
            strips.push(Strip {
                key: format!("{}-{form:?}", quantity.unit()).to_ascii_lowercase(),
                weight: None,
                locked: false,
                axes: vec![StripAxis {
                    unit: unit.to_owned(),
                    members: names
                        .iter()
                        .map(|name| StripMember::Signal {
                            name: name.clone(),
                            form,
                        })
                        .collect(),
                }],
            });
        };
        push(SignalForm::Magnitude, settings.unit(quantity));
        if settings.phase {
            push(SignalForm::Phase, "°");
        }
        if settings.waveform {
            push(SignalForm::Value, quantity.unit());
        }
    }
    strips
}

/// One curve a strip draws: its trace and the arrays it is drawn from, empty
/// while its waveform is being worked out.
struct Curve<'a> {
    trace: &'a HarmonicTrace,
    x: Arc<[f64]>,
    y: Arc<[f64]>,
    /// The finite least and greatest ordinate of all of it, in view or not.
    extent: Option<(f64, f64)>,
    key: ResultPart,
}

/// The curves of `strip`, whose waveforms `waveform` reads.
fn curves<'a>(
    waveform: &dyn Fn(&HarmonicTrace) -> Option<rebuilt::Waveform>,
    model: &'a HarmonicBalanceModel,
    strip: &Strip,
    settings: &CoefficientSettings,
) -> (SignalForm, Vec<Curve<'a>>) {
    let (form, traces) = drawn_in(model, strip);
    let mut out = Vec::new();
    for trace in traces {
        if form == SignalForm::Value {
            let waveform = waveform(trace);
            let key = curve_key(trace, form, settings);
            out.push(match waveform {
                Some(waveform) => Curve {
                    trace,
                    x: Arc::clone(&waveform.outline.time),
                    y: Arc::clone(&waveform.outline.value),
                    extent: waveform.extent,
                    key: waveform.key,
                },
                None => Curve {
                    trace,
                    x: Arc::default(),
                    y: Arc::default(),
                    extent: None,
                    key,
                },
            });
            continue;
        }
        let (x, y) = readings(trace, form, settings);
        out.push(Curve {
            trace,
            extent: finite_extent(&y),
            x: x.into(),
            y: y.into(),
            key: curve_key(trace, form, settings),
        });
    }
    (form, out)
}

/// Which reading `strip` draws, and the traces it draws it of.
pub(super) fn drawn_in<'a>(
    model: &'a HarmonicBalanceModel,
    strip: &Strip,
) -> (SignalForm, Vec<&'a HarmonicTrace>) {
    let mut drawn = SignalForm::Magnitude;
    let mut traces = Vec::new();
    for member in strip.members() {
        if let StripMember::Signal { name, form } = member
            && let Some(trace) = model.traces.iter().find(|trace| &trace.name == name)
        {
            drawn = *form;
            traces.push(trace);
        }
    }
    (drawn, traces)
}

/// The lines of `trace` as a strip of `form` draws them: the frequency of
/// each, and its phase or its level.
pub(super) fn readings(
    trace: &HarmonicTrace,
    form: SignalForm,
    settings: &CoefficientSettings,
) -> (Vec<f64>, Vec<f64>) {
    if form == SignalForm::Phase {
        return trace
            .lines
            .iter()
            .map(|line| (line.frequency, line.phase_degrees()))
            .unzip();
    }
    let quantity = trace.quantity();
    let carrier = carrier(&trace.lines);
    trace
        .lines
        .iter()
        .map(|line| {
            (
                line.frequency,
                settings.level(line.magnitude(), line.frequency, quantity, carrier),
            )
        })
        .unzip()
}

/// Whether a strip of `form` is in decibels.
pub(super) fn in_decibels(form: SignalForm, settings: &CoefficientSettings) -> bool {
    form == SignalForm::Magnitude && settings.scale != CoefficientScale::Magnitude
}

/// What a strip of `form` spans until the reader picks a stretch of it, its
/// furthest curve ending at `reach`.
pub(super) fn fitted_x(form: SignalForm, reach: f64) -> (f64, f64) {
    match form {
        SignalForm::Value => (0.0, reach.max(f64::MIN_POSITIVE)),
        _ => (0.0, if reach > 0.0 { reach * 1.08 } else { 1.0 }),
    }
}

/// The range of a strip of `form` whose curves lie in `lo..hi`.
pub(super) fn fitted_y(form: SignalForm, decibels: bool, (lo, hi): (f64, f64)) -> (f64, f64) {
    match form {
        SignalForm::Phase => (-180.0, 180.0),
        // A line under the floor of a dB strip is drawn down to it: two
        // hundred decibels under the strongest line is beneath any figure.
        _ if decibels => ((lo - 10.0).max(hi - 200.0), hi + 10.0),
        SignalForm::Value => super::padded_bounds(lo, hi).unwrap_or((lo - 1.0, hi + 1.0)),
        _ => (lo.min(0.0), if hi > 0.0 { hi * 1.08 } else { 1.0 }),
    }
}

/// The finite (lowest, highest) of `values`.
pub(super) fn finite_extent(values: &[f64]) -> Option<(f64, f64)> {
    values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .map(|value| (value, value))
        .reduce(wider)
}

/// The two extents as one.
pub(super) fn wider(one: (f64, f64), other: (f64, f64)) -> (f64, f64) {
    (one.0.min(other.0), one.1.max(other.1))
}

/// A curve's identity in the decimation cache: its trace, what it draws and
/// how, so a change of scale never serves the arrays of the last one.
fn curve_key(
    trace: &HarmonicTrace,
    form: SignalForm,
    settings: &CoefficientSettings,
) -> ResultPart {
    let scaled = (form == SignalForm::Magnitude).then(|| {
        (
            settings.scale as u8,
            settings.amplitude as u8,
            settings.reference_ohms.to_bits(),
        )
    });
    trace.cache_key.part((form, scaled))
}

/// Draw every strip, each on the viewport kept under its index.
#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    ui: &mut Ui,
    model: &HarmonicBalanceModel,
    settings: &CoefficientSettings,
    views: &[PlotView],
    quantity_policy: &QuantityPresentationPolicy,
    presentation: ReadoutPolicy,
    cache: &mut plot::DecimationCache,
    pin: &mut Option<f64>,
) -> SpectrumResponse {
    let mut response = SpectrumResponse { plots: Vec::new() };
    let strips = strips(model, settings);
    if strips.is_empty() {
        well_hint(ui, "This analysis kept no complex coefficient spectrum");
        return response;
    }
    #[allow(clippy::cast_precision_loss)]
    let height = (ui.available_height() / strips.len() as f32).max(96.0);
    let width = ui.available_width();
    for (index, strip) in strips.iter().enumerate() {
        let view = views.get(index).copied().unwrap_or_default();
        let shown = ui
            .allocate_ui(egui::vec2(width, height), |ui| {
                show_strip(
                    ui,
                    model,
                    strip,
                    settings,
                    view,
                    quantity_policy,
                    presentation,
                    cache,
                    // The pinned readout follows the first strip.
                    (index == 0).then_some(&mut *pin),
                )
            })
            .inner;
        if let Some(plot) = shown {
            response.plots.push((index, plot));
        }
    }
    response
}

#[allow(clippy::too_many_arguments)]
fn show_strip(
    ui: &mut Ui,
    model: &HarmonicBalanceModel,
    strip: &Strip,
    settings: &CoefficientSettings,
    view: PlotView,
    quantity_policy: &QuantityPresentationPolicy,
    presentation: ReadoutPolicy,
    cache: &mut plot::DecimationCache,
    pin: Option<&mut Option<f64>>,
) -> Option<plot::PlotResponse> {
    let digits = usize::from(presentation.displayed_significant_digits().get());
    let unit = strip.axes.first().map_or("", |axis| axis.unit.as_str());
    let waveform = |trace: &HarmonicTrace| rebuilt::waveform(ui, trace, view.x);
    let (form, curves) = curves(&waveform, model, strip, settings);
    let legend = curves
        .iter()
        .map(|curve| LegendChip {
            name: &curve.trace.name,
            color: curve.trace.color,
            on: true,
            glyph: strip::LegendGlyph::Line,
        })
        .collect::<Vec<_>>();
    let kind = match form {
        SignalForm::Phase => "PHASE",
        SignalForm::Value => "WAVEFORM",
        _ => "SPECTRUM",
    };
    // The legend names the signals and the bar the level, so the strip
    // states nothing more.
    strip::StripHeader::new(kind, "", &legend)
        .id_salt(("rspice.results.harmonic-balance.strip", &strip.key))
        .maximizable(false)
        .show(ui);
    let Some((lo, hi)) = curves.iter().filter_map(|curve| curve.extent).reduce(wider) else {
        well_hint(
            ui,
            if form == SignalForm::Value
                && curves
                    .iter()
                    .any(|curve| curve.x.is_empty() && rebuilt::span(curve.trace).is_some())
            {
                "The waveform is being computed from the spectral lines"
            } else {
                "The spectral lines have no finite level to draw"
            },
        );
        return None;
    };
    let x_max = curves
        .iter()
        .filter_map(|curve| match form {
            SignalForm::Value => rebuilt::span(curve.trace),
            _ => curve.x.last().copied(),
        })
        .fold(0.0_f64, f64::max);
    let fitted_x = fitted_x(form, x_max);
    let (x0, x1) = view.x.unwrap_or(fitted_x);
    let logarithmic = in_decibels(form, settings);
    let (y0, y1) = view
        .y
        .unwrap_or_else(|| fitted_y(form, logarithmic, (lo, hi)));
    if !(x0 < x1 && y0 < y1) {
        well_hint(ui, "The spectral lines span no range to draw");
        return None;
    }
    let x_axis = if form == SignalForm::Value {
        Axis::linear(x0, x1, "s")
    } else {
        let (scale, offset, frequency_unit) = quantity_policy.frequency_axis_transform();
        Axis::linear(x0, x1, "Hz").with_display_transform(scale, offset, frequency_unit)
    };
    let y_axis = if form == SignalForm::Phase {
        phase_axis(y0, y1)
    } else {
        Axis::linear_with(y0, y1, unit, 7)
    };
    let mut spec = PlotSpec::new(x_axis, XScale::Linear, y_axis).accessible_name(match form {
        SignalForm::Phase => "Coefficient spectrum phase",
        SignalForm::Value => "Waveform rebuilt from the coefficient spectrum",
        _ => "Coefficient spectrum levels",
    });
    spec.x_bounds = Some(fitted_x);
    if form != SignalForm::Value {
        // The lines are discrete, drawn as a spectrum analyser draws them:
        // a stem to each line, from the strip's floor on a decibel scale and
        // from zero on a magnitude or a phase, under the line's dot, with
        // nothing joining one line to the next.
        let floor = if logarithmic { y0 } else { 0.0 };
        let stems = curves
            .iter()
            .map(|curve| {
                (
                    Arc::clone(&curve.x),
                    Arc::clone(&curve.y),
                    curve.trace.color,
                )
            })
            .collect::<Vec<_>>();
        spec.underlay = Some(Box::new(move |painter, mapper| {
            let baseline = mapper.y(floor);
            for (x, y, color) in &stems {
                for (&x, &y) in x.iter().zip(y.iter()) {
                    if y.is_finite() {
                        let tip = if logarithmic { y.max(floor) } else { y };
                        painter.line_segment(
                            [
                                egui::pos2(mapper.x(x), baseline),
                                egui::pos2(mapper.x(x), mapper.y(tip)),
                            ],
                            egui::Stroke::new(1.0, *color),
                        );
                    }
                }
            }
        }));
        if !logarithmic {
            spec.ref_lines.push(plot::RefLine { y: 0.0 });
        }
    }
    for curve in &curves {
        let trace = Trace::new(&curve.x, &curve.y, curve.trace.color)
            .thin()
            .cache_key(curve.key);
        spec.traces.push(if form == SignalForm::Value {
            trace
        } else {
            trace.draw(DrawMode::Points)
        });
    }
    let readout = |x: f64| -> Vec<(String, String)> {
        if form == SignalForm::Value {
            let mut rows = vec![("t".to_owned(), fmt_column_reading(x, "s", digits))];
            // The lines give the waveform at the cursor itself.
            for curve in &curves {
                let inside = (0.0..=x_max).contains(&x);
                rows.push((
                    curve.trace.name.clone(),
                    fmt_column_reading(
                        if inside {
                            waveform_at(&curve.trace.lines, x)
                        } else {
                            f64::NAN
                        },
                        unit,
                        digits,
                    ),
                ));
            }
            return rows;
        }
        // Nothing lies between two lines: the cursor reads the nearest.
        let line = curves
            .first()
            .and_then(|curve| super::nearest_line(&curve.x, x).map(|index| curve.x[index]));
        let mut rows = vec![(
            "f".to_owned(),
            frequency_readout(quantity_policy, line.unwrap_or(x), digits),
        )];
        for curve in &curves {
            let level = super::nearest_line(&curve.x, x).map_or(f64::NAN, |index| curve.y[index]);
            rows.push((
                curve.trace.name.clone(),
                fmt_column_reading(level, unit, digits),
            ));
        }
        rows
    };
    let response = plot::show(ui, &spec, cache, None, Some(&readout));
    if let Some(pin) = pin {
        crate::chrome::pinned_readout::follow(ui, &response, spec.x_scale, pin, &readout);
    }
    Some(response)
}
