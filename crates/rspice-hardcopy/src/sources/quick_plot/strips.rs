//! How a printed plot stacks its strips and states its abscissa.
//!
//! A sheet opens one strip per unit under one shared abscissa, and its X row
//! states the abscissa's quantity and unit once, in the row's left gutter.
//! The page lays the same strips out top to bottom in the plot area and
//! states the abscissa the same way.

use super::*;

/// The space between two strips of one printed plot: room for the lower
/// strip's offset anchor, with no tick row between them.
pub(crate) const STRIP_GAP_UM: i64 = 4_000;
/// The least height a pane's axis can be read at.
pub(crate) const PANE_LEAST_UM: i64 = 20_000;
/// The least height of a digital lane's row, which its lettering stands in.
pub(crate) const LANE_LEAST_UM: i64 = 3_200;

/// What a printed plot's abscissa measures.
#[derive(Debug, Clone, PartialEq)]
pub struct QuickAbscissa {
    pub quantity: String,
    /// The unit its values are read in.
    pub unit: String,
    pub scale: AxisScale,
    /// How many of that unit one stored unit is.
    per_stored: f64,
}

impl QuickAbscissa {
    #[must_use]
    pub fn new(quantity: impl Into<String>, unit: impl Into<String>, scale: AxisScale) -> Self {
        Self {
            quantity: quantity.into(),
            unit: unit.into(),
            scale,
            per_stored: 1.0,
        }
    }

    /// The same abscissa, of values stored in its unit, as `units` read it.
    #[must_use]
    pub(crate) fn read_in(mut self, units: ReaderUnits) -> Self {
        let ReadUnit { name, per_stored } = units.abscissa(&self.unit);
        let name = name.to_owned();
        if name != self.unit {
            // The unit the values are stored in says what they measure: an
            // "f" in hertz is a frequency, whichever unit it is read in.
            let stored = format!(" \u{b7} {}", self.unit);
            if let Some(quantity) = self.caption().strip_suffix(&stored) {
                self.quantity = quantity.to_owned();
            }
        }
        self.unit = name;
        self.per_stored = per_stored;
        self
    }

    pub(crate) fn read_unit(&self) -> ReadUnit<'_> {
        ReadUnit {
            name: &self.unit,
            per_stored: self.per_stored,
        }
    }

    /// What the X row's gutter says beside the abscissa's values, by the
    /// rule the sheet's row says it by: "TIME · s", "FREQ · Hz",
    /// "bandwidth · Hz".
    #[must_use]
    pub fn caption(&self) -> String {
        rspice_vocabulary::quantity::axis_caption(&self.quantity, &self.unit)
    }

    /// The caption where it stands by a plot `plot_width` wide whose lowest
    /// frame ends at `foot`: in the gutter beside the values, or, too long
    /// for it, centred on the line under them, as the sheet's row places it.
    pub(crate) fn captioned(&self, foot: i64, plot_width: i64) -> SemanticPlotCaption {
        let text = self.caption();
        let wide = set_width(rspice_fonts::Role::Mono, &text, X_CAPTION_TEXT_UM);
        let position = if wide <= X_CAPTION_GUTTER_UM {
            SemanticPoint::new(PLOT_INSET_UM - X_CAPTION_GAP_UM, foot + 2_600)
        } else {
            let wide = wide.cast_signed();
            let start = (PLOT_INSET_UM + (plot_width - wide) / 2).max(0);
            SemanticPoint::new(start + wide, foot + X_CAPTION_BELOW_UM)
        };
        SemanticPlotCaption {
            text,
            position,
            anchor: SemanticCaptionAnchor::Abscissa,
        }
    }
}

/// One strip's band of the plot area: its top edge and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StripRect {
    pub(crate) top: i64,
    pub(crate) height: i64,
    /// The height of the whole plot area a point is mapped into before it
    /// is moved into this strip.
    pub(crate) area_height: i64,
}

impl StripRect {
    /// `point`, mapped into the whole plot area, moved into this strip.
    pub(crate) fn place(self, point: SemanticPoint) -> SemanticPoint {
        let plot_height = i128::from(self.area_height);
        let offset = i128::from(point.y_um - PLOT_INSET_UM) * i128::from(self.height);
        let y = i64::try_from(offset / plot_height).unwrap_or(0);
        SemanticPoint::new(point.x_um, self.top + y)
    }

