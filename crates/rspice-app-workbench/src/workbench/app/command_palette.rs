//! Mockup-governed command palette (Ctrl+K).
//!
//! This is a dedicated command-search modal, not a generic dialog. Its
//! geometry and visual hierarchy mirror the reviewed workbench mockup: a
//! 650x560 desktop surface with a 48 px search row, a 37 px horizontally
//! scrollable scope strip, 40 px result rows, and a 31 px keyboard footer.
//! At the mockup's 560 px breakpoint the surface uses 6 px viewport gutters
//! and the footer collapses to the local-index count. The local index is a
//! typed projection of the production command registry plus the current
//! project's real cellviews, loaded models, and active-run waveforms. Every
//! row resolves back to its authoritative object before it executes.

use std::borrow::Cow;
use std::sync::Arc;

use egui::{
    Align, Context, FocusDirection, Id, Key, Margin, Modifiers, Order, Rect, Sense, Stroke, Ui,
    UiBuilder, UiKind, WidgetInfo, WidgetType, pos2, vec2,
};

use crate::state::command_catalog::{CommandKey, CommandPlatform};
use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Mode, Tokens};
use crate::ui::widgets::focus_is_within_modal;
use crate::workbench::framework::command_registry::{
    CommandAvailability, CommandFlags, CommandSpec, ids,
};
use crate::workbench::framework::host::{Host, MenuPlace};

use crate::workbench::framework::workbench_host::WorkbenchHost;

/// Command palette (Ctrl+K) state.
#[derive(Debug, Clone, Default)]
pub struct CommandPaletteState {
    /// Whether the palette is showing.
    pub open: bool,
    /// Filter text.
    pub query: String,
    /// Index into the filtered list.
    pub selected: usize,
    /// Request keyboard focus on the next frame (set when opened).
    pub want_focus: bool,
    /// Optional reviewed scope selected by a task-focused menu entry. This is
    /// consumed when the palette opens; ordinary Ctrl+K starts at All.
    pub initial_scope: Option<String>,
    /// Commands run from the palette, newest first — leads the empty-query
    /// list under a RECENT header. Survives close/reopen, capped at five.
    pub recent: Vec<CommandKey>,
    /// Whether the palette owns the canonical `?surface=command-palette`
    /// route. Contextual test and embedded hosts may still render the palette
    /// without changing application navigation.
    pub route_owned: bool,
    /// Every cell view and model the palette offers, with the stamps of the
    /// design and model libraries they were listed from.
    libraries: Option<(LibraryStamps, Arc<[PaletteEntry]>)>,
}

/// The stamps of the design libraries and of the model libraries.
type LibraryStamps = (u64, u64);

impl CommandPaletteState {
    /// Open fresh (empty query, first row selected, focus requested).
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.want_focus = true;
        self.initial_scope = None;
    }

    pub fn open_routed(&mut self) {
        self.open();
        self.route_owned = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.route_owned = false;
    }

    pub fn open_in_scope(&mut self, scope: &str) {
        self.open();
        self.initial_scope = Some(scope.to_owned());
    }
}

const PALETTE_ID: &str = "rspice.command-palette";
pub const DIALOG_LABEL: &str = "Search and run a command";
pub const DIALOG_DESCRIPTION: &str = "Type to filter commands, cellviews, models, and signals. Use Up and Down Arrow to select a result and Enter to open it.";

const DESKTOP_MAX_WIDTH: f32 = 650.0;
const DESKTOP_MAX_HEIGHT: f32 = 560.0;
const DESKTOP_HORIZONTAL_GUTTERS: f32 = 28.0;
const DESKTOP_VERTICAL_GUTTERS: f32 = 48.0;
const DESKTOP_TOP_FRACTION: f32 = 0.08;
const DESKTOP_TOP_MIN: f32 = 36.0;
const NARROW_MAX_WIDTH: f32 = 560.0;
const NARROW_GUTTER: f32 = 6.0;

const SEARCH_HEIGHT: f32 = 48.0;
/// The search text's inset from its field's edge: the kit text field's own
/// (`form::mono_input`, the command form's fields), so the focus ring stands
/// clear of the placeholder and the caret.
const SEARCH_FIELD_MARGIN: Margin = Margin::symmetric(8, 4);
const SCOPE_HEIGHT: f32 = 37.0;
/// Around a narrow window's chip, which is a finger's target: 7 px of block
/// padding on both sides and the 1 px rule.
const SCOPE_TOUCH_PADDING: f32 = 15.0;
const SCOPE_CHIP_HEIGHT: f32 = 22.0;
const FOOTER_HEIGHT: f32 = 31.0;
const RESULT_ROW_HEIGHT: f32 = 40.0;
const RESULT_ICON_COLUMN: f32 = 28.0;
const RESULT_ICON_SIDE: f32 = 26.0;
const RESULT_GROUP_HEIGHT: f32 = 22.0;
const MAX_RECENT: usize = 8;
pub const SUGGESTION_LIMIT: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaletteLayout {
    pub surface: Rect,
    pub narrow: bool,
    pub scope_height: f32,
}

impl PaletteLayout {
    /// A narrow window lays the palette out for a finger; a wide one keeps
    /// the desktop's sizes under a finger as under a mouse.
    pub fn resolve(viewport: Rect) -> Self {
        let narrow = viewport.width() <= NARROW_MAX_WIDTH;
        let surface = if narrow {
            Rect::from_min_max(
                viewport.min + vec2(NARROW_GUTTER, NARROW_GUTTER),
                viewport.max - vec2(NARROW_GUTTER, NARROW_GUTTER),
            )
        } else {
            let width =
                DESKTOP_MAX_WIDTH.min((viewport.width() - DESKTOP_HORIZONTAL_GUTTERS).max(1.0));
            let height =
                DESKTOP_MAX_HEIGHT.min((viewport.height() - DESKTOP_VERTICAL_GUTTERS).max(1.0));
            let top_offset = (viewport.height() * DESKTOP_TOP_FRACTION).max(DESKTOP_TOP_MIN);
            Rect::from_min_size(
                pos2(
                    viewport.center().x - width * 0.5,
                    viewport.top() + top_offset,
                ),
                vec2(width, height),
            )
        };
        Self {
            surface,
            narrow,
            scope_height: if narrow {
                tokens::TOUCH_TARGET + SCOPE_TOUCH_PADDING
            } else {
                SCOPE_HEIGHT
            },
        }
    }

    pub fn regions(self) -> PaletteRegions {
        let inner = self.surface.shrink(1.0);
        let search = Rect::from_min_size(inner.min, vec2(inner.width(), SEARCH_HEIGHT));
        let scope = Rect::from_min_size(
            pos2(inner.left(), search.bottom()),
            vec2(inner.width(), self.scope_height),
        );
        let footer = Rect::from_min_max(
            pos2(
                inner.left(),
                (inner.bottom() - FOOTER_HEIGHT).max(scope.bottom()),
            ),
            inner.max,
        );
        let results = Rect::from_min_max(
            pos2(inner.left(), scope.bottom()),
            pos2(inner.right(), footer.top().max(scope.bottom())),
        );
        PaletteRegions {
            search,
            scope,
            results,
            footer,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaletteRegions {
    pub search: Rect,
    pub scope: Rect,
    results: Rect,
    pub footer: Rect,
}

/// The palette's tabs: everything, then the ten menus of the menu bar, then
/// the waveforms of the active run. A command is found under the menu that
/// holds its row, and one no menu lists under the menu that holds its
/// group's; a cell view under Design and a model under Tools, beside the
/// Models page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PaletteScope {
    #[default]
    All,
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
    Signals,
}

impl PaletteScope {
    pub const ALL: [Self; 12] = [
        Self::All,
        Self::File,
        Self::Edit,
        Self::View,
        Self::Design,
        Self::Simulate,
        Self::Results,
        Self::Verify,
        Self::Tools,
        Self::Window,
        Self::Help,
        Self::Signals,
    ];

    /// The tab's name: the menu's, for a menu's tab.
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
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
            Self::Signals => "Signals",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|scope| scope.label().eq_ignore_ascii_case(label))
    }

