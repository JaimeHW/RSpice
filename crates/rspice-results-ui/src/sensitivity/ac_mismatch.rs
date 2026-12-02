//! A retained AC mismatch study: the output's spread against frequency, and
//! the contributors that own it at the frequency the sheet is read at.
//!
//! The plot is the band; the table under it is the DC mismatch sheet's
//! contributor table read at one of the band's frequencies, which the bar
//! picks and a click on the plot moves.

use super::{kept_by_filter, listed_revision};
use crate::{
    presentation::{PlotView, angle_readout, frequency_readout, panel_note, well_hint},
    strip::{self, LegendChip, StripHeader},
};
use egui::Ui;
use rspice_results::ac_mismatch::{AcMismatchContributorEvidence, AcMismatchEvidence};
use rspice_ui_kit::{
    panels::section_header,
    plot::{self, Axis, PlotSpec, Trace, XScale, fmt_column_reading},
    tokens::Tokens,
    widgets::{
        measurement_table,
        table::{
            Cell, Column, DataTable, LineHeights, RowKey, SortKey, TextRun, fitted_standard_width,
            spare_width,
        },
    },
};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

/// How much longer than its words the Share column is: the length of the
/// bar every row draws beside its figure, the same down the column.
const SHARE_METER_W: f32 = 96.0;

#[derive(Debug, Clone, Copy)]
pub struct AcMismatchView<'a> {
    pub analysis_label: &'a str,
    pub evidence: &'a AcMismatchEvidence,
    /// The reader's significant digits, which every figure reads at.
    pub significant_digits: usize,
    /// How frequencies and angles read.
    pub quantity_policy: QuantityPresentationPolicy,
}

#[derive(Debug, Clone, Copy)]
pub enum ActiveAcMismatch<'a> {
    Ready(AcMismatchView<'a>),
    Missing,
    Invalid,
}

/// The study read at one frequency, its contributors kept by the sheet's
/// filter.
#[derive(Debug, Clone, PartialEq)]
pub struct AcMismatchPlan {
    /// The frequency the table is read at, by its place in the sweep.
    index: usize,
    /// The contributors the filter keeps, by their place in the engine's
    /// list, in their order at the read frequency.
    listed: Vec<usize>,
    /// Each contributor's rank at the read frequency, by its place in the
    /// engine's list.
    rank: Vec<usize>,
    keys: Vec<RowKey>,
    revision: u64,
    /// Running signed sum of the shares at the read frequency, in rank order
    /// over the whole list, by each contributor's place in the engine's list.
    cumulative: Vec<f64>,
}

impl AcMismatchPlan {
    /// The study read at point `index`, the contributors `filter` keeps by
    /// instance or parameter listed.
    ///
    /// The list is ranked as the DC mismatch table ranks it, largest share
    /// first, but by the shares at this frequency: the engine keeps the
    /// contributors with the largest share anywhere in the band, and which of
    /// them leads changes along it. A tie keeps the engine's order. The
    /// running share is the whole list's, so it does not move as the reader
    /// narrows the list.
    pub fn new(evidence: &AcMismatchEvidence, index: usize, filter: &str) -> Self {
        let index = index.min(evidence.frequencies.len().saturating_sub(1));
        let rows = &evidence.contributors;
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by(|a, b| {
            share_at(&rows[*b], index)
                .abs()
                .total_cmp(&share_at(&rows[*a], index).abs())
        });
        let mut rank = vec![0; rows.len()];
        let mut cumulative = vec![0.0; rows.len()];
        let mut running = 0.0;
        for (place, contributor) in order.iter().enumerate() {
            rank[*contributor] = place;
            running += share_at(&rows[*contributor], index);
            cumulative[*contributor] = running;
        }
        let listed: Vec<usize> = order
            .into_iter()
            .filter(|contributor| {
                let row = &rows[*contributor];
                kept_by_filter(filter, &[&row.instance, &row.parameter])
            })
            .collect();
        let keys: Vec<RowKey> = listed
            .iter()
            .map(|rank| {
                let row = &evidence.contributors[*rank];
                RowKey::Text(format!("{}\u{1f}{}", row.instance, row.parameter))
            })
            .collect();
        let revision = listed_revision(
            &keys,
            listed.iter().map(|rank| {
                let row = &evidence.contributors[*rank];
                [
                    Some(row.sigma_parameter),
                    Some(magnitude_at(row, index)),
                    Some(share_at(row, index)),
                ]
            }),
        ) ^ index as u64;
        Self {
            index,
            listed,
            rank,
            keys,
            revision,
            cumulative,
        }
    }

