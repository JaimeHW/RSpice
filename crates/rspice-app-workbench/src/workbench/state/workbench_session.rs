//! The workbench's own session: the route and its history, the docks and
//! their layout per workspace, the documents each workspace shows, and the
//! transient state of the workbench's parts — the palette, its dialogs, the
//! drawers and the requests they raise.
//!
//! None of it is engineering data. The session wire in
//! `app_state::session::wire` names every field it keeps.

use std::collections::{HashMap, HashSet};

use egui::Id;
use rspice_app_state::workbench::preferences::WorkspacePreset;
use rspice_app_state::workbench::workspace::Workspace;
use serde::{Deserialize, Serialize};

use super::console_views::{ConsoleView, InlineEdit};
use super::navigator_tree::NavigatorTrees;
use super::problems_view::ProblemsView;
use super::retired_documents;
use crate::workbench::localization::{MessageCatalog, UiTextLocale};
#[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
use crate::workbench::routing::navigation::BrowserHistoryEffect;
use crate::workbench::routing::navigation::{
    RouteTransition, RouteTransitionSource, SurfaceNavigation,
};
use crate::workbench::routing::surface_catalog::SurfaceId;
use crate::workbench::routing::surface_route::SurfaceRoute;

/// Device-local dock composition retained independently for each workspace.
/// Engineering documents and project state never enter this presentation
/// snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceLayoutState {
    pub navigator_visible: bool,
    pub inspector_visible: bool,
    pub console_visible: bool,
    pub navigator_width: f32,
    pub navigator_width_custom: bool,
    pub inspector_width: f32,
    pub inspector_width_custom: bool,
    pub console_height: f32,
    /// True once the reader set the dock's height.
    pub console_height_custom: bool,
}

impl Default for WorkspaceLayoutState {
    fn default() -> Self {
        Self {
            navigator_visible: true,
            inspector_visible: true,
            console_visible: false,
            navigator_width: default_navigator_width(),
            navigator_width_custom: false,
            inspector_width: default_inspector_width(),
            inspector_width_custom: false,
            console_height: default_console_height(),
            console_height_custom: false,
        }
    }
}

impl WorkspaceLayoutState {
    #[must_use]
    pub fn for_preset(preset: WorkspacePreset) -> Self {
        let mut layout = Self::default();
        match preset {
            WorkspacePreset::Engineering => {}
            WorkspacePreset::Canvas => {
                layout.navigator_visible = false;
                layout.inspector_visible = false;
            }
            WorkspacePreset::Diagnostics => {
                layout.console_visible = true;
                layout.console_height = 260.0;
            }
        }
        layout
    }
}

/// Stable identity of one document presentation in the canonical workspaces.
///
/// These IDs point only at authoritative project objects. Closing a tab
/// removes its presentation from the local session; it never deletes the
/// cell view, configured analysis, or immutable result dataset behind it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkspaceDocumentId {
    Project,
    CellView(crate::state::CellViewRef),
    SimulationPlan,
    ResultDataset(crate::product::DatasetId),
    VisualizationDocument(crate::product::ResultDocumentId),
    Verification,
    Models,
    NetlistGenerated(crate::state::NetlistDocumentId),
    NetlistOwned(crate::state::NetlistDocumentId),
    NetlistDependency {
        root: crate::state::NetlistDocumentId,
        logical_identity: String,
    },
    NetlistComparison,
    /// The text run `run` executed: for `point` of a sweep, or the deck a
    /// manual run read when `point` is `None`. Read-only, kept with the run.
    NetlistRunInput {
        run: u64,
        point: Option<usize>,
    },
    /// The deck's own tab, when the Netlist workspace has no other document
    /// to list.
    NetlistSource,
}

impl WorkspaceDocumentId {
    pub const fn workspace(&self) -> Workspace {
        match self {
            Self::Project => Workspace::Project,
            Self::CellView(_) => Workspace::Design,
            Self::SimulationPlan => Workspace::Simulate,
            Self::ResultDataset(_) | Self::VisualizationDocument(_) => Workspace::Results,
            Self::Verification => Workspace::Verify,
            Self::Models => Workspace::Models,
            Self::NetlistGenerated(_)
            | Self::NetlistOwned(_)
            | Self::NetlistDependency { .. }
            | Self::NetlistComparison
            | Self::NetlistRunInput { .. }
            | Self::NetlistSource => Workspace::Netlist,
        }
    }

    /// Whether the document's tab stays while its workspace is open, first
    /// on its strip: the run the data browser picked for Results.
    pub const fn is_pinned(&self) -> bool {
        matches!(self, Self::ResultDataset(_))
    }

    /// Whether the document cannot be edited and its tab carries a padlock:
    /// the generated netlist, written from the design.
    pub const fn reads_only(&self) -> bool {
        matches!(self, Self::NetlistGenerated(_))
    }

    /// Whether the document's tab closes though it is first on its strip:
    /// every tab of the Netlist page does, which stands with none open.
    pub const fn closes_when_first(&self) -> bool {
        matches!(self.workspace(), Workspace::Netlist)
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceDocument {
    pub id: WorkspaceDocumentId,
    /// The library a cell comes from, named before it when a cell of that
    /// name is open from another library too. A tab cut short gives it up
    /// before the name.
    pub library: Option<String>,
    /// What the document is called: its cell, file, run or title.
    pub name: String,
    /// The kind of document it is, "schematic" or "symbol", when its name
    /// does not say. A tab cut short keeps it whole.
    pub kind: Option<String>,
    pub dirty: bool,
    /// Whether what the document shows is current, which its tab marks in
    /// the padlock's place when it is not.
    pub standing: DocumentStanding,
}

/// Whether what a document shows is current: a built document can show its
/// last good build while the newest cannot be made, or while a build to
/// replace it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DocumentStanding {
    /// It shows what it should, and its tab has nothing to add.
    #[default]
    Current,
    /// It shows the last build that worked because the newest cannot be
    /// made. Its tab wears a warning mark, and says why when hovered.
    Kept { why: String },
    /// A build to replace what it shows is under way. Its tab wears a quiet
    /// busy mark, and says so when hovered.
    Updating { why: String },
}

impl DocumentStanding {
    /// What its tab says when the pointer rests on it, when it is not
    /// current.
    pub fn why(&self) -> Option<&str> {
        match self {
            Self::Current => None,
            Self::Kept { why } | Self::Updating { why } => Some(why),
        }
    }
}

impl WorkspaceDocument {
    /// What its tab and the window list call it: its library and name,
    /// then its kind after a middle dot, "vendor/filter · symbol".
    pub fn label(&self) -> String {
        let name = match &self.library {
            Some(library) => format!("{library}/{}", self.name),
            None => self.name.clone(),
        };
        match &self.kind {
            Some(kind) => format!("{name} \u{b7} {kind}"),
            None => name,
        }
    }
}

/// Device-local open-document session. Engineering content continues to live
/// in its owning project models; this registry retains only active/closed tab
/// presentation state for each workspace.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceDocumentRegistry {
    // Read through `retired_documents`: this registry is where a retired
    // document identity is most likely to be sitting, because activating one
    // wrote it here.
    #[serde(
        default,
        deserialize_with = "retired_documents::deserialize_active_map"
    )]
    active: HashMap<Workspace, WorkspaceDocumentId>,
    #[serde(default, deserialize_with = "retired_documents::deserialize_set")]
    closed: HashSet<WorkspaceDocumentId>,
}

impl WorkspaceDocumentRegistry {
    pub fn active(&self, workspace: Workspace) -> Option<&WorkspaceDocumentId> {
        self.active.get(&workspace)
    }

    pub fn activate(&mut self, document: WorkspaceDocumentId) {
        let workspace = document.workspace();
        self.closed.remove(&document);
        self.active.insert(workspace, document);
    }

    pub fn close(&mut self, document: &WorkspaceDocumentId) {
        self.closed.insert(document.clone());
        if self.active.get(&document.workspace()) == Some(document) {
            self.active.remove(&document.workspace());
        }
    }

    pub fn is_closed(&self, document: &WorkspaceDocumentId) -> bool {
        self.closed.contains(document)
    }

