//! Menus as data, and the one function that draws them.
//!
//! A menu is written down as a list of entries of four kinds: a command
//! (optionally under a label of its own), a submenu, a separator, and a block
//! shown only in one context. Resolving the list against the application's
//! state gives the rows a reader sees; [`show_menu_rows`] draws those rows,
//! and a test reads the same rows to assert a menu's exact contents.

use egui::containers::menu::{MenuState, SubMenu};
use egui::os::OperatingSystem;

use super::*;
use crate::state::command_catalog::{CommandKey, CommandPlatform};
use crate::workbench::state::WorkbenchSession;

/// One entry of a menu, as the menu is written down.
#[derive(Clone, Copy)]
pub enum MenuEntry {
    /// A command's row.
    Command(MenuCommand),
    /// A row that opens a menu of its own entries beside it.
    Submenu {
        label: &'static str,
        entries: &'static [MenuEntry],
        /// The letter that opens it from its menu: see
        /// [`MenuEntry::access`].
        access: Option<char>,
    },
    /// A rule between two groups of rows.
    Separator,
    /// Entries shown only while the context holds.
    Only(MenuContext, &'static [MenuEntry]),
    /// The recently opened files, newest first, one row each, offered while
    /// the command the key names can run.
    RecentFiles(CommandKey),
}

/// What choosing a row read from the application's state does, in place of
/// running its command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    OpenRecent(crate::services::recent_files::RecentFile),
}

/// A command's row as written down: which command, under what label, with
/// which key.
#[derive(Clone, Copy)]
pub struct MenuCommand {
    pub command: CommandKey,
    label: MenuLabel,
    /// `None` shows the command's own key; `Some(key)` shows `key`.
    shortcut: Option<&'static str>,
    /// The row is one of a group of which exactly one is on.
    radio: bool,
    /// The row is left out, rather than greyed, while it cannot run.
    offered_only: bool,
    /// The letter that chooses the row while its menu is open on Windows and
    /// Linux: see [`MenuEntry::access`].
    access: Option<char>,
}

#[derive(Clone, Copy)]
enum MenuLabel {
    /// The label the command vocabulary gives the command.
    Command,
    Fixed(&'static str),
}

/// Where a block of entries is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuContext {
    /// A source editor is the document on screen.
    SourceEditor,
    /// The Netlist workspace is in front with its source editor: a deck.
    DeckEditor,
    /// A source editor whose language service answers go to definition,
    /// find references and rename is the document on screen.
    NavigableSourceEditor,
    /// A source editor whose language writes block comments is the
    /// document on screen.
    BlockCommentSourceEditor,
    /// No source editor is the document on screen: the page shows a drawing.
    Drawing,
    /// RSpice runs as a desktop application, not in a browser or on a
    /// tablet or phone.
    DesktopApplication,
    /// RSpice runs as a desktop application on Windows or Linux, whose File
    /// menu ends in Exit. On macOS the application menu's Quit ends it.
    ExitInFileMenu,
    /// RSpice runs as a desktop application on Windows or Linux, which checks
    /// for updates from Help. On macOS the RSpice menu does, and a browser or
    /// a tablet is updated by whatever serves or installed it.
    UpdatesInHelpMenu,
    /// RSpice runs as a desktop application on macOS: the RSpice menu at the
    /// bar's left holds About, Settings and Quit, and Window minimizes and
    /// zooms the window.
    MacApplication,
    /// Anywhere but the macOS desktop: there is no RSpice menu, so About is
    /// Help's and Preferences is Edit's.
    NoApplicationMenu,
    /// A project is open.
    ProjectOpen,
    /// No project is open: the start screen.
    NoProject,
    /// The Design workspace shows a symbol view.
    SymbolView,
    /// Anything but a symbol view or a Verilog-A view in the Design
    /// workspace: where a drawing's rows apply.
    NotSymbolOrSourceView,
    /// The Design workspace shows a Verilog-A view.
    VerilogAView,
    /// Anything but a Verilog-A view in the Design workspace.
    NotVerilogAView,
}

