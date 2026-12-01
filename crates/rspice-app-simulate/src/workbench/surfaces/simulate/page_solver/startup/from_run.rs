//! From run…: a startup grid filled with the node voltages of an operating
//! point a kept run of this test solved, as ordinary rows.
//!
//! The picker lists the test's kept runs, newest first. A run that solved one
//! operating point fills the grid when it is chosen; one that solved several
//! (a sweep, the points of a run set) opens on its points. A run that kept no
//! operating point, a transient on its own, is greyed with that reason.

use egui::Ui;
use rspice_simulation_contract::options::NodeVoltage;

use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_names::DesignNames;

use super::{Nets, row_net};

/// One operating point a run solved: its node voltages by name, and what
/// sets it apart from the run's other points (blank when nothing does).
pub(super) struct Point {
    label: String,
    volts: Vec<(String, f64)>,
}

/// One kept run, and the operating points it can fill a grid from or why it
/// has none.
pub(super) struct Source {
    run: String,
    points: Result<Vec<Point>, String>,
}

/// What a choice in the picker fills a grid with, and the caption that says
/// where the rows came from.
pub(super) struct Fill {
    pub(super) caption: String,
    pub(super) rows: Vec<NodeVoltage>,
}

/// The test's kept runs, newest first.
fn kept_runs(model: &Model) -> Vec<&crate::state::SimulationRun> {
    let plan = model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id());
    let mut runs = model
        .simulation
        .retained
        .runs
        .iter()
        .filter(|run| run.evidence_domain(plan).answers_a_plan_limit())
        .collect::<Vec<_>>();
    runs.sort_by(|left, right| right.id.cmp(&left.id));
    runs
}

/// The test's kept runs, newest first, each with the operating points it
/// kept.
pub(super) fn sources(model: &Model) -> Vec<Source> {
    kept_runs(model)
        .into_iter()
        .map(|run| {
            let solved = run
                .analyses
                .iter()
                .filter_map(|analysis| {
                    let op = analysis.dc_op.as_ref()?;
                    let volts = op
                        .node_voltages
                        .iter()
                        .filter(|value| value.value.is_finite())
                        .map(|value| (node_of(&value.name).to_owned(), value.value))
                        .collect::<Vec<_>>();
                    (!volts.is_empty()).then_some((analysis, volts))
                })
                .collect::<Vec<_>>();
            // Each point named by what differs between them, as a family's
            // legend names its members: `ff, temp=125 °C`.
            let axes = rspice_results::sweep_table::point_axes(
                &solved
                    .iter()
                    .map(|(analysis, _)| &analysis.data)
                    .collect::<Vec<_>>(),
            );
            let points = solved
                .into_iter()
                .enumerate()
                .map(|(row, (_, volts))| Point {
                    label: rspice_results::sweep_table::point_name(&axes, row),
                    volts,
                })
                .collect::<Vec<_>>();
            let name = run.name().to_owned();
            Source {
                points: if points.is_empty() {
                    Err(format!("{name} (no operating point)"))
                } else {
                    Ok(points)
                },
                run: name,
            }
        })
        .collect()
}

/// `out` from the `V(out)` a result names a node voltage by.
fn node_of(name: &str) -> &str {
    name.strip_prefix("V(")
        .or_else(|| name.strip_prefix("v("))
        .and_then(|inner| inner.strip_suffix(')'))
        .unwrap_or(name)
}

/// A value to six significant figures, as the shortest decimal that holds
/// them, trailing zeros trimmed: `1.65`, not `1.6499999999999999`. Ample for
/// where a solve starts, and short enough that a grid's Value column shows it
/// whole.
fn solved(value: f64) -> String {
    let rounded = format!("{value:.5e}").parse::<f64>().unwrap_or(value);
    let magnitude = rounded.abs();
    if rounded == 0.0 {
        "0".to_owned()
    } else if (1e-4..1e15).contains(&magnitude) {
        format!("{rounded}")
    } else {
        format!("{rounded:e}")
    }
}