    /// The read frequency's place in the sweep.
    pub fn index(&self) -> usize {
        self.index
    }

    /// The listed contributors, by their place in the engine's list, in
    /// their order at the read frequency.
    pub fn listed(&self) -> &[usize] {
        &self.listed
    }

    /// The running share at the read frequency, by each contributor's place
    /// in the engine's list.
    pub fn cumulative(&self) -> &[f64] {
        &self.cumulative
    }
}

/// What the sheet asked for this frame.
#[derive(Default)]
pub struct AcMismatchResponse {
    /// The strip's Fit was pressed.
    pub fit: bool,
    /// The plot, when it was drawn.
    pub plot: Option<plot::PlotResponse>,
    /// The frequency a click on the plot picked, by its place in the sweep.
    pub picked: Option<usize>,
}

fn share_at(row: &AcMismatchContributorEvidence, index: usize) -> f64 {
    row.shares.get(index).copied().unwrap_or_default()
}

/// The length of a contributor's complex displacement at point `index`.
fn magnitude_at(row: &AcMismatchContributorEvidence, index: usize) -> f64 {
    let real = row
        .contribution_real
        .get(index)
        .copied()
        .unwrap_or_default();
    let imaginary = row
        .contribution_imaginary
        .get(index)
        .copied()
        .unwrap_or_default();
    real.hypot(imaginary)
}

/// A spread in the output's own unit.
fn quantity(value: f64, unit: &str, digits: usize) -> String {
    fmt_column_reading(value, unit, digits)
}

fn percent(share: f64, digits: usize) -> String {
    fmt_column_reading(share * 100.0, "%", digits)
}

/// Whether the sweep reads on a logarithmic frequency axis: every point
/// above zero, which a linear sweep from DC is not.
fn log_frequency(frequencies: &[f64]) -> bool {
    frequencies.first().is_some_and(|first| *first > 0.0)
}

/// The swept point nearest `frequency` on the axis the plot draws.
fn nearest_point(frequencies: &[f64], frequency: f64) -> Option<usize> {
    let log = log_frequency(frequencies) && frequency > 0.0;
    let coordinate = |value: f64| if log { value.log10() } else { value };
    let target = coordinate(frequency);
    frequencies
        .iter()
        .enumerate()
        .min_by(|(_, left), (_, right)| {
            (coordinate(**left) - target)
                .abs()
                .total_cmp(&(coordinate(**right) - target).abs())
        })
        .map(|(index, _)| index)
}

/// The sweep in one phrase: where it starts and stops, and how many points.
fn band_label(
    evidence: &AcMismatchEvidence,
    quantity_policy: &QuantityPresentationPolicy,
) -> String {
    match evidence.frequencies.as_slice() {
        [] => "no frequencies".to_owned(),
        [only] => format!("at {}", frequency_readout(quantity_policy, *only, 4)),
        [first, .., last] => format!(
            "{} to {} \u{b7} {} points",
            frequency_readout(quantity_policy, *first, 4),
            frequency_readout(quantity_policy, *last, 4),
            evidence.frequencies.len()
        ),
    }
}

