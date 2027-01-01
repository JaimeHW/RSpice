//! The Contributors inspector: the quantity or the instance the reader
//! chose, against the chosen specification, and how the shares were found.
//!
//! A quantity: how it is drawn, a scatter of the specification against its
//! draws with the fit's line through them, its share of the variance, its
//! correlation and the slope. An instance: each of its quantities' shares.
//! Under either, or alone with nothing chosen, the method.

use rspice_results::monte_carlo_draws::contributions::{
    FitMethod, QuantityContribution, SpecificationContributions, joint_fit_trials,
};
use rspice_results::monte_carlo_draws::{DrawDistribution, SpreadKind};

use super::super::inspect::plot_room;
use super::super::plots::{
    ScatterSide, Swatch, legend, paint_scatter_sides, prefixed_unit, significant,
};
use super::super::spark::Inks;
use super::*;
use crate::workbench::design_system::{property_row, section_header};

/// The fit the view shows, while it reads the sheet that stands.
fn current<'s>(model: &Model, state: &'s ContributorsState) -> Option<&'s Arc<Shown>> {
    state
        .shown
        .as_ref()
        .filter(|shown| shown.revision == model.simulation.verification_revision())
}

/// The inspector's heading while Contributors shows: the chosen quantity's
/// name, or the chosen instance's, and the kind of thing it is. `None` with
/// nothing chosen.
pub(crate) fn heading(
    model: &Model,
    session: &VerificationSessionState,
) -> Option<(String, &'static str)> {
    let state = &session.monte_carlo_contributors;
    let shown = current(model, state)?;
    match state.chosen.as_ref()? {
        Contributor::Quantity(key) => Some((
            quantity_title(&shown.found.quantities[shown.quantity(key)?]),
            "Varied parameter",
        )),
        Contributor::Owner(key) => {
            let quantity = shown
                .found
                .quantities
                .iter()
                .find(|quantity| owner_key(&quantity.owner) == *key)?;
            let kind = match &quantity.owner {
                QuantityOwner::Model(_) => "Model card",
                QuantityOwner::Instance(path) => element_kind(path),
                QuantityOwner::Global => "Part",
            };
            Some((quantity.owner.name()?.to_owned(), kind))
        }
    }
}

/// What an element is called by its letter: a transistor or a diode is a
/// device, anything else a part.
fn element_kind(path: &str) -> &'static str {
    let element = path.rsplit('.').next().unwrap_or(path);
    match element
        .chars()
        .next()
        .map(|letter| letter.to_ascii_uppercase())
    {
        Some('M' | 'Q' | 'D' | 'J' | 'Z') => "Device",
        _ => "Part",
    }
}

/// Draw the Contributors inspector.
pub(crate) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let session = &cx.state.verification;
    let state = &session.monte_carlo_contributors;
    let (Some(sheet), Some(shown)) = (
        cx.model.simulation.verification_sheet(),
        current(cx.model, state),
    ) else {
        section_header(ui, "Contributors", None);
        rspice_ui_kit::panels::inspector::muted_inspector_copy(
            ui,
            if state.job.is_some() {
                "Finding each varied parameter's share"
            } else {
                "No contributors found"
            },
        );
        return;
    };
    let specification = shown.specification(sheet, chosen_measurement(session));
    let (Some(fit), Some(row)) = (
        shown.found.specifications.get(specification),
        shown
            .inputs
            .rows
            .get(specification)
            .and_then(|row| sheet.rows.get(*row)),
    ) else {
        return;
    };
    match state.chosen.as_ref() {
        Some(Contributor::Quantity(key)) => {
            if let Some(quantity) = shown.quantity(key) {
                let digest = super::super::model::digest(
                    ui.ctx(),
                    (sheet, cx.model.simulation.verification_revision()),
                    cx.model.simulation.active_run(),
                );
                let log = digest.log(shown.inputs.rows[specification]);
                chosen_quantity(ui, (sheet, shown), (specification, row, log), quantity);
            }
        }
        Some(Contributor::Owner(key)) => chosen_owner(ui, shown, (specification, row), key),
        None => {}
    }
    method(ui, shown, fit);
}

/// A share of variance at four significant digits: `24.13 %`.
pub(super) fn percent(share: f64) -> String {
    format!("{} %", significant(share * 100.0))
}

