//! The Stimulus Library's browser: the project's stimuli, grouped by type
//! and shown as the waveforms they are.
//!
//! A list that states only a name makes the reader open fourteen stimuli to
//! find the one they meant. So every row leads with the stimulus's own
//! waveform as the project holds it, evaluated once by the engine's own
//! evaluator and held against what draws it: the same picture, from the same
//! painter, the link dialog's pick list shows at the same size.
//!
//! The rows are the kit's list rows, as Simulate's tests list draws its
//! tests: a click opens a stimulus, Ctrl+click and Shift+click select
//! several, which the row menu, Delete, Duplicate, Copy and Export act on
//! together, and a double-click or F2 renames one in place. Up and Down
//! open the stimulus above or below.
//!
//! Nothing here decides a fact. The groups are `StimulusFamily::ALL`, the key
//! figure is `placed_sources::source_key_figure_spelled`, the use counts are
//! the whole project's through `Model::stimulus_use_index`, and a row's
//! problems are the ones the Problems page lists about it, read once per
//! change of the stimulus through `StimulusReadings`. This module
//! owns where those land and which press changes which of them.
//!
//! The scope and order above the tree and the problem count below it are
//! bands rather than rows inside the scroll: a scope a reader has to scroll
//! to reach is a scope they will not find, and a footer inside the list
//! leaves the moment the list is longer than the dock.

mod row;

#[cfg(any(test, feature = "test-support"))]
pub mod tests;

use std::sync::Arc;

use egui::{Key, Modifiers, Rect, ScrollArea, Sense, Ui, UiBuilder};
use rspice_core::netlist::SourceRules;
use rspice_ui_kit::arranged::Noted as _;
use rspice_vocabulary::natural_order::natural_cmp;

use crate::properties::source_preview;
use crate::simulation::placed_sources;
use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusFamily, StimulusId, StimulusKind,
};
use crate::ui::accessibility::counted;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::EditOutcome;
use crate::ui::widgets::{ListRename, ListRow, row_menu_popup};
use crate::workbench::MessageId;
use crate::workbench::app::actions::stimulus as stimulus_actions;
use crate::workbench::app_state::design_history::StimulusUseIndex;
use crate::workbench::design::DesignFeature;
use crate::workbench::design::commands::DesignCommand;
use crate::workbench::docks::navigator::stimulus_browser_state::{
    StimulusBrowserState, StimulusOrder, StimulusRename, StimulusScope,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::localization::MessageCatalog;
use crate::workbench::state::{NavigatorTreeNode, Workspace};
use crate::workbench::surfaces::stimulus::{StimulusReadings, StoredReading, new_menu};

use super::super::super::design_system::{Problem, WorkbenchIcon, labeled_icon_button};
use crate::workbench::docks::navigator::{empty_navigator_row, nav_matches};

/// The scope and order band, and the problem band under the tree.
const SCOPE_BAND: f32 = 34.0;
const FOOTER_BAND: f32 = 30.0;
/// The inset every band keeps from the dock's edges.
const INSET: f32 = 8.0;
/// Air between the scope and the view options.
const BAND_GAP: f32 = 4.0;

/// One type's run of stimuli.
struct Group {
    family: StimulusFamily,
    rows: Vec<Row>,
}

/// One stimulus, resolved before anything is painted.
struct Row {
    /// The stimulus as the library holds it, which its mini is found by.
    definition: Arc<StimulusDefinition>,
    name: String,
    /// What the mini shows if this stimulus has no curve.
    gap: source_preview::MiniGap,
    /// `I · 1 kHz · 2 uses`, or how many problems it has.
    meta: String,
    /// The mark of its worst problem.
    problem: Option<Problem>,
}

impl Row {
    fn id(&self) -> StimulusId {
        self.definition.id()
    }
}

/// The list as it was last resolved, and what it was resolved from.
///
/// Every row reads the stimulus, what the library's readings say about it
/// and who uses it, and the list as a whole reads the filter, the scope and
/// the order; resolved on every frame, that was a name, a figure and a line
/// of words built per stimulus per frame. So the scope's counts are kept
/// against the library, the rules its readings were read by and the use
/// index, and the groups against those and what the reader asked of the
/// list; a frame that changed none of them builds nothing. The waveform
/// each row draws is the browser's own, found on the frame it is drawn.
#[derive(Default)]
pub struct Listing {
    counts: Option<(Read, ScopeCounts)>,
    groups: Option<(Read, Narrowing, Arc<Vec<Group>>)>,
}

/// A copy of the browser lists again, rather than share rows it does not own.
impl Clone for Listing {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for Listing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Listing").finish_non_exhaustive()
    }
}