    pub fn retain_available(
        &mut self,
        workspace: Workspace,
        available: impl IntoIterator<Item = WorkspaceDocumentId>,
    ) {
        let available = available.into_iter().collect::<HashSet<_>>();
        self.closed
            .retain(|document| document.workspace() != workspace || available.contains(document));
        if self
            .active
            .get(&workspace)
            .is_some_and(|document| !available.contains(document))
        {
            self.active.remove(&workspace);
        }
    }
}

/// Width class used by layout composition.  Breakpoints are based on task
/// density rather than an assumed device or operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidthClass {
    Phone,
    Tablet,
    Desktop,
    Wide,
}

impl WidthClass {
    pub const fn for_width(width: f32) -> Self {
        if width <= 560.0 {
            Self::Phone
        } else if width <= 820.0 {
            Self::Tablet
        } else if width <= 1260.0 {
            Self::Desktop
        } else {
            Self::Wide
        }
    }

    pub const fn uses_bottom_navigation(self) -> bool {
        matches!(self, Self::Phone | Self::Tablet)
    }

    pub const fn inspector_uses_drawer(self) -> bool {
        !matches!(self, Self::Wide)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Drawer {
    Navigator,
    Inspector,
    Workspaces,
}

/// The page Design's right dock shows: the selection's inspector, or the
/// active test's setup beside the drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DesignDockPage {
    #[default]
    Inspector,
    Setup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ConsolePage {
    /// The retained result's plot, on the pages that author what a run
    /// solves: the drawing, the netlist and the plan. Results draws its plot
    /// as its document and has no such page.
    Plot,
    /// A session stored while the dock had a page of cursor values opens
    /// here: the plot and the details panel read them now.
    #[default]
    #[serde(alias = "Cursors")]
    Console,
    Problems,
    /// What the shown result measures: the measurements its view keeps, the
    /// outputs of the test that made it and the netlist's `.MEAS` results.
    /// Its tab shows while Results is in front; elsewhere Simulate's Outputs
    /// page, the Project overview and Verify's specifications list them.
    Measurements,
    /// The waveform calculator over the shown result. Its tab shows while
    /// Results is in front.
    Calculator,
    /// Every task of every retained run: its state, time and what failed.
    Runs,
    /// What Find references found. Its tab shows only while there is a list.
    References,
}

impl ConsolePage {
    /// The pages the dock always has. Measurements and Calculator join them
    /// while Results is in front, and References while there is a list.
    pub const ALL: [Self; 3] = [Self::Console, Self::Problems, Self::Runs];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Plot => "Plot",
            Self::Console => "Console",
            Self::Problems => "Problems",
            Self::Measurements => "Measurements",
            Self::Calculator => "Calculator",
            Self::Runs => "Runs",
            Self::References => "References",
        }
    }
}

/// Where the retained result's plot stands on the pages that plot under
/// what they author: the dock's Plot page, or a window of its own beside
/// the main window, for a second monitor, as ViVA's graph window and ADS's
/// Data Display stand beside the schematic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlotPlacement {
    #[default]
    Docked,
    Window,
}

/// The plot's placement, and where its own window stood when it was last
/// on screen: kept while the plot is docked, so popping it out again puts
/// the window back on the monitor the reader moved it to.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlotWindow {
    pub placement: PlotPlacement,
    pub bounds: crate::workbench::lifecycle::window_session::ApplicationWindowBounds,
}

/// The workspaces whose own page plots in the dock: the drawing, the netlist
/// and the plan.
const PLOTTING_WORKSPACES: [Workspace; 3] =
    [Workspace::Design, Workspace::Netlist, Workspace::Simulate];

/// The plot window's least content: the band and one strip with its axes.
const PLOT_WINDOW_MIN_SIZE: egui::Vec2 = egui::vec2(360.0, 200.0);
/// How far inside the main window's corner a plot window found on no
/// monitor is put back.
const PLOT_WINDOW_RECOVERY_INSET: f32 = 32.0;

/// Where the plot window's frame and content should be set this frame;
/// `None` leaves the host's window as it stands, so the reader's own moves
/// and resizes are never fought.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotWindowPlacement {
    pub position: Option<egui::Pos2>,
    pub inner_size: Option<egui::Vec2>,
    pub min_inner_size: egui::Vec2,
}

impl PlotWindow {
    /// The plot window's own viewport. It is not an application window: it
    /// takes no documents and is not one of Window's windows.
    #[must_use]
    pub fn viewport_id() -> egui::ViewportId {
        egui::ViewportId::from_hash_of("rspice.plot-window")
    }

    /// Open the window over `rect`, in screen points, where the plot stood
    /// in the dock: the first time only. Once the window has stood
    /// somewhere, it opens there.
    pub fn open_over(&mut self, rect: egui::Rect) {
        if self.bounds.position.is_some() {
            return;
        }
        self.bounds.position = Some([rect.min.x, rect.min.y]);
        self.bounds.inner_size = [
            rect.width().max(PLOT_WINDOW_MIN_SIZE.x),
            rect.height().max(PLOT_WINDOW_MIN_SIZE.y),
        ];
    }

    /// Keep where the window stands, as the host reports it, which is where
    /// and at what size it opens. A window the host finds on no monitor,
    /// its monitor unplugged since the session was kept, goes back onto the
    /// main window's monitor on its next frame.
    pub fn observe(&mut self, info: &egui::ViewportInfo) {
        if self.bounds.record(info) && self.bounds.is_off_screen() {
            self.bounds.recovery_pending = true;
        }
    }

    /// Where to set the window this frame. `opening` when the host has no
    /// such window yet: it opens where it last stood, at its last size. A
    /// window found on no monitor moves inside the corner of `main`, the
    /// main window's frame in screen points. Otherwise nothing is set.
    pub fn placement(&mut self, opening: bool, main: Option<egui::Rect>) -> PlotWindowPlacement {
        let recovered = if self.bounds.recovery_pending {
            self.bounds.recovery_pending = false;
            main.map(|main| main.min + egui::Vec2::splat(PLOT_WINDOW_RECOVERY_INSET))
        } else {
            None
        };
        let stored = opening
            .then(|| {
                self.bounds
                    .position
                    .map(|position| egui::pos2(position[0], position[1]))
            })
            .flatten();
        PlotWindowPlacement {
            position: recovered.or(stored),
            inner_size: opening.then(|| {
                egui::vec2(self.bounds.inner_size[0], self.bounds.inner_size[1])
                    .max(PLOT_WINDOW_MIN_SIZE)
            }),
            min_inner_size: PLOT_WINDOW_MIN_SIZE,
        }
    }
}

/// One task of a retained run: the run, by its stable identity, and the
/// task's place in the run's prepared order (or, for a run prepared with no
/// task list, its result's place).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RunTask {
    pub run: crate::product::RunId,
    pub task: usize,
}

/// Which tasks the Runs page keeps by their state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunTaskFilter {
    #[default]
    All,
    Failed,
    Running,
    Done,
}

impl RunTaskFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Failed, Self::Running, Self::Done];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All states",
            Self::Failed => "Failed",
            Self::Running => "Running",
            Self::Done => "Done",
        }
    }
}

/// The Runs page's reading position.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunsView {
    /// The task the bar's commands act on.
    pub selected: Option<RunTask>,
    pub table: crate::ui::widgets::table::TableState,
    /// Words a task's row must hold to be listed.
    pub filter: String,
    pub state: RunTaskFilter,
}

/// One place Find references found a name.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceReference {
    /// The file, as the reader knows it.
    pub logical_path: String,
    /// In a deck's list, the include the place is in, by its identity in the
    /// deck; none for the deck itself, and in a source bundle's list.
    pub include: Option<String>,
    /// One-based.
    pub line: usize,
    /// One-based, in characters.
    pub column: usize,
    /// The line, as it read.
    pub text: String,
}

/// What a Find references list was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferencesIn {
    /// A project source bundle; its rows' paths are inside it.
    Bundle(crate::state::ProjectSourceId),
    /// An open deck and the files it includes.
    Deck(crate::state::DeckId),
    /// The generated netlist and the files it includes.
    GeneratedNetlist,
}

