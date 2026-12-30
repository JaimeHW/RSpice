//! Periodic stability on the unit circle: each Floquet multiplier of a PSS
//! orbit drawn on the complex plane, beside a table of its magnitude, phase,
//! exponent, verdict and margin.

use crate::fft::view::columns::{Fitting, fitted_widths};
use crate::presentation::{PlotView, angle_readout, well_hint, with_table_state};
use crate::printed::{PrintedTable, printed_card, printed_table};
use crate::strip::{self, LegendChip};
use egui::Ui;
use rspice_results::floquet::{FloquetOrbitKindEvidence, FloquetStabilityVerdictEvidence};
use rspice_results::result_presentation::ResultIdentity;
use rspice_ui_kit::accessibility::counted;
use rspice_ui_kit::panels::section_header;
use rspice_ui_kit::plot::{self, Axis, PlotSpec, XScale, fmt_column_reading};
use rspice_ui_kit::tokens::Tokens;
use rspice_ui_kit::widgets::table::{Align, Cell, Column, DataTable, SortKey, Tone};
use rspice_vocabulary::quantity::{AngleDisplay, QuantityPresentationPolicy};

/// One Floquet mode of the orbit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloquetMode {
    /// The multiplier μ, real and imaginary parts.
    pub multiplier: (f64, f64),
    /// The exponent λ with μ = e^{λT}: its real part in 1/s, its imaginary
    /// part in rad/s.
    pub exponent: (f64, f64),
    /// The autonomous orbit's phase mode, which sits at 1 by construction.
    pub trivial: bool,
}

/// What one mode says about the orbit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeVerdict {
    /// The autonomous orbit's phase mode: no verdict of its own.
    Phase,
    Stable,
    /// On the unit circle, within the run's band.
    Marginal,
    Unstable,
}

impl ModeVerdict {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Phase => "Phase mode",
            Self::Stable => "Stable",
            Self::Marginal => "Marginal",
            Self::Unstable => "Unstable",
        }
    }
}

impl FloquetMode {
    pub fn magnitude(&self) -> f64 {
        self.multiplier.0.hypot(self.multiplier.1)
    }

    pub fn angle_rad(&self) -> f64 {
        self.multiplier.1.atan2(self.multiplier.0)
    }

    /// The decibels the multiplier sits inside the unit circle, −20 log₁₀|μ|:
    /// negative outside it. The phase mode has none.
    pub fn margin_db(&self) -> Option<f64> {
        (!self.trivial).then(|| -20.0 * self.magnitude().log10())
    }

    /// The mode's verdict where a magnitude past 1 + `band` is unstable and
    /// one within `band` of 1 is marginal, as the run classified the orbit.
    pub fn verdict(&self, band: f64) -> ModeVerdict {
        let magnitude = self.magnitude();
        if self.trivial {
            ModeVerdict::Phase
        } else if magnitude > 1.0 + band {
            ModeVerdict::Unstable
        } else if magnitude >= (1.0 - band).max(0.0) {
            ModeVerdict::Marginal
        } else {
            ModeVerdict::Stable
        }
    }
}

/// The exponent of a multiplier over a period of `period_s`: λ = ln(μ)/T on
/// the principal branch.
pub fn exponent_of(multiplier: (f64, f64), period_s: f64) -> (f64, f64) {
    let (re, im) = multiplier;
    (re.hypot(im).ln() / period_s, im.atan2(re) / period_s)
}

/// The modes that outlast one period, and how many do not: a multiplier
/// within rounding of zero, against the largest, is a mode the period
/// wipes out, as a coordinate with no memory of its own. Its exponent has no
/// finite value to read, so the sheet counts such modes rather than listing
/// them.
pub fn lasting_modes(modes: Vec<FloquetMode>) -> (Vec<FloquetMode>, usize) {
    let largest = modes
        .iter()
        .map(FloquetMode::magnitude)
        .filter(|magnitude| magnitude.is_finite())
        .fold(1.0, f64::max);
    // Eigenvalues of a computed matrix are resolved to about the size of
    // its rounding, n·ε times its norm.
    let floor = modes.len() as f64 * f64::EPSILON * largest;
    let total = modes.len();
    let lasting: Vec<FloquetMode> = modes
        .into_iter()
        .filter(|mode| mode.trivial || mode.magnitude() > floor)
        .collect();
    let vanished = total - lasting.len();
    (lasting, vanished)
}

