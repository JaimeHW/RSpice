//! The Monte Carlo inspector: what the reader chose in either view, stated
//! whole.
//!
//! A specification: its trials drawn as a histogram or against a normal's
//! quantiles, the statistics its row leaves out, the trials that fail it and
//! the campaign that ran them. A trial: Open in Results and Add as corner,
//! then every specification it was judged by, the failing ones first, each
//! with its margin, and the seed that reproduces it. With nothing chosen,
//! the campaign.

use std::sync::Arc;

use egui::{Rect, Ui, UiBuilder, pos2, vec2};
use rspice_results::number_format::grouped_count;
use rspice_results::verification::{Row, Sheet, Trial};
use rspice_simulation::monte_carlo::auto_stop::YieldKnown;
use rspice_simulation_contract::run_set::MonteCarloSample;

use rspice_results::population_statistics::{NormalityTest, ppcc_normality};

use super::super::super::super::state::{
    MonteCarloPartner, MonteCarloPick, MonteCarloPicture, MonteCarloTrend,
};
use super::explore::{
    Partner, bar_trials, fitted_line, marked_value, mean_trend, moves_with, pairs, spread_trend,
    yield_known_since, yield_trend,
};
use super::model::{Campaign, Digest, LogStatistics, log_statistics, mean_to_limit};
use super::plots::{
    ScatterSpec, Swatch, TrendSpec, fit_words, legend, paint_histogram, paint_quantile,
    paint_scatter, paint_trend, ranked,
};
use super::spark::Inks;
use super::*;
use crate::ui::widgets::table::{TableState, TextRun, fitted_plain_width, reading_runs};
use crate::ui::widgets::{Button, SegmentedWidth, segmented_where};
use crate::workbench::design_system::{
    PANEL_INSET, PANEL_SECTION_H, panel_bleed, property_row, property_row_control_columns,
    property_row_toned, section_header, section_header_words,
};

/// The pictures of a specification's trials, in the order the
/// Distribution band's segmented group names them.
const PICTURES: [(MonteCarloPicture, &str); 3] = [
    (MonteCarloPicture::Histogram, "Histogram"),
    (MonteCarloPicture::Quantile, "Quantile"),
    (MonteCarloPicture::Scatter, "Scatter"),
];
/// What Against trial count follows, in the order its group names them.
const TRENDS: [(MonteCarloTrend, &str); 3] = [
    (MonteCarloTrend::Yield, "Yield"),
    (MonteCarloTrend::Mean, "Mean"),
    (MonteCarloTrend::StdDev, "Std dev"),
];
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
    /// Draw the trials this way.
    picture: Option<MonteCarloPicture>,
    /// Follow this as the trials add up.
    trend: Option<MonteCarloTrend>,
    /// Draw the chosen specification against this one.
    partner: Option<MonteCarloPartner>,
    /// List these trials alone in the Trials view, of this campaign.
    pick: Option<(MonteCarloPick, usize)>,
    /// Open this trial in Results, on this measurement.
    open: Option<(Evidence, String)>,
    /// Keep this trial as a corner of the test, or say why it cannot be.
    keep: Option<Result<MonteCarloSample, String>>,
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
    let digest = sheet.map(|sheet| {
        super::model::digest(
            ui.ctx(),
            (sheet, revision),
            cx.model.simulation.active_run(),
        )
    });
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
        Some((sheet, digest, Subject::Specification { index, row, point })) => specification(
            ui,
            (cx.model, sheet, digest),
            (index, row, point),
            (&cx.state.verification, duration.as_deref()),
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
    if let Some(picture) = asked.picture {
        session.monte_carlo_picture = picture;
    }
    if let Some(trend) = asked.trend {
        session.monte_carlo_trend = trend;
    }
    if let Some(partner) = asked.partner {
        session.monte_carlo_partner = Some(partner);
        session.monte_carlo_picture = MonteCarloPicture::Scatter;
    }
    if let Some((pick, campaign)) = asked.pick {
        // The Trials view opens on the bar's trials, every one of them.
        session.monte_carlo_campaign = Some(campaign);
        if pick.point.is_some() {
            session.monte_carlo_point = pick.point;
        }
        session.monte_carlo_pick = Some(pick);
        session.monte_carlo_failing_only = false;
        session.monte_carlo_trials_table.selection = None;
        session.monte_carlo_view = MonteCarloView::Trials;
    }
    if let Some(choose) = asked.choose {
        super::choose(session, choose);
    }
    if let Some((evidence, measurement)) = asked.open {
        open_in_results(cx, evidence, &measurement);
    }
    match asked.keep {
        Some(Ok(sample)) => {
            let _ = crate::workbench::surfaces::simulate::page_runset::add_trial_corner(cx, sample);
        }
        Some(Err(why)) => cx.wb.prompt_warning(why),
        None => {}
    }
}

