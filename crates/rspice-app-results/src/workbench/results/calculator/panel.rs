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
use crate::workbench::design_system::subsection_header;

/// A row's inset from each pane edge.
const ROW_INSET: f32 = 10.0;

/// One signal row of the rail.
struct SignalRow<'a> {
    name: String,
    unit: &'a str,
    color: egui::Color32,
}

impl CalculatorPanel {
    // -----------------------------------------------------------------
    // panes
    // -----------------------------------------------------------------

    pub(super) fn signals_pane(
        &mut self,
        ui: &mut Ui,
        simulation: &SimulationState,
        insert: &mut Option<(String, usize)>,
    ) {
        let t = Tokens::get(ui.ctx());
        let c = t.color;

        // The filter stands as the catalogue's search does beside it: the
        // same field, at the same height and inset.
        let width = ui.available_width();
        ui.horizontal(|ui| {
            ui.add_space(ROW_INSET);
            rspice_ui_kit::widgets::search_field(
                ui,
                egui::Id::new("rspice.calculator.signal-filter"),
                "Filter signals",
                "Filter signals",
                width - 2.0 * ROW_INSET,
                &mut self.signal_filter,
            );
        });
        ui.add_space(6.0);

        egui::ScrollArea::vertical()
            .id_salt("rspice.calc.signals")
            .max_height(ui.available_height())
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let filter = self.signal_filter.to_lowercase();
                let mut any = false;
                if let Some(run) = simulation.active_run() {
                    for analysis in &run.analyses {
                        // The results workspace owns the name→unit mapping.
                        // A local guess here labelled every unrecognised
                        // signal — noise densities, decibel magnitudes,
                        // S-parameters, powers — as volts.
                        let analysis_unit =
                            crate::workbench::documents::result_document::analysis_default_unit(
                                analysis.analysis_type,
                            );
                        let rows: Vec<SignalRow> = analysis
                            .waveforms
                            .iter()
                            .enumerate()
                            .filter(|(_, w)| {
                                filter.is_empty() || w.name.to_lowercase().contains(&filter)
                            })
                            .map(|(index, w)| SignalRow {
                                unit: crate::workbench::documents::result_document::browser_signal_unit(
                                    &w.name,
                                    w.unit.as_deref(),
                                    analysis_unit,
                                ),
                                color: crate::workbench::documents::result_document::waveform_color(
                                    w, index, &t,
                                ),
                                name: w.name.clone(),
                            })
                            .collect();
                        if rows.is_empty() {
                            continue;
                        }
                        any = true;
                        subsection_header(ui, &format!("run #{} · {}", run.id, analysis.label));
                        for row in rows {
                            if signal_row(ui, &row).clicked() {
                                *insert = Some((signal_formula(&row.name), 0));
                            }
                        }
                    }
                }
                if !any {
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(if filter.is_empty() {
                                "Run a simulation to list its signals"
                            } else {
                                "No signal matches the filter"
                            })
                            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                            .color(c.text_faint),
                        );
                    });
                }
            })
            .noted(ui.ctx());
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

fn signal_row(ui: &mut Ui, row: &SignalRow) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 26.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            format!("Insert signal {}, unit {}", row.name, row.unit),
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
        row.color,
    );
    painter.text(
        egui::pos2(rect.left() + 26.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &row.name,
        theme::mono(tokens::FS_1, FontWeight::Regular),
        mix(c.text_dim, c.text, hover),
    );
    painter.text(
        egui::pos2(rect.right() - 10.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        row.unit,
        theme::mono(tokens::FS_0, FontWeight::Regular),
        c.text_faint,
    );
    theme::paint_focus_ring(ui, &response, rect);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
