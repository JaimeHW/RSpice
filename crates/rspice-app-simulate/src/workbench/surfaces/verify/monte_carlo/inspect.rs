//! The Monte Carlo inspector: what the reader chose in either view, stated
//! whole.
//!
//! A specification: its trials drawn as a histogram or against a normal's
//! quantiles, the statistics its row leaves out, the trials that fail it and
//! the campaign that ran them. A trial: Open in Results, then every
//! specification it was judged by, the failing ones first, each with its
//! margin, and the seed that reproduces it. With nothing chosen, the
//! campaign.

use egui::{Rect, Ui, UiBuilder, pos2, vec2};
use rspice_results::verification::{Row, Sheet, Trial};

use super::model::{Campaign, Digest, log_statistics, margin, mean_to_limit};
use super::plots::{Swatch, legend, paint_histogram, paint_quantile};
use super::spark::Inks;
use super::*;
use crate::ui::widgets::table::{TextRun, fitted_plain_width, reading_runs};
use crate::ui::widgets::{Button, SegmentedWidth, segmented};
use crate::workbench::design_system::{
    PANEL_INSET, PANEL_SECTION_H, panel_bleed, property_row, property_row_control_columns,
    property_row_toned, section_header, section_header_words,
};

/// The two pictures of a specification's trials, in the order the
/// Distribution band's segmented group names them.
const PICTURES: [&str; 2] = ["Histogram", "Quantile"];
/// The picture's height at its least and most, as a share of its width
/// between.
const PICTURE_LEAST_H: f32 = 170.0;
const PICTURE_MOST_H: f32 = 260.0;
/// The gap between the two buttons a chosen trial offers.
const BUTTON_GAP: f32 = 8.0;

/// What the inspector states, found on the sheet.
enum Subject<'s> {
    /// Row `index` of the sheet, at `point`.
    Specification {
        index: usize,
        row: &'s Row,
        point: Option<usize>,
    },
    Trial {
        campaign: &'s Campaign,
        trial: usize,
    },
}

/// The reader's choice, as the sheet and its digest have it now; `None`
/// once it no longer names a specification or a trial of the run.
fn subject<'s>(
    (sheet, digest): (&'s Sheet, &'s Digest),
    chosen: Option<&MonteCarloChoice>,
) -> Option<Subject<'s>> {
    match chosen? {
        MonteCarloChoice::Specification { measurement, point } => {
            let index = sheet
                .rows
                .iter()
                .position(|row| row.measurement == *measurement)?;
            digest.facts(index, *point)?;
            Some(Subject::Specification {
                index,
                row: &sheet.rows[index],
                point: *point,
            })
        }
        MonteCarloChoice::Trial { analysis, number } => {
            let key = (*analysis, *number);
            digest.campaigns.iter().find_map(|campaign| {
                let trial = campaign.trials.iter().position(|at| *at == key)?;
                Some(Subject::Trial { campaign, trial })
            })
        }
    }
}

/// A trial of `campaign`, as the first of its rows lists it.
fn campaign_trial<'s>(sheet: &'s Sheet, campaign: &Campaign, trial: usize) -> Option<&'s Trial> {
    sheet.rows[*campaign.rows.first()?]
        .statistics
        .as_ref()?
        .trials
        .get(trial)
}

/// A trial as its title names it: `Trial 8`.
pub(super) fn trial_title(trial: &Trial) -> String {
    numbered_title(trial.index())
}

/// The title of the trial numbered `index` from 0.
fn numbered_title(index: Option<usize>) -> String {
    index.map_or_else(
        || "Trial".to_owned(),
        |index| format!("Trial {}", index + 1),
    )
}