impl MenuContext {
    /// Whether the context holds for `workbench`, `model` and the
    /// platform's record `platform_state`, on `platform` under `os`.
    pub fn holds(
        self,
        workbench: &WorkbenchSession,
        model: &crate::workbench::app_state::Model,
        platform_state: &crate::workbench::lifecycle::project_lifecycle::PlatformState,
        platform: CommandPlatform,
        os: OperatingSystem,
    ) -> bool {
        let editor = workbench.active_source_editor;
        let view_is = |view_type| design_view_is(workbench, model, view_type);
        match self {
            Self::SourceEditor => editor.is_some(),
            Self::DeckEditor => {
                editor.is_some()
                    && workbench.workspace == crate::workbench::state::Workspace::Netlist
            }
            Self::NavigableSourceEditor => editor.is_some_and(|editor| editor.navigable),
            Self::BlockCommentSourceEditor => editor.is_some_and(|editor| editor.block_comments),
            Self::Drawing => editor.is_none(),
            Self::DesktopApplication => file_menu_shows_exit(platform),
            Self::ExitInFileMenu | Self::UpdatesInHelpMenu => {
                file_menu_shows_exit(platform) && os != OperatingSystem::Mac
            }
            Self::MacApplication => application_menus::shows_application_menu(platform, os),
            Self::NoApplicationMenu => !application_menus::shows_application_menu(platform, os),
            Self::ProjectOpen => platform_state.project_lifecycle.is_open(),
            Self::NoProject => !platform_state.project_lifecycle.is_open(),
            Self::SymbolView => view_is(crate::state::ViewType::Symbol),
            Self::NotSymbolOrSourceView => {
                !view_is(crate::state::ViewType::Symbol) && !veriloga_view(workbench, model)
            }
            Self::VerilogAView => veriloga_view(workbench, model),
            Self::NotVerilogAView => !veriloga_view(workbench, model),
        }
    }
}

/// Whether the Design workspace is in front showing a Verilog-A view.
fn veriloga_view(workbench: &WorkbenchSession, model: &crate::workbench::app_state::Model) -> bool {
    workbench.workspace == crate::workbench::state::Workspace::Design
        && model.workspace.content.active_view_is_hdl_source()
}

/// Whether the Design workspace is in front showing a view of `view_type`.
fn design_view_is(
    workbench: &WorkbenchSession,
    model: &crate::workbench::app_state::Model,
    view_type: crate::state::ViewType,
) -> bool {
    workbench.workspace == crate::workbench::state::Workspace::Design
        && model.workspace.content.active_view_type() == Some(view_type)
}

impl MenuEntry {
    /// The row of the command `key` names, under the vocabulary's label.
    pub const fn command(key: CommandKey) -> Self {
        Self::Command(MenuCommand {
            command: key,
            label: MenuLabel::Command,
            shortcut: None,
            radio: false,
            offered_only: false,
            access: None,
        })
    }

    /// The row of the command `key` names, under a label of the menu's own.
    pub const fn command_as(key: CommandKey, label: &'static str) -> Self {
        Self::Command(MenuCommand {
            command: key,
            label: MenuLabel::Fixed(label),
            shortcut: None,
            radio: false,
            offered_only: false,
            access: None,
        })
    }

    /// The row of the command `key` names, under `label`, shown only while
    /// the command can run: a choice among those that fit what is selected.
    pub const fn offered(key: CommandKey, label: &'static str) -> Self {
        Self::Command(MenuCommand {
            command: key,
            label: MenuLabel::Fixed(label),
            shortcut: None,
            radio: false,
            offered_only: true,
            access: None,
        })
    }

    /// The row of the command `key` names, under `label`, as one of a group
    /// of which exactly one is on: the one that is wears a dot.
    pub const fn radio(key: CommandKey, label: &'static str) -> Self {
        Self::Command(MenuCommand {
            command: key,
            label: MenuLabel::Fixed(label),
            shortcut: None,
            radio: true,
            offered_only: false,
            access: None,
        })
    }

    /// The row with `label` at its right edge in place of its command's own
    /// key: a key the platform answers itself, such as macOS's ⌘Q.
    pub const fn shows_key(self, label: &'static str) -> Self {
        match self {
            Self::Command(mut command) => {
                command.shortcut = Some(label);
                Self::Command(command)
            }
            Self::Submenu { .. } | Self::Separator | Self::Only(..) | Self::RecentFiles(_) => {
                panic!("only a command's row shows a key")
            }
        }
    }

