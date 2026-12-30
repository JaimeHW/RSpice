//! Replace instance: another part in the place of the selected one, on the
//! same wires. A table says first which of its pins and values the new part
//! keeps, and asks where each wire goes that no pin name settles.

use std::collections::HashSet;

use egui::Context;

use crate::state::{
    Component, ComponentType, LibraryCellInstance, Point, Rotation, SchematicReplacementAuthority,
    SchematicReplacementError, SchematicReplacementReview, SchematicReplacementSourceSpec,
    SchematicReplacementTargetSpec, SchematicReplacementTerminal, SchematicState, SymbolResolver,
};
use crate::ui::icons::Icon;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::{
    CommandForm, DIALOG_BODY_INSET, Dialog, DialogChoice, Problem, SelectGroup,
};
use rspice_design::hierarchy::HierarchySource;
use rspice_design::resolved_symbol::ResolvedCellSymbol;
use rspice_design::schematic::component::UnchosenModel;
use rspice_design::schematic::replacement::SchematicReplacementMappingStatus;
use rspice_design::stimulus_library::definition::{StimulusFamily, StimulusKind};
use rspice_simulation::netlist_gen::{ErrorPlace, GenerationError, generate_netlist_hierarchical};
use rspice_ui_kit::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, LineHeights, TableState, fitted_standard_width,
};

use crate::properties::PropertyEditorSchema;
use crate::properties::property_bridge::get_primary_property_name;
use crate::workbench::app::SchematicEditAuthority;
use crate::workbench::app::actions::workspace::sync_active_schematic;
use crate::workbench::app::dialogs::selection::shared_properties::{MIXED, shared_sheet};
use crate::workbench::app::schematic::instance_catalog::{
    InstanceCatalogEntry, instance_catalog, resolve_instance_catalog_entry,
};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::Misfit;
use crate::workbench::design::inspector::component::{keeps_main_value, source_function_target};
use crate::workbench::state::WorkbenchSession;

/// A part the instance can be replaced with, as the list shows it.
#[derive(Debug, Clone)]
pub struct ReplacementCandidate {
    pub identity: String,
    /// Its name, with how many pins it has once it is in the place.
    pub(crate) display: String,
    /// The library it comes from, the heading it is listed under.
    pub(crate) library: String,
}

/// Isolated authority and draft for the Replace instance form. Current is a
/// resolved fact; the new part is picked from `candidates`, and the pins its
/// names do not settle from its free ones. The selected component's stable
/// identifier is retained so the commit cannot drift to a later selection.
#[derive(Debug, Clone, Default)]
pub struct ReplaceInstanceDialogState {
    pub open: bool,
    pub source_component_id: u64,
    pub(crate) current: String,
    /// The identity of the part chosen among `candidates`.
    pub replacement: String,
    /// The parts the instance can be replaced with, the likeliest first.
    pub candidates: Vec<ReplacementCandidate>,
    /// What the reader typed to narrow the list.
    pub(crate) query: String,
    /// The new part's pin for each wired pin it has none of that name for,
    /// once the reader changed one: the old part's pin first.
    pub(crate) pins: Vec<(String, String)>,
    pub(crate) table: TableState,
    /// The pin whose list is open, and the cell the list opens under.
    pub(crate) choosing: Option<(String, egui::Rect)>,
    /// Replace every instance of the source's master on the drawing, not
    /// only the one selected.
    pub(crate) every_instance: bool,
    pub(crate) authority: Option<SchematicEditAuthority>,
    pub(crate) replacement_authority: Option<crate::state::SchematicReplacementAuthority>,
    pub(crate) initial_target_identity: String,
    pub(crate) initial_target_spec: Option<crate::state::SchematicReplacementTargetSpec>,
    pub(crate) preview_error: Option<String>,
    pub(crate) dirty: bool,
}

pub struct ReplaceInstanceOpen {
    pub authority: SchematicEditAuthority,
    pub replacement_authority: crate::state::SchematicReplacementAuthority,
    pub source_component_id: u64,
    pub current: String,
    pub initial_target_identity: String,
    pub initial_target_spec: crate::state::SchematicReplacementTargetSpec,
    pub candidates: Vec<ReplacementCandidate>,
}

impl ReplaceInstanceDialogState {
    pub fn open(&mut self, request: ReplaceInstanceOpen) {
        *self = Self {
            open: true,
            source_component_id: request.source_component_id,
            current: request.current,
            replacement: request.initial_target_identity.clone(),
            candidates: request.candidates,
            query: String::new(),
            pins: Vec::new(),
            table: TableState::default(),
            choosing: None,
            every_instance: false,
            authority: Some(request.authority),
            replacement_authority: Some(request.replacement_authority),
            initial_target_identity: request.initial_target_identity,
            initial_target_spec: Some(request.initial_target_spec),
            preview_error: None,
            dirty: false,
        };
    }

    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn mark_edited(&mut self) {
        self.dirty = !self.pins.is_empty()
            || !self
                .replacement
                .trim()
                .eq_ignore_ascii_case(self.initial_target_identity.trim());
        self.preview_error = None;
    }

    /// Replace the instance with the part of the identity `replacement`,
    /// whose pins are its own to choose.
    pub fn choose_part(&mut self, replacement: String) {
        self.replacement = replacement;
        self.pins.clear();
        self.mark_edited();
    }

    /// Of `choices`, give `pin` the new part's pin `to`. The pin that had it
    /// takes the one `pin` had, so none is left without.
    fn choose_pin(&mut self, choices: &[(String, String)], pin: &str, to: &str) {
        self.pins = choices.to_vec();
        let Some(at) = self.pins.iter().position(|(from, _)| from == pin) else {
            return;
        };
        if let Some(held) = self.pins.iter().position(|(_, held)| held == to) {
            self.pins[held].1 = self.pins[at].1.clone();
        }
        self.pins[at].1 = to.to_owned();
        self.mark_edited();
    }
}

const TITLE: &str = "Replace instance";
const PRIMARY: &str = "Replace";
/// The sentence assistive technology reads for the whole form.
const DESCRIPTION: &str = "Replace the selected part, or every part like it, with another. The table says which pins and values the new part keeps.";
/// What the form says when what it was opened on is no longer there.
const REOPEN: &str = "The drawing changed. Close Replace instance and open it again.";
/// The most rows the table shows before they scroll.
const MOST_ROWS: f32 = 9.0;
/// The table's After replacing column, whose cells open the lists of pins.
const AFTER: usize = 3;

#[derive(Debug, Clone)]
struct ResolvedReplacement {
    identity: String,
    display: String,
    /// What becomes of the pins and values, with the pin chosen for each
    /// wired one the new part has no pin of that name for.
    review: SchematicReplacementReview,
    /// Each part to replace, with what takes its place: a source keeps its
    /// own value in another.
    parts: Vec<(
        SchematicReplacementAuthority,
        SchematicReplacementTargetSpec,
    )>,
    /// The table the reader confirms against, and how many of the values
    /// they set are not kept.
    rows: Vec<ReplacementRow>,
    lost_values: usize,
    /// Why it cannot be made as it stands, when it cannot.
    refusal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ValidationCacheKey {
    source_component_id: u64,
    selected_component_id: Option<u64>,
    query: String,
    pins: Vec<(String, String)>,
    every_instance: bool,
    dirty: bool,
    preview_error: Option<String>,
    schematic_edit_read_only: bool,
    library_revision: u64,
    project_revision: u64,
    design_execution_epoch: u64,
    active_schematic_epoch: u64,
    topology_version: u64,
}

#[derive(Debug, Clone)]
struct CachedReplacementValidation {
    key: ValidationCacheKey,
    validation: ReplacementValidation,
}

#[derive(Debug, Clone)]
enum ReplacementValidation {
    /// Nothing to show: why.
    Invalid(String),
    Resolved(Box<ResolvedReplacement>),
}

/// One row of the table: a pin, or a value the reader set, as it is now and
/// as the replacement leaves it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplacementRow {
    name: String,
    kind: &'static str,
    now: String,
    after: Outcome,
}

/// What the replacement makes of a pin or a value. The table lists them in
/// this order, so what is lost is never below the rows that show.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// What a test asks of the old part, which the new one does not answer.
    NameLost(Misfit),
    ValueLost,
    /// A pin with no wire, which the new part does not have.
    PinLost,
    /// The new part's name.
    Named(String),
    /// A wired pin that no name settles: the new part's pin chosen for it.
    Chosen(String),
    /// A pin only the new part has.
    New,
    /// Kept, under the new part's name for it when that is another.
    Kept(Option<String>),
}

impl Outcome {
    /// `source` as the new part's `target`.
    fn kept(source: &str, target: &str) -> Self {
        Self::Kept((!target.eq_ignore_ascii_case(source)).then(|| target.to_owned()))
    }

    const fn order(&self) -> u8 {
        match self {
            Self::NameLost(_) => 0,
            Self::ValueLost => 1,
            Self::PinLost => 2,
            Self::Named(_) => 3,
            Self::Chosen(_) => 4,
            Self::New => 5,
            Self::Kept(_) => 6,
        }
    }

    fn cell(&self) -> Cell {
        match self {
            Self::NameLost(why) => Cell::problem(why.label(), Problem::Warning),
            Self::ValueLost => Cell::problem("Not kept", Problem::Warning),
            Self::PinLost => Cell::text("Not kept"),
            Self::Named(name) => Cell::text(name),
            Self::Chosen(pin) => Cell::text(pin).trailing(Icon::ChevronDown).editable(),
            Self::New => Cell::text("New pin"),
            Self::Kept(None) => Cell::faint("Kept"),
            Self::Kept(Some(name)) => Cell::text(format!("Kept as {name}")),
        }
    }
}

/// The table for replacing `parts` as `review` reads it, and how many of the
/// values set on them are not kept. Parts that differ share a row, which says
/// so. `named` are the rows of the names, those the parts get and those the
/// tests lose.
fn replacement_rows(
    registry: &PropertyEditorSchema,
    model: &Model,
    parts: &[(
        SchematicReplacementAuthority,
        SchematicReplacementTargetSpec,
    )],
    review: &SchematicReplacementReview,
    named: Vec<ReplacementRow>,
) -> (Vec<ReplacementRow>, usize) {
    let (mut rows, lost) = value_rows(registry, model, parts, review);
    rows.extend(named);
    rows.extend(pin_rows(review));
    // Pins before values among what is kept, as the part lists them.
    rows.sort_by_key(|row| {
        let kept = matches!(row.after, Outcome::Kept(_));
        (row.after.order(), kept && row.kind != PIN)
    });
    (rows, lost)
}

/// The names once `edited` is the drawing: the new one of each of `parts`,
/// and what the tests ask of the old ones in vain.
fn name_rows(
    model: &Model,
    parts: &[(
        SchematicReplacementAuthority,
        SchematicReplacementTargetSpec,
    )],
    edited: &SchematicState,
) -> Result<Vec<ReplacementRow>, String> {
    let after = &edited.document().components;
    let (now, new): (Vec<_>, Vec<_>) = (parts.iter())
        .filter_map(|(part, _)| {
            let new = after.iter().find(|new| new.id == part.component_id())?;
            let now = &part.source_component().name;
            (*now != new.name).then(|| (now.clone(), new.name.clone()))
        })
        .unzip();
    let mut rows = Vec::new();
    if !new.is_empty() {
        rows.push(ReplacementRow {
            name: "Name".to_owned(),
            kind: "Part",
            now: few(&now),
            after: Outcome::Named(few(&new)),
        });
    }
    let lost = model.names_lost_by_replacing(edited)?.into_iter();
    rows.extend(lost.map(|lost| ReplacementRow {
        name: lost.holder,
        kind: lost.kind,
        now: lost.now,
        after: Outcome::NameLost(lost.why),
    }));
    Ok(rows)
}