/// The files of a deck a Find references list was read from, each with its
/// text as it then stood: the deck itself, and each include by its identity
/// in the deck.
pub type ReferenceTexts = Vec<(Option<String>, crate::state::RevisedText)>;

/// What Find references last found, for the References page. A reading
/// position over the source, never persisted.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceReferences {
    pub name: String,
    pub source: ReferencesIn,
    /// The source's revision the rows were read from; for a deck `texts`
    /// says it, file by file.
    pub revision: u64,
    pub texts: ReferenceTexts,
    /// The source has changed since: its owner says so, where the page
    /// cannot read the revision itself.
    pub stale: bool,
    pub rows: Vec<SourceReference>,
    /// The rows are the matches of a search for the text `name`, made by
    /// Find in all files, rather than the uses of a name.
    pub text_matches: bool,
    /// The row the keyboard stands on.
    pub selected: usize,
    /// The table takes the keyboard the next frame it is drawn.
    pub take_focus: bool,
}

impl SourceReferences {
    pub fn new(
        name: String,
        bundle: crate::state::ProjectSourceId,
        revision: u64,
        rows: Vec<SourceReference>,
    ) -> Self {
        Self {
            name,
            source: ReferencesIn::Bundle(bundle),
            revision,
            texts: Vec::new(),
            stale: false,
            rows,
            text_matches: false,
            selected: 0,
            take_focus: true,
        }
    }

    /// The matches Find in all files found for `query` in the files of
    /// `bundle` at `revision`.
    pub fn matches(
        query: String,
        bundle: crate::state::ProjectSourceId,
        revision: u64,
        rows: Vec<SourceReference>,
    ) -> Self {
        Self {
            text_matches: true,
            ..Self::new(query, bundle, revision, rows)
        }
    }

    /// The places the open deck `deck` and its includes write `name`, read
    /// from `texts`.
    pub fn deck(
        name: String,
        deck: crate::state::DeckId,
        texts: ReferenceTexts,
        rows: Vec<SourceReference>,
    ) -> Self {
        Self {
            texts,
            ..Self::netlist(name, ReferencesIn::Deck(deck), 0, rows)
        }
    }

    /// The places the generated netlist writes `name`, read at its
    /// `revision`.
    pub fn generated(name: String, revision: u64, rows: Vec<SourceReference>) -> Self {
        Self::netlist(name, ReferencesIn::GeneratedNetlist, revision, rows)
    }

    fn netlist(
        name: String,
        source: ReferencesIn,
        revision: u64,
        rows: Vec<SourceReference>,
    ) -> Self {
        Self {
            name,
            source,
            revision,
            texts: Vec::new(),
            stale: false,
            rows,
            text_matches: false,
            selected: 0,
            take_focus: true,
        }
    }
}

/// The answer to the gesture just made.
///
/// Feedback, not a record: it is never logged, and the next prompt replaces
/// it. Information is on the status bar, and gone [`StatusPrompt::LIFETIME`]
/// after it was given. A refusal or a failure never stands there: it is said
/// where [`PromptPlace`] has it.
#[derive(Debug, Clone)]
pub struct StatusPrompt {
    pub text: String,
    pub issued: crate::time_compat::Instant,
    pub place: PromptPlace,
}

/// Where a message is said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptPlace {
    /// On the status bar: what was done, or what to do next.
    Bar,
    /// In a notice the shell raises, by what it reports: a warning for a
    /// refusal, a failure for something that went wrong.
    Notice(crate::ui::widgets::Problem),
    /// Beside the pointer, by the surface under it, or in a warning notice
    /// when the pass after `asked` begins and no surface has.
    Pointer { asked: Option<u64> },
    /// Beside the pointer, where the surface under it has said it.
    Said,
}

impl StatusPrompt {
    /// How long information stays on the bar.
    pub const LIFETIME: std::time::Duration = std::time::Duration::from_secs(6);
    /// How soon the same words count as a new answer rather than the same
    /// one restated from a frame loop.
    const REPEAT_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

    /// How much longer information stays on the bar; `None` once it has gone.
    #[must_use]
    pub fn remaining(&self) -> Option<std::time::Duration> {
        Self::LIFETIME
            .checked_sub(self.issued.elapsed())
            .filter(|remaining| !remaining.is_zero())
    }
}

/// The source editor a page shows as its document, as the application's
/// menus, palette and shortcuts address it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveSourceEditor {
    pub id: Id,
    pub editable: bool,
    /// Its language service answers go to definition, find references and
    /// rename for this document.
    pub navigable: bool,
    /// Its language writes block comments, which Toggle block comment puts
    /// in and takes out.
    pub block_comments: bool,
    /// Whether its history, as it was last drawn, has a step to undo: what
    /// Edit > Undo offers for it.
    pub can_undo: bool,
    /// Whether its history has a step to redo.
    pub can_redo: bool,
    /// Whether any of its text was selected as it was last drawn: what Edit
    /// > Cut and Copy act on.
    pub has_selection: bool,
}