/// The inspector's heading while Monte Carlo shows, and the kind of thing it
/// states: a specification's name, at its point when its row stands for
/// one, or a trial's number. `None` with nothing chosen.
pub(crate) fn heading(
    model: &Model,
    session: &VerificationSessionState,
) -> Option<(String, &'static str)> {
    let sheet = model.simulation.verification_sheet()?;
    // Read straight off the sheet: the heading has no frame's memory to
    // keep a digest in, and needs none.
    match session.monte_carlo_chosen.as_ref()? {
        MonteCarloChoice::Specification { measurement, point } => {
            let row = sheet
                .rows
                .iter()
                .find(|row| row.measurement == *measurement && row.statistics.is_some())?;
            let title = match point.and_then(|point| sheet.points.get(point)) {
                Some(at) => format!("{} \u{00b7} {}", row.name, point_name(at)),
                None => row.name.clone(),
            };
            Some((title, "Specification"))
        }
        MonteCarloChoice::Trial { analysis, number } => sheet
            .rows
            .iter()
            .find_map(|row| row.statistics.as_ref())?
            .trials
            .iter()
            .any(|trial| trial.analysis == *analysis && trial.index() == *number)
            .then(|| (numbered_title(*number), "Monte Carlo trial")),
    }
}

/// What the reader asked of the inspector this frame.
#[derive(Debug, Default)]
struct Asked {
    /// Choose this in place of what is chosen.
    choose: Option<MonteCarloChoice>,
    /// Show the other picture.
    quantile: Option<bool>,
    /// Open this trial in Results.
    open: Option<Evidence>,
}

/// Draw the Monte Carlo inspector.
pub(crate) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let duration = cx
        .model
        .simulation
        .active_run()
        .map(|run| crate::workbench::docks::inspector::compact_readout(run.elapsed_time, "s"));
    let sheet = cx.model.simulation.verification_sheet();
    let revision = cx.model.simulation.verification_revision();
    let digest = sheet.map(|sheet| super::model::digest(ui.ctx(), sheet, revision));
    let asked = match sheet.zip(digest.as_deref()).and_then(|(sheet, digest)| {
        Some((
            sheet,
            digest,
            subject(
                (sheet, digest),
                cx.state.verification.monte_carlo_chosen.as_ref(),
            )?,
        ))
    }) {
        Some((_, digest, Subject::Specification { index, row, point })) => specification(
            ui,
            (cx.model, digest),
            (index, row, point),
            (
                cx.state.verification.monte_carlo_quantile,
                duration.as_deref(),
            ),
        ),
        Some((sheet, _, Subject::Trial { campaign, trial })) => {
            chosen_trial(ui, cx.model, sheet, (campaign, trial))
        }
        None => {
            let campaigns = campaign_facts(
                cx.model,
                digest.as_deref().map_or(&[], |digest| &digest.campaigns),
                duration.as_deref(),
                None,
            );
            if campaigns.is_empty() {
                section_header(ui, "Monte Carlo", None);
                rspice_ui_kit::panels::inspector::muted_inspector_copy(ui, "No Monte Carlo run");
            } else {
                facts(ui, &campaigns);
            }
            Asked::default()
        }
    };
    let session = &mut cx.state.verification;
    if let Some(quantile) = asked.quantile {
        session.monte_carlo_quantile = quantile;
    }
    if let Some(choose) = asked.choose {
        session.monte_carlo_chosen = Some(choose);
    }
    if let Some(evidence) = asked.open {
        open_in_results(cx, evidence);
    }
}

/// Each section's title and its label and value rows.
fn facts(ui: &mut Ui, sections: &[FactSection]) {
    for section in sections {
        section_header(ui, &section.title, None);
        for (label, value) in &section.rows {
            property_row(ui, label, value);
        }
    }
}

/// A statistic with no sign of its own, to two places: `1.53`, `−0.41`.
fn figure(value: f64) -> String {
    let text = format!("{value:.2}");
    match text.strip_prefix('-') {
        Some(magnitude) => format!("\u{2212}{magnitude}"),
        None => text,
    }
}

