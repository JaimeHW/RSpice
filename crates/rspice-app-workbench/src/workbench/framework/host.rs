//! Contribution points: the places a container leaves to whoever owns what is
//! drawn there, and the host that answers for them.
//!
//! A container draws its own frame — a heading, a filter field, a scroll area
//! — and hands the `Ui` it is drawing in to the host at the point where an
//! owner's content goes. The host resolves the point to its owner, so the
//! container names no owner, and the owner draws in that same `Ui`: no scope,
//! id or scroll area comes between them, so egui ids and the memory keyed by
//! them stay where they were.
//!
//! What a container draws around a point can depend on the owner's own state,
//! such as the heading of the page that is showing. The container asks the
//! host for it and keeps drawing it. Where an owner supplies data rather than
//! drawing — a tab list, a title, a badge, a status cell — the container asks
//! the host for that data and keeps measuring and painting it.
//!
//! A point is keyed by the host's own types, which this module does not name:
//! it names nothing of the workbench it frames.
//!
//! A container that offers commands — a menu, the palette, a toolbar button,
//! a navigation sheet — holds each by its key and asks the host what the
//! command is called, whether it can run, and to run it. The menus it draws
//! are the host's tables, handed over the same way.

use std::borrow::Cow;
use std::fmt;

use egui::Ui;
use egui::os::OperatingSystem;
use rspice_ui_kit::panels::WorkbenchIcon;

use super::command_registry::{CommandAvailability, Registry};
use crate::state::command_catalog::{CommandKey, CommandPlatform};
use crate::ui::icons::Icon;
use crate::ui::widgets::{NotificationAction, Problem};

/// Where a command's row is on the menu bar, by the names a reader sees: the
/// menu, then the submenu the row sits in, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuPlace {
    pub menu: &'static str,
    pub submenu: Option<&'static str>,
}

/// The path a reader follows to the row: "Design › Place".
impl fmt::Display for MenuPlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.menu)?;
        if let Some(submenu) = self.submenu {
            write!(f, " \u{203a} {submenu}")?;
        }
        Ok(())
    }
}

/// A place in the workbench a container leaves to an owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point<W, S, L> {
    /// The stage of a workspace: the surface the current route opens, or else
    /// the workspace's own page.
    Surface(W),
    /// A workspace's navigator, below the heading and filter field the
    /// container draws for it.
    Navigator(W),
    /// The inspector's body, inside the scroll area the container keeps.
    Inspector(InspectorScope<W>),
    /// A slot of the context toolbar, drawn to the chrome metrics the shell
    /// resolved for the frame.
    Toolbar(ToolbarSlot<W, S>, L),
    /// The title bar's live-session presence, in the trailing actions the
    /// bar lays out right to left, before its search button; touch-sized
    /// while `large_targets`.
    Presence { large_targets: bool },
    /// Whom the window follows in the live session, at the start of the status
    /// bar and as high as it.
    Followed,
}

/// A few words beside the project's name in the title bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleNote {
    pub words: String,
    /// The person has to do something about it.
    pub warns: bool,
    /// When the words are different ones, although nothing happened by then.
    pub changes_in: Option<std::time::Duration>,
}

/// Which inspector section answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorScope<W> {
    /// A section that answers in whatever workspace is showing. While it
    /// applies it comes before every workspace's own section.
    AnyWorkspace,
    /// The workspace's own section.
    Workspace(W),
    /// The section that inspects the workspace's document itself, which the
    /// workspace's own section hands its `Ui` to while nothing in the
    /// document is selected.
    Document(W),
}

/// A slot of the context toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarSlot<W, S> {
    /// The lane between the document tools and the trailing group, which
    /// scrolls when its tools overflow it.
    Tools(ToolbarScope<W, S>),
    /// The trailing group's controls before the inspector toggle, while the
    /// container shows the simulation context.
    Trailing,
}

/// Whose tools the toolbar's lane shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarScope<W, S> {
    /// No project is open.
    NoProject,
    /// The current route opens a surface that brings tools of its own, in
    /// place of its workspace's.
    Surface(S),
    /// The workspace's own tools.
    Workspace(W),
}