/// New workbench session state. Durable layout preferences are kept with the
/// session, through the wire in `app_state::session::wire`, which names every
/// field it keeps; one-frame requests and open drawers are intentionally
/// transient.
#[derive(Debug, Clone)]
pub struct WorkbenchSession {
    pub workspace: Workspace,
    /// Device-local application-window presentations and their exclusive
    /// document ownership. Engineering documents remain owned by their
    /// project stores; this registry only controls where each is presented.
    pub window_session: crate::workbench::lifecycle::window_session::WindowSessionRegistry,
    /// Canonical current route plus bounded back/forward/recent task history.
    pub navigation: SurfaceNavigation,
    pub navigator_visible: bool,
    pub inspector_visible: bool,
    pub console_visible: bool,
    pub console_maximized: bool,
    /// The page Run was pressed on, until the run that press asked for ends.
    pub run_press_route: Option<SurfaceRoute>,
    /// The reader put the dock's Plot page away: they collapsed the dock, or
    /// chose another of its pages while Plot was offered. A run then leaves
    /// the dock as it is; a probe, Show plot or a press of the Plot tab opens
    /// it on Plot again.
    pub plot_put_away: bool,
    /// Where the plot stands, and where its own window was. With the plot
    /// in its window, `plot_put_away` says the reader closed that window.
    pub plot_window: PlotWindow,
    /// A probe asked to see the plot while its window may stand minimized
    /// or behind the main window: the window's next frame brings it back and
    /// in front, never taking the keyboard.
    pub plot_window_restore: bool,
    /// The plot's window was lifted above every window on its last frame;
    /// its next frame sets it back among them, in front where it was lifted.
    pub plot_window_raised: bool,
    /// The reader's last press in the main window landed on the dock's Plot
    /// page: while the page stays in front, the window's keys are the plot's.
    pub plot_page_pressed: bool,
    /// The dock was opened on the plot of a page that has its own, Verify's
    /// Reference: once in a session, and from then on it stays as the reader
    /// leaves it.
    pub page_plot_opened: bool,
    /// The reader's last press on the drawing or the dock's Plot page landed
    /// on the plot, while the drawing held this selection. The Inspector
    /// then edits the plot's selected trace, until the reader presses the
    /// drawing, asks for the sheet's properties or selects something else on
    /// it: it follows the window pressed last, as the property editors of
    /// Virtuoso and ADS do.
    pub plot_took_inspector: Option<rspice_design::schematic::selection::Selection>,
    /// The plot's own window is being drawn and its keys read: the plot
    /// reads the run it plots, and its keys act on it, whatever page the main
    /// window shows.
    pub drawing_plot_window: bool,
    /// The plot window's own place in Results, its sheet, cursors and zoom,
    /// kept while Results draws its sheet in the main window from the same
    /// result state. Beside any other page the two are one.
    pub plot_window_results: Option<rspice_results_ui::session::WindowResultsView>,
    /// Current viewport full-screen intent. Runtime-owned because the host
    /// window, browser, or mobile shell decides whether the request can be
    /// honored and must never restore a stale platform window state.
    pub full_screen: bool,
    /// RSpice-owned presentation state. Unlike `full_screen`, which mirrors
    /// what the host window is doing, this stays true for as long as the
    /// application chrome is intentionally suppressed — including while a
    /// browser is still deciding whether to honour the request.
    pub full_screen_presentation: bool,
    /// Capability-derived touch composition. Once a native touch event is
    /// observed it remains enabled for this process; browsers also refresh it
    /// from the exact `(pointer: coarse)` media query every frame.
    pub coarse_pointer: bool,
    pub navigator_width: f32,
    /// True after the user explicitly resizes the navigator. Until then the
    /// mockup's responsive 18vw clamp remains authoritative.
    pub navigator_width_custom: bool,
    pub inspector_width: f32,
    /// True after the user explicitly resizes the inspector. Until then the
    /// mockup's responsive 22vw clamp remains authoritative.
    pub inspector_width_custom: bool,
    /// The dock's height, one for every page it shows.
    pub console_height: f32,
    /// True once the reader set the dock's height. Until then a workspace
    /// whose dock carries the plot stands it at [`PLOT_DOCK_STAGE_SHARE`] of
    /// the stage, where that is taller, so a run's plot has room to read.
    pub console_height_custom: bool,
    /// The height of the Simulate rail's tests list over its Setup pages,
    /// once the reader dragged the divider between them. Until then the
    /// list takes the height of its tests while the Setup pages still fit
    /// whole under it.
    pub tests_list_height: Option<f32>,
    /// Independent device-local dock snapshots for every visited workspace.
    pub workspace_layouts: HashMap<Workspace, WorkspaceLayoutState>,
    /// The composition a workspace with no snapshot above opens with.
    ///
    /// Mirrored from the Workspace preference, because layout reconciliation
    /// runs deep inside navigation and cannot reach the preference store from
    /// there. Without it an unvisited workspace resolved to the shipped
    /// default and the preference governed only whichever workspace happened
    /// to be active when it was chosen.
    pub workspace_preset: WorkspacePreset,
    pub console_page: ConsolePage,
    /// What Find references last found.
    pub source_references: Option<SourceReferences>,
    /// The reader's place on the Console page. Transient: a reading position
    /// over logs, not a layout preference.
    pub console_view: ConsoleView,
    /// Where the reader is standing in the model's diagnostics: the Problems
    /// grid's order, filters and groups. A reading position over the
    /// evidence, never evidence itself, and never persisted.
    pub problems_view: ProblemsView,
    /// Where the reader is standing on the Runs page: the task selected, the
    /// table's order and what its filters keep. A reading position, never
    /// persisted.
    pub runs_view: RunsView,
    /// Active and locally closed document presentations in each workspace.
    /// Stable object IDs ensure a reordered run history or analysis plan does
    /// not silently retarget a restored tab.
    pub documents: WorkspaceDocumentRegistry,
    /// The answer to the gesture just made.
    pub prompt: Option<StatusPrompt>,
    /// Where each workspace's navigator tree is unfolded, and what its filter
    /// box narrows the listing to. Runtime-only.
    pub navigator_trees: NavigatorTrees,
    pub command_query: String,
    /// The inspector's open inline-edit session. Runtime-only: a partially
    /// typed instance name must never be restored as authoritative design
    /// data, and the retained undo snapshot belongs to this process.
    pub inline_edit: InlineEdit,
    /// The text field being typed in, which whatever reads what the fields
    /// hold has let go first. Runtime-only.
    pub open_field: super::open_field::OpenField,
    /// The last placement or editing command run, which Repeat last
    /// command runs again. The command dispatcher writes and reads it as
    /// the command's stable id, so the state layer never names the command
    /// vocabulary above it.
    pub last_repeatable_command: Option<String>,
    pub drawer: Option<Drawer>,
    /// Whether the window's layout shows the inspector as a drawer over the
    /// canvas rather than a docked panel. Each frame sets it before any
    /// command runs, so a command that brings the inspector forward opens
    /// the drawer only where there is one.
    pub inspector_is_drawer: bool,
    /// A window that is too narrow for the inspector has it beside the page
    /// all the same until it is closed, as whom the window follows has it.
    pub inspector_beside_page: bool,

    /// Device-local window, document, and session presentation manager.
    pub window_session_dialog:
        crate::workbench::app::dialogs::window_session::WindowSessionDialogState,

    /// Command palette state
    pub command_palette: crate::workbench::app::command_palette::CommandPaletteState,

    /// State for save confirmation modal (unsaved changes warning)
    pub confirmation_dialog:
        crate::workbench::app::dialogs::confirmation_state::ConfirmationDialogState,

    /// Dedicated engineering review for Revert and Close Project. These
    /// destructive ellipsis actions intentionally do not use the generic
    /// Save/Don't save confirmation grammar.
    pub project_review_dialog:
        crate::workbench::app::dialogs::confirmation_state::ProjectReviewDialogState,

    /// Theme selection (direction / mode / density).
    pub theme: crate::ui::Theme,
    /// Decimal-mark information supplied by the native/web platform edge.
    /// `None` is deliberate: engineering code must not guess the host locale.
    pub number_locale: crate::quantity::UiNumberLocale,
    /// Device-local UI message locale. Engineering source, identifiers, and
    /// portable numeric syntax never consult this presentation setting.
    pub text_locale: UiTextLocale,
    /// Toast queue.
    pub toasts: crate::ui::widgets::Toasts,
    /// The source editor the page on screen shows as its document, published
    /// by that page every frame it draws one. The Edit menu, the palette and
    /// the shortcuts act on it rather than on a schematic hidden behind it.
    pub active_source_editor: Option<ActiveSourceEditor>,
    /// Where the panes the F6 keys cycle through were drawn this frame, and
    /// the step waiting to be taken. Runtime-only.
    pub pane_focus: super::pane_focus::PaneFocus,
    /// One-shot requests the parts of the workbench raise for one another,
    /// waiting for the frame point that takes each. Runtime-only: a request
    /// is an intent of this process, never session or project data.
    pub outbox: crate::workbench::framework::requests::Outbox,
    /// What this window last put on the platform's clipboard, and what the
    /// key that pastes brought. Runtime-only.
    pub clipboard: crate::workbench::framework::system_clipboard::SystemClipboard,
    /// The pick on the schematic a field asked for, and the names it gave
    /// that their fields have not taken yet. Runtime-only.
    pub schematic_pick: super::schematic_pick::SchematicPick,
    /// The page Design's right dock shows. Runtime-only: every session opens
    /// on the inspector.
    pub design_dock_page: DesignDockPage,
}

pub const fn default_navigator_width() -> f32 {
    256.0
}

pub const fn default_inspector_width() -> f32 {
    312.0
}

/// The console dock's height on a desktop until the reader drags it: the
/// least that shows the Problems page's toolbar, its header, three whole
/// rows and the selected finding's message with the line under it. At the
/// 145 points it was, the page had room for two rows and no detail at all.
pub const fn default_console_height() -> f32 {
    208.0
}

/// The share of the stage the dock takes, on every page, under a workspace
/// whose dock carries the plot, until the reader sets its height: a run's
/// plot needs more than the 150 points the default height leaves it.
pub const PLOT_DOCK_STAGE_SHARE: f32 = 0.4;

impl Default for WorkbenchSession {
    fn default() -> Self {
        Self {
            workspace: Workspace::Design,
            window_session:
                crate::workbench::lifecycle::window_session::WindowSessionRegistry::default(),
            navigation: SurfaceNavigation::default(),
            navigator_visible: true,
            inspector_visible: true,
            console_visible: false,
            console_maximized: false,
            run_press_route: None,
            plot_put_away: false,
            plot_window: PlotWindow::default(),
            plot_window_restore: false,
            plot_window_raised: false,
            plot_page_pressed: false,
            page_plot_opened: false,
            plot_took_inspector: None,
            drawing_plot_window: false,
            plot_window_results: None,
            full_screen: false,
            full_screen_presentation: false,
            coarse_pointer: false,
            navigator_width: default_navigator_width(),
            navigator_width_custom: false,
            inspector_width: default_inspector_width(),
            inspector_width_custom: false,
            console_height: default_console_height(),
            console_height_custom: false,
            tests_list_height: None,
            workspace_layouts: HashMap::new(),
            workspace_preset: WorkspacePreset::default(),
            console_page: ConsolePage::Console,
            source_references: None,
            console_view: ConsoleView::default(),
            problems_view: ProblemsView::default(),
            runs_view: RunsView::default(),
            documents: WorkspaceDocumentRegistry::default(),
            prompt: None,
            navigator_trees: NavigatorTrees::default(),
            command_query: String::new(),
            inline_edit: InlineEdit::default(),
            open_field: super::open_field::OpenField::default(),
            last_repeatable_command: None,
            drawer: None,
            inspector_is_drawer: false,
            inspector_beside_page: false,
            window_session_dialog: Default::default(),
            command_palette: Default::default(),
            confirmation_dialog: Default::default(),
            project_review_dialog: Default::default(),
            theme: Default::default(),
            number_locale: Default::default(),
            text_locale: Default::default(),
            toasts: Default::default(),
            active_source_editor: None,
            pane_focus: Default::default(),
            outbox: Default::default(),
            clipboard: Default::default(),
            schematic_pick: Default::default(),
            design_dock_page: DesignDockPage::Inspector,
        }
    }
}