    /// The tab of a command no menu lists: the menu that holds the commands
    /// of the group `group`. Opening a workspace or a project page is
    /// Window's, beside Workspace ▸.
    pub fn for_group(group: &str) -> Self {
        match group {
            "File" | "Save" | "Cloud" => Self::File,
            "View" => Self::View,
            "Design" | "Symbol" | "Verilog-A" => Self::Design,
            "Simulate" | "Stimulus" => Self::Simulate,
            "Results" => Self::Results,
            "Verify" => Self::Verify,
            "Models" => Self::Tools,
            "Window" | "Navigate" | "Project" => Self::Window,
            "Help" => Self::Help,
            // Edit, the source editor's Code group and anything else that
            // acts on what is open.
            _ => Self::Edit,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PaletteFocusState {
    prior_focus: Option<Id>,
    last_seen_pass: u64,
}

pub fn route_opening_input(ctx: &Context, input: crate::ui::input::InputTransition) {
    input.route(ctx, palette_id());
}

#[derive(Debug, Clone, Copy, Default)]
struct PaletteKeys {
    previous: bool,
    next: bool,
    activate: bool,
    close: bool,
    scope_previous: bool,
    scope_next: bool,
}

impl PaletteKeys {
    fn take(ctx: &Context, scope_has_focus: bool) -> Self {
        ctx.input_mut(|input| Self {
            previous: input.consume_key(Modifiers::NONE, Key::ArrowUp),
            next: input.consume_key(Modifiers::NONE, Key::ArrowDown),
            activate: input.consume_key(Modifiers::NONE, Key::Enter),
            close: input.consume_key(Modifiers::NONE, Key::Escape),
            scope_previous: scope_has_focus && input.consume_key(Modifiers::NONE, Key::ArrowLeft),
            scope_next: scope_has_focus && input.consume_key(Modifiers::NONE, Key::ArrowRight),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CellViewEntry {
    reference: crate::state::CellViewRef,
    view_type: crate::state::ViewType,
    description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEntry {
    library: String,
    /// The part's name: a family of size bins by the family's.
    model: String,
    /// What the part is, as the Models page says it.
    kind: String,
    /// The model file it is written in, by the Models page's name for it.
    source: String,
    description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalEntry {
    dataset_id: crate::product::DatasetId,
    analysis_id: u64,
    waveform_index: usize,
    name: String,
    run_label: String,
    analysis_label: String,
    visible: bool,
}

/// A registered command as the palette lists it: what the registry declares
/// about it, and the glyph its row wears.
#[derive(Debug, Clone, Copy)]
pub struct PaletteCommand {
    spec: &'static CommandSpec,
    /// What the command is called here, as the host names it: the label a
    /// command named for what it acts on carries in front of that.
    label: &'static str,
    /// The glyph the shell gives the command, where it has one of its own
    /// rather than its scope's.
    icon: Option<Icon>,
    /// Where the menu bar has the command; `None` for one no menu lists.
    place: Option<MenuPlace>,
}

impl PaletteCommand {
    pub const fn key(self) -> CommandKey {
        self.spec.key
    }

    /// The tab the command is found under: its menu's, or for a command no
    /// menu lists, the one its group's commands are in.
    pub fn scope(self) -> PaletteScope {
        self.place
            .and_then(|place| PaletteScope::from_label(place.menu))
            .unwrap_or_else(|| PaletteScope::for_group(self.spec.group))
    }

    /// Whether the command opens a workspace or one of its pages.
    fn navigates(self) -> bool {
        matches!(self.spec.group, "Navigate" | "Project")
    }

    /// Whether the command opens a workspace itself, not a page of one.
    fn opens_a_workspace(self) -> bool {
        crate::workbench::state::Workspace::ALL
            .into_iter()
            .any(|workspace| ids::open_workspace(workspace) == self.key())
    }
}

/// One command is one key: the registry declares each key once.
impl PartialEq for PaletteCommand {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

/// A palette target always retains the typed identity needed to resolve and
/// execute the production object represented by its row. Resource entries are
/// deliberately view-only for recency; only registry commands have a stable
/// command-history identity.
#[derive(Debug, Clone, PartialEq)]
pub enum PaletteEntry {
    Command(PaletteCommand),
    CellView(CellViewEntry),
    Model(ModelEntry),
    Signal(SignalEntry),
}

/// Other words a reader types for `key`'s command, which no label shows: a
/// foundry's model files are its PDK.
fn also_called(key: CommandKey) -> &'static str {
    if [
        ids::MODELS_WORKSPACE,
        ids::ADD_MODEL_FILE,
        ids::ADD_MODEL_FOLDER,
    ]
    .contains(&key)
    {
        "PDK foundry library"
    } else {
        ""
    }
}

impl PaletteEntry {
    /// The tab the entry is found under.
    pub fn scope(&self) -> PaletteScope {
        match self {
            Self::Command(command) => command.scope(),
            Self::CellView(_) => PaletteScope::Design,
            Self::Model(_) => PaletteScope::Tools,
            Self::Signal(_) => PaletteScope::Signals,
        }
    }

    fn name(&self) -> Cow<'_, str> {
        match self {
            Self::Command(command) => Cow::Borrowed(command.label.trim_end_matches('…')),
            Self::CellView(entry) => Cow::Owned(format!(
                "Open {} / {}",
                entry.reference.cell, entry.reference.view
            )),
            Self::Model(entry) => Cow::Owned(format!("Browse {} model", entry.model)),
            Self::Signal(entry) => Cow::Borrowed(&entry.name),
        }
    }

    /// The second line of the entry's row: for a command, where the menu bar
    /// has it.
    pub fn detail(&self) -> String {
        match self {
            // Where the menu bar has it, or nothing: the name says what it
            // does.
            Self::Command(command) => command
                .place
                .map(|place| place.to_string())
                .unwrap_or_default(),
            Self::CellView(entry) => {
                let path = entry.reference.display_path();
                if entry.description.trim().is_empty() {
                    format!("{path} · {} cellview", entry.view_type.display_name())
                } else {
                    format!("{path} · {}", entry.description)
                }
            }
            Self::Model(entry) => {
                let classification = format!("{} · {}", entry.source, entry.kind);
                if entry.description.trim().is_empty() {
                    classification
                } else {
                    format!("{classification} · {}", entry.description)
                }
            }
            Self::Signal(entry) => format!(
                "{} / {} · {}",
                entry.run_label,
                entry.analysis_label,
                if entry.visible { "plotted" } else { "hidden" }
            ),
        }
    }

    fn search_metadata(&self) -> String {
        match self {
            Self::Command(command) => {
                let spec = command.spec;
                let place = command.place.map(|place| place.to_string());
                format!(
                    "{} {} {} {} {}",
                    spec.key.as_str(),
                    spec.group,
                    command.scope().label(),
                    place.unwrap_or_default(),
                    also_called(spec.key)
                )
            }
            Self::CellView(entry) => format!(
                "{} {} {} {} {} Design cell cellview",
                entry.reference.library,
                entry.reference.cell,
                entry.reference.view,
                entry.view_type.display_name(),
                entry.description
            ),
            Self::Model(entry) => format!(
                "{} {} {} {} {} Models model library",
                entry.model, entry.kind, entry.description, entry.source, entry.library
            ),
            Self::Signal(entry) => format!(
                "{} {} {} Signals signal waveform {}",
                entry.name,
                entry.run_label,
                entry.analysis_label,
                if entry.visible { "plotted" } else { "hidden" }
            ),
        }
    }

    fn shortcut_label(
        &self,
        host: &impl Host,
        platform: CommandPlatform,
        operating_system: egui::os::OperatingSystem,
    ) -> String {
        match self {
            Self::Command(command) => {
                host.shortcut_label(command.key(), platform, operating_system)
            }
            Self::CellView(_) | Self::Model(_) | Self::Signal(_) => String::new(),
        }
    }

    pub fn command(&self) -> Option<CommandKey> {
        match self {
            Self::Command(command) => Some(command.key()),
            Self::CellView(_) | Self::Model(_) | Self::Signal(_) => None,
        }
    }

    fn availability(&self, app: &impl WorkbenchHost) -> CommandAvailability {
        match self {
            Self::Command(command) => app.availability(command.key()),
            Self::CellView(_) | Self::Model(_) | Self::Signal(_) => CommandAvailability::Available,
        }
    }

    pub fn execute(self, app: &mut impl WorkbenchHost) -> Result<(), String> {
        match self {
            Self::Command(command) => {
                app.execute(command.key());
                Ok(())
            }
            Self::CellView(entry) => {
                let exists = app
                    .model()
                    .library_manager
                    .get_library(&entry.reference.library)
                    .and_then(|library| library.get_cell(&entry.reference.cell))
                    .and_then(|cell| cell.get_view(&entry.reference.view))
                    .is_some_and(|view| view.view_type == entry.view_type);
                if !exists {
                    return Err(format!(
                        "Cellview '{}' is no longer present in the current project",
                        entry.reference.display_path()
                    ));
                }
                app.open_cell_view(entry.reference);
                app.workbench_mut()
                    .activate(crate::workbench::state::Workspace::Design);
                Ok(())
            }
            Self::Model(entry) => {
                let exists = app
                    .model()
                    .parts_index()
                    .part_named(&entry.library, &entry.model)
                    .is_some();
                if !exists {
                    return Err(format!(
                        "Model '{}:{}' is no longer present in the loaded catalog",
                        entry.library, entry.model
                    ));
                }
                app.show_catalog_model(&entry.library, entry.model);
                Ok(())
            }
            Self::Signal(entry) => {
                let run_index = app
                    .model()
                    .simulation
                    .retained
                    .runs
                    .iter()
                    .position(|run| run.dataset_id == entry.dataset_id)
                    .ok_or_else(|| {
                        format!(
                            "Result dataset for signal '{}' is no longer loaded",
                            entry.name
                        )
                    })?;
                let analysis_index = app.model().simulation.retained.runs[run_index]
                    .analyses
                    .iter()
                    .position(|analysis| analysis.id == entry.analysis_id)
                    .ok_or_else(|| {
                        format!("Analysis for signal '{}' is no longer loaded", entry.name)
                    })?;
                let waveform_matches = app.model().simulation.retained.runs[run_index].analyses
                    [analysis_index]
                    .waveforms
                    .get(entry.waveform_index)
                    .is_some_and(|waveform| waveform.name == entry.name);
                if !waveform_matches {
                    return Err(format!(
                        "Signal '{}' is no longer present in the selected analysis",
                        entry.name
                    ));
                }

                app.show_signal(run_index, analysis_index, entry.waveform_index);
                Ok(())
            }
        }
    }
}

pub struct PaletteRow {
    pub entry: PaletteEntry,
    marks: Vec<usize>,
    pub blocked: Option<&'static str>,
    shortcut: String,
}

impl PaletteRow {
    pub fn detail(&self) -> String {
        self.blocked.map_or_else(
            || self.entry.detail(),
            |reason| format!("Unavailable: {reason}"),
        )
    }

    pub fn section_label(&self) -> &'static str {
        self.entry.scope().label()
    }
}

pub fn palette_id() -> Id {
    Id::new(PALETTE_ID)
}

pub fn search_id() -> Id {
    palette_id().with("search")
}

fn list_id() -> Id {
    palette_id().with("results")
}

fn scope_id(scope: PaletteScope) -> Id {
    palette_id().with(("scope", scope as u8))
}

pub fn scope_group_id() -> Id {
    palette_id().with("scope-group")
}

fn result_id(index: usize) -> Id {
    palette_id().with(("result", index))
}

/// Everything searchable is a real registry entry, in registry order. The
/// registry already excludes the palette itself, context-only Cancel, and
/// private shell verbs.
pub fn palette_commands(host: &impl Host) -> impl Iterator<Item = PaletteCommand> + '_ {
    host.command_registry()
        .ordered()
        .filter(|spec| spec.flags.contains(CommandFlags::PALETTE_VISIBLE))
        .map(|spec| PaletteCommand {
            spec,
            label: host.label(spec.key),
            icon: host.palette_icon(spec.key),
            place: host.menu_place(spec.key),
        })
}

pub fn command_name(spec: &CommandSpec) -> &'static str {
    spec.label.trim_end_matches('…')
}

/// How well text matches the query (lower sorts first), with matching display
/// character indices for accent rendering.
pub fn match_spans(text: &str, query: &str) -> Option<(u8, Vec<usize>)> {
    if query.is_empty() {
        return Some((3, Vec::new()));
    }
    let text_lower: Vec<char> = text.to_lowercase().chars().collect();
    let query_lower: Vec<char> = query.to_lowercase().chars().collect();

    if let Some(at) = find_chars(&text_lower, &query_lower) {
        let rank = if at == 0 {
            0
        } else if text_lower[at - 1].is_whitespace() {
            1
        } else {
            2
        };
        return Some((rank, (at..at + query_lower.len()).collect()));
    }

    let mut marks = Vec::with_capacity(query_lower.len());
    let mut next = 0;
    for (index, ch) in text_lower.iter().enumerate() {
        if next < query_lower.len() && *ch == query_lower[next] {
            marks.push(index);
            next += 1;
        }
    }
    let starts_at_word_boundary = marks
        .first()
        .is_some_and(|&index| index == 0 || text_lower[index.saturating_sub(1)].is_whitespace());
    (next == query_lower.len() && starts_at_word_boundary).then_some((4, marks))
}

fn find_chars(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&at| haystack[at..at + needle.len()] == *needle)
}

pub fn match_entry(entry: &PaletteEntry, query: &str) -> Option<(u8, Vec<usize>)> {
    let terms = query.split_whitespace().collect::<Vec<_>>();
    if terms.is_empty() {
        return Some((3, Vec::new()));
    }

    let name = entry.name();
    // A workspace is found by its own name: the "Open" its command starts
    // with says what the command does.
    let (verb, own_name) = match entry {
        PaletteEntry::Command(command) if command.opens_a_workspace() => {
            name.split_once(' ').unwrap_or(("", &name))
        }
        _ => ("", &*name),
    };
    let own_start = name.chars().count() - own_name.chars().count();
    let metadata = entry.search_metadata().to_lowercase();
    let mut rank = 0;
    let mut marks = Vec::new();
    for term in terms {
        let found = match_spans(own_name, term)
            .map(|(rank, marks)| (rank, marks.iter().map(|mark| mark + own_start).collect()))
            .into_iter()
            .chain(
                (!verb.is_empty())
                    .then(|| match_spans(&name, term))
                    .flatten(),
            )
            .min_by_key(|(rank, _): &(u8, Vec<usize>)| *rank);
        if let Some((term_rank, term_marks)) = found {
            rank = rank.max(term_rank);
            marks.extend(term_marks);
        } else if metadata.contains(&term.to_lowercase()) {
            rank = rank.max(3);
        } else {
            return None;
        }
    }
    marks.sort_unstable();
    marks.dedup();
    Some((rank, marks))
}

fn palette_entries(app: &impl WorkbenchHost) -> Vec<PaletteEntry> {
    let mut entries = palette_commands(app)
        .map(PaletteEntry::Command)
        .collect::<Vec<_>>();
    entries.extend(library_entries(app));
    entries.extend(signal_entries(app));
    entries
}

/// Every cell view of the design libraries and every model of the model
/// libraries, by name.
fn library_entries(app: &impl WorkbenchHost) -> Vec<PaletteEntry> {
    let mut entries = Vec::new();
    let mut design_libraries = app
        .model()
        .library_manager
        .libraries_by_key()
        .map(|(_, library)| library)
        .collect::<Vec<_>>();
    design_libraries.sort_by(|left, right| left.name.cmp(&right.name));
    for library in design_libraries {
        for cell in library.cells_sorted() {
            for view in cell.views_sorted() {
                entries.push(PaletteEntry::CellView(CellViewEntry {
                    reference: crate::state::CellViewRef::new(
                        &library.name,
                        &cell.name,
                        &view.name,
                    ),
                    view_type: view.view_type,
                    description: cell.description.clone(),
                }));
            }
        }
    }

    // The parts of the project's model files, as the parts index lists
    // them; the RSpice library's bare devices are no file's.
    for part in (app.model().parts_index().parts.iter()).filter(|part| part.listed()) {
        let Some(library) = part.library.clone() else {
            continue;
        };
        entries.push(PaletteEntry::Model(ModelEntry {
            library,
            model: part.name.clone(),
            kind: part.kind.clone(),
            source: part.source_name.clone(),
            description: part.description.clone(),
        }));
    }
    entries
}

/// Every signal of the run in front.
fn signal_entries(app: &impl WorkbenchHost) -> Vec<PaletteEntry> {
    let mut entries = Vec::new();
    if let Some(run) = app.model().simulation.active_run() {
        for analysis in &run.analyses {
            for (waveform_index, waveform) in analysis.waveforms.iter().enumerate() {
                entries.push(PaletteEntry::Signal(SignalEntry {
                    dataset_id: run.dataset_id,
                    analysis_id: analysis.id,
                    waveform_index,
                    name: waveform.name.clone(),
                    run_label: run.label.clone(),
                    analysis_label: analysis.label.clone(),
                    visible: waveform.visible,
                }));
            }
        }
    }
    entries
}

/// The palette's cell views and models, listed again only once a design or
/// model library changes: the palette draws every frame while it is open.
fn listed_libraries(app: &mut impl WorkbenchHost) -> Arc<[PaletteEntry]> {
    let stamps = (
        app.model().library_manager.catalog().stamp(),
        app.model().model_library_manager.content_stamp(),
    );
    if let Some((listed, entries)) = &app.workbench().command_palette.libraries
        && *listed == stamps
    {
        return Arc::clone(entries);
    }
    let entries: Arc<[PaletteEntry]> = library_entries(app).into();
    app.workbench_mut().command_palette.libraries = Some((stamps, Arc::clone(&entries)));
    entries
}

pub fn palette_rows(
    app: &impl WorkbenchHost,
    query: &str,
    scope: PaletteScope,
    platform: CommandPlatform,
    operating_system: egui::os::OperatingSystem,
) -> Vec<PaletteRow> {
    let entries = palette_entries(app);
    rows_of(
        app,
        entries.iter(),
        query,
        scope,
        platform,
        operating_system,
    )
}

/// The rows `entries` give for `query` under `scope`, each entry copied only
/// once it is a row.
fn rows_of<'e>(
    app: &impl WorkbenchHost,
    entries: impl Iterator<Item = &'e PaletteEntry>,
    query: &str,
    scope: PaletteScope,
    platform: CommandPlatform,
    operating_system: egui::os::OperatingSystem,
) -> Vec<PaletteRow> {
    let row = |entry: &PaletteEntry, marks: Vec<usize>| {
        let blocked = match entry.availability(app) {
            CommandAvailability::Available => None,
            CommandAvailability::Disabled(reason) => Some(reason),
            // Hidden is a registry instruction, not a disabled state. It
            // must never leak into search as a visible pseudo-command.
            CommandAvailability::Hidden => return None,
        };
        Some(PaletteRow {
            shortcut: entry.shortcut_label(app, platform, operating_system),
            entry: entry.clone(),
            marks,
            blocked,
        })
    };

    if query.trim().is_empty() {
        if scope != PaletteScope::All {
            return entries
                .filter(|entry| entry.scope() == scope)
                .filter_map(|entry| row(entry, Vec::new()))
                .collect();
        }

        let recents = &app.workbench().command_palette.recent;
        let workspace_scope = match app.workbench().workspace {
            crate::workbench::state::Workspace::Project => PaletteScope::File,
            crate::workbench::state::Workspace::Design => PaletteScope::Design,
            // The library has no menu of its own: Simulate ▸ Setup opens
            // it, and its definitions are consumed by the plan.
            crate::workbench::state::Workspace::Simulate
            | crate::workbench::state::Workspace::Stimulus => PaletteScope::Simulate,
            crate::workbench::state::Workspace::Results => PaletteScope::Results,
            crate::workbench::state::Workspace::Verify => PaletteScope::Verify,
            crate::workbench::state::Workspace::Models
            | crate::workbench::state::Workspace::Netlist => PaletteScope::Tools,
        };
        let mut suggestions = entries
            .enumerate()
            .filter_map(|(registry_index, entry)| {
                let recent_index = entry
                    .command()
                    .and_then(|command| recents.iter().position(|candidate| *candidate == command));
                let in_context = entry.scope() == workspace_scope;
                let navigates =
                    matches!(entry, PaletteEntry::Command(command) if command.navigates());
                let has_shortcut = !entry
                    .shortcut_label(app, platform, operating_system)
                    .is_empty();
                (recent_index.is_some() || in_context || navigates || has_shortcut).then_some((
                    registry_index,
                    recent_index,
                    (in_context, navigates),
                    has_shortcut,
                    entry,
                ))
            })
            .collect::<Vec<_>>();
        suggestions.sort_by_key(
            |(registry_index, recent_index, (in_context, navigates), has_shortcut, _)| {
                let context_rank = if *in_context {
                    0
                } else if *has_shortcut {
                    1
                } else if *navigates {
                    2
                } else {
                    3
                };
                (
                    recent_index.unwrap_or(usize::MAX),
                    context_rank,
                    *registry_index,
                )
            },
        );
        return suggestions
            .into_iter()
            .take(SUGGESTION_LIMIT)
            .filter_map(|(_, _, _, _, entry)| row(entry, Vec::new()))
            .collect();
    }

    let mut ranked = entries
        .filter(|entry| scope == PaletteScope::All || entry.scope() == scope)
        .filter_map(|entry| {
            let (rank, marks) = match_entry(entry, query)?;
            row(entry, marks).map(|row| (rank, row))
        })
        .collect::<Vec<_>>();
    // A workspace leads the entries that match as well as it does: a page of
    // another can have its name, as Simulate's Models does. The rest keep the
    // order of the command registry and the resource catalogs.
    ranked.sort_by_key(|(rank, row)| {
        let workspace = matches!(
            &row.entry,
            PaletteEntry::Command(command) if command.opens_a_workspace()
        );
        (*rank, !workspace)
    });
    ranked.into_iter().map(|(_, row)| row).collect()
}

pub fn render_command_palette(app: &mut impl WorkbenchHost, ctx: &Context) {
    if !app.workbench().command_palette.open {
        crate::ui::input::InputScope::discard(ctx, palette_id());
        return;
    }
    let _opening_input = crate::ui::input::InputScope::enter(ctx, palette_id());

    let viewport = ctx.content_rect();
    let t = Tokens::get(ctx);
    let layout = PaletteLayout::resolve(viewport);
    let regions = layout.regions();
    let c = t.color;
    let area_id = palette_id();
    let focus_state_id = area_id.with("focus-state");
    let scope_state_id = area_id.with("scope-state");
    let opened_this_pass = begin_focus_session(ctx, focus_state_id);

    let mut scope = ctx
        .data(|data| data.get_temp::<PaletteScope>(scope_state_id))
        .unwrap_or_default();
    if opened_this_pass {
        scope = app
            .workbench_mut()
            .command_palette
            .initial_scope
            .take()
            .as_deref()
            .and_then(PaletteScope::from_label)
            .unwrap_or(PaletteScope::All);
    }

    let focused_before = ctx.memory(|memory| memory.focused());
    let focused_scope = PaletteScope::ALL
        .iter()
        .position(|candidate| focused_before == Some(scope_id(*candidate)));
    let keys = PaletteKeys::take(ctx, focused_scope.is_some());
    if let Some(index) = focused_scope {
        let next = if keys.scope_previous {
            index.checked_sub(1).unwrap_or(PaletteScope::ALL.len() - 1)
        } else if keys.scope_next {
            (index + 1) % PaletteScope::ALL.len()
        } else {
            index
        };
        if next != index {
            scope = PaletteScope::ALL[next];
            app.workbench_mut().command_palette.selected = 0;
            ctx.memory_mut(|memory| memory.request_focus(scope_id(scope)));
        } else if keys.activate {
            scope = PaletteScope::ALL[index];
            app.workbench_mut().command_palette.selected = 0;
        }
    }

    let area = egui::Area::new(area_id)
        .kind(UiKind::Modal)
        .order(Order::Foreground)
        .fixed_pos(viewport.min)
        .sense(Sense::focusable_noninteractive());
    let modal_layer = area.layer();
    ctx.memory_mut(|memory| memory.set_modal_layer(modal_layer));
    if opened_this_pass || !focus_is_within_modal(ctx, modal_layer) {
        ctx.memory_mut(|memory| {
            memory.request_focus(search_id());
            if opened_this_pass {
                memory.move_focus(FocusDirection::None);
            }
        });
    }

    let mut run = None;
    let mut activate_handled = focused_scope.is_some() && keys.activate;
    let mut search_response_id = None;
    let mut active_result_id = None;
    // One list a frame: the libraries' part is kept while they stand, and
    // only commands can be hidden.
    let commands = palette_commands(app)
        .map(PaletteEntry::Command)
        .collect::<Vec<_>>();
    let libraries = listed_libraries(app);
    let signals = signal_entries(app);
    let local_index_count = commands
        .iter()
        .filter(|entry| entry.availability(app) != CommandAvailability::Hidden)
        .count()
        + libraries.len()
        + signals.len();
    let area_response = area.show(ctx, |ui| {
        // A pointer-only scrim blocks the workbench without polluting the
        // keyboard or assistive-technology focus order.
        ui.allocate_rect(
            viewport,
            Sense::click_and_drag().difference(Sense::focusable_noninteractive()),
        );
        let backdrop = if t.mode == Mode::Dark {
            egui::Color32::from_rgba_unmultiplied(2, 6, 8, 158)
        } else {
            egui::Color32::from_rgba_unmultiplied(41, 46, 50, 97)
        };
        ui.painter().rect_filled(viewport, 0.0, backdrop);
        ui.painter().add(t.shadow().as_shape(layout.surface, 8.0));
        ui.painter().rect(
            layout.surface,
            8.0,
            c.bg_elevated,
            Stroke::new(1.0, c.border_strong),
            egui::StrokeKind::Inside,
        );

        let mut surface = ui.new_child(
            UiBuilder::new()
                .max_rect(layout.surface.shrink(1.0))
                .layout(egui::Layout::top_down(Align::Min)),
        );
        surface.set_clip_rect(layout.surface.shrink(1.0));

        let search_response = render_search_row(
            &mut surface,
            regions.search,
            &mut app.workbench_mut().command_palette.query,
        );
        search_response_id = Some(search_response.id);
        if search_response.changed() {
            app.workbench_mut().command_palette.selected = 0;
        }
        if app.workbench().command_palette.want_focus || opened_this_pass {
            search_response.request_focus();
            app.workbench_mut().command_palette.want_focus = false;
        }

        let scope_changed = render_scope_row(
            &mut surface,
            regions.scope,
            layout.narrow,
            &mut scope,
            focused_before,
            keys.activate,
        );
        if scope_changed {
            app.workbench_mut().command_palette.selected = 0;
        }

        let rows = rows_of(
            app,
            commands
                .iter()
                .chain(libraries.iter())
                .chain(signals.iter()),
            &app.workbench().command_palette.query,
            scope,
            crate::workbench::app_state::session::shortcuts::runtime_command_platform(ctx),
            ctx.os(),
        );
        let selected = &mut app.workbench_mut().command_palette.selected;
        if rows.is_empty() {
            *selected = 0;
        } else {
            *selected = (*selected).min(rows.len() - 1);
            if keys.next {
                *selected = (*selected + 1) % rows.len();
            }
            if keys.previous {
                *selected = selected.checked_sub(1).unwrap_or(rows.len() - 1);
            }
            active_result_id = Some(result_id(*selected));
        }

        let focused_result = rows
            .iter()
            .enumerate()
            .find(|(index, _)| focused_before == Some(result_id(*index)))
            .map(|(index, row)| (index, row.entry.clone(), row.blocked.is_none()));
        if keys.activate
            && focused_scope.is_none()
            && let Some((index, entry, runnable)) = focused_result
        {
            activate_handled = true;
            *selected = index;
            if runnable {
                run = Some(entry);
            }
        }

        let clicked = render_results(
            &mut surface,
            regions.results,
            &rows,
            *selected,
            keys.previous || keys.next,
        );
        if clicked.is_some() {
            run = clicked;
        }

        if keys.activate && !activate_handled && run.is_none() {
            run = rows
                .get(*selected)
                .filter(|row| row.blocked.is_none())
                .map(|row| row.entry.clone());
        }

        render_footer(
            &mut surface,
            regions.footer,
            layout.narrow,
            rows.len(),
            local_index_count,
            app.workbench().command_palette.query.trim().is_empty() && scope == PaletteScope::All,
        );
    });

    area_response
        .response
        .widget_info(|| WidgetInfo::labeled(WidgetType::Window, true, DIALOG_LABEL));
    ctx.accesskit_node_builder(area_response.response.id, |node| {
        node.set_role(egui::accesskit::Role::Dialog);
        node.set_label(DIALOG_LABEL);
        node.set_description(DIALOG_DESCRIPTION);
        node.set_modal();
    });

    if let Some(search_response_id) = search_response_id {
        ctx.accesskit_node_builder(search_response_id, |node| {
            node.set_role(egui::accesskit::Role::ComboBox);
            node.set_label("Command search");
            node.set_description(DIALOG_DESCRIPTION);
            node.set_expanded(true);
            node.set_controls([list_id().accesskit_id()]);
            if let Some(active_result_id) = active_result_id {
                node.set_active_descendant(active_result_id.accesskit_id());
            } else {
                node.clear_active_descendant();
            }
        });
    }

    ctx.data_mut(|data| data.insert_temp(scope_state_id, scope));

    let close = keys.close || run.is_some();
    if close {
        let route_owned = app.workbench().command_palette.route_owned;
        app.workbench_mut().command_palette.close();
        ctx.data_mut(|data| {
            data.remove_temp::<PaletteScope>(scope_state_id);
        });
        restore_focus(ctx, focus_state_id, search_id(), modal_layer);
        if route_owned {
            app.workbench_mut().close_route_owned_transient(
                crate::workbench::routing::surface_catalog::SurfaceId::CommandPalette,
            );
        }
    }

    if let Some(entry) = run {
        if let Some(command) = entry.command() {
            let recent = &mut app.workbench_mut().command_palette.recent;
            recent.retain(|candidate| *candidate != command);
            recent.insert(0, command);
            recent.truncate(MAX_RECENT);
        }
        if let Err(error) = entry.execute(app) {
            app.workbench_mut().prompt_warning(error);
        }
    }
}

fn render_search_row(surface: &mut Ui, rect: Rect, query: &mut String) -> egui::Response {
    let t = Tokens::get(surface.ctx());
    let c = t.color;
    surface.painter().rect_filled(rect, 0.0, c.bg_inset);
    surface
        .painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, c.border));

    let search_icon =
        Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), vec2(16.0, 16.0));
    paint_search_icon(surface, search_icon, c.text_dim);

    let escape_width = kbd_width(surface, "Esc", 18.0);
    let escape_rect = Rect::from_center_size(
        pos2(rect.right() - 12.0 - escape_width * 0.5, rect.center().y),
        vec2(escape_width, 18.0),
    );
    paint_kbd(surface, escape_rect, "Esc", 11.0);

    let input_rect = Rect::from_min_max(
        pos2(search_icon.right() + 9.0, rect.top() + 1.0),
        pos2(escape_rect.left() - 9.0, rect.bottom() - 1.0),
    );
    let mut input_ui = surface.new_child(
        UiBuilder::new()
            .max_rect(input_rect)
            .layout(egui::Layout::left_to_right(Align::Center)),
    );
    let response = input_ui.add_sized(
        input_rect.size(),
        egui::TextEdit::singleline(query)
            .id(search_id())
            .font(theme::field_sans())
            .hint_text("Search commands, cells, signals, models…")
            // The frame holds the inset: a field given a frame of its own
            // ignores `margin`.
            .frame(egui::Frame::NONE.inner_margin(SEARCH_FIELD_MARGIN))
            .vertical_align(Align::Center),
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::ComboBox, true, "Command search"));
    theme::paint_focus_ring(surface, &response, input_rect);
    response
}

