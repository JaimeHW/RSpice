//! The Netlists list over the outline: the generated netlist and each of
//! the project's decks, each opening from its row, with New deck and Open
//! deck on the list's header.

use egui::Ui;

use super::{
    NETLIST_OUTLINE_CARET_COLUMN, NETLIST_OUTLINE_ICON_SIZE, NETLIST_OUTLINE_PADDING_X,
    NetlistNavigator, NetlistNavigatorAsked, NetlistOutlineRowShape, OutlineRowVisual,
    netlist_outline_row,
};
use crate::state::DeckId;
use crate::ui::icons::Icon;
use crate::ui::panels::{WorkbenchIcon, icon_button, section_header};
use crate::ui::tokens::Tokens;
use crate::workbench::MessageId;
use crate::workbench::code::commands::SourceCommand;
use crate::workbench::documents::netlist_document::NetlistTab;

/// What a row of the list opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RowTarget {
    /// The generated netlist.
    Generated,
    /// The project's deck, by its id.
    Deck(DeckId),
}

/// One row of the list, as it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) target: RowTarget,
    /// The generated netlist's name, with the test it is of when the
    /// project has more than one; a deck's file name.
    pub(super) label: String,
    /// Muted after the name: the folder of a deck whose name another deck
    /// shares, that a deck is kept in the project, or that its file is not
    /// where the project says.
    pub(super) meta: Option<String>,
    /// The deck's file is not where the project says.
    pub(super) missing: bool,
    /// The deck holds edits not yet saved.
    pub(super) unsaved: bool,
    /// The row's netlist is the one in front.
    pub(super) selected: bool,
    /// What the row says on hover: where the deck's file is.
    pub(super) tooltip: Option<String>,
    /// What a screen reader names the row: its name and its state.
    pub(super) spoken: String,
}

/// The list's rows, from the state the page already holds: nothing here
/// looks at the disk.
pub(super) fn rows(parts: &NetlistNavigator<'_>) -> Vec<Row> {
    let messages = parts.messages;
    let content = &parts.model.workspace.content;
    let netlist = &*parts.netlist;
    let mut rows = Vec::new();
    let nothing_to_netlist = matches!(
        parts.model.netlist_artifacts.generation_refusal,
        Some(crate::state::GenerationRefusal::NothingToNetlist { .. })
    );
    if !nothing_to_netlist {
        let generated = messages.text(MessageId::CodeGeneratedNetlist);
        let catalog = &parts.model.sim_setup;
        // With more than one test, the row says which test it is of.
        let label = if catalog.inactive_plans().is_empty() {
            generated
        } else {
            format!("{generated} · {}", catalog.active_plan_name().as_str())
        };
        rows.push(Row {
            target: RowTarget::Generated,
            spoken: label.clone(),
            label,
            meta: None,
            missing: false,
            unsaved: false,
            selected: netlist.front.shows_generated() && !netlist.shows_nothing(),
            tooltip: None,
        });
    }
    let folder = content.project.data_root();
    let front = netlist.front_deck_id().or(match netlist.front {
        NetlistTab::Deck(id) => Some(id),
        _ => None,
    });
    let names = content
        .decks
        .iter()
        .map(crate::state::ProjectDeck::name)
        .collect::<Vec<_>>();
    for (deck, name) in content.decks.iter().zip(&names) {
        let path = deck.file_path(folder);
        let shared = names.iter().filter(|other| *other == name).count() > 1;
        // Not where the project says when the disk was last looked at: a
        // deck not open, or one open whose file was deleted under it.
        let missing = path.is_some()
            && (netlist.missing_decks.contains(&deck.id)
                || netlist
                    .decks
                    .file(deck.id, None)
                    .is_some_and(|file| file.deleted));
        let unsaved = netlist.decks.unsaved(deck.id).is_some();
        let meta = if missing {
            Some(messages.text(MessageId::NetlistNavigatorDeckMissing))
        } else if path.is_none() {
            Some(messages.text(MessageId::NetlistNavigatorDeckStored))
        } else if shared {
            // Two decks of one name are told apart by their folders.
            path.as_deref()
                .and_then(std::path::Path::parent)
                .and_then(std::path::Path::file_name)
                .map(|folder| folder.to_string_lossy().into_owned())
        } else {
            None
        };
        let spoken = if missing {
            messages.format(
                MessageId::NetlistNavigatorDeckMissingSpoken,
                &[("name", name)],
            )
        } else if unsaved {
            messages.format(
                MessageId::NetlistNavigatorDeckUnsavedSpoken,
                &[("name", name)],
            )
        } else {
            name.clone()
        };
        rows.push(Row {
            target: RowTarget::Deck(deck.id),
            label: name.clone(),
            meta,
            missing,
            unsaved,
            selected: front == Some(deck.id),
            tooltip: path.map(|path| path.display().to_string()),
            spoken,
        });
    }
    rows
}

