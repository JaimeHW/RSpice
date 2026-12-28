//! Retained DC mismatch charts and signed contributor readouts.

use super::{
    CELL_INSET, column_rect, exact_copy, exact_row, kept_by_filter, listed_revision, paint_cell,
    ranked_table,
};
use crate::{
    presentation::{panel_note, table_row_height, well_hint},
    printed::{PrintedTable, printed_card, printed_table},
    strip::StripHeader,
    virtual_rows::RowOffsets,
};
use egui::{Sense, Ui};
use rspice_results::dc_mismatch::DcMismatchEvidence;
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

const RANK_WIDTH: f32 = 44.0;
const INSTANCE_WIDTH: f32 = 200.0;
const PARAMETER_WIDTH: f32 = 130.0;
const SCOPE_WIDTH: f32 = 78.0;
const BAR_MIN_WIDTH: f32 = 220.0;
const CONTRIBUTION_WIDTH: f32 = 118.0;
const SHARE_WIDTH: f32 = 72.0;
const CUMULATIVE_WIDTH: f32 = 72.0;
const FIXED_WIDTH: f32 = RANK_WIDTH
    + INSTANCE_WIDTH
    + PARAMETER_WIDTH
    + SCOPE_WIDTH
    + CONTRIBUTION_WIDTH
    + SHARE_WIDTH
    + CUMULATIVE_WIDTH;
const TABLE_MIN_WIDTH: f32 = FIXED_WIDTH + BAR_MIN_WIDTH;

#[derive(Debug, Clone, Copy)]
pub struct MismatchView<'a> {
    pub analysis_label: &'a str,
    pub evidence: &'a DcMismatchEvidence,
    /// The reader's significant digits, which every figure reads at.
    pub significant_digits: usize,
    /// How a copied row writes its values.
    pub quantity_policy: QuantityPresentationPolicy,
}

#[derive(Debug, Clone, Copy)]
pub enum ActiveMismatch<'a> {
    Ready(MismatchView<'a>),
    Missing,
    Invalid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MismatchPlan {
    /// The contributors the sheet's filter keeps, in the engine's order,
    /// which is their rank.
    listed: Vec<usize>,
    /// The listed contributors' identities, for the table's selection.
    keys: Vec<RowKey>,
    revision: u64,
    /// Running signed sum of the retained shares, in the engine's order.
    cumulative: Vec<f64>,
    /// Largest `|contribution|`, which is the absolute bar's full scale.
    max_contribution: f64,
    offsets: RowOffsets,
}

impl MismatchPlan {
    pub fn max_contribution(&self) -> f64 {
        self.max_contribution
    }

    pub fn cumulative(&self) -> &[f64] {
        &self.cumulative
    }

    pub fn offsets(&self) -> &RowOffsets {
        &self.offsets
    }

    pub fn listed(&self) -> &[usize] {
        &self.listed
    }

    /// The contributors `filter` keeps listed, by instance or parameter,
    /// with the whole list's running share and scale, so neither moves as
    /// the reader narrows the list.
    pub fn new(evidence: &DcMismatchEvidence, filter: &str) -> Self {
        let cumulative = evidence.cumulative_shares();
        let listed: Vec<usize> = evidence
            .contributors
            .iter()
            .enumerate()
            .filter(|(_, row)| kept_by_filter(filter, &[&row.instance, &row.parameter]))
            .map(|(rank, _)| rank)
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
                    row.sigma_parameter,
                    row.sensitivity,
                    row.contribution,
                    row.share,
                ]
                .map(Some)
            }),
        );
        Self {
            // Counted in rows: the chart scales them by the density's row height.
            offsets: RowOffsets::from_heights(std::iter::repeat_n(1.0, listed.len())),
            listed,
            keys,
            revision,
            cumulative,
            max_contribution: evidence.max_contribution_magnitude(),
        }
    }
}
/// A mismatch figure at the reader's digits, a plain number. The CSV export
/// carries the retained f64.
fn exact_value(value: f64, digits: usize) -> String {
    super::unitless(value, digits)
}

/// The same figure in the output's own unit — a sigma is millivolts, not a
/// bare number.
fn quantity(value: f64, unit: &str, digits: usize) -> String {
    rspice_ui_kit::plot::fmt_column_reading(value, unit, digits)
}

