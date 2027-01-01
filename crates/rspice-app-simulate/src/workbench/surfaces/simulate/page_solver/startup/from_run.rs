//! From run…: a startup grid filled with the node voltages of an operating
//! point a kept run of this test solved, as ordinary rows.
//!
//! The picker lists the test's kept runs, newest first. A run that solved one
//! operating point fills the grid when it is chosen; one that solved several
//! (a sweep, the points of a run set) opens on its points. A run that kept no
//! operating point, a transient on its own, is greyed with that reason.

use std::collections::HashSet;
use std::sync::Arc;

use egui::Ui;
use rspice_simulation::netlist_preparation::startup_nets::StartupNets;
use rspice_simulation_contract::options::NodeVoltage;
use rspice_ui_kit::widgets::{menu_button, menu_scroll_area};

use crate::product::{RunId, SimulationPlanId};
use crate::state::RunHistoryRevision;
use crate::ui::tokens::Tokens;
use crate::workbench::app_state::Model;

/// One operating point a run solved.
#[derive(Debug)]
struct Point {
    /// Its place among the run's analyses, where its node voltages are read
    /// when it is chosen.
    analysis: usize,
    /// What the picker calls it: its number, and what sets it apart from the
    /// run's other points where something does.
    words: String,
}

/// One kept run, and the operating points it can fill a grid from or why it
/// has none.
#[derive(Debug)]
pub(super) struct Source {
    id: RunId,
    run: String,
    points: Result<Vec<Point>, String>,
}

impl Source {
    /// The choice of its point `at`, or `None` where it has no such point.
    pub(super) fn choice(&self, at: usize) -> Option<Choice> {
        let points = self.points.as_ref().ok()?;
        Some(Choice {
            run: self.id,
            name: self.run.clone(),
            analysis: points.get(at)?.analysis,
            number: (points.len() > 1).then_some(at + 1),
        })
    }
}

/// The runs a list was read from: the kept ones as they stood, and the test
/// they are of.
type ListedFrom = (RunHistoryRevision, Option<SimulationPlanId>);

/// The picker while it is open: where it hangs, and the runs it lists, read
/// when it opens and again when the kept runs change.
#[derive(Debug, Clone)]
pub(super) struct Picker {
    pub(super) anchor: egui::Pos2,
    listed: Option<(ListedFrom, Arc<Vec<Source>>)>,
}

/// A point chosen in the picker.
pub(super) struct Choice {
    run: RunId,
    name: String,
    analysis: usize,
    /// Its number, in a run of several.
    number: Option<usize>,
}

/// What a choice in the picker fills a grid with, and the caption that says
/// where the rows came from.
pub(super) struct Fill {
    pub(super) caption: String,
    pub(super) rows: Vec<NodeVoltage>,
}

fn open_test(model: &Model) -> Option<SimulationPlanId> {
    let plan = model.sim_setup.stable_analysis_plan().ok()?;
    Some(plan.id())
}

/// The test's kept runs, newest first.
fn kept_runs(model: &Model) -> Vec<&crate::state::SimulationRun> {
    let plan = open_test(model);
    let mut runs = model
        .simulation
        .retained
        .runs
        .iter()
        .filter(|run| run.evidence_domain(plan).answers_a_plan_limit())
        .collect::<Vec<_>>();
    runs.sort_by_key(|run| std::cmp::Reverse(run.id));
    runs
}

