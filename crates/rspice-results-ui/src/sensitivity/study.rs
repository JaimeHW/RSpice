//! Retained sensitivity-study charts, frequency selection and exact readouts.

use super::{
    CELL_INSET, PARAMETER_WIDTH, RANK_WIDTH, VALUE_WIDTH, chart_scale, chart_value, column_rect,
    exact_rank, exact_row, exact_sensitivity, exact_value, full_precision, kept_by_filter,
    listed_count, listed_revision, paint_cell, rank_cell, ranked_table, sensitivity_cell,
    unavailable_reason, value_width,
};
use crate::{
    presentation::{panel_note, table_row_height, well_hint},
    printed::{PrintedTable, printed_card, printed_table},
    strip::StripHeader,
    virtual_rows::RowOffsets,
};
use egui::{Sense, Ui};
use rspice_results::number_format::grouped_count;
use rspice_results::sensitivity::{
    SensitivityBasisEvidence, SensitivityStudyEvidence, SensitivityStudyRow, SensitivityValue,
};
use rspice_ui_kit::arranged::Noted as _;
use rspice_ui_kit::{
    panels::section_header,
    theme::{self, FontWeight},
    tokens::{self, Tokens},
    widgets::{
        measurement_table,
        table::{Cell, RowKey, SortKey},
    },
};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;
use std::cmp::Ordering;

const TABLE_MIN_WIDTH: f32 = RANK_WIDTH + PARAMETER_WIDTH + 360.0 + VALUE_WIDTH + PROFILE_WIDTH;

#[derive(Debug, Clone, Copy)]
pub struct StudyView<'a> {
    pub analysis_label: &'a str,
    pub evidence: &'a SensitivityStudyEvidence,
    pub quantity_policy: QuantityPresentationPolicy,
}

/// A swept frequency, in the unit Frequency display chose.
fn frequency_label(hertz: f64, quantity_policy: &QuantityPresentationPolicy) -> String {
    crate::presentation::frequency_readout(quantity_policy, hertz, 4)
}

#[derive(Debug, Clone, Copy)]
pub enum ActiveStudy<'a> {
    Ready(StudyView<'a>),
    Missing,
    Invalid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StudyPlan {
    /// The point the ranking below was built at. A ranking of one frequency
    /// says nothing about another, so it is part of the key.
    index: usize,
    /// The rows the sheet's filter keeps, ranked at the read point.
    order: Vec<usize>,
    /// Each listed row's place in the whole ranking, the first 0.
    ranks: Vec<usize>,
    /// How many rows the whole ranking holds.
    total: usize,
    /// The listed rows' identities, for the table's selection.
    keys: Vec<RowKey>,
    revision: u64,
    /// The chart's row offsets, built once with the order they address.
    offsets: RowOffsets,
    /// Largest normalized magnitude at the read point, which is the bar scale.
    max_magnitude: f64,
    /// Largest normalized magnitude anywhere in the sweep.
    ///
    /// The profile column is scaled to this rather than to each row's own
    /// range, so a row that matters nowhere paints flat beside one that
    /// dominates the band — which is the comparison the column exists to make.
    sweep_max_magnitude: f64,
    /// Where each solved point sits across the profile cell, in `[0, 1]`.
    /// Uses a linear axis when the band contains zero. One walk rather than one
    /// per painted row.
    profile_x: Vec<f32>,
}

/// Width of the per-row frequency profile.
const PROFILE_WIDTH: f32 = 132.0;
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SensitivitySheetState {
    pub frequency_index: usize,
    /// The bar's filter: the rows whose parameter or instance holds it.
    pub filter: String,
}
impl SensitivitySheetState {
    pub fn read_index(&self, evidence: &SensitivityStudyEvidence) -> usize {
        self.frequency_index
            .min(evidence.point_count().saturating_sub(1))
    }
}
/// A swept result the Contribution sheet reads at one frequency: its
/// frequencies, and what the bar's picker is called for it.
#[derive(Debug, Clone, Copy)]
pub struct SweptFrequencies<'a> {
    pub frequencies_hz: &'a [f64],
    pub label: &'static str,
}

impl<'a> SweptFrequencies<'a> {
    /// A sensitivity study's frequencies, when it was solved over a band.
    pub fn of_study(evidence: &'a SensitivityStudyEvidence) -> Option<Self> {
        let SensitivityBasisEvidence::Ac { frequencies_hz, .. } = &evidence.basis else {
            return None;
        };
        Some(Self {
            frequencies_hz,
            label: "Sensitivity frequency",
        })
    }
}