fn percent(share: f64, digits: usize) -> String {
    super::share_percent(share, digits)
}

pub fn show(ui: &mut Ui, source: ActiveMismatch<'_>, plan: Option<&MismatchPlan>) {
    let view = match source {
        ActiveMismatch::Ready(view) => view,
        ActiveMismatch::Missing => {
            well_hint(ui, "Pick a DC mismatch analysis in the data browser");
            return;
        }
        ActiveMismatch::Invalid => {
            well_hint(
                ui,
                "This DC mismatch result is invalid and cannot be displayed",
            );
            return;
        }
    };
    let evidence = view.evidence;
    let digits = view.significant_digits;
    if evidence.contributors.is_empty() {
        well_hint(
            ui,
            "This DC mismatch result lists no contributors above its own threshold",
        );
        return;
    }
    let Some(plan) = plan else {
        well_hint(
            ui,
            "This DC mismatch result is invalid and cannot be displayed",
        );
        return;
    };

    let unit = evidence.output_unit.as_str();
    let subtitle = format!(
        "{} \u{b7} nominal {} \u{b7} \u{3c3} {} \u{b7} {}\u{3c3} {} \u{b7} {} of {} contributors",
        evidence.output,
        quantity(evidence.nominal_value, unit, digits),
        quantity(evidence.sigma_total, unit, digits),
        evidence.sigma_multiplier,
        quantity(evidence.quoted_sigma(), unit, digits),
        evidence.retained_contributors(),
        evidence.evaluated_contributors,
    );
    let listed = plan.listed();
    let subtitle = if listed.len() == evidence.contributors.len() {
        subtitle
    } else {
        format!("{subtitle} \u{b7} {} shown", listed.len())
    };
    StripHeader::new("DCMATCH", &subtitle, &[]).show(ui);
    if listed.is_empty() {
        well_hint(ui, "No contributor matches the filter");
        return;
    }

    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let normalized = evidence.normalized_contributions;
    let max_contribution = plan.max_contribution;
    let cumulative = plan.cumulative();
    let row_height = table_row_height(ui);
    egui::ScrollArea::both()
        .id_salt("rspice.results.dc-mismatch-contribution")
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
            let width = viewport.width().max(TABLE_MIN_WIDTH);
            ui.set_min_width(width);

            let bar_width = width - FIXED_WIDTH;
            let scope_offset = RANK_WIDTH + INSTANCE_WIDTH + PARAMETER_WIDTH;
            let bar_offset = scope_offset + SCOPE_WIDTH;
            let contribution_offset = bar_offset + bar_width;
            let share_offset = contribution_offset + CONTRIBUTION_WIDTH;
            let cumulative_offset = share_offset + SHARE_WIDTH;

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
                    INSTANCE_WIDTH,
                    "Instance",
                    egui::Align2::LEFT_CENTER,
                ),
                (
                    RANK_WIDTH + INSTANCE_WIDTH,
                    PARAMETER_WIDTH,
                    "Parameter",
                    egui::Align2::LEFT_CENTER,
                ),
                (
                    scope_offset,
                    SCOPE_WIDTH,
                    "Scope",
                    egui::Align2::LEFT_CENTER,
                ),
                (
                    contribution_offset,
                    CONTRIBUTION_WIDTH,
                    "Contribution",
                    egui::Align2::RIGHT_CENTER,
                ),
                (
                    share_offset,
                    SHARE_WIDTH,
                    "Share",
                    egui::Align2::RIGHT_CENTER,
                ),
                (
                    cumulative_offset,
                    CUMULATIVE_WIDTH,
                    "Cum.",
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

            // The bar column's own scale. Normalized draws an unsigned share
            // against a fixed 0..100 %, which is comparable between runs;
            // absolute draws the signed displacement about a centre axis, so
            // its scale is this result's own largest magnitude.
            let bar_cell =
                column_rect(header, bar_offset, bar_width).shrink2(egui::vec2(CELL_INSET, 0.0));
            let scale_font = theme::mono(tokens::FS_0, FontWeight::Regular);
            if normalized {
                paint_cell(
                    ui,
                    column_rect(header, bar_offset, bar_width),
                    "Share of variance",
                    egui::Align2::LEFT_CENTER,
                    scale_font.clone(),
                    c.text_faint,
                );
                ui.painter().text(
                    egui::pos2(bar_cell.right(), header.center().y),
                    egui::Align2::RIGHT_CENTER,
                    "100 %",
                    scale_font,
                    c.text_faint,
                );
            } else {
                let scale = quantity(max_contribution, unit, digits);
                ui.painter().text(
                    egui::pos2(bar_cell.left(), header.center().y),
                    egui::Align2::LEFT_CENTER,
                    format!("\u{2212}{scale}"),
                    scale_font.clone(),
                    c.text_faint,
                );
                ui.painter().text(
                    egui::pos2(bar_cell.center().x, header.center().y),
                    egui::Align2::CENTER_CENTER,
                    "0",
                    scale_font.clone(),
                    c.text_faint,
                );
                ui.painter().text(
                    egui::pos2(bar_cell.right(), header.center().y),
                    egui::Align2::RIGHT_CENTER,
                    scale,
                    scale_font,
                    c.text_faint,
                );
            }

            let rows = plan.offsets().plan(egui::Rangef::new(
                (viewport.min.y - row_height) / row_height,
                (viewport.max.y - row_height) / row_height,
            ));
            ui.allocate_space(egui::vec2(width, rows.leading * row_height));
            for (rank, row) in listed
                .iter()
                .map(|rank| (*rank, &evidence.contributors[*rank]))
                .skip(rows.first)
                .take(rows.end - rows.first)
            {
                let running = cumulative.get(rank).copied().unwrap_or_default();
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(width, row_height), Sense::hover());
                let accessible_label = format!(
                    "Rank {}, {} {}, {}, contribution {}, share {} percent, cumulative {} percent",
                    rank + 1,
                    row.instance,
                    row.parameter,
                    row.scope.tag(),
                    exact_value(row.contribution, digits),
                    row.share * 100.0,
                    running * 100.0,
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
                let response = response.on_hover_ui(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{} {}", row.instance, row.parameter))
                            .font(theme::mono(tokens::FS_1, FontWeight::Medium)),
                    );
                    ui.label(format!("Scope: {}", row.scope.tag()));
                    ui.label(format!(
                        "Parameter \u{3c3}: {}",
                        exact_value(row.sigma_parameter, digits)
                    ));
                    ui.label(format!(
                        "Sensitivity: {}",
                        exact_value(row.sensitivity, digits)
                    ));
                    ui.label(format!(
                        "Contribution: {}",
                        exact_value(row.contribution, digits)
                    ));
                    ui.label(format!("Share: {}", percent(row.share, digits)));
                    ui.label(format!("Cumulative: {}", percent(running, digits)));
                    if row.share < 0.0 {
                        ui.label("Reduces the variance through its declared correlation");
                    }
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

                for (offset, column_width, text, align, font, color) in [
                    (
                        0.0,
                        RANK_WIDTH,
                        (rank + 1).to_string(),
                        egui::Align2::LEFT_CENTER,
                        theme::mono(tokens::FS_0, FontWeight::Regular),
                        c.text_faint,
                    ),
                    (
                        RANK_WIDTH,
                        INSTANCE_WIDTH,
                        row.instance.clone(),
                        egui::Align2::LEFT_CENTER,
                        theme::mono(tokens::FS_1, FontWeight::Regular),
                        c.text,
                    ),
                    (
                        RANK_WIDTH + INSTANCE_WIDTH,
                        PARAMETER_WIDTH,
                        row.parameter.clone(),
                        egui::Align2::LEFT_CENTER,
                        theme::mono(tokens::FS_1, FontWeight::Regular),
                        c.text,
                    ),
                    (
                        scope_offset,
                        SCOPE_WIDTH,
                        row.scope.tag().to_owned(),
                        egui::Align2::LEFT_CENTER,
                        theme::mono(tokens::FS_0, FontWeight::Regular),
                        c.text_faint,
                    ),
                    (
                        contribution_offset,
                        CONTRIBUTION_WIDTH,
                        quantity(row.contribution, unit, digits),
                        egui::Align2::RIGHT_CENTER,
                        theme::mono(tokens::FS_1, FontWeight::Regular),
                        c.text,
                    ),
                    (
                        share_offset,
                        SHARE_WIDTH,
                        percent(row.share, digits),
                        egui::Align2::RIGHT_CENTER,
                        theme::mono(tokens::FS_1, FontWeight::Regular),
                        c.text,
                    ),
                    (
                        cumulative_offset,
                        CUMULATIVE_WIDTH,
                        percent(running, digits),
                        egui::Align2::RIGHT_CENTER,
                        theme::mono(tokens::FS_0, FontWeight::Regular),
                        c.text_faint,
                    ),
                ] {
                    paint_cell(
                        ui,
                        column_rect(rect, offset, column_width),
                        text,
                        align,
                        font,
                        color,
                    );
                }

                let cell = column_rect(rect, bar_offset, bar_width);
                let bar_area = cell.shrink2(egui::vec2(CELL_INSET, (row_height * 0.25).round()));
                // The parent sheet's own tone for a negative contribution: a
                // share that reduces the variance is a statement the design
                // made, not a fault, and it must not introduce a colour.
                let bar_color = if row.share < 0.0 {
                    c.traces[2]
                } else {
                    c.accent
                };
                let painter = ui.painter().with_clip_rect(cell);
                let filled = bar_color.gamma_multiply(if hovered { 0.92 } else { 0.72 });
                if normalized {
                    let ratio = (row.share.abs()).clamp(0.0, 1.0) as f32;
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(bar_area.left(), bar_area.top()),
                            egui::pos2(
                                bar_area.left() + bar_area.width() * ratio,
                                bar_area.bottom(),
                            ),
                        ),
                        2.0,
                        filled,
                    );
                    // Where the running total has reached, so the reader can
                    // see the list close on the whole without reading down
                    // the CUM column.
                    let tick =
                        bar_area.left() + bar_area.width() * (running.clamp(0.0, 1.0) as f32);
                    painter.vline(
                        tick,
                        bar_area.y_range(),
                        egui::Stroke::new(1.0, c.border_strong),
                    );
                } else {
                    let center_x = bar_area.center().x;
                    let half_width = bar_area.width() * 0.5;
                    let ratio = if max_contribution > 0.0 {
                        (row.contribution.abs() / max_contribution).clamp(0.0, 1.0) as f32
                    } else {
                        0.0
                    };
                    let signed_width = half_width * ratio;
                    let (left, right) = match row.contribution.total_cmp(&0.0) {
                        Ordering::Less => (center_x - signed_width, center_x),
                        Ordering::Equal => (center_x - 0.5, center_x + 0.5),
                        Ordering::Greater => (center_x, center_x + signed_width),
                    };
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
                        filled,
                    );
                }
                theme::paint_focus_ring(ui, &response, rect);
            }
            ui.allocate_space(egui::vec2(width, rows.trailing * row_height));
        })
        .noted(ui.ctx());
}
/// The contributor table's heads, and which of them head a name.
const RANKED_HEADS: [(&str, bool); 8] = [
    ("#", false),
    ("Instance", true),
    ("Parameter", true),
    ("Scope", true),
    ("\u{3c3} param", false),
    ("Sensitivity", false),
    ("Contribution", false),
    ("Share", false),
];