/// `names` as a cell holds them: the first three, and how many more.
fn few(names: &[String]) -> String {
    let shown = names[..names.len().min(3)].join(", ");
    match names.len() - names.len().min(3) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

const PIN: &str = "Pin";

/// Each pin of the old parts and each pin only the new one has.
fn pin_rows(review: &SchematicReplacementReview) -> Vec<ReplacementRow> {
    let mut rows = Vec::<ReplacementRow>::new();
    for mapping in (review.parts.iter()).flat_map(|part| &part.terminal_mappings) {
        let now = if mapping.connected {
            "Wired"
        } else {
            "Not wired"
        };
        if let Some(row) = rows.iter_mut().find(|row| row.name == mapping.source) {
            if row.now != now {
                row.now = MIXED.to_owned();
            }
            continue;
        }
        rows.push(ReplacementRow {
            name: mapping.source.clone(),
            kind: PIN,
            now: now.to_owned(),
            after: match (&mapping.target, mapping.status) {
                (None, _) => Outcome::PinLost,
                (Some(pin), SchematicReplacementMappingStatus::Chosen) => {
                    Outcome::Chosen(pin.clone())
                }
                (Some(pin), _) => Outcome::kept(&mapping.source, pin),
            },
        });
    }
    for name in (review.parts.iter()).flat_map(|part| &part.new_terminals) {
        if !(rows.iter()).any(|row| row.after == Outcome::New && row.name == *name) {
            rows.push(ReplacementRow {
                name: name.clone(),
                kind: PIN,
                now: "None".to_owned(),
                after: Outcome::New,
            });
        }
    }
    rows
}

/// Each value set on the old parts, in their property sheet's order, and how
/// many are not kept. Only a source keeps its main value, in another of its
/// quantity that has the same one; a cell's is its name.
fn value_rows(
    registry: &PropertyEditorSchema,
    model: &Model,
    parts: &[(
        SchematicReplacementAuthority,
        SchematicReplacementTargetSpec,
    )],
    review: &SchematicReplacementReview,
) -> (Vec<ReplacementRow>, usize) {
    let Some(source) = parts.first().map(|(part, _)| part.source_component()) else {
        return (Vec::new(), 0);
    };
    // Each value's own name, the new part's name for it, and what each part
    // that sets it sets it to.
    let mut set = Vec::<(&str, Option<&str>, Vec<&str>)>::new();
    let main = parts
        .iter()
        .map(|(part, _)| part.source_component().value.trim())
        .collect::<Vec<_>>();
    let new = review.target.kind();
    let own_name = get_primary_property_name(source.kind);
    let as_source = changes_function(source.kind, new);
    let kept = as_source && keeps_main_value(registry, source.kind, new);
    let mut lost = 0;
    if source.kind != ComponentType::CellInstance && main.iter().any(|value| !value.is_empty()) {
        if !kept {
            lost = main.iter().filter(|value| !value.is_empty()).count();
        }
        set.push((own_name, kept.then_some(own_name), main));
    }
    // A source's parameter can be the new one's main value: an AC source's DC
    // bias is a DC source's level.
    let new_name = get_primary_property_name(new);
    let becomes_main =
        |name: &str| as_source && own_name != new_name && name.eq_ignore_ascii_case(new_name);
    let own = set.len();
    for mapping in (review.parts.iter()).flat_map(|part| &part.parameter_mappings) {
        let Some(value) = mapping.value.as_deref() else {
            continue;
        };
        let target = (mapping.target.as_deref())
            .or_else(|| becomes_main(&mapping.source).then_some(mapping.source.as_str()));
        lost += usize::from(target.is_none());
        match (set[own..].iter_mut()).find(|(name, ..)| *name == mapping.source) {
            Some((.., values)) => values.push(value),
            None => set.push((&mapping.source, target, vec![value])),
        }
    }
    let sheet = shared_sheet(registry, model, source);
    let defined = |name: &str| {
        (sheet.iter().flat_map(|sheet| sheet.iter()).enumerate())
            .find(|(_, definition)| definition.name.eq_ignore_ascii_case(name))
            .map(|(at, definition)| (at, definition.display_name.clone()))
    };
    let mut rows = set
        .into_iter()
        .map(|(name, target, values)| {
            let alike = values.len() == parts.len() && values.iter().all(|one| *one == values[0]);
            let (at, shown) = defined(name).unwrap_or_else(|| (usize::MAX, name.to_owned()));
            let row = ReplacementRow {
                name: shown,
                kind: "Parameter",
                now: if alike { values[0] } else { MIXED }.to_owned(),
                after: target.map_or(Outcome::ValueLost, |target| Outcome::kept(name, target)),
            };
            (at, row)
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(at, _)| *at);
    (rows.into_iter().map(|(_, row)| row).collect(), lost)
}

/// The table's columns, each as wide as its widest words: After replacing as
/// any pin that can be chosen there, so a choice never widens it. What is
/// left over goes to Now, whose values run longest.
fn table_columns(ui: &egui::Ui, resolved: &ResolvedReplacement) -> [Column; 4] {
    let edge = DIALOG_BODY_INSET - CELL_PAD;
    let width = |head: &str, cells: Vec<Cell>| fitted_standard_width(ui, head, &cells);
    let words = |of: fn(&ReplacementRow) -> &str| {
        resolved
            .rows
            .iter()
            .map(|row| Cell::text(of(row)))
            .collect::<Vec<_>>()
    };
    let after = (resolved.rows.iter().map(|row| row.after.cell()))
        .chain((resolved.review.free_pins.iter()).map(|pin| Outcome::Chosen(pin.clone()).cell()))
        .collect();
    let [name, kind, now, last] = ["Name", "Kind", "Now", "After replacing"];
    [
        Column::words(name, width(name, words(|row| &row.name)) + edge).unsortable(),
        Column::words(kind, width(kind, words(|row| row.kind))).unsortable(),
        Column::reading(now, width(now, words(|row| &row.now))).unsortable(),
        Column::words(last, width(last, after) + edge).unsortable(),
    ]
}

/// The table of `resolved`, edge to edge down to the buttons: the pin the
/// reader chose for a wired one, when they chose.
fn replacement_table(
    ui: &mut egui::Ui,
    table: &mut TableState,
    choosing: &mut Option<(String, egui::Rect)>,
    resolved: &ResolvedReplacement,
) -> Option<(String, String)> {
    let columns = table_columns(ui, resolved);
    let lines = LineHeights::standard(&Tokens::get(ui.ctx()));
    // Whole rows, so no strip of one is left over the buttons.
    let shown = Dialog::body_ceiling(ui).map_or(MOST_ROWS, |end| {
        ((end - ui.cursor().top() - lines.head) / lines.row).floor()
    });
    let response = DataTable::new(
        "design.replace-instance.table",
        &columns,
        resolved.rows.len(),
    )
    .state(table)
    .standard_rows()
    .edge_inset(DIALOG_BODY_INSET)
    .ends_on_rule()
    .max_height(lines.head + shown.clamp(1.0, MOST_ROWS) * lines.row)
    .show(ui, |at| {
        let row = &resolved.rows[at];
        vec![
            Cell::text(&row.name),
            Cell::faint(row.kind),
            Cell::text(&row.now),
            row.after.cell(),
        ]
    });
    // The list of pins opens under its cell, as the Stimuli page's Driven by
    // does.
    let list = egui::Id::new("design.replace-instance.pins");
    if let Some((at, AFTER)) = response.edit
        && let Some(row) = resolved.rows.get(at)
    {
        let cell = response.edit_rect.unwrap_or_else(|| ui.min_rect());
        *choosing = Some((row.name.clone(), cell));
        egui::Popup::open_id(ui.ctx(), list);
    }
    let (pin, cell) = choosing.clone()?;
    let taken = (resolved.review.target.pin_choices().iter())
        .find(|(from, _)| *from == pin)
        .filter(|_| egui::Popup::is_id_open(ui.ctx(), list));
    let Some((_, taken)) = taken else {
        *choosing = None;
        return None;
    };
    let mut picked = None;
    crate::ui::widgets::menu_popup_at(
        list,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(cell.left_bottom()),
        ui.layer_id(),
    )
    .open_memory(None)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
    .show(|ui| {
        let sides = egui::Frame::popup(ui.style()).total_margin().sum().x;
        ui.set_min_width(cell.width() - sides);
        for free in &resolved.review.free_pins {
            if ui.selectable_label(free == taken, free).clicked() {
                picked = Some((pin.clone(), free.clone()));
            }
        }
    });
    picked
}

/// What the replacement costs, stated over the footer before Replace is
/// pressed: nothing, or the values it does not keep.
fn lost_values_note(lost: usize) -> Option<String> {
    match lost {
        0 => None,
        1 => Some("1 value is not kept.".to_owned()),
        count => Some(format!("{count} values are not kept.")),
    }
}

impl ReplacementValidation {
    fn can_commit(&self) -> bool {
        self.error().is_none()
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Invalid(message) => Some(message),
            Self::Resolved(resolved) => resolved.refusal.as_deref(),
        }
    }
}

/// Whether the selection is one part of an editable drawing that another
/// kind of part could stand in for.
pub fn replace_instance_available(model: &Model) -> bool {
    let selected = model.schematic.session.editor.selection.single_component();
    !model.schematic_edit_read_only()
        && selected.is_some_and(|id| {
            (model.schematic.document().components.iter())
                .find(|component| component.id == id)
                .is_some_and(is_replaceable)
        })
}

/// A ground and a port are not parts another one can stand in for.
fn is_replaceable(component: &Component) -> bool {
    !matches!(component.kind, ComponentType::Ground | ComponentType::Port)
}

pub fn open_replace_instance_dialog(
    dialog: &mut ReplaceInstanceDialogState,
    registry: &PropertyEditorSchema,
    model: &Model,
    workbench: &mut WorkbenchSession,
) {
    // Replace instance is greyed on a read-only schematic.
    if model.schematic_edit_read_only() {
        return;
    }
    let catalog = instance_catalog(registry, model);
    let replacement_authority = match replacement_authority(&catalog, model) {
        Ok(authority) => authority,
        Err(message) => {
            workbench.prompt(message);
            return;
        }
    };
    let mut ranked = ranked_replacements(registry, catalog, model, &replacement_authority);
    let best = match best_replacement(model, &replacement_authority, &ranked) {
        Ok(best) => ranked.remove(best),
        // The row is greyed with the kind of refusal; a notice gives
        // the first candidate's own words.
        Err(refusal) => {
            workbench.prompt_warning(refusal.map_or_else(
                || format!("{}.", NoReplacement::LosesConnections.sentence()),
                DownstreamRefusal::message,
            ));
            return;
        }
    };
    let current = current_display(replacement_authority.source_component());
    // The proposed part leads the picks; the rest follow in rank order.
    let candidates = std::iter::once(&best)
        .chain(&ranked)
        .map(|candidate| ReplacementCandidate {
            identity: candidate.entry.identity.clone(),
            display: reviewed_display(&candidate.entry, &candidate.review),
            library: catalog_library(&candidate.entry),
        })
        .collect();
    dialog.open(ReplaceInstanceOpen {
        authority: SchematicEditAuthority::capture(model),
        source_component_id: replacement_authority.component_id(),
        replacement_authority,
        current,
        initial_target_identity: best.entry.identity,
        initial_target_spec: best.review.target.with_pin_choices(Vec::new()),
        candidates,
    });
}

/// What the list calls `entry`, with the pins it has in the place of the
/// selected part as `review` reads it.
fn reviewed_display(entry: &InstanceCatalogEntry, review: &SchematicReplacementReview) -> String {
    let pins = (review.parts.first()).map_or(entry.terminal_names.len(), |part| {
        part.target_terminal_count
    });
    entry.display(pins)
}

/// The heading a catalog entry is listed under: its library, RSpice's own as
/// the product is written, or "Built-in" for a primitive or a device that
/// names none.
fn catalog_library(entry: &InstanceCatalogEntry) -> String {
    match &entry.template.library_cell {
        None => "Built-in".to_owned(),
        Some(binding) if binding.library == "rspice" => "RSpice".to_owned(),
        Some(binding) => binding.library.clone(),
    }
}

/// The candidates grouped by library, in the order each library first
/// appears in the ranking, each group in rank order: the indices into
/// `candidates` under each heading.
fn candidate_groups(candidates: &[ReplacementCandidate]) -> Vec<(&str, Vec<usize>)> {
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (index, library) in (candidates.iter().map(|candidate| &candidate.library)).enumerate() {
        match groups.iter_mut().find(|(heading, _)| *heading == library) {
            Some((_, members)) => members.push(index),
            None => groups.push((library, vec![index])),
        }
    }
    groups
}

/// What Replace instance draws over and changes: its draft, the property
/// sheets the instance catalog reads, the model and the session.
pub struct ReplaceInstance<'a> {
    pub dialog: &'a mut ReplaceInstanceDialogState,
    pub registry: &'a PropertyEditorSchema,
    pub model: &'a mut Model,
    pub workbench: &'a mut WorkbenchSession,
}