impl WorkbenchSession {
    /// Replace the platform-provided locale used by interactive UI quantity
    /// fields. Portable project and SPICE parsers never read this value.
    pub fn set_number_locale(&mut self, locale: crate::quantity::UiNumberLocale) {
        self.number_locale = locale;
    }

    #[must_use]
    pub const fn messages(&self) -> MessageCatalog {
        MessageCatalog::new(self.text_locale)
    }
}

impl WorkbenchSession {
    /// Answer the gesture just made, on the status bar, as
    /// [`AppState::prompt`](crate::workbench::app_state::AppState::prompt)
    /// states it.
    pub fn prompt(&mut self, text: impl Into<String>) {
        self.say(text.into(), PromptPlace::Bar);
    }

    /// [`Self::prompt`] a refusal: what the gesture asked for was not done.
    /// It is raised as a warning notice, not put on the status bar.
    pub fn prompt_warning(&mut self, text: impl Into<String>) {
        let warning = crate::ui::widgets::Problem::Warning;
        self.say(text.into(), PromptPlace::Notice(warning));
    }

    /// [`Self::prompt_warning`] a gesture that the surface it was made on
    /// answers beside the pointer. It is a notice only when the surface
    /// cannot, because the pointer is elsewhere.
    pub fn prompt_at_pointer(&mut self, text: impl Into<String>) {
        self.say(text.into(), PromptPlace::Pointer { asked: None });
    }

    /// [`Self::prompt_warning`] that the text of a field was refused, for
    /// `reason`, and where the field stands: "on the Outputs page of
    /// Simulate".
    pub fn prompt_refused_field(&mut self, reason: &str, place: &str) {
        let stop = if reason.ends_with(['.', '!', '?']) {
            ""
        } else {
            "."
        };
        self.prompt_warning(format!("{reason}{stop} Correct it {place}."));
    }

    /// [`Self::prompt`] a failure: what the gesture asked for went wrong. It
    /// is raised as an error notice, not put on the status bar.
    pub fn prompt_error(&mut self, text: impl Into<String>) {
        let failure = crate::ui::widgets::Problem::Failure;
        self.say(text.into(), PromptPlace::Notice(failure));
    }

    fn say(&mut self, mut text: String, place: PromptPlace) {
        // The status line is a live region, and a live region only speaks
        // when its words change. The same words given again later are a new
        // answer, so they carry a no-break space the eye cannot see.
        if place == PromptPlace::Bar
            && let Some(last) = &self.prompt
            && last.text == text
            && last.issued.elapsed() >= StatusPrompt::REPEAT_AFTER
        {
            text.push('\u{a0}');
        }
        self.prompt = Some(StatusPrompt {
            text,
            issued: crate::time_compat::Instant::now(),
            place,
        });
    }

    /// Raise the refusal or failure the gesture was answered with, if it was
    /// one, as a notice, and so the reason of a greyed control the reader
    /// pressed. A refusal that stands beside the pointer is not said a second
    /// time.
    pub fn raise_refusals(&mut self, ctx: &egui::Context) {
        use crate::ui::widgets::{PointerRefusal, Problem, ToastKind};

        if let Some(reason) = crate::ui::widgets::take_refused_press(ctx) {
            self.prompt_warning(reason);
        }
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        let kind = match prompt.place {
            PromptPlace::Bar | PromptPlace::Said => return,
            PromptPlace::Notice(Problem::Failure) => ToastKind::Error,
            PromptPlace::Notice(Problem::Warning) => ToastKind::Warn,
            PromptPlace::Pointer { .. } if PointerRefusal::take_painted(ctx, &prompt.text) => {
                prompt.place = PromptPlace::Said;
                return;
            }
            PromptPlace::Pointer { asked } => {
                let pass = ctx.cumulative_pass_nr();
                if asked.is_none_or(|asked| asked == pass) {
                    prompt.place = PromptPlace::Pointer { asked: Some(pass) };
                    ctx.request_repaint();
                    return;
                }
                ToastKind::Warn
            }
        };
        if let Some(refused) = self.prompt.take() {
            self.toasts.answer(ctx, kind, refused.text);
            ctx.request_repaint();
        }
    }

    /// Bring the reader to the findings a pass or a check just filed: the
    /// Problems page, listing them. A filter left from earlier reading could
    /// hide the very findings that stopped a run, or that a check the reader
    /// asked for found, so the filters are cleared.
    pub fn show_problem_findings(&mut self) {
        self.console_visible = true;
        self.console_page = ConsolePage::Problems;
        self.problems_view.clear_filters();
    }

    /// [`Self::prompt`] what an operation that answers either way said,
    /// whether it was done or refused, and hand the outcome on. A refusal
    /// stays until the next press, as [`Self::prompt_warning`] says.
    pub fn report(&mut self, outcome: Result<String, String>) -> Result<String, String> {
        match &outcome {
            Ok(message) => self.prompt(message.clone()),
            Err(message) => self.prompt_warning(message.clone()),
        }
        outcome
    }

    /// Whether the design surface is showing in the design workspace: the
    /// only place the open sheet is edited. Print and Export own output
    /// media and never stand in for the sheet.
    pub fn shows_design_surface(&self) -> bool {
        self.workspace == Workspace::Design
            && self.current_route().surface_id() == SurfaceId::Design
    }

    /// Bring the reader to what Find references found: the References page,
    /// with the keyboard on its table.
    pub fn show_references(&mut self, references: SourceReferences) {
        self.source_references = Some(references);
        self.open_console();
        self.console_page = ConsolePage::References;
    }

    /// Show the bottom dock, at its own height, on whichever page it last
    /// showed.
    pub fn open_console(&mut self) {
        self.console_visible = true;
        self.console_maximized = false;
    }

    /// Close a route-owned transient surface without stranding its canonical
    /// URL. Ordinary opens return to their exact source; a direct deep link
    /// replaces itself with the currently projected primary workspace.
    pub fn close_route_owned_transient(&mut self, surface: SurfaceId) {
        if self.current_route().surface_id() != surface {
            return;
        }
        if self.navigate_back(RouteTransitionSource::User).is_some() {
            return;
        }
        let fallback = SurfaceRoute::surface(SurfaceId::from_workspace(self.workspace));
        self.replace_route(fallback, RouteTransitionSource::User);
    }

    pub fn activate(&mut self, workspace: Workspace) {
        self.navigate(
            SurfaceRoute::surface(SurfaceId::from_workspace(workspace)),
            RouteTransitionSource::User,
        );
    }

    /// Commit one canonical route transition and update the primary-workspace
    /// rendering projection when the destination is a primary surface.
    pub fn navigate(
        &mut self,
        route: SurfaceRoute,
        source: RouteTransitionSource,
    ) -> RouteTransition {
        let previous = self.navigation.current();
        self.reconcile_workspace_layout(previous, route);
        let transition = self.navigation.navigate(route, source);
        if let Some(workspace) = route.surface_id().workspace() {
            self.workspace = workspace;
        }
        self.close_drawer();
        transition
    }

