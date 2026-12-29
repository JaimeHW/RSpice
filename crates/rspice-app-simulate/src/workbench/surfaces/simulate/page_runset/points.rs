//! The point table: every point the axes and corners make, each with the box
//! that runs it, under a band that counts the points that run and filters
//! them.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::Ui;
use rspice_results::number_format::grouped_count;
use rspice_simulation_contract::run_set::{self, RunSetAction};

use crate::ui::widgets::table::{RowKey, TableState};
use crate::ui::widgets::{MenuRowReason, PageBar, PageBarFilter};
use crate::workbench::design_system::{WorkbenchIcon, empty_state};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

use super::super::run_points::{PointTableView, point_table};
use super::{
    RunSetFrame, commit_edit, family_query, family_target, leaves_an_analysis_nowhere_against,
    open_point_in_family, run_set_targets,
};

const TABLE_ID: &str = "workbench.simulate.run_set.points";

/// What the point table keeps between frames.
#[derive(Debug, Clone, Default)]
pub(super) struct PointsTable {
    pub(super) table: TableState,
    /// What is typed in the band's filter.
    pub(super) filter: String,
    /// The rows the filter shows, by their place among every point, with the
    /// filter and the expansion they were picked from.
    shown: Option<(String, u64, Arc<Vec<usize>>)>,
    /// The point whose menu is up, by its key, and where.
    menu: Option<(String, egui::Pos2)>,
    /// The menu's Copy, answered by the table the next frame.
    copy: bool,
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, frame: &RunSetFrame) {
    band(ui, cx, frame);
    let Some(table) = frame.points() else {
        no_points(ui, cx, frame);
        return;
    };
    let generation = frame.expansion.generation;
    let page = &mut cx.state.run_set.points;
    let shown = match &page.shown {
        Some((query, made, shown)) if *query == page.filter && *made == generation => {
            Arc::clone(shown)
        }
        _ => {
            let shown = Arc::new(table.matching(&page.filter));
            page.shown = Some((page.filter.clone(), generation, Arc::clone(&shown)));
            shown
        }
    };
    // Moves with the points, their boxes and the filter, so a sorted table
    // reads its rows again whenever one of them changes.
    let revision = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (generation, &page.filter).hash(&mut hasher);
        hasher.finish()
    };
    // A box whose clearing would leave an analysis running nowhere is
    // greyed with why.
    let last = super::super::participation::last_scoped_points(cx.model);
    let targets = (!last.is_empty()).then(|| run_set_targets(cx.model));
    let refusals = last
        .into_iter()
        .filter_map(|key| {
            let why = leaves_an_analysis_nowhere_against(
                cx.model,
                targets.as_ref()?,
                [RunSetAction::ExcludePoint { key: key.clone() }],
            )?;
            Some((key, why))
        })
        .collect::<std::collections::HashMap<_, _>>();
    let excluded = &cx.model.sim_setup.run_set.composition.excluded_points;
    let response = point_table(
        ui,
        TABLE_ID,
        table,
        &shown,
        &|key| !excluded.contains(key),
        PointTableView {
            state: &mut page.table,
            max_height: ui.available_height(),
            sortable: true,
            revision: Some(revision),
            copy: std::mem::take(&mut page.copy),
            refusals: Some(&refusals),
        },
    );
    if let Some((row, at)) = response.menu
        && let Some(point) = table.rows.get(row)
    {
        page.menu = Some((point.key.clone(), at));
        // Kept open by egui, so Escape and a press outside close it and no
        // shortcut takes a key while it is open.
        egui::Popup::open_id(ui.ctx(), menu_id());
        ui.ctx().request_repaint();
    }
    if let Some((keys, on)) = response.ticked {
        switch_points(cx, &keys, on);
    }
    menu(ui, cx, frame, &shown);
}

/// Where the table would stand when the run set makes no points: why not,
/// from the run set's own refusal. Paired rows that do not match name the
/// rows the axes table above brackets, whose refusal stands in the
/// shorter row; any other refusal about no one row reads as the run set
/// states it.
fn no_points(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>, frame: &RunSetFrame) {
    let errors = &frame.validation.errors;
    if errors
        .iter()
        .any(|error| error.id == super::axes::UNEQUAL_PAIRS)
    {
        let names = super::axes::paired_names(&cx.model.sim_setup.run_set);
        empty_state(
            ui,
            WorkbenchIcon::Grid,
            "No points until the paired rows match",
            &format!(
                "{names} step together, one value of each at every point, so no point can \
                 be made until they have the same number of values."
            ),
        );
        return;
    }
    let refusal = errors
        .iter()
        .find(|error| error.dimension_id.is_none() && error.corner_id.is_none());
    if let Some(refusal) = refusal {
        empty_state(ui, WorkbenchIcon::Grid, "No points", &refusal.message);
    }
}