/// What Add as corner offers for a trial.
#[derive(Debug, PartialEq)]
pub(crate) enum Keeping {
    /// Trial `trial` of the run, which the test can keep as a corner.
    Offered { trial: u64 },
    /// A corner of the test, named so, holds the trial already.
    Kept(String),
    /// The trial cannot be kept as a corner, for this reason.
    Refused(String),
}

/// Whether the trial `trial` of the run Verify shows can be kept as a corner
/// of the open test: only a trial of the test's own Monte Carlo run can,
/// whose run kept the setup that drew it, and only once.
pub(crate) fn keeping(model: &Model, trial: &Trial) -> Keeping {
    let Some(run) = model.simulation.active_run() else {
        return Keeping::Refused("The run is no longer kept.".to_owned());
    };
    let Some(number) = run
        .analyses
        .get(trial.analysis)
        .and_then(|analysis| analysis.provenance()?.pvt_point()?.trial())
        .map(|drawn| drawn.number)
    else {
        return Keeping::Refused(
            "A trial of the deck's own .MC analysis cannot be kept as a corner.".to_owned(),
        );
    };
    if let Some(corner) = model.sim_setup.run_set.trial_corner(run.run_id, number) {
        return Keeping::Kept(corner.name.clone());
    }
    let name = format!("Run {}", run.id);
    match run.setup.as_ref() {
        None => Keeping::Refused(format!(
            "{name} kept no setup, so its trials cannot be drawn again."
        )),
        Some(kept)
            if model
                .sim_setup
                .stable_analysis_plan()
                .is_ok_and(|open| open.id() != kept.test) =>
        {
            Keeping::Refused(format!(
                "{name} was run by another test; open that test to keep this trial as a corner."
            ))
        }
        Some(_) => Keeping::Offered { trial: number },
    }
}