    /// A row that opens `entries` as a menu of their own beside it.
    pub const fn submenu(label: &'static str, entries: &'static [Self]) -> Self {
        Self::Submenu {
            label,
            entries,
            access: None,
        }
    }

    /// The row with `key` as its access key: on Windows and Linux the letter
    /// is underlined in the label while the keyboard drives the menus, and
    /// typing it with the menu open chooses the row. The letter is one of
    /// the label's; no two rows a menu shows at once share one.
    pub const fn access(self, key: char) -> Self {
        match self {
            Self::Command(mut command) => {
                command.access = Some(key);
                Self::Command(command)
            }
            Self::Submenu { label, entries, .. } => Self::Submenu {
                label,
                entries,
                access: Some(key),
            },
            Self::Separator | Self::Only(..) | Self::RecentFiles(_) => {
                panic!("only a command's row or a submenu's row has an access key")
            }
        }
    }
}

/// Every key `entries` hold, in order and whatever context their blocks show
/// in, added to `keys`.
pub fn menu_keys(entries: &[MenuEntry], keys: &mut Vec<CommandKey>) {
    for entry in entries {
        match *entry {
            MenuEntry::Command(item) => keys.push(item.command),
            MenuEntry::Submenu { entries, .. } | MenuEntry::Only(_, entries) => {
                menu_keys(entries, keys);
            }
            MenuEntry::Separator | MenuEntry::RecentFiles(_) => {}
        }
    }
}

/// Where in `entries` the command `key` has its first row, whatever context
/// its block shows in: `Some(None)` for a row of `entries` themselves,
/// `Some(Some(label))` for one in the submenu `label` (or below it).
pub fn submenu_of(entries: &[MenuEntry], key: CommandKey) -> Option<Option<&'static str>> {
    entries.iter().find_map(|entry| match *entry {
        MenuEntry::Command(item) => (item.command == key).then_some(None),
        MenuEntry::Submenu { label, entries, .. } => submenu_of(entries, key).map(|_| Some(label)),
        MenuEntry::Only(_, entries) => submenu_of(entries, key),
        MenuEntry::Separator | MenuEntry::RecentFiles(_) => None,
    })
}

/// A menu row as it reads for the application's state right now.
#[derive(Debug, Clone)]
pub enum MenuRow {
    Command(CommandRow),
    Separator,
    Submenu {
        label: &'static str,
        rows: Vec<MenuRow>,
        /// The letter that opens it from its menu, if it has one.
        access: Option<char>,
    },
}

#[derive(Debug, Clone)]
pub struct CommandRow {
    pub command: CommandKey,
    pub label: std::borrow::Cow<'static, str>,
    /// The key painted at the row's right edge, empty for none.
    pub shortcut: String,
    pub availability: CommandAvailability,
    /// Whether the state the command switches is on, for a command that
    /// switches one: the row shows a check mark while it is.
    pub checked: Option<bool>,
    /// The row is one of a group of which exactly one is on: `checked`
    /// marks the one, with a dot rather than a check mark.
    pub radio: bool,
    /// The icon the row wears where it shows no check mark.
    icon: Option<WorkbenchIcon>,
    /// What choosing the row does when it is not running `command`.
    pub action: Option<MenuAction>,
    /// The letter or digit that chooses the row from its open menu, if it
    /// has one.
    pub access: Option<char>,
}

impl CommandRow {
    /// A row of `command` under `label`, with `shortcut` at its right edge
    /// (empty for none), for a menu a page builds of its own rows.
    pub fn new(
        command: CommandKey,
        label: impl Into<std::borrow::Cow<'static, str>>,
        shortcut: String,
        availability: CommandAvailability,
    ) -> Self {
        Self {
            command,
            label: label.into(),
            shortcut,
            availability,
            checked: None,
            radio: false,
            icon: None,
            action: None,
            access: None,
        }
    }
}

/// What a menu's rows read from the application: each command's label,
/// key, availability, check mark and icon, which contexts hold, and the
/// recently opened files. A host answers all of it; a page that draws a menu
/// of its own commands answers it from what the page was handed.
pub trait MenuLookup {
    /// What a row of the command `key` names reads right now.
    fn menu_label(&self, key: CommandKey) -> std::borrow::Cow<'static, str>;

