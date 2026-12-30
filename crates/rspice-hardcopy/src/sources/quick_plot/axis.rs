//! How a printed plot's axes map their quantities, and what they rule.
//!
//! The printed page used one mapping for every sheet: value minus minimum,
//! over the span, across the frame. That is the right mapping for a time
//! sweep and the wrong one for a frequency response, where the reader is
//! looking at decades — so a 1 Hz to 1 MHz Bode plot printed with its first
//! five decades squeezed against the left margin and nine evenly spaced
//! division lines ruled across a span that has no even divisions.
//!
//! Geometry is mapped here, in source space, before anything becomes a page
//! coordinate. Exact retained samples are untouched: they travel beside the
//! geometry as IEEE-754 bit patterns, in the units the engine produced.

use super::*;

use rspice_results::number_format::tick_label;
use rspice_results::visualization_document::AxisScale;
use rspice_vocabulary::quantity::{AngleDisplay, FrequencyDisplay, QuantityPresentationPolicy};
use serde::{Deserialize, Serialize};

/// The widest span, in decades, over which a printed axis rules its mantissas.
///
/// Beyond this the minor lines stop being a grid and become a wash, so only
/// the decade lines themselves are ruled. It is the span the axis covers, not
/// a count of whole decades that happen to fall inside it — the screen rules
/// by span (`ui::plot::scale::minor_grid_values`) and the page has to agree,
/// or the same sweep is a grid on one and a wash on the other.
const MINOR_DECADE_LIMIT: f64 = 6.0;

/// The unit an axis is read in: its name, and how many of it one stored unit
/// is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ReadUnit<'a> {
    pub name: &'a str,
    pub per_stored: f64,
}

impl<'a> ReadUnit<'a> {
    /// `unit`, in which the values are stored.
    pub(crate) fn stored(unit: &'a str) -> Self {
        Self {
            name: unit,
            per_stored: 1.0,
        }
    }
}

/// The units the reader has frequencies and phases shown in. An axis on paper
/// is lettered in them as the sheet's own axis is: its values are named in the
/// reader's unit, and stand where they do in the stored one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderUnits {
    pub frequency: FrequencyDisplay,
    pub angle: AngleDisplay,
}

impl ReaderUnits {
    fn policy(self) -> QuantityPresentationPolicy {
        QuantityPresentationPolicy {
            frequency_display: self.frequency,
            angle_display: self.angle,
            ..QuantityPresentationPolicy::default()
        }
    }

    /// How an abscissa stored in `unit` is read.
    pub(crate) fn abscissa(self, unit: &str) -> ReadUnit<'_> {
        if unit != "Hz" {
            return ReadUnit::stored(unit);
        }
        let (per_stored, _, name) = self.policy().frequency_axis_transform();
        ReadUnit { name, per_stored }
    }

    /// How an ordinate stored in `unit` is read.
    pub(crate) fn ordinate(self, unit: &str) -> ReadUnit<'_> {
        let (per_degree, _, name) = self.policy().degree_axis_transform();
        match unit {
            "\u{b0}" => ReadUnit {
                name,
                per_stored: per_degree,
            },
            "rad" if name != "rad" => ReadUnit {
                name,
                per_stored: 180.0 / std::f64::consts::PI,
            },
            _ => ReadUnit::stored(unit),
        }
    }
}

/// Project a source value into the space the page is laid out in.
///
/// Only the logarithmic axis moves. Decibels and degrees are already the
/// quantity the sheet plots, and mapping them again would square a scale that
/// has been applied once.
pub(crate) fn project(scale: AxisScale, value: f64) -> Option<f64> {
    match scale {
        AxisScale::Logarithmic => (value > 0.0 && value.is_finite()).then(|| value.log10()),
        AxisScale::Linear | AxisScale::Decibels | AxisScale::PhaseDegrees => {
            value.is_finite().then_some(value)
        }
    }
}

/// Resolve both axes in source space before mapping ticks to the page.
/// Offset labels retain their anchor as a caption, as on the interactive plot.
pub fn plot_axes(
    x_scale: AxisScale,
    y_scale: AxisScale,
    frame: &PlotFrame,
) -> Result<(Vec<SemanticAxisTick>, Vec<SemanticPlotCaption>), HardcopySourceError> {
    let mut ticks = Vec::new();
    let mut captions = Vec::new();
    for (kind, scale, label, y) in [
        (
            SemanticAxisKind::Horizontal,
            x_scale,
            "x",
            PLOT_HEIGHT_UM - 1_500,
        ),
        (SemanticAxisKind::Vertical, y_scale, "y", 9_000),
    ] {
        let (rules, anchor) = ruled_axis(kind, scale, frame, ReadUnit::stored(""))?;
        ticks.extend(rules);
        if let Some(anchor) = anchor {
            captions.push(SemanticPlotCaption::new(
                format!("{label}: {anchor}"),
                SemanticPoint::new(PLOT_INSET_UM, y),
            ));
        }
    }
    Ok((ticks, captions))
}

