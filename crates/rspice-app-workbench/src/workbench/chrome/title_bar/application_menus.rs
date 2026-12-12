//! The application menus the title bar offers, and how it sizes and draws
//! an open one. What each menu holds is the host's; the title bar asks for
//! a menu's entries by name.

use super::*;
use menu_entries::MenuRow;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApplicationMenu {
    File,
    Edit,
    View,
    Design,
    Simulate,
    Results,
    Verify,
    Tools,
    Window,
    Help,
}

impl ApplicationMenu {
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Edit => "Edit",
            Self::View => "View",
            Self::Design => "Design",
            Self::Simulate => "Simulate",
            Self::Results => "Results",
            Self::Verify => "Verify",
            Self::Tools => "Tools",
            Self::Window => "Window",
            Self::Help => "Help",
        }
    }

    /// The letter that opens the menu with Alt on Windows and Linux, and
    /// alone while the bar has the focus: each menu's own.
    pub const fn access_key(self) -> char {
        match self {
            Self::File => 'F',
            Self::Edit => 'E',
            Self::View => 'V',
            Self::Design => 'D',
            Self::Simulate => 'S',
            Self::Results => 'R',
            Self::Verify => 'Y',
            Self::Tools => 'T',
            Self::Window => 'W',
            Self::Help => 'H',
        }
    }
}

/// Whether the menus answer access keys: on the Windows and Linux desktop.
/// The browser keeps Alt and a letter for its own menus, and a macOS menu
/// has none.
pub fn access_keys_apply(
    platform: crate::state::command_catalog::CommandPlatform,
    os: egui::os::OperatingSystem,
) -> bool {
    platform == crate::state::command_catalog::CommandPlatform::Desktop
        && os != egui::os::OperatingSystem::Mac
}

/// Whether the bar opens with the RSpice menu, its brand turned into the
/// application menu the way a macOS application's menu bar begins: on the
/// macOS desktop. The browser has its own, and Windows and Linux keep About,
/// Preferences and Exit in Help, Edit and File.
pub fn shows_application_menu(
    platform: crate::state::command_catalog::CommandPlatform,
    os: egui::os::OperatingSystem,
) -> bool {
    platform == crate::state::command_catalog::CommandPlatform::Desktop
        && os == egui::os::OperatingSystem::Mac
}

/// Where `label` underlines its access key `key`: the first letter that is
/// `key` and starts a word ("Save &as"), else the first that is `key` at
/// all ("E&xit"), ignoring case. A char index, or `None` when the label has
/// no such letter.
pub fn access_key_index(label: &str, key: char) -> Option<usize> {
    let matches = |character: char| character.to_lowercase().eq(key.to_lowercase());
    let characters: Vec<char> = label.chars().collect();
    let starts_word = |index: usize| index == 0 || !characters[index - 1].is_alphanumeric();
    (0..characters.len())
        .find(|&index| matches(characters[index]) && starts_word(index))
        .or_else(|| characters.iter().position(|&character| matches(character)))
}

pub const ALL_MENUS: [ApplicationMenu; 10] = [
    ApplicationMenu::File,
    ApplicationMenu::Edit,
    ApplicationMenu::View,
    ApplicationMenu::Design,
    ApplicationMenu::Simulate,
    ApplicationMenu::Results,
    ApplicationMenu::Verify,
    ApplicationMenu::Tools,
    ApplicationMenu::Window,
    ApplicationMenu::Help,
];

/// Size an open menu for `rows` (as wide as its longest row needs, within
/// the menu's bounds) and give its rows their height.
pub(super) fn configure_menu_popup(ui: &mut Ui, rows: &[MenuRow]) {
    let width = menu_entries::menu_rows_width(ui, rows);
    ui.set_min_width(width);
    ui.set_max_width(width);
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.spacing_mut().interact_size.y = MENU_ROW_HEIGHT;
}

/// The source editor's right-click menu over the rows `rows` builds, and the
/// row the reader chose from it: see [`context_menu_over`].
pub fn source_editor_context_menu_over(
    response: &Response,
    rows: impl FnOnce(&Context) -> Vec<MenuRow>,
) -> Option<MenuChoice> {
    context_menu_over(response, "Source editor menu", rows)
}