/// The cells of the listed contributor at `row`.
fn ranked_cells(view: &MismatchView<'_>, plan: &MismatchPlan, row: usize) -> Vec<Cell> {
    let digits = view.significant_digits;
    let rank = plan.listed[row];
    let row = &view.evidence.contributors[rank];
    let number = |text: String, value: f64| Cell::number(text).sort_by(SortKey::Number(value));
    let name = |text: &str| Cell::text(text).sort_by(SortKey::Text(text.to_owned()));
    vec![
        number((rank + 1).to_string(), rank as f64),
        name(&row.instance),
        name(&row.parameter),
        name(row.scope.tag()),
        number(
            exact_value(row.sigma_parameter, digits),
            row.sigma_parameter,
        ),
        number(exact_value(row.sensitivity, digits), row.sensitivity),
        number(
            quantity(row.contribution, &view.evidence.output_unit, digits),
            row.contribution,
        ),
        number(percent(row.share, digits), row.share),
    ]
}

/// The sheet's tables in its words, for a printed page: the spread of the
/// output, and the contributors to it the filter keeps.
pub fn printed(view: &MismatchView<'_>, plan: &MismatchPlan) -> Vec<(String, PrintedTable)> {
    let ranked = (0..plan.listed.len()).map(|row| ranked_cells(view, plan, row));
    vec![
        ("DC mismatch".to_owned(), printed_card(spread_rows(view))),
        (
            "Ranked contributors".to_owned(),
            printed_table(RANKED_HEADS.map(|(head, _)| head), ranked),
        ),
    ]
}

