//! The run list's foot bar: what the project's runs take on disk and in
//! memory, under the rows they are. What the project keeps of its runs is
//! set in Simulate's Save panel.

use egui::Ui;
use rspice_app_state::time_compat::Instant;
use rspice_simulation_contract::run_set::format_bytes;

use crate::ui::tokens::Tokens;
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{Fact, fact_label_width, fact_rows_on};

/// How long a stated figure stands before it is counted again: counting
/// reads every stored series of every run and asks the disk for each
/// segment's size, which is not a cost to pay every frame.
const RECOUNT_AFTER_SECONDS: f32 = 1.0;

/// How far the bar's rows stand below its rule and above the dock's foot.
const BAR_MARGIN_Y: i8 = 4;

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

/// The bar at the foot of the run list, under its rows: the store's two
/// figures on one label column, counted again once a second. A row elides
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
            let label_width = fact_label_width(ui, stated.iter().map(|fact| fact.label));
            let facts = stated
                .iter()
                .map(|fact| Fact::new(fact.label, &fact.value).whole(&fact.whole))
                .collect::<Vec<_>>();
            let _ = fact_rows_on(ui, &facts, label_width);
        });
}