fn render_scope_row(
    surface: &mut Ui,
    rect: Rect,
    narrow: bool,
    selected: &mut PaletteScope,
    focused_before: Option<Id>,
    activate: bool,
) -> bool {
    let t = Tokens::get(surface.ctx());
    let c = t.color;
    surface.painter().rect_filled(rect, 0.0, c.bg_elevated);
    surface
        .painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, c.border));
    let group_response = surface.interact(rect, scope_group_id(), Sense::hover());
    group_response
        .widget_info(|| WidgetInfo::labeled(WidgetType::RadioGroup, true, "Search scopes"));
    surface
        .ctx()
        .accesskit_node_builder(group_response.id, |node| {
            node.set_role(egui::accesskit::Role::RadioGroup);
            node.set_label("Search scopes");
        });

    let chip_height = if narrow {
        tokens::TOUCH_TARGET
    } else {
        SCOPE_CHIP_HEIGHT
    };
    let inner = Rect::from_min_max(
        pos2(rect.left() + 10.0, rect.top() + 7.0),
        pos2(
            rect.right() - 10.0,
            (rect.top() + 7.0 + chip_height).min(rect.bottom()),
        ),
    );
    let mut host = surface.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(Align::Center))
            .accessibility_parent(scope_group_id()),
    );
    let mut changed = false;
    egui::ScrollArea::horizontal()
        .id_salt(palette_id().with("scope-scroll"))
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .auto_shrink([false, false])
        .show(&mut host, |ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                for scope in PaletteScope::ALL {
                    let label = scope.label();
                    let text_width = ui.fonts_mut(|fonts| {
                        fonts
                            .layout_no_wrap(
                                label.to_owned(),
                                theme::sans(tokens::FS_0, FontWeight::Regular),
                                c.text,
                            )
                            .size()
                            .x
                    });
                    let width = (text_width + 16.0).ceil();
                    let (_, chip_rect) = ui.allocate_space(vec2(width, chip_height));
                    let response = ui.interact(chip_rect, scope_id(scope), Sense::click());
                    let active = *selected == scope;
                    response.widget_info(|| {
                        WidgetInfo::selected(WidgetType::RadioButton, true, active, label)
                    });
                    ui.ctx().accesskit_node_builder(response.id, |node| {
                        node.set_role(egui::accesskit::Role::RadioButton);
                        node.set_label(label);
                        node.set_selected(active);
                    });
                    let fill = if active {
                        c.bg_active
                    } else if response.hovered() {
                        c.bg_hover
                    } else {
                        egui::Color32::TRANSPARENT
                    };
                    if fill != egui::Color32::TRANSPARENT {
                        ui.painter().rect_filled(chip_rect, 2.0, fill);
                    }
                    if active {
                        ui.painter().rect_stroke(
                            chip_rect,
                            2.0,
                            Stroke::new(1.0, c.border_strong),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().hline(
                            (chip_rect.left() + 1.0)..=(chip_rect.right() - 1.0),
                            chip_rect.bottom() - 1.0,
                            Stroke::new(2.0, c.accent),
                        );
                    }
                    ui.painter().text(
                        chip_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        label,
                        theme::sans(tokens::FS_0, FontWeight::Regular),
                        if active { c.text } else { c.text_dim },
                    );
                    theme::paint_focus_ring(ui, &response, chip_rect);

                    if response.clicked() || (activate && focused_before == Some(scope_id(scope))) {
                        changed |= *selected != scope;
                        *selected = scope;
                        if response.clicked() {
                            ui.memory_mut(|memory| memory.request_focus(search_id()));
                        }
                    }
                }
            });
        });
    changed
}