/// The frequency a result over a band is read at, on the sheet's bar.
pub(super) fn frequency_select(
    ui: &mut Ui,
    swept: SweptFrequencies<'_>,
    quantity_policy: &QuantityPresentationPolicy,
    state: &mut SensitivitySheetState,
) {
    if swept.frequencies_hz.len() < 2 {
        return;
    }
    let options: Vec<String> = swept
        .frequencies_hz
        .iter()
        .map(|frequency| frequency_label(*frequency, quantity_policy))
        .collect();
    let selected = state.frequency_index.min(options.len() - 1);
    if let Some(picked) = rspice_ui_kit::widgets::select(
        ui,
        "rspice.results.sensitivity.frequency",
        swept.label,
        &options[selected],
        &options,
        216.0,
    ) {
        state.frequency_index = picked;
    }
}
impl StudyPlan {
    pub fn index(&self) -> usize {
        self.index
    }

    pub fn max_magnitude(&self) -> f64 {
        self.max_magnitude
    }

    pub fn order(&self) -> &[usize] {
        &self.order
    }

    pub fn ranks(&self) -> &[usize] {
        &self.ranks
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn offsets(&self) -> &RowOffsets {
        &self.offsets
    }

    /// The ranking at point `index`, the rows `filter` keeps listed. The
    /// scales are the whole ranking's, so a bar keeps its length as the
    /// reader narrows the list.
    pub fn new(evidence: &SensitivityStudyEvidence, index: usize, filter: &str) -> Self {
        let ranking = ranked_rows(evidence, index);
        let max_magnitude = ranking
            .iter()
            .filter_map(|row| {
                evidence.rows[*row]
                    .normalized
                    .get(index)
                    .copied()
                    .and_then(SensitivityValue::value)
                    .map(f64::abs)
            })
            .fold(0.0_f64, f64::max);
        // The sweep-wide scale and the x positions do not depend on the point the
        // table is read at, so they are rebuilt only when the dataset moves. The
        // memo is keyed by the index as well, so they ride along; a second memo
        // keyed without it would hold the same two walks twice.
        let sweep_max_magnitude = evidence
            .rows
            .iter()
            .flat_map(|row| &row.normalized)
            .filter_map(|value| value.value().map(f64::abs))
            .fold(0.0_f64, f64::max);
        let (ranks, order): (Vec<usize>, Vec<usize>) = ranking
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, row)| kept_by_filter(filter, &[&evidence.rows[*row].parameter]))
            .unzip();
        let keys: Vec<RowKey> = order
            .iter()
            .map(|row| RowKey::Text(evidence.rows[*row].parameter.clone()))
            .collect();
        let revision = listed_revision(
            &keys,
            order.iter().map(|row| {
                let row = &evidence.rows[*row];
                [&row.normalized, &row.raw, &row.phase]
                    .map(|column| column.get(index).copied().and_then(SensitivityValue::value))
            }),
        ) ^ index as u64;
        Self {
            index,
            // Counted in rows: the chart scales them by the density's row height.
            offsets: RowOffsets::from_heights(std::iter::repeat_n(1.0, order.len())),
            total: evidence.rows.len(),
            order,
            ranks,
            keys,
            revision,
            max_magnitude,
            sweep_max_magnitude,
            profile_x: profile_positions(&evidence.basis),
        }
    }
}
fn profile_positions(basis: &SensitivityBasisEvidence) -> Vec<f32> {
    let SensitivityBasisEvidence::Ac { frequencies_hz, .. } = basis else {
        return vec![0.0];
    };
    let (Some(first), Some(last)) = (frequencies_hz.first(), frequencies_hz.last()) else {
        return Vec::new();
    };
    let coordinate = |frequency: f64| {
        if *first == 0.0 {
            frequency
        } else {
            frequency.log10()
        }
    };
    let (low, high) = (coordinate(*first), coordinate(*last));
    let span = high - low;
    frequencies_hz
        .iter()
        .map(|frequency| {
            if span > 0.0 {
                (((coordinate(*frequency) - low) / span) as f32).clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
        .collect()
}
fn ranked_rows(evidence: &SensitivityStudyEvidence, index: usize) -> Vec<usize> {
    let magnitude = |row: usize| {
        evidence.rows[row]
            .normalized
            .get(index)
            .copied()
            .and_then(SensitivityValue::value)
    };
    let mut ranked: Vec<usize> = (0..evidence.rows.len()).collect();
    ranked.sort_by(|left, right| {
        match (magnitude(*left), magnitude(*right)) {
            (Some(left), Some(right)) => right.abs().total_cmp(&left.abs()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
        .then_with(|| {
            evidence.rows[*left]
                .parameter
                .cmp(&evidence.rows[*right].parameter)
        })
    });
    ranked
}
/// The whole grid in one sentence: what was solved, over what band.
pub(super) fn basis_label(
    evidence: &SensitivityStudyEvidence,
    quantity_policy: &QuantityPresentationPolicy,
) -> String {
    match &evidence.basis {
        SensitivityBasisEvidence::Dc { .. } => "DC operating point".to_owned(),
        SensitivityBasisEvidence::Ac { frequencies_hz, .. } => match frequencies_hz.as_slice() {
            [] => "AC sweep with no frequencies".to_owned(),
            [only] => format!("AC at {}", frequency_label(*only, quantity_policy)),
            [first, .., last] => format!(
                "AC sweep {} to {} · {} points",
                frequency_label(*first, quantity_policy),
                frequency_label(*last, quantity_policy),
                grouped_count(frequencies_hz.len())
            ),
        },
    }
}

/// The one point the tables are read at, exactly enough to reproduce it.
fn read_at_label(
    evidence: &SensitivityStudyEvidence,
    index: usize,
    quantity_policy: &QuantityPresentationPolicy,
) -> String {
    evidence.frequency_at(index).map_or_else(
        || "DC operating point".to_owned(),
        |frequency| crate::presentation::frequency_readout(quantity_policy, frequency, 4),
    )
}

fn column_at(column: &[SensitivityValue<f64>], index: usize) -> SensitivityValue<f64> {
    column
        .get(index)
        .copied()
        .unwrap_or(SensitivityValue::unavailable(
            rspice_results::sensitivity::SensitivityUnavailability::OutOfRange,
        ))
}

/// One row's normalized sensitivity across the whole band.
///
/// The question a table read at one frequency cannot answer is "where in the
/// band does this variable matter", and this answers it for every visible row
/// at once, without a second sheet and without publishing thousands of
/// synthetic waveforms the saved-output contract could not type.
///
/// Drawn as ONE chained polyline rather than a stroke per segment: coincident
/// stroke edges blend to hairlines in this renderer, and a per-segment chain
/// would paint every interior point twice.
fn paint_frequency_profile(
    ui: &Ui,
    cell: egui::Rect,
    plan: &StudyPlan,
    row: &SensitivityStudyRow,
    index: usize,
    color: rspice_ui_kit::palette::Palette,
) {
    let area = cell.shrink2(egui::vec2(CELL_INSET, (cell.height() * 0.2).round()));
    if area.width() <= 1.0 || area.height() <= 1.0 || plan.sweep_max_magnitude <= 0.0 {
        return;
    }
    let painter = ui.painter().with_clip_rect(cell);
    let zero_y = area.center().y;
    let half = area.height() * 0.5;
    painter.hline(
        area.x_range(),
        zero_y,
        egui::Stroke::new(1.0, color.border.gamma_multiply(0.7)),
    );

    // Gaps where a value is unavailable: the polyline is broken there rather
    // than bridged, because a line drawn through a point the engine refused
    // would state a derivative it never computed.
    let mut chain: Vec<egui::Pos2> = Vec::new();
    let flush = |chain: &mut Vec<egui::Pos2>| {
        if chain.len() >= 2 {
            painter.add(egui::Shape::line(
                std::mem::take(chain),
                egui::Stroke::new(1.0, color.accent.gamma_multiply(0.85)),
            ));
        } else if let Some(point) = chain.pop() {
            painter.circle_filled(point, 1.25, color.accent.gamma_multiply(0.85));
        }
    };
    for (point, x) in plan.profile_x.iter().enumerate() {
        match row
            .normalized
            .get(point)
            .copied()
            .and_then(|value| value.value())
        {
            Some(value) => {
                let ratio = (value / plan.sweep_max_magnitude).clamp(-1.0, 1.0) as f32;
                chain.push(egui::pos2(
                    area.left() + area.width() * x,
                    zero_y - half * ratio,
                ));
            }
            None => flush(&mut chain),
        }
    }
    flush(&mut chain);

    // A tick at the frequency the table beside it is read at, so the row and
    // the profile are visibly one statement about one band.
    if let Some(x) = plan.profile_x.get(index) {
        let tick = area.left() + area.width() * x;
        painter.vline(
            tick,
            egui::Rangef::new(area.top(), area.bottom()),
            egui::Stroke::new(1.0, color.border_strong),
        );
    }
}

/// The ranked chart at the read point. Its values are stated at
/// `significant_digits`, the reader's Results preference.
pub fn show(
    ui: &mut Ui,
    source: ActiveStudy<'_>,
    plan: Option<&StudyPlan>,
    significant_digits: usize,
) {
    let view = match source {
        ActiveStudy::Ready(view) => view,
        ActiveStudy::Missing => {
            well_hint(ui, "Pick a sensitivity analysis in the data browser");
            return;
        }
        ActiveStudy::Invalid => {
            well_hint(
                ui,
                "This sensitivity result is invalid and cannot be displayed",
            );
            return;
        }
    };
    if view.evidence.rows.is_empty() {
        well_hint(ui, "This sensitivity result has no parameter sensitivities");
        return;
    }
    let Some(plan) = plan else {
        well_hint(
            ui,
            "This sensitivity result is invalid and cannot be displayed",
        );
        return;
    };
    let index = plan.index;
    let ranked = plan.order();
    let max_magnitude = plan.max_magnitude;
    if !max_magnitude.is_finite() {
        well_hint(
            ui,
            "This sensitivity result is invalid and cannot be displayed",
        );
        return;
    }

    let subtitle = format!(
        "{} \u{b7} {} \u{b7} {}",
        view.evidence.output,
        basis_label(view.evidence, &view.quantity_policy),
        listed_count(ranked.len(), plan.total(), "variables")
    );
    StripHeader::new("SENS", &subtitle, &[]).show(ui);
    if ranked.is_empty() {
        well_hint(ui, "No variable matches the filter");
        return;
    }

    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let row_height = table_row_height(ui);
    egui::ScrollArea::both()
        .id_salt("rspice.results.sensitivity-study")
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            // The dense row of the sheet's other tables, and the header is one
            // of them. The rows abut, each drawing its own rule, so a row's
            // pitch is its height and the plan's offsets place it exactly.
            ui.spacing_mut().item_spacing.y = 0.0;
            // The viewport is what the rows can use: measured before the
            // scroll area, the width still held the vertical bar's track,
            // and a sheet long enough to scroll cut its Value column off by
            // the bar's width.
            let value_width = value_width(ui, significant_digits);
            let width = viewport
                .width()
                .max(TABLE_MIN_WIDTH - VALUE_WIDTH + value_width);
            ui.set_min_width(width);

            // The profile column exists only where there is a band to
            // profile: a one-point study would paint a column of single dots
            // that answered nothing.
            let profile_width = if view.evidence.is_swept() {
                PROFILE_WIDTH
            } else {
                0.0
            };
            let bar_width = width - RANK_WIDTH - PARAMETER_WIDTH - value_width - profile_width;
            let bar_offset = RANK_WIDTH + PARAMETER_WIDTH;
            let value_offset = bar_offset + bar_width;
            let profile_offset = value_offset + value_width;
            let (header, _) = ui.allocate_exact_size(egui::vec2(width, row_height), Sense::hover());
            ui.painter().hline(
                header.x_range(),
                header.bottom() - 0.5,
                egui::Stroke::new(1.0, c.border),
            );

            let header_font = theme::mono(tokens::FS_0, FontWeight::Regular);
            for (offset, column_width, text, align) in [
                (0.0, RANK_WIDTH, "#", egui::Align2::LEFT_CENTER),
                (
                    RANK_WIDTH,
                    PARAMETER_WIDTH,
                    "Variable",
                    egui::Align2::LEFT_CENTER,
                ),
                (
                    bar_offset,
                    bar_width,
                    "Normalized sensitivity",
                    egui::Align2::LEFT_CENTER,
                ),
                (
                    value_offset,
                    value_width,
                    "Value",
                    egui::Align2::RIGHT_CENTER,
                ),
            ] {
                paint_cell(
                    ui,
                    column_rect(header, offset, column_width),
                    text,
                    align,
                    header_font.clone(),
                    c.text_faint,
                );
            }
            if profile_width > 0.0 {
                paint_cell(
                    ui,
                    column_rect(header, profile_offset, profile_width),
                    "Across frequency",
                    egui::Align2::LEFT_CENTER,
                    header_font.clone(),
                    c.text_faint,
                );
            }

            // The chart's full scale shares the column's header row, at its
            // right edge: the bars grow both ways from the zero rule every row
            // draws through its middle, so one magnitude states both ends.
            paint_cell(
                ui,
                column_rect(header, bar_offset, bar_width),
                chart_scale(max_magnitude, significant_digits),
                egui::Align2::RIGHT_CENTER,
                theme::mono(tokens::FS_0, FontWeight::Regular),
                c.text_faint,
            );

            // One row per selected variable: a real design selects thousands,
            // and only the ones on screen are worth laying out.
            let rows = plan.offsets().plan(egui::Rangef::new(
                (viewport.min.y - row_height) / row_height,
                (viewport.max.y - row_height) / row_height,
            ));
            ui.allocate_space(egui::vec2(width, rows.leading * row_height));
            for (rank, row) in ranked
                .iter()
                .zip(plan.ranks())
                .map(|(row, rank)| (*rank, &view.evidence.rows[*row]))
                .skip(rows.first)
                .take(rows.end - rows.first)
            {
                let normalized = column_at(&row.normalized, index);
                let raw = column_at(&row.raw, index);
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(width, row_height), Sense::hover());
                let accessible_label = format!(
                    "{}, variable {}, normalized sensitivity {}, raw sensitivity {}",
                    if normalized.value().is_some() {
                        format!("Rank {}", rank + 1)
                    } else {
                        "Unranked".to_owned()
                    },
                    row.parameter,
                    exact_sensitivity(normalized, significant_digits),
                    exact_sensitivity(raw, significant_digits),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Label,
                        ui.is_enabled(),
                        accessible_label.clone(),
                    )
                });
                ui.ctx().accesskit_node_builder(response.id, |node| {
                    node.set_role(egui::accesskit::Role::Row);
                });
                let hovered = response.hovered();
                let phase = row.phase.get(index).copied();
                let response = response.on_hover_ui(|ui| {
                    ui.label(
                        egui::RichText::new(row.parameter.as_str())
                            .font(theme::mono(tokens::FS_1, FontWeight::Medium)),
                    );
                    ui.label(format!(
                        "Normalized sensitivity: {}",
                        exact_sensitivity(normalized, significant_digits)
                    ));
                    ui.label(format!(
                        "Raw: {}",
                        exact_sensitivity(raw, significant_digits)
                    ));
                    if let Some(phase) = phase {
                        ui.label(format!(
                            "Phase, rad: {}",
                            exact_sensitivity(phase, significant_digits)
                        ));
                    }
                    ui.label(format!(
                        "Nominal: {}",
                        exact_value(row.nominal_value, significant_digits)
                    ));
                    ui.label(format!("Output: {}", view.evidence.output));
                    ui.label(format!(
                        "Read at: {}",
                        read_at_label(view.evidence, index, &view.quantity_policy)
                    ));
                });

                if !ui.is_rect_visible(rect) {
                    continue;
                }
                if hovered {
                    ui.painter().rect_filled(rect, 0.0, c.bg_hover);
                }
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom() - 0.5,
                    egui::Stroke::new(1.0, c.border.gamma_multiply(0.6)),
                );

                paint_cell(
                    ui,
                    column_rect(rect, 0.0, RANK_WIDTH),
                    if normalized.value().is_some() {
                        (rank + 1).to_string()
                    } else {
                        "—".to_owned()
                    },
                    egui::Align2::LEFT_CENTER,
                    theme::mono(tokens::FS_0, FontWeight::Regular),
                    c.text_faint,
                );
                paint_cell(
                    ui,
                    column_rect(rect, RANK_WIDTH, PARAMETER_WIDTH),
                    row.parameter.as_str(),
                    egui::Align2::LEFT_CENTER,
                    theme::mono(tokens::FS_1, FontWeight::Regular),
                    c.text,
                );

                let bar_cell = column_rect(rect, bar_offset, bar_width);
                match normalized {
                    SensitivityValue::Available(normalized) => {
                        let bar_area =
                            bar_cell.shrink2(egui::vec2(CELL_INSET, (row_height * 0.25).round()));
                        let center_x = bar_area.center().x;
                        let half_width = bar_area.width() * 0.5;
                        let ratio = if max_magnitude > 0.0 {
                            (normalized.abs() / max_magnitude).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        };
                        let signed_width = half_width * ratio;
                        let (left, right) = match normalized.total_cmp(&0.0) {
                            Ordering::Less => (center_x - signed_width, center_x),
                            Ordering::Equal => (center_x - 0.5, center_x + 0.5),
                            Ordering::Greater => (center_x, center_x + signed_width),
                        };
                        let bar_color = if normalized < 0.0 {
                            c.traces[2]
                        } else {
                            c.accent
                        };
                        let painter = ui.painter().with_clip_rect(bar_cell);
                        painter.vline(
                            center_x,
                            rect.y_range(),
                            egui::Stroke::new(1.0, c.border_strong),
                        );
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(left, bar_area.top()),
                                egui::pos2(right, bar_area.bottom()),
                            ),
                            2.0,
                            bar_color.gamma_multiply(if hovered { 0.92 } else { 0.72 }),
                        );
                    }
                    SensitivityValue::Unavailable { unavailable } => paint_cell(
                        ui,
                        bar_cell,
                        unavailable_reason(unavailable),
                        egui::Align2::LEFT_CENTER,
                        theme::mono(tokens::FS_0, FontWeight::Regular),
                        c.text_faint,
                    ),
                }

                paint_cell(
                    ui,
                    column_rect(rect, value_offset, value_width),
                    chart_value(normalized, significant_digits),
                    egui::Align2::RIGHT_CENTER,
                    theme::mono(tokens::FS_1, FontWeight::Regular),
                    c.text,
                );
                if profile_width > 0.0 {
                    paint_frequency_profile(
                        ui,
                        column_rect(rect, profile_offset, profile_width),
                        plan,
                        row,
                        index,
                        c,
                    );
                }
                theme::paint_focus_ring(ui, &response, rect);
            }
            ui.allocate_space(egui::vec2(width, rows.trailing * row_height));
        })
        .noted(ui.ctx());
}
/// The ranked table's heads, and which of them head a name; a phase is
/// stated only of a study solved over frequency.
const RANKED_HEADS: [(&str, bool); 5] = [
    ("#", false),
    ("Variable", true),
    ("Normalized", false),
    ("Raw", false),
    ("Phase", false),
];