/// One axis of `frame`, ruled in source space and mapped to the page, and
/// the anchor its ticks are offsets from when they are offsets, both read in
/// `unit`.
pub(super) fn ruled_axis(
    kind: SemanticAxisKind,
    scale: AxisScale,
    frame: &PlotFrame,
    unit: ReadUnit<'_>,
) -> Result<(Vec<SemanticAxisTick>, Option<String>), HardcopySourceError> {
    let (min, max) = match kind {
        SemanticAxisKind::Horizontal => (frame.x_minimum, frame.x_maximum),
        SemanticAxisKind::Vertical | SemanticAxisKind::Secondary => {
            (frame.y_minimum, frame.y_maximum)
        }
    };
    if !min.is_finite() || !max.is_finite() || min >= max || !(max - min).is_finite() {
        return Err(HardcopySourceError::InvalidResultRange);
    }
    let mut anchor = None;
    let rules = if scale == AxisScale::Logarithmic {
        logarithmic_rules(min, max, unit.per_stored)
    } else {
        let mut axis = rspice_results::plot_axis::linear_ticks(min, max, 6);
        rspice_results::plot_axis::name_ticks_in_unit(
            &mut axis.ticks,
            axis.anchor,
            axis.step,
            (unit.per_stored, 0.0),
        );
        axis.anchor = axis.anchor.map(|anchor| anchor * unit.per_stored);
        axis.step *= unit.per_stored;
        anchor = rspice_results::plot_axis::anchor_label(&axis, unit.name);
        axis.ticks
            .into_iter()
            .map(|(value, label)| (value, label, true))
            .collect()
    };
    Ok((mapped_rules(kind, frame, rules)?, anchor))
}

/// One axis of `frame` ruled at `values`, each named in `unit` as the sheet
/// names a tick it places itself.
pub(super) fn ruled_at(
    kind: SemanticAxisKind,
    frame: &PlotFrame,
    values: &[f64],
    unit: ReadUnit<'_>,
) -> Result<Vec<SemanticAxisTick>, HardcopySourceError> {
    mapped_rules(
        kind,
        frame,
        values
            .iter()
            .map(|&value| (value, tick_label(value * unit.per_stored), true))
            .collect(),
    )
}

/// `rules` inside `frame`, mapped to the page.
fn mapped_rules(
    kind: SemanticAxisKind,
    frame: &PlotFrame,
    rules: Vec<(f64, String, bool)>,
) -> Result<Vec<SemanticAxisTick>, HardcopySourceError> {
    let (min, max) = match kind {
        SemanticAxisKind::Horizontal => (frame.x_minimum, frame.x_maximum),
        SemanticAxisKind::Vertical | SemanticAxisKind::Secondary => {
            (frame.y_minimum, frame.y_maximum)
        }
    };
    let mut ticks = Vec::new();
    for (value, label, major) in rules {
        if value < min || value > max {
            continue;
        }
        let (start, end) = match kind {
            SemanticAxisKind::Horizontal => ((value, frame.y_minimum), (value, frame.y_maximum)),
            SemanticAxisKind::Vertical | SemanticAxisKind::Secondary => {
                ((frame.x_minimum, value), (frame.x_maximum, value))
            }
        };
        let point = |(x, y)| {
            map_plot_point(
                (x, y),
                frame.x_minimum,
                frame.y_minimum,
                frame.x_span,
                frame.y_span,
                frame.plot_width,
                frame.plot_height,
            )
        };
        ticks.push(SemanticAxisTick {
            axis: kind,
            start: point(start)?,
            end: point(end)?,
            label,
            major,
            ink: None,
        });
    }
    Ok(ticks)
}