fn render_results(
    surface: &mut Ui,
    rect: Rect,
    rows: &[PaletteRow],
    selected: usize,
    keyboard_moved: bool,
) -> Option<PaletteEntry> {
    let c = Tokens::get(surface.ctx()).color;
    surface.painter().rect_filled(rect, 0.0, c.bg_elevated);
    let list_response = surface.interact(rect, list_id(), Sense::hover());
    list_response.widget_info(|| WidgetInfo::labeled(WidgetType::Other, true, "Matching commands"));
    surface
        .ctx()
        .accesskit_node_builder(list_response.id, |node| {
            node.set_role(egui::accesskit::Role::ListBox);
            node.set_label("Matching commands");
        });

    let mut list_ui = surface.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(Align::Min))
            .accessibility_parent(list_id()),
    );
    list_ui.spacing_mut().item_spacing.y = 0.0;
    let mut run = None;
    egui::ScrollArea::vertical()
        .id_salt(palette_id().with("result-scroll"))
        .auto_shrink([false, false])
        .show(&mut list_ui, |ui| {
            ui.set_min_width(rect.width());
            ui.add_space(5.0);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                let available = (ui.available_width() - 10.0).max(1.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(5.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.set_width(available);
                        if rows.is_empty() {
                            render_empty_results(ui, available);
                        } else {
                            let mut previous_section = None;
                            for (index, row) in rows.iter().enumerate() {
                                let section = row.section_label();
                                if previous_section != Some(section) {
                                    render_group_label(ui, section, available);
                                    previous_section = Some(section);
                                }
                                let response =
                                    render_result_row(ui, row, index, index == selected, available);
                                if index == selected && keyboard_moved {
                                    response.scroll_to_me(Some(Align::Center));
                                }
                                if row.blocked.is_none() && response.clicked() {
                                    run = Some(row.entry.clone());
                                }
                            }
                        }
                    });
                    ui.add_space(5.0);
                });
            });
            ui.add_space(5.0);
        });
    run
}