pub fn right_panel(ui: &mut Ui, source: ActiveMismatch<'_>, plan: Option<&MismatchPlan>) {
    let view = match source {
        ActiveMismatch::Ready(view) => view,
        ActiveMismatch::Missing => {
            section_header(ui, "DC mismatch", None);
            panel_note(ui, "Pick a DC mismatch analysis in the data browser.");
            return;
        }
        ActiveMismatch::Invalid => {
            section_header(ui, "DC mismatch", None);
            panel_note(ui, "This DC mismatch result is invalid.");
            return;
        }
    };
    let evidence = view.evidence;
    let digits = view.significant_digits;
    let output_unit = evidence.output_unit.as_str();

    section_header(ui, "DC mismatch", None);
    let spread = spread_rows(&view);
    let rows: Vec<(&str, &str)> = spread
        .iter()
        .map(|(name, text)| (*name, text.as_str()))
        .collect();
    measurement_table(ui, &rows);

    section_header(ui, "Ranked contributors", None);
    if evidence.contributors.is_empty() {
        panel_note(ui, "No contributor above the threshold.");
        return;
    }

    let Some(plan) = plan else {
        return;
    };
    if plan.listed.is_empty() {
        panel_note(ui, "No contributor matches the filter.");
        return;
    }
    let policy = &view.quantity_policy;
    ranked_table::ranked_table(
        ui,
        &ranked_table::RankedTable {
            salt: "mismatch-ranked",
            columns: &RANKED_HEADS,
            keys: &plan.keys,
            revision: plan.revision ^ digits as u64,
        },
        |row| ranked_cells(&view, plan, row),
        |row| {
            let rank = plan.listed[row];
            let row = &evidence.contributors[rank];
            exact_row(&[
                (rank + 1).to_string(),
                row.instance.clone(),
                row.parameter.clone(),
                row.scope.tag().to_owned(),
                exact_copy(row.sigma_parameter, "", policy),
                exact_copy(row.sensitivity, "", policy),
                exact_copy(row.contribution, output_unit, policy),
                exact_copy(row.share * 100.0, "%", policy),
            ])
        },
    );
}

