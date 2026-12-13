//! Datasheet points laid over a bench's curves: which curve a datasheet's
//! plot is of, the biases a bench takes to draw the same curve, and how far
//! the curve lies from the points.

use std::borrow::Cow;

use rspice_model_library::DatasheetCurve;
use serde::{Deserialize, Serialize};

use super::fixtures::Plot;
use super::{
    BiasKind, BiasValue, Biases, Curve, CurveData, CurveDevice, CurveSet, Fixture, Polarity,
};

/// The quantity a temperature is given as.
pub const TEMPERATURE: PlottedQuantity = PlottedQuantity {
    name: "T",
    unit: "°C",
};

/// A quantity a bench plots or is driven at: its name with no sign, and the
/// unit it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlottedQuantity {
    pub name: &'static str,
    pub unit: &'static str,
}

impl PlottedQuantity {
    /// The quantity as `device`'s bench names it: a p-type device is
    /// measured on the mirror of its n-type bench, so its voltages and
    /// currents are named as their mirrors, `−VGS` and `−IB`.
    #[must_use]
    pub fn shown_for(self, device: CurveDevice) -> Cow<'static, str> {
        if device.mirrors(self.unit) {
            Cow::Owned(format!("\u{2212}{}", self.name))
        } else {
            Cow::Borrowed(self.name)
        }
    }
}

/// What a bench plots, as a datasheet's plot of the same curves states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchPlots {
    /// The quantity every plot of the bench has on its X axis.
    pub x: PlottedQuantity,
    /// Each quantity a curve of the bench draws against it.
    pub curves: Vec<PlottedQuantity>,
    /// The quantity a family's curves step through.
    pub step: Option<PlottedQuantity>,
    /// The biases every curve is taken at.
    pub conditions: Vec<PlottedQuantity>,
}

impl Fixture {
    /// What the bench plots.
    #[must_use]
    pub fn plots(self) -> BenchPlots {
        let plots = self.panes();
        BenchPlots {
            x: plots[0].x.named(),
            curves: plots
                .iter()
                .flat_map(|plot| {
                    plot.curve_names().map(|name| PlottedQuantity {
                        name,
                        unit: plot.y.unit,
                    })
                })
                .collect(),
            step: plots[0].step.map(|step| step.named()),
            conditions: self
                .conditions()
                .map(|(_, field)| field.quantity())
                .collect(),
        }
    }

    /// The biases a datasheet states beside a plot of the bench's curves,
    /// with their places among its fields: every one held at a value but
    /// those that only say how far the bench reads.
    fn conditions(self) -> impl Iterator<Item = (usize, &'static super::BiasField)> {
        self.fields().iter().enumerate().filter(move |(_, field)| {
            field.kind == BiasKind::Value
                && !matches!(
                    (self, field.name),
                    (Self::DiodeRecovery | Self::OpAmpStep, "Window")
                        | (Self::MosGateCharge, "QG" | "VGS" | "IG")
                )
        })
    }
}

impl CurveDevice {
    /// Whether the device's bench reads a quantity in `unit` as its mirror,
    /// as a p-type device's voltages and currents are.
    #[must_use]
    pub fn mirrors(self, unit: &str) -> bool {
        self.polarity() == Polarity::P && matches!(unit, "V" | "A")
    }
}

/// The units a quantity is given in, the plain one first, each with what one
/// of it is in the plain one.
const UNITS: [&[(&str, f64)]; 10] = [
    &[
        ("A", 1.0),
        ("mA", 1.0e-3),
        ("µA", 1.0e-6),
        ("nA", 1.0e-9),
        ("pA", 1.0e-12),
    ],
    &[("V", 1.0), ("mV", 1.0e-3), ("kV", 1.0e3)],
    &[
        ("F", 1.0),
        ("µF", 1.0e-6),
        ("nF", 1.0e-9),
        ("pF", 1.0e-12),
        ("fF", 1.0e-15),
    ],
    &[("C", 1.0), ("µC", 1.0e-6), ("nC", 1.0e-9), ("pC", 1.0e-12)],
    &[
        ("s", 1.0),
        ("ms", 1.0e-3),
        ("µs", 1.0e-6),
        ("ns", 1.0e-9),
        ("ps", 1.0e-12),
    ],
    &[("Hz", 1.0), ("kHz", 1.0e3), ("MHz", 1.0e6), ("GHz", 1.0e9)],
    &[("Ω", 1.0), ("mΩ", 1.0e-3), ("kΩ", 1.0e3), ("MΩ", 1.0e6)],
    &[("°C", 1.0)],
    &[("dB", 1.0)],
    &[("°", 1.0)],
];