    /// Replace the current route during startup canonicalization without
    /// creating a back entry.
    pub fn replace_route(&mut self, route: SurfaceRoute, source: RouteTransitionSource) {
        let previous = self.navigation.current();
        self.reconcile_workspace_layout(previous, route);
        self.navigation.replace(route, source);
        if let Some(workspace) = route.surface_id().workspace() {
            self.workspace = workspace;
        }
        self.close_drawer();
    }

    /// Reconcile a restored session. The canonical route is the source of
    /// truth; the workspace is kept only as a render projection.
    pub fn reconcile_restored_navigation(&mut self) {
        if let Some(workspace) = self.navigation.current().surface_id().workspace() {
            self.workspace = workspace;
        }
    }

    #[must_use]
    pub const fn current_route(&self) -> SurfaceRoute {
        self.navigation.current()
    }

    pub fn project_application_window(
        &mut self,
        workspace: Workspace,
        route: SurfaceRoute,
        layout: WorkspaceLayoutState,
    ) {
        self.workspace = workspace;
        self.navigation.project_transient(route);
        self.apply_workspace_layout(layout);
    }

    /// Whether the foreground route is one of the three authoring and setup
    /// stages whose bottom dock carries the retained result's plot: the
    /// drawing, the netlist and the plan. Checking both route and workspace
    /// fails closed while a manager or specialist surface temporarily retains
    /// an owner workspace.
    #[must_use]
    pub fn plots_in_dock(&self) -> bool {
        self.route_plots_in_dock(self.current_route().surface_id())
    }

    /// Whether the dock's pages read the run its Plot page draws: under the
    /// drawing, the netlist or the plan, the command palette over them
    /// included. Its Plot page, and a measurement added over it, then read
    /// one view, that run's working view, never a document open in Results;
    /// in Results the dock reads the document shown. The plot's own window
    /// reads that run in front of any page.
    #[must_use]
    pub fn dock_reads_plotted_run(&self) -> bool {
        self.drawing_plot_window || self.route_plots_in_dock(self.working_route().surface_id())
    }

    /// Whether the keys being read are the plot's: typed into the plot's own
    /// window, or into the main window while the reader's last press there
    /// landed on the dock's Plot page, in front. They then act on the plot,
    /// as they act on a sheet in Results.
    #[must_use]
    pub fn plot_holds_keys(&self) -> bool {
        self.drawing_plot_window
            || (self.plot_page_pressed && !self.plot_in_window() && self.plot_page_in_front())
    }

    /// Note where a press in the main window landed, while the dock's Plot
    /// page stands at `page` and the drawing holds `drawing_selection`: on
    /// it, the plot takes the window's keys and the Inspector; anywhere
    /// else, it gives the keys back.
    pub fn note_plot_page_press(
        &mut self,
        page: egui::Rect,
        press: Option<egui::Pos2>,
        drawing_selection: &rspice_design::schematic::selection::Selection,
    ) {
        if let Some(press) = press {
            self.plot_page_pressed = page.contains(press);
            if self.plot_page_pressed {
                self.plot_took_inspector = Some(drawing_selection.clone());
            }
        }
    }

    /// Whether the Inspector is the plot's: the reader's last press on the
    /// drawing or the plot was on the plot, and the drawing still holds the
    /// selection it held then, `drawing_selection` now.
    #[must_use]
    pub fn plot_has_inspector(
        &self,
        drawing_selection: &rspice_design::schematic::selection::Selection,
    ) -> bool {
        self.plot_took_inspector.as_ref() == Some(drawing_selection)
    }

    /// The drawing takes the Inspector back from the plot: the reader
    /// pressed it, or asked for the sheet's properties.
    pub fn drawing_takes_inspector(&mut self) {
        self.plot_took_inspector = None;
    }

    /// Whether the plot is in front of the page the reader works on, the
    /// command palette over it included: a page that plots in the dock, with
    /// the dock open on Plot or the plot's own window open.
    #[must_use]
    pub fn plot_page_in_front(&self) -> bool {
        self.dock_reads_plotted_run() && self.plot_shown()
    }

    fn route_plots_in_dock(&self, surface: SurfaceId) -> bool {
        PLOTTING_WORKSPACES.contains(&self.workspace)
            && surface == SurfaceId::from_workspace(self.workspace)
    }

    /// Whether there is a plot to show: on a page that plots in the dock,
    /// while a project is open and holds a result to plot.
    #[must_use]
    pub fn offers_plot(&self, project_open: bool, has_retained_result: bool) -> bool {
        project_open && has_retained_result && self.plots_in_dock()
    }

    /// Whether the dock offers its Plot page: where there is a plot to show
    /// and the plot is not in its own window. A page with nothing to plot
    /// offers no tab for it.
    #[must_use]
    pub fn offers_plot_page(&self, project_open: bool, has_retained_result: bool) -> bool {
        self.offers_plot(project_open, has_retained_result) && !self.plot_in_window()
    }

    /// Whether the plot stands in a window of its own.
    #[must_use]
    pub fn plot_in_window(&self) -> bool {
        self.plot_window.placement == PlotPlacement::Window
    }

    /// Whether the plot's own window is open: the plot is in it and the
    /// reader has not closed it. It draws only where there is a plot to show.
    #[must_use]
    pub fn plot_window_open(&self) -> bool {
        self.plot_in_window() && !self.plot_put_away
    }

    /// Whether the plot is on screen, wherever it stands: the dock open on
    /// its Plot page, or the plot's own window open.
    #[must_use]
    pub fn plot_shown(&self) -> bool {
        if self.plot_in_window() {
            self.plot_window_open()
        } else {
            self.dock_shows(ConsolePage::Plot)
        }
    }

    /// Pop the plot out into a window of its own, for a second monitor. The
    /// window opens where it last stood, without taking the keyboard from
    /// the page, and the page takes the stage the dock's plot held: the dock
    /// standing on Plot collapses, and leaves Plot for its console.
    pub fn pop_out_plot(&mut self) {
        if self.console_page == ConsolePage::Plot {
            if self.dock_shows(ConsolePage::Plot) {
                self.console_visible = false;
                self.console_maximized = false;
            }
            self.console_page = ConsolePage::Console;
        }
        self.plot_window.placement = PlotPlacement::Window;
        self.plot_put_away = false;
    }

    /// Put the plot back on the dock's Plot page, at the dock's height.
    /// Where its window stood is kept for the next pop-out. Docked
    /// beside a page that does not plot, such as Results, that page's dock
    /// stays as it is and the pages that plot open theirs on the plot.
    pub fn dock_plot(&mut self) {
        self.plot_window.placement = PlotPlacement::Docked;
        self.plot_window_restore = false;
        if self.plots_in_dock() {
            self.show_plot_page();
            return;
        }
        self.plot_put_away = false;
        self.console_page = ConsolePage::Plot;
        for workspace in PLOTTING_WORKSPACES {
            let mut layout = self.retained_or_preset_layout(workspace);
            layout.console_visible = true;
            self.workspace_layouts.insert(workspace, layout);
        }
    }

    /// The reader closed the plot's window: the plot is put away, as a
    /// collapsed dock puts it away. A run then leaves it closed and offers
    /// Show plot, which opens the window again where it stood.
    pub fn close_plot_window(&mut self) {
        self.plot_put_away = true;
        self.plot_window_restore = false;
    }

    /// Whether the dock offers its Measurements page: while Results is in
    /// front. Under the other workspaces Simulate's Outputs page, the
    /// Project overview and Verify's specifications list what it would.
    #[must_use]
    pub fn offers_measurements_page(&self) -> bool {
        self.workspace == Workspace::Results
    }

    /// Whether the dock shows `page` now: open, on it.
    #[must_use]
    pub fn dock_shows(&self, page: ConsolePage) -> bool {
        (self.console_visible || self.console_maximized) && self.console_page == page
    }

    /// Show the plot, as a probe, Show plot and a press of the Plot tab ask:
    /// open the dock on its Plot page, or, with the plot in its own window,
    /// open that window, brought back if it stands minimized and in front of
    /// the main window, but never given the keyboard. Runs show it from now
    /// on, until the reader puts it away again.
    pub fn show_plot_page(&mut self) {
        self.plot_put_away = false;
        if self.plot_in_window() {
            self.plot_window_restore = true;
            return;
        }
        self.open_console();
        self.console_page = ConsolePage::Plot;
    }