/// The plot of the spread over the band, and the contributor table at the
/// read frequency under it.
pub fn show(
    ui: &mut Ui,
    source: ActiveAcMismatch<'_>,
    plan: Option<&AcMismatchPlan>,
    view: PlotView,
    cache: &mut plot::DecimationCache,
) -> AcMismatchResponse {
    let mut out = AcMismatchResponse::default();
    let invalid = "This AC mismatch result is invalid and cannot be displayed";
    let view_of = match source {
        ActiveAcMismatch::Ready(view) => view,
        ActiveAcMismatch::Missing => {
            well_hint(ui, "Pick an AC mismatch analysis in the data browser");
            return out;
        }
        ActiveAcMismatch::Invalid => {
            well_hint(ui, invalid);
            return out;
        }
    };
    let Some(plan) = plan else {
        well_hint(ui, invalid);
        return out;
    };
    let evidence = view_of.evidence;
    let digits = view_of.significant_digits;
    let quantities = &view_of.quantity_policy;
    let unit = evidence.output_unit.as_str();
    let frequencies = evidence.frequencies.as_slice();
    let sigma = evidence.sigma_deviation.as_slice();
    let (Some(first), Some(last)) = (frequencies.first(), frequencies.last()) else {
        well_hint(ui, invalid);
        return out;
    };

    let colors = Tokens::get(ui.ctx()).color;
    let legend = [LegendChip {
        name: "\u{3c3}",
        color: colors.traces[0],
        on: true,
        glyph: strip::LegendGlyph::Line,
    }];
    let subtitle = format!(
        "{} \u{b7} {}",
        evidence.output,
        band_label(evidence, quantities)
    );
    let header = StripHeader::new("ACMATCH", &subtitle, &legend)
        .zoomed(view.is_zoomed())
        .show(ui);
    out.fit = header.fit_clicked;

    let avail = ui.available_rect_before_wrap();
    let (plot_area, table_area) = crate::presentation::plane_over_rows(
        avail,
        plan.listed.len().max(1),
        LineHeights::standard(&Tokens::get(ui.ctx())),
    );

    let log = log_frequency(frequencies);
    let fitted_x = if last > first {
        (*first, *last)
    } else if log {
        (first / 2.0, first * 2.0)
    } else {
        (first - 1.0, first + 1.0)
    };
    let (x0, x1) = view.x.unwrap_or(fitted_x);
    let (y0, y1) = view.y.unwrap_or_else(|| {
        let high = sigma.iter().copied().fold(0.0_f64, f64::max);
        plot::padded_fit((0.0, if high > 0.0 { high } else { 1.0 }))
    });
    let (frequency_scale, frequency_offset, frequency_unit) = quantities.frequency_axis_transform();
    let x_axis = if log {
        Axis::log_decades(x0, x1, "Hz")
    } else {
        Axis::linear(x0, x1, "Hz")
    }
    .with_display_transform(frequency_scale, frequency_offset, frequency_unit);
    let y_axis = Axis::linear_with(y0, y1, unit, 6).with_label("\u{3c3}");
    let detail = format!(
        "Standard deviation of {} against frequency, {}",
        evidence.output,
        band_label(evidence, quantities)
    );
    let mut spec = PlotSpec::new(
        x_axis,
        if log { XScale::Log10 } else { XScale::Linear },
        y_axis,
    )
    .accessible_name("AC mismatch spread plot")
    .accessible_detail(&detail);
    spec.significant_digits = digits;
    spec.traces
        .push(Trace::new(frequencies, sigma, colors.traces[0]));
    let index = plan.index;
    if let (Some(frequency), Some(spread)) = (frequencies.get(index), sigma.get(index)) {
        spec.markers.push(plot::Marker {
            drop_line: true,
            ..plot::Marker::point(
                *frequency,
                *spread,
                colors.accent,
                format!(
                    "{} \u{b7} \u{3c3} {}",
                    frequency_readout(quantities, *frequency, digits),
                    quantity(*spread, unit, digits)
                ),
            )
        });
    }
    // The readout and a click both name the swept point under the pointer:
    // the table can be read only where the analysis solved.
    let readout = |frequency: f64| {
        nearest_point(frequencies, frequency).map_or_else(Vec::new, |point| {
            vec![
                (
                    "frequency".to_owned(),
                    frequency_readout(quantities, frequencies[point], digits),
                ),
                ("\u{3c3}".to_owned(), quantity(sigma[point], unit, digits)),
            ]
        })
    };
    let mut plot_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(plot_area)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    let response = plot::show(&mut plot_ui, &spec, cache, None, Some(&readout));
    out.picked = response
        .clicked_x
        .and_then(|frequency| nearest_point(frequencies, frequency))
        .filter(|point| *point != index);
    out.plot = Some(response);

    let mut table_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(table_area)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    contributor_table(&mut table_ui, view_of, plan);
    ui.advance_cursor_after_rect(avail);
    out
}