    /// The keys the reader's profile binds the command `key` names to on
    /// `platform`, written as `os` writes them; empty for none.
    fn shortcut_label(
        &self,
        key: CommandKey,
        platform: CommandPlatform,
        os: OperatingSystem,
    ) -> String;

    /// Whether the command `key` names can run here, and why not.
    fn availability(&self, key: CommandKey) -> CommandAvailability;

    /// Whether the state the command `key` names switches is on; `None` for
    /// a command that switches none.
    fn checked(&self, key: CommandKey) -> Option<bool>;

    /// The icon a row of the command `key` names wears.
    fn command_icon(&self, key: CommandKey) -> Option<WorkbenchIcon>;

    /// Whether the entries shown only in `context` are shown, on `platform`
    /// under `os`.
    fn holds(&self, context: MenuContext, platform: CommandPlatform, os: OperatingSystem) -> bool;

    /// The recently opened files, newest first.
    fn recent_files(&self) -> &[crate::services::recent_files::RecentFile];
}

impl<H: WorkbenchHost> MenuLookup for H {
    fn menu_label(&self, key: CommandKey) -> std::borrow::Cow<'static, str> {
        Host::menu_label(self, key)
    }

    fn shortcut_label(
        &self,
        key: CommandKey,
        platform: CommandPlatform,
        os: OperatingSystem,
    ) -> String {
        Host::shortcut_label(self, key, platform, os)
    }

    fn availability(&self, key: CommandKey) -> CommandAvailability {
        Host::availability(self, key)
    }

    fn checked(&self, key: CommandKey) -> Option<bool> {
        Host::checked(self, key)
    }

    fn command_icon(&self, key: CommandKey) -> Option<WorkbenchIcon> {
        Host::command_icon(self, key)
    }

    fn holds(&self, context: MenuContext, platform: CommandPlatform, os: OperatingSystem) -> bool {
        context.holds(
            self.workbench(),
            self.model(),
            self.platform(),
            platform,
            os,
        )
    }

    fn recent_files(&self) -> &[crate::services::recent_files::RecentFile] {
        &self.platform().recent_files
    }
}

/// The rows `entries` show in the window `ctx` draws.
pub fn menu_rows(entries: &[MenuEntry], app: &impl MenuLookup, ctx: &Context) -> Vec<MenuRow> {
    resolve_menu_rows(
        entries,
        app,
        crate::workbench::app_state::session::shortcuts::runtime_command_platform(ctx),
        ctx.os(),
    )
}

/// The rows `entries` show for `app` on `platform`, hidden ones included so
/// a test can see what a menu leaves out.
pub fn resolve_menu_rows(
    entries: &[MenuEntry],
    app: &impl MenuLookup,
    platform: CommandPlatform,
    os: OperatingSystem,
) -> Vec<MenuRow> {
    let mut rows = Vec::with_capacity(entries.len());
    push_menu_rows(&mut rows, entries, app, platform, os);
    rows
}

fn push_menu_rows(
    rows: &mut Vec<MenuRow>,
    entries: &[MenuEntry],
    app: &impl MenuLookup,
    platform: CommandPlatform,
    os: OperatingSystem,
) {
    for entry in entries {
        match *entry {
            MenuEntry::Command(item) => rows.push(MenuRow::Command(CommandRow {
                command: item.command,
                label: match item.label {
                    MenuLabel::Command => app.menu_label(item.command),
                    MenuLabel::Fixed(label) => label.into(),
                },
                shortcut: shortcut_for_occurrence(app, platform, os, item.command, item.shortcut),
                availability: match app.availability(item.command) {
                    CommandAvailability::Disabled(_) if item.offered_only => {
                        CommandAvailability::Hidden
                    }
                    availability => availability,
                },
                checked: app.checked(item.command),
                radio: item.radio,
                icon: app.command_icon(item.command),
                action: None,
                access: item.access,
            })),
            MenuEntry::Submenu {
                label,
                entries,
                access,
            } => rows.push(MenuRow::Submenu {
                label,
                rows: resolve_menu_rows(entries, app, platform, os),
                access,
            }),
            MenuEntry::Separator => rows.push(MenuRow::Separator),
            MenuEntry::Only(context, entries) => {
                if app.holds(context, platform, os) {
                    push_menu_rows(rows, entries, app, platform, os);
                }
            }
            MenuEntry::RecentFiles(command) => {
                let availability = app.availability(command);
                rows.extend(app.recent_files().iter().map(|recent| {
                    MenuRow::Command(CommandRow {
                        command,
                        label: recent_file_name(recent).into(),
                        shortcut: String::new(),
                        availability,
                        checked: None,
                        radio: false,
                        icon: None,
                        action: Some(MenuAction::OpenRecent(recent.clone())),
                        // A file's name holds no letter it can keep from one
                        // opening to the next; the arrows and its first
                        // letters reach it.
                        access: None,
                    })
                }));
            }
        }
    }
}