fn render_empty_results(ui: &mut Ui, width: f32) {
    let c = Tokens::get(ui.ctx()).color;
    let (rect, response) = ui.allocate_exact_size(vec2(width, RESULT_ROW_HEIGHT), Sense::hover());
    response.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Label,
            true,
            "No matching command, cellview, model, or signal",
        )
    });
    ui.painter().text(
        pos2(rect.left() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "No matching command, cellview, model, or signal.",
        theme::sans(tokens::FS_0, FontWeight::Regular),
        c.text_faint,
    );
}

fn render_group_label(ui: &mut Ui, label: &str, width: f32) {
    let c = Tokens::get(ui.ctx()).color;
    let (rect, response) = ui.allocate_exact_size(vec2(width, RESULT_GROUP_HEIGHT), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, label));
    let label = label.to_uppercase();
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &label,
        0.0,
        egui::TextFormat {
            font_id: theme::mono(tokens::FS_0, FontWeight::Medium),
            color: c.text_faint,
            extra_letter_spacing: 0.08 * tokens::FS_0,
            ..Default::default()
        },
    );
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    ui.painter().galley(
        pos2(rect.left() + 8.0, rect.center().y - galley.size().y * 0.5),
        galley,
        c.text_faint,
    );
}

fn render_result_row(
    ui: &mut Ui,
    row: &PaletteRow,
    index: usize,
    selected: bool,
    width: f32,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let (_, rect) = ui.allocate_space(vec2(width, RESULT_ROW_HEIGHT));
    let response = ui.interact(rect, result_id(index), Sense::click());
    let name = row.entry.name();
    let detail = row.detail();
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::SelectableLabel,
            row.blocked.is_none(),
            selected,
            name.as_ref(),
        )
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::ListBoxOption);
        node.set_label(name.as_ref());
        node.set_description(detail.clone());
        node.set_selected(selected);
        if row.blocked.is_some() {
            node.set_disabled();
        }
        let shortcut = row.shortcut.as_str();
        if !shortcut.is_empty() && row.blocked.is_none() {
            node.set_keyboard_shortcut(shortcut);
        }
    });

    if selected || response.hovered() {
        ui.painter().rect_filled(rect, 4.0, c.bg_hover);
    }
    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
            0.0,
            c.accent,
        );
    }

    let icon_rect = Rect::from_center_size(
        pos2(
            rect.left() + 8.0 + RESULT_ICON_COLUMN * 0.5,
            rect.center().y,
        ),
        vec2(RESULT_ICON_SIDE, RESULT_ICON_SIDE),
    );
    ui.painter().rect(
        icon_rect,
        3.0,
        c.bg_inset,
        Stroke::new(1.0, c.border),
        egui::StrokeKind::Inside,
    );
    row_icon(&row.entry).paint(
        ui.painter(),
        icon_rect.shrink(5.0),
        if row.blocked.is_some() {
            c.text_faint
        } else {
            c.accent
        },
    );

    let trailing = if row.blocked.is_some() {
        "Unavailable"
    } else {
        row.shortcut.as_str()
    };
    let trailing_width = if trailing.is_empty() {
        0.0
    } else if row.blocked.is_some() {
        ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(
                    trailing.to_owned(),
                    theme::mono(tokens::FS_0, FontWeight::Regular),
                    c.text_faint,
                )
                .size()
                .x
        })
    } else {
        kbd_width(ui, trailing, 18.0)
    };
    let trailing_rect = Rect::from_center_size(
        pos2(rect.right() - 8.0 - trailing_width * 0.5, rect.center().y),
        vec2(trailing_width, 18.0),
    );
    if !trailing.is_empty() {
        if row.blocked.is_some() {
            ui.painter().text(
                trailing_rect.center(),
                egui::Align2::CENTER_CENTER,
                trailing,
                theme::mono(tokens::FS_0, FontWeight::Regular),
                c.text_faint,
            );
        } else {
            paint_kbd(ui, trailing_rect, trailing, tokens::FS_0);
        }
    }

    let body_left = rect.left() + 8.0 + RESULT_ICON_COLUMN + 9.0;
    let body_right = if trailing.is_empty() {
        rect.right() - 8.0
    } else {
        trailing_rect.left() - 9.0
    };
    let body_rect = Rect::from_min_max(
        pos2(body_left, rect.top() + 4.0),
        pos2(body_right.max(body_left), rect.bottom() - 4.0),
    );
    let painter = ui.painter().with_clip_rect(body_rect);
    let base_color = if row.blocked.is_some() {
        c.text_faint
    } else {
        c.text
    };
    let name_galley = matched_name_galley(ui, &name, &row.marks, base_color, c.accent);
    if detail.is_empty() {
        // A command no menu lists has no second line: its name stands
        // alone, centred on the row as the icon is.
        let top = rect.center().y - name_galley.size().y * 0.5;
        painter.galley(pos2(body_rect.left(), top), name_galley, base_color);
    } else {
        painter.galley(body_rect.min, name_galley, base_color);
        painter.text(
            pos2(body_rect.left(), body_rect.top() + 15.0),
            egui::Align2::LEFT_TOP,
            detail,
            theme::sans(tokens::FS_0, FontWeight::Regular),
            c.text_faint,
        );
    }

    theme::paint_focus_ring(ui, &response, rect);
    if row.blocked.is_none() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response.on_hover_cursor(egui::CursorIcon::NotAllowed)
    }
}