/// What every row reads: the library by its stamp, the rules its readings
/// were read by, and who uses each stimulus, by the index's identity.
#[derive(Clone)]
struct Read {
    library: u64,
    rules: SourceRules,
    uses: Arc<StimulusUseIndex>,
}

impl Read {
    fn is(&self, other: &Self) -> bool {
        self.library == other.library
            && self.rules == other.rules
            && Arc::ptr_eq(&self.uses, &other.uses)
    }
}

/// How the reader narrowed and ordered the list: the filter as typed, the
/// scope and the order; and the words its lines are said in.
struct Narrowing {
    filter: String,
    scope: StimulusScope,
    order: StimulusOrder,
    messages: MessageCatalog,
}

/// [`Narrowing`] as this frame asks it, the filter borrowed.
type Narrowed<'a> = (&'a str, StimulusScope, StimulusOrder, MessageCatalog);

impl Narrowing {
    fn is(&self, (filter, scope, order, messages): Narrowed<'_>) -> bool {
        self.filter == filter
            && self.scope == scope
            && self.order == order
            && self.messages == messages
    }
}

impl Listing {
    /// The scope's counts over the library `read` describes: `count`'s
    /// answer, asked again only once `read` has changed.
    fn counts(&mut self, read: &Read, count: impl FnOnce() -> ScopeCounts) -> ScopeCounts {
        if let Some((held, counts)) = &self.counts
            && held.is(read)
        {
            return *counts;
        }
        let counts = count();
        self.counts = Some((read.clone(), counts));
        counts
    }

    /// The groups and their rows for the library `read` describes, narrowed
    /// and ordered as `narrowed` asks: `list`'s answer, asked again only once
    /// either has changed.
    fn groups(
        &mut self,
        read: Read,
        narrowed: Narrowed<'_>,
        list: impl FnOnce() -> Vec<Group>,
    ) -> Arc<Vec<Group>> {
        if let Some((held, narrowing, groups)) = &self.groups
            && held.is(&read)
            && narrowing.is(narrowed)
        {
            return Arc::clone(groups);
        }
        let groups = Arc::new(list());
        let (filter, scope, order, messages) = narrowed;
        let narrowing = Narrowing {
            filter: filter.to_owned(),
            scope,
            order,
            messages,
        };
        self.groups = Some((read, narrowing, Arc::clone(&groups)));
        groups
    }
}

/// What the reader asked of the browser this frame, carried out once it has
/// drawn so no row changes the library under the rows after it.
enum Asked {
    /// Open the stimulus alone.
    Open(StimulusId),
    /// Ctrl+click (`toggle`) or Shift+click on a stimulus's row.
    Pick { id: StimulusId, toggle: bool },
    /// Fold or unfold a type's group.
    Fold(StimulusFamily),
    /// Make a stimulus of a type driving a quantity.
    New(StimulusFamily, StimulusKind),
    /// Put a stimulus's name in its row, ready to type.
    StartRename(StimulusId),
    /// Name a stimulus what was typed into its row; whether it was given
    /// with Enter rather than by leaving the field.
    Rename(StimulusId, String, bool),
    /// Copy the stimuli into new ones.
    Duplicate(Vec<StimulusId>),
    /// Delete the stimuli, asking first where it must.
    Delete(Vec<StimulusId>),
    /// Copy the stimuli to the clipboard.
    Copy(Vec<StimulusId>),
    /// Raise one of the library's commands on what is selected.
    Command(DesignCommand),
    /// Show only this slice of the library.
    Scope(StimulusScope),
    /// Drop the filter and the scope.
    ClearFilters,
}