/// One orbit's Floquet spectrum and the run's verdict on it.
pub struct FloquetData {
    pub label: String,
    /// The kind of run, as the sheet's header tags it.
    pub kind: &'static str,
    /// The modes that outlast one period.
    pub modes: Vec<FloquetMode>,
    /// How many modes vanish within one period.
    pub vanished: usize,
    /// The half-width about the unit circle the run read as marginal; past
    /// 1 + `band` a mode is unstable.
    pub band: f64,
    pub verdict: FloquetStabilityVerdictEvidence,
    pub orbit: FloquetOrbitKindEvidence,
    pub period_s: f64,
}

impl FloquetData {
    /// The smallest margin of any mode with one.
    pub fn min_margin_db(&self) -> Option<f64> {
        self.modes
            .iter()
            .filter_map(FloquetMode::margin_db)
            .min_by(f64::total_cmp)
    }

    pub fn unstable_count(&self) -> usize {
        self.modes
            .iter()
            .filter(|mode| mode.verdict(self.band) == ModeVerdict::Unstable)
            .count()
    }
}

pub const fn verdict_label(verdict: FloquetStabilityVerdictEvidence) -> &'static str {
    match verdict {
        FloquetStabilityVerdictEvidence::Stable => "Stable",
        FloquetStabilityVerdictEvidence::Unstable => "Unstable",
        FloquetStabilityVerdictEvidence::Marginal => "Marginal",
        FloquetStabilityVerdictEvidence::Indeterminate => "Indeterminate",
    }
}

/// The run's verdict.
pub fn verdict_text(data: &FloquetData) -> String {
    verdict_label(data.verdict).to_owned()
}

/// What the sheet's interaction asked of the host.
pub struct FloquetResponse {
    pub plot: plot::PlotResponse,
    pub pin_changed: bool,
}

