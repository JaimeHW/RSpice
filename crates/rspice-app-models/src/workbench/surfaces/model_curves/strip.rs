//! The bias strip: each bias of the chosen bench by name, its value in a
//! well with its unit, laid out as the Preferences grid lays out a setting.
//! A value is taken when the reader leaves its well or presses Enter.

use egui::{RichText, Ui, vec2};
use rspice_simulation::model_curves::{BiasKind, BiasValue, Biases, Fixture};

use super::BenchOf;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::compact_mono_input_with_unit;

/// Room for a value with a prefix and four figures.
const WELL_W: f32 = 92.0;
/// Room for a list of values.
const LIST_W: f32 = 132.0;

/// The text of every well, and the biases it was filled from.
#[derive(Debug, Clone, Default)]
pub(super) struct Drafts {
    filled_for: Option<BenchOf>,
    filled_from: Option<Biases>,
    temperatures: String,
    wells: Vec<String>,
    /// The well whose text is not a number, and what it says.
    refused: Option<String>,
}

impl Drafts {
    /// Refill every well from `biases`, the model and bench they are for.
    pub(super) fn fill(&mut self, bench: BenchOf, fixture: Fixture, biases: Option<&Biases>) {
        self.filled_for = Some(bench);
        self.filled_from = biases.cloned();
        self.refused = None;
        self.temperatures = biases.map_or_else(String::new, |biases| list(&biases.temperatures));
        self.wells = match biases {
            Some(biases) => biases
                .values
                .iter()
                .flat_map(|value| match value {
                    BiasValue::Value(value) => vec![number(*value)],
                    BiasValue::Range { from, to } => vec![number(*from), number(*to)],
                    BiasValue::Steps(values) => vec![list(values)],
                })
                .collect(),
            None => fixture
                .fields()
                .iter()
                .flat_map(|field| match field.kind {
                    BiasKind::Range { .. } => vec![String::new(), String::new()],
                    BiasKind::Value | BiasKind::Steps => vec![String::new()],
                })
                .collect(),
        };
    }

    /// Type `text` into the well at `index`, as a reader would.
    #[cfg(test)]
    pub(super) fn set_well(&mut self, index: usize, text: &str) {
        self.wells[index] = text.to_owned();
    }

