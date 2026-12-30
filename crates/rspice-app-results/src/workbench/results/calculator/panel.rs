//! The calculator's signal list and history keys, which the composer's
//! dock page draws and reads.
//!
//! The state this draws lives at
//! `workbench::app_state::session::calculator`, because `AppState` owns it
//! across frames. This module is a second inherent impl on that type:
//! rendering stays with the renderer, session data stays with the session.

use egui::Ui;
use rspice_results::calculator::signal_name::signal_formula;
use rspice_ui_kit::arranged::Noted as _;

use crate::state::SimulationState;
use crate::ui::theme::{self, FontWeight, mix};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::session::calculator::CalculatorPanel;

/// A row's inset from each pane edge.
const ROW_INSET: f32 = 10.0;

/// A row's height.
const ROW: f32 = 26.0;

impl CalculatorPanel {
    // -----------------------------------------------------------------
    // panes
    // -----------------------------------------------------------------

    /// The signals of the analysis shown, which are the ones an expression
    /// reads. With more than one analysis in the run, a choice over them
    /// names it and shows another. Returns the signal pressed and the
    /// analysis picked.
    pub(super) fn signals_pane(
        &mut self,
        ui: &mut Ui,
        simulation: &SimulationState,
    ) -> (Option<String>, Option<usize>) {
        let t = Tokens::get(ui.ctx());
        let (mut insert, mut picked) = (None, None);
        let run = simulation.active_run();
        let analysis = simulation.active_analysis();
        let width = ui.available_width() - 2.0 * ROW_INSET;
        let offered = self.offered_analyses(simulation);
        if let Some(run) = run
            && offered.len() > 1
        {
            let labels: Vec<String> = offered
                .iter()
                .map(|&index| run.analyses[index].label.clone())
                .collect();
            let shown = analysis.map_or("", |analysis| analysis.label.as_str());
            ui.horizontal(|ui| {
                ui.add_space(ROW_INSET);
                picked = rspice_ui_kit::widgets::select(
                    ui,
                    "rspice.calculator.analysis",
                    "Analysis",
                    shown,
                    &labels,
                    width,
                )
                .map(|picked| offered[picked]);
            });
            ui.add_space(6.0);
        }

        // The filter stands as the catalogue's search does beside it: the
        // same field, at the same height and inset.
        ui.horizontal(|ui| {
            ui.add_space(ROW_INSET);
            rspice_ui_kit::widgets::search_field(
                ui,
                egui::Id::new("rspice.calculator.signal-filter"),
                "Filter signals",
                "Filter signals",
                width,
                &mut self.signal_filter,
            );
        });
        ui.add_space(6.0);

        let columns = self.listed_columns(simulation);
        let Some(analysis) = analysis.filter(|_| !columns.is_empty()) else {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.label(
                    egui::RichText::new(if self.signal_filter.is_empty() {
                        "Run a simulation to list its signals"
                    } else {
                        "No signal matches the filter"
                    })
                    .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_faint),
                );
            });
            return (insert, picked);
        };
        // The results workspace owns the name→unit mapping. A local guess
        // here labelled every unrecognised signal — noise densities, decibel
        // magnitudes, S-parameters, powers — as volts.
        let analysis_unit = crate::workbench::documents::result_document::analysis_default_unit(
            analysis.analysis_type,
        );
        egui::ScrollArea::vertical()
            .id_salt("rspice.calc.signals")
            .max_height(ui.available_height())
            .auto_shrink([false, false])
            .show_rows(ui, ROW, columns.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for &column in &columns[range] {
                    let Some(waveform) = analysis.waveforms.get(column) else {
                        continue;
                    };
                    let unit = crate::workbench::documents::result_document::browser_signal_unit(
                        &waveform.name,
                        waveform.unit.as_deref(),
                        analysis_unit,
                    );
                    let color = crate::workbench::documents::result_document::waveform_color(
                        waveform, column, &t,
                    );
                    if signal_row(ui, &waveform.name, unit, color).clicked() {
                        insert = Some(signal_formula(&waveform.name));
                    }
                }
            })
            .noted(ui.ctx());
        (insert, picked)
    }

    // -----------------------------------------------------------------
    // editing helpers
    // -----------------------------------------------------------------

    /// ↑/↓ recall while the editor has focus.
    pub(super) fn handle_history_keys(&mut self, ui: &Ui, response: &egui::Response) {
        if !response.has_focus() || self.history.is_empty() {
            return;
        }
        let (up, down) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
            )
        });
        if up {
            let next = match self.history_at {
                None => {
                    self.stash = self.expression.clone();
                    0
                }
                Some(at) => (at + 1).min(self.history.len() - 1),
            };
            self.history_at = Some(next);
            self.expression = self.history[next].clone();
        } else if down {
            match self.history_at {
                Some(0) | None => {
                    if self.history_at.take().is_some() {
                        self.expression = std::mem::take(&mut self.stash);
                    }
                }
                Some(at) => {
                    self.history_at = Some(at - 1);
                    self.expression = self.history[at - 1].clone();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// rows (the spec's .it vocabulary; pane chrome lives in ui/widgets/pane.rs)
// ---------------------------------------------------------------------------

fn signal_row(ui: &mut Ui, name: &str, unit: &str, color: egui::Color32) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            format!("Insert signal {name}, unit {unit}"),
        )
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hover =
        ui.ctx()
            .animate_bool_with_time(response.id, response.hovered(), ui.style().animation_time);
    let painter = ui.painter();
    if hover > 0.0 {
        painter.rect_filled(
            rect,
            0.0,
            mix(egui::Color32::TRANSPARENT, c.bg_hover, hover),
        );
    }
    painter.rect_filled(
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 14.0, rect.center().y),
            egui::vec2(7.0, 7.0),
        ),
        2.0,
        color,
    );
    painter.text(
        egui::pos2(rect.left() + 26.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        theme::mono(tokens::FS_1, FontWeight::Regular),
        mix(c.text_dim, c.text, hover),
    );
    painter.text(
        egui::pos2(rect.right() - 10.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        unit,
        theme::mono(tokens::FS_0, FontWeight::Regular),
        c.text_faint,
    );
    theme::paint_focus_ring(ui, &response, rect);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