/// How File ▸ Open recent names a recent file: a project by its name, any
/// other file by its file name.
fn recent_file_name(recent: &crate::services::recent_files::RecentFile) -> String {
    let name = if recent.kind == crate::services::recent_files::RecentKind::Project {
        recent.path.file_stem()
    } else {
        recent.path.file_name()
    };
    name.map_or_else(
        || recent.path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The row a reader chose from a menu, carried out once the menu is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuChoice {
    command: CommandKey,
    action: Option<MenuAction>,
}

impl MenuChoice {
    /// What choosing `row` does.
    pub(super) fn for_row(row: &CommandRow) -> Self {
        Self {
            command: row.command,
            action: row.action.clone(),
        }
    }

    /// The command the chosen row names. The row of a recent file names
    /// the command that opens it; running the choice opens the file itself.
    pub fn command(&self) -> CommandKey {
        self.command
    }

    pub(super) fn run(self, app: &mut impl WorkbenchHost) {
        if let Some(MenuAction::OpenRecent(recent)) = self.action {
            app.open_recent_file(recent);
        } else {
            app.execute(self.command);
        }
    }
}

/// The rows a reader sees, in order: hidden rows and submenus that would
/// open on nothing dropped, and a separator kept only between two groups
/// that each show a row, so no rule leads or ends a menu and a group whose
/// rows are all hidden leaves no second rule beside the first.
pub fn visible_rows(rows: &[MenuRow]) -> Vec<&MenuRow> {
    let mut visible = Vec::with_capacity(rows.len());
    let mut pending_rule = None;
    for row in rows {
        match row {
            MenuRow::Separator => {
                if !visible.is_empty() {
                    pending_rule = Some(row);
                }
            }
            MenuRow::Command(command) if command.availability == CommandAvailability::Hidden => {}
            MenuRow::Submenu { rows, .. } if visible_rows(rows).is_empty() => {}
            MenuRow::Command(_) | MenuRow::Submenu { .. } => {
                if let Some(rule) = pending_rule.take() {
                    visible.push(rule);
                }
                visible.push(row);
            }
        }
    }
    visible
}

/// Draw `rows` into an open menu sized by [`configure_menu_popup`], inside
/// a scroll area that scrolls only when the rows are taller than the window
/// allows; then the scroll bar takes its width from the rows, so the menu
/// widens by it and no row is cut short.
pub(super) fn show_scrolled_menu_rows(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    rows: &[MenuRow],
) -> Option<MenuChoice> {
    let rows_height = menu_rows_height(ui, rows);
    let max_height = menu_popup_max_height(ui);
    if rows_height > max_height {
        let width = menu_rows_width(ui, rows) + theme::scroll_thumb_room(ui);
        ui.set_min_width(width);
        ui.set_max_width(width);
    }
    // A popup is first laid out in egui's default 400 pt area and keeps the
    // height it took, so without this floor every menu over 388 pt of rows
    // scrolled at that height for good.
    egui::ScrollArea::vertical()
        .id_salt(("workbench.title_menu.scroll", id_salt))
        .max_height(max_height)
        .min_scrolled_height(rows_height.min(max_height))
        .auto_shrink([false, true])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show(ui, |ui| show_menu_rows(ui, rows))
        .inner
}

/// Draw `rows` into an open menu and return the row the reader chose, if
/// any. Hidden rows are not drawn.
pub fn show_menu_rows(ui: &mut Ui, rows: &[MenuRow]) -> Option<MenuChoice> {
    let mut choice = None;
    for row in visible_rows(rows) {
        let chosen = match row {
            MenuRow::Command(row) => command_row(ui, row),
            MenuRow::Separator => {
                crate::ui::widgets::menu_separator(ui);
                None
            }
            MenuRow::Submenu {
                label,
                rows,
                access,
            } => submenu_row(ui, label, *access, rows),
        };
        choice = choice.or(chosen);
    }
    choice
}

fn command_row(ui: &mut Ui, row: &CommandRow) -> Option<MenuChoice> {
    let availability = row.availability;
    if availability == CommandAvailability::Hidden {
        return None;
    }
    let label = row.label.as_ref();
    let enabled = availability.is_available();
    let row_height = ui.spacing().interact_size.y.max(MENU_ROW_HEIGHT);
    // A greyed row is still a live widget: it takes the focus, so the keys
    // walk every row a reader can see and the row can say why it is grey.
    // Choosing it does nothing.
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), row_height), Sense::click());
    let access_key = row
        .access
        .filter(|_| access_keys_apply_here(ui.ctx()))
        .map(String::from);
    response.widget_info(|| match row.checked {
        Some(checked) => egui::WidgetInfo::selected(
            if row.radio {
                egui::WidgetType::RadioButton
            } else {
                egui::WidgetType::Checkbox
            },
            enabled,
            checked,
            label,
        ),
        None => egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label),
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        match row.checked {
            Some(checked) => {
                node.set_role(if row.radio {
                    egui::accesskit::Role::MenuItemRadio
                } else {
                    egui::accesskit::Role::MenuItemCheckBox
                });
                node.set_toggled(checked.into());
            }
            None => node.set_role(egui::accesskit::Role::MenuItem),
        }
        node.set_label(label);
        if let CommandAvailability::Disabled(reason) = availability {
            node.set_description(reason);
        }
        if enabled && !row.shortcut.is_empty() {
            node.set_keyboard_shortcut(row.shortcut.as_str());
        }
        if let Some(access) = access_key {
            node.set_access_key(access);
        }
    });
    record_menu_row(
        ui.ctx(),
        &response,
        label,
        row.access,
        if enabled {
            RowActivation::Choose(MenuChoice::for_row(row))
        } else {
            RowActivation::Greyed
        },
    );

    // The pointer lights only a row it can choose; the keyboard's focus
    // lights any row, so the reader sees where it is.
    let highlighted = response.has_focus() || (enabled && response.hovered());
    paint_menu_row(
        ui,
        rect,
        highlighted,
        enabled,
        match row.checked {
            Some(checked) if row.radio => MenuRowLead::Radio(checked),
            Some(checked) => MenuRowLead::Check(checked),
            None => row.icon.map_or(MenuRowLead::Blank, MenuRowLead::Icon),
        },
        label,
        row.access,
        MenuRowTrailing::Shortcut(&row.shortcut),
    );
    theme::paint_focus_ring_outset(ui, &response, rect);

    // The reason a greyed row gives shows for the keyboard's focus and a
    // tap as well as for a resting pointer.
    if let CommandAvailability::Disabled(reason) = availability {
        crate::ui::widgets::say_menu_row_reason(&response, reason_sentence(reason));
    }
    if enabled && response.clicked() {
        ui.close();
        return Some(MenuChoice::for_row(row));
    }
    None
}

