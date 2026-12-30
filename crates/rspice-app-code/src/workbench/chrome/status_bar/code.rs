//! The status bar's Netlist cells: how the file in front is read, and the
//! menu that declares another dialect in a deck.

use egui::{Response, Ui};

use crate::workbench::MessageCatalog;
use crate::workbench::app_state::Model;
use crate::workbench::documents::netlist_document::dialect::{
    DeckReading, declare, dialect_name, reading_detail, reading_name, shown_source_in,
};
use crate::workbench::documents::netlist_document::{
    NetlistDocumentState, active_netlist_source_is_editable_in, editor_id_in,
};

/// What the dialect cell shows for the file in front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialectCell {
    /// The reading's name: "RSpice", "LTspice", "Spectre".
    pub name: String,
    /// What the reading means, under the pointer.
    pub detail: String,
    /// The cell opens the dialects a deck can declare: on an editable deck
    /// whose dialect can be chosen. An include, the Generated netlist and a
    /// Spectre file are read as they are, and the cell only names it.
    pub menu: bool,
}

/// The dialect cell for the file the page shows, as its last check read it,
/// or as the deck declares it when the check found an error; `None` before
/// the first check, for a comparison, which is no deck, and with every tab
/// closed.
pub fn dialect_cell(
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
) -> Option<DialectCell> {
    // With every tab closed nothing is read, as no caret stands.
    if netlist.shows_nothing() {
        return None;
    }
    let source = shown_source_in(model, netlist)?;
    let reading = netlist.diagnostics.reading()?;
    Some(DialectCell {
        name: messages.text(reading_name(reading)),
        detail: messages.text(reading_detail(reading)),
        menu: source.root
            && reading.choosable()
            && active_netlist_source_is_editable_in(model, netlist),
    })
}

/// The menu the dialect cell (`response`) opens: the dialects a deck can
/// declare, the one it reads as chosen. A dialect picked is declared in the
/// deck as one edit of the editor's own, saved like any edit, as the
/// editor's dialect chip declares it.
pub fn dialect_menu(
    ui: &Ui,
    response: &Response,
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
) {
    let Some(DeckReading::Declared { dialect, source }) = netlist.diagnostics.reading() else {
        return;
    };
    let names = DeckReading::CHOICES.map(|dialect| messages.text(dialect_name(dialect)));
    let names = names.each_ref().map(String::as_str);
    // As wide as its widest row, and never narrower than the cell.
    let width = names
        .iter()
        .map(|name| crate::ui::widgets::MenuRow::radio(name, false).width(ui))
        .fold(response.rect.width(), f32::max);
    let picked = crate::ui::widgets::menu_popup(response)
        .width(width)
        .show(|ui| {
            let mut picked = None;
            for (choice, name) in DeckReading::CHOICES.into_iter().zip(names) {
                let allowed = DeckReading::accepts(source, choice);
                let row = crate::ui::widgets::MenuRow::radio(name, dialect == choice)
                    .enabled(allowed)
                    .show(ui);
                if !allowed {
                    row.on_disabled_hover_text(
                        messages.text(crate::workbench::MessageId::NetlistDialectSourceConflict),
                    );
                } else if row.clicked() && choice != dialect {
                    picked = Some(choice);
                }
            }
            picked
        })
        .and_then(|shown| shown.inner);
    let Some(picked) = picked else {
        return;
    };
    let deck = &model.simulation.source.netlist_content;
    if let Some(edit) = declare(deck, picked) {
        edit.queue(ui.ctx(), editor_id_in(model, netlist), deck);
    }
}
