//! The Netlist page's left panel: the Netlists list over the outline, each
//! under a header that opens and closes it, with a split between them. The
//! list holds the generated netlist and each of the project's decks, each
//! opening from its row, with New deck and Open deck on its header.

use egui::Ui;
use rspice_ui_kit::arranged::Noted as _;

use super::{
    NETLIST_OUTLINE_CARET_COLUMN, NETLIST_OUTLINE_ICON_SIZE, NETLIST_OUTLINE_PADDING_X,
    NetlistNavigator, NetlistNavigatorAsked, NetlistOutlineRowShape, OutlineRowVisual,
    netlist_outline_row_beside,
};
use crate::state::DeckId;
use crate::ui::icons::Icon;
use crate::ui::panels::{WorkbenchIcon, icon_button, section_header_folding};
use crate::ui::tokens::Tokens;
use crate::workbench::MessageId;
use crate::workbench::app::dialogs::source_file_form::select_stem;
use crate::workbench::code::commands::SourceCommand;
use crate::workbench::docks::navigator::rail;
use crate::workbench::docks::{apply_splitter_step, divider_step};
use crate::workbench::documents::netlist_document::NetlistTab;
use crate::workbench::state::workbench_session::DocumentStanding;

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
    /// Whether the generated netlist shows what the design would build now,
    /// marked in its padlock's place as its tab marks it; a deck is always
    /// current.
    pub(super) standing: DocumentStanding,
    /// What the row says on hover: where the deck's file is, or why the
    /// generated netlist shows the build it shows.
    pub(super) tooltip: Option<String>,
    /// What a screen reader names the row: its name and its state.
    pub(super) spoken: String,
    /// The folder a deck's file is in, for Show in folder: none for a deck
    /// the project keeps as text.
    pub(super) folder: Option<std::path::PathBuf>,
}

/// The deck being renamed in its row and the name typed for it so far.
#[derive(Debug, Clone, Default, PartialEq)]
struct RenameGesture {
    deck: Option<DeckId>,
    draft: String,
    /// The name last refused, and why: said under the field while it still
    /// holds that name.
    refused: Option<(String, String)>,
    /// Whether the field takes the keyboard, with the whole name selected,
    /// on its next pass: as it appears, and after a name is refused.
    claim: bool,
    /// The height of what is said under the field, as it was last drawn: the
    /// room the list makes for it.
    told: f32,
    /// Whether the field and what is said under it are still to be brought
    /// into view, once the list has the room.
    reveal: bool,
}

impl RenameGesture {
    /// Start renaming the deck `id` from its name.
    fn of(id: DeckId, name: &str) -> Self {
        Self {
            deck: Some(id),
            draft: name.to_owned(),
            claim: true,
            ..Self::default()
        }
    }

    /// Why the name in the field was refused, while it still holds it.
    fn refusal(&self) -> Option<&str> {
        self.refused
            .as_ref()
            .filter(|(name, _)| *name == self.draft)
            .map(|(_, reason)| reason.as_str())
    }
}

fn rename_id() -> egui::Id {
    egui::Id::new("workbench.netlist.list.rename")
}

/// What a deck row's menu asked for.
enum DeckMenu {
    Rename,
    Remove,
    ShowInFolder,
}

/// The tallest share of the panel the list takes before the reader moves
/// the split.
const LIST_SHARE_AT_FIRST: f32 = 0.4;
/// The split's grab band, in points: centred on the outline header's top
/// edge, it takes no room of its own.
const SPLIT_BAND: f32 = 6.0;

/// The room an unsaved row's dot keeps at the row's end.
const UNSAVED_DOT_ROOM: f32 = 16.0;