/// Draw the multipliers on the plane with the unit circle, and the table
/// beside it. A mode selected in the table or clicked on the plane is
/// `pin`.
pub fn show(
    ui: &mut Ui,
    data: Option<(ResultIdentity, &FloquetData)>,
    view: &mut PlotView,
    pin: &mut Option<(usize, usize)>,
    cache: &mut plot::DecimationCache,
    quantity_policy: &QuantityPresentationPolicy,
    digits: usize,
) -> Option<FloquetResponse> {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let Some((result, data)) = data else {
        well_hint(ui, "No Floquet multipliers — run a PSS");
        return None;
    };
    let colour = |verdict: ModeVerdict| match verdict {
        ModeVerdict::Phase => c.text_dim,
        ModeVerdict::Stable => c.traces[0],
        ModeVerdict::Marginal => c.warn,
        ModeVerdict::Unstable => c.err,
    };
    let legend = [
        LegendChip {
            name: "stable",
            color: colour(ModeVerdict::Stable),
            on: true,
            glyph: strip::LegendGlyph::Cross,
        },
        LegendChip {
            name: "marginal",
            color: colour(ModeVerdict::Marginal),
            on: true,
            glyph: strip::LegendGlyph::Cross,
        },
        LegendChip {
            name: "unstable",
            color: colour(ModeVerdict::Unstable),
            on: true,
            glyph: strip::LegendGlyph::Cross,
        },
    ];
    let drawing_view = *view;
    // The sheet bar already names the analysis.
    strip::StripHeader::new("FLOQUET", &count_text(data), &legend).show(ui);

    // The unit circle and every multiplier, on one scale.
    let boundary = 1.0 + data.band;
    let extent = data
        .modes
        .iter()
        .map(FloquetMode::magnitude)
        .filter(|magnitude| magnitude.is_finite())
        .fold(boundary, f64::max)
        * 1.15;
    let (x0, x1) = drawing_view.x.unwrap_or((-extent, extent));
    let (y0, y1) = drawing_view.y.unwrap_or((-extent, extent));
    let detail = format!(
        "{} · {}; {}",
        data.kind,
        count_text(data),
        verdict_text(data)
    );
    let mut spec = PlotSpec::new(
        real_axis((x0, x1)),
        XScale::Linear,
        imaginary_axis((y0, y1)),
    )
    .accessible_name("Floquet multipliers on the unit circle")
    .pinch_zooms_both_axes()
    .with_y_without_unit("IM")
    .accessible_detail(&detail);
    // Both axes through the origin, alike.
    spec.ref_lines.push(plot::RefLine { y: 0.0 });
    spec.x_ref_lines.push(0.0);

    let places: Vec<(f64, f64)> = data.modes.iter().map(|mode| mode.multiplier).collect();
    let glyphs: Vec<(ModeVerdict, egui::Color32)> = data
        .modes
        .iter()
        .map(|mode| {
            let verdict = mode.verdict(data.band);
            (verdict, colour(verdict))
        })
        .collect();
    let underlay_places = places.clone();
    let circle = c.text_faint;
    let band = data.band;
    spec.underlay = Some(Box::new(move |painter, mapper| {
        let origin = egui::pos2(mapper.x(0.0), mapper.y(0.0));
        let unit = (mapper.x(1.0) - mapper.x(0.0)).abs();
        painter.circle_stroke(origin, unit, egui::Stroke::new(1.2, circle));
        // A boundary the run set past the unit circle, dashed.
        if band > 0.0 {
            let radius = unit * (1.0 + band) as f32;
            let steps = 96;
            for step in (0..steps).step_by(2) {
                let angle = |k: usize| std::f32::consts::TAU * k as f32 / steps as f32;
                let at = |a: f32| origin + radius * egui::vec2(a.cos(), -a.sin());
                painter.line_segment(
                    [at(angle(step)), at(angle(step + 1))],
                    egui::Stroke::new(1.0, circle),
                );
            }
        }
        for (&(x, y), &(verdict, color)) in underlay_places.iter().zip(&glyphs) {
            let center = egui::pos2(mapper.x(x), mapper.y(y));
            if verdict == ModeVerdict::Phase {
                painter.circle_stroke(center, 4.5, egui::Stroke::new(1.8, color));
            } else {
                let r = 4.5;
                let stroke = egui::Stroke::new(1.8, color);
                painter.line_segment(
                    [center + egui::vec2(-r, -r), center + egui::vec2(r, r)],
                    stroke,
                );
                painter.line_segment(
                    [center + egui::vec2(-r, r), center + egui::vec2(r, -r)],
                    stroke,
                );
            }
        }
    }));

    let (plane_area, table_area) = crate::presentation::plane_over_table(
        ui,
        ui.available_rect_before_wrap(),
        data.modes.len(),
    );
    let mut plot_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(plane_area)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    // The plane fills its area with one unit as long on both axes, so the
    // circle stays round. Twice: the Y gutter is as wide as the labels of
    // the range it shows.
    let mut ranges = ((x0, x1), (y0, y1));
    for _ in 0..2 {
        let plot = plot::plot_rect(&plot_ui, &spec).size();
        ranges = plot::equal_scale_ranges(plot, (x0, x1), (y0, y1));
        spec.x = real_axis(ranges.0);
        spec.y = imaginary_axis(ranges.1);
    }
    let response = plot::show(&mut plot_ui, &spec, cache, None, None);
    if response.view.any() {
        let change = crate::presentation::equal_scale_view_change(
            ranges.0,
            ranges.1,
            response.view,
            response.plot_rect.size(),
        );
        view.apply(&change);
    }

    let mut hovered = None;
    if let Some(pointer) = response.response.hover_pos()
        && response.plot_rect.contains(pointer)
    {
        let mut best = 16.0f32 * 16.0;
        for (index, &place) in places.iter().enumerate() {
            let pos =
                crate::presentation::xy_screen_pos(response.plot_rect, place, ranges.0, ranges.1);
            let d2 = pos.distance_sq(pointer);
            if d2 < best {
                best = d2;
                hovered = Some((0, index));
            }
        }
    }
    let mut pin_changed = false;
    if response.response.clicked() {
        *pin = match hovered {
            Some(hit) if *pin == Some(hit) => None,
            hit => hit,
        };
        pin_changed = true;
    }
    let pinned = pin.filter(|(_, index)| *index < data.modes.len());
    if let Some((_, index)) = hovered.or(pinned) {
        let mode = &data.modes[index];
        let pos = crate::presentation::xy_screen_pos(
            response.plot_rect,
            places[index],
            ranges.0,
            ranges.1,
        );
        let color = colour(mode.verdict(data.band));
        let painter = plot_ui.painter();
        if pinned == hovered.or(pinned) {
            painter.circle_stroke(pos, 8.0, egui::Stroke::new(1.8, color));
        }
        painter.circle_stroke(pos, 6.0, egui::Stroke::new(1.5, c.accent));
        let mut rows = vec![
            (
                "|μ|".to_owned(),
                fmt_column_reading(mode.magnitude(), "", digits),
            ),
            (
                "∠μ".to_owned(),
                angle_readout(quantity_policy, mode.angle_rad(), digits),
            ),
        ];
        if let Some(margin) = mode.margin_db() {
            rows.push(("Margin".to_owned(), format!("{} dB", hundredths(margin))));
        }
        let title = format!("μ{}", index + 1);
        crate::presentation::point_card(&plot_ui, response.plot_rect, pos, &title, color, &rows);
    }

    let mut table_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(table_area)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    pin_changed |= mode_table(&mut table_ui, (result, data), pin, quantity_policy, digits);
    Some(FloquetResponse {
        plot: response,
        pin_changed,
    })
}