fn matched_name_galley(
    ui: &mut Ui,
    name: &str,
    marks: &[usize],
    base_color: egui::Color32,
    accent: egui::Color32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    let mut next_mark = 0;
    for (index, ch) in name.chars().enumerate() {
        let marked = next_mark < marks.len() && marks[next_mark] == index;
        if marked {
            next_mark += 1;
        }
        let mut buffer = [0_u8; 4];
        job.append(
            ch.encode_utf8(&mut buffer),
            0.0,
            egui::TextFormat {
                font_id: theme::sans(
                    tokens::FS_0,
                    if marked {
                        FontWeight::Medium
                    } else {
                        FontWeight::Regular
                    },
                ),
                color: if marked { accent } else { base_color },
                ..Default::default()
            },
        );
    }
    ui.fonts_mut(|fonts| fonts.layout_job(job))
}

pub fn row_icon(entry: &PaletteEntry) -> Icon {
    let PaletteEntry::Command(command) = entry else {
        return match entry {
            PaletteEntry::CellView(_) => Icon::Schematic,
            PaletteEntry::Model(_) => Icon::Library,
            PaletteEntry::Signal(_) => Icon::Results,
            PaletteEntry::Command(_) => unreachable!("command handled above"),
        };
    };
    command.icon.unwrap_or_else(|| match command.scope() {
        _ if command.navigates() => Icon::Folder,
        PaletteScope::Design => Icon::Schematic,
        PaletteScope::Simulate => Icon::Simulate,
        PaletteScope::Results => Icon::Results,
        PaletteScope::Verify => Icon::Check,
        PaletteScope::Tools => Icon::Library,
        PaletteScope::Signals => Icon::Probe,
        PaletteScope::Help => Icon::Brand,
        PaletteScope::All
        | PaletteScope::File
        | PaletteScope::Edit
        | PaletteScope::View
        | PaletteScope::Window => Icon::File,
    })
}