/// What the navigator container draws around a workspace's navigator.
#[derive(Clone, Debug)]
pub struct NavigatorSection {
    /// The panel heading.
    pub title: std::borrow::Cow<'static, str>,
    /// What the container's filter field shows while it is empty.
    pub placeholder: std::borrow::Cow<'static, str>,
    /// Whether the container draws the filter field above the navigator. A
    /// navigator that filters by facets of its own draws its own.
    pub container_draws_search: bool,
    /// Set when the container scrolls the section: given the panel's height,
    /// whether the section needs more, so the scroll bar stays showing.
    pub pins_scroll_bar: Option<fn(f32) -> bool>,
    /// How many things the navigator lists, muted after the heading.
    pub count: Option<String>,
    /// The one command the heading offers, at its right edge.
    pub action: Option<NavigatorAction>,
}

/// A command a navigator's heading offers as an icon button at its right
/// edge, greyed with the command's reason while it cannot run.
#[derive(Clone, Copy, Debug)]
pub struct NavigatorAction {
    /// The command a press raises.
    pub command: CommandKey,
    pub icon: WorkbenchIcon,
    /// What the button's hover names it.
    pub label: &'static str,
}

/// What a workspace's owner furnishes its activity-rail button with.
pub struct RailEntry<H: ?Sized> {
    /// The count the button's badge shows, given whether the workspace is the
    /// one showing.
    pub badge: Option<fn(&H, bool) -> usize>,
    /// Run on every frame the workspace shows, and when its button is pressed.
    pub on_visible: Option<fn(&mut H)>,
}

/// Which end of the status bar a cell sits at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusZone {
    /// Laid out from the left edge.
    Leading,
    /// Laid out from the right edge inward.
    Trailing,
}

/// What a status cell reports. The bar lays a cell out by what it reports:
/// the dense metadata gives way on a narrow bar, and the prompt takes only the
/// room the other cells leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKey {
    /// The answer to the reader's last gesture.
    Prompt,
    /// What the checks found.
    Checks,
    /// Where the reader is in what the workspace shows.
    Context,
    /// What is selected.
    Selection,
    /// The page a multi-sheet drawing is open at.
    Page,
    /// The magnification of the canvas or plot showing.
    Zoom,
    /// What the simulation engine is doing.
    Engine,
    /// Where the application runs.
    Platform,
    /// How far a save has copied the results it keeps beside its file.
    Saving,
    /// How far the Results work run beside the window got: a pack being
    /// written or opened, or the checks of kept results.
    ResultsWork,
    /// A file being imported beside the window.
    Importing,
    /// How far a page on its way to the web is.
    Publishing,
    /// How the file in front is read: the dialect of a deck.
    Dialect,
}

/// The mark in front of a status cell's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusMark {
    None,
    /// A warning or a failure the reader has to notice.
    Problem(Problem),
    /// A run in progress: the bar's one live indicator.
    Live,
    Processor,
}

/// How a status cell answers the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusControl {
    /// It only states.
    Label,
    /// It is a button.
    Button,
    /// It stays a button while it cannot act, drawn disabled.
    Guarded { enabled: bool },
    /// It opens the menu its cell lists, below a chevron.
    Menu,
}

/// What a status cell shows on a frame.
pub struct StatusText<'a> {
    pub text: Cow<'a, str>,
    pub mark: StatusMark,
    pub control: StatusControl,
    /// The tooltip. Over a guarded cell that cannot act it says why.
    pub hover: Option<Cow<'a, str>>,
    /// How many of the first characters of `text` it keeps when the bar is
    /// short of room and it gives up its detail: `Desktop` of `Desktop · 28
    /// threads`. `None` for a cell that has no detail to give up.
    pub short: Option<usize>,
}

impl<'a> StatusText<'a> {
    /// A cell that only states `text`.
    pub fn label(text: impl Into<Cow<'a, str>>) -> Self {
        Self {
            text: text.into(),
            mark: StatusMark::None,
            control: StatusControl::Label,
            hover: None,
            short: None,
        }
    }
}

/// What shows the menu a status cell opens: given the host, the frame's
/// readings, the bar's `Ui` and the cell's response, it opens its own popup
/// under the cell.
pub type StatusMenu<H> = fn(&mut H, &<H as Host>::StatusFrame, &mut Ui, &egui::Response);