/// The heads `evidence` fills.
fn ranked_heads(evidence: &SensitivityStudyEvidence) -> &'static [(&'static str, bool)] {
    if matches!(evidence.basis, SensitivityBasisEvidence::Ac { .. }) {
        &RANKED_HEADS
    } else {
        &RANKED_HEADS[..4]
    }
}

/// The card's rows: what was differentiated, over what, and the point the
/// table is read at.
fn basis_rows(view: &StudyView<'_>, index: usize) -> [(&'static str, String); 3] {
    [
        ("Reference metric", view.evidence.output.clone()),
        ("Basis", basis_label(view.evidence, &view.quantity_policy)),
        (
            "Read at",
            read_at_label(view.evidence, index, &view.quantity_policy),
        ),
    ]
}

/// The listed row at `row`: its place in the whole ranking, its data, and the
/// values it holds at the point the table is read at.
fn listed_row<'a>(
    view: &StudyView<'a>,
    plan: &StudyPlan,
    row: usize,
) -> (usize, &'a SensitivityStudyRow, Vec<SensitivityValue<f64>>) {
    let data = &view.evidence.rows[plan.order[row]];
    let columns = [&data.normalized, &data.raw, &data.phase];
    let values = columns
        .into_iter()
        .take(ranked_heads(view.evidence).len() - 2)
        .map(|column| column_at(column, plan.index))
        .collect();
    (plan.ranks[row], data, values)
}