/// What the inspector says of a quantity: how it is drawn, then the
/// specification against its draws.
fn chosen_quantity(
    ui: &mut Ui,
    (sheet, shown): (&Sheet, &Shown),
    (specification, row, log): (usize, &Row, bool),
    index: usize,
) {
    let quantity = &shown.found.quantities[index];
    let unit = draw_unit(quantity);
    section_header(ui, "Draw", None);
    let _ = property_row(ui, "Kind", kind_name(quantity.kind));
    let _ = property_row(ui, "Distribution", distribution_name(quantity.distribution));
    let (label, spread) = spread_words(quantity, unit);
    let _ = property_row(ui, label, &spread);
    section_header(ui, &format!("Against {}", row.name), None);
    let contribution = shown.contribution(specification, index);
    let drawn = pairs(ui, (sheet, shown), (specification, log), index);
    let middle = mean(drawn.iter().map(|(y, _, _)| *y));
    let scale = if quantity.relative { 100.0 } else { 1.0 };
    // The fit's line through the trials' middle, at its slope; a
    // specification drawn on its logarithm has no straight line to draw.
    let fit = contribution
        .filter(|_| !log && !drawn.is_empty())
        .map(|contribution| {
            let slope = contribution.slope / scale;
            let across = mean(drawn.iter().map(|(_, x, _)| *x));
            (slope, middle - slope * across)
        });
    let t = Tokens::get(ui.ctx());
    let inks = Inks::of(&t);
    paint_scatter_sides(
        &mut plot_room(ui),
        (
            ScatterSide::of_row(row, log),
            ScatterSide {
                name: parameter_name(quantity),
                unit,
                log: false,
                bounds: Vec::new(),
            },
        ),
        &drawn,
        fit,
        t.color.bg_panel,
    );
    let mut entries = vec![
        (Swatch::Dot(t.color.text_dim), "Pass"),
        (Swatch::Dot(inks.limit), "Fail"),
    ];
    if fit.is_some() {
        entries.push((Swatch::Line(t.color.text_dim), "Fit"));
    }
    legend(ui, &entries);
    let absent = || "\u{2014}".to_owned();
    let _ = property_row(
        ui,
        "Share of variance",
        &contribution.map_or_else(absent, |contribution| percent(contribution.share)),
    );
    let _ = property_row(
        ui,
        "Correlation",
        &contribution.map_or_else(absent, |contribution| significant(contribution.correlation)),
    );
    let _ = property_row(
        ui,
        "Slope",
        &contribution.map_or_else(absent, |contribution| {
            slope_text(
                contribution.slope / scale,
                prefixed_unit(middle, &row.unit),
                (unit, quantity.spread),
            )
        }),
    );
}

/// The mean of `values`; zero of none.
fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0usize), |(sum, count), value| {
        (sum + value, count + 1)
    });
    if count == 0 { 0.0 } else { sum / count as f64 }
}

/// The trials' (specification, draw, failing) of quantity `index`, the
/// specification on its logarithm when `log`, a fraction of a card's value
/// in percent; worked out once a fit.
fn pairs(
    ui: &Ui,
    (sheet, shown): (&Sheet, &Shown),
    (specification, log): (usize, bool),
    index: usize,
) -> Arc<Vec<(f64, f64, bool)>> {
    let id = egui::Id::new((
        "verify.monte_carlo.contributors.pairs",
        shown.inputs.set,
        shown.inputs.stamp,
        specification,
        index,
        log,
    ));
    if let Some(kept) = ui
        .ctx()
        .data(|data| data.get_temp::<Arc<Vec<(f64, f64, bool)>>>(id))
    {
        return kept;
    }
    let made = Arc::new(drawn_pairs((sheet, shown), (specification, log), index));
    ui.ctx()
        .data_mut(|data| data.insert_temp(id, Arc::clone(&made)));
    made
}

/// [`pairs`], worked out.
pub(super) fn drawn_pairs(
    (sheet, shown): (&Sheet, &Shown),
    (specification, log): (usize, bool),
    index: usize,
) -> Vec<(f64, f64, bool)> {
    let wanted = &shown.found.quantities[index];
    let scale = if wanted.relative { 100.0 } else { 1.0 };
    let Some(row) = shown
        .inputs
        .rows
        .get(specification)
        .and_then(|row| sheet.rows.get(*row))
    else {
        return Vec::new();
    };
    let Some(statistics) = row.statistics.as_ref() else {
        return Vec::new();
    };
    // Trials that drew the same quantities share one table: the column is
    // found once a table.
    let mut columns: Vec<(usize, Option<usize>)> = Vec::new();
    shown
        .inputs
        .trials
        .iter()
        .zip(&shown.inputs.draws)
        .filter_map(|(trial, (record, at))| {
            let table = record.quantities();
            let address = table.as_ptr().addr();
            let column = match columns.iter().find(|(held, _)| *held == address) {
                Some((_, column)) => *column,
                None => {
                    let column = table.iter().position(|each| each.same_quantity(wanted));
                    columns.push((address, column));
                    column
                }
            };
            let drawn = record.value(*at, column?)?;
            let judged = statistics.trials.get(*trial)?;
            let value = judged.value?;
            let y = if log {
                (value > 0.0).then(|| value.log10())?
            } else {
                value
            };
            Some((y, drawn * scale, !judged.passing))
        })
        .collect()
}

