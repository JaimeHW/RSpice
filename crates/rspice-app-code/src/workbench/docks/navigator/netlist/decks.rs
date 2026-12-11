//! The project's decks, over the outline of the one in front: each opens
//! from its row. A project with one deck shows none, since the outline
//! already names it.

use egui::Ui;

use super::{
    NetlistNavigator, NetlistNavigatorAsked, NetlistOutlineRowShape, OutlineRowVisual,
    netlist_outline_row,
};
use crate::ui::panels::{WorkbenchIcon, section_header};
use crate::ui::tokens::Tokens;
use crate::workbench::MessageId;
use crate::workbench::documents::deck_files;

/// The Decks list, when the project has more than one deck; a row pressed
/// brings its deck to the front.
pub(super) fn list(
    ui: &mut Ui,
    parts: &mut NetlistNavigator<'_>,
    height: f32,
    asked: &mut NetlistNavigatorAsked,
) {
    let decks = &parts.model.workspace.content.decks;
    if decks.len() < 2 {
        return;
    }
    let messages = parts.messages;
    let folder = parts.model.workspace.content.project.data_root();
    // The deck in front: the open one, or the one whose file is missing.
    let open = parts
        .netlist
        .open_deck
        .as_ref()
        .map(|deck| deck.id)
        .or(match parts.netlist.front {
            crate::workbench::documents::netlist_document::NetlistTab::Deck(id) => Some(id),
            _ => None,
        });
    // The deck being read is on disk, since its read is reading it: a look
    // at its file on the frame would wait as long as that read holds it.
    let reading = parts.netlist.reading_deck.as_ref().map(|read| read.id);
    // Another deck waits while the open one holds edits: its row is greyed,
    // naming the file to save first, as its press would.
    let save_first = parts
        .netlist
        .open_deck
        .as_ref()
        .and_then(deck_files::OpenDeck::unsaved)
        .map(|unsaved| deck_files::save_first(messages, unsaved));
    let rows = decks
        .iter()
        .map(|deck| {
            let path = deck.file_path(folder);
            let meta = match &path {
                None => Some(messages.text(MessageId::NetlistNavigatorDeckStored)),
                Some(path)
                    if cfg!(not(target_arch = "wasm32"))
                        && reading != Some(deck.id)
                        && !path.exists() =>
                {
                    Some(messages.text(MessageId::NetlistNavigatorDeckMissing))
                }
                Some(_) => None,
            };
            let missing = path.is_some() && meta.is_some();
            let tooltip = path.map_or_else(
                || messages.text(MessageId::NetlistNavigatorDeckStored),
                |path| path.display().to_string(),
            );
            (deck.id, deck.name(), meta, missing, tooltip)
        })
        .collect::<Vec<_>>();
    section_header(ui, &messages.text(MessageId::NetlistNavigatorDecks), None);
    let mut pressed = None;
    for (id, name, meta, missing, tooltip) in &rows {
        let refusal = save_first
            .as_deref()
            .filter(|_| open != Some(*id) && reading != Some(*id));
        let response = netlist_outline_row(
            ui,
            OutlineRowVisual {
                label: name,
                meta: meta.as_deref(),
                meta_tone: missing.then(|| Tokens::get(ui.ctx()).color.warn),
                icon: Some(WorkbenchIcon::File),
                shape: NetlistOutlineRowShape::Leaf,
                selected: open == Some(*id),
                enabled: refusal.is_none(),
                height,
                hover: None,
                path: false,
            },
        );
        let response = match refusal {
            Some(refusal) => response.on_hover_text(format!("{refusal}\n{tooltip}")),
            None => response.on_hover_text(tooltip),
        };
        if response.clicked() {
            pressed = Some(*id);
        }
    }
    if let Some(id) = pressed
        && let Err(error) = deck_files::open_deck_by_id(
            parts.model,
            parts.netlist,
            parts.open_documents,
            parts.runs,
            id,
            messages,
        )
    {
        asked.failure = Some((messages.text(MessageId::NetlistDeckNotOpenedTitle), error));
    }
}