/// The rows `point` fills a grid with: each node voltage whose net a row
/// can name, under the design's spelling. A device's internal node and
/// ground are not rows.
fn rows(point: &Point, nets: Nets<'_>, names: &DesignNames) -> Vec<NodeVoltage> {
    let Ok(nets) = nets else {
        return Vec::new();
    };
    let mut rows: Vec<NodeVoltage> = Vec::new();
    for (node, volts) in &point.volts {
        let Ok(net) = row_net(node, nets, names) else {
            continue;
        };
        if rows.iter().any(|row| row.net.eq_ignore_ascii_case(&net)) {
            continue;
        }
        rows.push(NodeVoltage {
            net,
            value: solved(*volts),
        });
    }
    rows
}

/// What filling from `source`'s point `index` sets, and its caption: "From
/// Run 3, point 2: 412 nodes", or "From Run 3: 2 nodes" for a run of one
/// point.
fn fill(source: &Source, index: usize, nets: Nets<'_>, names: &DesignNames) -> Option<Fill> {
    let points = source.points.as_ref().ok()?;
    let point = points.get(index)?;
    let rows = rows(point, nets, names);
    let count = match rows.len() {
        1 => "1 node".to_owned(),
        n => format!("{n} nodes"),
    };
    let caption = if points.len() > 1 {
        format!("From {}, point {}: {count}", source.run, index + 1)
    } else {
        format!("From {}: {count}", source.run)
    };
    Some(Fill { caption, rows })
}

/// Why the picker has nothing to offer: no kept run of this test.
pub(super) fn unavailable(model: &Model) -> Option<&'static str> {
    kept_runs(model)
        .is_empty()
        .then_some("Run the test first: it has no kept run to fill the rows from")
}

/// The picker under the From run… button at `anchor`, while `open`: each
/// kept run newest first, a run of several points opening on them. Returns
/// the fill chosen.
pub(super) fn picker(
    ui: &Ui,
    id: egui::Id,
    anchor: egui::Pos2,
    open: &mut bool,
    sources: &[Source],
    nets: Nets<'_>,
    names: &DesignNames,
) -> Option<Fill> {
    let mut chosen = None;
    egui::Popup::new(
        id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(anchor),
        egui::LayerId::new(egui::Order::Foreground, id),
    )
    .kind(egui::PopupKind::Menu)
    // A menu, not a stack of buttons: full-width rows in the menu style.
    .layout(egui::Layout::top_down_justified(egui::Align::Min))
    .style(egui::containers::menu::menu_style)
    .open_bool(open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        for (at, source) in sources.iter().enumerate() {
            match &source.points {
                Err(reason) => {
                    // Greyed, its reason on its face: nothing to hover for.
                    ui.add_enabled(false, egui::Button::new(reason));
                }
                Ok(points) if points.len() == 1 => {
                    if ui.button(&source.run).clicked() {
                        chosen = Some((at, 0));
                    }
                }
                Ok(points) => {
                    rspice_ui_kit::widgets::menu_button(ui, source.run.as_str(), |ui| {
                        for (index, point) in points.iter().enumerate() {
                            let label = if point.label.is_empty() {
                                format!("Point {}", index + 1)
                            } else {
                                format!("Point {}: {}", index + 1, point.label)
                            };
                            if ui.button(label).clicked() {
                                chosen = Some((at, index));
                            }
                        }
                    });
                }
            }
        }
    });
    if chosen.is_some() {
        *open = false;
    }
    chosen.and_then(|(at, index)| fill(&sources[at], index, nets, names))
}

#[cfg(test)]
mod tests {
    use super::solved;

    #[test]
    fn a_filled_value_holds_six_significant_figures_and_no_trailing_zeros() {
        assert_eq!(solved(1.649_999_999_999_999_8), "1.65");
        assert_eq!(solved(0.824_999_999_999_999_9), "0.825");
        assert_eq!(solved(5.631_744_984_742_159), "5.63174");
        assert_eq!(solved(-2.036_631_188_279_809), "-2.03663");
        assert_eq!(solved(12.0), "12");
        assert_eq!(solved(0.0), "0");
        assert_eq!(solved(-0.0), "0");
        assert_eq!(solved(1.234_567_8e-7), "1.23457e-7");
    }
}
