//! The run list's foot bar: what the project's runs take on disk and in
//! memory, stated under the rows they are.

use egui::Ui;
use rspice_app_state::time_compat::Instant;
use rspice_simulation_contract::run_set::format_bytes;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::Model;

use rspice_app_workbench::workbench::docks::navigator::PANEL_SEARCH_MARGIN_X;

/// How long a stated figure stands before it is counted again: counting
/// reads every stored series of every run and asks the disk for each
/// segment's size, which is not a cost to pay every frame.
const RECOUNT_AFTER_SECONDS: f32 = 1.0;

/// What the project's results take: on the desktop, the store on disk and
/// what is loaded in memory; in the browser, what the page holds in memory
/// and whether the browser's own storage keeps it past a reload.
pub(super) fn storage_statement(model: &Model) -> String {
    let storage = crate::state::run_reader::results_storage(
        model.simulation.retained.runs.iter(),
        crate::state::run_reader::run_reader(),
    );
    #[cfg(not(target_arch = "wasm32"))]
    {
        format!(
            "{} on disk \u{b7} {} of {} loaded in memory",
            format_bytes(storage.disk_bytes),
            format_bytes(storage.loaded_bytes),
            format_bytes(storage.budget)
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        use crate::state::run_store::browser::{
            Standing, kept_bytes, page_bytes, settled, standing,
        };
        let kept = match standing() {
            Standing::Held if settled() => format!(
                "{} kept in this browser's storage",
                format_bytes(kept_bytes())
            ),
            Standing::Held => "writing results to this browser's storage".to_owned(),
            Standing::Opening => "opening this project's results store".to_owned(),
            Standing::HeldElsewhere => "another tab holds this project's results store, \
                 so results do not survive a reload"
                .to_owned(),
            Standing::Unavailable(reason) => format!(
                "this browser keeps no results store ({reason}), so results do not survive a reload"
            ),
            Standing::Unasked => {
                "results do not survive a reload until a project is open".to_owned()
            }
        };
        format!(
            "{} of {} in this page's memory \u{b7} {kept}",
            format_bytes(storage.loaded_bytes + page_bytes()),
            format_bytes(storage.budget)
        )
    }
}

/// The bar at the foot of the run list, under its rows: the storage
/// statement, counted again once a second.
pub(super) fn show(ui: &mut Ui, model: &Model) {
    let t = Tokens::get(ui.ctx());
    let id = egui::Id::new("workbench.results.run-list.storage");
    let held = ui
        .ctx()
        .data(|data| data.get_temp::<(Instant, String)>(id))
        .filter(|(at, _)| at.elapsed().as_secs_f32() < RECOUNT_AFTER_SECONDS);
    let statement = match held {
        Some((_, statement)) => statement,
        None => {
            let statement = storage_statement(model);
            ui.ctx()
                .data_mut(|data| data.insert_temp(id, (Instant::now(), statement.clone())));
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f32(RECOUNT_AFTER_SECONDS));
            statement
        }
    };
    egui::Panel::bottom("workbench.results.run-list.bar")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(t.color.bg_panel)
                .inner_margin(egui::Margin::symmetric(PANEL_SEARCH_MARGIN_X as i8, 6)),
        )
        .show(ui, |ui| {
            // The bar opens on a rule, as the header closes on one.
            let rect = ui
                .max_rect()
                .expand2(egui::vec2(PANEL_SEARCH_MARGIN_X, 6.0));
            ui.painter().hline(
                rect.x_range(),
                rect.top() + 0.5,
                egui::Stroke::new(1.0, t.color.border),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(statement)
                        .font(theme::sans(tokens::FS_MICRO, FontWeight::Regular))
                        .color(t.color.text_dim),
                )
                .wrap(),
            );
        });
}
