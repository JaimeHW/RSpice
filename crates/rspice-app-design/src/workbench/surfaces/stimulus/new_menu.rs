//! New ▸: the menu a new stimulus is made from.
//!
//! Every type the instrument's type menu lists, by the same words, each
//! opening onto the two quantities it can drive. One menu, drawn wherever
//! New is offered: the toolbar, the empty library and a type's heading in
//! the list.

use egui::Ui;

use crate::state::stimulus_library::definition::{StimulusFamily, StimulusKind};
use crate::ui::tokens::Tokens;
use crate::workbench::MessageId;
use crate::workbench::design_system::{WorkbenchIcon, labeled_icon_button};
use crate::workbench::localization::MessageCatalog;

/// The words each quantity is offered by.
pub(crate) fn quantity_label(messages: MessageCatalog, kind: StimulusKind) -> String {
    messages.text(match kind {
        StimulusKind::Voltage => MessageId::StimulusQuantityVoltage,
        StimulusKind::Current => MessageId::StimulusQuantityCurrent,
    })
}

/// The types, each a submenu of its two quantities. Returns the pair
/// chosen.
pub(crate) fn type_menu(
    ui: &mut Ui,
    messages: MessageCatalog,
) -> Option<(StimulusFamily, StimulusKind)> {
    let mut chosen = None;
    for family in StimulusFamily::ALL {
        let entry = super::identity::type_entry(ui, family);
        let response = crate::ui::widgets::menu_button(ui, entry, |ui| {
            if let Some(kind) = quantity_menu(ui, messages) {
                chosen = Some((family, kind));
            }
        })
        .response;
        // Announced by its name alone: the keyword beside it is the line's
        // spelling, which the eye reads as a second word.
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_label(family.plain_name());
        });
    }
    chosen
}

/// Voltage and Current, for a type already chosen, in the type entries'
/// letter. Returns the one taken.
pub(crate) fn quantity_menu(ui: &mut Ui, messages: MessageCatalog) -> Option<StimulusKind> {
    let font = crate::ui::theme::sans(
        crate::ui::tokens::FS_0,
        crate::ui::theme::FontWeight::Regular,
    );
    let mut chosen = None;
    for kind in [StimulusKind::Voltage, StimulusKind::Current] {
        let words = egui::RichText::new(quantity_label(messages, kind)).font(font.clone());
        if ui.button(words).clicked() {
            chosen = Some(kind);
            ui.close();
        }
    }
    chosen
}

/// A New button that opens the type menu below it. Returns the type and
/// quantity chosen.
pub(crate) fn new_button(
    ui: &mut Ui,
    id: egui::Id,
    messages: MessageCatalog,
    enabled: bool,
    button: impl FnOnce(&mut Ui) -> egui::Response,
) -> Option<(StimulusFamily, StimulusKind)> {
    let response = ui.add_enabled_ui(enabled, button).inner;
    paint_menu_notch(ui, &response, enabled);
    let mut chosen = None;
    crate::ui::widgets::menu_popup(&response).id(id).show(|ui| {
        ui.set_min_width(180.0);
        chosen = type_menu(ui, messages);
    });
    chosen
}

/// The New button the empty library offers in its centre.
pub(crate) fn empty_state_button(
    ui: &mut Ui,
    messages: MessageCatalog,
    enabled: bool,
) -> Option<(StimulusFamily, StimulusKind)> {
    let label = messages.text(MessageId::StimulusNewStimulus);
    new_button(
        ui,
        egui::Id::new("workbench.stimulus.empty.new"),
        messages,
        enabled,
        // As wide as its words, so the mark that says it opens a list
        // stands beside them.
        |ui| {
            let width = rspice_ui_kit::panels::labeled_icon_button_width(ui, &label, false);
            labeled_icon_button(ui, WorkbenchIcon::Add, &label, false, width)
        },
    )
}

/// The small corner mark that says a button opens a list.
fn paint_menu_notch(ui: &Ui, response: &egui::Response, enabled: bool) {
    let t = Tokens::get(ui.ctx());
    let corner = response.rect.right_bottom() + egui::vec2(-4.0, -6.0);
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            corner,
            corner + egui::vec2(-4.0, 0.0),
            corner + egui::vec2(0.0, -4.0),
        ],
        if enabled {
            t.color.text_dim
        } else {
            t.color.text_faint
        },
        egui::Stroke::NONE,
    ));
}