/// The card's rows: the output, its nominal value and the spread about it.
fn spread_rows(view: &MismatchView<'_>) -> Vec<(&'static str, String)> {
    let evidence = view.evidence;
    let digits = view.significant_digits;
    let output_unit = evidence.output_unit.as_str();
    let nominal = quantity(evidence.nominal_value, output_unit, digits);
    let sigma_total = quantity(evidence.sigma_total, output_unit, digits);
    let sigma_mismatch = quantity(evidence.sigma_mismatch, output_unit, digits);
    let sigma_process = quantity(evidence.sigma_process, output_unit, digits);
    let quoted = format!(
        "{}σ: {}",
        evidence.sigma_multiplier,
        quantity(evidence.quoted_sigma(), output_unit, digits)
    );
    let remainder = evidence.unlisted_share().map(|share| {
        format!(
            "{} of variance in {} unlisted contributors",
            percent(share, digits),
            evidence
                .evaluated_contributors
                .saturating_sub(evidence.retained_contributors()),
        )
    });
    // Stated only when the design declared something the engine applied: a
    // row reading "0 applied" on every uncorrelated design would teach the
    // reader to stop reading the row.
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
        parts.join(" · ")
    });

    // The analysis is the pane's own name, the scopes are restated by which
    // sigma rows are non-zero, the retained count and threshold are the
    // card's own settings, and the method was a constant.
    let mut rows = vec![
        ("Output", evidence.output.clone()),
        ("Nominal", nominal),
        ("\u{3c3} total", sigma_total),
        ("\u{3c3} mismatch", sigma_mismatch),
        ("\u{3c3} process", sigma_process),
        ("Quoted", quoted),
    ];
    rows.extend(remainder.map(|remainder| ("Remainder", remainder)));
    rows.extend(correlations.map(|correlations| ("Correlations", correlations)));
    rows
}