/// A multiplier's real part: dimensionless, named in the X row.
fn real_axis(range: (f64, f64)) -> Axis {
    Axis::linear(range.0, range.1, "").with_label("Re")
}

/// A multiplier's imaginary part: dimensionless, named at the head of the
/// Y column.
fn imaginary_axis(range: (f64, f64)) -> Axis {
    Axis::linear(range.0, range.1, "").with_label("Im")
}

/// A margin to the hundredth of a decibel, as every decibel column of the
/// Results details reads.
fn hundredths(decibels: f64) -> String {
    crate::presentation::fixed_places(decibels, crate::presentation::DECIBEL_PLACES)
}

/// How many modes the sheet lists, and how many vanish within a period.
fn count_text(data: &FloquetData) -> String {
    let modes = counted(data.modes.len(), "multiplier", "multipliers");
    match data.vanished {
        0 => modes,
        1 => format!("{modes} · 1 more vanishes within one period"),
        vanished => format!("{modes} · {vanished} more vanish within one period"),
    }
}

/// A cell holding a number whose column head carries its unit, read as
/// every Results column is.
fn figure(value: f64, digits: usize) -> Cell {
    Cell::number(fmt_column_reading(value, "", digits)).sort_by(SortKey::Number(value))
}

/// A cell holding a rate whose column head carries its unit. A spectrum's
/// rates span decades, so every row takes an SI suffix (`−230.9k`,
/// `−4.409M`) and the column reads in one notation.
fn rate(value: f64, digits: usize) -> Cell {
    Cell::number(rspice_results::number_format::fmt_si_suffixed(
        value, digits,
    ))
    .sort_by(SortKey::Number(value))
}

/// The sheet's tables in its words, for a printed page: every mode, and the
/// card's verdict and figures.
pub fn printed(
    data: &FloquetData,
    quantity_policy: &QuantityPresentationPolicy,
    digits: usize,
) -> Vec<(String, PrintedTable)> {
    let card = stability_rows(data, digits)
        .into_iter()
        .map(|(name, reading, _)| (name, reading));
    vec![
        (
            "Floquet multipliers".to_owned(),
            printed_table(
                mode_heads(quantity_policy),
                mode_rows(data, quantity_policy, digits),
            ),
        ),
        ("Stability".to_owned(), printed_card(card)),
    ]
}

/// The mode table's heads, the angle's in the unit the reader shows angles in.
fn mode_heads(quantity_policy: &QuantityPresentationPolicy) -> [&'static str; 7] {
    [
        "#",
        "|μ|",
        match quantity_policy.angle_display {
            AngleDisplay::Degrees => "∠μ (°)",
            AngleDisplay::Radians => "∠μ (rad)",
        },
        "Re λ (1/s)",
        "Im λ (rad/s)",
        "Margin (dB)",
        "Verdict",
    ]
}