/// The left panel: the Netlists list, then the outline of the netlist in
/// front, each under a header that opens and closes it, with a split
/// between them the reader moves.
pub(super) fn panel(ui: &mut Ui, parts: &mut NetlistNavigator<'_>) -> NetlistNavigatorAsked {
    let messages = parts.messages;
    let height = super::outline_row_height(ui);
    let layout = parts.netlist.panel;
    let mut listed = NetlistNavigatorAsked::default();
    let rows = rows(parts);
    let actions = actions(messages);
    let top = ui.cursor().min.y;
    let total = ui.available_height();

    let title = messages.text(MessageId::NetlistNavigatorNetlists);
    let band = section_header_folding(ui, &title, None, !layout.list_closed);
    header_actions(ui, band.rect, &actions, &mut listed);
    if band.clicked() {
        parts.netlist.panel.list_closed = !layout.list_closed;
    }
    let header = band.rect.height();
    // With every tab closed there is nothing to outline: the list takes the
    // panel and the outline has no section.
    let outlined = !parts.netlist.shows_nothing();
    let outline_closed = layout.outline_closed || !outlined;
    // Where the list ends and the outline's header starts, when the reader
    // can move the split between them.
    let mut split_at = None;
    if !layout.list_closed {
        // A deck being renamed says under its name why one was refused.
        let told = ui
            .ctx()
            .data(|data| data.get_temp::<RenameGesture>(rename_id()))
            .map_or(0.0, |rename| rename.told);
        let natural = if rows.is_empty() {
            height * 2.0
        } else {
            rows.len() as f32 * height + told
        };
        let headers = if outlined { 2.0 } else { 1.0 };
        let room = (total - header * headers).max(height);
        let list_height = if outline_closed {
            room
        } else {
            layout
                .list_share
                .map_or_else(
                    || natural.min(total * LIST_SHARE_AT_FIRST),
                    |share| share * total,
                )
                .max(height + told)
                .clamp(height, (room - height * 2.0).max(height))
        };
        let width = ui.available_width();
        ui.allocate_ui(egui::vec2(width, list_height), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("workbench.netlist.list")
                .auto_shrink([false, false])
                // A scroll area is 64 points high at the least, which would
                // leave a list of one row standing over blank room.
                .min_scrolled_height(list_height)
                .max_height(list_height)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    list_rows(ui, parts, &rows, &actions, height, &mut listed);
                })
                .noted(ui.ctx());
        });
        if !outline_closed {
            split_at = Some(ui.cursor().min.y);
        }
    }
    if !outlined {
        return listed;
    }

    let (title, words, path) = outline_title(parts);
    let band = section_header_folding(ui, &title, words.as_deref(), !layout.outline_closed);
    // The outline's header follows the list's last row at the rows' pitch;
    // the hairline its top edge draws is the split, grabbed after the
    // header so it lies over the header's edge.
    if let Some(at) = split_at {
        let least = height;
        let most = (total - header * 2.0 - height * 2.0).max(least);
        split(ui, parts, top + header..=at, total, least..=most, height);
    }
    let band = match path {
        // A missing deck's header says where its file was looked for last.
        Some(path) => band.on_hover_text(path),
        None => band,
    };
    if band.clicked() {
        parts.netlist.panel.outline_closed = !layout.outline_closed;
    }
    let mut asked = if layout.outline_closed {
        NetlistNavigatorAsked::default()
    } else {
        super::outline(ui, parts)
    };
    asked.open_deck = listed.open_deck;
    asked.open_generated = listed.open_generated;
    // The list's header and the outline's Includes heading each ask for a
    // command; one press asks at a time.
    asked.command = listed.command.or(asked.command);
    asked.remove_deck = listed.remove_deck;
    asked.show_in_folder = listed.show_in_folder;
    if listed.prompt.is_some() {
        asked.prompt = listed.prompt;
    }
    asked
}

/// What the outline's header names: the file in front, as its tab names it;
/// for a deck whose file is missing, that it was not found and where it was
/// looked for last.
fn outline_title(parts: &NetlistNavigator<'_>) -> (String, Option<String>, Option<String>) {
    let messages = parts.messages;
    if let Some(missing) =
        crate::workbench::documents::deck_files::missing_deck_in_front(parts.model, parts.netlist)
    {
        return (
            missing.name,
            Some(messages.text(MessageId::NetlistNavigatorDeckMissing)),
            Some(crate::workbench::documents::deck_files::path_text(
                &missing.path,
            )),
        );
    }
    // A comparison's outline is what changed, not a netlist's.
    if parts.netlist.front.is_comparison() {
        let totals = crate::workbench::documents::netlist_document::diff_line_counts(
            &parts.netlist.generated_diff_source,
        );
        return (
            messages.text(MessageId::NetlistNavigatorChanges),
            Some(super::diff_totals_text(totals, messages)),
            None,
        );
    }
    (
        super::outline_heading(parts.model, parts.netlist, messages),
        None,
        None,
    )
}