/// The cells of the listed row at `row`.
fn ranked_cells(
    view: &StudyView<'_>,
    plan: &StudyPlan,
    significant_digits: usize,
    row: usize,
) -> Vec<Cell> {
    let (rank, data, values) = listed_row(view, plan, row);
    let mut cells = vec![
        rank_cell(rank, values[0]),
        Cell::text(data.parameter.as_str()).sort_by(SortKey::Text(data.parameter.clone())),
    ];
    cells.extend(
        values
            .into_iter()
            .map(|value| sensitivity_cell(value, significant_digits)),
    );
    cells
}

/// The sheet's tables in its words, for a printed page: what was
/// differentiated and where it is read, and the ranking there of the
/// variables the filter keeps.
pub fn printed(
    view: &StudyView<'_>,
    plan: &StudyPlan,
    significant_digits: usize,
) -> Vec<(String, PrintedTable)> {
    let ranked = (0..plan.order.len()).map(|row| ranked_cells(view, plan, significant_digits, row));
    let heads = ranked_heads(view.evidence).iter().map(|(head, _)| *head);
    vec![
        (
            "Sensitivity".to_owned(),
            printed_card(basis_rows(view, plan.index)),
        ),
        (
            "Ranked sensitivity".to_owned(),
            printed_table(heads, ranked),
        ),
    ]
}