/// The mode table's rows, one for each mode.
fn mode_rows(
    data: &FloquetData,
    quantity_policy: &QuantityPresentationPolicy,
    digits: usize,
) -> Vec<Vec<Cell>> {
    data.modes
        .iter()
        .enumerate()
        .map(|(index, mode)| {
            let angle = match quantity_policy.angle_display {
                AngleDisplay::Degrees => mode.angle_rad().to_degrees(),
                AngleDisplay::Radians => mode.angle_rad(),
            };
            let verdict = mode.verdict(data.band);
            let mut verdict_cell =
                Cell::text(verdict.label()).sort_by(SortKey::Status(match verdict {
                    ModeVerdict::Phase => 0,
                    ModeVerdict::Stable => 1,
                    ModeVerdict::Marginal => 2,
                    ModeVerdict::Unstable => 3,
                }));
            verdict_cell = match verdict {
                ModeVerdict::Unstable => verdict_cell.toned(Tone::Error),
                ModeVerdict::Marginal => verdict_cell.toned(Tone::Caution),
                ModeVerdict::Stable | ModeVerdict::Phase => verdict_cell,
            };
            vec![
                Cell::number((index + 1).to_string()).sort_by(SortKey::Number((index + 1) as f64)),
                figure(mode.magnitude(), digits),
                figure(angle, digits),
                rate(mode.exponent.0, digits),
                rate(mode.exponent.1, digits),
                mode.margin_db().map_or_else(Cell::absent, |margin| {
                    Cell::number(hundredths(margin)).sort_by(SortKey::Number(margin))
                }),
                verdict_cell,
            ]
        })
        .collect()
}

/// Every mode in a table, its selection the mode pinned on the plane.
/// Returns whether the reader selected another mode, or none.
fn mode_table(
    ui: &mut Ui,
    (result, data): (ResultIdentity, &FloquetData),
    pin: &mut Option<(usize, usize)>,
    quantity_policy: &QuantityPresentationPolicy,
    digits: usize,
) -> bool {
    let rows = mode_rows(data, quantity_policy, digits);
    let heads = mode_heads(quantity_policy);
    // Each column as wide as its words. The figures share the spare width,
    // so neither the mode's number nor its verdict takes it.
    let verdict_column = heads.len() - 1;
    let fitting: Vec<Fitting> = heads
        .iter()
        .enumerate()
        .map(|(column, head)| {
            let number = column != verdict_column;
            Fitting {
                head: (*head).to_owned(),
                tooltip: None,
                align: if number { Align::Right } else { Align::Left },
                cells: rows
                    .iter()
                    .map(|row| (row[column].text.clone(), number))
                    .collect(),
            }
        })
        .collect();
    let widths = fitted_widths(ui, &fitting);
    let columns: Vec<Column> = heads
        .iter()
        .zip(widths)
        .enumerate()
        .map(|(column, (head, width))| {
            if column == 0 {
                Column::number(*head, width)
            } else if column == verdict_column {
                Column::words(*head, width)
            } else {
                Column::name(*head, width).align(Align::Right)
            }
        })
        .collect();
    with_table_state(ui, "floquet-modes", |ui, state| {
        let pinned = pin
            .map(|(_, index)| index)
            .filter(|index| *index < data.modes.len());
        if state.selected_row() != pinned {
            match pinned {
                Some(index) => state.select(index, None),
                None => state.selection = None,
            }
        }
        let response = DataTable::new("rspice.results.floquet.modes", &columns, data.modes.len())
            .state(state)
            .freeze(1)
            .revision(result.part(("modes", digits)))
            .max_height(ui.available_height())
            .show(ui, |index| rows[index].clone());
        if response.selection_changed {
            *pin = state.selected_row().map(|index| (0, index));
            return true;
        }
        false
    })
}

/// The run's verdict and what makes it, at the reader's `digits`; with no
/// spectrum, the note `empty` says why, and with no note the section is not
/// drawn.
pub fn right_panel(ui: &mut Ui, data: Option<&FloquetData>, digits: usize, empty: Option<&str>) {
    let Some(data) = data else {
        if let Some(empty) = empty {
            section_header(ui, "Stability", None);
            crate::presentation::panel_note(ui, empty);
        }
        return;
    };
    section_header(ui, "Stability", None);
    crate::presentation::stat_table(ui, &stability_rows(data, digits));
}