/// The contributors at the read frequency, in the engine's order: each
/// column as wide as its words, the Share column's bar one length down the
/// column, and any width over left past the last column.
fn contributor_table(ui: &mut Ui, view: AcMismatchView<'_>, plan: &AcMismatchPlan) {
    let evidence = view.evidence;
    let digits = view.significant_digits;
    let unit = evidence.output_unit.as_str();
    if evidence.contributors.is_empty() {
        well_hint(
            ui,
            "This AC mismatch result lists no contributors above its own threshold",
        );
        return;
    }
    if plan.listed.is_empty() {
        well_hint(ui, "No contributor matches the filter");
        return;
    }
    let index = plan.index;
    let rows: Vec<Vec<Cell>> = plan
        .listed
        .iter()
        .map(|contributor| {
            let row = &evidence.contributors[*contributor];
            let rank = plan.rank.get(*contributor).copied().unwrap_or_default();
            let magnitude = magnitude_at(row, index);
            let share = share_at(row, index);
            let running = plan
                .cumulative
                .get(*contributor)
                .copied()
                .unwrap_or_default();
            let figure = super::unitless(share * 100.0, digits);
            let mut share_cell = Cell::progress(
                format!("{figure} %"),
                Some(share.abs().min(1.0) as f32),
                vec![TextRun::Value(figure), TextRun::Muted(" %".to_owned())],
            )
            .sort_by(SortKey::Number(share));
            if share < 0.0 {
                share_cell =
                    share_cell.hint("Reduces the variance through its declared correlation");
            }
            vec![
                Cell::number((rank + 1).to_string()).sort_by(SortKey::Number(rank as f64)),
                Cell::text(&row.instance),
                Cell::text(&row.parameter),
                Cell::text(row.scope.tag()),
                Cell::quantity(quantity(magnitude, unit, digits))
                    .sort_by(SortKey::Number(magnitude)),
                share_cell,
                Cell::number(percent(running, digits)).sort_by(SortKey::Number(running)),
            ]
        })
        .collect();
    let fit = |head: &str, column: usize| {
        fitted_standard_width(ui, head, rows.iter().filter_map(|row| row.get(column)))
    };
    let mut columns = vec![
        Column::number("#", fit("#", 0)),
        Column::words("Instance", fit("Instance", 1)),
        Column::words("Parameter", fit("Parameter", 2)),
        Column::words("Scope", fit("Scope", 3)),
        Column::number("Contribution", fit("Contribution", 4))
            .tooltip("The length of the complex displacement one sigma of the variable makes"),
        Column::number("Share", fit("Share", 5) + SHARE_METER_W)
            .tooltip("The variable's share of the output's variance at this frequency"),
        Column::number("Cumulative", fit("Cumulative", 6)),
    ];
    let spare = spare_width(ui, &columns) > 0.0;
    if spare {
        columns.push(Column::name("", 0.0).unsortable());
    }
    crate::presentation::with_table_state(ui, "ac-mismatch-contributors", |ui, state| {
        DataTable::new(
            "rspice.results.ac-mismatch.contributors",
            &columns,
            rows.len(),
        )
        .state(state)
        .keys(&plan.keys)
        .freeze(2)
        .standard_rows()
        .revision(plan.revision ^ digits as u64)
        .max_height(ui.available_height())
        .show(ui, |row| {
            let mut cells = rows[row].clone();
            if spare {
                cells.push(Cell::empty());
            }
            cells
        });
    });
}