/// Trial `trial` of the run Verify shows, drawn as that run's setup drew
/// it, over the design the run kept the digest of.
pub(crate) fn kept_trial(model: &Model, trial: u64) -> Result<MonteCarloSample, String> {
    let run = model
        .simulation
        .active_run()
        .ok_or("The run is no longer kept.")?;
    let (_, setup) = model.run_setup(run.run_id)?;
    Ok(MonteCarloSample::of(
        &setup.document.run_set.monte_carlo,
        trial,
        run.run_id,
        // By its number alone: "Trial 8 of Run 3".
        &format!("Run {}", run.id),
        run.setup.as_ref().and_then(|kept| kept.design),
    ))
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

/// The Distribution band's or another band's segmented group, standing on
/// the right of the header `title` gives it: `options`, greyed where
/// `enabled` says so, `chosen` among them. Returns the option pressed.
fn band_switch(
    ui: &mut Ui,
    (title, id): (&str, &'static str),
    options: &[&str],
    enabled: &[bool],
    chosen: usize,
) -> Option<usize> {
    section_header(ui, title, None);
    // The band the header just took, after whatever gap stands above it.
    let band_bottom = ui.min_rect().bottom();
    let band = Rect::from_x_y_ranges(
        ui.max_rect().x_range(),
        band_bottom - PANEL_SECTION_H..=band_bottom,
    );
    let width = crate::ui::widgets::segmented_natural_width(ui, options);
    let place = Rect::from_min_size(
        pos2(band.right() - PANEL_INSET - width, band.top() + 2.0),
        vec2(width, PANEL_SECTION_H - 4.0),
    );
    let mut group = ui.new_child(
        UiBuilder::new()
            .max_rect(place)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    group.spacing_mut().interact_size.y = place.height();
    let mut picked = chosen;
    segmented_where(
        &mut group,
        id,
        options,
        enabled,
        &mut picked,
        SegmentedWidth::Natural,
    )
    .then_some(picked)
}

/// A plot's room under its band: as tall as its share of the width, within
/// the least and most a picture reads at, a child to draw it in.
pub(super) fn plot_room(ui: &mut Ui) -> Ui {
    let height = (ui.available_width() * 0.62).clamp(PICTURE_LEAST_H, PICTURE_MOST_H);
    let (room, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    ui.new_child(UiBuilder::new().max_rect(room.shrink2(vec2(0.0, 6.0))))
}

/// What the Statistics and Normality rows state of one specification's
/// values beyond the sheet's own statistics.
#[derive(Debug)]
struct Shape {
    /// The values by their logarithms, where those are what is drawn.
    logs: Option<LogStatistics>,
    /// Filliben's test, on the logarithms where those are drawn, and how
    /// many values it read.
    normality: Option<(NormalityTest, usize)>,
}

impl Shape {
    fn of(row: &Row, samples: &[(f64, bool)], log: bool) -> Self {
        let values = samples.iter().map(|(value, _)| *value).collect::<Vec<_>>();
        let read = values
            .iter()
            .filter(|value| !log || **value > 0.0)
            .map(|value| if log { value.log10() } else { *value })
            .collect::<Vec<_>>();
        Self {
            logs: log.then(|| log_statistics(row, &values)).flatten(),
            normality: ppcc_normality(&read).map(|test| (test, read.len())),
        }
    }
}

/// The trials of two specifications as their scatter draws them.
#[derive(Debug)]
struct Scattered {
    drawn: Vec<(f64, f64, bool)>,
    fit: Option<(f64, f64)>,
    /// The mean of each specification.
    middle: (f64, f64),
}

impl Scattered {
    fn of(drawn: Vec<(f64, f64, bool)>) -> Self {
        let count = drawn.len().max(1) as f64;
        Self {
            fit: fitted_line(&drawn),
            middle: (
                drawn.iter().map(|(y, _, _)| y).sum::<f64>() / count,
                drawn.iter().map(|(_, x, _)| x).sum::<f64>() / count,
            ),
            drawn,
        }
    }
}

/// A correlation as a list states it: signed, to two places, `+0.82`.
fn signed_r(r: f64) -> String {
    let sign = if r < 0.0 { '\u{2212}' } else { '+' };
    format!("{sign}{:.2}", r.abs())
}

/// A chosen specification: its distribution, statistics, how they settled
/// as the trials added up, what moves with it, the trials that fail it and
/// the campaign.
fn specification(
    ui: &mut Ui,
    (model, sheet, digest): (&Model, &Sheet, &Digest),
    (index, row, point): (usize, &Row, Option<usize>),
    (session, duration): (&VerificationSessionState, Option<&str>),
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
    let campaign_at = digest
        .campaigns
        .iter()
        .position(|campaign| campaign.rows.contains(&index));
    let campaign = campaign_at.map(|at| &digest.campaigns[at]);
    // What is worked out of every trial is kept while the same specification
    // of the same sheet is chosen.
    let chosen_row = (digest.revision, index, point);
    let partners = campaign.map_or_else(Arc::default, |campaign| {
        kept(ui.ctx(), "partners", chosen_row, || {
            moves_with((sheet, digest), campaign, point, index)
        })
    });
    let partner = session
        .monte_carlo_partner
        .as_ref()
        .filter(|partner| partner.of == row.measurement)
        .and_then(|partner| {
            partners
                .iter()
                .find(|other| sheet.rows[other.row].measurement == partner.with)
        })
        .copied();

    // The Distribution band, its pictures a segmented group on it; Scatter
    // once a specification is picked from Moves with.
    let picture = match session.monte_carlo_picture {
        MonteCarloPicture::Scatter if partner.is_none() => MonteCarloPicture::Histogram,
        picture => picture,
    };
    let names = PICTURES.map(|(_, name)| name);
    let chosen = PICTURES
        .iter()
        .position(|(shown, _)| *shown == picture)
        .unwrap_or(0);
    if let Some(at) = band_switch(
        ui,
        ("Distribution", "verify.monte_carlo.picture"),
        &names,
        &[true, true, partner.is_some()],
        chosen,
    ) {
        asked.picture = Some(PICTURES[at].0);
    }
    let ground = c.bg_panel;
    match (
        digest
            .facts(index, point)
            .and_then(|facts| facts.distribution.as_deref()),
        picture,
    ) {
        (Some(_), MonteCarloPicture::Scatter) => {
            if let (Some(partner), Some(campaign)) = (partner, campaign) {
                let other = &sheet.rows[partner.row];
                let spec = ScatterSpec {
                    y: (row, digest.log(index)),
                    x: (other, digest.log(partner.row)),
                };
                let pair = (chosen_row, partner.row);
                let trials = kept(ui.ctx(), "scattered trials", pair, || {
                    Scattered::of(pairs(
                        (sheet, digest),
                        campaign,
                        point,
                        (index, partner.row),
                    ))
                });
                let fit = trials.fit;
                paint_scatter(&mut plot_room(ui), spec, &trials.drawn, fit, ground);
                let slope = fit.map(|(slope, _)| slope);
                let words = fit_words(spec, partner.r, slope, trials.middle);
                legend(
                    ui,
                    &[
                        (Swatch::Dot(c.text_dim), "Pass"),
                        (Swatch::Dot(inks.limit), "Fail"),
                        (Swatch::Line(c.text_dim), &words),
                    ],
                );
            }
        }
        (Some(distribution), MonteCarloPicture::Quantile) => {
            let trials = kept(ui.ctx(), "ranked trials", chosen_row, || {
                ranked(distribution, &shown.samples())
            });
            paint_quantile(&mut plot_room(ui), row, distribution, &trials, ground);
            legend(
                ui,
                &[
                    (Swatch::Dot(c.text_dim), "Pass"),
                    (Swatch::Dot(inks.limit), "Fail"),
                    (Swatch::Line(c.text_dim), "Normal population"),
                ],
            );
        }
        (Some(distribution), _) => {
            let mark = marked_value((sheet, digest), index, point, session.monte_carlo_marked);
            let edges = &distribution.bins.edges;
            // The bar whose trials the Trials view lists alone, read from
            // the edges the pick was made from.
            let picked = session
                .monte_carlo_pick
                .as_ref()
                .filter(|pick| pick.measurement == row.measurement && pick.point == point)
                .and_then(|pick| {
                    edges.windows(2).position(|edge| {
                        distribution.value(edge[0]).to_bits() == pick.low.to_bits()
                            && distribution.value(edge[1]).to_bits() == pick.high.to_bits()
                    })
                });
            let pressed = paint_histogram(
                &mut plot_room(ui),
                row,
                distribution,
                (mark, picked, ground),
            );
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
            if let (Some(bin), Some(campaign)) = (pressed, campaign_at) {
                let edges = &distribution.bins.edges;
                asked.pick = Some((
                    MonteCarloPick {
                        measurement: row.measurement.clone(),
                        point,
                        low: distribution.value(edges[bin]),
                        high: distribution.value(edges[bin + 1]),
                        trials: bar_trials(&shown, distribution, bin),
                    },
                    campaign,
                ));
            }
        }
        (None, _) => {
            rspice_ui_kit::panels::inspector::muted_inspector_copy(ui, "No trial gave a value");
        }
    }

    // The statistics the row leaves out.
    section_header(ui, "Statistics", None);
    let unit = row.unit.as_str();
    let stats = shown.distribution;
    let failing_ink = c.err;
    let log = digest.log(index);
    if stats.count > 0 {
        let reading = |ui: &mut Ui, label: &str, value: f64| {
            let text = format_value(value, unit);
            if row.signed_margin(value).is_some_and(|margin| margin < 0.0) {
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
        let shape = kept(ui.ctx(), "shape", chosen_row, || {
            Shape::of(row, &shown.samples(), log)
        });
        match &shape.logs {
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
        if let Some((test, count)) = shape.normality {
            let shape = if log { "log-normal" } else { "normal" };
            let verdict = match (test.normal(), log) {
                (true, false) => "Normal".to_owned(),
                (true, true) => "Log-normal".to_owned(),
                (false, _) => format!("Not {shape}"),
            };
            let _ = property_row(
                ui,
                "Normality",
                &format!("{verdict} (r = {:.3})", test.correlation),
            )
            .on_hover_text(format!(
                "Probability-plot correlation test at 5 %: r above {:.3} for {} trials \
                 reads as {shape}.",
                test.critical,
                grouped_count(count)
            ));
        }
    }
    let unfinished = super::model::no_value(&shown);
    if unfinished > 0 {
        let words = super::model::unfinished_words(unfinished);
        let _ = property_row_toned(ui, "No value", &words, failing_ink);
    }

    if digest
        .facts(index, point)
        .is_some_and(|facts| facts.identical)
    {
        let words = format!("{}.", digest.identical_words());
        rspice_ui_kit::panels::inspector::muted_inspector_copy(ui, &words);
    } else {
        // How the yield, mean or spread settled as the trials added up.
        against_trial_count(
            ui,
            (model, digest),
            (index, row, point),
            session,
            &mut asked,
        );
    }

    // The other specifications that move with it.
    if !partners.is_empty() {
        section_header_words(ui, "Moves with", Some("Correlation"));
        let line = |line: usize| {
            let other = &partners[line];
            [
                vec![TextRun::Value(sheet.rows[other.row].name.clone())],
                Vec::new(),
                vec![TextRun::Value(signed_r(other.r))],
            ]
        };
        let hints = partners
            .iter()
            .map(|other: &Partner| match other.trials {
                1 => "Worked out over 1 trial with both values.".to_owned(),
                trials => format!(
                    "Worked out over {} trials with both values.",
                    grouped_count(trials)
                ),
            })
            .collect::<Vec<_>>();
        let selected = partner.and_then(|partner| {
            partners
                .iter()
                .position(|other| other.row == partner.row)
                .filter(|_| picture == MonteCarloPicture::Scatter)
        });
        let widths = fact_widths(ui, (0..partners.len()).map(line));
        if let Some(line) = fact_list_marked(
            ui,
            ("verify.monte_carlo.moves_with", widths),
            (partners.len(), &line),
            (&[], selected, &hints),
        ) {
            asked.partner = Some(MonteCarloPartner {
                of: row.measurement.clone(),
                with: sheet.rows[partners[line].row].measurement.clone(),
            });
        }
    }

    // The trials that fail it, each choosing itself when pressed. There may
    // be thousands: their widths are measured once, and a line is made once
    // it is in view.
    let failing = digest
        .facts(index, point)
        .map_or(&[][..], |facts| facts.failing.as_slice());
    if !failing.is_empty() {
        section_header(ui, "Failing trials", Some(&failing.len().to_string()));
        let line = |line: usize| {
            let trial = &shown.statistics.trials[failing[line]];
            judged_line(trial_title(trial), row, trial.value)
        };
        let scale = ui.ctx().pixels_per_point();
        let widths = *kept(ui.ctx(), "failing trials", (chosen_row, scale), || {
            fact_widths(ui, (0..failing.len()).map(line))
        });
        if let Some(line) = fact_list(
            ui,
            ("verify.monte_carlo.failing", widths),
            (failing.len(), &line),
            &[1],
        ) {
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

/// The Against trial count band: the yield, mean or standard deviation
/// after each trial in the order they were drawn, its interval at the
/// run's confidence, the yield target dashed, and a line saying what is
/// known.
fn against_trial_count(
    ui: &mut Ui,
    (model, digest): (&Model, &Digest),
    (index, row, point): (usize, &Row, Option<usize>),
    session: &VerificationSessionState,
    asked: &mut Asked,
) {
    let Some(shown) = row
        .statistics
        .as_ref()
        .and_then(|statistics| population(statistics, point))
    else {
        return;
    };
    let judged = shown.yield_count.is_some();
    let trend = match session.monte_carlo_trend {
        MonteCarloTrend::Yield if !judged => MonteCarloTrend::Mean,
        trend => trend,
    };
    let names = TRENDS.map(|(_, name)| name);
    let chosen = TRENDS
        .iter()
        .position(|(shown, _)| *shown == trend)
        .unwrap_or(0);
    if let Some(at) = band_switch(
        ui,
        ("Against trial count", "verify.monte_carlo.trend"),
        &names,
        &[judged, true, true],
        chosen,
    ) {
        asked.trend = Some(TRENDS[at].0);
    }
    let confidence = model.sim_setup.run_set.monte_carlo.confidence_pct;
    let gate = monte_carlo_gate(model);
    let target = match gate {
        rspice_results::specification::MonteCarloSpecificationGate::YieldAtLeast { percent } => {
            Some(percent)
        }
        rspice_results::specification::MonteCarloSpecificationGate::NotGated => None,
    };
    let unit = row.unit.as_str();
    let followed = kept(
        ui.ctx(),
        "trend",
        (
            (digest.revision, index, point),
            trend,
            (confidence.to_bits(), target.map(f64::to_bits)),
        ),
        || match trend {
            MonteCarloTrend::Yield => {
                let points = yield_trend(&shown, confidence);
                let known = target
                    .and_then(|target| yield_known_since(&shown, &points, target, confidence));
                (points, known)
            }
            MonteCarloTrend::Mean => (mean_trend(&shown, confidence), None),
            MonteCarloTrend::StdDev => (spread_trend(&shown, confidence), None),
        },
    );
    let (points, known) = &*followed;
    let Some(last) = points.last().copied() else {
        rspice_ui_kit::panels::inspector::muted_inspector_copy(ui, "Too few trials gave a value");
        return;
    };
    let ground = Tokens::get(ui.ctx()).color.bg_panel;
    let (name, shown_unit, dashed) = match trend {
        MonteCarloTrend::Yield => ("Yield", "%", target),
        MonteCarloTrend::Mean => ("Mean", unit, None),
        MonteCarloTrend::StdDev => ("Std dev", unit, None),
    };
    paint_trend(
        &mut plot_room(ui),
        TrendSpec {
            name,
            unit: shown_unit,
            target: dashed,
        },
        points,
        ground,
    );
    let level = format!("{}\u{a0}%", figure_trimmed(confidence));
    let line = match (trend, target) {
        (MonteCarloTrend::Yield, Some(target)) => {
            let percent = format!("{}\u{a0}%", figure_trimmed(target));
            match known {
                Some((YieldKnown::Above, after)) => {
                    format!(
                        "The yield is known to be above {percent} after {} trials.",
                        grouped_count(*after)
                    )
                }
                Some((YieldKnown::Below, after)) => {
                    format!(
                        "The yield is known to be below {percent} after {} trials.",
                        grouped_count(*after)
                    )
                }
                None => "Not known yet: run more trials.".to_owned(),
            }
        }
        _ => {
            let what = match trend {
                MonteCarloTrend::Yield => "yield",
                MonteCarloTrend::Mean => "mean",
                MonteCarloTrend::StdDev => "standard deviation",
            };
            match last.band {
                Some((low, high)) => {
                    let (low, high) = if trend == MonteCarloTrend::Yield {
                        let [low, high] = interval_ends((low, high));
                        (low, format!("{high}\u{a0}%"))
                    } else {
                        range_words(low, high, shown_unit)
                    };
                    format!(
                        "After {} trials the {what} lies between {low} and {high} at {level} \
                         confidence.",
                        grouped_count(last.trials)
                    )
                }
                None => "Not known yet: run more trials.".to_owned(),
            }
        }
    };
    rspice_ui_kit::panels::inspector::muted_inspector_copy(ui, &line);
}

/// The two ends of a range as a sentence states them: the unit once where
/// both share it, and each figure held to its unit across a line's end,
/// `42.69 and 42.98 dB`.
fn range_words(low: f64, high: f64, unit: &str) -> (String, String) {
    let high = format_value(high, unit);
    let low = format_value(low, unit);
    let low = high
        .rsplit_once(' ')
        .and_then(|(_, suffix)| low.strip_suffix(&format!(" {suffix}")).map(str::to_owned))
        .unwrap_or(low);
    (low.replace(' ', "\u{a0}"), high.replace(' ', "\u{a0}"))
}

/// A percentage without the zeros nobody wrote: `95`, `99.5`.
fn figure_trimmed(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// One line of a list of facts: a name, a value and a figure.
type FactLine = [Vec<TextRun>; 3];

/// A value `row` judged, on the line of `name`: the value and its margin, or
/// that there is none.
fn judged_line(name: String, row: &Row, value: Option<f64>) -> FactLine {
    let unit = row.unit.as_str();
    let (value, margin) = match value {
        Some(value) => (
            reading(value, unit),
            row.signed_margin(value).map_or_else(Vec::new, |margin| {
                reading_runs(&difference_text(margin, value, unit), unit)
            }),
        ),
        None => (vec![TextRun::Value("No value".to_owned())], Vec::new()),
    };
    [vec![TextRun::Value(name)], value, margin]
}

/// How wide the values and the figures of `lines` stand.
fn fact_widths(ui: &Ui, lines: impl Iterator<Item = FactLine>) -> [f32; 2] {
    let (values, figures): (Vec<Cell>, Vec<Cell>) = lines
        .map(|[_, value, figure]| (Cell::runs(value), Cell::runs(figure)))
        .unzip();
    [values, figures].map(|cells| fitted_plain_width(ui, &longest_spellings(cells)))
}

/// A list of `count` facts three columns wide, read as property rows read: a
/// name in the muted tone, a value where the property rows above set theirs,
/// and a figure at the right edge; the values in `failing` columns in the
/// failing tone. Only the lines in view are asked of `line_at`; `widths` are
/// their [`fact_widths`]. Returns the line the reader pressed.
fn fact_list(
    ui: &mut Ui,
    (id, widths): (&'static str, [f32; 2]),
    (count, line_at): (usize, &dyn Fn(usize) -> FactLine),
    failing: &[usize],
) -> Option<usize> {
    fact_list_marked(ui, (id, widths), (count, line_at), (failing, None, &[]))
}

/// A [`fact_list`] with its `selected` line in the selection's wash, and a
/// hover note for each line that has one in `hints`.
fn fact_list_marked(
    ui: &mut Ui,
    (id, [value_w, figure_w]): (&'static str, [f32; 2]),
    (count, line_at): (usize, &dyn Fn(usize) -> FactLine),
    (failing, selected, hints): (&[usize], Option<usize>, &[String]),
) -> Option<usize> {
    let cells = |line: usize| {
        line_at(line)
            .into_iter()
            .enumerate()
            .map(|(column, runs)| {
                let runs = if column == 0 {
                    runs.iter()
                        .map(|run| TextRun::Muted(run.text().to_owned()))
                        .collect()
                } else {
                    runs
                };
                let cell = if runs.is_empty() {
                    Cell::empty()
                } else {
                    Cell::runs(runs)
                };
                let cell = match hints.get(line) {
                    Some(hint) => cell.hint(hint),
                    None => cell,
                };
                if failing.contains(&column) {
                    cell.toned(crate::ui::widgets::table::Tone::Error)
                } else {
                    cell
                }
            })
            .collect::<Vec<_>>()
    };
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
        Column::name("Value", value_w),
        Column::number("Margin", figure_w + edge),
    ];
    // The selection is drawn from the reader's choice each frame, never
    // kept by the list.
    let mut state = TableState::default();
    if let Some(line) = selected {
        state.select(line, None);
    }
    DataTable::new(id, &columns, count)
        .list()
        .plain_rows()
        .state(&mut state)
        .show(ui, cells)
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

    // Its two buttons, half the row each.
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
        asked.open = evidence
            .zip(leading_specification(sheet, campaign, trial))
            .map(|(evidence, row)| (evidence, row.measurement.clone()));
    }
    let mut beside = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_size(
                pos2(inner.min.x + half + BUTTON_GAP, inner.min.y),
                vec2(half, inner.height()),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let keeping = keeping(model, first);
    let label = match keeping {
        Keeping::Kept(_) => "Corner added",
        _ => "Add as corner",
    };
    let keep = Button::new(label)
        .enabled(matches!(keeping, Keeping::Offered { .. }))
        .min_width(half)
        .max_width(half)
        .show(&mut beside);
    let keep = match &keeping {
        Keeping::Offered { .. } => keep,
        Keeping::Kept(corner) => {
            keep.on_disabled_hover_text(format!("The corner {corner} holds this trial."))
        }
        Keeping::Refused(why) => keep.on_disabled_hover_text(why.as_str()),
    };
    if keep.clicked()
        && let Keeping::Offered { trial } = keeping
    {
        asked.keep = Some(kept_trial(model, trial));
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
        let line = |line: usize| {
            let (_, row, judged) = shown[line];
            judged_line(row.name.clone(), row, judged.value)
        };
        let widths = fact_widths(ui, (0..shown.len()).map(line));
        let failing = if passing { Vec::new() } else { vec![1] };
        let id = if passing {
            "verify.monte_carlo.trial.passing"
        } else {
            "verify.monte_carlo.trial.failing"
        };
        if let Some(line) = fact_list(ui, (id, widths), (shown.len(), &line), &failing) {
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