    /// The page in front has something for the dock's Plot page to draw that
    /// is its own, not a run's plot: the first time in a session the dock
    /// opens on it. Returns whether it did.
    pub fn open_page_plot(&mut self) -> bool {
        if std::mem::replace(&mut self.page_plot_opened, true) {
            return false;
        }
        self.open_console();
        self.console_page = ConsolePage::Plot;
        true
    }

    /// Open the dock on its Calculator page over Results, the one place the
    /// calculator stands, as the Calculator command and Send to calculator
    /// ask.
    pub fn show_calculator_page(&mut self) {
        self.activate(Workspace::Results);
        self.open_console();
        self.console_page = ConsolePage::Calculator;
    }

    /// Open the Console on the session's `log` with line `line` selected and in
    /// view, or at the end of the log when the line has since been dropped.
    pub fn show_log_line(&mut self, log: &crate::diagnostics::LogBuffer, line: u64) {
        match log.entry(line) {
            Some(entry) => self.console_view.show_session_line(line, entry.severity),
            None => (self.console_view).open(super::console_views::ConsoleChannel::Session),
        }
        // Opening the dock alone shows whichever page was last shown.
        self.open_console();
        self.console_page = ConsolePage::Console;
    }

    /// Open the dock on Runs with `task` selected, its failure in view: a
    /// state filter that hides failures goes back to every state.
    pub fn show_failed_task(&mut self, task: RunTask) {
        self.open_console();
        self.console_page = ConsolePage::Runs;
        self.runs_view.selected = Some(task);
        if !matches!(
            self.runs_view.state,
            RunTaskFilter::All | RunTaskFilter::Failed
        ) {
            self.runs_view.state = RunTaskFilter::All;
        }
    }

    /// Collapse the dock the reader asked to collapse. On a page that plots
    /// in the dock, a run then leaves it collapsed until the reader opens
    /// the plot again; a plot in its own window stays as it is.
    pub fn collapse_dock(&mut self) {
        self.console_visible = false;
        self.console_maximized = false;
        if self.plots_in_dock() && !self.plot_in_window() {
            self.plot_put_away = true;
        }
    }

    /// The reader chose `page` from the dock's tabs. Choosing Plot brings
    /// runs back to it; choosing another page while Plot is `offered` puts it
    /// away, and a run leaves the reader's page alone. The plot of a page
    /// that has its own is no run's, so choosing it, or another page over
    /// it, says nothing about them.
    pub fn choose_dock_page(&mut self, page: ConsolePage, plot_offered: bool) {
        self.console_page = page;
        if !self.plots_in_dock() {
            return;
        }
        if page == ConsolePage::Plot {
            self.plot_put_away = false;
        } else if plot_offered {
            self.plot_put_away = true;
        }
    }

    /// Whether the dock carries a plot under this workspace: it is one of
    /// the workspaces whose dock plots, and the plot is docked, or it is
    /// Verify once Reference had a plot there. Read from the workspace, not
    /// the route, so the palette or another page over it never moves the
    /// dock.
    #[must_use]
    pub fn dock_carries_plot(&self) -> bool {
        if self.workspace == Workspace::Verify {
            return self.page_plot_opened;
        }
        PLOTTING_WORKSPACES.contains(&self.workspace) && !self.plot_in_window()
    }

    /// The height the dock asks for over a stage `stage_height` tall, the
    /// same on every page: a tab never moves the dock. It is the reader's
    /// once they set it; until then, under a workspace whose dock carries
    /// the plot, [`PLOT_DOCK_STAGE_SHARE`] of the stage where that is taller
    /// than the dock's own.
    #[must_use]
    pub fn dock_height(&self, stage_height: f32) -> f32 {
        if self.console_height_custom || !self.dock_carries_plot() {
            self.console_height
        } else {
            (stage_height * PLOT_DOCK_STAGE_SHARE).max(self.console_height)
        }
    }

    /// The reader set the dock's height to `height`, or reset it with
    /// `None`. It holds for every page of the dock and is kept with the
    /// workspace's composition.
    pub fn set_dock_height(&mut self, height: Option<f32>) {
        self.console_height = height.unwrap_or(default_console_height());
        self.console_height_custom = height.is_some();
    }

    /// Whether a run that ends on this page shows its plot, in the dock or
    /// in the plot's own window: the first run does, and so does every run
    /// after it unless the reader put the plot away.
    #[must_use]
    pub fn run_opens_plot_page(&self) -> bool {
        self.plots_in_dock() && !self.plot_put_away
    }

    /// The route the reader is working on: the current one, or, while the
    /// command palette is open over a surface, that surface.
    ///
    /// Command availability reads this. The palette is a route of its own,
    /// and a command chosen from it runs once the palette has closed, on the
    /// route beneath; asked against the palette's own route, every command
    /// that needs Results read as unavailable in the one list that offers
    /// it.
    #[must_use]
    pub fn working_route(&self) -> SurfaceRoute {
        let current = self.current_route();
        if current.surface_id() != SurfaceId::CommandPalette {
            return current;
        }
        self.previous_route()
            .unwrap_or_else(|| SurfaceRoute::surface(SurfaceId::from_workspace(self.workspace)))
    }

    /// Immediate in-application return destination, if one exists. The
    /// mutable navigation stacks remain session-owned so surfaces cannot
    /// bypass route availability and reconciliation.
    #[must_use]
    pub fn previous_route(&self) -> Option<SurfaceRoute> {
        self.navigation.back_entries().last().copied()
    }

    /// Number of known in-application predecessors. Only the browser build
    /// reads this: a Back that would leave the in-app task stack is refused.
    #[must_use]
    #[cfg(target_arch = "wasm32")]
    pub fn back_route_count(&self) -> usize {
        self.navigation.back_entries().len()
    }

    /// Only the browser build reads this: `app::apply_browser_history_delta`
    /// refuses a forward jump that would leave the in-app task stack.
    #[must_use]
    #[cfg(target_arch = "wasm32")]
    pub fn forward_route_count(&self) -> usize {
        self.navigation.forward_entries().len()
    }

    pub fn navigate_back(&mut self, source: RouteTransitionSource) -> Option<RouteTransition> {
        let destination = self.navigation.back_entries().last().copied()?;
        self.reconcile_workspace_layout(self.navigation.current(), destination);
        let transition = self.navigation.go_back(source)?;
        if let Some(workspace) = transition.current.surface_id().workspace() {
            self.workspace = workspace;
        }
        self.close_drawer();
        Some(transition)
    }

    /// Atomically return across up to `count` known routes, reconciling the
    /// foreground surface only once from the original route to the final
    /// destination. Only the browser build's history pop jumps several
    /// routes at once.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-support"))]
    pub fn navigate_back_steps(
        &mut self,
        count: usize,
        source: RouteTransitionSource,
    ) -> Option<RouteTransition> {
        let available = count.min(self.navigation.back_entries().len());
        let destination = *self.navigation.back_entries().get(
            self.navigation
                .back_entries()
                .len()
                .saturating_sub(available),
        )?;
        self.reconcile_workspace_layout(self.navigation.current(), destination);
        let transition = self.navigation.go_back_steps(count, source)?;
        if let Some(workspace) = transition.current.surface_id().workspace() {
            self.workspace = workspace;
        }
        self.close_drawer();
        Some(transition)
    }

    /// Atomically advance across up to `count` known routes, reconciling the
    /// foreground surface only once from the original route to the final
    /// destination.
    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn navigate_forward_steps(
        &mut self,
        count: usize,
        source: RouteTransitionSource,
    ) -> Option<RouteTransition> {
        let available = count.min(self.navigation.forward_entries().len());
        let destination = *self.navigation.forward_entries().get(
            self.navigation
                .forward_entries()
                .len()
                .saturating_sub(available),
        )?;
        self.reconcile_workspace_layout(self.navigation.current(), destination);
        let transition = self.navigation.go_forward_steps(count, source)?;
        if let Some(workspace) = transition.current.surface_id().workspace() {
            self.workspace = workspace;
        }
        self.close_drawer();
        Some(transition)
    }

    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn take_browser_history_effect(&mut self) -> Option<BrowserHistoryEffect> {
        self.navigation.take_browser_effect()
    }

    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn has_pending_browser_history_effects(&self) -> bool {
        self.navigation.has_pending_browser_effects()
    }

    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn clear_browser_history_effects(&mut self) {
        self.navigation.clear_browser_effects();
    }

    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn take_browser_history_effect_queue_overflowed(&mut self) -> bool {
        self.navigation.take_browser_effect_queue_overflowed()
    }