pub fn show(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let messages = cx.wb.messages();
    if cx.model.workspace.content.stimulus_library.is_empty() {
        // The centre says the library is empty and offers New; the list
        // shows nothing below its search, so the empty state is said once.
        return;
    }
    // The minis are lifted out of the workbench for the length of the frame so
    // the rows can borrow them: a row that cloned its curve would copy
    // sixty-four samples per stimulus per frame to draw a picture the cache
    // is already holding.
    let mut browser = std::mem::take(&mut cx.state.stimulus_browser);
    // The readings too, so the rows can borrow them while the frame acts.
    let mut readings = std::mem::take(&mut cx.state.stimulus_readings);
    let timing = crate::workbench::app::actions::property_edit::stimulus_preview_timing(cx.model);
    let rules = timing.rules;
    let variables =
        crate::workbench::app::actions::property_edit::stimulus_preview_variables(cx.model);
    let library = &cx.model.workspace.content.stimulus_library;
    browser.minis(
        library,
        cx.model.workspace.content.project.data_root(),
        timing,
        &variables,
    );
    readings.settle(&cx.state.property_registry, library, rules);
    let uses = cx.model.stimulus_use_index();
    let known = Known {
        readings: &readings,
        uses: &uses,
    };
    let open = cx
        .state
        .selected_stimulus_definition
        .as_deref()
        .and_then(|name| library.by_name(name))
        .map(StimulusDefinition::id);
    browser.settle_selection(library, open);
    let arrived = browser.arrived(open);
    if arrived {
        reveal(cx, &mut browser, open, &known);
    }
    let read = Read {
        library: cx.model.workspace.content.stimulus_library.stamp(),
        rules,
        uses: Arc::clone(&uses),
    };
    let counts = browser.listing.counts(&read, || scope_counts(cx, &known));
    let writable = cx.model.stimuli_refusal().is_none();
    let mut asked = Vec::new();

    let frame = ui.available_rect_before_wrap();
    let (rect, _) = ui.allocate_exact_size(frame.size(), Sense::hover());
    let scope_rect =
        Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + SCOPE_BAND));
    let footer_band = if counts.problems > 0 {
        FOOTER_BAND
    } else {
        0.0
    };
    let footer_rect = Rect::from_min_max(
        egui::pos2(
            rect.left(),
            (rect.bottom() - footer_band).max(scope_rect.bottom()),
        ),
        rect.max,
    );
    let tree_rect = Rect::from_min_max(
        egui::pos2(rect.left(), scope_rect.bottom()),
        egui::pos2(rect.right(), footer_rect.top()),
    );

    let mut order = browser.order;
    in_band(ui, scope_rect, |ui| {
        if let Some(scope) = scope_band(ui, messages, browser.scope, &mut order, &counts) {
            asked.push(Asked::Scope(scope));
        }
    });
    let mut rename = browser.rename.take();
    let mut shown = Vec::new();
    {
        let scope = browser.scope;
        let narrowing = (cx.wb.navigator_filter(), scope, order, messages);
        let groups = browser
            .listing
            .groups(read, narrowing, || groups(cx, &known, scope, order));
        // A filter narrows the tree to what it matched, so every group it
        // leaves standing is open: a reader who typed a name and was shown a
        // closed heading would read it as no match at all.
        let filtering = !cx.wb.navigator_filter().trim().is_empty();
        let expanded: Vec<bool> = groups
            .iter()
            .map(|group| {
                filtering
                    || !cx
                        .wb
                        .navigator_trees
                        .holds(Workspace::Stimulus, &folded_node(group.family))
            })
            .collect();
        in_band(ui, tree_rect, |ui| {
            if groups.is_empty() {
                if no_match(ui, cx) {
                    asked.push(Asked::ClearFilters);
                }
                return;
            }
            ScrollArea::vertical()
                .id_salt("workbench.stimulus.navigator")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let drawn = Drawn {
                        browser: &browser,
                        open,
                        arrived,
                        writable,
                        messages,
                    };
                    tree(
                        ui,
                        &groups,
                        &expanded,
                        &drawn,
                        &mut rename,
                        &mut shown,
                        &mut asked,
                    );
                })
                .noted(ui.ctx());
        });
    }
    if counts.problems > 0 {
        in_band(ui, footer_rect, |ui| {
            if footer(ui, messages, counts.problems, counts.failing) {
                asked.push(Asked::Scope(StimulusScope::HasProblems));
            }
        });
    }

    browser.order = order;
    // A rename the reader closed this frame goes with the action it asked
    // for.
    browser.rename = rename.filter(|field| {
        !asked
            .iter()
            .any(|action| matches!(action, Asked::Rename(id, ..) if *id == field.id))
    });
    browser.set_shown(shown);
    cx.state.stimulus_browser = browser;
    cx.state.stimulus_readings = readings;
    for action in asked {
        apply(cx, open, action);
    }
}

/// What every row reads, the same for all of them.
struct Drawn<'a> {
    browser: &'a StimulusBrowserState,
    open: Option<StimulusId>,
    /// Whether the open stimulus is one the list has not shown yet.
    arrived: bool,
    /// Whether the project takes changes to its stimuli.
    writable: bool,
    messages: MessageCatalog,
}