/// The inspector: the spread at the read frequency, as figures.
pub fn right_panel(ui: &mut Ui, source: ActiveAcMismatch<'_>, plan: Option<&AcMismatchPlan>) {
    let view = match source {
        ActiveAcMismatch::Ready(view) => view,
        ActiveAcMismatch::Missing => {
            section_header(ui, "AC mismatch", None);
            panel_note(ui, "Pick an AC mismatch analysis in the data browser.");
            return;
        }
        ActiveAcMismatch::Invalid => {
            section_header(ui, "AC mismatch", None);
            panel_note(ui, "This AC mismatch result is invalid.");
            return;
        }
    };
    section_header(ui, "AC mismatch", None);
    let Some(plan) = plan else {
        return;
    };
    let evidence = view.evidence;
    let digits = view.significant_digits;
    let quantities = &view.quantity_policy;
    let unit = evidence.output_unit.as_str();
    let index = plan.index;
    let at = |series: &[f64]| series.get(index).copied().unwrap_or_default();
    let frequency = frequency_readout(quantities, at(&evidence.frequencies), digits);
    let nominal_real = at(&evidence.nominal_real);
    let nominal_imaginary = at(&evidence.nominal_imaginary);
    let nominal = format!(
        "{} at {}",
        quantity(nominal_real.hypot(nominal_imaginary), unit, digits),
        angle_readout(quantities, nominal_imaginary.atan2(nominal_real), digits)
    );
    let deviation = at(&evidence.sigma_deviation);
    let sigma_deviation = quantity(deviation, unit, digits);
    // Magnitude and phase spreads are first-order figures the analysis
    // states only where the response is larger than its spread.
    let unstated = "not stated where the response is no larger than its spread";
    let sigma_magnitude = evidence
        .sigma_magnitude
        .get(index)
        .copied()
        .flatten()
        .map_or_else(
            || unstated.to_owned(),
            |value| quantity(value, unit, digits),
        );
    let sigma_phase = evidence
        .sigma_phase_degrees
        .get(index)
        .copied()
        .flatten()
        .map_or_else(
            || unstated.to_owned(),
            |degrees| angle_readout(quantities, degrees.to_radians(), digits),
        );
    let quoted = format!(
        "{}\u{3c3}: {}",
        evidence.sigma_multiplier,
        quantity(deviation * evidence.sigma_multiplier, unit, digits)
    );
    let listed_share: f64 = evidence
        .contributors
        .iter()
        .map(|row| share_at(row, index))
        .sum();
    let remainder = evidence.is_trimmed().then(|| {
        format!(
            "{} of variance in {} unlisted contributors",
            percent(1.0 - listed_share, digits),
            evidence
                .evaluated_contributors
                .saturating_sub(evidence.retained_contributors()),
        )
    });
    let correlations = (evidence.applied_correlations_mismatch
        + evidence.applied_correlations_process
        > 0)
    .then(|| {
        let mut parts = vec!["applied".to_owned()];
        if evidence.applied_correlations_process > 0 {
            parts.push(format!("process {}", evidence.applied_correlations_process));
        }
        if evidence.applied_correlations_mismatch > 0 {
            parts.push(format!(
                "mismatch {}",
                evidence.applied_correlations_mismatch
            ));
        }
        parts.join(" \u{b7} ")
    });
    let mut rows: Vec<(&str, &str)> = vec![
        ("Output", evidence.output.as_str()),
        ("Frequency", frequency.as_str()),
        ("Nominal", nominal.as_str()),
        ("\u{3c3} deviation", sigma_deviation.as_str()),
        ("\u{3c3} magnitude", sigma_magnitude.as_str()),
        ("\u{3c3} phase", sigma_phase.as_str()),
        ("Quoted", quoted.as_str()),
    ];
    if let Some(remainder) = remainder.as_deref() {
        rows.push(("Remainder", remainder));
    }
    if let Some(correlations) = correlations.as_deref() {
        rows.push(("Correlations", correlations));
    }
    measurement_table(ui, &rows);
}