/// The card's rows: the verdict and the figures it rests on.
fn stability_rows(data: &FloquetData, digits: usize) -> Vec<(&'static str, String, bool)> {
    vec![
        ("Verdict", verdict_text(data), true),
        ("Unstable modes", data.unstable_count().to_string(), false),
        (
            "Min margin",
            data.min_margin_db().map_or_else(
                || "—".to_owned(),
                |margin| format!("{} dB", hundredths(margin)),
            ),
            false,
        ),
        (
            "Boundary |μ|",
            fmt_column_reading(1.0 + data.band, "", digits),
            false,
        ),
        (
            "Orbit",
            match data.orbit {
                FloquetOrbitKindEvidence::Driven => "Driven",
                FloquetOrbitKindEvidence::Autonomous => "Autonomous",
            }
            .to_owned(),
            false,
        ),
        (
            "Period",
            fmt_column_reading(data.period_s, "s", digits),
            false,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(re: f64, im: f64) -> FloquetMode {
        FloquetMode {
            multiplier: (re, im),
            exponent: exponent_of((re, im), 1.0e-6),
            trivial: false,
        }
    }

    #[test]
    fn a_mode_reads_its_margin_exponent_and_verdict_where_the_closed_form_puts_them() {
        // μ = −1.25: 1.938 dB outside the circle, λ = (ln 1.25 + jπ)/T.
        let unstable = mode(-1.25, 0.0);
        assert!((unstable.margin_db().unwrap() + 20.0 * 1.25_f64.log10()).abs() < 1e-12);
        assert_eq!(hundredths(unstable.margin_db().unwrap()), "\u{2212}1.94");
        assert!((unstable.exponent.0 - 1.25_f64.ln() / 1.0e-6).abs() < 1e-3);
        assert!((unstable.exponent.1 - std::f64::consts::PI / 1.0e-6).abs() < 1e-3);
        assert_eq!(unstable.verdict(0.0), ModeVerdict::Unstable);
        // |0.4 ± 0.3j| = 0.5: 6.021 dB inside.
        let inside = mode(0.4, 0.3);
        assert!((inside.margin_db().unwrap() - 20.0 * 2.0_f64.log10()).abs() < 1e-12);
        assert_eq!(inside.verdict(0.0), ModeVerdict::Stable);
        // Within the run's band of the circle the mode is marginal, and
        // only past it unstable.
        assert_eq!(
            mode(1.0 + 5.0e-7, 0.0).verdict(1.0e-6),
            ModeVerdict::Marginal
        );
        assert_eq!(mode(1.0 + 5.0e-7, 0.0).verdict(0.0), ModeVerdict::Unstable);
        let phase = FloquetMode {
            trivial: true,
            ..mode(1.0, 0.0)
        };
        assert_eq!(phase.verdict(0.0), ModeVerdict::Phase);
        assert_eq!(phase.margin_db(), None);
    }

    #[test]
    fn modes_within_rounding_of_zero_are_counted_not_listed() {
        // The discontinuous boost's spectrum, in part: its slow mode, a
        // ringing pair, and modes that one period wipes out.
        let (lasting, vanished) = lasting_modes(vec![
            mode(0.9915, 0.0),
            mode(-0.09932, 0.0),
            mode(0.0, 0.0),
            mode(-7.095e-20, 0.0),
            mode(8.789e-22, 0.0),
        ]);
        assert_eq!(vanished, 3);
        let kept: Vec<f64> = lasting.iter().map(FloquetMode::magnitude).collect();
        assert_eq!(kept, [0.9915, 0.09932]);
        assert!(lasting.iter().all(|mode| mode.exponent.0.is_finite()));
        // An oscillator's phase mode stays whatever its size.
        let (lasting, vanished) = lasting_modes(vec![FloquetMode {
            trivial: true,
            ..mode(1.0, 0.0)
        }]);
        assert_eq!((lasting.len(), vanished), (1, 0));
    }
}