#[cfg(any(test, feature = "test-support"))]
pub fn evidence_fixture() -> DcMismatchEvidence {
    DcMismatchEvidence {
        output: "V(OUT)".to_owned(),
        output_unit: "V".to_owned(),
        nominal_value: 2.0 / 3.0,
        sigma_multiplier: 3.0,
        sigma_total: (5.0_f64).sqrt() * 1.0e-3,
        sigma_mismatch: (5.0_f64).sqrt() * 1.0e-3,
        sigma_process: 0.0,
        include_mismatch: true,
        include_process: false,
        contributor_limit: 2,
        threshold: 0.0,
        normalized_contributions: true,
        applied_correlations_mismatch: 0,
        applied_correlations_process: 0,
        evaluated_contributors: 6,
        contributors: vec![
            rspice_results::dc_mismatch::DcMismatchContributorEvidence {
                instance: "R1".to_owned(),
                parameter: "R1V".to_owned(),
                scope: rspice_results::dc_mismatch::DcMismatchScopeEvidence::Mismatch,
                sigma_parameter: 10.0,
                sensitivity: 2.0e-4,
                contribution: 2.0e-3,
                share: 0.6,
            },
            rspice_results::dc_mismatch::DcMismatchContributorEvidence {
                instance: "R2".to_owned(),
                parameter: "R2V".to_owned(),
                scope: rspice_results::dc_mismatch::DcMismatchScopeEvidence::Mismatch,
                sigma_parameter: 10.0,
                sensitivity: -1.0e-4,
                contribution: -1.0e-3,
                share: 0.2,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::evidence_fixture as evidence;
    use super::*;
    #[test]
    fn cumulative_share_of_a_trimmed_list_stops_short_of_the_whole() {
        let evidence = evidence();
        assert!(evidence.is_trimmed());
        let remainder = evidence
            .unlisted_share()
            .expect("a trimmed list has a remainder");
        assert!((remainder - 0.2).abs() < 1.0e-12, "{remainder}");
        assert_eq!(percent(remainder, 4), "20.00 %");
    }
    #[test]
    fn a_negative_share_is_drawn_as_a_reduction_not_as_an_error() {
        let mut evidence = evidence();
        evidence.contributors[0].share = 1.2;
        evidence.contributors[1].share = -0.2;
        evidence.applied_correlations_mismatch = 1;
        evidence.contributor_limit = 0;
        evidence.evaluated_contributors = 2;
        assert_eq!(evidence.validate(), Ok(()));

        let plan = MismatchPlan::new(&evidence, "");
        // The running total passes one and comes back: the second variable
        // removes variance rather than adding it.
        let cumulative = plan.cumulative();
        assert!(cumulative[0] > 1.0, "{cumulative:?}");
        assert!((cumulative[1] - 1.0).abs() < 1.0e-12, "{cumulative:?}");
        assert_eq!(percent(-0.2, 4), "\u{2212}20.00 %");
    }

    /// A share under a hundredth of a percent reads as the bound it is
    /// under, not as a figure with an exponent; none at all still reads 0.
    #[test]
    fn a_share_too_small_to_state_reads_as_under_a_hundredth_of_a_percent() {
        assert_eq!(percent(3.617e-7, 4), "< 0.01 %");
        assert_eq!(percent(-3.617e-7, 4), "> \u{2212}0.01 %");
        // A hundredth of a percent itself is stated.
        assert!(
            percent(1.0e-4, 4).starts_with("0.01"),
            "{}",
            percent(1.0e-4, 4)
        );
        assert_eq!(percent(0.0, 4), "0 %");
        assert_eq!(super::super::share_figure(3.617e-7, 4), "< 0.01");
    }
}