pub fn right_panel(
    ui: &mut Ui,
    source: ActiveStudy<'_>,
    plan: Option<&StudyPlan>,
    significant_digits: usize,
) {
    let view = match source {
        ActiveStudy::Ready(view) => view,
        ActiveStudy::Missing => {
            section_header(ui, "Sensitivity", None);
            panel_note(ui, "Pick a sensitivity analysis in the data browser.");
            return;
        }
        ActiveStudy::Invalid => {
            section_header(ui, "Sensitivity", None);
            panel_note(ui, "This sensitivity result is invalid.");
            return;
        }
    };
    let index = plan.map_or(0, |plan| plan.index);

    section_header(ui, "Sensitivity", None);
    let ranked = plan.map_or(&[][..], StudyPlan::order);
    // The analysis is the pane's own name, the setup owns the filter, the
    // variable count is the length of the table below, rank 1 of that table
    // is the highest magnitude, and the method and normalization rows were
    // constants.
    let basis = basis_rows(&view, index);
    measurement_table(
        ui,
        &basis.each_ref().map(|(name, text)| (*name, text.as_str())),
    );

    section_header(ui, "Ranked sensitivity", None);
    if view.evidence.rows.is_empty() {
        panel_note(ui, "No sensitivities.");
        return;
    }

    let Some(plan) = plan else {
        return;
    };
    if ranked.is_empty() {
        panel_note(ui, "No variable matches the filter.");
        return;
    }
    ranked_table::ranked_table(
        ui,
        &ranked_table::RankedTable {
            salt: "study-ranked",
            columns: ranked_heads(view.evidence),
            keys: &plan.keys,
            revision: plan.revision ^ significant_digits as u64,
        },
        |row| ranked_cells(&view, plan, significant_digits, row),
        |row| {
            let (rank, data, values) = listed_row(&view, plan, row);
            let mut fields = vec![exact_rank(rank, values[0]), data.parameter.clone()];
            fields.extend(
                values
                    .iter()
                    .map(|value| full_precision(*value, &view.quantity_policy)),
            );
            exact_row(&fields)
        },
    );
}

