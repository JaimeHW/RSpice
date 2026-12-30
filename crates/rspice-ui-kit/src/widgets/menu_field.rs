//! A field that stands on a menu, among its rows.

use egui::{Response, RichText, Stroke, Ui};

use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// Why a field on a menu will not take what it holds, under the field.
pub fn menu_field_reason(ui: &mut Ui, reason: &str) {
    let reason = RichText::new(reason)
        .font(theme::sans(tokens::FS_0, FontWeight::Regular))
        .color(Tokens::get(ui.ctx()).color.err);
    ui.add(egui::Label::new(reason).wrap());
}

/// The room above and under a field on a menu. A menu's rows stand without
/// any, and two fields would touch.
pub const MENU_FIELD_GAP: f32 = 3.0;

/// The field `add_field` draws on a menu: when what was typed in it was
/// `refused`, framed as a refused value is, with why under it.
pub fn menu_field(
    ui: &mut Ui,
    refused: Option<&str>,
    add_field: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let response = ui
        .scope(|ui| {
            if refused.is_some() {
                let stroke = Stroke::new(1.0, t.color.err);
                let widgets = &mut ui.visuals_mut().widgets;
                widgets.inactive.bg_stroke = stroke;
                widgets.hovered.bg_stroke = stroke;
                widgets.active.bg_stroke = stroke;
                ui.visuals_mut().selection.stroke = stroke;
            }
            add_field(ui)
        })
        .inner;
    if let Some(reason) = refused {
        menu_field_reason(ui, reason);
    }
    response
}