/// A chosen specification: its distribution, statistics, failing trials and
/// campaign.
fn specification(
    ui: &mut Ui,
    (model, digest): (&Model, &Digest),
    (index, row, point): (usize, &Row, Option<usize>),
    (quantile, duration): (bool, Option<&str>),
) -> Asked {
    let mut asked = Asked::default();
    let Some(shown) = row
        .statistics
        .as_ref()
        .and_then(|statistics| population(statistics, point))
    else {
        return asked;
    };
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let inks = Inks::of(&t);

    // The Distribution band, its two pictures a segmented group on it.
    let band_top = ui.cursor().top();
    section_header(ui, "Distribution", None);
    let band = Rect::from_x_y_ranges(
        ui.max_rect().x_range(),
        band_top..=band_top + PANEL_SECTION_H,
    );
    let mut picture = usize::from(quantile);
    let width = crate::ui::widgets::segmented_natural_width(ui, &PICTURES);
    let place = Rect::from_min_size(
        pos2(band.right() - PANEL_INSET - width, band.top() + 2.0),
        vec2(width, PANEL_SECTION_H - 4.0),
    );
    let mut pictures = ui.new_child(
        UiBuilder::new()
            .max_rect(place)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    pictures.spacing_mut().interact_size.y = place.height();
    if segmented(
        &mut pictures,
        "verify.monte_carlo.picture",
        &PICTURES,
        &mut picture,
        SegmentedWidth::Natural,
    ) {
        asked.quantile = Some(picture == 1);
    }
    let samples = shown.samples();
    match digest
        .facts(index, point)
        .and_then(|facts| facts.distribution.as_deref())
    {
        Some(distribution) => {
            let height = (ui.available_width() * 0.62).clamp(PICTURE_LEAST_H, PICTURE_MOST_H);
            let (room, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
            let mut plot_ui = ui.new_child(UiBuilder::new().max_rect(room.shrink2(vec2(0.0, 6.0))));
            let ground = c.bg_panel;
            if picture == 1 {
                paint_quantile(&mut plot_ui, row, distribution, &samples, ground);
                legend(
                    ui,
                    &[
                        (Swatch::Dot(c.text_dim), "Pass"),
                        (Swatch::Dot(inks.limit), "Fail"),
                        (Swatch::Line(c.text_dim), "Normal population"),
                    ],
                );
            } else {
                paint_histogram(&mut plot_ui, row, distribution, ground);
                legend(
                    ui,
                    &[
                        (Swatch::Bar(inks.bar, c.text_faint), "Pass"),
                        (Swatch::Bar(inks.failing_bar, inks.limit), "Fail"),
                        (Swatch::Line(c.text_dim), "Normal fit"),
                        (Swatch::Rule(c.text), "Mean"),
                        (Swatch::Dotted(c.text_faint), "\u{00b1}3\u{03c3}"),
                    ],
                );
            }
        }
        None => rspice_ui_kit::panels::inspector::muted_inspector_copy(ui, "No trial gave a value"),
    }

    // The statistics the row leaves out.
    section_header(ui, "Statistics", None);
    let unit = row.unit.as_str();
    let stats = shown.distribution;
    let failing_ink = c.err;
    if stats.count > 0 {
        let reading = |ui: &mut Ui, label: &str, value: f64| {
            let text = format_value(value, unit);
            if margin(row, value).is_some_and(|margin| margin < 0.0) {
                let _ = property_row_toned(ui, label, &text, failing_ink);
            } else {
                let _ = property_row(ui, label, &text);
            }
        };
        reading(ui, "Median", stats.median);
        reading(ui, "Minimum", stats.min);
        reading(ui, "Maximum", stats.max);
        let sigmas = |ui: &mut Ui, label: &str, value: Option<f64>| {
            if let Some(value) = value.filter(|value| value.is_finite()) {
                let text = format!("{} \u{03c3}", figure(value));
                if value < 0.0 {
                    let _ = property_row_toned(ui, label, &text, failing_ink);
                } else {
                    let _ = property_row(ui, label, &text);
                }
            }
        };
        let values = samples.iter().map(|(value, _)| *value).collect::<Vec<_>>();
        match digest
            .log(index)
            .then(|| log_statistics(row, &values))
            .flatten()
        {
            Some(logs) => {
                let _ = property_row(
                    ui,
                    "Geometric mean",
                    &format_value(logs.geometric_mean, unit),
                );
                let _ = property_row(
                    ui,
                    "Geometric std dev",
                    &format!("\u{00d7} {}", format_value(logs.geometric_std_dev, "")),
                );
                sigmas(ui, "Log mean to limit", logs.to_limit);
            }
            None => sigmas(
                ui,
                "Mean to limit",
                mean_to_limit(row, stats.mean, stats.std_dev),
            ),
        }
        if let Some(skewness) = stats.skewness {
            let _ = property_row(ui, "Skewness", &figure(skewness));
        }
        if let Some(kurtosis) = stats.kurtosis {
            let _ = property_row(ui, "Excess kurtosis", &figure(kurtosis));
        }
    }
    let unfinished = super::model::no_value(&shown);
    if unfinished > 0 {
        let words = super::model::unfinished_words(unfinished);
        let _ = property_row_toned(ui, "No value", &words, failing_ink);
    }

    // The trials that fail it, each choosing itself when pressed.
    let failing = shown.failing();
    if !failing.is_empty() {
        section_header(ui, "Failing trials", Some(&failing.len().to_string()));
        let lines = failing
            .iter()
            .map(|position| {
                let trial = &shown.statistics.trials[*position];
                let name = TextRun::Value(trial_title(trial));
                match trial.value {
                    Some(value) => [
                        vec![name],
                        reading(value, unit),
                        margin(row, value).map_or_else(Vec::new, |margin| {
                            reading_runs(&difference_text(margin, value, unit), unit)
                        }),
                    ],
                    None => [
                        vec![name],
                        vec![TextRun::Value("No value".to_owned())],
                        Vec::new(),
                    ],
                }
            })
            .collect::<Vec<_>>();
        if let Some(line) = fact_list(ui, "verify.monte_carlo.failing", &lines, &[1]) {
            let trial = &shown.statistics.trials[failing[line]];
            asked.choose = Some(MonteCarloChoice::Trial {
                analysis: trial.analysis,
                number: trial.index(),
            });
        }
    }

    // The campaign that ran its trials.
    let mut analyses = shown
        .trials
        .iter()
        .map(|position| shown.statistics.trials[*position].analysis)
        .collect::<Vec<_>>();
    analyses.sort_unstable();
    analyses.dedup();
    facts(
        ui,
        &campaign_facts(model, &digest.campaigns, duration, Some(&analyses)),
    );
    asked
}

/// A list of facts three columns wide, read as property rows read: a name
/// in the muted tone, a value where the property rows above set theirs, and
/// a figure at the right edge; the values in `failing` columns in the
/// failing tone. Returns the line the reader pressed.
fn fact_list(
    ui: &mut Ui,
    id: &'static str,
    lines: &[[Vec<TextRun>; 3]],
    failing: &[usize],
) -> Option<usize> {
    let cells = |line: usize| {
        lines[line]
            .iter()
            .enumerate()
            .map(|(column, runs)| {
                let runs = if column == 0 {
                    runs.iter()
                        .map(|run| TextRun::Muted(run.text().to_owned()))
                        .collect()
                } else {
                    runs.clone()
                };
                let cell = if runs.is_empty() {
                    Cell::empty()
                } else {
                    Cell::runs(runs)
                };
                if failing.contains(&column) {
                    cell.toned(crate::ui::widgets::table::Tone::Error)
                } else {
                    cell
                }
            })
            .collect::<Vec<_>>()
    };
    let rows = (0..lines.len()).map(cells).collect::<Vec<_>>();
    let fitted =
        |column: usize| fitted_plain_width(ui, rows.iter().filter_map(|row| row.get(column)));
    let edge = crate::ui::widgets::table::TABLE_EDGE_INSET - crate::ui::widgets::table::CELL_PAD;
    // The names take the property rows' label column, a longer one cut short
    // as a long label is, so the values start where the rows above start
    // theirs. The rows are measured from the body's inset; the table, from
    // the panel's edge it reaches out to.
    let given = ui.available_rect_before_wrap();
    let reach = given.left() - panel_bleed(ui, given).left();
    let (_, value_left) = property_row_control_columns(ui, given.width());
    let names = reach + value_left - crate::ui::widgets::table::CELL_PAD;
    let columns = [
        Column::words("Name", names),
        Column::name("Value", fitted(1)),
        Column::number("Margin", fitted(2) + edge),
    ];
    DataTable::new(id, &columns, lines.len())
        .list()
        .plain_rows()
        .show(ui, |line| rows[line].clone())
        .clicked
}

/// A chosen trial: Open in Results, the specifications it fails and those it
/// passes, each with its margin, and the seed that reproduces it.
fn chosen_trial(
    ui: &mut Ui,
    model: &Model,
    sheet: &Sheet,
    (campaign, trial): (&Campaign, usize),
) -> Asked {
    let mut asked = Asked::default();
    let Some(first) = campaign_trial(sheet, campaign, trial) else {
        return asked;
    };
    let evidence = model
        .simulation
        .active_run()
        .and_then(|run| trial_evidence(run, first));

    // Its one button, half the row, so a second stands beside it.
    let (row, _) = ui.allocate_exact_size(
        vec2(
            ui.available_width(),
            PANEL_SECTION_H + 2.0 * crate::ui::tokens::FORM_ROW_GAP + 4.0,
        ),
        egui::Sense::hover(),
    );
    let inner = row.shrink2(vec2(PANEL_INSET, 0.0));
    let half = ((inner.width() - BUTTON_GAP) * 0.5).floor();
    let mut buttons = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_size(inner.min, vec2(half, inner.height())))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let open = Button::new("Open in Results")
        .enabled(evidence.is_some())
        .min_width(half)
        .max_width(half)
        .show(&mut buttons);
    let open = if evidence.is_none() {
        open.on_disabled_hover_text("The run kept no record of this trial.")
    } else {
        open
    };
    if open.clicked() {
        asked.open = evidence;
    }

    // Each specification it was judged by, failing first.
    let judged = campaign
        .rows
        .iter()
        .filter_map(|index| {
            let row = &sheet.rows[*index];
            Some((*index, row, row.statistics.as_ref()?.trials.get(trial)?))
        })
        .collect::<Vec<_>>();
    let point = campaign.at.get(trial).copied().flatten();
    let several_points = campaign.points().len() > 1;
    for (title, passing) in [("Failing", false), ("Passing", true)] {
        let shown = judged
            .iter()
            .filter(|(_, _, judged)| judged.passing == passing)
            .collect::<Vec<_>>();
        if shown.is_empty() {
            continue;
        }
        section_header_words(ui, title, Some("Margin"));
        let lines = shown
            .iter()
            .map(|(_, row, judged)| {
                let name = TextRun::Value(row.name.clone());
                match judged.value {
                    Some(value) => [
                        vec![name],
                        reading(value, &row.unit),
                        margin(row, value).map_or_else(Vec::new, |margin| {
                            reading_runs(&difference_text(margin, value, &row.unit), &row.unit)
                        }),
                    ],
                    None => [
                        vec![name],
                        vec![TextRun::Value("No value".to_owned())],
                        Vec::new(),
                    ],
                }
            })
            .collect::<Vec<_>>();
        let failing = if passing { Vec::new() } else { vec![1] };
        let id = if passing {
            "verify.monte_carlo.trial.passing"
        } else {
            "verify.monte_carlo.trial.failing"
        };
        if let Some(line) = fact_list(ui, id, &lines, &failing) {
            asked.choose = Some(MonteCarloChoice::Specification {
                measurement: shown[line].1.measurement.clone(),
                point: point.filter(|_| several_points),
            });
        }
    }

    // What reproduces it.
    section_header(ui, "Trial", None);
    if let Some(seed) = first.seed() {
        let _ = property_row(ui, "Seed", &seed_text(seed));
    }
    if several_points && let Some(at) = point.and_then(|point| sheet.points.get(point)) {
        let _ = property_row(ui, "Point", &point_name(at));
    }
    asked
}