/// The band over the table: "Points", how many of them run and the filter
/// beside them.
fn band(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, frame: &RunSetFrame) {
    let count = frame
        .points()
        .map(|table| format!("{} of {} on", frame.points_on(), table.rows.len()));
    let mut query = cx.state.run_set.points.filter.clone();
    let mut bar = PageBar::new().title("Points");
    if let Some(count) = count {
        bar = bar.count(count);
    }
    let filter = PageBarFilter::new(TABLE_ID, "Filter points").hint("Filter points\u{2026}");
    bar.filter(filter, &mut query).show(ui, |_| {});
    if query != cx.state.run_set.points.filter {
        cx.state.run_set.points.filter = query;
    }
}

/// Tick (`on`) or clear the points `keys` together, as one step of Undo. The
/// box always takes effect.
pub(super) fn switch_points(cx: &mut Cx<'_, SimulateFeature>, keys: &[String], on: bool) {
    let excluded = &cx.model.sim_setup.run_set.composition.excluded_points;
    let changed = keys
        .iter()
        .filter(|key| excluded.contains(key.as_str()) == on)
        .cloned()
        .collect::<Vec<_>>();
    if changed.is_empty() {
        return;
    }
    let _ = commit_edit(cx, |edit| {
        let label = run_set::point_key_label(edit.state(), &changed[0]);
        for key in &changed {
            edit.apply(if on {
                RunSetAction::IncludePoint { key: key.clone() }
            } else {
                RunSetAction::ExcludePoint { key: key.clone() }
            })?;
        }
        let state = if on { "on" } else { "off" };
        Ok(match changed.len() {
            1 => format!("Point {label} switched {state}"),
            count => format!("{} points switched {state}", grouped_count(count)),
        })
    });
}

/// The id egui keeps the point menu's open state under.
fn menu_id() -> egui::Id {
    egui::Id::new((TABLE_ID, "menu"))
}

/// The point menu, while it is up: Open in Results and Copy.
fn menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, frame: &RunSetFrame, shown: &[usize]) {
    let Some((key, at)) = cx.state.run_set.points.menu.clone() else {
        return;
    };
    let Some(table) = frame.points() else {
        cx.state.run_set.points.menu = None;
        return;
    };
    let Some(row) = table.rows.iter().position(|point| point.key == key) else {
        cx.state.run_set.points.menu = None;
        return;
    };
    let menu_id = menu_id();
    // Whether the point has a member to open, judged once as the menu opens.
    let judged = menu_id.with("open-in-results").with(&key);
    let family = ui
        .data(|data| data.get_temp::<Result<usize, String>>(judged))
        .unwrap_or_else(|| {
            let family = family_target(cx.model)
                .map_err(str::to_owned)
                .and_then(|analysis| {
                    let coordinates = point_coordinates(cx.model, &key);
                    family_query(cx.model, analysis, &coordinates).map(|_| analysis)
                });
            ui.data_mut(|data| data.insert_temp(judged, family.clone()));
            family
        });
    let (mut results, mut copy) = (false, false);
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(at),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    .open_memory(None::<egui::SetOpenCommand>)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        let opens = ui.add_enabled(family.is_ok(), egui::Button::new("Open in Results"));
        let opens = match &family {
            Err(why) => opens.menu_row_reason(why.as_str()),
            Ok(_) => opens,
        };
        results = opens.clicked();
        ui.separator();
        copy = ui
            .add(egui::Button::new("Copy").shortcut_text("Ctrl+C"))
            .clicked();
    });
    if !egui::Popup::is_id_open(ui.ctx(), menu_id) || results || copy {
        egui::Popup::close_id(ui.ctx(), menu_id);
        cx.state.run_set.points.menu = None;
        ui.data_mut(|data| data.remove::<Result<usize, String>>(judged));
    }
    if copy {
        // The selected rows when the point is one of them, else the point
        // alone, selected; the table copies them the next frame.
        let page = &mut cx.state.run_set.points;
        if let Some(place) = shown.iter().position(|shown| *shown == row)
            && !page.table.is_selected(place)
        {
            page.table.select(place, Some(RowKey::Text(key.clone())));
        }
        page.copy = true;
    }
    if results && let Ok(analysis) = family {
        let coordinates = point_coordinates(cx.model, &key);
        open_point_in_family(cx, analysis, &coordinates);
    }
}

/// The point `key`'s coordinates, as the family view's filter names them:
/// each axis's id, its name and the value's words.
fn point_coordinates(
    model: &crate::workbench::app_state::Model,
    key: &str,
) -> Vec<(String, String, String)> {
    run_set::compose(&model.sim_setup.run_set)
        .and_then(|points| {
            points
                .into_iter()
                .find(|point| point.point_key() == key)
                .map(|point| {
                    point
                        .coordinates
                        .iter()
                        .map(|(dimension, value)| {
                            (
                                dimension.id.clone(),
                                dimension.name.clone(),
                                value.lexical.clone(),
                            )
                        })
                        .collect::<Vec<_>>()
                })
        })
        .unwrap_or_default()
}