    /// The biases the wells say, or the first well that is not a number.
    pub(super) fn read(&self, fixture: Fixture) -> Result<Biases, String> {
        let temperatures = if fixture.temperature_family() {
            parse_list(&self.temperatures)?
        } else {
            self.filled_from
                .as_ref()
                .map(|biases| biases.temperatures.clone())
                .unwrap_or_else(|| vec![25.0])
        };
        let mut wells = self.wells.iter();
        let mut next = || wells.next().map(String::as_str).unwrap_or_default();
        let values = fixture
            .fields()
            .iter()
            .map(|field| {
                Ok(match field.kind {
                    BiasKind::Value => BiasValue::Value(parse(next())?),
                    BiasKind::Range { .. } => {
                        let from = parse(next())?;
                        BiasValue::Range {
                            from,
                            to: parse(next())?,
                        }
                    }
                    BiasKind::Steps => BiasValue::Steps(parse_list(next())?),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Biases {
            temperatures,
            values,
        })
    }
}

/// A value as the reader writes it: SPICE's scale letters, four figures.
pub(super) fn number(value: f64) -> String {
    const SCALES: [(f64, &str); 9] = [
        (1.0e12, "t"),
        (1.0e9, "g"),
        (1.0e6, "meg"),
        (1.0e3, "k"),
        (1.0, ""),
        (1.0e-3, "m"),
        (1.0e-6, "u"),
        (1.0e-9, "n"),
        (1.0e-12, "p"),
    ];
    if value == 0.0 || !value.is_finite() {
        return format!("{value}");
    }
    let (scale, letter) = SCALES
        .iter()
        .copied()
        .find(|(scale, _)| value.abs() >= *scale * 0.999_95)
        .unwrap_or((1.0e-15, "f"));
    let mantissa = format!("{:.3}", value / scale);
    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    format!("{mantissa}{letter}")
}

fn list(values: &[f64]) -> String {
    values
        .iter()
        .map(|value| number(*value))
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse(text: &str) -> Result<f64, String> {
    let text = text.trim();
    rspice_vocabulary::quantity::engineering::parse_engineering_value(text)
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| format!("\u{201c}{text}\u{201d} is not a number."))
}

fn parse_list(text: &str) -> Result<Vec<f64>, String> {
    let values = text
        .split([',', ';'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(parse)
        .collect::<Result<Vec<_>, _>>()?;
    if values.is_empty() {
        Err("Give at least one value.".to_owned())
    } else {
        Ok(values)
    }
}

/// Draw the strip for `fixture`'s biases, as `shown` holds them. Returns
/// the biases the reader has just set, when they differ from `shown`.
pub(super) fn bias_strip(
    ui: &mut Ui,
    drafts: &mut Drafts,
    bench: BenchOf,
    fixture: Fixture,
    shown: Option<&Biases>,
) -> Option<Biases> {
    let editing =
        ui.ctx().memory(|memory| memory.focused().is_some()) && drafts.filled_for == Some(bench);
    if drafts.filled_for != Some(bench) || (!editing && drafts.filled_from.as_ref() != shown) {
        drafts.fill(bench, fixture, shown);
    }
    let t = Tokens::get(ui.ctx());
    // One row tall, as every bar on the Models page is: the compact wells
    // with an equal gap above and below, then the rule.
    let control = crate::ui::widgets::compact_height(&t.metrics);
    let gap = ((rspice_ui_kit::widgets::compact_page_bar_height(ui) - 1.0 - control) * 0.5)
        .floor()
        .max(0.0);
    let mut committed = false;
    let strip = egui::Frame::NONE
        .fill(t.color.bg_panel)
        .inner_margin(egui::Margin {
            left: 8,
            right: 8,
            top: gap as i8,
            bottom: (gap + 1.0) as i8,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(control);
            // A row takes the control height as its least: the strip's rows
            // stand at the compact wells' height.
            ui.spacing_mut().interact_size.y = control;
            ui.horizontal_wrapped(|ui| {
                // A bias's name and its wells wrap as one, twelve points
                // from the next.
                ui.spacing_mut().item_spacing = vec2(12.0, 4.0);
                let enabled = shown.is_some();
                if fixture.temperature_family() {
                    wrap_for(ui, group_width(ui, "T", &[LIST_W]));
                    ui.add_enabled_ui(enabled, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            name(ui, "T");
                            let response = compact_mono_input_with_unit(
                                ui,
                                "Temperatures",
                                &mut drafts.temperatures,
                                LIST_W,
                                "°C",
                            );
                            committed |= taken(&response);
                        });
                    });
                }
                let mut well = 0;
                for field in fixture.fields() {
                    let count = match field.kind {
                        BiasKind::Range { .. } => 2,
                        BiasKind::Value | BiasKind::Steps => 1,
                    };
                    let width = if field.kind == BiasKind::Steps {
                        LIST_W
                    } else {
                        WELL_W
                    };
                    wrap_for(ui, group_width(ui, field.name, &vec![width; count]));
                    ui.add_enabled_ui(enabled, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            name(ui, field.name);
                            for part in 0..count {
                                if part == 1 {
                                    ui.label(RichText::new("to").color(t.color.text_faint));
                                }
                                if let Some(text) = drafts.wells.get_mut(well + part) {
                                    let response = compact_mono_input_with_unit(
                                        ui, field.name, text, width, field.unit,
                                    );
                                    committed |= taken(&response);
                                }
                            }
                        });
                    });
                    well += count;
                }
                if let Some(refusal) = &drafts.refused {
                    ui.label(
                        RichText::new(refusal)
                            .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                            .color(t.color.err),
                    );
                }
            });
        });
    let rect = strip.response.rect;
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    if !committed {
        return None;
    }
    match drafts.read(fixture) {
        Ok(biases) => {
            drafts.refused = None;
            (Some(&biases) != shown).then_some(biases)
        }
        Err(refusal) => {
            drafts.refused = Some(refusal);
            None
        }
    }
}

/// The width a bias takes in the strip: its name, then its wells, a range's
/// two joined by "to".
fn group_width(ui: &Ui, name: &str, wells: &[f32]) -> f32 {
    let measure = |text: &str, font: egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE)
            .size()
            .x
    };
    let name = measure(name, theme::sans(tokens::FS_1, FontWeight::Medium));
    let joins = if wells.len() > 1 {
        measure("to", theme::sans(tokens::FS_1, FontWeight::Regular)) + 8.0
    } else {
        0.0
    };
    name + 4.0 + wells.iter().sum::<f32>() + joins
}

/// Start a new row of the strip when what comes next, `width` wide, would
/// run past its edge. A group of widgets is laid out before its width is
/// known, so the strip wraps it itself.
fn wrap_for(ui: &mut Ui, width: f32) {
    let at_start = ui.cursor().min.x <= ui.max_rect().left() + 0.5;
    if !at_start && ui.cursor().min.x + width > ui.max_rect().right() {
        ui.end_row();
    }
}

/// A bias's name, bright, as the Preferences grid names a setting.
fn name(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        RichText::new(text)
            .font(theme::sans(tokens::FS_1, FontWeight::Medium))
            .color(t.color.text),
    );
}

/// Whether the reader has just finished with a well.
fn taken(response: &egui::Response) -> bool {
    response.lost_focus()
        || (response.has_focus()
            && response
                .ctx
                .input(|input| input.key_pressed(egui::Key::Enter)))
}