/// A status cell, as the host lists it.
pub struct StatusCell<H: Host + ?Sized> {
    /// What the cell reports.
    pub key: StatusKey,
    /// The end of the bar it sits at.
    pub zone: StatusZone,
    /// Its place in the zone, counted from the zone's own edge.
    pub order: usize,
    /// The one workspace it reports in, or `None` for every workspace.
    pub workspace: Option<H::WorkspaceKey>,
    /// What it shows this frame, or `None` to leave its place to the next
    /// cell listed for it. A cell only reads; what changes on a frame is
    /// worked out once, into the frame value.
    pub content: for<'a> fn(&H, &'a H::StatusFrame) -> Option<StatusText<'a>>,
    /// What pressing it does.
    pub activate: Option<fn(&mut H, &H::StatusFrame)>,
    /// Show the menu pressing it opens, under the cell's response, while
    /// what it shows is a [`StatusControl::Menu`]. The cell opens its own
    /// popup, so it sizes the menu to its rows; the `Ui` is the bar's.
    pub menu: Option<StatusMenu<H>>,
}

/// The shell's side of the contribution points.
pub trait Host: 'static {
    /// The workspaces a point is keyed by.
    type WorkspaceKey: Copy + PartialEq + 'static;
    /// The routes whose surface brings tools of its own.
    type SurfaceKey: Copy;
    /// The chrome metrics the shell resolves for a frame.
    type Layout;
    /// What the status cells read in common on a frame.
    type StatusFrame: 'static;
    /// A menu the title bar offers by name.
    type Menu: Copy;
    /// One entry of a menu, as the host writes its menus down.
    type MenuEntry: 'static;

    /// Draw, in `ui`, what the owner of `point` contributes there.
    fn contribute(
        &mut self,
        point: Point<Self::WorkspaceKey, Self::SurfaceKey, Self::Layout>,
        ui: &mut Ui,
    );

    /// What the navigator container draws around `workspace`'s navigator.
    fn navigator_section(&self, workspace: Self::WorkspaceKey) -> NavigatorSection;

    /// The inspector section that answers while `workspace` is showing.
    fn inspector_scope(&self, workspace: Self::WorkspaceKey) -> InspectorScope<Self::WorkspaceKey>;

    /// The heading the inspector container draws above the section `scope`.
    fn inspector_title(&self, scope: InspectorScope<Self::WorkspaceKey>) -> String;

    /// What kind of thing the section `scope` states, muted at the
    /// heading's trailing edge: `Specification`, `Monte Carlo trial`. `None`
    /// where the title says it already.
    fn inspector_kind(&self, _scope: InspectorScope<Self::WorkspaceKey>) -> Option<String> {
        None
    }

    /// Commit what the inspector section `scope` holds typed and not yet
    /// committed, because another section shows in its place.
    fn commit_inspector_section(
        &mut self,
        scope: InspectorScope<Self::WorkspaceKey>,
        ctx: &egui::Context,
    );

    /// Whose tools the toolbar's lane shows while `workspace` is showing.
    fn toolbar_scope(
        &self,
        workspace: Self::WorkspaceKey,
    ) -> ToolbarScope<Self::WorkspaceKey, Self::SurfaceKey>;

    /// What the title bar names while `workspace` shows an open project.
    fn title_cell(&self, workspace: Self::WorkspaceKey) -> String;

    /// What the title bar says beside the project's name of its last Save.
    /// `None` while there is nothing to say.
    fn title_note(&self) -> Option<TitleNote> {
        None
    }

    /// Open what the person asked for who pressed [`Self::title_note`].
    fn open_title_note(&mut self) {}

    /// Whom the title bar's account button names: the signed-in account, or
    /// `None` for no one.
    fn account_holder(&self) -> Option<String>;

    /// What `workspace`'s owner furnishes its activity-rail button with.
    fn rail_entry(&self, workspace: Self::WorkspaceKey) -> RailEntry<Self>;

    /// What the status cells read in common this frame, worked out before
    /// any of them is asked: what a frame changes, such as a prompt that
    /// expires, changes here.
    fn status_frame(&mut self, ctx: &egui::Context) -> Self::StatusFrame;

    /// Every status cell, in the order each zone's places are offered.
    fn status_cells(&self) -> &'static [StatusCell<Self>];

    /// Every command the host registers, in the order it lists them.
    fn command_registry(&self) -> &'static Registry;

    /// Whether the command `key` names can run here, and why not.
    fn availability(&self, key: CommandKey) -> CommandAvailability;

    /// Whether the command `key` names would run if raised now.
    fn is_enabled(&self, key: CommandKey) -> bool;

    /// Whether the state the command `key` names switches is on; `None` for
    /// a command that switches none.
    fn checked(&self, key: CommandKey) -> Option<bool>;

    /// What the command `key` names is called.
    fn label(&self, key: CommandKey) -> &'static str;

    /// What a menu row of the command `key` names reads right now: its label,
    /// or a label that names what it would act on, such as the step Undo
    /// would take back.
    fn menu_label(&self, key: CommandKey) -> std::borrow::Cow<'static, str> {
        self.label(key).into()
    }

    /// The keys the reader's profile binds the command `key` names to on
    /// `platform`, written as `os` writes them; empty for none.
    fn shortcut_label(
        &self,
        key: CommandKey,
        platform: CommandPlatform,
        os: OperatingSystem,
    ) -> String;

    /// Carry out the command `key` names, behind the prologue every command
    /// goes through. A key no command answers to does nothing.
    fn execute(&mut self, key: CommandKey);

    /// The icon a menu row of the command `key` names wears: the one its
    /// toolbar button wears, for a command that has a button.
    fn command_icon(&self, key: CommandKey) -> Option<WorkbenchIcon>;

    /// The glyph the palette gives the command `key` names, where it has
    /// one of its own rather than its scope's.
    fn palette_icon(&self, key: CommandKey) -> Option<Icon>;

    /// Where the menu bar has the command `key` names: the menu its first
    /// row is in and the submenu that row sits in, if any. `None` for a
    /// command no menu lists.
    fn menu_place(&self, key: CommandKey) -> Option<MenuPlace>;

    /// The command that opens `workspace`.
    fn open_workspace(&self, workspace: Self::WorkspaceKey) -> CommandKey;

    /// What the application menu `menu` holds.
    fn menu_entries(&self, menu: Self::Menu) -> &'static [Self::MenuEntry];

    /// What the compact layout's one Menu button holds.
    fn compact_menu(&self) -> &'static [Self::MenuEntry];

    /// What the RSpice menu holds: the application menu the brand opens at
    /// the bar's left on the macOS desktop.
    fn application_menu(&self) -> &'static [Self::MenuEntry];

    /// What the source editor's right-click menu holds.
    fn source_editor_menu(&self) -> &'static [Self::MenuEntry];

    /// Whether the commands the host offers hold together: the registry's
    /// own check, with every key its menus and the framework name a command
    /// by.
    fn validate_commands(&self) -> Result<(), String>;

    /// Carry out what a notification's action asks: open its run in
    /// Results, or show its line in the console.
    fn perform_notification_action(&mut self, action: NotificationAction);

    /// Open the log of the run numbered `run_sequence`.
    fn open_run_log(&mut self, run_sequence: u64);

    /// An edit changed what a run is checked against: drop every run
    /// prepared or checked before it.
    fn simulation_input_changed(&mut self);
}

