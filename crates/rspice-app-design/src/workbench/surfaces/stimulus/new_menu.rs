//! New ▸: the menu a new stimulus is made from.
//!
//! Every type the instrument's type menu lists, by the same words, each
//! opening onto the two quantities it can drive. One menu, drawn wherever
//! New is offered: the toolbar, the empty library and a type's heading in
//! the list.

use egui::Ui;

use crate::state::stimulus_library::definition::{StimulusFamily, StimulusKind};
use crate::ui::icons::Icon;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::Button;
use crate::workbench::MessageId;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::localization::MessageCatalog;

/// The room the toolbar's New keeps after its word for the chevron that
/// says it opens a menu, as the Netlist toolbar's Compare keeps.
pub(crate) const MENU_CHEVRON_WIDTH: f32 = 14.0;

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
    let mut chosen = None;
    crate::ui::widgets::menu_popup(&response).id(id).show(|ui| {
        ui.set_min_width(180.0);
        chosen = type_menu(ui, messages);
    });
    chosen
}

/// The New button the empty library offers in its centre: the kit's button
/// with its menu chevron, as every page bar's menu is.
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
        |ui| {
            Button::new(&label)
                .icon(Icon::Add)
                .menu()
                .enabled(enabled)
                .show(ui)
        },
    )
}

/// The chevron after a toolbar button's word that says it opens a menu, in
/// the room [`MENU_CHEVRON_WIDTH`] keeps at its right end.
pub(crate) fn paint_menu_chevron(ui: &Ui, response: &egui::Response) {
    let t = Tokens::get(ui.ctx());
    WorkbenchIcon::ChevronDown.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(
                response.rect.right() - MENU_CHEVRON_WIDTH / 2.0 - 4.0,
                response.rect.center().y,
            ),
            egui::Vec2::splat(12.0),
        ),
        if ui.is_enabled() {
            t.color.text_dim
        } else {
            t.color.text_faint
        },
    );
}