/// What the inspector says of an instance: each of its quantities' shares,
/// the largest first, under their share together.
fn chosen_owner(ui: &mut Ui, shown: &Shown, (specification, row): (usize, &Row), key: &str) {
    let mut members = shown
        .found
        .quantities
        .iter()
        .enumerate()
        .filter(|(_, quantity)| owner_key(&quantity.owner) == key)
        .map(|(index, _)| (index, shown.contribution(specification, index)))
        .collect::<Vec<_>>();
    let share = |contribution: Option<QuantityContribution>| {
        contribution.map_or(-1.0, |contribution| contribution.share)
    };
    members.sort_by(|left, right| share(right.1).total_cmp(&share(left.1)));
    section_header(ui, &format!("Against {}", row.name), None);
    if members.len() > 1 {
        let held = members
            .iter()
            .filter_map(|(_, contribution)| *contribution)
            .map(|contribution| contribution.share)
            .collect::<Vec<_>>();
        let _ = property_row(
            ui,
            "Together",
            &if held.is_empty() {
                "\u{2014}".to_owned()
            } else {
                percent(held.iter().sum::<f64>().min(shown.explained(specification)))
            },
        );
    }
    for (index, contribution) in members {
        let _ = property_row(
            ui,
            parameter_name(&shown.found.quantities[index]),
            &contribution.map_or_else(
                || "\u{2014}".to_owned(),
                |contribution| percent(contribution.share),
            ),
        );
    }
}

/// How the shares of a specification were found, and what that leaves out.
fn method(ui: &mut Ui, shown: &Shown, fit: &SpecificationContributions) {
    section_header(ui, "Method", None);
    let _ = property_row(
        ui,
        "Fit",
        match fit.method {
            FitMethod::Joint { .. } => "Joint linear fit",
            FitMethod::OneAtATime { .. } => "One parameter at a time",
        },
    );
    let trials = if fit.trials == shown.inputs.at_point {
        fit.trials.to_string()
    } else {
        format!("{} of {}", fit.trials, shown.inputs.at_point)
    };
    let _ = property_row(ui, "Trials", &trials);
    let _ = property_row(ui, "Varied parameters", &fit.varied.to_string());
    rspice_ui_kit::panels::inspector::muted_inspector_copy(ui, &method_sentence(fit));
}

/// What the Method section says under its rows: how much of the variance a
/// joint fit explains, or why the shares are each parameter's alone.
pub(super) fn method_sentence(fit: &SpecificationContributions) -> String {
    match fit.method {
        FitMethod::Joint { r_squared, .. } => {
            format!("The fit explains {} of the variance.", percent(r_squared))
        }
        FitMethod::OneAtATime { .. } if fit.varied == 0 => {
            "Nothing these trials drew varied over them.".to_owned()
        }
        FitMethod::OneAtATime { collinear: true } => {
            "Some varied parameters move together too closely for a joint fit to tell them apart."
                .to_owned()
        }
        FitMethod::OneAtATime { collinear: false } => format!(
            "A joint fit needs more trials than varied parameters. Run {} or more trials for one.",
            joint_fit_trials(fit.varied)
        ),
    }
}

/// A distribution's name.
fn distribution_name(distribution: DrawDistribution) -> &'static str {
    match distribution {
        DrawDistribution::Gaussian => "Gaussian",
        DrawDistribution::Uniform => "Uniform",
        DrawDistribution::Lognormal => "Lognormal",
        DrawDistribution::TwoPoint => "Two-point",
        DrawDistribution::Listed => "From the netlist",
    }
}

/// A quantity's spread as its row names and states it: its sigma or its
/// half range, in percent where the author wrote one.
pub(super) fn spread_words(quantity: &DrawnQuantity, unit: &str) -> (&'static str, String) {
    let label = match quantity.spread_kind {
        SpreadKind::StandardDeviation => "Sigma",
        SpreadKind::HalfRange => "Half range",
    };
    let spread = match quantity.percent {
        Some(percent) => format!("{percent} %"),
        None if quantity.relative => percent(quantity.spread),
        None => {
            let (prefixed, scale) = prefixed_unit(quantity.spread, unit);
            format!("{} {prefixed}", significant(quantity.spread / scale))
                .trim_end()
                .to_owned()
        }
    };
    (label, spread)
}

/// A slope of `per_unit` specification units, scaled to `y`'s prefix, for
/// each of the draw's `unit` in the prefix its `spread` is stated in, so
/// the slope times the spread is the move: `−0.1982 dB per mV` beside a
/// sigma of `2.840 mV`.
pub(super) fn slope_text(
    per_unit: f64,
    (y_unit, y_scale): (String, f64),
    (unit, spread): (&str, f64),
) -> String {
    let per_unit = per_unit / y_scale;
    let (figure, per) = match unit {
        "" | "%" => (significant(per_unit), unit.to_owned()),
        unit => {
            let (per, scale) = prefixed_unit(spread, unit);
            (significant(per_unit * scale), per)
        }
    };
    match (y_unit.is_empty(), per.is_empty()) {
        (false, false) => format!("{figure} {y_unit} per {per}"),
        (true, false) => format!("{figure} per {per}"),
        (false, true) => format!("{figure} {y_unit} per unit"),
        (true, true) => format!("{figure} per unit"),
    }
}