/// The groups and their rows, with each row's keys and menu.
fn tree(
    ui: &mut Ui,
    groups: &[Group],
    expanded: &[bool],
    drawn: &Drawn<'_>,
    rename: &mut Option<StimulusRename>,
    shown: &mut Vec<StimulusId>,
    asked: &mut Vec<Asked>,
) {
    let t = Tokens::get(ui.ctx());
    let mut row_ids = Vec::new();
    let mut focused = None;
    for (group, expanded) in groups.iter().zip(expanded.iter().copied()) {
        let heading = row::group_row(ui, group.family, group.rows.len(), expanded);
        if heading.clicked() {
            asked.push(Asked::Fold(group.family));
        }
        group_menu(&heading, group.family, drawn, asked);
        if !expanded {
            continue;
        }
        for row in &group.rows {
            let id = row.id();
            let curve = drawn
                .browser
                .mini(&row.definition)
                .unwrap_or(&source_preview::NO_MINI);
            let gap = row.gap;
            let paint = |painter: &egui::Painter, slot: Rect| {
                source_preview::paint_mini(painter, &t, slot, curve, gap, true);
            };
            let renaming = rename.as_mut().filter(|field| field.id == id);
            let refusal = renaming
                .as_deref()
                .and_then(StimulusRename::refusal)
                .map(str::to_owned);
            let field = renaming.map(|field| ListRename {
                text: &mut field.text,
                focus: std::mem::take(&mut field.focus),
            });
            let mut listed = ListRow::new(&row.name)
                .thumbnail(source_preview::MINI_SIZE, &paint)
                .open(drawn.open == Some(id))
                .selected(drawn.browser.selection().contains(&id))
                .problem(row.problem)
                .renaming(field)
                .rename_refusal(refusal.as_deref());
            if !row.meta.is_empty() {
                listed = listed.meta(&row.meta);
            }
            let listed = listed.show(ui);
            // Escape in the name being typed is the field's: it drops what
            // was typed, and no shortcut takes the key first.
            if let Some(field) = &listed.rename_field {
                crate::workbench::app_state::report_escape_owner(field);
            }
            let response = listed.response;
            if drawn.arrived && drawn.open == Some(id) {
                response.scroll_to_me(None);
            }
            shown.push(id);
            row_ids.push(response.id);
            if response.has_focus() {
                focused = Some(shown.len() - 1);
            }
            match listed.renamed {
                Some(closed @ (EditOutcome::Commit | EditOutcome::Left)) => {
                    if let Some(field) = rename.as_ref() {
                        asked.push(Asked::Rename(
                            field.id,
                            field.text.clone(),
                            closed == EditOutcome::Commit,
                        ));
                    }
                }
                Some(EditOutcome::Cancel) => *rename = None,
                None => {}
            }
            if response.clicked() {
                response.request_focus();
                let modifiers = ui.input(|input| input.modifiers);
                asked.push(if modifiers.command || modifiers.shift {
                    Asked::Pick {
                        id,
                        toggle: modifiers.command,
                    }
                } else {
                    Asked::Open(id)
                });
            }
            if response.double_clicked() && drawn.writable {
                asked.push(Asked::StartRename(id));
            }
            // A press on a row outside the selection opens it, so what the
            // menu acts on is what is on screen.
            if response.secondary_clicked() && !drawn.browser.selection().contains(&id) {
                asked.push(Asked::Open(id));
            }
            row_menu(&response, drawn, id, asked);
            if let Err(refusal) = curve {
                let _ = response.on_hover_text(refusal.as_str());
            }
        }
    }
    if let Some(index) = focused
        && rename.is_none()
    {
        keys(ui, shown, index, &row_ids, drawn, asked);
    }
}

/// What every row reads that the stimulus does not hold itself: what it
/// says, read once per change of it, and who uses it, read once per change
/// of the project.
struct Known<'a> {
    readings: &'a StimulusReadings,
    uses: &'a StimulusUseIndex,
}

impl Known<'_> {
    /// What `definition` says, as the project holds it.
    fn reading(&self, definition: &Arc<StimulusDefinition>) -> Option<&StoredReading> {
        self.readings.get(definition)
    }

    /// How many problems the Problems page lists about `definition`.
    fn problems(&self, definition: &Arc<StimulusDefinition>) -> usize {
        self.reading(definition)
            .map_or(0, |reading| reading.problems)
    }
}

/// Bring the stimulus that was just opened into the list: a filter or a
/// scope that hides it lets go, and its group unfolds. The row scrolls into
/// view as it is drawn.
fn reveal(
    cx: &mut Cx<'_, DesignFeature>,
    browser: &mut StimulusBrowserState,
    open: Option<StimulusId>,
    known: &Known<'_>,
) {
    let library = &cx.model.workspace.content.stimulus_library;
    let Some(open) = open.and_then(|id| library.shared(id)) else {
        return;
    };
    let query = cx.wb.navigator_filter().trim().to_lowercase();
    let hidden_by_filter = !matches(open, known.uses, &query);
    let users = known.uses.count(open.id());
    let has_problems = known.problems(open) > 0;
    if !browser.scope.admits(users, has_problems) {
        browser.scope = StimulusScope::All;
    }
    let family = open.family();
    if hidden_by_filter {
        cx.wb.clear_navigator_filter();
    }
    if cx
        .wb
        .navigator_trees
        .holds(Workspace::Stimulus, &folded_node(family))
    {
        cx.wb
            .navigator_trees
            .for_workspace(Workspace::Stimulus)
            .toggle(folded_node(family));
    }
}