fn logarithmic_rules(min: f64, max: f64, per_stored: f64) -> Vec<(f64, String, bool)> {
    let first = min.ceil() as i32;
    let last = max.floor() as i32;
    let mut rules = Vec::new();
    for decade in first..=last {
        let value = 10.0_f64.powi(decade);
        if value.is_finite() && value > 0.0 {
            let label = tick_label(value * per_stored);
            rules.push((f64::from(decade), label, true));
        }
    }
    if max - min > MINOR_DECADE_LIMIT {
        return rules;
    }
    let promote = rules.is_empty();
    for decade in min.floor() as i32..=max.floor() as i32 {
        for mantissa in 2..10 {
            let position = f64::from(decade) + f64::from(mantissa).log10();
            if position <= min || position >= max {
                continue;
            }
            let value = 10.0_f64.powf(position);
            if !value.is_finite() || value <= 0.0 {
                continue;
            }
            let label = if promote {
                tick_label(value * per_stored)
            } else {
                String::new()
            };
            rules.push((position, label, promote));
        }
    }
    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logarithmic_ordinates_are_mapped_as_decades() {
        let mut frame = log_frame(0.0, 2.0);
        frame.y_maximum = 2.0;
        frame.y_span = 2.0;
        let (ticks, _) = plot_axes(AxisScale::Linear, AxisScale::Logarithmic, &frame).unwrap();
        let major: Vec<_> = ticks
            .iter()
            .filter(|tick| tick.axis == SemanticAxisKind::Vertical && tick.major)
            .collect();
        assert_eq!(
            major
                .iter()
                .map(|tick| tick.label.as_str())
                .collect::<Vec<_>>(),
            vec!["1", "10", "100"]
        );
        let first = major[0].start.y_um - major[1].start.y_um;
        let second = major[1].start.y_um - major[2].start.y_um;
        assert!(
            first.abs_diff(second) <= 1,
            "equal decades may differ only by micrometre rounding"
        );
    }

    /// A frame over `[10^x_minimum, 10^x_maximum]`, already in log space.
    fn log_frame(x_minimum: f64, x_maximum: f64) -> PlotFrame {
        PlotFrame {
            x_minimum,
            x_maximum,
            y_minimum: 0.0,
            y_maximum: 1.0,
            x_span: x_maximum - x_minimum,
            y_span: 1.0,
            plot_width: PLOT_WIDTH_UM - 2 * PLOT_INSET_UM,
            plot_height: PLOT_HEIGHT_UM - 2 * PLOT_INSET_UM,
        }
    }

    fn ticks(x_minimum: f64, x_maximum: f64) -> Vec<SemanticAxisTick> {
        plot_axes(
            AxisScale::Logarithmic,
            AxisScale::Linear,
            &log_frame(x_minimum, x_maximum),
        )
        .expect("the frame is inside the page")
        .0
        .into_iter()
        .filter(|tick| tick.axis == SemanticAxisKind::Horizontal)
        .collect()
    }

    /// The screen rules its minor lines by the span the axis covers; the page
    /// counted whole decades that happened to fall inside it. A sweep from
    /// 3.16 Hz to 7.9 MHz spans 6.4 decades and contains 6 whole ones, so the
    /// page washed it in minor lines the sheet had already stood down. A
    /// sweep from 1 Hz to 1 MHz spans exactly 6 and contains 7, so the page
    /// dropped minor lines the sheet was drawing.
    #[test]
    fn minor_lines_stand_down_by_the_span_the_screen_measures() {
        let wash = ticks(0.5, 6.9);
        assert!(
            wash.iter().all(|tick| tick.major),
            "6.4 decades is past the point where minor lines read as a grid"
        );

        let ruled = ticks(0.0, 6.0);
        assert!(
            ruled.iter().any(|tick| !tick.major),
            "a sweep of exactly six decades rules its minor lines on the sheet"
        );
    }

    /// A sub-decade sweep is ruled *and captioned* at its mantissas.
    ///
    /// 1.9 kHz to 8.5 kHz contains no whole decade at all, so the page
    /// produced no rules whatever and fell back on the frame's even divisions
    /// — ten equal slices of a span that has no equal slices.
    ///
    /// Ruling them was half of it. The screen is the oracle for what an axis
    /// says, and inside a decade `ui::plot::scale::decade_ticks` degrades its
    /// ladder to captioned mantissas — precisely because a log axis with no
    /// numbers on it is useless at the one zoom a reader measures at. The
    /// page shipped the same mantissas as uncaptioned minors, and
    /// `plot_grid` draws no caption for an empty label, so a window narrower
    /// than a decade printed with no frequency captions anywhere on it. The
    /// assertion below therefore reads the other way round from the one this
    /// test first froze.
    #[test]
    fn a_sub_decade_sweep_is_ruled_and_captioned_at_its_mantissas() {
        let ticks = ticks(1900.0_f64.log10(), 8500.0_f64.log10());
        assert!(
            !ticks.is_empty(),
            "a sub-decade frequency sweep printed with no logarithmic ruling at all"
        );
        // 2 through 8 kHz lie inside the window. There is no decade boundary
        // in it, so these are the only captions the axis can carry.
        assert_eq!(ticks.len(), 7);
        assert!(
            ticks.iter().all(|tick| tick.major),
            "the only rules on a sub-decade page were the ones that print no caption"
        );
        assert_eq!(
            ticks
                .iter()
                .map(|tick| tick.label.as_str())
                .collect::<Vec<_>>(),
            ["2k", "3k", "4k", "5k", "6k", "7k", "8k"]
        );
    }

    /// A decade rules eight interior mantissas — 2 through 9 — not nine.
    #[test]
    fn one_decade_rules_eight_interior_mantissas() {
        let ticks = ticks(1.0, 2.0);
        assert_eq!(ticks.iter().filter(|tick| tick.major).count(), 2);
        assert_eq!(ticks.iter().filter(|tick| !tick.major).count(), 8);
    }
}