/// The Netlists list: its header with New deck and Open deck, then a row
/// for the generated netlist and one for each deck; a row pressed, or
/// Enter on one, asks for its netlist to come to the front.
pub(super) fn list(
    ui: &mut Ui,
    parts: &mut NetlistNavigator<'_>,
    height: f32,
    asked: &mut NetlistNavigatorAsked,
) {
    let messages = parts.messages;
    let rows = rows(parts);
    let actions = actions(messages);
    header(
        ui,
        &messages.text(MessageId::NetlistNavigatorNetlists),
        &actions,
        asked,
    );
    if rows.is_empty() {
        // Nothing to list: the header's two actions, as buttons.
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(NETLIST_OUTLINE_PADDING_X);
            for (_, command, label) in &actions {
                if crate::ui::widgets::Button::new(label).show(ui).clicked() {
                    asked.command = Some(*command);
                }
            }
        });
        return;
    }
    let mut pressed = None;
    for row in &rows {
        let response = netlist_outline_row(
            ui,
            OutlineRowVisual {
                label: &row.label,
                meta: row.meta.as_deref(),
                meta_tone: row.missing.then(|| Tokens::get(ui.ctx()).color.warn),
                // The generated netlist's padlock is drawn over the row: it
                // reads, and cannot be edited.
                icon: match row.target {
                    RowTarget::Generated => None,
                    RowTarget::Deck(_) => Some(WorkbenchIcon::File),
                },
                shape: NetlistOutlineRowShape::Leaf,
                selected: row.selected,
                enabled: true,
                height,
                hover: row.tooltip.as_deref(),
                path: false,
            },
        );
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Button, true, row.selected, &row.spoken)
        });
        if row.target == RowTarget::Generated {
            let t = Tokens::get(ui.ctx());
            let rect = response.rect;
            let center = egui::pos2(
                rect.left()
                    + NETLIST_OUTLINE_PADDING_X
                    + NETLIST_OUTLINE_CARET_COLUMN
                    + NETLIST_OUTLINE_ICON_SIZE * 0.5,
                rect.center().y,
            );
            Icon::Lock.paint(
                ui.painter(),
                egui::Rect::from_center_size(center, egui::Vec2::splat(NETLIST_OUTLINE_ICON_SIZE)),
                if row.selected {
                    t.color.text
                } else {
                    t.color.text_dim
                },
            );
        }
        if row.unsaved {
            // The unsaved dot a tab holding edits shows, at the row's end.
            let t = Tokens::get(ui.ctx());
            let rect = response.rect;
            ui.painter().circle_filled(
                egui::pos2(rect.right() - 8.0, rect.center().y),
                3.0,
                t.color.text,
            );
        }
        if response.clicked() {
            pressed = Some(row.target.clone());
        }
    }
    match pressed {
        Some(RowTarget::Generated) => asked.open_generated = true,
        Some(RowTarget::Deck(id)) => {
            let name = rows
                .iter()
                .find(|row| row.target == RowTarget::Deck(id))
                .map(|row| row.label.clone())
                .unwrap_or_default();
            asked.open_deck = Some((id, name));
        }
        None => {}
    }
}

/// New deck, and Open deck where there are files: each with its icon, its
/// command and its label.
fn actions(
    messages: crate::workbench::MessageCatalog,
) -> Vec<(WorkbenchIcon, SourceCommand, String)> {
    let mut actions = vec![(
        WorkbenchIcon::Add,
        SourceCommand::NewDeck,
        SourceCommand::NewDeck.declared_spec().label.to_owned(),
    )];
    // A deck file opens only where there are files.
    if cfg!(not(target_arch = "wasm32")) {
        actions.push((
            WorkbenchIcon::Folder,
            SourceCommand::OpenNetlist,
            messages.text(MessageId::NetlistOpenDeck),
        ));
    }
    actions
}

/// The list's header, with its actions as icons at its trailing edge.
fn header(
    ui: &mut Ui,
    title: &str,
    actions: &[(WorkbenchIcon, SourceCommand, String)],
    asked: &mut NetlistNavigatorAsked,
) {
    let top = ui.cursor().min;
    section_header(ui, title, None);
    let bottom = ui.cursor().min.y;
    let side = (bottom - top.y).clamp(16.0, 22.0);
    let right = ui.max_rect().right() - 4.0;
    for (index, (icon, command, label)) in actions.iter().rev().enumerate() {
        let x = right - side * (index as f32 + 1.0);
        let rect = egui::Rect::from_min_size(
            egui::pos2(x, top.y + (bottom - top.y - side) / 2.0),
            egui::vec2(side, side),
        );
        let response = ui
            .put(rect, |ui: &mut Ui| {
                icon_button(ui, *icon, label, false, egui::vec2(side, side))
            })
            .on_hover_text(label);
        if response.clicked() {
            asked.command = Some(*command);
        }
    }
}