/// What the scope and the footer count.
///
/// Over the library as a whole rather than over the filtered listing: a
/// scope whose own numbers moved with the filter beside it could never say
/// how much of the library the reader is not looking at.
#[derive(Clone, Copy)]
struct ScopeCounts {
    all: usize,
    in_use: usize,
    unused: usize,
    /// How many stimuli have a problem.
    with_problems: usize,
    /// How many problems the Problems page lists about the stimuli.
    problems: usize,
    /// Whether any of them stops a run.
    failing: bool,
}

impl ScopeCounts {
    fn of(&self, scope: StimulusScope) -> usize {
        match scope {
            StimulusScope::All => self.all,
            StimulusScope::InUse => self.in_use,
            StimulusScope::Unused => self.unused,
            StimulusScope::HasProblems => self.with_problems,
        }
    }
}

fn scope_counts(cx: &Cx<'_, DesignFeature>, known: &Known<'_>) -> ScopeCounts {
    let library = &cx.model.workspace.content.stimulus_library;
    let mut counts = ScopeCounts {
        all: library.len(),
        in_use: 0,
        unused: 0,
        with_problems: 0,
        problems: 0,
        failing: false,
    };
    for definition in library.definitions() {
        if known.uses.count(definition.id()) > 0 {
            counts.in_use += 1;
        } else {
            counts.unused += 1;
        }
        if let Some(facts) = known.reading(definition)
            && facts.problems > 0
        {
            counts.with_problems += 1;
            counts.problems += facts.problems;
            counts.failing |= facts.worst == Some(Problem::Failure);
        }
    }
    counts
}

/// The filtered library, in type order, each group's stimuli in `order`.
///
/// A type with no stimulus left after the filter and the scope has no group:
/// a reader narrowing a library to one name should not be handed eleven
/// empty headings to scroll past.
fn groups(
    cx: &Cx<'_, DesignFeature>,
    known: &Known<'_>,
    scope: StimulusScope,
    order: StimulusOrder,
) -> Vec<Group> {
    let query = cx.wb.navigator_filter().trim().to_lowercase();
    let library = &cx.model.workspace.content.stimulus_library;
    StimulusFamily::ALL
        .into_iter()
        .filter_map(|family| {
            // Each name folded once, not once per comparison.
            let mut members: Vec<(&Arc<StimulusDefinition>, usize, String)> = library
                .definitions()
                .iter()
                .filter(|definition| definition.family() == family)
                .map(|definition| (definition, known.uses.count(definition.id())))
                .filter(|(definition, users)| {
                    let has_problems = known.problems(definition) > 0;
                    scope.admits(*users, has_problems) && matches(definition, known.uses, &query)
                })
                .map(|(definition, users)| (definition, users, definition.name().to_lowercase()))
                .collect();
            if members.is_empty() {
                return None;
            }
            members.sort_by(|(_, a_users, a), (_, b_users, b)| {
                let by_name = || natural_cmp(a, b);
                match order {
                    StimulusOrder::Name => by_name(),
                    StimulusOrder::Uses => b_users.cmp(a_users).then_with(by_name),
                }
            });
            Some(Group {
                family,
                rows: members
                    .into_iter()
                    .map(|(definition, users, _)| row(known, definition, users, cx.wb.messages()))
                    .collect(),
            })
        })
        .collect()
}

/// Whether one stimulus answers the filter: its name, its type by name or by
/// the keyword its line carries, the purpose it was saved with, or a placed
/// source that follows it.
fn matches(definition: &StimulusDefinition, uses: &StimulusUseIndex, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    nav_matches(query, definition.name())
        || definition.family().answers(query)
        || nav_matches(query, &definition.purpose)
        || uses
            .references(definition.id())
            .any(|reference| nav_matches(query, reference))
}

/// One stimulus's row.
fn row(
    known: &Known<'_>,
    definition: &Arc<StimulusDefinition>,
    users: usize,
    messages: MessageCatalog,
) -> Row {
    let facts = known.reading(definition);
    let figure = match facts {
        Some(facts) => facts.figure.clone(),
        None => placed_sources::source_key_figure_spelled(
            &definition.transient_component(),
            source_preview::display_spelling,
        ),
    };
    let problems = facts.map_or(0, |facts| facts.problems);
    Row {
        definition: Arc::clone(definition),
        name: definition.name().to_owned(),
        gap: facts.map_or_else(
            || source_preview::MiniGap::of(definition),
            |facts| facts.gap,
        ),
        // A problem is what a reader has to act on, so it takes the place of
        // what the row otherwise reports, as a test's does in Simulate.
        meta: if problems > 0 {
            problems_text(messages, problems)
        } else {
            meta_line(definition, &figure, users)
        },
        problem: facts.and_then(|facts| facts.worst),
    }
}