/// The units a quantity in `unit` can be given in, the plain one first; a
/// ratio has none but the empty one.
#[must_use]
pub fn units_of(unit: &str) -> Vec<&'static str> {
    UNITS.iter().find(|units| units[0].0 == unit).map_or_else(
        || vec![""],
        |units| units.iter().map(|(name, _)| *name).collect(),
    )
}

/// What one of `given` is in `unit`; `None` where it is not a unit of the
/// same quantity.
#[must_use]
pub fn unit_scale(given: &str, unit: &str) -> Option<f64> {
    if unit.is_empty() {
        return given.is_empty().then_some(1.0);
    }
    UNITS
        .iter()
        .find(|units| units[0].0 == unit)?
        .iter()
        .find(|(name, _)| *name == given)
        .map(|(_, scale)| *scale)
}

/// A curve of a datasheet as a bench draws it: the curve it is of, the
/// biases it was taken at and its points, every value in the plain unit its
/// axis is in.
#[derive(Debug, Clone, PartialEq)]
pub struct DatasheetPoints {
    pub fixture: Fixture,
    pub pane: usize,
    /// The quantity, where the pane plots several.
    pub series: Option<&'static str>,
    /// The family value the datasheet's curve was drawn at.
    pub step: Option<f64>,
    /// The temperature, in °C.
    pub temperature: Option<f64>,
    /// Each bias the datasheet states besides, by its place among the
    /// fixture's fields.
    pub conditions: Vec<(usize, f64)>,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
}

impl DatasheetPoints {
    /// `curve` as the bench of `device` that plots its quantities draws it;
    /// `None` where no bench of the device does.
    #[must_use]
    pub fn of(device: CurveDevice, curve: &DatasheetCurve) -> Option<Self> {
        device.fixtures().iter().find_map(|&fixture| {
            fixture.panes().iter().enumerate().find_map(|(pane, plot)| {
                let series = plot.series_named(&curve.y.quantity)?;
                if plot.x.name != curve.x.quantity {
                    return None;
                }
                let along = unit_scale(&curve.x.unit, plot.x.unit)?;
                let up = unit_scale(&curve.y.unit, plot.y.unit)?;
                Some(Self {
                    fixture,
                    pane,
                    series,
                    step: plot.step.and_then(|step| curve.condition(step.name)),
                    temperature: fixture
                        .temperature_family()
                        .then(|| curve.condition(TEMPERATURE.name))
                        .flatten(),
                    conditions: fixture
                        .conditions()
                        .filter_map(|(at, field)| Some((at, curve.condition(field.name)?)))
                        .collect(),
                    x: curve.points.iter().map(|(x, _)| x * along).collect(),
                    y: curve.points.iter().map(|(_, y)| y * up).collect(),
                })
            })
        })
    }

    /// Whether `curve`, of the pane these points are of, is the datasheet's
    /// curve: the same quantity at the same family value and temperature,
    /// with `set` drawn at the biases the datasheet states.
    #[must_use]
    pub fn are_of(&self, set: &CurveSet, curve: &Curve) -> bool {
        curve.label.series.as_deref() == self.series
            && self
                .step
                .is_none_or(|step| curve.label.step.is_some_and(|at| same(at, step)))
            && self.temperature.is_none_or(|temperature| {
                curve
                    .label
                    .temperature
                    .is_some_and(|at| same(at, temperature))
            })
            && self.conditions_held(&set.biases)
    }

    /// Whether `biases` hold every bias the datasheet states.
    #[must_use]
    pub fn conditions_held(&self, biases: &Biases) -> bool {
        self.conditions.iter().all(|(at, stated)| {
            matches!(biases.values.get(*at), Some(BiasValue::Value(value)) if same(*value, *stated))
        })
    }
}

/// Whether two biases are the same, however each was written.
fn same(left: f64, right: f64) -> bool {
    (left - right).abs() <= 1.0e-9 * left.abs().max(right.abs())
}

/// What a bench takes from the datasheet points laid over it, where the
/// reader set no biases of their own: the biases the datasheet was taken at,
/// and spans that reach every point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasheetBiases {
    temperatures: Vec<f64>,
    values: Vec<Option<Taken>>,
}