fn render_footer(
    surface: &mut Ui,
    rect: Rect,
    narrow: bool,
    shown: usize,
    local_index_count: usize,
    suggestions: bool,
) {
    let c = Tokens::get(surface.ctx()).color;
    surface.painter().rect_filled(rect, 0.0, c.bg_panel);
    surface
        .painter()
        .hline(rect.x_range(), rect.top(), Stroke::new(1.0, c.border));
    let provider = format!(
        "{shown} {} · {local_index_count} searchable",
        if suggestions { "suggested" } else { "shown" }
    );
    let provider_galley = surface.fonts_mut(|fonts| {
        fonts.layout_no_wrap(
            provider,
            theme::sans(tokens::FS_0, FontWeight::Regular),
            c.text_faint,
        )
    });

    if narrow {
        surface.painter().galley(
            rect.center() - provider_galley.size() * 0.5,
            provider_galley,
            c.text_faint,
        );
        return;
    }

    let provider_pos = pos2(
        rect.right() - 10.0 - provider_galley.size().x,
        rect.center().y - provider_galley.size().y * 0.5,
    );
    surface
        .painter()
        .galley(provider_pos, provider_galley, c.text_faint);

    let mut x = rect.left() + 10.0;
    x = paint_footer_hint(surface, rect, x, &["↑", "↓"], "navigate");
    x += 13.0;
    x = paint_footer_hint(surface, rect, x, &["Enter"], "open");
    x += 13.0;
    let _ = paint_footer_hint(surface, rect, x, &["Tab"], "actions");
}