/// What a row reports at its end: the quantity when it is the rarer one, the
/// one number that tells two stimuli of a type apart, and how many sources
/// follow it.
///
/// `I` rather than a column of its own, because a current source is the rarer
/// of the two and a letter in front of the figure is the whole of what
/// distinguishes them. The figure is
/// [`placed_sources::source_key_figure_spelled`], spelled the way the link
/// dialog spells it so one stimulus reads the same on both surfaces.
fn meta_line(definition: &StimulusDefinition, figure: &str, users: usize) -> String {
    let mut parts = Vec::new();
    if definition.kind() == StimulusKind::Current {
        parts.push(StimulusKind::Current.letter().to_owned());
    }
    if !figure.is_empty() {
        parts.push(figure.to_owned());
    }
    if users > 0 {
        parts.push(counted(users, "use", "uses"));
    }
    parts.join(" \u{b7} ")
}

/// Which slice of the library is listed, each with its count, and the view
/// options beside it that order each type's stimuli. Returns the scope
/// picked.
fn scope_band(
    ui: &mut Ui,
    messages: MessageCatalog,
    scope: StimulusScope,
    order: &mut StimulusOrder,
    counts: &ScopeCounts,
) -> Option<StimulusScope> {
    let side = Tokens::get(ui.ctx()).metrics.ctl_h;
    let labels: Vec<String> = StimulusScope::ALL
        .iter()
        .map(|option| format!("{} {}", messages.text(option.label()), counts.of(*option)))
        .collect();
    let mut picked = None;
    ui.add_space((SCOPE_BAND - side) * 0.5);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = BAND_GAP;
        ui.add_space(INSET);
        let width = (ui.available_width() - INSET - side - BAND_GAP).max(60.0);
        let current = format!("{} {}", messages.text(scope.label()), counts.of(scope));
        if let Some(index) = crate::ui::widgets::select(
            ui,
            "workbench.stimulus.scope",
            &messages.text(MessageId::StimulusScopeLabel),
            &current,
            &labels,
            width,
        ) {
            picked = Some(StimulusScope::ALL[index]);
        }
        view_options(ui, messages, order, side);
    });
    picked.filter(|picked| *picked != scope)
}

/// The view options: the order each type's stimuli are listed in. The
/// button is marked while the list is in an order other than by name.
fn view_options(ui: &mut Ui, messages: MessageCatalog, order: &mut StimulusOrder, side: f32) {
    let t = Tokens::get(ui.ctx());
    let response = crate::workbench::design_system::icon_button(
        ui,
        WorkbenchIcon::Sliders,
        &messages.text(MessageId::StimulusViewOptions),
        *order != StimulusOrder::default(),
        egui::vec2(side, side),
    );
    crate::ui::widgets::menu_popup(&response).show(|ui| {
        ui.label(
            egui::RichText::new(messages.text(MessageId::StimulusSortBy))
                .font(theme::sans(tokens::FS_MICRO, FontWeight::Medium))
                .color(t.color.text_faint),
        );
        for candidate in StimulusOrder::ALL {
            if ui
                .radio(candidate == *order, messages.text(candidate.label()))
                .clicked()
            {
                *order = candidate;
                ui.close();
            }
        }
    });
    response.on_hover_text(messages.text(order.stated()));
}

/// `count` problems, in words.
fn problems_text(messages: MessageCatalog, count: usize) -> String {
    messages.format(
        if count == 1 {
            MessageId::StimulusProblemSingular
        } else {
            MessageId::StimulusProblems
        },
        &[("count", &count.to_string())],
    )
}