impl ReplaceInstance<'_> {
    pub fn render_replace_instance_dialog(&mut self, ctx: &Context) {
        if !self.dialog.open {
            return;
        }
        let validation = validation_for_repaint(ctx, self.dialog, self.registry, self.model);
        let resolved = match &validation {
            ReplacementValidation::Resolved(resolved) => Some(resolved.as_ref()),
            ReplacementValidation::Invalid(_) => None,
        };
        let consequence = resolved.and_then(|resolved| lost_values_note(resolved.lost_values));
        // Every instance of the master, as KiCad's Change Symbols and
        // Virtuoso's Replace offer beside the selected one.
        let others = other_instances(self.model, self.dialog.source_component_id).len();
        let every_instance = self
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == self.dialog.source_component_id)
            .map(|source| format!("All {} instances of {}", others + 1, master_name(source)))
            .unwrap_or_default();
        let dialog = &mut *self.dialog;
        let groups = candidate_groups(&dialog.candidates);
        let chosen_part = (dialog.candidates.iter())
            .find(|candidate| candidate.identity == dialog.replacement)
            .map_or("", |candidate| candidate.display.as_str());
        let select_groups = groups
            .iter()
            .map(|(heading, members)| SelectGroup {
                heading,
                options: members
                    .iter()
                    .map(|index| (dialog.candidates[*index].display.clone(), ""))
                    .collect(),
            })
            .collect::<Vec<_>>();
        let mut picked = None;
        let mut chosen = None;
        let choice = CommandForm::new(TITLE, PRIMARY)
            .wide()
            .describe(DESCRIPTION)
            .primary_enabled(validation.can_commit())
            .status(validation.error().map_or(Ok(None), Err))
            .consequence(consequence.as_deref())
            .show_over(
                ctx,
                |rows| {
                    rows.value("Current", &dialog.current);
                    if others > 0 {
                        let mut scope = usize::from(dialog.every_instance);
                        if rows.choice(
                            "Instances",
                            &["This instance", every_instance.as_str()],
                            &mut scope,
                        ) {
                            dialog.every_instance = scope == 1;
                            dialog.preview_error = None;
                        }
                    }
                    // A searchable list grouped by library, as KiCad's Change
                    // Symbol opens its chooser: a catalog of every library cell
                    // is too long to scroll.
                    picked = rows.searchable_select(
                        "Replace with",
                        "replace-instance-master",
                        chosen_part,
                        &select_groups,
                        &mut dialog.query,
                    );
                    None
                },
                |ui| {
                    let (table, choosing) = (&mut dialog.table, &mut dialog.choosing);
                    chosen = resolved
                        .and_then(|resolved| replacement_table(ui, table, choosing, resolved));
                },
            );
        let picked = picked.and_then(|(group, option)| groups.get(group)?.1.get(option).copied());
        if let Some(index) = picked {
            let dialog = &mut *self.dialog;
            if let Some(part) = dialog.candidates.get(index) {
                dialog.choose_part(part.identity.clone());
            }
        } else if let (Some((pin, to)), Some(resolved)) = (chosen, resolved) {
            self.dialog
                .choose_pin(resolved.review.target.pin_choices(), &pin, &to);
        }
        match choice {
            DialogChoice::Primary => self.commit_instance_replacement(),
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                self.dialog.close();
            }
            DialogChoice::None | DialogChoice::Secondary => {}
        }
    }

    fn commit_instance_replacement(&mut self) {
        let validation = validate_draft(self.dialog, self.registry, self.model);
        let ReplacementValidation::Resolved(resolved) = validation else {
            return;
        };
        if resolved.refusal.is_some() {
            return;
        }
        let Some(authority) = self.dialog.replacement_authority.clone() else {
            return;
        };
        if self.dialog.every_instance {
            self.commit_every_instance(&resolved);
            return;
        }
        let symbols = SymbolResolver::new(
            &self.model.library_manager,
            &self.model.workspace.content.schematic_buffers,
        );
        let sheets = self.model.open_sheet_membership();
        let mut edited = self.model.schematic.clone();
        let made = edited.replace_selected_instance(
            &authority,
            &resolved.review.target,
            &sheets,
            &|cell| symbols.resolve_binding(cell),
        );
        let old = authority.source_component().name.clone();
        let new = (edited.document().components.iter())
            .find(|component| component.id == authority.component_id())
            .map_or_else(|| old.clone(), |component| component.name.clone());
        let outcome = made.map_err(|error| error.to_string()).and_then(|impact| {
            self.model.take_edited(edited, "replace instance")?;
            Ok(impact)
        });
        match outcome {
            Ok(impact) => {
                (self.model.schematic.session.editor.selection)
                    .select_only_component(impact.component_id);
                sync_active_schematic(self.model, self.workbench);
                let name = if new == old {
                    String::new()
                } else {
                    format!(", named {new}")
                };
                self.workbench.prompt(format!(
                    "Replaced {old} with {}{name}; {}",
                    resolved.display,
                    kept(impact.preserved_connections, impact.preserved_parameters),
                ));
                self.dialog.close();
            }
            Err(error) => self.dialog.preview_error = Some(error),
        }
    }

    /// Replace the source and every other instance of its master as one
    /// undo step, each validated as it stands now.
    fn commit_every_instance(&mut self, resolved: &ResolvedReplacement) {
        let master = (resolved.parts.first())
            .map(|(part, _)| master_name(part.source_component()).into_owned())
            .unwrap_or_default();
        let symbols = SymbolResolver::new(
            &self.model.library_manager,
            &self.model.workspace.content.schematic_buffers,
        );
        let sheets = self.model.open_sheet_membership();
        let mut edited = self.model.schematic.clone();
        let made = edited.replace_instances(&resolved.parts, &sheets, &|cell| {
            symbols.resolve_binding(cell)
        });
        let outcome = made.map_err(|error| error.to_string()).and_then(|impacts| {
            self.model.take_edited(edited, "replace instances")?;
            Ok(impacts)
        });
        match outcome {
            Ok(impacts) => {
                sync_active_schematic(self.model, self.workbench);
                let connections = impacts.iter().map(|impact| impact.preserved_connections);
                let parameters = impacts.iter().map(|impact| impact.preserved_parameters);
                self.workbench.prompt(format!(
                    "Replaced {} instances of {master} with {}; {}",
                    impacts.len(),
                    resolved.display,
                    kept(connections.sum(), parameters.sum()),
                ));
                self.dialog.close();
            }
            Err(error) => self.dialog.preview_error = Some(error),
        }
    }
}

/// What a replacement kept, as the end of its status line.
fn kept(connections: usize, parameters: usize) -> String {
    format!(
        "{connections} {} and {parameters} {} kept.",
        if connections == 1 {
            "connection"
        } else {
            "connections"
        },
        if parameters == 1 {
            "parameter value"
        } else {
            "parameter values"
        },
    )
}

fn validate_draft(
    draft: &ReplaceInstanceDialogState,
    registry: &PropertyEditorSchema,
    model: &Model,
) -> ReplacementValidation {
    if let Some(error) = draft.preview_error.as_ref() {
        return ReplacementValidation::Invalid(error.clone());
    }
    let Some(edit_authority) = draft.authority.as_ref() else {
        return ReplacementValidation::Invalid(REOPEN.to_owned());
    };
    if let Err(error) = edit_authority.validate(model, TITLE) {
        return ReplacementValidation::Invalid(error);
    }
    let Some(authority) = draft.replacement_authority.as_ref() else {
        return ReplacementValidation::Invalid(REOPEN.to_owned());
    };
    if authority.component_id() != draft.source_component_id {
        return ReplacementValidation::Invalid(REOPEN.to_owned());
    }
    let validation = resolve_replacement(registry, model, authority, draft);
    if !draft.dirty
        && let ReplacementValidation::Resolved(resolved) = &validation
    {
        let same_identity = resolved.identity == draft.initial_target_identity;
        let same_spec = draft.initial_target_spec.as_ref().is_some_and(|initial| {
            *initial == resolved.review.target.clone().with_pin_choices(Vec::new())
        });
        if !same_identity || !same_spec {
            return ReplacementValidation::Invalid(REOPEN.to_owned());
        }
    }
    validation
}

fn validation_for_repaint(
    ctx: &Context,
    draft: &ReplaceInstanceDialogState,
    registry: &PropertyEditorSchema,
    model: &Model,
) -> ReplacementValidation {
    let key = ValidationCacheKey {
        source_component_id: draft.source_component_id,
        selected_component_id: model.schematic.session.editor.selection.single_component(),
        query: draft.replacement.trim().to_ascii_lowercase(),
        pins: draft.pins.clone(),
        every_instance: draft.every_instance,
        dirty: draft.dirty,
        preview_error: draft.preview_error.clone(),
        schematic_edit_read_only: model.schematic_edit_read_only(),
        library_revision: model.library_manager.revision(),
        project_revision: model.workspace.content.project.revision().get(),
        design_execution_epoch: model.design_execution_epoch,
        active_schematic_epoch: model.active_schematic_epoch,
        topology_version: model.schematic.topology_version(),
    };
    let cache_id = egui::Id::new("replace-instance-validation-cache");
    if let Some(cached) = ctx.data(|data| data.get_temp::<CachedReplacementValidation>(cache_id))
        && cached.key == key
    {
        return cached.validation;
    }
    let validation = validate_draft(draft, registry, model);
    ctx.data_mut(|data| {
        data.insert_temp(
            cache_id,
            CachedReplacementValidation {
                key,
                validation: validation.clone(),
            },
        );
    });
    validation
}

/// What `entry` is in the place of `source`. A source in the place of
/// another of its quantity keeps what the inspector's Function field keeps.
fn target_for(
    registry: &PropertyEditorSchema,
    model: &Model,
    entry: &InstanceCatalogEntry,
    source: &Component,
) -> Result<SchematicReplacementTargetSpec, String> {
    let target = entry.target_spec(model)?;
    if !changes_function(source.kind, target.kind()) {
        return Ok(target);
    }
    Ok(source_function_target(registry, source, target.kind())
        .with_terminals(target.terminals().to_vec()))
}

/// Whether both are independent sources of the same quantity.
fn changes_function(source: ComponentType, target: ComponentType) -> bool {
    let quantity = |kind| StimulusFamily::of(kind).and(StimulusKind::of(kind));
    quantity(source).is_some_and(|source| quantity(target) == Some(source))
}