    /// Drop restored traversal stacks when a new browser process takes
    /// ownership of the current URL. The active route and workspace remain
    /// unchanged; only host-history authority is reset.
    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    pub fn reset_navigation_history_for_fresh_browser_session(&mut self) {
        self.navigation.reset_history();
    }

    /// Apply a reviewed workspace preset immediately and retain that exact
    /// composition for the active workspace.
    pub fn apply_workspace_preset(&mut self, preset: WorkspacePreset) {
        self.apply_workspace_layout(WorkspaceLayoutState::for_preset(preset));
        self.capture_workspace_layout(self.workspace);
    }

    /// Apply the console launch choice immediately. Errors and explicit
    /// Problems navigation may still open it later through their own owners.
    pub fn apply_console_launch_behavior(&mut self, open: bool) {
        self.console_visible = open;
        self.console_maximized = false;
        self.capture_workspace_layout(self.workspace);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn workspace_layout(&self, workspace: Workspace) -> WorkspaceLayoutState {
        if workspace == self.workspace {
            return self.current_workspace_layout();
        }
        self.retained_or_preset_layout(workspace)
    }

    /// What `workspace` opens with: its own retained snapshot if it has been
    /// visited, otherwise the composition the preference asks new ones for.
    fn retained_or_preset_layout(&self, workspace: Workspace) -> WorkspaceLayoutState {
        self.workspace_layouts
            .get(&workspace)
            .copied()
            .unwrap_or_else(|| WorkspaceLayoutState::for_preset(self.workspace_preset))
    }

    /// Record the composition unvisited workspaces open with.
    ///
    /// This only sets the fallback. Workspaces the reader has already arranged
    /// keep their own snapshots, so choosing a preset never discards work;
    /// `apply_preset_to_all_workspaces` is the surface that does that, and it
    /// says so.
    pub fn set_workspace_preset(&mut self, preset: WorkspacePreset) {
        self.workspace_preset = preset;
    }

    pub fn apply_preset_to_all_workspaces(&mut self, preset: WorkspacePreset) {
        let layout = WorkspaceLayoutState::for_preset(preset);
        self.workspace_preset = preset;
        for workspace in Workspace::ALL {
            self.workspace_layouts.insert(workspace, layout);
        }
        self.apply_workspace_layout(layout);
    }

    /// Apply the mockup's results-review composition: wide plot/inspector,
    /// hidden navigator, and collapsed console.
    pub fn apply_results_review_layout(&mut self) {
        let layout = WorkspaceLayoutState {
            navigator_visible: false,
            inspector_visible: true,
            console_visible: false,
            inspector_width: 332.0,
            inspector_width_custom: true,
            ..WorkspaceLayoutState::default()
        };
        self.apply_workspace_layout(layout);
        self.capture_workspace_layout(self.workspace);
    }

    pub fn apply_results_review_to_all_workspaces(&mut self) {
        let layout = WorkspaceLayoutState {
            navigator_visible: false,
            inspector_visible: true,
            console_visible: false,
            inspector_width: 332.0,
            inspector_width_custom: true,
            ..WorkspaceLayoutState::default()
        };
        for workspace in Workspace::ALL {
            self.workspace_layouts.insert(workspace, layout);
        }
        self.apply_workspace_layout(layout);
    }

    pub fn current_workspace_layout(&self) -> WorkspaceLayoutState {
        WorkspaceLayoutState {
            navigator_visible: self.navigator_visible,
            inspector_visible: self.inspector_visible,
            console_visible: self.console_visible,
            navigator_width: self.navigator_width,
            navigator_width_custom: self.navigator_width_custom,
            inspector_width: self.inspector_width,
            inspector_width_custom: self.inspector_width_custom,
            console_height: self.console_height,
            console_height_custom: self.console_height_custom,
        }
    }

    fn capture_workspace_layout(&mut self, workspace: Workspace) {
        let layout = self.current_workspace_layout();
        self.workspace_layouts.insert(workspace, layout);
    }

    pub(crate) fn apply_workspace_layout(&mut self, layout: WorkspaceLayoutState) {
        self.navigator_visible = layout.navigator_visible;
        self.inspector_visible = layout.inspector_visible;
        self.console_visible = layout.console_visible;
        self.console_maximized = false;
        self.navigator_width = layout.navigator_width;
        self.navigator_width_custom = layout.navigator_width_custom;
        self.inspector_width = layout.inspector_width;
        self.inspector_width_custom = layout.inspector_width_custom;
        self.console_height = layout.console_height;
        self.console_height_custom = layout.console_height_custom;
        self.close_drawer();
    }

    fn reconcile_workspace_layout(&mut self, previous: SurfaceRoute, current: SurfaceRoute) {
        let previous_workspace = previous.surface_id().workspace();
        let current_workspace = current.surface_id().workspace();
        if previous_workspace == current_workspace {
            return;
        }
        if let Some(previous_workspace) = previous_workspace {
            self.capture_workspace_layout(previous_workspace);
        }
        if let Some(current_workspace) = current_workspace {
            let layout = self.retained_or_preset_layout(current_workspace);
            self.apply_workspace_layout(layout);
        }
    }

    pub fn toggle_drawer(&mut self, drawer: Drawer) {
        if self.drawer == Some(drawer) {
            self.close_drawer();
        } else {
            self.drawer = Some(drawer);
        }
    }

    pub fn close_drawer(&mut self) {
        self.drawer = None;
    }

    /// Dismiss the navigator's current presentation. Closing a compact
    /// drawer must not overwrite the saved desktop dock preference.
    pub fn dismiss_navigator(&mut self) {
        if self.drawer == Some(Drawer::Navigator) {
            self.close_drawer();
        } else {
            self.navigator_visible = false;
        }
    }

    /// Dismiss the inspector's current presentation. Closing a compact
    /// drawer must not overwrite the saved desktop dock preference.
    pub fn dismiss_inspector(&mut self) {
        if self.drawer == Some(Drawer::Inspector) {
            self.close_drawer();
        } else {
            self.inspector_visible = false;
        }
    }

    /// Bring the inspector forward: the docked panel shows, and where the
    /// layout has no room to dock it, its drawer opens over the canvas. A
    /// docked layout never opens the drawer, which would draw over the
    /// panel for a frame and take the keyboard focus to its close button.
    pub fn bring_inspector_forward(&mut self) {
        self.inspector_visible = true;
        if self.inspector_is_drawer {
            self.drawer = Some(Drawer::Inspector);
        }
    }

    /// Clear a transient drawer as soon as the current responsive composition
    /// cannot present it. Navigator and inspector intentionally have distinct
    /// 821-1260 px behavior in the mockup.
    pub fn reconcile_drawer_mode(
        &mut self,
        navigator_uses_drawer: bool,
        inspector_uses_drawer: bool,
        workspaces_uses_drawer: bool,
    ) {
        self.inspector_is_drawer = inspector_uses_drawer;
        self.inspector_beside_page &= self.inspector_visible;
        let supported = match self.drawer {
            Some(Drawer::Navigator) => navigator_uses_drawer,
            Some(Drawer::Inspector) => inspector_uses_drawer,
            Some(Drawer::Workspaces) => workspaces_uses_drawer,
            None => true,
        };
        if !supported {
            self.close_drawer();
        }
    }

    pub fn reset_layout(&mut self) {
        self.navigator_visible = true;
        self.inspector_visible = true;
        self.console_visible = false;
        self.console_maximized = false;
        self.navigator_width = default_navigator_width();
        self.navigator_width_custom = false;
        self.inspector_width = default_inspector_width();
        self.inspector_width_custom = false;
        self.console_height = default_console_height();
        self.console_height_custom = false;
        self.close_drawer();
        self.capture_workspace_layout(self.workspace);
    }
}