/// The footer: how many problems the stimuli have, as a button that lists
/// only the stimuli that have them. Returns whether it was pressed.
fn footer(ui: &mut Ui, messages: MessageCatalog, problems: usize, failing: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let text = problems_text(messages, problems);
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click());
    ui.painter().hline(
        rect.x_range(),
        rect.top(),
        egui::Stroke::new(1.0, t.color.border),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &text)
    });
    let hovered = response.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect.shrink(1.0), 0.0, t.color.bg_hover);
    }
    use crate::ui::widgets::{PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE};
    crate::ui::widgets::paint_problem_mark(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(
                rect.left() + INSET + PROBLEM_MARK_SIDE * 0.5,
                rect.center().y,
            ),
            egui::Vec2::splat(PROBLEM_MARK_SIDE),
        ),
        if failing {
            Problem::Failure
        } else {
            Problem::Warning
        },
    );
    ui.painter().text(
        egui::pos2(rect.left() + INSET + PROBLEM_MARK_ADVANCE, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &text,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        if hovered {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    theme::paint_focus_ring(ui, &response, rect);
    response
        .on_hover_text(messages.text(MessageId::StimulusShowProblems))
        .clicked()
}

/// A filter and a scope that between them left nothing, and the one press
/// that undoes both. Returns whether it was pressed.
fn no_match(ui: &mut Ui, cx: &Cx<'_, DesignFeature>) -> bool {
    let messages = cx.wb.messages();
    empty_navigator_row(ui, &messages.text(MessageId::StimulusBrowserNoMatch));
    let label = messages.text(MessageId::StimulusBrowserClearFilters);
    let mut cleared = false;
    ui.horizontal(|ui| {
        ui.add_space(INSET);
        cleared |= labeled_icon_button(ui, WorkbenchIcon::Close, &label, false, 150.0).clicked();
    });
    cleared
}

/// A type's heading menu: a new stimulus of that type, on either quantity.
fn group_menu(
    heading: &egui::Response,
    family: StimulusFamily,
    drawn: &Drawn<'_>,
    asked: &mut Vec<Asked>,
) {
    let writable = drawn.writable;
    row_menu_popup(heading).show(|ui| {
        ui.set_min_width(180.0);
        for kind in [StimulusKind::Voltage, StimulusKind::Current] {
            let label = drawn.messages.format(
                MessageId::StimulusMenuNewOfQuantity,
                &[(
                    "quantity",
                    &new_menu::quantity_label(drawn.messages, kind).to_lowercase(),
                )],
            );
            if ui.add_enabled(writable, egui::Button::new(label)).clicked() {
                asked.push(Asked::New(family, kind));
                ui.close();
            }
        }
    });
}

/// A command row of a menu, with its key beside it.
fn menu_item(ui: &mut Ui, label: &str, key: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(key));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        if !key.is_empty() {
            node.set_keyboard_shortcut(key);
        }
    });
    let taken = response.clicked();
    if taken {
        ui.close();
    }
    taken
}

/// A row's menu, on the stimuli the press named: the selection when the
/// pressed row is among it, else that stimulus alone.
fn row_menu(
    response: &egui::Response,
    drawn: &Drawn<'_>,
    pressed: StimulusId,
    asked: &mut Vec<Asked>,
) {
    let writable = drawn.writable;
    let text = |id| drawn.messages.text(id);
    row_menu_popup(response).show(|ui| {
        let chosen = drawn.browser.targets(pressed);
        let one = match chosen.as_slice() {
            [one] => Some(*one),
            _ => None,
        };
        ui.set_min_width(180.0);
        ui.add_enabled_ui(writable, |ui| {
            crate::ui::widgets::menu_button(ui, text(MessageId::StimulusNew), |ui| {
                ui.set_min_width(180.0);
                if let Some((family, kind)) = new_menu::type_menu(ui, drawn.messages) {
                    asked.push(Asked::New(family, kind));
                }
            });
        });
        if menu_item(ui, &text(MessageId::StimulusMenuPlace), "", one.is_some()) {
            asked.push(Asked::Command(DesignCommand::PlaceSourceFromDefinition));
        }
        ui.separator();
        if menu_item(
            ui,
            &text(MessageId::StimulusMenuDuplicate),
            "Ctrl+D",
            writable,
        ) {
            asked.push(Asked::Duplicate(chosen.clone()));
        }
        if menu_item(
            ui,
            &text(MessageId::StimulusMenuRename),
            "F2",
            writable && one.is_some(),
        ) {
            asked.extend(one.map(Asked::StartRename));
        }
        if menu_item(ui, &text(MessageId::StimulusMenuDelete), "Del", writable) {
            asked.push(Asked::Delete(chosen.clone()));
        }
        ui.separator();
        if menu_item(ui, &text(MessageId::StimulusMenuCopy), "Ctrl+C", true) {
            asked.push(Asked::Copy(chosen.clone()));
        }
        if menu_item(ui, &text(MessageId::StimulusMenuExport), "", true) {
            asked.push(Asked::Command(DesignCommand::ExportStimuli));
        }
    });
}