fn resolve_replacement(
    registry: &PropertyEditorSchema,
    model: &Model,
    authority: &SchematicReplacementAuthority,
    draft: &ReplaceInstanceDialogState,
) -> ReplacementValidation {
    let catalog = instance_catalog(registry, model);
    let entry = match resolve_instance_catalog_entry(&catalog, &draft.replacement) {
        Ok(entry) => entry,
        Err(error) => return ReplacementValidation::Invalid(error),
    };
    if entry.is_same_master(authority.source_component()) {
        return ReplacementValidation::Invalid(
            "This is the part already placed. Choose a different one.".to_owned(),
        );
    }
    let authorities = if draft.every_instance {
        every_instance_authorities(&catalog, model, authority)
    } else {
        Ok(vec![authority.clone()])
    };
    // The parts differ in what they keep, not in their pins.
    let review = authorities.and_then(|authorities| {
        let own = target_for(registry, model, entry, authority.source_component())?;
        let review = model
            .schematic
            .review_replacement(
                &authorities,
                &own.with_pin_choices(draft.pins.clone()),
                &model.sheet_documents(),
            )
            .map_err(|error| error.to_string())?;
        let pins = review.target.pin_choices();
        let parts = (authorities.into_iter())
            .map(|part| {
                let target = target_for(registry, model, entry, part.source_component())?;
                Ok((part, target.with_pin_choices(pins.to_vec())))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok((parts, review))
    });
    let (parts, review) = match review {
        Ok(reviewed) => reviewed,
        Err(error) => return ReplacementValidation::Invalid(error),
    };
    // Every part is checked as the commit will make it: all of them replaced
    // together, each against what the ones before it left.
    let sheets = model.open_sheet_membership();
    let edited = validate_downstream(model, &AlreadyFailing::of(model), |candidate, symbols| {
        if draft.every_instance {
            let replaced = candidate.replace_instances(&parts, &sheets, symbols);
            replaced.map(drop)
        } else {
            candidate
                .replace_selected_instance(authority, &review.target, &sheets, symbols)
                .map(drop)
        }
    })
    .map_err(|refusal| refusal.of(&entry.template))
    .and_then(|edited| name_rows(model, &parts, &edited));
    let (named, refusal) = match edited {
        Ok(named) => (named, None),
        Err(refusal) => (Vec::new(), Some(refusal)),
    };
    let (rows, lost_values) = replacement_rows(registry, model, &parts, &review, named);
    ReplacementValidation::Resolved(Box::new(ResolvedReplacement {
        parts,
        rows,
        lost_values,
        identity: entry.identity.clone(),
        display: reviewed_display(entry, &review),
        review,
        refusal,
    }))
}

fn replacement_authority(
    catalog: &[InstanceCatalogEntry],
    model: &Model,
) -> Result<SchematicReplacementAuthority, String> {
    let component_id = model
        .schematic
        .session
        .editor
        .selection
        .single_component()
        .ok_or_else(|| "Select one part to replace.".to_owned())?;
    let component = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .ok_or_else(|| "The selected part is no longer on the drawing.".to_owned())?;
    if !is_replaceable(component) {
        return Err("A ground or a port cannot be replaced with a part.".to_owned());
    }
    let source_spec = authored_source_spec(catalog, model, component)?;
    model
        .schematic
        .replacement_authority_with_spec(source_spec, &model.sheet_documents())
        .map(|authority| driving(model, component, authority))
        .map_err(|error| error.to_string())
}

/// `authority` for `component` as it drives: a follower's type is its
/// stimulus's, which the drawn one can lag after a schematic undo.
fn driving(
    model: &Model,
    component: &Component,
    authority: SchematicReplacementAuthority,
) -> SchematicReplacementAuthority {
    let kind = model
        .workspace
        .content
        .stimulus_library
        .driven(component)
        .kind;
    authority.driving_as(kind)
}

pub(crate) fn authored_source_spec(
    catalog: &[InstanceCatalogEntry],
    model: &Model,
    component: &Component,
) -> Result<SchematicReplacementSourceSpec, String> {
    let mut template = component.clone();
    template.pos = Point::origin();
    template.rotation = Rotation::R0;
    template.mirror_h = false;
    template.mirror_v = false;
    let resolved = template.library_cell.as_ref().and_then(|binding| {
        SymbolResolver::new(
            &model.library_manager,
            &model.workspace.content.schematic_buffers,
        )
        .resolve_binding(binding)
    });
    let positions = template.terminal_positions_resolved(resolved.as_ref());
    let terminals = positions
        .into_iter()
        .map(|(name, offset)| {
            let direction = template.library_cell.as_ref().and_then(|binding| {
                binding
                    .terminal_order
                    .iter()
                    .position(|candidate| candidate.eq_ignore_ascii_case(&name))
                    .and_then(|index| binding.terminal_dirs.get(index))
                    .copied()
            });
            let terminal = SchematicReplacementTerminal::new(name, offset);
            direction.map_or(terminal.clone(), |direction| {
                terminal.with_direction(direction)
            })
        })
        .collect();
    let spec = SchematicReplacementSourceSpec::from_component(component)
        .map_err(|error| error.to_string())?;
    let mut parameter_keys = spec.parameter_keys().to_vec();
    parameter_keys.extend(
        catalog
            .iter()
            .filter(|entry| entry.is_same_master(component))
            .flat_map(|entry| &entry.parameters)
            .map(|parameter| parameter.name().to_owned()),
    );
    parameter_keys.sort_by_key(|name| name.to_ascii_lowercase());
    parameter_keys.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    Ok(spec
        .with_terminals(terminals)
        .with_parameter_keys(parameter_keys))
}

/// One part that can stand in for the selected instance, with what becomes
/// of the instance's pins and values.
struct RankedReplacement {
    entry: InstanceCatalogEntry,
    review: SchematicReplacementReview,
}

/// Which of `ranked` is the form's opening choice: the first whose
/// replacement also passes the downstream checks. Without one, why the
/// likeliest was refused, or nothing when there is none.
fn best_replacement(
    model: &Model,
    authority: &SchematicReplacementAuthority,
    ranked: &[RankedReplacement],
) -> Result<usize, Option<DownstreamRefusal>> {
    let sheets = model.open_sheet_membership();
    let failing = AlreadyFailing::of(model);
    let mut first_refusal = None;
    for (index, candidate) in ranked.iter().enumerate() {
        let checked = validate_downstream(model, &failing, |drawing, symbols| {
            drawing
                .replace_selected_instance(authority, &candidate.review.target, &sheets, symbols)
                .map(drop)
        });
        match checked {
            Ok(_) => return Ok(index),
            Err(refusal) => {
                first_refusal.get_or_insert(refusal);
            }
        }
    }
    Err(first_refusal)
}

/// Why no other part can stand in for the selected instance, by kind: what a
/// greyed Replace instance row says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoReplacement {
    /// No other part can take its wires.
    LosesConnections,
    /// Every part that fits leaves the hierarchy unresolved.
    BreaksHierarchy,
    /// Every part that fits makes the netlist fail.
    BreaksNetlist,
}

impl NoReplacement {
    /// The reason as a command's unavailable state completes it.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::LosesConnections => "no other part can take its wires",
            Self::BreaksHierarchy => "every part that fits leaves the hierarchy unresolved",
            Self::BreaksNetlist => "every part that fits makes the netlist fail",
        }
    }

    /// The reason as a sentence of its own, for a menu row's tooltip.
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::LosesConnections => "No other part can take its wires",
            Self::BreaksHierarchy => "Every part that fits leaves the hierarchy unresolved",
            Self::BreaksNetlist => "Every part that fits makes the netlist fail",
        }
    }
}

/// Why one candidate's replacement was refused after its preview passed.
#[derive(Debug, Clone)]
struct DownstreamRefusal {
    kind: NoReplacement,
    message: String,
}

impl DownstreamRefusal {
    fn message(self) -> String {
        self.message
    }

    /// The same for the reader who chose `part`: one that runs nothing until
    /// it has a model says that.
    fn of(self, part: &Component) -> String {
        match part.unchosen_model() {
            Some(UnchosenModel::MustBeChosen(device))
                if self.kind == NoReplacement::BreaksNetlist =>
            {
                format!(
                    "The new part has no model, and a {} needs one of its own.",
                    device.singular()
                )
            }
            _ => self.message,
        }
    }
}

/// What the replacement availability was worked out from: the selection and
/// everything a candidate's preview and checks read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AvailabilityKey {
    selected_component_id: Option<u64>,
    library_revision: u64,
    project_revision: u64,
    design_execution_epoch: u64,
    active_schematic_epoch: u64,
    topology_version: u64,
    content_version: u64,
}

