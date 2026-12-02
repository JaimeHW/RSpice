//! The run list's foot bar: what the project keeps of its runs, and what
//! they take on disk and in memory, under the rows they are.

use egui::Ui;
use rspice_app_state::time_compat::Instant;
use rspice_app_state::workbench::preferences::{mib_text, parse_mib};
use rspice_simulation_contract::output_policy::RunRetention;
use rspice_simulation_contract::run_set::format_bytes;

use crate::ui::tokens::Tokens;
use crate::ui::widgets::{SWITCH_WIDTH, paint_switch};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{Fact, fact_label_width, fact_row_control_on, fact_rows_on};

/// How long a stated figure stands before it is counted again: counting
/// reads every stored series of every run and asks the disk for each
/// segment's size, which is not a cost to pay every frame.
const RECOUNT_AFTER_SECONDS: f32 = 1.0;

/// How far the bar's rows stand below its rule and above the dock's foot.
const BAR_MARGIN_Y: i8 = 4;

const RUNS_KEPT: &str = "Runs kept";
const DISK_PER_RUN: &str = "Disk per run";

/// One figure the bar states: its row's label, the value the row shows,
/// and the whole of it, which the row's hover and a screen reader say.
#[derive(Debug, Clone)]
pub(super) struct Stated {
    pub(super) label: &'static str,
    pub(super) value: String,
    pub(super) whole: String,
}

/// What the project's results take: on the desktop, the store on disk and
/// what is loaded in memory; in the browser, what the page holds in memory
/// and whether the browser's own storage keeps it past a reload.
pub(super) fn storage_facts(model: &Model) -> [Stated; 2] {
    let storage = crate::state::run_reader::results_storage(
        model.simulation.retained.runs.iter(),
        crate::state::run_reader::run_reader(),
    );
    #[cfg(not(target_arch = "wasm32"))]
    {
        let disk = format_bytes(storage.disk_bytes);
        let memory = format!(
            "{} of {}",
            format_bytes(storage.loaded_bytes),
            format_bytes(storage.budget)
        );
        [
            Stated {
                label: "On disk",
                whole: format!("{disk} on disk"),
                value: disk,
            },
            Stated {
                label: "In memory",
                whole: format!("{memory} loaded in memory"),
                value: memory,
            },
        ]
    }
    #[cfg(target_arch = "wasm32")]
    {
        use crate::state::run_store::browser::{
            Standing, kept_bytes, page_bytes, settled, standing,
        };
        let (value, whole) = match standing() {
            Standing::Held if settled() => {
                let kept = format_bytes(kept_bytes());
                (
                    format!("{kept} kept"),
                    format!("{kept} kept in this browser's storage"),
                )
            }
            Standing::Held => (
                "Writing results".to_owned(),
                "writing results to this browser's storage".to_owned(),
            ),
            Standing::Opening => (
                "Opening".to_owned(),
                "opening this project's results store".to_owned(),
            ),
            Standing::HeldElsewhere => (
                "Held by another tab".to_owned(),
                "another tab holds this project's results store, so results do not survive \
                 a reload"
                    .to_owned(),
            ),
            Standing::Unavailable(reason) => (
                "Unavailable".to_owned(),
                format!(
                    "this browser keeps no results store ({reason}), so results do not survive \
                     a reload"
                ),
            ),
            Standing::Unasked => (
                "No project open".to_owned(),
                "results do not survive a reload until a project is open".to_owned(),
            ),
        };
        let memory = format!(
            "{} of {}",
            format_bytes(storage.loaded_bytes + page_bytes()),
            format_bytes(storage.budget)
        );
        [
            Stated {
                label: "In memory",
                whole: format!("{memory} in this page's memory"),
                value: memory,
            },
            Stated {
                label: "Browser storage",
                value,
                whole,
            },
        ]
    }
}

const MIB: u64 = 1024 * 1024;

/// The two figures' fields, one width, as Preferences' numeric fields are.
const FIGURE_W: f32 = 88.0;