/// What points ask of one bias.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Taken {
    /// Held at the value the datasheet states.
    At(f64),
    /// Stepped through the values the datasheet's family was drawn at.
    Steps(Vec<f64>),
    /// Reaching every point.
    Reaching { from: f64, to: f64 },
}

impl DatasheetBiases {
    /// What `fixture` takes from those of `points` that are of its curves;
    /// `None` where none are.
    #[must_use]
    pub fn of(fixture: Fixture, points: &[DatasheetPoints]) -> Option<Self> {
        let mine = points
            .iter()
            .filter(|points| points.fixture == fixture)
            .collect::<Vec<_>>();
        let first = mine.first()?;
        let distinct = |values: Vec<f64>| {
            let mut kept: Vec<f64> = Vec::new();
            for value in values {
                if !kept.iter().any(|held| same(*held, value)) {
                    kept.push(value);
                }
            }
            kept
        };
        let values = fixture
            .fields()
            .iter()
            .enumerate()
            .map(|(at, field)| {
                if let Some((_, value)) = first.conditions.iter().find(|(held, _)| *held == at) {
                    return Some(Taken::At(*value));
                }
                if field.kind == BiasKind::Steps {
                    let steps = distinct(mine.iter().filter_map(|points| points.step).collect());
                    return (!steps.is_empty()).then_some(Taken::Steps(steps));
                }
                let reached = mine
                    .iter()
                    .flat_map(|points| reached(fixture, field.name, points))
                    .filter(|value| {
                        value.is_finite()
                            && (*value > 0.0 || field.kind != BiasKind::Range { log: true })
                    });
                let (from, to) = reached
                    .fold((f64::INFINITY, f64::NEG_INFINITY), |(from, to), value| {
                        (from.min(value), to.max(value))
                    });
                (from <= to).then_some(Taken::Reaching { from, to })
            })
            .collect();
        Some(Self {
            temperatures: distinct(
                mine.iter()
                    .filter_map(|points| points.temperature)
                    .collect(),
            ),
            values,
        })
    }

    /// `defaults` with what the points ask in place of, or around, what the
    /// bench would take without them.
    #[must_use]
    pub fn over(&self, mut defaults: Biases) -> Biases {
        if !self.temperatures.is_empty() {
            defaults.temperatures.clone_from(&self.temperatures);
        }
        for (value, taken) in defaults.values.iter_mut().zip(&self.values) {
            match (value, taken) {
                (_, None) => {}
                (value, Some(Taken::At(at))) => *value = BiasValue::Value(*at),
                (value, Some(Taken::Steps(steps))) => *value = BiasValue::Steps(steps.clone()),
                (
                    BiasValue::Range { from, to },
                    Some(Taken::Reaching {
                        from: low,
                        to: high,
                    }),
                ) => {
                    *from = from.min(*low);
                    *to = to.max(*high);
                }
                (BiasValue::Value(value), Some(Taken::Reaching { to: high, .. })) => {
                    *value = value.max(*high);
                }
                (BiasValue::Steps(_), Some(Taken::Reaching { .. })) => {}
            }
        }
        defaults
    }

    /// The bits the biases are identified by.
    pub(super) fn identity(&self) -> Vec<u64> {
        let mut bits = vec![self.temperatures.len() as u64];
        bits.extend(self.temperatures.iter().map(|value| value.to_bits()));
        for value in &self.values {
            match value {
                None => bits.push(0),
                Some(Taken::At(value)) => bits.extend([1, value.to_bits()]),
                Some(Taken::Steps(steps)) => {
                    bits.extend([2, steps.len() as u64]);
                    bits.extend(steps.iter().map(|value| value.to_bits()));
                }
                Some(Taken::Reaching { from, to }) => {
                    bits.extend([3, from.to_bits(), to.to_bits()]);
                }
            }
        }
        bits
    }
}