/// The list's keys while the row at `index` holds the keyboard: Up and Down
/// open the stimulus above or below, F2 renames it, Ctrl+D duplicates the
/// selected stimuli and Delete deletes them.
fn keys(
    ui: &mut Ui,
    shown: &[StimulusId],
    index: usize,
    row_ids: &[egui::Id],
    drawn: &Drawn<'_>,
    asked: &mut Vec<Asked>,
) {
    let id = shown[index];
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            row_ids[index],
            egui::EventFilter {
                horizontal_arrows: false,
                vertical_arrows: true,
                tab: false,
                escape: false,
            },
        );
    });
    let (up, down, rename, duplicate, delete) = ui.input_mut(|input| {
        (
            input.consume_key(Modifiers::NONE, Key::ArrowUp),
            input.consume_key(Modifiers::NONE, Key::ArrowDown),
            input.consume_key(Modifiers::NONE, Key::F2),
            input.consume_key(Modifiers::COMMAND, Key::D),
            input.consume_key(Modifiers::NONE, Key::Delete),
        )
    });
    let step = if up {
        index.checked_sub(1)
    } else if down {
        Some(index + 1).filter(|next| *next < shown.len())
    } else {
        None
    };
    if let Some(next) = step {
        ui.memory_mut(|memory| memory.request_focus(row_ids[next]));
        asked.push(Asked::Open(shown[next]));
    }
    if rename && drawn.writable {
        asked.push(Asked::StartRename(id));
    }
    if duplicate {
        asked.push(Asked::Duplicate(drawn.browser.targets(id)));
    }
    if delete {
        asked.push(Asked::Delete(drawn.browser.targets(id)));
    }
}

/// Carry out one thing the reader asked of the browser.
fn apply(cx: &mut Cx<'_, DesignFeature>, open: Option<StimulusId>, action: Asked) {
    let library = &cx.model.workspace.content.stimulus_library;
    match action {
        Asked::Open(id) => {
            let Some(name) = library.get(id).map(|held| held.name().to_owned()) else {
                return;
            };
            // The field being typed is the stimulus it was typed into before
            // another one is on screen.
            stimulus_actions::commit_pending_field(
                &mut cx.state.selected_stimulus_definition,
                &mut cx.state.stimulus_editor,
                cx.model,
                cx.wb,
            );
            cx.state.stimulus_browser.select(vec![id]);
            cx.state.selected_stimulus_definition = Some(name);
        }
        Asked::Pick { id, toggle } => {
            let opens = cx.state.stimulus_browser.pick(id, open, toggle, !toggle);
            if opens {
                apply(cx, open, Asked::Open(id));
            }
        }
        Asked::Fold(family) => cx
            .wb
            .navigator_trees
            .for_workspace(Workspace::Stimulus)
            .toggle(folded_node(family)),
        Asked::New(family, kind) => {
            stimulus_actions::new_definition(
                family,
                kind,
                cx.state.stimulus_parts(),
                cx.model,
                cx.wb,
            );
        }
        Asked::StartRename(id) => {
            if let Some(name) = library.get(id).map(|held| held.name().to_owned()) {
                cx.state.stimulus_browser.start_rename(id, &name);
            }
        }
        // A refused name stays in its field, with why under it; given with
        // Enter, the field takes the keyboard back to change it.
        Asked::Rename(id, name, entered) => {
            if let Err(reason) = stimulus_actions::rename_stimulus(
                id,
                &name,
                cx.state.stimulus_parts(),
                cx.model,
                cx.wb,
            ) {
                cx.state
                    .stimulus_browser
                    .refuse_rename(id, &name, reason, entered);
            }
        }
        Asked::Duplicate(ids) => {
            stimulus_actions::duplicate_definitions(
                &ids,
                cx.state.stimulus_parts(),
                cx.model,
                cx.wb,
            );
        }
        Asked::Delete(ids) => {
            stimulus_actions::request_delete(ids, cx.state.stimulus_parts(), cx.model, cx.wb);
        }
        Asked::Copy(ids) => {
            stimulus_actions::copy_stimuli(&ids, &mut cx.state.stimulus_clipboard, cx.model, cx.wb);
        }
        Asked::Command(command) => cx.execute(command.key()),
        Asked::Scope(scope) => cx.state.stimulus_browser.scope = scope,
        Asked::ClearFilters => {
            cx.wb.clear_navigator_filter();
            cx.state.stimulus_browser.scope = StimulusScope::All;
        }
    }
}

/// The key one type's group is remembered as **folded** by.
///
/// Folded rather than unfolded, because these groups open by default: a library
/// of fourteen stimuli under twelve closed headings is a browser that shows
/// the reader nothing, and the tree state stores exactly the nodes a reader has
/// acted on.
pub fn folded_node(family: StimulusFamily) -> NavigatorTreeNode {
    NavigatorTreeNode::Master(format!("stimulus/folded/{}", family.plain_name()))
}

/// Paint one band into exactly its rectangle, clipped to it.
fn in_band(ui: &mut Ui, rect: Rect, content: impl FnOnce(&mut Ui)) {
    if rect.height() <= 0.0 {
        return;
    }
    let mut band = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    band.set_clip_rect(ui.clip_rect().intersect(rect));
    band.set_min_size(egui::vec2(rect.width(), 0.0));
    band.set_max_size(rect.size());
    content(&mut band);
}