/// A greyed row's reason as its tooltip reads it: a sentence. A greyed
/// button that gives a command's reason says it the same way.
pub fn reason_sentence(reason: &str) -> String {
    let mut characters = reason.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// The identity of the submenu row labelled `label`.
pub fn submenu_row_id(label: &str) -> Id {
    Id::new(("workbench.title_menu.submenu", label))
}

/// Why a submenu of `rows` offers nothing to choose: the first of its
/// greyed rows' reasons when every row it shows is greyed, `None` when one
/// can be chosen.
fn submenu_greyed_reason(rows: &[MenuRow]) -> Option<&'static str> {
    let mut reason = None;
    for row in visible_rows(rows) {
        match row {
            MenuRow::Command(row) => match row.availability {
                CommandAvailability::Disabled(why) => {
                    reason.get_or_insert(why);
                }
                CommandAvailability::Available | CommandAvailability::Hidden => return None,
            },
            MenuRow::Submenu { rows, .. } => {
                let why = submenu_greyed_reason(rows)?;
                reason.get_or_insert(why);
            }
            MenuRow::Separator => {}
        }
    }
    reason
}

/// A submenu's row, and the submenu it opens, drawing `rows`.
///
/// The submenu's rows are recorded apart from the enclosing menu's, so that
/// menu's arrow keys step over the row rather than into its children. Right
/// arrow, Enter or Space, or its access key, opens it with its first row
/// focused; Left arrow or Escape closes it back onto the row. A submenu whose
/// every row is greyed greys too, as a menu button over nothing to choose
/// does: it takes the focus and says why, and opens nothing.
fn submenu_row(
    ui: &mut Ui,
    label: &'static str,
    access: Option<char>,
    rows: &[MenuRow],
) -> Option<MenuChoice> {
    let row_height = ui.spacing().interact_size.y.max(MENU_ROW_HEIGHT);
    let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), row_height));
    let row_id = submenu_row_id(label);
    let response = ui.interact(rect, row_id, Sense::click());
    let submenu_id = SubMenu::id_from_widget_id(response.id);
    let parent_menu = MenuState::from_ui(ui, |_, stack| stack.id);
    let focus_first_id = row_id.with("focus_first");
    let greyed = submenu_greyed_reason(rows);
    let enabled = greyed.is_none();

    if response.has_focus() {
        claim_menu_keys(ui.ctx(), response.id);
    }
    // Its access key, typed in the menu, asked for it last pass.
    let open_requested = ui
        .data_mut(|data| data.remove_temp::<bool>(row_id.with(SUBMENU_OPEN_REQUEST)))
        .is_some();
    let opened_by_key = enabled
        && response.has_focus()
        && (open_requested
            || ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowRight)));
    if opened_by_key {
        // Marked shown as well as opened, or the menu would drop an open
        // item it has never drawn.
        MenuState::from_id(ui.ctx(), parent_menu, |state| {
            state.open_item = Some(submenu_id);
        });
        MenuState::mark_shown(ui.ctx(), submenu_id);
    }
    if opened_by_key || (response.clicked() && !response.clicked_by(PointerButton::Primary)) {
        ui.data_mut(|data| data.insert_temp(focus_first_id, true));
    }

    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    record_menu_row(
        ui.ctx(),
        &response,
        label,
        access,
        if enabled {
            RowActivation::OpenSubmenu
        } else {
            RowActivation::Greyed
        },
    );
    let is_open = MenuState::from_id(ui.ctx(), parent_menu, |state| {
        state.open_item == Some(submenu_id)
    });
    paint_menu_row(
        ui,
        rect,
        response.has_focus() || (enabled && (is_open || response.hovered())),
        enabled,
        MenuRowLead::Blank,
        label,
        access,
        MenuRowTrailing::Submenu,
    );
    theme::paint_focus_ring_outset(ui, &response, rect);

    let access_key = access
        .filter(|_| access_keys_apply_here(ui.ctx()))
        .map(String::from);
    if let Some(reason) = greyed {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::MenuItem);
            node.set_label(label);
            node.set_description(reason);
            if let Some(access_key) = access_key {
                node.set_access_key(access_key);
            }
        });
        crate::ui::widgets::say_menu_row_reason(&response, reason_sentence(reason));
        return None;
    }
    let shown = SubMenu::new().show(ui, &response, |ui| {
        configure_menu_popup(ui, rows);
        ui.ctx().accesskit_node_builder(submenu_id, |node| {
            node.set_role(egui::accesskit::Role::Menu);
            node.set_label(label);
        });
        let focus_first = ui.data_mut(|data| data.remove_temp::<bool>(focus_first_id));
        let ctx = ui.ctx().clone();
        let mut choice = None;
        let recorded = render_nested_menu_rows(
            &ctx,
            focus_first.is_some().then_some(InitialMenuFocus::First),
            || choice = show_scrolled_menu_rows(ui, row_id, rows),
        );
        let typed =
            handle_submenu_keyboard(&ctx, parent_menu, submenu_id, &response, &recorded.rows);
        if typed.is_some() {
            ui.close();
        }
        choice.or(typed)
    });
    if shown.is_none() {
        ui.data_mut(|data| data.remove_temp::<bool>(focus_first_id));
    }
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::MenuItem);
        node.set_label(label);
        node.set_expanded(shown.is_some());
        if shown.is_some() {
            node.set_controls([submenu_id.accesskit_id()]);
        } else {
            node.clear_controls();
        }
        if let Some(access_key) = access_key {
            node.set_access_key(access_key);
        }
    });
    shown.and_then(|shown| shown.inner)
}