/// The test's kept runs, newest first, each with the operating points it
/// kept, by name.
fn sources(model: &Model) -> Vec<Source> {
    kept_runs(model)
        .into_iter()
        .map(|run| {
            let solved = run
                .analyses
                .iter()
                .enumerate()
                .filter(|(_, analysis)| {
                    analysis.dc_op.as_ref().is_some_and(|op| {
                        op.node_voltages.iter().any(|node| node.value.is_finite())
                    })
                })
                .collect::<Vec<_>>();
            // Each point named by what differs between them, as a family's
            // legend names its members: `ff, temp=125 °C`.
            let axes = rspice_results::sweep_table::point_axes(
                &solved
                    .iter()
                    .map(|(_, analysis)| &analysis.data)
                    .collect::<Vec<_>>(),
            );
            let names = rspice_results::sweep_table::point_names(&axes, solved.len());
            let points = solved
                .into_iter()
                .zip(names)
                .enumerate()
                .map(|(at, ((analysis, _), label))| Point {
                    analysis,
                    words: if label.is_empty() {
                        format!("Point {}", at + 1)
                    } else {
                        format!("Point {}: {label}", at + 1)
                    },
                })
                .collect::<Vec<_>>();
            let name = run.name().to_owned();
            Source {
                id: run.run_id,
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

impl Choice {
    /// What filling from this point sets: each node voltage whose net of
    /// `nets` a row can name, under the design's spelling, and its caption,
    /// "From Run 3, point 2: 412 nodes", or "From Run 3: 2 nodes" for a run of
    /// one point. A device's internal node and ground are not rows. None once
    /// the run is gone.
    pub(super) fn fill(&self, model: &Model, nets: &StartupNets<'_>) -> Option<Fill> {
        let run = kept_runs(model)
            .into_iter()
            .find(|run| run.run_id == self.run)?;
        let point = run.analyses.get(self.analysis)?.dc_op.as_ref()?;
        let mut held = HashSet::new();
        let rows = point
            .node_voltages
            .iter()
            .filter(|node| node.value.is_finite())
            .filter_map(|node| {
                let net = nets.address(node_of(&node.name)).ok()?;
                held.insert(net.to_ascii_lowercase()).then(|| NodeVoltage {
                    net,
                    value: solved(node.value),
                })
            })
            .collect::<Vec<_>>();
        let count = match rows.len() {
            1 => "1 node".to_owned(),
            n => format!("{n} nodes"),
        };
        let caption = match self.number {
            Some(number) => format!("From {}, point {number}: {count}", self.name),
            None => format!("From {}: {count}", self.name),
        };
        Some(Fill { caption, rows })
    }
}

/// Why the picker has nothing to offer: no kept run of this test.
pub(super) fn unavailable(model: &Model) -> Option<&'static str> {
    kept_runs(model)
        .is_empty()
        .then_some("Run the test first: it has no kept run to fill the rows from")
}

impl Picker {
    pub(super) const fn at(anchor: egui::Pos2) -> Self {
        Self {
            anchor,
            listed: None,
        }
    }

    /// The runs to list, read again when the kept ones change.
    pub(super) fn sources(&mut self, model: &Model) -> Arc<Vec<Source>> {
        let from = (model.simulation.retained.runs.revision(), open_test(model));
        if let Some((held, sources)) = &self.listed
            && *held == from
        {
            return Arc::clone(sources);
        }
        let read = Arc::new(sources(model));
        self.listed = Some((from, Arc::clone(&read)));
        read
    }

    /// The picker under the From run… button, while `open`: each kept run
    /// newest first, a run of several points opening on them. Returns the
    /// point chosen.
    pub(super) fn show(
        &mut self,
        ui: &Ui,
        id: egui::Id,
        open: &mut bool,
        model: &Model,
    ) -> Option<Choice> {
        let sources = self.sources(model);
        let mut chosen = None;
        crate::ui::widgets::menu_popup_at(
            id,
            ui.ctx().clone(),
            egui::PopupAnchor::Position(self.anchor),
            egui::LayerId::new(egui::Order::Foreground, id),
        )
        // A menu, not a stack of buttons: full-width rows in the menu style.
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .open_bool(open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            scrolled(
                ui,
                &sources,
                |source| source.points.as_ref().err().unwrap_or(&source.run),
                |ui, source| chosen = chosen.take().or(source_row(ui, source)),
            );
        });
        if chosen.is_some() {
            *open = false;
        }
        chosen
    }
}

/// One kept run's row in the picker, and the point of it that is chosen.
fn source_row(ui: &mut Ui, source: &Source) -> Option<Choice> {
    let points = match &source.points {
        Err(reason) => {
            // Greyed, its reason on its face: nothing to hover for.
            ui.add_enabled(false, egui::Button::new(reason.as_str()));
            return None;
        }
        Ok(points) => points,
    };
    let mut chosen = None;
    if points.len() == 1 {
        chosen = ui.button(&source.run).clicked().then_some(0);
    } else {
        menu_button(ui, source.run.as_str(), |ui| {
            let numbered = points.iter().enumerate().collect::<Vec<_>>();
            scrolled(
                ui,
                &numbered,
                |(_, point)| &point.words,
                |ui, (at, point)| {
                    if ui.button(&point.words).clicked() {
                        chosen = Some(*at);
                    }
                },
            );
        });
    }
    source.choice(chosen?)
}

/// A menu's `rows`, each drawn by `row`, scrolled where there are more of them
/// than a menu shows: only the ones in view are drawn, in the width the
/// longest of their `words` takes.
fn scrolled<T>(
    ui: &mut Ui,
    rows: &[T],
    words: impl Fn(&T) -> &String,
    mut row: impl FnMut(&mut Ui, &T),
) {
    let height = ui.spacing().interact_size.y;
    let step = height + ui.spacing().item_spacing.y;
    let most = Tokens::get(ui.ctx()).metrics.row_h * 16.0;
    let longest = rows
        .iter()
        .map(words)
        .max_by_key(|words| words.chars().count());
    if let Some(longest) = longest {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let width = ui
            .painter()
            .layout_no_wrap(longest.clone(), font, ui.visuals().text_color())
            .size()
            .x;
        ui.set_min_width(width + 2.0 * ui.spacing().button_padding.x);
    }
    menu_scroll_area(step * rows.len() as f32, most).show_rows(
        ui,
        height,
        rows.len(),
        |ui, shown| {
            for at in shown {
                row(ui, &rows[at]);
            }
        },
    );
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
