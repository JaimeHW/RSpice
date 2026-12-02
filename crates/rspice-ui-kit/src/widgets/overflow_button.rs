//! The button at the end of a row that lists what the row has no room for:
//! the count of items off the row, "+7", then the menu chevron, set off from
//! the row by a rule on its left. A trace legend and the document tabs end
//! in it; the caller opens its menu from the response.

use egui::{Color32, Rect, Response, Ui};

use crate::icons::Icon;
use crate::theme;
use crate::tokens::Tokens;

/// The button's inset to its lettering, either side.
const PAD: f32 = 8.0;
/// The menu chevron's side: a kit menu button's.
const CHEVRON: f32 = 11.0;
/// The gap between the figure and the chevron.
const CHEVRON_GAP: f32 = 3.0;

/// The figure the button reads: "+7", or none while nothing is off the row.
fn figure(count: usize) -> String {
    if count == 0 {
        String::new()
    } else {
        format!("+{count}")
    }
}

fn figure_galley(ui: &Ui, figure: String) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(
        figure,
        egui::TextStyle::Button.resolve(ui.style()),
        Color32::PLACEHOLDER,
    )
}

/// The width of a figure `lettering` wide and the chevron after it, the
/// chevron alone for no figure.
fn lettering_width(lettering: f32) -> f32 {
    if lettering > 0.0 {
        lettering + CHEVRON_GAP + CHEVRON
    } else {
        CHEVRON
    }
}

/// The width a row gives the button: its lettering at the widest count it
/// can come to, so what stands before it stays put as the count changes.
pub fn overflow_button_width(ui: &Ui, widest: usize) -> f32 {
    let lettering = figure_galley(ui, figure(widest)).size().x;
    PAD + lettering_width(lettering) + PAD
}

/// The button filling `rect`, reading `count` and named `name` for a screen
/// reader, its lettering centred. It is lit, in the hover tone with its ink
/// in the text tone, while it is hovered or its menu is open. `figure_ink`
/// overrides the figure's ink, for a count that warns.
pub fn overflow_button(
    ui: &mut Ui,
    rect: Rect,
    count: usize,
    figure_ink: Option<Color32>,
    name: &str,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let response = ui
        .allocate_rect(rect, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    if ui.is_rect_visible(rect) {
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
        let lit = open || response.hovered();
        let painter = ui.painter();
        if lit {
            painter.rect_filled(rect, 0.0, c.bg_hover);
        }
        // The rule on the first whole pixel inside the button, where the
        // button's clip keeps all of it.
        let pixel = 1.0 / ui.pixels_per_point();
        let rule = painter.round_to_pixel_center(rect.left() + 0.5 * pixel);
        let rule = if rule < rect.left() {
            rule + pixel
        } else {
            rule
        };
        painter.vline(rule, rect.y_range(), egui::Stroke::new(1.0, c.border));
        let ink = if lit { c.text } else { c.text_dim };
        let figure = figure(count);
        let lettered = !figure.is_empty();
        let galley = figure_galley(ui, figure);
        let width = lettering_width(if lettered { galley.size().x } else { 0.0 });
        let mut x = rect.center().x - width * 0.5;
        if lettered {
            let top = rect.center().y - galley.size().y * 0.5;
            let size = galley.size().x;
            painter.galley(egui::pos2(x, top), galley, figure_ink.unwrap_or(ink));
            x += size + CHEVRON_GAP;
        }
        let chevron = Rect::from_min_size(
            egui::pos2(x, rect.center().y - CHEVRON * 0.5),
            egui::vec2(CHEVRON, CHEVRON),
        );
        Icon::ChevronDown.paint(painter, chevron, ink);
    }
    theme::paint_focus_ring(ui, &response, rect);
    response
}