/// The height `rows` take in an open menu whose rows `ui` sizes.
pub(super) fn menu_rows_height(ui: &Ui, rows: &[MenuRow]) -> f32 {
    let row_height = ui.spacing().interact_size.y.max(MENU_ROW_HEIGHT);
    visible_rows(rows)
        .into_iter()
        .map(|row| match row {
            MenuRow::Separator => tokens::MENU_SEPARATOR_HEIGHT,
            MenuRow::Command(_) | MenuRow::Submenu { .. } => row_height,
        })
        .sum()
}

/// A menu's content width: as wide as its longest row needs, within the
/// narrowest and widest a menu is.
pub(super) fn menu_rows_width(ui: &Ui, rows: &[MenuRow]) -> f32 {
    menu_rows_fit(ui, rows).clamp(MENU_CONTENT_WIDTH, MENU_MAX_CONTENT_WIDTH)
}

/// The content width the longest of `rows` needs for its label, with its
/// key or chevron, to be painted whole.
pub fn menu_rows_fit(ui: &Ui, rows: &[MenuRow]) -> f32 {
    let label_font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let shortcut_font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let measure = |text: &str, font: &egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    rows.iter()
        .filter_map(|row| match row {
            MenuRow::Command(row) if row.availability != CommandAvailability::Hidden => {
                let keys = if row.shortcut.is_empty() {
                    0.0
                } else {
                    measure(&row.shortcut, &shortcut_font) + 7.0
                };
                Some(measure(&row.label, &label_font) + keys)
            }
            MenuRow::Submenu { label, .. } => Some(measure(label, &label_font) + 12.0 + 7.0),
            MenuRow::Command(_) | MenuRow::Separator => None,
        })
        .map(|content| (31.0 + content + 7.0 + 1.0).ceil())
        .fold(0.0, f32::max)
}