/// A right-click menu over `response` named `label`, of the rows `rows`
/// builds, and the row the reader chose from it, drawn with the menu bar's
/// own rows and separators so its row height, text edge and rules match the
/// menus above it. A long press opens it on touch. `rows` is called only
/// while the menu is open, so a closed menu reads nothing.
pub fn context_menu_over(
    response: &Response,
    label: &str,
    rows: impl FnOnce(&Context) -> Vec<MenuRow>,
) -> Option<MenuChoice> {
    let popup = crate::ui::widgets::context_menu_popup(response);
    show_context_menu(response, popup, label, rows)
}

/// [`context_menu_over`] for a list's row, whose menu opens under the row: a
/// right-click never covers the name of what the menu acts on.
pub fn context_menu_under_row(
    row: &Response,
    label: &str,
    rows: impl FnOnce(&Context) -> Vec<MenuRow>,
) -> Option<MenuChoice> {
    let popup = crate::ui::widgets::row_menu_popup(row);
    show_context_menu(row, popup, label, rows)
}

/// [`context_menu_over`] for a control whose menu hangs from it as a menu
/// of the menu bar hangs from its name: below its bottom-left corner,
/// whether a right-click, Shift+F10 or the Menu key opened it, so it never
/// covers what the control reads.
pub fn context_menu_below(
    response: &Response,
    label: &str,
    rows: impl FnOnce(&Context) -> Vec<MenuRow>,
) -> Option<MenuChoice> {
    let from_keys = response.has_focus()
        && (response
            .ctx
            .input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::F10))
            || rspice_ui_kit::input::menu_key_pressed(&response.ctx));
    let mut popup = crate::ui::widgets::context_menu_popup(response)
        .anchor(response.rect)
        .align(egui::RectAlign::BOTTOM_START)
        .gap(super::MENU_POPUP_GAP);
    if from_keys {
        popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
    }
    show_context_menu(response, popup, label, rows)
}

/// Show `popup`, the menu over `response` named `label`, of the rows `rows`
/// builds, and the row the reader chose from it.
fn show_context_menu(
    response: &Response,
    popup: crate::ui::widgets::MenuPopup<'_>,
    label: &str,
    rows: impl FnOnce(&Context) -> Vec<MenuRow>,
) -> Option<MenuChoice> {
    let popup_id = Popup::default_response_id(response);
    // As the menu bar's menus: a press on a greyed row leaves it open.
    let popup = popup.close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let shown = popup.show(|ui| {
        let rows = rows(ui.ctx());
        configure_menu_popup(ui, &rows);
        ui.ctx().accesskit_node_builder(popup_id, |node| {
            node.set_role(egui::accesskit::Role::Menu);
            node.set_label(label);
        });
        begin_menu_render(ui.ctx(), popup_id);
        let choice = menu_entries::show_menu_rows(ui, &rows);
        let render_state = finish_menu_render(ui.ctx());
        let typed = handle_popup_keyboard(ui.ctx(), popup_id, response, &render_state.rows);
        if typed.is_some() {
            ui.close();
        }
        choice.or(typed)
    });
    shown.and_then(|shown| shown.inner)
}

pub fn shortcut_for_occurrence(
    host: &impl menu_entries::MenuLookup,
    platform: crate::state::command_catalog::CommandPlatform,
    operating_system: egui::os::OperatingSystem,
    command: crate::state::command_catalog::CommandKey,
    shortcut_override: Option<&str>,
) -> String {
    shortcut_override.map_or_else(
        || host.shortcut_label(command, platform, operating_system),
        str::to_owned,
    )
}

pub(super) fn menu_popup_max_height(ui: &Ui) -> f32 {
    menu_popup_height_for_viewport(ui.ctx().content_rect().height())
}

pub fn menu_popup_height_for_viewport(viewport_height: f32) -> f32 {
    // Preserve room for the title bar and a small bottom escape margin while
    // guaranteeing enough space to navigate at least three standard rows. A
    // menu otherwise takes the window's height before it scrolls: File, the
    // longest, scrolled its Exit out of sight under a fixed 560 pt.
    (viewport_height - 64.0).max(MENU_ROW_HEIGHT * 3.0)
}

pub const fn file_menu_shows_exit(
    platform: crate::state::command_catalog::CommandPlatform,
) -> bool {
    matches!(
        platform,
        crate::state::command_catalog::CommandPlatform::Desktop
    )
}