#[cfg(any(test, feature = "test-support"))]
pub fn evidence_fixture() -> AcMismatchEvidence {
    use rspice_results::dc_mismatch::DcMismatchScopeEvidence;
    let row = |instance: &str, real: [f64; 3], shares: [f64; 3]| AcMismatchContributorEvidence {
        instance: instance.to_owned(),
        parameter: format!("{instance}V"),
        scope: DcMismatchScopeEvidence::Mismatch,
        sigma_parameter: 10.0,
        contribution_real: real.to_vec(),
        contribution_imaginary: vec![0.0; 3],
        shares: shares.to_vec(),
    };
    // Shares follow the displacements: 16 and 9 of 25 at the first point,
    // 9 and 16 at the second, all of it R1's at the third.
    AcMismatchEvidence {
        output: "V(OUT)".to_owned(),
        output_unit: "V".to_owned(),
        frequencies: vec![1.0e3, 1.0e4, 1.0e5],
        nominal_real: vec![0.5, 0.5, 0.5],
        nominal_imaginary: vec![0.0; 3],
        sigma_deviation: vec![5.0e-3, 5.0e-3, 4.0e-3],
        sigma_magnitude: vec![Some(5.0e-3), Some(5.0e-3), Some(4.0e-3)],
        sigma_phase_degrees: vec![Some(0.0), Some(0.0), Some(0.0)],
        sigma_multiplier: 3.0,
        include_mismatch: true,
        include_process: false,
        contributor_limit: 0,
        threshold: 0.0,
        applied_correlations_mismatch: 0,
        applied_correlations_process: 0,
        evaluated_contributors: 2,
        contributors: vec![
            row("R1", [4.0e-3, 3.0e-3, 4.0e-3], [0.64, 0.36, 1.0]),
            row("R2", [3.0e-3, 4.0e-3, 0.0], [0.36, 0.64, 0.0]),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::evidence_fixture as evidence;
    use super::*;

    #[test]
    fn the_table_is_read_at_the_chosen_frequency() {
        let evidence = evidence();
        assert_eq!(evidence.validate(), Ok(()));
        let first = AcMismatchPlan::new(&evidence, 0, "");
        let second = AcMismatchPlan::new(&evidence, 1, "");
        // R1 leads at the first frequency and R2 at the second, so the
        // second reads R2 first and runs its share from R2's.
        assert_eq!(first.listed(), [0, 1]);
        assert!((first.cumulative()[0] - 0.64).abs() < 1.0e-12);
        assert_eq!(second.listed(), [1, 0]);
        assert_eq!(second.rank, [1, 0]);
        assert!((second.cumulative()[1] - 0.64).abs() < 1.0e-12);
        assert!((second.cumulative()[0] - 1.0).abs() < 1.0e-12);
        assert_ne!(first.revision, second.revision);
        assert!((magnitude_at(&evidence.contributors[1], 1) - 4.0e-3).abs() < 1.0e-18);
    }

    #[test]
    fn a_read_point_past_the_sweep_reads_its_last_frequency() {
        let plan = AcMismatchPlan::new(&evidence(), 99, "");
        assert_eq!(plan.index(), 2);
    }

    #[test]
    fn the_filter_narrows_the_list_but_not_the_running_share() {
        let plan = AcMismatchPlan::new(&evidence(), 0, "r2");
        assert_eq!(plan.listed(), [1]);
        assert!((plan.cumulative()[1] - 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn a_click_picks_the_swept_point_nearest_it_on_the_log_axis() {
        let frequencies = [1.0e3, 1.0e4, 1.0e5];
        // 3 kHz is nearer 1 kHz than 10 kHz on a log axis (0.48 decade
        // against 0.52), though not on a linear one.
        assert_eq!(nearest_point(&frequencies, 3.0e3), Some(0));
        assert_eq!(nearest_point(&frequencies, 4.0e3), Some(1));
        assert_eq!(nearest_point(&frequencies, 1.0e9), Some(2));
        // A linear sweep from DC reads on a linear axis.
        assert_eq!(nearest_point(&[0.0, 1.0e3, 2.0e3], 400.0), Some(0));
    }
}