/// Render `rows` as a menu of their own: what they record is kept apart from
/// the enclosing menu's records, which resume afterwards.
fn render_nested_menu_rows(
    ctx: &Context,
    initial_focus: Option<InitialMenuFocus>,
    rows: impl FnOnce(),
) -> MenuRenderState {
    let id = Id::new(MENU_RENDER_STATE_ID);
    let enclosing = ctx.data_mut(|data| data.remove_temp::<MenuRenderState>(id));
    ctx.data_mut(|data| {
        data.insert_temp(
            id,
            MenuRenderState {
                initial_focus,
                ..MenuRenderState::default()
            },
        );
    });
    rows();
    let nested = finish_menu_render(ctx);
    if let Some(enclosing) = enclosing {
        ctx.data_mut(|data| data.insert_temp(id, enclosing));
    }
    nested
}

/// Keys inside an open submenu, while one of its rows has the focus.
/// Returns the row its access key chose.
fn handle_submenu_keyboard(
    ctx: &Context,
    parent_menu: Id,
    submenu_id: Id,
    row: &Response,
    rows: &[MenuRowRecord],
) -> Option<MenuChoice> {
    let focused = ctx.memory(|memory| memory.focused());
    let focused_index = focused.and_then(|id| rows.iter().position(|row| row.id == id))?;
    claim_menu_keys(ctx, rows[focused_index].id);
    if ctx.input_mut(|input| {
        input.consume_key(Modifiers::NONE, Key::ArrowLeft)
            || input.consume_key(Modifiers::NONE, Key::Escape)
    }) {
        MenuState::from_id(ctx, parent_menu, |state| {
            if state.open_item == Some(submenu_id) {
                state.open_item = None;
            }
        });
        row.request_focus();
        return None;
    }
    if step_menu_row_focus(ctx, rows, Some(focused_index)) {
        return None;
    }
    let typed = take_row_access(ctx, rows, Some(focused_index));
    if typed.is_none() {
        typeahead_menu_row_focus(ctx, rows, focused_index);
    }
    hold_access_letters(ctx);
    typed.flatten()
}