/// The values the bias `field` of `fixture` has to reach for the bench's
/// curve to reach `points`.
fn reached(fixture: Fixture, field: &str, points: &DatasheetPoints) -> Vec<f64> {
    match (fixture, field) {
        // The gain is read against the collector current while the base
        // current is swept. The model's gain is not the datasheet's, so the
        // sweep goes to twice what the datasheet's gain asks for, each way.
        (Fixture::BipolarGain, "IB") => points
            .x
            .iter()
            .zip(&points.y)
            .flat_map(|(current, gain)| [current / gain * 0.5, current / gain * 2.0])
            .collect(),
        // A diode's forward current is swept and its voltage read.
        (Fixture::DiodeForward, "IF") | (Fixture::MosGateCharge, "VGS") => points.y.clone(),
        // The recovery bench reads a quarter window before it switches.
        (Fixture::DiodeRecovery, "Window") => points.x.iter().map(|time| time / 1.25).collect(),
        (Fixture::MosGateCharge, "QG") | (Fixture::OpAmpStep, "Window") => points.x.clone(),
        _ if field == fixture.panes()[0].x.name => points.x.clone(),
        _ => Vec::new(),
    }
}

impl Plot {
    /// What each curve of the plot is of: its series, or the one quantity
    /// the plot has on its Y axis.
    fn curve_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        let alone = self.series.is_empty().then_some(self.y.name);
        alone.into_iter().chain(self.series.iter().copied())
    }

    /// The series of the plot that is `quantity`: `Some(None)` where the
    /// plot draws that quantity alone, `None` where it does not draw it.
    fn series_named(&self, quantity: &str) -> Option<Option<&'static str>> {
        if self.series.is_empty() {
            return (self.y.name == quantity).then_some(None);
        }
        self.series
            .iter()
            .find(|series| **series == quantity)
            .map(|series| Some(*series))
    }
}

/// How far curves lie from the datasheet points each is drawn against: the
/// root mean square of a curve's difference from each point it spans,
/// relative to the point, over the points of them all, in percent. A point
/// on a decade axis is matched along the decade; a point at zero, or beyond
/// either end of its curve, is not counted. `None` where the curves span
/// none of the points.
#[must_use]
pub fn fit_error_percent<'a>(
    against: impl IntoIterator<Item = (&'a CurveData, &'a [f64], &'a [f64])>,
    log_x: bool,
) -> Option<f64> {
    let mut squares = 0.0;
    let mut counted = 0_usize;
    for (curve, x, y) in against {
        for (model, &point) in curve_at(curve, x, log_x).into_iter().zip(y) {
            if let Some(relative) = model.and_then(|model| relative_error(model, point)) {
                squares += relative * relative;
                counted += 1;
            }
        }
    }
    (counted > 0).then(|| (squares / counted as f64).sqrt() * 100.0)
}

/// How far `model` lies from the datasheet's `point`, relative to the point
/// and above it where positive; `None` where the point is no measure.
#[must_use]
pub fn relative_error(model: f64, point: f64) -> Option<f64> {
    (point != 0.0 && point.is_finite()).then(|| (model - point) / point.abs())
}

/// What `curve` passes through at each of `x`, along the decade on a decade
/// axis; `None` beyond either of its ends.
#[must_use]
pub fn curve_at(curve: &CurveData, x: &[f64], log_x: bool) -> Vec<Option<f64>> {
    let along = |value: f64| if log_x { value.log10() } else { value };
    let curve_x = curve.x.iter().map(|x| along(*x)).collect::<Vec<_>>();
    let ascending = curve_x.is_sorted();
    x.iter()
        .map(|&at| {
            (at.is_finite() && (!log_x || at > 0.0))
                .then(|| interpolate(&curve_x, &curve.y, ascending, along(at)))
                .flatten()
        })
        .collect()
}

/// The value at `at` of the curve through `xs` and `ys`, along the first of
/// its segments that spans it: found by halving where `xs` is `ascending`,
/// so that a long table of points is not a walk of the curve for each.
fn interpolate(xs: &[f64], ys: &[f64], ascending: bool, at: f64) -> Option<f64> {
    let segments = xs.len().min(ys.len()).saturating_sub(1);
    let along_segment = |index: usize| {
        let (left, right) = (xs[index], xs[index + 1]);
        if !left.is_finite() || !right.is_finite() {
            return None;
        }
        if at < left.min(right) || at > left.max(right) {
            return None;
        }
        if right == left {
            return Some(ys[index]);
        }
        let fraction = (at - left) / (right - left);
        Some(ys[index] + (ys[index + 1] - ys[index]) * fraction)
    };
    if ascending {
        // The segment that ends at or after `at`, or the next where that
        // one starts at no finite place, as a decade axis's does at zero.
        let first = xs.partition_point(|x| *x < at).saturating_sub(1);
        (first..segments).take(2).find_map(along_segment)
    } else {
        (0..segments).find_map(along_segment)
    }
}