/// The shell's side of the Problems page, answered over the session the page
/// is handed.
pub trait ProblemsHost {
    /// Apply the quick fix the page offers for `finding`: the sentence to
    /// prompt, whether it applied or why it did not, or nothing when a fix
    /// that asks for a file was not given one.
    fn apply_quick_fix(&mut self, finding: uuid::Uuid) -> Result<String, String>;
}

/// The shell's side of the document bar, answered over the session the bar
/// and its commands are handed.
pub trait DocumentHost {
    /// The workspaces documents belong to.
    type WorkspaceKey;
    /// What names a document.
    type DocumentId;
    /// A document as its tab shows it.
    type Document;

    /// The documents `workspace` offers as tabs, its root first.
    fn workspace_documents(&self, workspace: Self::WorkspaceKey) -> Vec<Self::Document>;

    /// The document `workspace`'s own page shows, which outranks the window's
    /// record of the active document.
    fn page_document(&self, workspace: Self::WorkspaceKey) -> Option<Self::DocumentId>;

    /// Bring `document` forward in its owner; whether it now shows.
    fn activate_owned_document(&mut self, document: &Self::DocumentId) -> bool;

    /// What `document`'s owner does as its tab closes: `Some` with whether it
    /// closed, when the owner closes the document itself; `None` when the bar
    /// is to close the tab.
    fn close_owned_document(&mut self, document: &Self::DocumentId) -> Option<bool>;

    /// Apply the edit the inspector still holds before a document closes
    /// under it. Returns false when the edit was refused, which the host has
    /// said; the document then stays.
    fn commit_pending_edit(&mut self) -> bool;
}