/// The band over the line between the list, which stands at `list`, and the
/// outline: dragged, or moved a `step` by the up and down arrows, it moves
/// the split, which the panel keeps as the list's share of the panel's
/// height `total`; Home or a double click puts it back where it was at
/// first. The outline header's top edge draws the line; the band only lights
/// it while it is held, hovered or has the keyboard.
fn split(
    ui: &mut Ui,
    parts: &mut NetlistNavigator<'_>,
    list: std::ops::RangeInclusive<f32>,
    total: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
) {
    let (top, at) = (*list.start(), *list.end());
    let rect = egui::Rect::from_x_y_ranges(
        ui.max_rect().x_range(),
        at - SPLIT_BAND * 0.5..=at + SPLIT_BAND * 0.5,
    );
    let response = ui.interact(
        rect,
        ui.id().with("workbench.netlist.split"),
        egui::Sense::drag(),
    );
    let action = divider_step(
        &response,
        &parts.messages.text(MessageId::NetlistNavigatorSplit),
        at - top,
        range.clone(),
        step,
    );
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    if response.hovered() || response.dragged() || response.has_focus() {
        let t = Tokens::get(ui.ctx());
        ui.painter().hline(
            rect.x_range(),
            at - 0.5,
            egui::Stroke::new(1.0, t.color.accent),
        );
    }
    if let Some(action) = action
        && total > 0.0
    {
        parts.netlist.panel.list_share = apply_splitter_step(at - top, action, step)
            .map(|height| height.clamp(*range.start(), *range.end()) / total);
        ui.ctx().request_repaint();
    }
    if response.dragged()
        && let Some(pointer) = response.interact_pointer_pos()
        && total > 0.0
    {
        let share = ((pointer.y - top) / total).clamp(0.05, 0.95);
        parts.netlist.panel.list_share = Some(share);
        ui.ctx().request_repaint();
    }
}