thread_local! {
    /// The last availability worked out: a greyed row is asked every frame
    /// its menu is open, and each answer reads every part and netlists the
    /// likeliest.
    static AVAILABILITY: std::cell::RefCell<Option<(AvailabilityKey, Option<NoReplacement>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Why Replace instance has nothing to offer the selected instance, when
/// [`replace_instance_available`] holds but no part passes the checks the
/// form makes before it opens: the row is greyed with this instead of
/// opening nothing.
pub fn replace_instance_refusal(
    registry: &PropertyEditorSchema,
    model: &Model,
) -> Option<NoReplacement> {
    let key = AvailabilityKey {
        selected_component_id: model.schematic.session.editor.selection.single_component(),
        library_revision: model.library_manager.revision(),
        project_revision: model.workspace.content.project.revision().get(),
        design_execution_epoch: model.design_execution_epoch,
        active_schematic_epoch: model.active_schematic_epoch,
        topology_version: model.schematic.topology_version(),
        content_version: model.schematic.content_version(),
    };
    if let Some(refusal) = AVAILABILITY.with_borrow(|cached| {
        cached
            .as_ref()
            .filter(|(cached, _)| *cached == key)
            .map(|(_, refusal)| *refusal)
    }) {
        return refusal;
    }
    let catalog = instance_catalog(registry, model);
    let refusal = match replacement_authority(&catalog, model) {
        Err(_) => Some(NoReplacement::LosesConnections),
        Ok(authority) => {
            let ranked = ranked_replacements(registry, catalog, model, &authority);
            match best_replacement(model, &authority, &ranked) {
                Ok(_) => None,
                Err(Some(refusal)) => Some(refusal.kind),
                Err(None) => Some(NoReplacement::LosesConnections),
            }
        }
    };
    AVAILABILITY.with_borrow_mut(|cached| *cached = Some((key, refusal)));
    refusal
}

/// Every other part the selected instance can be replaced with, the likeliest
/// first: one that has a pin of the name for every wired one before one whose
/// pins the reader chooses, then same device prefix, same pin count, most pins
/// kept by name, most parameters, same library. These are the form's choices.
fn ranked_replacements(
    registry: &PropertyEditorSchema,
    catalog: Vec<InstanceCatalogEntry>,
    model: &Model,
    authority: &SchematicReplacementAuthority,
) -> Vec<RankedReplacement> {
    let source = authority.source_component();
    let source_library = source
        .library_cell
        .as_ref()
        .map(|binding| binding.library.as_str());
    let sheets = model.sheet_documents();
    let Ok(trials) = model.schematic.replacement_trials(authority, &sheets) else {
        return Vec::new();
    };
    let mut candidates = catalog
        .into_iter()
        // A coupling has no pins, so it stands in for nothing.
        .filter(|entry| !entry.terminal_names.is_empty() && !entry.is_same_master(source))
        .filter_map(|entry| {
            let target = target_for(registry, model, &entry, source).ok()?;
            let review = model
                .schematic
                .review_replacement(std::slice::from_ref(authority), &target, &sheets)
                .ok()?;
            let choices = review.target.pin_choices().len();
            if let Err(error) = trials.preview(&review.target)
                && (choices == 0 || !another_pin_may_fit(&error))
            {
                return None;
            }
            let part = review.parts.first()?;
            let kept = part.mapped_terminal_count - choices;
            let library = entry.template.library_cell.as_ref();
            let rank = (
                choices == 0,
                entry.template.kind.spice_prefix() == source.kind.spice_prefix(),
                part.source_terminal_count == part.target_terminal_count,
                kept,
                part.mapped_parameter_count,
                library
                    .zip(source_library)
                    .is_some_and(|(binding, library)| {
                        binding.library.eq_ignore_ascii_case(library)
                    }),
            );
            Some((rank, RankedReplacement { entry, review }))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|(left_rank, left), (right_rank, right)| {
        right_rank
            .cmp(left_rank)
            .then_with(|| left.entry.identity.cmp(&right.entry.identity))
    });
    candidates.into_iter().map(|(_, ranked)| ranked).collect()
}

/// Whether a wire that cannot follow its pin to where it goes might follow it
/// to another of the new part's pins.
fn another_pin_may_fit(error: &SchematicReplacementError) -> bool {
    matches!(
        error,
        SchematicReplacementError::FixedElectricalAnchor { .. }
            | SchematicReplacementError::PinOnAnotherPin { .. }
            | SchematicReplacementError::DegenerateWire { .. }
            | SchematicReplacementError::OrthogonalRouteUnavailable { .. }
    )
}

/// What the open drawing fails as it stands, which no replacement is blamed
/// for.
struct AlreadyFailing {
    hierarchy: HashSet<String>,
    /// Its netlist's errors; None when it has no netlist, as while a cell is
    /// missing with a configuration active.
    netlist: Option<HashSet<String>>,
}

impl AlreadyFailing {
    fn of(model: &Model) -> Self {
        let netlist = generate_candidate_netlist(model, &model.schematic).ok();
        Self {
            hierarchy: hierarchy_failures(&model.workspace.resolve_hierarchy_with_active(
                &model.library_manager,
                &model.workspace.content.active_view,
                &model.schematic,
            )),
            netlist: netlist.map(|netlist| {
                (netlist.errors.iter())
                    .map(|error| error.trim().to_owned())
                    .collect()
            }),
        }
    }
}

/// Whether the drawing `replace` makes of a copy of the open one still
/// resolves and netlists, beyond what is `failing` in the open one; the copy
/// when it does.
fn validate_downstream(
    model: &Model,
    failing: &AlreadyFailing,
    replace: impl FnOnce(
        &mut SchematicState,
        &dyn Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    ) -> Result<(), SchematicReplacementError>,
) -> Result<SchematicState, DownstreamRefusal> {
    let refused = |kind, message: String| DownstreamRefusal { kind, message };
    let mut candidate = model.schematic.clone();
    let symbols = SymbolResolver::new(
        &model.library_manager,
        &model.workspace.content.schematic_buffers,
    );
    replace(&mut candidate, &|cell| symbols.resolve_binding(cell))
        .map_err(|error| refused(NoReplacement::LosesConnections, error.to_string()))?;

    let candidate_hierarchy = model.workspace.resolve_hierarchy_with_active(
        &model.library_manager,
        &model.workspace.content.active_view,
        &candidate,
    );
    let new_failures = hierarchy_failures(&candidate_hierarchy)
        .difference(&failing.hierarchy)
        .cloned()
        .collect::<Vec<_>>();
    if !new_failures.is_empty() {
        return Err(refused(
            NoReplacement::BreaksHierarchy,
            format!(
                "The new part leaves the hierarchy unresolved: {}.",
                new_failures.join("; ")
            ),
        ));
    }

    let candidate_generation = match generate_candidate_netlist(model, &candidate) {
        Ok(generation) => generation,
        // The hierarchy has nothing in it that fails anew, so what stops the
        // netlist stopped it before.
        Err(_) if failing.netlist.is_none() => return Ok(candidate),
        Err(message) => return Err(refused(NoReplacement::BreaksNetlist, message)),
    };
    let new_errors = candidate_generation
        .errors
        .into_iter()
        .filter(|error| match &failing.netlist {
            Some(failing) => !failing.contains(error.trim()),
            // Nothing says what the rest of the drawing failed before, so
            // only what is about a replaced part is new.
            None => is_about_a_changed_part(error, &model.schematic, &candidate),
        })
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    if !new_errors.is_empty() {
        // Each is a sentence of its own, which some leave without its stop.
        let sentences = new_errors
            .iter()
            .map(|error| format!("{}.", error.trim().trim_end_matches('.')))
            .collect::<Vec<_>>();
        return Err(refused(NoReplacement::BreaksNetlist, sentences.join(" ")));
    }
    Ok(candidate)
}

/// Whether `error` is raised about a part of `after` that `before` does not
/// have as it is.
fn is_about_a_changed_part(
    error: &GenerationError,
    before: &SchematicState,
    after: &SchematicState,
) -> bool {
    let Some(ErrorPlace::Part(part)) = error.place() else {
        return false;
    };
    let drawn = |drawing: &SchematicState| {
        let parts = &drawing.document().components;
        parts
            .iter()
            .find(|drawn| drawn.id == part.component)
            .cloned()
    };
    drawn(before) != drawn(after)
}

fn hierarchy_failures(
    resolution: &crate::state::workspace::HierarchyResolution,
) -> HashSet<String> {
    resolution
        .bindings
        .iter()
        .filter(|binding| !binding.status.is_resolved())
        .map(|binding| {
            format!(
                "{} ({}){}",
                binding.reference.display_path(),
                binding.status.label(),
                binding
                    .diagnostic
                    .as_deref()
                    .map(|diagnostic| format!(": {diagnostic}"))
                    .unwrap_or_default()
            )
        })
        .collect()
}

/// Netlist one candidate sheet against the configured design.
///
/// The design is resolved with the candidate as the open sheet, so every
/// instance is bound to the master the candidate gives it: the open sheet's
/// own projection still binds a replaced one to the master it had. The
/// candidate's is kept apart from the project's.
fn generate_candidate_netlist(
    model: &Model,
    schematic: &crate::state::SchematicState,
) -> Result<rspice_simulation::netlist_gen::NetlistResult, String> {
    let projection = model
        .workspace
        .inspect_candidate_design_projection(
            &model.workspace.content.configuration_sets,
            &model.library_manager,
            &model.workspace.content.active_view,
            schematic,
            &model.workspace.candidate_projection_cache(),
        )
        .and_then(|projection| projection.into_execution())
        .map_err(|error| error.to_string())?;
    let hierarchy =
        HierarchySource::from_design_projection(model.library_manager.catalog(), &projection);
    Ok(generate_netlist_hierarchical(
        schematic,
        &[],
        &hierarchy,
        &model.source_data(),
    ))
}

fn current_display(component: &Component) -> String {
    format!("{} \u{00b7} {}", component.name, master_name(component))
}

/// The name a placed part's master is read by: a built-in part's name, a
/// cell's, or its kind as the palette names it.
fn master_name(component: &Component) -> std::borrow::Cow<'static, str> {
    component.library_cell.as_ref().map_or_else(
        || component.kind_name(),
        |binding| std::borrow::Cow::Owned(binding.master_name().to_owned()),
    )
}

/// Whether two placed parts are instances of one master: the same kind and
/// symbol, and, bound to a library cell, the same cell view of it.
fn same_master(a: &Component, b: &Component) -> bool {
    a.kind == b.kind
        && a.symbol_variant == b.symbol_variant
        && match (&a.library_cell, &b.library_cell) {
            (Some(a), Some(b)) => a.library == b.library && a.cell == b.cell && a.view == b.view,
            (None, None) => true,
            _ => false,
        }
}

/// The drawing's other instances of `source_id`'s master, in drawing order.
fn other_instances(model: &Model, source_id: u64) -> Vec<&Component> {
    let components = &model.schematic.document().components;
    let Some(source) = components
        .iter()
        .find(|component| component.id == source_id)
    else {
        return Vec::new();
    };
    components
        .iter()
        .filter(|component| component.id != source_id && same_master(source, component))
        .collect()
}

/// The authority every instance replaced together needs: the reviewed
/// source's own first, then each other instance of its master's, as it
/// stands now.
fn every_instance_authorities(
    catalog: &[InstanceCatalogEntry],
    model: &Model,
    source: &SchematicReplacementAuthority,
) -> Result<Vec<SchematicReplacementAuthority>, String> {
    let sheets = model.sheet_documents();
    let mut authorities = vec![source.clone()];
    for other in other_instances(model, source.component_id()) {
        let authority = authored_source_spec(catalog, model, other).and_then(|spec| {
            model
                .schematic
                .replacement_authority_for(other.id, spec, &sheets)
                .map(|authority| driving(model, other, authority))
                .map_err(|error| error.to_string())
        });
        authorities.push(authority.map_err(|error| format!("{}: {error}", other.name))?);
    }
    Ok(authorities)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::state::{Component, ComponentType, Wire};
    use crate::workbench::design::test_host::DesignTestHost;

    pub(crate) fn placed_source(params: &str) -> DesignTestHost {
        let mut state = DesignTestHost::default();
        let id = state
            .model
            .schematic
            .add_component(ComponentType::VoltageSource, Point::origin());
        if !params.is_empty() {
            state
                .model
                .schematic
                .document_mut_for_test()
                .components
                .iter_mut()
                .find(|component| component.id == id)
                .expect("the placed source is retained")
                .params = params.to_owned();
        }
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(id);
        state
    }

    /// A follower whose drawing lags its stimulus's type, as a schematic undo
    /// past a stimulus retype leaves it, is judged by the type it drives as:
    /// a replacement of the stimulus's type is offered, and one of the type it
    /// was drawn with is refused.
    #[test]
    fn a_follower_is_replaced_by_the_type_its_stimulus_drives_not_the_one_it_was_drawn() {
        use crate::state::SchematicReplacementError;
        use crate::state::stimulus_library::definition::StimulusDefinition;

        let mut state = placed_source("");
        let mut stimulus =
            StimulusDefinition::new("tone", ComponentType::VoltageSourceSin).expect("a stimulus");
        stimulus.params = "va=1 freq=1k".to_owned();
        state
            .model
            .workspace
            .content
            .stimulus_library
            .insert(stimulus.clone())
            .expect("the library takes it");
        let id = state
            .model
            .schematic
            .session
            .editor
            .selection
            .single_component()
            .expect("the source is selected");
        {
            let source = state
                .model
                .schematic
                .document_mut_for_test()
                .components
                .iter_mut()
                .find(|component| component.id == id)
                .expect("the placed source");
            stimulus.use_on(source).expect("it follows");
            // Drawn with the type its stimulus had before a retype.
            source.kind = ComponentType::VoltageSourcePulse;
        }
        let catalog = instance_catalog(&state.design.property_registry, &state.model);
        let authority =
            replacement_authority(&catalog, &state.model).expect("the follower can be reviewed");
        let refused = |kind| {
            matches!(
                state.model.schematic.preview_instance_replacement(
                    &authority,
                    &SchematicReplacementTargetSpec::primitive(kind),
                    &state.model.sheet_documents(),
                ),
                Err(SchematicReplacementError::FollowsStimulus { .. })
            )
        };
        assert!(refused(ComponentType::VoltageSourcePulse));
        assert!(!refused(ComponentType::VoltageSourceSin));
    }

    #[test]
    fn replacement_is_unavailable_without_exactly_one_instance() {
        let state = DesignTestHost::default();
        assert!(!replace_instance_available(&state.model));
    }

    /// Every built-in part can be the new one: none is refused for a value it
    /// starts with. The rest need something only the reader has: a source's
    /// data file, or the model of a self-heating transistor. A part with no
    /// pins is never the new one.
    #[test]
    fn no_built_in_part_is_refused_for_its_own_defaults() {
        let mut refused = std::collections::BTreeMap::new();
        for kind in [ComponentType::Resistor, ComponentType::VoltageSource] {
            let mut state = DesignTestHost::default();
            let schematic = &mut state.model.schematic;
            let id = schematic.add_component(kind, Point::new(200, 200));
            schematic.session.editor.selection.select_only_component(id);
            let (authority, ranked) = ranked(&state);
            for candidate in ranked {
                assert_ne!(candidate.entry.identity, "primitive/coupledinductor");
                let sheets = state.model.open_sheet_membership();
                let target = &candidate.review.target;
                let checked = validate_downstream(
                    &state.model,
                    &AlreadyFailing::of(&state.model),
                    |drawing, symbols| {
                        drawing
                            .replace_selected_instance(&authority, target, &sheets, symbols)
                            .map(drop)
                    },
                );
                if let Err(refusal) = checked {
                    refused.insert(candidate.entry.identity, refusal.message());
                }
            }
        }
        assert_eq!(
            refused.keys().collect::<Vec<_>>(),
            [
                "primitive/currentsourcepwlfile",
                "primitive/npnbjt5",
                "primitive/pnpbjt5",
                "primitive/voltagesourcepwlfile",
            ],
            "{refused:#?}"
        );
    }

    /// Files `<library>/blk`, a block whose schematic presents `ports`.
    fn add_block(
        state: &mut DesignTestHost,
        library: &str,
        ports: &[&str],
    ) -> crate::state::LibraryCellInstance {
        use crate::state::{Cell, Library, LibraryCellInstance, SchematicState, View, ViewType};

        let mut master = SchematicState::default();
        for (name, x) in ports.iter().zip((0..).step_by(40)) {
            let port = master.add_component(ComponentType::Port, Point::new(x, 0));
            master
                .document_mut_for_test()
                .components
                .iter_mut()
                .find(|component| component.id == port)
                .expect("the placed port is retained")
                .value = (*name).to_owned();
        }
        let mut binding = LibraryCellInstance::new(library, "blk", "schematic");
        binding.bind_interface(&master.interface_ports());
        let mut cell = Cell::new("blk");
        cell.add_view(View::new("schematic", ViewType::Schematic));
        let mut filed = Library::new(library);
        filed.add_cell(cell);
        state.model.library_manager.add_library(filed);
        state
            .model
            .workspace
            .insert_schematic_editor(format!("{library}/blk/schematic"), master);
        binding
    }

    /// One instance of `work/blk`, with a wire on each of more pins than any
    /// other part has.
    fn block_with_more_wires_than_any_part_takes() -> DesignTestHost {
        let mut state = DesignTestHost::default();
        let names = (0..200).map(|pin| format!("ZQX{pin}")).collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let binding = add_block(&mut state, "work", &names);
        let id = state
            .model
            .schematic
            .add_library_cell_component(Point::new(200, 200), binding);
        let document = state.model.schematic.document_mut_for_test();
        let part = (document.components.iter())
            .find(|part| part.id == id)
            .expect("the block is placed")
            .clone();
        for (wire, (_, at)) in (900..).zip(part.terminal_positions_resolved(None)) {
            let far = Point::new(at.x + 40 * (at.x - part.pos.x).signum(), at.y);
            document.wires.push(Wire::segment(wire, at, far));
        }
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(id);
        state
    }

    /// Draws a wire from each of `pins` of the part `id`, straight away from
    /// it.
    fn wire_pins(state: &mut DesignTestHost, id: u64, pins: &[&str]) {
        let document = state.model.schematic.document_mut_for_test();
        let part = (document.components.iter())
            .find(|part| part.id == id)
            .expect("the part is placed")
            .clone();
        let bound = part.library_cell.as_ref().map(|cell| &cell.terminal_order);
        for (index, (name, at)) in part.terminal_positions_resolved(None).iter().enumerate() {
            let name = bound.map_or(name, |names| &names[index]);
            if !pins.contains(&name.as_str()) {
                continue;
            }
            let (x, y) = (at.x - part.pos.x, at.y - part.pos.y);
            let far = if x.abs() > y.abs() {
                Point::new(at.x + 400 * x.signum(), at.y)
            } else {
                Point::new(at.x, at.y + 400 * y.signum())
            };
            let wire = 900 + document.wires.len() as u64;
            document.wires.push(Wire::segment(wire, *at, far));
        }
    }

    /// Replaces the selected part with `replacement` through the form.
    fn replace_with(state: &mut DesignTestHost, replacement: &str) {
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        assert!(
            state.design.replace_instance.open,
            "{replacement}: {:?}",
            state.prompt_text()
        );
        state.design.replace_instance.replacement = replacement.to_owned();
        state.design.replace_instance.mark_edited();
        commit(state);
    }

    fn commit(state: &mut DesignTestHost) {
        let validation = validate_draft(
            &state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
        );
        assert_eq!(validation.error(), None);
        ReplaceInstance {
            dialog: &mut state.design.replace_instance,
            registry: &state.design.property_registry,
            model: &mut state.model,
            workbench: &mut state.workbench,
        }
        .commit_instance_replacement();
        assert!(!state.design.replace_instance.open);
    }

    /// The pins of the part `id` that a wire ends on, in the order the wires
    /// were drawn. No wire is left off a pin.
    fn wired_pins(state: &DesignTestHost, id: u64) -> Vec<String> {
        let document = state.model.schematic.document();
        let part = (document.components.iter())
            .find(|part| part.id == id)
            .expect("the part stays");
        let pins = part.terminal_positions_resolved(None);
        let bound = part.library_cell.as_ref().map(|cell| &cell.terminal_order);
        let all = (document.components.iter())
            .flat_map(|part| part.terminal_positions_resolved(None))
            .map(|(_, at)| at)
            .collect::<HashSet<_>>();
        (document.wires.iter())
            .inspect(|wire| {
                assert!(
                    [wire.start(), wire.end()]
                        .into_iter()
                        .flatten()
                        .any(|end| all.contains(&end)),
                    "wire {} is on no pin",
                    wire.id
                );
            })
            .filter_map(|wire| {
                let index = pins
                    .iter()
                    .position(|(_, at)| wire.start() == Some(*at) || wire.end() == Some(*at))?;
                Some(bound.map_or(&pins[index].0, |names| &names[index]).clone())
            })
            .collect()
    }

    /// The parts offered for the selected one, the likeliest first.
    fn ranked(state: &DesignTestHost) -> (SchematicReplacementAuthority, Vec<RankedReplacement>) {
        let catalog = instance_catalog(&state.design.property_registry, &state.model);
        let authority = replacement_authority(&catalog, &state.model).expect("a replaceable part");
        let ranked = ranked_replacements(
            &state.design.property_registry,
            catalog,
            &state.model,
            &authority,
        );
        (authority, ranked)
    }

    /// A drawing with a part of each of `kinds`, the first selected, each
    /// wired at the pins named with it.
    fn wired_parts(kinds: &[(ComponentType, &[&str])]) -> (DesignTestHost, Vec<u64>) {
        let mut state = DesignTestHost::default();
        let ids = kinds
            .iter()
            .zip((0..).step_by(2000))
            .map(|((kind, pins), x)| {
                let id = (state.model.schematic).add_component(*kind, Point::new(x, 200));
                wire_pins(&mut state, id, pins);
                id
            })
            .collect::<Vec<_>>();
        (state.model.schematic.session.editor.selection).select_only_component(ids[0]);
        (state, ids)
    }

    fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
        of.iter()
            .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
            .collect()
    }

    /// A wired part can become one whose pins go by other names, as long as
    /// it has enough of them; one that keeps every wired pin by name comes
    /// first.
    #[test]
    fn a_wired_resistor_becomes_a_diode() {
        let (mut state, ids) = wired_parts(&[(ComponentType::Resistor, &["+", "-"])]);
        let (_, offered) = ranked(&state);
        assert!(
            offered.is_sorted_by_key(|part| part.review.target.pin_choices().len() > 0),
            "a part whose pins are chosen ranks below one that keeps them"
        );
        let diode = offered
            .iter()
            .find(|part| part.entry.identity == "primitive/diode")
            .expect("the diode is offered");
        assert_eq!(
            diode.review.target.pin_choices(),
            pairs(&[("+", "A"), ("-", "K")])
        );

        replace_with(&mut state, "primitive/diode");
        assert_eq!(wired_pins(&state, ids[0]), ["A", "K"]);
    }

    /// A transistor's wires go to the pin that does the same, and a letter
    /// that means another pin joins nothing: `B` is a bipolar transistor's
    /// base and a MOSFET's body.
    /// While a configuration is active, a drawing with a missing cell has no
    /// netlist. A sound part of it can still be replaced, and so can the
    /// instance whose cell is missing.
    #[test]
    fn a_missing_cell_does_not_keep_other_parts_from_being_replaced() {
        let (mut state, ids) = wired_parts(&[(ComponentType::Resistor, &["1"])]);
        let binding = add_block(&mut state, "lost", &["1", "2"]);
        let broken =
            (state.model.schematic).add_library_cell_component(Point::new(4000, 200), binding);
        let active = state.model.workspace.content.active_view.clone();
        (state.model.workspace.content.configuration_sets)
            .create(crate::state::ConfigurationSetDefinition {
                name: "typical".to_owned(),
                root: active,
                dut_path: "/".to_owned(),
                executable_view_policy: vec!["schematic".to_owned()],
                stop_views: Vec::new(),
                unresolved_policy: crate::state::UnresolvedBindingPolicy::BlockNetlist,
                black_box_policy:
                    crate::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
                overrides: Vec::new(),
                cell_bindings: Vec::new(),
                model_profile: crate::state::ConfigurationModelProfile::ProjectRunSetSections,
                owner: "the replacement test".to_owned(),
            })
            .expect("a configuration");
        let refusal = |state: &DesignTestHost| {
            replace_instance_refusal(&state.design.property_registry, &state.model)
        };
        assert_eq!(refusal(&state), None);

        state.model.library_manager.remove_library("lost");
        (state.model.workspace.content.schematic_buffers).remove("lost/blk/schematic");
        assert!(generate_candidate_netlist(&state.model, &state.model.schematic).is_err());
        assert_eq!(refusal(&state), None, "the resistor");
        replace_with(&mut state, "primitive/capacitor");
        let kind = |state: &DesignTestHost, id| {
            let parts = &state.model.schematic.document().components;
            parts
                .iter()
                .find(|part| part.id == id)
                .map(|part| part.kind)
        };
        assert_eq!(kind(&state, ids[0]), Some(ComponentType::Capacitor));

        let selection = &mut state.model.schematic.session.editor.selection;
        selection.select_only_component(broken);
        assert_eq!(refusal(&state), None, "the instance whose cell is missing");
        replace_with(&mut state, "primitive/inductor");
        assert_eq!(kind(&state, broken), Some(ComponentType::Inductor));
        assert!(generate_candidate_netlist(&state.model, &state.model.schematic).is_ok());
    }

    #[test]
    fn a_transistors_wires_go_by_what_its_pins_do() {
        let (mut state, ids) = wired_parts(&[(ComponentType::NpnBjt, &["C", "B", "E"])]);
        let (_, offered) = ranked(&state);
        let named = |identity: &str| {
            offered
                .iter()
                .find(|part| part.entry.identity == identity)
                .map(|part| part.review.target.pin_choices().to_vec())
        };
        assert_eq!(
            named("primitive/nmos"),
            Some(pairs(&[("C", "D"), ("B", "G"), ("E", "S")]))
        );
        assert_eq!(named("primitive/pnpbjt"), Some(Vec::new()));
        assert_eq!(
            named("primitive/resistor"),
            None,
            "two pins cannot take three wires"
        );

        replace_with(&mut state, "primitive/nmos");
        assert_eq!(wired_pins(&state, ids[0]), ["D", "G", "S"]);
    }

    /// Every instance replaced together gets the same pins, and a pin that
    /// only another instance has a wire on is asked about too.
    #[test]
    fn every_instance_gets_a_pin_for_each_wire_any_of_them_has() {
        let (mut state, ids) = wired_parts(&[
            (ComponentType::Resistor, &["+"]),
            (ComponentType::Resistor, &["+", "-"]),
        ]);
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        let dialog = &mut state.design.replace_instance;
        dialog.replacement = "primitive/diode".to_owned();
        dialog.mark_edited();
        for (every, choices) in [
            (false, pairs(&[("+", "A")])),
            (true, pairs(&[("+", "A"), ("-", "K")])),
        ] {
            state.design.replace_instance.every_instance = every;
            assert_eq!(resolved(&state).review.target.pin_choices(), choices);
        }

        commit(&mut state);
        assert_eq!(wired_pins(&state, ids[0]), ["A"]);
        assert_eq!(wired_pins(&state, ids[1]), ["A", "K"]);
    }

    /// What the open form's draft is read as.
    fn resolved(state: &DesignTestHost) -> Box<ResolvedReplacement> {
        match validate_draft(
            &state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
        ) {
            ReplacementValidation::Resolved(resolved) => resolved,
            ReplacementValidation::Invalid(why) => panic!("{why}"),
        }
    }

    /// A part that came with its drawing's own artwork draws the new part once
    /// it is replaced, and its wires end on the new part's pins: an imported
    /// built-in part and an imported cell, each replaced by a built-in part
    /// and by a cell.
    #[test]
    fn a_replaced_import_draws_the_new_part_and_its_wires_end_on_the_new_pins() {
        use crate::state::{PortDirection, SymbolDocument, SymbolPin};

        for cell in [true, false] {
            for (target, pins) in [
                ("primitive/voltagesource", ["+", "-"]),
                ("other/blk/schematic", ["P", "N"]),
            ] {
                let mut state = DesignTestHost::default();
                let names = if cell { ["P", "N"] } else { ["+", "-"] };
                let at = Point::new(200, 200);
                let binding = cell.then(|| add_block(&mut state, "imported", &names));
                add_block(&mut state, "other", &["P", "N"]);
                let schematic = &mut state.model.schematic;
                let id = match binding {
                    Some(binding) => schematic.add_library_cell_component(at, binding),
                    None => schematic.add_component(ComponentType::Resistor, at),
                };
                schematic.session.editor.selection.select_only_component(id);
                // The drawing's pins, away from where RSpice puts them.
                let drawn = [Point::new(0, -20), Point::new(0, 60)];
                (schematic.document_mut_for_test().components.iter_mut())
                    .find(|part| part.id == id)
                    .expect("the part is placed")
                    .set_source_symbol(SymbolDocument {
                        pins: names
                            .iter()
                            .zip(drawn)
                            .map(|(name, pin)| {
                                SymbolPin::new(*name, PortDirection::InOut, Some(pin))
                            })
                            .collect(),
                        ..SymbolDocument::default()
                    });
                wire_pins(&mut state, id, &names);

                replace_with(&mut state, target);
                let part = (state.model.schematic.document().components.iter())
                    .find(|part| part.id == id)
                    .expect("the part stays");
                assert!(part.source_symbol().is_none(), "cell {cell}, {target}");
                assert_eq!(wired_pins(&state, id), pins, "cell {cell}, {target}");
            }
        }
    }

    #[test]
    fn the_row_is_greyed_with_why_no_master_fits_rather_than_opening_nothing() {
        let mut state = block_with_more_wires_than_any_part_takes();
        assert!(
            replace_instance_available(&state.model),
            "other masters exist"
        );
        assert!(
            replacement_authority(
                &instance_catalog(&state.design.property_registry, &state.model),
                &state.model
            )
            .is_ok(),
            "the instance itself is a valid source"
        );
        assert_eq!(
            replace_instance_refusal(&state.design.property_registry, &state.model),
            Some(NoReplacement::LosesConnections)
        );
        assert_eq!(
            NoReplacement::LosesConnections.reason(),
            "no other part can take its wires"
        );

        let source = placed_source("");
        assert_eq!(
            replace_instance_refusal(&source.design.property_registry, &source.model),
            None,
            "a source another source can stand in for is offered"
        );

        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        assert!(!state.design.replace_instance.open);
    }

    #[test]
    fn a_replacement_is_reported_by_the_name_the_list_shows() {
        let mut state = placed_source("");
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        let replacement = state.design.replace_instance.candidates[0].display.clone();
        ReplaceInstance {
            dialog: &mut state.design.replace_instance,
            registry: &state.design.property_registry,
            model: &mut state.model,
            workbench: &mut state.workbench,
        }
        .commit_instance_replacement();

        let prompt = state.prompt_text().unwrap_or_default().to_owned();
        assert!(
            prompt.starts_with(&format!("Replaced V1 with {replacement};")),
            "{prompt}"
        );
        assert!(!prompt.contains("primitive/"), "{prompt}");
    }

    /// Every instance of the master is replaced at once when the reader asks
    /// for it, and the whole replacement is one step of the history.
    #[test]
    fn every_instance_of_the_master_is_replaced_as_one_undo_step() {
        let mut state = placed_source("");
        state
            .model
            .schematic
            .add_component(ComponentType::VoltageSource, Point::new(200, 0));
        let masters = |state: &DesignTestHost| {
            state
                .model
                .schematic
                .document()
                .components
                .iter()
                .map(|component| (component.kind, component.library_cell.clone()))
                .collect::<Vec<_>>()
        };
        let before = masters(&state);
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        assert_eq!(
            other_instances(
                &state.model,
                state.design.replace_instance.source_component_id
            )
            .len(),
            1
        );
        state.design.replace_instance.every_instance = true;
        let replacement = state.design.replace_instance.candidates[0].display.clone();
        ReplaceInstance {
            dialog: &mut state.design.replace_instance,
            registry: &state.design.property_registry,
            model: &mut state.model,
            workbench: &mut state.workbench,
        }
        .commit_instance_replacement();

        let prompt = state.prompt_text().unwrap_or_default().to_owned();
        assert!(
            prompt.starts_with(&format!(
                "Replaced 2 instances of Voltage Source with {replacement};"
            )),
            "{prompt}"
        );
        let after = masters(&state);
        assert_ne!(after[0], before[0]);
        assert_eq!(after[0], after[1], "both stand on the new master");
        assert!(state.model.schematic.undo());
        assert_eq!(masters(&state), before, "one undo puts both back");
    }

    #[test]
    fn current_display_uses_stable_reference_and_master() {
        let component = Component::new(9, ComponentType::VoltageSource, Point::origin())
            .with_name_value("VREF", "1.2");
        assert_eq!(current_display(&component), "VREF \u{00b7} Voltage Source");
    }

    /// A built-in part is named as the shelf names it, not by the subcircuit
    /// or code model its card calls.
    #[test]
    fn a_built_in_part_is_named_as_the_shelf_names_it() {
        use rspice_design::schematic::converter_catalog::{
            converter_library_binding, converter_parts,
        };
        let named = |binding| {
            let mut component = Component::new(9, ComponentType::CellInstance, Point::origin())
                .with_library_cell(binding);
            component.name = "U1".to_owned();
            current_display(&component)
        };
        for part in crate::state::functional_parts() {
            assert_eq!(
                named(crate::state::functional_library_binding(part)),
                format!("U1 \u{00b7} {}", part.display_name)
            );
        }
        for part in converter_parts() {
            assert_eq!(
                named(converter_library_binding(part)),
                format!("U1 \u{00b7} {}", part.display_name)
            );
        }
    }

    #[test]
    fn voltage_source_variants_offer_a_real_compatible_replacement() {
        let mut state = DesignTestHost::default();
        let id = state
            .model
            .schematic
            .add_component(ComponentType::VoltageSource, Point::origin());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(id);

        assert!(replace_instance_available(&state.model));
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );

        assert!(state.design.replace_instance.open);
        assert_eq!(state.design.replace_instance.source_component_id, id);
        assert!(!state.design.replace_instance.replacement.is_empty());
        assert!(
            validate_draft(
                &state.design.replace_instance,
                &state.design.property_registry,
                &state.model,
            )
            .can_commit()
        );
    }

    /// Each converter is offered for the other, never for itself at another
    /// width. The other converter has a different pin count and is still the
    /// opening choice where it keeps the wired pins.
    #[test]
    fn a_converter_is_offered_for_the_other_one() {
        use rspice_design::schematic::converter_catalog::{
            conform_converter, converter_library_binding, converter_part,
        };
        let offered = |wired: Option<&str>| {
            let mut state = DesignTestHost::default();
            let adc = converter_part("rspice.converter.adc").expect("the ADC");
            let schematic = &mut state.model.schematic;
            let id = schematic
                .add_library_cell_component(Point::new(200, 200), converter_library_binding(adc));
            let document = schematic.document_mut_for_test();
            let part = document
                .components
                .iter_mut()
                .find(|part| part.id == id)
                .expect("the ADC is placed");
            part.params = "bits=10".to_owned();
            conform_converter(part).expect("ten bits");
            if let Some(pin) = wired {
                let at = part
                    .terminal_positions_resolved(None)
                    .into_iter()
                    .find(|(name, _)| name == pin)
                    .expect("the pin")
                    .1;
                // Away from the block, so the wire meets no other pin.
                let far = at.x + 400 * (at.x - 200).signum();
                document
                    .wires
                    .push(Wire::segment(900, at, Point::new(far, at.y)));
            }
            schematic.session.editor.selection.select_only_component(id);
            let (authority, ranked) = ranked(&state);
            let opening = best_replacement(&state.model, &authority, &ranked)
                .ok()
                .map(|best| ranked[best].entry.identity.clone());
            let converters = ranked
                .into_iter()
                .map(|ranked| (ranked.entry.identity, ranked.review.target))
                .filter(|(identity, _)| identity.starts_with("rspice.converter."))
                .map(|(identity, target)| (identity, target.pin_choices().len()))
                .collect::<Vec<_>>();
            (converters, opening)
        };
        let dac = || "rspice.converter.dac".to_owned();
        assert_eq!(offered(None), (vec![(dac(), 0)], Some(dac())));
        assert_eq!(offered(Some("D9")), (vec![(dac(), 0)], Some(dac())));
        assert_eq!(
            offered(Some("IN")).0,
            [(dac(), 1)],
            "a DAC has no IN, so the reader picks its pin"
        );
    }

    #[test]
    fn ambiguous_authored_master_fails_closed() {
        let mut state = DesignTestHost::default();
        let id = state
            .model
            .schematic
            .add_component(ComponentType::VoltageSource, Point::origin());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(id);
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        assert!(state.design.replace_instance.open);

        state.design.replace_instance.replacement = "voltage".to_owned();
        state.design.replace_instance.mark_edited();

        let validation = validate_draft(
            &state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
        );
        assert!(matches!(
            validation,
            ReplacementValidation::Invalid(message) if message.contains("ambiguous")
        ));
    }

    #[test]
    fn unrelated_library_revision_does_not_invalidate_the_reviewed_master() {
        let mut state = DesignTestHost::default();
        let id = state
            .model
            .schematic
            .add_component(ComponentType::VoltageSource, Point::origin());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(id);
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        assert!(
            validate_draft(
                &state.design.replace_instance,
                &state.design.property_registry,
                &state.model,
            )
            .can_commit()
        );

        state.model.library_manager.clear();

        assert!(
            validate_draft(
                &state.design.replace_instance,
                &state.design.property_registry,
                &state.model,
            )
            .can_commit()
        );
    }

    /// Opens the form with `replacement` chosen.
    fn open_with(state: &mut DesignTestHost, replacement: &str) {
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        assert!(state.design.replace_instance.open);
        state
            .design
            .replace_instance
            .choose_part(replacement.to_owned());
    }

    fn row(state: &DesignTestHost, name: &str) -> Option<(String, Outcome)> {
        (resolved(state).rows.into_iter())
            .find(|row| row.name == name)
            .map(|row| (row.now, row.after))
    }

    /// The table names what is not kept, and the footer counts the values
    /// that go: a parameter the new part does not have, and the main value
    /// the drawing shows, whether or not it is the one a new part starts with.
    #[test]
    fn a_value_the_new_part_does_not_keep_is_named_and_counted() {
        for value in ["5", "12"] {
            let mut state = placed_source("legacy_tail=3n");
            state.model.schematic.document_mut_for_test().components[0].value = value.to_owned();
            open_with(&mut state, "primitive/currentsource");
            assert_eq!(
                row(&state, "legacy_tail"),
                Some(("3n".to_owned(), Outcome::ValueLost))
            );
            assert_eq!(
                row(&state, "DC voltage"),
                Some((value.to_owned(), Outcome::ValueLost))
            );
            assert_eq!(resolved(&state).lost_values, 2);
        }
        assert_eq!(lost_values_note(0), None);
        assert_eq!(lost_values_note(1).as_deref(), Some("1 value is not kept."));
        assert_eq!(
            lost_values_note(2).as_deref(),
            Some("2 values are not kept.")
        );
    }

    /// A converter is named with the pins it has once it takes over the old
    /// one's width, in the list and where it is chosen.
    #[test]
    fn a_part_is_named_with_the_pins_it_will_have() {
        let mut state = DesignTestHost::default();
        let catalog = instance_catalog(&state.design.property_registry, &state.model);
        let mut converter = (catalog.iter())
            .find(|entry| entry.identity == "rspice.converter.adc")
            .expect("a converter")
            .template
            .clone();
        converter.id = 1;
        converter.name = "U1".to_owned();
        converter.params = "bits=12".to_owned();
        rspice_design::schematic::converter_catalog::conform_converter(&mut converter)
            .expect("a width it takes");
        rspice_design::schematic::redrawn_pins::draw(&mut converter);
        (state.model.schematic.document_mut_for_test().components).push(converter);
        (state.model.schematic.session.editor.selection).select_only_component(1);
        open_with(&mut state, "rspice.converter.dac");
        let named = "Digital-to-Analog Converter \u{00b7} 13 pins";
        assert_eq!(resolved(&state).display, named);
        let listed = (state.design.replace_instance.candidates.iter())
            .find(|part| part.identity == "rspice.converter.dac")
            .expect("it is offered");
        assert_eq!(listed.display, named);
    }

    /// What is lost is listed first, then the new name, the pins to choose
    /// and the new part's own, and what is kept last.
    #[test]
    fn what_is_lost_is_listed_before_what_is_kept() {
        let (mut state, _) = wired_parts(&[(ComponentType::NpnBjt, &["B"])]);
        let part = &mut state.model.schematic.document_mut_for_test().components[0];
        part.value = "2N3904".to_owned();
        part.params = "area=2 m=3".to_owned();
        open_with(&mut state, "primitive/nmos");
        let rows = (resolved(&state).rows.into_iter())
            .map(|row| (row.name, row.now, row.after))
            .collect::<Vec<_>>();
        let listed = rows
            .iter()
            .map(|(name, now, after)| (name.as_str(), now.as_str(), after.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            listed,
            [
                ("Model", "2N3904", Outcome::ValueLost),
                ("Area factor", "2", Outcome::ValueLost),
                ("C", "Not wired", Outcome::PinLost),
                ("E", "Not wired", Outcome::PinLost),
                ("Name", "Q1", Outcome::Named("M1".to_owned())),
                ("B", "Wired", Outcome::Chosen("G".to_owned())),
                ("D", "None", Outcome::New),
                ("S", "None", Outcome::New),
                ("B", "None", Outcome::New),
                ("Multiplier", "3", Outcome::Kept(None)),
            ]
        );
    }

    /// Choosing the pin another wire has swaps the two, so no wire is left
    /// without one, and the wires go where the reader sent them. Another part
    /// starts from its own likeliest pins.
    #[test]
    fn choosing_a_pin_another_wire_has_swaps_the_two() {
        let (mut state, ids) = wired_parts(&[(ComponentType::Resistor, &["+", "-"])]);
        open_with(&mut state, "primitive/diode");
        let guess = resolved(&state).review.target.pin_choices().to_vec();
        assert_eq!(guess, pairs(&[("+", "A"), ("-", "K")]));
        let dialog = &mut state.design.replace_instance;
        dialog.choose_pin(&guess, "+", "K");
        assert_eq!(
            resolved(&state).review.target.pin_choices(),
            pairs(&[("+", "K"), ("-", "A")])
        );

        state
            .design
            .replace_instance
            .choose_part("primitive/nmos".to_owned());
        assert_eq!(
            resolved(&state).review.target.pin_choices(),
            pairs(&[("+", "D"), ("-", "G")])
        );

        let dialog = &mut state.design.replace_instance;
        dialog.choose_part("primitive/diode".to_owned());
        dialog.choose_pin(&guess, "+", "K");
        commit(&mut state);
        assert_eq!(wired_pins(&state, ids[0]), ["K", "A"]);
    }

    /// A ground symbol placed right on a pin holds the pin as a wire does: the
    /// reader is asked which pin meets it, and a part whose pins are too far
    /// apart to meet both is refused with what to do about it.
    #[test]
    fn a_ground_on_a_pin_counts_as_a_wire() {
        let (mut state, ids) = wired_parts(&[(ComponentType::Resistor, &[])]);
        let pins = state.model.schematic.document().components[0].terminal_positions();
        let (_, ground) = ComponentType::Ground.terminal_offsets()[0];
        for (_, at) in pins {
            (state.model.schematic).add_component(ComponentType::Ground, at - ground);
        }
        (state.model.schematic.session.editor.selection).select_only_component(ids[0]);
        open_with(&mut state, "primitive/diode");
        assert_eq!(
            row(&state, "-"),
            Some(("Wired".to_owned(), Outcome::Chosen("K".to_owned())))
        );
        assert_eq!(resolved(&state).refusal, None);

        (state.design.replace_instance).choose_part("primitive/npnbjt".to_owned());
        let refusal = resolved(&state).refusal.expect("it cannot meet both");
        assert!(
            refusal.starts_with("Pin + of R1 stands directly on a pin of "),
            "{refusal}"
        );
        // It stays on the list all the same: another of its pins might fit.
        assert!(
            (state.design.replace_instance.candidates.iter())
                .any(|part| part.identity == "primitive/npnbjt")
        );
    }

    /// A part that cannot run as it is placed says in one plain sentence what
    /// it is missing, under the table that shows the rest.
    #[test]
    fn a_part_that_needs_a_model_or_a_file_says_so() {
        for (part, missing) in [
            (
                "primitive/npnbjt5",
                "The new part has no model, and a self-heating transistor needs one of its own.",
            ),
            (
                "primitive/voltagesourcepwlfile",
                "V PWL File 'V1' has no data file selected.",
            ),
        ] {
            let (mut state, _) = wired_parts(&[(ComponentType::Resistor, &["+", "-"])]);
            open_with(&mut state, part);
            let resolved = resolved(&state);
            assert_eq!(resolved.refusal.as_deref(), Some(missing));
            assert!(!resolved.rows.is_empty());
        }
    }

    /// A source keeps its level in another of its quantity, as when its
    /// function is changed in the inspector, each of several its own; one of
    /// the other quantity does not take it.
    #[test]
    fn a_source_keeps_its_value_in_another() {
        let (mut state, _) = wired_parts(&[
            (ComponentType::VoltageSource, &["+"]),
            (ComponentType::VoltageSource, &["+"]),
        ]);
        let parts = &mut state.model.schematic.document_mut_for_test().components;
        parts[0].value = "12".to_owned();
        parts[1].value = "24".to_owned();
        open_with(&mut state, "primitive/currentsource");
        assert_eq!(resolved(&state).lost_values, 1);
        (state.design.replace_instance).choose_part("primitive/voltagesourceac".to_owned());
        assert_eq!(
            row(&state, "DC voltage"),
            Some(("12".to_owned(), Outcome::Kept(None)))
        );
        assert_eq!(resolved(&state).lost_values, 0);

        state.design.replace_instance.every_instance = true;
        assert_eq!(resolved(&state).lost_values, 0);
        let replace = |state: &mut DesignTestHost| {
            ReplaceInstance {
                dialog: &mut state.design.replace_instance,
                registry: &state.design.property_registry,
                model: &mut state.model,
                workbench: &mut state.workbench,
            }
            .commit_instance_replacement();
        };
        replace(&mut state);
        let levels = |state: &DesignTestHost| {
            (state.model.schematic.document().components.iter())
                .map(|part| {
                    let level = crate::state::parse_params_string(&part.params).remove("dc");
                    (part.kind, part.value.clone(), level)
                })
                .collect::<Vec<_>>()
        };
        let ac = ["12", "24"].map(|level| {
            let kind = ComponentType::VoltageSourceAc;
            (
                kind,
                kind.default_value().to_owned(),
                Some(level.to_owned()),
            )
        });
        assert_eq!(levels(&state), ac);

        // And back: its bias is the level again.
        open_with(&mut state, "primitive/voltagesource");
        let bias = (resolved(&state).rows.into_iter()).find(|row| row.now == "12");
        assert_eq!(bias.map(|row| row.after), Some(Outcome::Kept(None)));
    }

    /// With every instance replaced, one row stands for all of them and says
    /// where they differ, and each value that goes is counted.
    #[test]
    fn the_table_speaks_for_every_instance() {
        let (mut state, _) = wired_parts(&[
            (ComponentType::Resistor, &["+"]),
            (ComponentType::Resistor, &["+", "-"]),
            (ComponentType::Resistor, &["+"]),
        ]);
        let parts = &mut state.model.schematic.document_mut_for_test().components;
        parts[1].value = "10k".to_owned();
        parts[2].value = "22k".to_owned();
        open_with(&mut state, "primitive/diode");
        assert_eq!(
            row(&state, "Resistance"),
            Some(("1k".to_owned(), Outcome::ValueLost))
        );
        assert_eq!(resolved(&state).lost_values, 1);

        state.design.replace_instance.every_instance = true;
        assert_eq!(
            row(&state, "Resistance"),
            Some((MIXED.to_owned(), Outcome::ValueLost))
        );
        assert_eq!(resolved(&state).lost_values, 3);
        assert_eq!(
            row(&state, "+"),
            Some(("Wired".to_owned(), Outcome::Chosen("A".to_owned())))
        );
        assert_eq!(
            row(&state, "-"),
            Some((MIXED.to_owned(), Outcome::Chosen("K".to_owned())))
        );
    }

    #[test]
    fn validation_cache_does_not_hide_a_commit_failure() {
        let mut state = DesignTestHost::default();
        let id = state
            .model
            .schematic
            .add_component(ComponentType::VoltageSource, Point::origin());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(id);
        open_replace_instance_dialog(
            &mut state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
            &mut state.workbench,
        );
        let context = Context::default();
        assert!(
            validation_for_repaint(
                &context,
                &state.design.replace_instance,
                &state.design.property_registry,
                &state.model,
            )
            .can_commit()
        );

        state.design.replace_instance.preview_error =
            Some("The validated replacement could not be committed.".to_owned());
        assert!(matches!(
            validation_for_repaint(
            &context,
            &state.design.replace_instance,
            &state.design.property_registry,
            &state.model,
        ),
            ReplacementValidation::Invalid(message)
                if message == "The validated replacement could not be committed."
        ));
    }
}