    pub(crate) fn bottom(self) -> i64 {
        self.top + self.height
    }
}

/// `count` strips of equal height stacked down a plot area `plot_height`
/// tall, `STRIP_GAP_UM` apart.
pub(crate) fn strip_rects(count: usize, plot_height: i64) -> Vec<StripRect> {
    let count = i64::try_from(count.max(1)).unwrap_or(1);
    let height = (plot_height - (count - 1) * STRIP_GAP_UM) / count;
    (0..count)
        .map(|index| StripRect {
            top: PLOT_INSET_UM + index * (height + STRIP_GAP_UM),
            height,
            area_height: plot_height,
        })
        .collect()
}

/// The rows of digital lanes and the panes each page of a strip holds, in order, so that every
/// pane and every row is tall enough to read. The lanes come first, on pages of their own where
/// they need more than half of one that panes follow on.
pub(crate) fn strip_pages(lanes: usize, panes: usize, plot_height: i64) -> Vec<(usize, usize)> {
    let fit = |height: i64, each: i64| usize::try_from(height / each).unwrap_or(0);
    let pane = PANE_LEAST_UM + STRIP_GAP_UM;
    let to_a_page = fit(plot_height + STRIP_GAP_UM, pane).max(1);
    let mut pages = Vec::new();
    let mut beside = lanes;
    if panes == 0 || lanes > fit(plot_height / 2, LANE_LEAST_UM) {
        let rows = fit(plot_height, LANE_LEAST_UM).max(1);
        pages.extend(shared_out(lanes, rows).map(|rows| (rows, 0)));
        beside = 0;
    }
    if panes > 0 {
        let first = if beside == 0 {
            to_a_page
        } else {
            let lanes = i64::try_from(beside).unwrap_or(i64::MAX);
            fit(plot_height - lanes.saturating_mul(LANE_LEAST_UM), pane).max(1)
        };
        let count = 1 + panes.saturating_sub(first).div_ceil(to_a_page);
        let on_first = panes.div_ceil(count).min(first);
        pages.push((beside, on_first));
        pages.extend(shared_out(panes - on_first, to_a_page).map(|panes| (0, panes)));
    }
    pages
}

/// `count` things over as few pages as hold `most` each, as evenly as they go.
fn shared_out(count: usize, most: usize) -> impl Iterator<Item = usize> {
    let pages = count.div_ceil(most);
    (0..pages).map(move |page| count / pages + usize::from(page < count % pages))
}

/// `count` strips, the first of them of digital lanes `wanted` tall: all of the plot area where it
/// stands alone, else at most half of it and no more than leaves the others their least height,
/// the others sharing what is left.
pub(crate) fn strips_under_lanes(count: usize, plot_height: i64, wanted: i64) -> Vec<StripRect> {
    let lanes = if count > 1 {
        let others = i64::try_from(count - 1).unwrap_or(i64::MAX);
        let least = others.saturating_mul(PANE_LEAST_UM + STRIP_GAP_UM);
        wanted.min(plot_height / 2).min(plot_height - least)
    } else {
        wanted.min(plot_height)
    };
    let first = StripRect {
        top: PLOT_INSET_UM,
        height: lanes,
        area_height: plot_height,
    };
    let under = lanes + STRIP_GAP_UM;
    std::iter::once(first)
        .chain(
            (count > 1)
                .then(|| strip_rects(count - 1, plot_height - under))
                .into_iter()
                .flatten()
                .map(|rect| StripRect {
                    top: rect.top + under,
                    area_height: plot_height,
                    ..rect
                }),
        )
        .collect()
}