#[cfg(any(test, feature = "test-support"))]
pub fn swept_evidence() -> SensitivityStudyEvidence {
    SensitivityStudyEvidence {
        output: "V(OUT)".to_owned(),
        filter: "R* PARAM:*".to_owned(),
        basis: SensitivityBasisEvidence::Ac {
            frequencies_hz: vec![10.0, 100.0, 1000.0],
            output: vec![
                rspice_results::simulation_values::ComplexResultValue {
                    real: 1.0,
                    imaginary: 0.0,
                },
                rspice_results::simulation_values::ComplexResultValue {
                    real: 0.5,
                    imaginary: -0.5,
                },
                rspice_results::simulation_values::ComplexResultValue {
                    real: 0.0,
                    imaginary: -0.25,
                },
            ],
        },
        rows: vec![
            SensitivityStudyRow {
                parameter: "PARAM:GAIN".to_owned(),
                nominal_value: 2.0,
                raw: vec![
                    SensitivityValue::Available(0.25),
                    SensitivityValue::Available(9.0),
                    SensitivityValue::Available(0.5),
                ],
                normalized: vec![
                    SensitivityValue::Available(0.25),
                    SensitivityValue::Available(9.0),
                    SensitivityValue::Available(0.5),
                ],
                phase: vec![
                    SensitivityValue::Available(0.0),
                    SensitivityValue::Available(0.1),
                    SensitivityValue::Available(0.2),
                ],
            },
            SensitivityStudyRow {
                parameter: "R1".to_owned(),
                nominal_value: 1000.0,
                raw: vec![
                    SensitivityValue::Available(-1.0),
                    SensitivityValue::Available(-2.0),
                    SensitivityValue::Available(-3.0),
                ],
                normalized: vec![
                    SensitivityValue::Available(-1.0),
                    SensitivityValue::Available(-2.0),
                    SensitivityValue::Available(-3.0),
                ],
                phase: vec![
                    SensitivityValue::Available(0.0),
                    SensitivityValue::Available(-0.1),
                    SensitivityValue::Available(-0.2),
                ],
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_results::simulation_values::ComplexResultValue;
    use rspice_ui_kit::raster::HeadlessContext as _;
    #[test]
    fn the_frequency_profile_is_scaled_to_the_sweep_not_to_the_row() {
        let evidence = swept_evidence();
        let plan = StudyPlan::new(&evidence, 0, "");
        assert_eq!(plan.sweep_max_magnitude, 9.0);
        assert!(plan.max_magnitude < plan.sweep_max_magnitude);

        // Log-frequency positions across a decade-spaced band.
        assert_eq!(plan.profile_x, vec![0.0, 0.5, 1.0]);
        for frequencies in [vec![0.0, 250.0, 1000.0], vec![0.0]] {
            let basis = SensitivityBasisEvidence::Ac {
                frequencies_hz: frequencies.clone(),
                output: Vec::new(),
            };
            let expected = if frequencies.len() == 1 {
                vec![0.0]
            } else {
                vec![0.0, 0.25, 1.0]
            };
            assert_eq!(profile_positions(&basis), expected);
        }

        // A band that covers no span puts everything at the left rather than
        // dividing by zero.
        let degenerate = SensitivityBasisEvidence::Ac {
            frequencies_hz: vec![100.0, 100.0],
            output: vec![
                ComplexResultValue {
                    real: 1.0,
                    imaginary: 0.0,
                },
                ComplexResultValue {
                    real: 1.0,
                    imaginary: 0.0,
                },
            ],
        };
        assert_eq!(profile_positions(&degenerate), vec![0.0, 0.0]);
        assert_eq!(
            profile_positions(&SensitivityBasisEvidence::Dc { output: 1.0 }),
            vec![0.0]
        );
    }
    #[test]
    fn the_sheet_names_the_band_it_solved_and_the_point_it_is_read_at() {
        let evidence = swept_evidence();
        let policy = QuantityPresentationPolicy::default();
        let basis = basis_label(&evidence, &policy);
        assert!(basis.contains("AC sweep"), "{basis}");
        assert!(basis.contains("3 points"), "{basis}");
        assert_eq!(read_at_label(&evidence, 0, &policy), "10.00 Hz");
        // The band and the point follow Frequency display.
        let radians = QuantityPresentationPolicy {
            frequency_display: rspice_vocabulary::quantity::FrequencyDisplay::RadiansPerSecond,
            ..policy
        };
        assert!(
            basis_label(&evidence, &radians).contains("rad/s"),
            "{}",
            basis_label(&evidence, &radians)
        );
        assert_eq!(read_at_label(&evidence, 0, &radians), "62.83 rad/s");

        let dc = SensitivityStudyEvidence {
            basis: SensitivityBasisEvidence::Dc { output: 2.0 },
            rows: evidence
                .rows
                .iter()
                .map(|row| SensitivityStudyRow {
                    parameter: row.parameter.clone(),
                    nominal_value: row.nominal_value,
                    raw: vec![row.raw[0]],
                    normalized: vec![row.normalized[0]],
                    phase: Vec::new(),
                })
                .collect(),
            ..evidence
        };
        dc.validate().expect("the DC projection is valid evidence");
        assert_eq!(basis_label(&dc, &policy), "DC operating point");
        assert_eq!(read_at_label(&dc, 0, &policy), "DC operating point");
    }
    /// The exact readings the sheet states, in its rows' names and their
    /// hovers, carry their prefix on the number as every unitless value in
    /// the product does: `250m`, never `250 m`, which reads as metres.
    #[test]
    fn the_exact_readings_carry_their_prefix_on_the_number() {
        let evidence = swept_evidence();
        let plan = StudyPlan::new(&evidence, 0, "");
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut rows = Vec::new();
        for _ in 0..2 {
            let output = ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let view = StudyView {
                        analysis_label: "AC",
                        evidence: &evidence,
                        quantity_policy: QuantityPresentationPolicy::default(),
                    };
                    show(ui, ActiveStudy::Ready(view), Some(&plan), 7);
                },
            );
            rows = output
                .platform_output
                .accesskit_update
                .expect("AccessKit tree update")
                .nodes
                .iter()
                .filter(|(_, node)| node.role() == egui::accesskit::Role::Row)
                .filter_map(|(_, node)| node.label().or_else(|| node.value()).map(str::to_owned))
                .collect();
        }
        let gain = rows
            .iter()
            .find(|row| row.contains("PARAM:GAIN"))
            .unwrap_or_else(|| panic!("no PARAM:GAIN row among {rows:?}"));
        assert!(
            gain.ends_with("normalized sensitivity 0.2500000, raw sensitivity 0.2500000"),
            "{gain}"
        );
    }

    /// The ranked list is the panel's statement of which variable matters
    /// most, so the order it is drawn in is what has to be right.
    #[test]
    fn the_highest_magnitude_row_is_the_one_ranked_first_at_that_point() {
        let evidence = swept_evidence();
        let plan = StudyPlan::new(&evidence, 0, "");
        let first = plan.order().first().copied().expect("a ranked row");
        assert_eq!(evidence.rows[first].parameter, "R1");
    }
}