/// The list's rows, from the state the page already holds: nothing here
/// looks at the disk.
pub(super) fn rows(parts: &NetlistNavigator<'_>) -> Vec<Row> {
    let messages = parts.messages;
    let content = &parts.model.workspace.content;
    let netlist = &*parts.netlist;
    let mut rows = Vec::new();
    // The generated netlist's row follows what the project holds: a deck
    // project whose design is empty lists none, whichever tabs are open.
    if crate::workbench::chrome::document_bar::code::generated_listed(parts.model, netlist) {
        let generated = messages.text(MessageId::CodeGeneratedNetlist);
        let catalog = &parts.model.sim_setup;
        // With more than one test, the row says which test it is of.
        let label = if catalog.inactive_plans().is_empty() {
            generated
        } else {
            format!("{generated} · {}", catalog.active_plan_name().as_str())
        };
        // The row stands as the tab does: the last build kept, or a build
        // under way, says so in its padlock's place and on hover.
        let standing = crate::workbench::surfaces::netlist::generated_standing(
            parts.model,
            parts.building,
            messages,
        );
        let (tooltip, spoken) = match &standing {
            DocumentStanding::Current => (None, label.clone()),
            DocumentStanding::Kept { why } => (
                Some(why.clone()),
                messages.format(MessageId::DocumentTabKeptSpoken, &[("name", &label)]),
            ),
            DocumentStanding::Updating { why } => (
                Some(why.clone()),
                messages.format(MessageId::DocumentTabUpdatingSpoken, &[("name", &label)]),
            ),
        };
        rows.push(Row {
            target: RowTarget::Generated,
            spoken,
            label,
            meta: None,
            missing: false,
            unsaved: false,
            selected: netlist.front.shows_generated() && !netlist.shows_nothing(),
            standing,
            tooltip,
            folder: None,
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
    let hints = crate::workbench::documents::deck_files::deck_folder_hints(parts.model);
    for (deck, name) in content.decks.iter().zip(&names) {
        let path = deck.file_path(folder);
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
        } else {
            // Two decks of one name are told apart by their folders.
            hints
                .iter()
                .find(|(id, _)| *id == deck.id)
                .map(|(_, hint)| hint.clone())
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
            standing: DocumentStanding::Current,
            folder: path
                .as_deref()
                .and_then(std::path::Path::parent)
                .map(std::path::Path::to_path_buf),
            tooltip: path
                .as_deref()
                .map(crate::workbench::documents::deck_files::path_text),
            spoken,
        });
    }
    rows
}

/// The list's rows: one for the generated netlist and one for each deck; a
/// row pressed, or Enter on one, asks for its netlist to come to the front,
/// the arrow keys, Home and End move over the rows,
/// and a deck's row offers Rename, Remove from project and Show in folder
/// on its menu, Rename on F2 too. With none, the header's actions as
/// buttons.
fn list_rows(
    ui: &mut Ui,
    parts: &mut NetlistNavigator<'_>,
    rows: &[Row],
    actions: &[(WorkbenchIcon, SourceCommand, String)],
    height: f32,
    asked: &mut NetlistNavigatorAsked,
) {
    if rows.is_empty() {
        // Nothing to list: the header's two actions, as buttons.
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(NETLIST_OUTLINE_PADDING_X);
            for (_, command, label) in actions {
                if crate::ui::widgets::Button::new(label).show(ui).clicked() {
                    asked.command = Some(*command);
                }
            }
        });
        return;
    }
    let messages = parts.messages;
    let mut rename = ui
        .ctx()
        .data(|data| data.get_temp::<RenameGesture>(rename_id()))
        .unwrap_or_default();
    // A gesture whose deck left the list ends with it.
    if rename
        .deck
        .is_some_and(|id| !rows.iter().any(|row| row.target == RowTarget::Deck(id)))
    {
        rename = RenameGesture::default();
    }
    let mut pressed = None;
    rail::open(ui.ctx());
    for row in rows {
        if let RowTarget::Deck(id) = row.target
            && rename.deck == Some(id)
        {
            rename_row(ui, parts, id, &mut rename, height, asked);
            continue;
        }
        // An unsaved row's dot keeps its own room at the row's end: the
        // name and its folder are cut short before it.
        let trailing = if row.unsaved { UNSAVED_DOT_ROOM } else { 0.0 };
        let response = netlist_outline_row_beside(
            ui,
            OutlineRowVisual {
                label: &row.label,
                meta: row.meta.as_deref(),
                meta_tone: row.missing.then(|| Tokens::get(ui.ctx()).color.warn),
                // The generated netlist's padlock is drawn over the row: it
                // reads, and cannot be edited. A kept or updating build's
                // mark stands in its place.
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
            trailing,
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
            let lead =
                egui::Rect::from_center_size(center, egui::Vec2::splat(NETLIST_OUTLINE_ICON_SIZE));
            let ink = if row.selected {
                t.color.text
            } else {
                t.color.text_dim
            };
            match &row.standing {
                DocumentStanding::Current => Icon::Lock.paint(ui.painter(), lead, ink),
                DocumentStanding::Kept { .. } => crate::ui::widgets::paint_problem_mark(
                    ui.painter(),
                    lead,
                    crate::ui::widgets::Problem::Warning,
                ),
                DocumentStanding::Updating { .. } => {
                    crate::ui::widgets::paint_busy_mark_in(ui.painter(), lead, t.color.text_faint);
                }
            }
        }
        if row.unsaved {
            // The unsaved dot a tab holding edits shows, at the row's end.
            let t = Tokens::get(ui.ctx());
            let rect = response.rect;
            ui.painter().circle_filled(
                egui::pos2(rect.right() - UNSAVED_DOT_ROOM * 0.5, rect.center().y),
                3.0,
                t.color.text,
            );
        }
        rail::row(ui, &response, 0, None);
        if response.clicked() {
            pressed = Some(row.target.clone());
        }
        if let RowTarget::Deck(id) = row.target {
            let f2 = response.has_focus()
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F2));
            match deck_menu(&response, row, messages) {
                Some(DeckMenu::Rename) => rename = RenameGesture::of(id, &row.label),
                Some(DeckMenu::Remove) => asked.remove_deck = Some(id),
                Some(DeckMenu::ShowInFolder) => asked.show_in_folder.clone_from(&row.folder),
                None if f2 => rename = RenameGesture::of(id, &row.label),
                None => {}
            }
        }
    }
    let _ = rail::traverse(ui, false);
    ui.ctx().data_mut(|data| {
        if rename.deck.is_some() {
            data.insert_temp(rename_id(), rename);
        } else {
            data.remove_temp::<RenameGesture>(rename_id());
        }
    });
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