/// The 0 dB line each decibel strip is read against, dashed across the
/// strip where its window spans unity gain, as the sheet draws it.
pub(crate) fn decibel_references(
    frames: &[PlotFrame],
    rects: &[StripRect],
    axes: &[PlotAxis],
) -> Result<Vec<SemanticPlotGuide>, HardcopySourceError> {
    let mut guides = Vec::new();
    for (index, (frame, axis)) in frames.iter().zip(axes).enumerate() {
        let rect = &rects[axis.strip];
        if axis.unit != "dB"
            || axis.scale == AxisScale::Logarithmic
            || (index > 0 && axes[index - 1].strip == axis.strip)
            || !(frame.y_minimum < 0.0 && frame.y_maximum > 0.0)
        {
            continue;
        }
        let paths = clipped_plot_paths(
            &[(frame.x_minimum, 0.0), (frame.x_maximum, 0.0)],
            frame.x_minimum,
            frame.x_maximum,
            frame.y_minimum,
            frame.y_maximum,
            frame.plot_width,
            frame.plot_height,
        )?
        .into_iter()
        .map(|path| path.into_iter().map(|point| rect.place(point)).collect())
        .collect();
        guides.push(SemanticPlotGuide {
            paths,
            major: false,
            second: false,
            reference: true,
        });
    }
    Ok(guides)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_abscissa_is_stated_as_the_sheets_x_row_states_it() {
        let caption = |quantity: &str, unit: &str| {
            QuickAbscissa::new(quantity, unit, AxisScale::Linear).caption()
        };
        assert_eq!(caption("Time", "s"), "TIME \u{b7} s");
        assert_eq!(caption("Frequency", "Hz"), "FREQ \u{b7} Hz");
        assert_eq!(caption("vd", "V"), "vd \u{b7} V");
        // A named measurement in hertz reads its name, as on screen.
        assert_eq!(caption("bandwidth", "Hz"), "bandwidth \u{b7} Hz");
        assert_eq!(caption("", "UI"), "UI");
        assert_eq!(caption("Mode", ""), "MODE");
        // A frequency read in radians per second is still named as one.
        let radians = |quantity: &str| {
            let units = ReaderUnits {
                frequency: rspice_vocabulary::quantity::FrequencyDisplay::RadiansPerSecond,
                ..ReaderUnits::default()
            };
            let hertz = QuickAbscissa::new(quantity, "Hz", AxisScale::Linear);
            hertz.read_in(units).caption()
        };
        assert_eq!(radians("f"), "FREQ \u{b7} rad/s");
        assert_eq!(radians("Offset frequency"), "OFFSET \u{b7} rad/s");
        assert_eq!(radians("bandwidth"), "bandwidth \u{b7} rad/s");
    }

    /// A page 150.8 mm tall holds 6 panes of 20 mm with 4 mm between them, 47 rows of 3.2 mm, or
    /// 23 rows in its upper half.
    #[test]
    fn a_strip_is_shared_out_over_pages_it_can_be_read_on() {
        let pages = |lanes, panes| strip_pages(lanes, panes, PlotArea::PAGE.plot_height);
        assert_eq!(pages(0, 6), [(0, 6)]);
        assert_eq!(pages(0, 7), [(0, 4), (0, 3)]);
        assert_eq!(pages(47, 0), [(47, 0)]);
        assert_eq!(pages(48, 0), [(24, 0), (24, 0)]);
        // Four rows leave 138 mm, room for five panes and the space over each.
        assert_eq!(pages(4, 5), [(4, 5)]);
        assert_eq!(pages(4, 6), [(4, 3), (0, 3)]);
        assert_eq!(pages(23, 3), [(23, 3)]);
        assert_eq!(pages(24, 1), [(24, 0), (0, 1)]);
        assert!(pages(0, 0).is_empty());
    }

    #[test]
    fn strips_share_the_plot_area_and_one_strip_fills_it() {
        let plot_height = PLOT_HEIGHT_UM - 2 * PLOT_INSET_UM;
        let one = strip_rects(1, plot_height);
        assert_eq!(
            one,
            [StripRect {
                top: PLOT_INSET_UM,
                height: plot_height,
                area_height: plot_height,
            }]
        );
        let point = SemanticPoint::new(5, PLOT_INSET_UM + 1_234);
        assert_eq!(one[0].place(point), point);
        let three = strip_rects(3, plot_height);
        assert_eq!(three[1].top, three[0].bottom() + STRIP_GAP_UM);
        assert!(three[2].bottom() <= PLOT_INSET_UM + plot_height);
    }
}