fn paint_footer_hint(ui: &mut Ui, rect: Rect, mut x: f32, keys: &[&str], label: &str) -> f32 {
    let c = Tokens::get(ui.ctx()).color;
    for key in keys {
        let width = kbd_width(ui, key, 16.0);
        let key_rect =
            Rect::from_center_size(pos2(x + width * 0.5, rect.center().y), vec2(width, 16.0));
        paint_kbd(ui, key_rect, key, tokens::FS_0);
        x += width + 2.0;
    }
    let galley = ui.fonts_mut(|fonts| {
        fonts.layout_no_wrap(
            label.to_owned(),
            theme::sans(tokens::FS_0, FontWeight::Regular),
            c.text_faint,
        )
    });
    ui.painter().galley(
        pos2(x, rect.center().y - galley.size().y * 0.5),
        galley.clone(),
        c.text_faint,
    );
    x + galley.size().x
}

fn kbd_width(ui: &mut Ui, text: &str, height: f32) -> f32 {
    let c = Tokens::get(ui.ctx()).color;
    let text_width = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(
                text.to_owned(),
                theme::mono(tokens::FS_0, FontWeight::Regular),
                c.text_faint,
            )
            .size()
            .x
    });
    (text_width + if height <= 16.0 { 6.0 } else { 8.0 }).max(if height <= 16.0 {
        18.0
    } else {
        19.0
    })
}

fn paint_kbd(ui: &mut Ui, rect: Rect, text: &str, font_size: f32) {
    let c = Tokens::get(ui.ctx()).color;
    ui.painter().rect(
        rect,
        3.0,
        c.bg_panel_2,
        Stroke::new(1.0, c.border),
        egui::StrokeKind::Inside,
    );
    ui.painter().hline(
        (rect.left() + 1.0)..=(rect.right() - 1.0),
        rect.bottom() - 1.0,
        Stroke::new(1.0, c.border_strong),
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        theme::mono(font_size, FontWeight::Regular),
        c.text_faint,
    );
}

fn paint_search_icon(ui: &Ui, rect: Rect, color: egui::Color32) {
    let center = pos2(rect.left() + 6.5, rect.top() + 6.5);
    ui.painter()
        .circle_stroke(center, 4.5, Stroke::new(1.4, color));
    ui.painter().line_segment(
        [
            center + vec2(3.2, 3.2),
            rect.right_bottom() - vec2(1.0, 1.0),
        ],
        Stroke::new(1.4, color),
    );
}

fn begin_focus_session(ctx: &Context, state_id: Id) -> bool {
    let pass = ctx.cumulative_pass_nr();
    let current_focus = ctx.memory(|memory| memory.focused());
    ctx.data_mut(|data| {
        let previous = data.get_temp::<PaletteFocusState>(state_id);
        let continuing =
            previous.is_some_and(|state| pass <= state.last_seen_pass.saturating_add(1));
        let state = match previous {
            Some(mut state) if continuing => {
                state.last_seen_pass = pass;
                state
            }
            _ => PaletteFocusState {
                prior_focus: current_focus,
                last_seen_pass: pass,
            },
        };
        data.insert_temp(state_id, state);
        !continuing
    })
}

fn restore_focus(ctx: &Context, state_id: Id, search: Id, modal_layer: egui::LayerId) {
    let state = ctx.data_mut(|data| data.remove_temp::<PaletteFocusState>(state_id));
    let prior = state.and_then(|state| state.prior_focus).filter(|prior| {
        *prior != search
            && ctx.read_response(*prior).is_some_and(|response| {
                response.layer_id != modal_layer
                    && response.enabled()
                    && response.sense.is_focusable()
            })
    });
    ctx.memory_mut(|memory| {
        if let Some(current) = memory.focused() {
            memory.surrender_focus(current);
        }
        if let Some(prior) = prior {
            memory.request_focus(prior);
        }
    });
}