/// A deck's row while its name is typed: Enter or leaving the field renames
/// the deck, Escape leaves it as it was, and a name refused stays in the
/// field with the reason under it.
fn rename_row(
    ui: &mut Ui,
    parts: &mut NetlistNavigator<'_>,
    id: DeckId,
    rename: &mut RenameGesture,
    height: f32,
    asked: &mut NetlistNavigatorAsked,
) {
    let t = Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    let field = egui::Rect::from_min_max(
        egui::pos2(
            rect.left() + NetlistOutlineRowShape::Leaf.label_left() - 4.0,
            rect.top() + 1.0,
        ),
        egui::pos2(rect.right() - 6.0, rect.bottom() - 1.0),
    );
    let field_id = rename_id().with(id);
    let response = ui.put(
        field,
        egui::TextEdit::singleline(&mut rename.draft).id(field_id),
    );
    if rename.claim {
        response.request_focus();
        select_stem(ui.ctx(), field_id, &rename.draft);
        rename.claim = false;
    }
    // Escape drops text focus before the row sees the key. Keep the
    // workspace shortcut from consuming it as an ordinary blur.
    rspice_app_workbench::workbench::app_state::session::shortcuts::report_escape_owner(&response);
    let refusal = rename.refusal().map(str::to_owned);
    let mut told = 0.0;
    if let Some(reason) = &refusal {
        ui.painter().rect_stroke(
            field,
            t.radius,
            egui::Stroke::new(1.0, t.color.err),
            egui::StrokeKind::Inside,
        );
        let said = ui
            .horizontal(|ui| {
                ui.add_space(NetlistOutlineRowShape::Leaf.label_left());
                ui.add(egui::Label::new(egui::RichText::new(reason).color(t.color.err)).wrap());
            })
            .response
            .rect;
        told = said.bottom() - rect.bottom();
        // The list makes the room on the next pass.
        if rename.reveal && (told - rename.told).abs() < 0.5 {
            ui.scroll_to_rect(rect.union(said), None);
            rename.reveal = false;
        }
    }
    if (told - rename.told).abs() >= 0.5 {
        rename.told = told;
        ui.ctx().request_repaint();
    }
    let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
    if escape && (response.has_focus() || response.lost_focus()) {
        *rename = RenameGesture::default();
        return;
    }
    // A name refused once is not tried again until it is changed.
    if !response.lost_focus() || refusal.is_some() {
        return;
    }
    match crate::workbench::documents::deck_files::rename_deck(
        parts.model,
        parts.netlist,
        id,
        &rename.draft,
        parts.messages,
    ) {
        Ok(notice) => {
            asked.prompt = notice;
            *rename = RenameGesture::default();
        }
        Err(reason) => {
            rename.refused = Some((rename.draft.clone(), reason));
            rename.reveal = true;
            rename.claim = ui.input(|input| input.key_pressed(egui::Key::Enter));
        }
    }
}

/// A deck row's menu: Rename, Remove from project (which asks first about
/// unsaved edits) and, for a deck on disk, Show in folder.
fn deck_menu(
    response: &egui::Response,
    row: &Row,
    messages: crate::workbench::MessageCatalog,
) -> Option<DeckMenu> {
    let (popup, _) = crate::workbench::docks::navigator::row_context_menu(response);
    let mut chosen = None;
    popup.show(|ui| {
        if ui
            .button(messages.text(MessageId::NetlistDeckRename))
            .clicked()
        {
            chosen = Some(DeckMenu::Rename);
            ui.close();
        }
        let remove = messages.text(MessageId::NetlistDeckRemoveFromProject);
        let remove = if row.unsaved {
            format!("{remove}\u{2026}")
        } else {
            remove
        };
        if ui.button(remove).clicked() {
            chosen = Some(DeckMenu::Remove);
            ui.close();
        }
        if cfg!(not(target_arch = "wasm32"))
            && row.folder.is_some()
            && ui
                .button(messages.text(MessageId::SourceFileShowInFolder))
                .clicked()
        {
            chosen = Some(DeckMenu::ShowInFolder);
            ui.close();
        }
    });
    chosen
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

/// The list's actions as icons at the trailing edge of its header's
/// `band`, laid over it so a press on one is the icon's.
fn header_actions(
    ui: &mut Ui,
    band: egui::Rect,
    actions: &[(WorkbenchIcon, SourceCommand, String)],
    asked: &mut NetlistNavigatorAsked,
) {
    let side = (band.height() - 4.0).clamp(16.0, 22.0);
    let right = band.right() - 4.0;
    for (index, (icon, command, label)) in actions.iter().rev().enumerate() {
        let x = right - side * (index as f32 + 1.0);
        let rect = egui::Rect::from_min_size(
            egui::pos2(x, band.center().y - side / 2.0),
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