/// The project's retention, as the bar's first two rows: the runs it keeps,
/// and whether a run's disk is capped and at what. They read what
/// Preferences set until they are changed here; from then on the figures are
/// the project's, saved with its results.
fn retention_rows(ui: &mut Ui, model: &mut Model, label_width: f32) {
    let retention = model.run_retention();
    let mut runs = retention.runs_kept;
    let capped = retention.disk_per_run_bytes.is_some();
    let cap = model
        .simulation
        .retained
        .disk_per_run_bytes
        .unwrap_or_else(|| model.preferences.disk_per_run_bytes());
    let mut mib = (cap / MIB).max(1);
    let changed = fact_row_control_on(ui, RUNS_KEPT, label_width, |ui| {
        let response = ui.add_sized(
            [FIGURE_W, ui.spacing().interact_size.y],
            egui::DragValue::new(&mut runs)
                .range(1..=RunRetention::MOST_RUNS_KEPT)
                .speed(0.25),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, RUNS_KEPT)
        });
        response.changed()
    });
    if changed {
        model.simulation.retained.retained_dataset_limit = Some(runs);
    }
    let (switched, sized) = fact_row_control_on(ui, DISK_PER_RUN, label_width, |ui| {
        ui.horizontal(|ui| {
            // Off, a run takes what its drive has above the reserve; on, it
            // stops at the size beside the switch.
            let (rect, switch) = ui.allocate_exact_size(
                egui::vec2(SWITCH_WIDTH, ui.spacing().interact_size.y),
                egui::Sense::click(),
            );
            paint_switch(ui, rect.center(), capped, switch.hovered(), ui.clip_rect());
            crate::ui::theme::paint_focus_ring(ui, &switch, rect);
            switch.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::Checkbox,
                    true,
                    capped,
                    "Cap the disk per run",
                )
            });
            let size = ui
                .add_enabled_ui(capped, |ui| {
                    let response = ui.add_sized(
                        [FIGURE_W, ui.spacing().interact_size.y],
                        egui::DragValue::new(&mut mib)
                            .range(1..=u64::MAX / MIB)
                            .speed(16.0)
                            .custom_formatter(|mib, _| mib_text(mib))
                            .custom_parser(parse_mib),
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, DISK_PER_RUN)
                    });
                    response.changed()
                })
                .inner;
            (switch.clicked(), size)
        })
        .inner
    });
    if switched {
        model.simulation.retained.disk_cap = Some(!capped);
    }
    if sized {
        model.simulation.retained.disk_per_run_bytes = Some(mib * MIB);
    }
}

/// The bar at the foot of the run list, under its rows: one list of facts
/// on one label column, the two figures the project keeps its runs by over
/// the two the store states, counted again once a second. A row elides
/// rather than wraps, so no width leaves a word on a line of its own.
pub(super) fn show(ui: &mut Ui, model: &mut Model) {
    let t = Tokens::get(ui.ctx());
    let id = egui::Id::new("workbench.results.run-list.storage");
    let held = ui
        .ctx()
        .data(|data| data.get_temp::<(Instant, [Stated; 2])>(id))
        .filter(|(at, _)| at.elapsed().as_secs_f32() < RECOUNT_AFTER_SECONDS);
    let stated = match held {
        Some((_, stated)) => stated,
        None => {
            let stated = storage_facts(model);
            ui.ctx()
                .data_mut(|data| data.insert_temp(id, (Instant::now(), stated.clone())));
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f32(RECOUNT_AFTER_SECONDS));
            stated
        }
    };
    egui::Panel::bottom("workbench.results.run-list.bar")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(t.color.bg_panel)
                .inner_margin(egui::Margin::symmetric(0, BAR_MARGIN_Y)),
        )
        .show(ui, |ui| {
            // The bar opens on a rule, as the header closes on one.
            let rect = ui.max_rect();
            ui.painter().hline(
                rect.x_range(),
                rect.top() - f32::from(BAR_MARGIN_Y) + 0.5,
                egui::Stroke::new(1.0, t.color.border),
            );
            let label_width = fact_label_width(
                ui,
                [RUNS_KEPT, DISK_PER_RUN]
                    .into_iter()
                    .chain(stated.iter().map(|fact| fact.label)),
            );
            retention_rows(ui, model, label_width);
            let facts = stated
                .iter()
                .map(|fact| Fact::new(fact.label, &fact.value).whole(&fact.whole))
                .collect::<Vec<_>>();
            let _ = fact_rows_on(ui, &facts, label_width);
        });
}
