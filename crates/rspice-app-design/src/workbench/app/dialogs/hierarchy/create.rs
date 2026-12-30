//! Create hierarchy from selection.
//!
//! The form retains an exact parent authority and inferred interface. Primary
//! builds and validates parent, child, library, generated-symbol, hierarchy,
//! and netlist candidates before a single non-fallible project publication.

use std::collections::HashSet;

use egui::Context;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::schematic::view::schematic_symbol_context;
use crate::state::{
    Cell, CellViewRef, ComponentType, HierarchyExtractionPlan, NetLabel, PortDirection,
    PortDiscipline, PortSpec, View, ViewType,
};
use crate::ui::widgets::{CommandForm, DialogChoice};
use rspice_design::drc::{DrcConfig, DrcLocation, DrcViolation, run_check_with_hierarchy};
use rspice_design::hierarchy::HierarchySource;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::symbol_resolver::SymbolResolver;
use rspice_design_model::Point;
use rspice_schematic_editor::view::drawing_sheet::{DrawingSheetGeometry, WorldRect};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

use crate::workbench::app::SchematicEditAuthority;
use crate::workbench::app::actions::workspace::bump_active_schematic_epoch;
use crate::workbench::app::actions::workspace::symbol_document::SymbolUiState;
use crate::workbench::app::dialogs::design_request::DesignRequest;
use crate::workbench::app::schematic::hierarchy_reference_impact::validate_hierarchy_reference_impact;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::{
    HierarchyExtractionHistoryEntry, validate_hierarchy_target_unreferenced,
};
use crate::workbench::state::WorkbenchSession;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CreateHierarchyPortDraft {
    pub(crate) name: String,
    pub(crate) direction: crate::state::PortDirection,
    pub(crate) discipline: crate::state::PortDiscipline,
    pub(crate) source_net: String,
}

/// Isolated draft and complete source authority for Create hierarchy from
/// selection. The live parent, library, and workspace remain untouched until
/// the primary action validates and swaps a complete project candidate.
#[derive(Debug, Clone, Default)]
pub struct CreateHierarchyDialogState {
    pub open: bool,
    pub cell_name: String,
    /// The library the new cell goes into: the parent's, or another the
    /// reader may write.
    pub library: String,
    /// The libraries the reader may write, the choices for `library`.
    pub(crate) libraries: Vec<String>,
    /// Whether the extraction then opens the new cell, which "Create and
    /// descend" asks and "Create" does not.
    pub descend: bool,
    pub(crate) target_view: crate::state::ViewType,
    pub(crate) authority: Option<SchematicEditAuthority>,
    pub(crate) plan: Option<crate::state::HierarchyExtractionPlan>,
    pub(crate) ports: Vec<CreateHierarchyPortDraft>,
    pub(crate) library_revision: u64,
    pub validation_error: Option<String>,
}

impl CreateHierarchyDialogState {
    pub(crate) fn open(
        &mut self,
        authority: SchematicEditAuthority,
        plan: crate::state::HierarchyExtractionPlan,
        library_revision: u64,
        cell_name: String,
        (library, libraries): (String, Vec<String>),
    ) {
        let ports = plan
            .ports
            .iter()
            .map(|port| CreateHierarchyPortDraft {
                name: port.name.clone(),
                direction: port.direction,
                discipline: port.discipline,
                source_net: port.source_net.clone(),
            })
            .collect::<Vec<_>>();
        *self = Self {
            open: true,
            cell_name,
            library,
            libraries,
            descend: false,
            target_view: crate::state::ViewType::Schematic,
            authority: Some(authority),
            plan: Some(plan),
            ports,
            library_revision,
            validation_error: None,
        };
    }

    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }
}

const TITLE: &str = "Create hierarchical cell";
/// The primary leaves the reader on the parent with the new instance in
/// place, as Virtuoso's Make Cell does; the secondary then opens the cell.
const PRIMARY: &str = "Create";
const SECONDARY: &str = "Create and descend";
/// The sentence assistive technology reads for the whole form.
const DESCRIPTION: &str = "Move the selected instances into a new cell, with a port for every net that crosses the selection's edge.";
pub const VIEW_OPTIONS: [&str; 2] = ["Schematic", "Symbol"];
/// A port's directions, in the order its select lists them.
const DIRECTIONS: [PortDirection; 4] = [
    PortDirection::In,
    PortDirection::Out,
    PortDirection::InOut,
    PortDirection::Supply,
];

pub fn open_create_hierarchy_dialog(dialog: &mut CreateHierarchyDialogState, model: &mut Model) {
    // The command is greyed whenever this does not hold.
    if !model.create_hierarchy_available() {
        return;
    }
    let plan = match model.hierarchy_source_plan() {
        Ok(plan) => plan,
        // Planning the extraction reads every part's terminals, too much to
        // do each frame to grey the command with; a notice says why.
        Err(error) => {
            model.report_failure("Create hierarchy not opened", error);
            return;
        }
    };
    let libraries = writable_libraries(model);
    let parent_library = &model.workspace.content.active_view.library;
    let library = libraries
        .iter()
        .find(|library| *library == parent_library)
        .or_else(|| libraries.first())
        .cloned()
        .unwrap_or_else(|| parent_library.clone());
    let cell_name = default_cell_name(model, &library);
    dialog.open(
        SchematicEditAuthority::capture(model),
        plan,
        model.library_manager.revision(),
        cell_name,
        (library, libraries),
    );
}

/// The libraries a new cell can go into: every one the reader may write, by
/// name.
fn writable_libraries(model: &Model) -> Vec<String> {
    model
        .library_manager
        .libraries_sorted()
        .into_iter()
        .filter(|library| !library.read_only)
        .map(|library| library.name.clone())
        .collect()
}

/// The new cell's first name: the parent cell's with "_sub", numbered from 2
/// when that is taken in `library` or among the open documents. A fixed
/// sample name was offered whatever the design was.
fn default_cell_name(model: &Model, library: &str) -> String {
    let parent = &model.workspace.content.active_view;
    let taken = |name: &str| {
        model
            .library_manager
            .get_library(library)
            .is_some_and(|library| {
                library
                    .cells_sorted()
                    .iter()
                    .any(|cell| cell.name.eq_ignore_ascii_case(name))
            })
            || ["schematic", "symbol"].into_iter().any(|view| {
                model
                    .workspace
                    .content
                    .schematic_buffers
                    .contains_key(&CellViewRef::new(library, name, view).key())
            })
    };
    let base = format!("{}_sub", parent.cell);
    std::iter::once(base.clone())
        .chain((2..).map(|index| format!("{base}{index}")))
        .find(|name| !taken(name))
        .expect("the numbered names are unbounded")
}

/// What Create hierarchy draws over: its draft, the model it checks the
/// draft against and the session it hands the extraction to.
pub struct CreateHierarchy<'a> {
    pub dialog: &'a mut CreateHierarchyDialogState,
    pub model: &'a Model,
    pub workbench: &'a mut WorkbenchSession,
}

impl CreateHierarchy<'_> {
    /// Draw Create hierarchy. A checked extraction goes to the shell, which
    /// carries it out over the whole session.
    pub fn render_create_hierarchy_dialog(&mut self, ctx: &Context) {
        if !self.dialog.open {
            return;
        }
        let validation = validate_draft(self.dialog, self.model);
        let draft = &mut *self.dialog;
        let instances = draft
            .plan
            .as_ref()
            .map_or_else(String::new, |plan| instances_line(plan, self.model));
        let directions = DIRECTIONS.map(|direction| direction_label(direction).to_owned());
        let mut view = usize::from(draft.target_view == ViewType::Symbol);
        let mut edited = false;
        let choice = CommandForm::new(TITLE, PRIMARY)
            .wide()
            .describe(DESCRIPTION)
            .secondary(SECONDARY)
            .primary_enabled(validation.is_ok())
            .secondary_enabled(validation.is_ok())
            .status(validation.as_ref().map(|_| None).map_err(String::as_str))
            .show(ctx, |rows| {
                let name = egui::Id::new("create-hierarchy-cell-name");
                edited |= rows
                    .text("Cell name", name, &mut draft.cell_name, "")
                    .changed();
                let library = rows.select_with_response(
                    "Library",
                    "create-hierarchy-library",
                    &draft.library,
                    &draft.libraries,
                );
                if let Some(picked) = library.picked.and_then(|index| draft.libraries.get(index)) {
                    draft.library = picked.clone();
                    edited = true;
                }
                // Both views are made; this picks the one Create and descend
                // opens. It spans the column Cell name spans.
                edited |= rows.segmented_columns(
                    "Descend into",
                    "create-hierarchy-view",
                    &VIEW_OPTIONS,
                    &mut view,
                );
                rows.value_mono("Instances", &instances);
                if draft.ports.is_empty() {
                    rows.value("Ports", "None: no net crosses the selection's edge");
                } else {
                    // Each port by the parent net it carries: its name, which
                    // starts as the net's or a pin's, and its direction.
                    rows.section("Ports");
                    for (index, port) in draft.ports.iter_mut().enumerate() {
                        let label = if port.discipline == PortDiscipline::default() {
                            port.source_net.clone()
                        } else {
                            format!("{} ({})", port.source_net, port.discipline.keyword())
                        };
                        let (field, picked) = rows.text_with_select(
                            &label,
                            egui::Id::new(("create-hierarchy-port", index)),
                            &mut port.name,
                            "direction",
                            direction_label(port.direction),
                            &directions,
                        );
                        edited |= field.changed();
                        if let Some(direction) = picked.and_then(|index| DIRECTIONS.get(index)) {
                            port.direction = *direction;
                            edited = true;
                        }
                    }
                }
                Some(name)
            });
        if edited {
            draft.target_view = if view == 1 {
                ViewType::Symbol
            } else {
                ViewType::Schematic
            };
            draft.validation_error = None;
        }
        match choice {
            // The shell extracts it straight after this step draws; the
            // footer states a refusal.
            DialogChoice::Primary | DialogChoice::Secondary => {
                self.dialog.descend = choice == DialogChoice::Secondary;
                self.workbench.outbox.push(DesignRequest::CreateHierarchy);
            }
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                self.dialog.close();
            }
            DialogChoice::None => {}
        }
    }
}

/// The instances the cell takes, as the Instances row states them: each by
/// its name, then those drawn without one, as grounds are, counted.
fn instances_line(plan: &HierarchyExtractionPlan, model: &Model) -> String {
    let components = &model.schematic.document().components;
    let mut named = Vec::new();
    let (mut grounds, mut unnamed) = (0usize, 0usize);
    for (id, name) in plan
        .source_component_ids
        .iter()
        .zip(&plan.source_instance_names)
    {
        if !name.trim().is_empty() {
            named.push(name.trim().to_owned());
        } else if components
            .iter()
            .any(|component| component.id == *id && component.kind == ComponentType::Ground)
        {
            grounds += 1;
        } else {
            unnamed += 1;
        }
    }
    let counted = |count: usize, one: &str, many: &str| match count {
        0 => None,
        1 => Some(format!("1 {one}")),
        count => Some(format!("{count} {many}")),
    };
    let tail = [
        counted(grounds, "ground", "grounds"),
        counted(unnamed, "unnamed part", "unnamed parts"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let mut line = named.join(", ");
    for words in tail {
        if !line.is_empty() {
            line.push_str(" and ");
        }
        line.push_str(&words);
    }
    line
}

const fn direction_label(direction: PortDirection) -> &'static str {
    match direction {
        PortDirection::In => "input",
        PortDirection::Out => "output",
        PortDirection::InOut => "inout",
        PortDirection::Supply => "supply",
    }
}

fn validate_draft(
    dialog: &CreateHierarchyDialogState,
    model: &Model,
) -> Result<HierarchyExtractionPlan, String> {
    if let Some(error) = dialog.validation_error.as_deref() {
        return Err(error.to_owned());
    }
    let authority = dialog.authority.as_ref().ok_or_else(|| {
        "The retained source authority is unavailable. Close and reopen Create hierarchy."
            .to_owned()
    })?;
    authority.validate(model, "Create hierarchy")?;
    if dialog.library_revision != model.library_manager.revision() {
        return Err(
            "The library or symbol contract changed. Close and reopen Create hierarchy.".to_owned(),
        );
    }
    let mut plan = dialog.plan.clone().ok_or_else(|| {
        "The retained hierarchy plan is unavailable. Close and reopen Create hierarchy.".to_owned()
    })?;
    if plan.ports.len() != dialog.ports.len() {
        return Err("The inferred interface draft is inconsistent.".to_owned());
    }
    let mut names = HashSet::new();
    for (port, draft) in plan.ports.iter_mut().zip(&dialog.ports) {
        if port.source_net != draft.source_net {
            return Err("A boundary net identity changed inside the isolated draft.".to_owned());
        }
        NetLabel::validate_name(
            draft.name.trim(),
            model.schematic.document().document_policy.net_naming,
        )
        .map_err(|error| format!("Port '{}': {error}", draft.name.trim()))?;
        if !names.insert(draft.name.trim().to_ascii_lowercase()) {
            return Err(format!("Port '{}' is duplicated.", draft.name.trim()));
        }
        port.name = draft.name.trim().to_owned();
        port.direction = draft.direction;
        port.discipline = draft.discipline;
    }
    validate_hierarchy_reference_impact(model, &plan)?;

    let cell_name = dialog.cell_name.trim();
    let target = CellViewRef::new(
        &dialog.library,
        cell_name,
        dialog.target_view.display_name(),
    );
    target
        .validate_name_segments()
        .map_err(|error| format!("Cell and view: {error}"))?;
    if !matches!(dialog.target_view, ViewType::Schematic | ViewType::Symbol) {
        return Err("Create hierarchy supports the schematic or symbol child view.".to_owned());
    }
    let library = model
        .library_manager
        .get_library(&target.library)
        .ok_or_else(|| format!("Library '{}' no longer exists.", target.library))?;
    if library.read_only {
        return Err(format!("Library '{}' is read-only.", target.library));
    }
    if library
        .cells_sorted()
        .iter()
        .any(|cell| cell.name.eq_ignore_ascii_case(cell_name))
    {
        return Err(format!(
            "Cell '{cell_name}' already exists in library '{}'.",
            target.library
        ));
    }
    for view in ["schematic", "symbol"] {
        let reference = CellViewRef::new(&target.library, cell_name, view);
        if model
            .workspace
            .content
            .schematic_buffers
            .contains_key(&reference.key())
        {
            return Err(format!(
                "Workspace buffer '{}' already exists.",
                reference.display_path()
            ));
        }
    }
    validate_hierarchy_target_unreferenced(model, &target)?;
    Ok(plan)
}

pub fn commit_create_hierarchy(
    dialog: &mut CreateHierarchyDialogState,
    symbol: &mut SymbolUiState,
    model: &mut Model,
    wb: &WorkbenchSession,
) -> Result<String, String> {
    let plan = validate_draft(dialog, model)?;
    let authority = dialog
        .authority
        .as_ref()
        .cloned()
        .ok_or_else(|| "The retained source authority is unavailable.".to_owned())?;
    authority.validate(&*model, "Create hierarchy")?;
    let current_plan = model.hierarchy_source_plan()?;
    if current_plan
        != dialog
            .plan
            .clone()
            .ok_or_else(|| "The retained hierarchy plan is unavailable.".to_owned())?
    {
        return Err("The resolved connectivity or symbol geometry changed. Close and reopen Create hierarchy.".to_owned());
    }

    let parent_ref = model.workspace.content.active_view.clone();
    let library_name = dialog.library.clone();
    let cell_name = dialog.cell_name.trim().to_owned();
    let target_view_type = dialog.target_view;
    let descend = dialog.descend;
    let target_schematic_ref = CellViewRef::new(&library_name, &cell_name, "schematic");
    // What the step leaves in front: the view descended into, or the parent.
    let target_open_ref = if descend {
        CellViewRef::new(&library_name, &cell_name, target_view_type.display_name())
    } else {
        parent_ref.clone()
    };
    // The instance always binds the schematic, which it is netlisted and
    // descended through; the View choice decides only which view opens.
    let symbols = schematic_symbol_context(model);
    let candidate = model
        .materialize_hierarchy_extraction(
            &plan,
            &library_name,
            &cell_name,
            ViewType::Schematic.display_name(),
            |part| symbols.resolved_symbol(part),
            |child| child_sheet_step(model, child),
        )
        .map_err(|error| sentence(&error.to_string()))?;

    let ports = plan
        .ports
        .iter()
        .map(|port| PortSpec {
            name: port.name.clone(),
            direction: port.direction,
        })
        .collect::<Vec<_>>();
    let mut target_cell = Cell::new(&cell_name);
    target_cell.description = format!("Made from a selection in {}", parent_ref.display_path());
    let mut schematic_view = View::new("schematic", ViewType::Schematic);
    schematic_view.modified = true;
    target_cell.add_view(schematic_view);
    let mut symbol_view = View::new(
        rspice_design::symbol::generated::GENERATED_SYMBOL_VIEW,
        ViewType::Symbol,
    );
    // The cell's symbol stands each pin on the edge facing its net, as the
    // placed instance draws it: the instance is a plain instance of it.
    rspice_design::symbol::generated::store_generated_interface_symbol(
        &mut symbol_view,
        &ports,
        &plan.interface_pins(),
        |_| None,
    )
    .map_err(|error| format!("Generated symbol could not be encoded: {error}"))?;
    symbol_view.modified = true;
    target_cell.add_view(symbol_view);

    let open_views_before = model.workspace.content.open_views.clone();
    let before_parent = model.schematic.clone();
    let baseline_resolution = model.workspace.resolve_hierarchy_with_active(
        &model.library_manager,
        &parent_ref,
        &model.schematic,
    );
    let baseline_failures = unresolved_hierarchy(&baseline_resolution);
    // Both sides are read as a run reads them, each sheet in a place of its
    // own.
    let baseline = model.laid_apart(&model.schematic)?;
    let parent = model.laid_apart(&candidate.parent).map_err(|_| {
        "Create would take away a pin or wire that connects this sheet to another. Put an \
         off-sheet connector with the same name on both sheets for that net first."
            .to_owned()
    })?;
    let baseline_generation = Model::hierarchy_netlist(
        &baseline,
        &model.workspace.content.schematic_buffers,
        &model.library_manager,
        &model.source_data(),
    );

    let mut next_libraries = model.library_manager.clone();
    next_libraries
        .edit_library(&library_name)
        .ok_or_else(|| format!("Library '{library_name}' no longer exists."))?
        .add_cell(target_cell.clone());
    let mut next_workspace = model.workspace.clone();
    next_workspace.insert_schematic_editor(parent_ref.key(), candidate.parent.clone());
    next_workspace.insert_schematic_editor(target_schematic_ref.key(), candidate.child.clone());
    let candidate_resolution = next_workspace.resolve_hierarchy(&next_libraries);
    let new_failures = unresolved_hierarchy(&candidate_resolution)
        .difference(&baseline_failures)
        .cloned()
        .collect::<Vec<_>>();
    if let Some(failure) = new_failures.first() {
        return Err(format!("Create would break the binding of {failure}."));
    }
    let parent_generation = Model::hierarchy_netlist(
        &parent,
        &next_workspace.content.schematic_buffers,
        &next_libraries,
        &model.source_data(),
    );
    let child_generation = Model::hierarchy_netlist(
        &candidate.child,
        &next_workspace.content.schematic_buffers,
        &next_libraries,
        &model.source_data(),
    );
    reject_new_diagnostics(
        "netlist error",
        &cell_name,
        &baseline_generation.errors,
        &parent_generation.errors,
    )?;
    reject_child_netlist_errors(&child_generation.errors)?;
    reject_new_diagnostics(
        "netlist warning",
        &cell_name,
        &baseline_generation.warnings,
        &parent_generation.warnings,
    )?;
    validate_candidate_drc(
        &baseline,
        &parent,
        &model.workspace.content.schematic_buffers,
        &next_workspace.content.schematic_buffers,
        &model.library_manager,
        &next_libraries,
        // Both sides under the configuration the parent is checked under
        // everywhere else. A ground the extraction moves into the child is
        // still reached through the instance that places it.
        model.design_check_config(&model.workspace.content.active_view),
        &cell_name,
    )?;
    candidate
        .validate_connectivity(
            &plan,
            &model.drawing_nets(parent_generation),
            &child_generation.point_to_net,
        )
        .map_err(|error| sentence(&error.to_string()))?;

    next_workspace.content.move_occurrences_into_block(
        &parent_ref,
        &plan.source_instance_names,
        &candidate.instance_name,
        &target_schematic_ref,
    );
    if descend {
        next_workspace.descend_into(
            candidate.instance_name.clone(),
            target_open_ref.clone(),
            target_view_type,
        );
    }
    let open_views_after = next_workspace.content.open_views.clone();

    model.library_manager = next_libraries;
    model.workspace = next_workspace;
    model.schematic = if descend {
        candidate.child.clone()
    } else {
        candidate.parent.clone()
    };
    bump_active_schematic_epoch(symbol, model, wb);
    if descend {
        model.library_manager.select_view(
            &library_name,
            &cell_name,
            target_view_type.display_name(),
        );
    }
    let instance_name = candidate.instance_name.clone();
    model.record_hierarchy_extraction(HierarchyExtractionHistoryEntry {
        parent_ref,
        target_schematic_ref,
        target_open_ref,
        before_parent,
        after_parent: candidate.parent,
        child: candidate.child,
        target_cell,
        open_views_before,
        open_views_after,
    });
    dialog.close();
    let summary = if descend {
        format!(
            "Created hierarchical cell {library_name}/{cell_name} and descended into its {}.",
            target_view_type.display_name()
        )
    } else {
        format!("Created hierarchical cell {library_name}/{cell_name}, placed as {instance_name}.")
    };
    model.record(LogSeverity::Info, LogSource::Studio, summary.clone());
    Ok(summary)
}

/// The whole-grid step that sets the new cell's drawing on its sheet, the
/// project's default until the cell is given sheets of its own: inside the
/// drawing area, clear of the frame, the zones and the title block, as a
/// drawing brought in from another program is set.
fn child_sheet_step(model: &Model, child: &SchematicDocument) -> Point {
    let resolver = SymbolResolver::new(
        model.library_manager.catalog(),
        &model.workspace.content.schematic_buffers,
    );
    let Some(bounds) = SchematicSymbolContext::new(child, None, &resolver, 0).content_bounds(child)
    else {
        return Point::origin();
    };
    let sheet = DrawingSheetGeometry::from_format(
        &model
            .workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .default_format,
    );
    sheet.placement_step(WorldRect::from_bounds(bounds), child.grid_size)
}

fn unresolved_hierarchy(
    resolution: &crate::state::workspace::HierarchyResolution,
) -> HashSet<String> {
    resolution
        .bindings
        .iter()
        .filter(|binding| !binding.status.is_resolved())
        .map(|binding| {
            format!(
                "{} ({})",
                binding.reference.display_path(),
                binding.status.label()
            )
        })
        .collect()
}

/// What was found wrong, as a form's footer states it: the sentence begun
/// with a capital and ended with a stop.
pub(crate) fn sentence(text: &str) -> String {
    let text = text.trim().trim_end_matches('.');
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), letters.as_str())
    })
}

/// Refuse the extraction where the parent's netlist would carry a `kind`
/// (an error or a warning) its netlist does not carry now, naming the first.
fn reject_new_diagnostics(
    kind: &str,
    cell: &str,
    baseline: &[impl std::ops::Deref<Target = str>],
    candidate: &[impl std::ops::Deref<Target = str>],
) -> Result<(), String> {
    let mut baseline_counts = std::collections::HashMap::<String, usize>::new();
    for error in baseline {
        *baseline_counts
            .entry(canonical_hierarchy_diagnostic(error))
            .or_default() += 1;
    }
    let mut new = Vec::new();
    for error in candidate {
        let retained = baseline_counts
            .entry(canonical_hierarchy_diagnostic(error))
            .or_default();
        if *retained == 0 {
            new.push(error);
        } else {
            *retained -= 1;
        }
    }
    let Some(first) = new.first() else {
        return Ok(());
    };
    let place = if first.trim().starts_with("in cell ") {
        format!(" inside {cell}")
    } else {
        String::new()
    };
    let what = canonical_hierarchy_diagnostic(first);
    let what = what.trim_end_matches('.');
    Err(match new.len() {
        1 => format!("Create would add a {kind}{place}: {what}."),
        count => format!("Create would add {count} {kind}s, the first{place}: {what}."),
    })
}

fn canonical_hierarchy_diagnostic(diagnostic: &str) -> String {
    let mut body = diagnostic.trim();
    while let Some(prefixed) = body.strip_prefix("in cell ") {
        let Some((_, nested)) = prefixed.split_once(": ") else {
            break;
        };
        body = nested.trim();
    }
    body.to_owned()
}

#[allow(clippy::too_many_arguments)]
fn validate_candidate_drc(
    baseline: &impl AsRef<SchematicDocument>,
    parent: &impl AsRef<SchematicDocument>,
    baseline_buffers: &std::collections::HashMap<
        String,
        rspice_design::schematic::owned::Schematic,
    >,
    candidate_buffers: &std::collections::HashMap<
        String,
        rspice_design::schematic::owned::Schematic,
    >,
    baseline_libraries: &crate::state::LibraryManager,
    candidate_libraries: &crate::state::LibraryManager,
    config: DrcConfig,
    cell: &str,
) -> Result<(), String> {
    let baseline_hierarchy =
        HierarchySource::from_workspace(baseline_libraries.catalog(), baseline_buffers);
    let candidate_hierarchy =
        HierarchySource::from_workspace(candidate_libraries.catalog(), candidate_buffers);
    let baseline_result = run_check_with_hierarchy(baseline, &baseline_hierarchy, config.clone());
    // The parent's check walks into the extracted cell through the instance it
    // now places, so the child's findings are already in this one report.
    // Checking the child a second time and chaining the two would count every
    // finding below the instance twice and reject an extraction that added
    // nothing. If the instance failed to bind at all, the parent's own report
    // says so as a finding the baseline does not have, which is the comparison
    // this guard makes.
    let candidate_result = run_check_with_hierarchy(parent, &candidate_hierarchy, config);
    let new = new_findings(baseline_result.violations(), candidate_result.violations());
    let Some(first) = new.first() else {
        return Ok(());
    };
    let place = if matches!(first.location, DrcLocation::InsideInstance { .. }) {
        format!("inside {cell}")
    } else {
        "on this sheet".to_owned()
    };
    let what = first.message.trim().trim_end_matches('.');
    Err(match new.len() {
        1 => format!("Create would add a check finding {place}: {what}."),
        count => format!("Create would add {count} check findings, the first {place}: {what}."),
    })
}

/// The findings of `candidate` with no counterpart in `baseline`. A finding's
/// counterpart is one of the same kind and severity: the extraction renames
/// automatic nets and moves geometry into the cell, so the same finding can
/// read differently on either side. Findings that read the same are paired
/// first, so what is left is the finding the extraction added.
fn new_findings<'a>(
    baseline: &[DrcViolation],
    candidate: &'a [DrcViolation],
) -> Vec<&'a DrcViolation> {
    let kind = |finding: &DrcViolation| (finding.severity, finding.violation_type);
    let mut unpaired = baseline.iter().collect::<Vec<_>>();
    let mut pair = |finding: &DrcViolation, same_words: bool| {
        let index = unpaired.iter().position(|earlier| {
            kind(earlier) == kind(finding) && (!same_words || earlier.message == finding.message)
        });
        index.map(|index| unpaired.swap_remove(index)).is_some()
    };
    let mut new = candidate
        .iter()
        .filter(|finding| !pair(finding, true))
        .collect::<Vec<_>>();
    new.retain(|finding| !pair(finding, false));
    new
}

fn reject_child_netlist_errors(
    errors: &[rspice_simulation::netlist_gen::GenerationError],
) -> Result<(), String> {
    match errors {
        [] => Ok(()),
        [first, ..] => Err(format!(
            "Create would make a cell that cannot be netlisted: {}.",
            first.trim().trim_end_matches('.')
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        ComponentType, Point, Rotation, SavedOutput, SavedOutputCompatibility, SymbolPinSide,
    };
    use crate::workbench::design::test_host::DesignTestHost;

    fn two_selected_resistors() -> DesignTestHost {
        let mut state = DesignTestHost::default();
        for x in [0, 40] {
            let id = state
                .model
                .schematic
                .add_component(ComponentType::Resistor, Point::new(x, 0));
            state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_component(id);
        }
        state
    }

    /// The new cell is named after its parent, not "sensor_frontend", and
    /// the next free number follows when that name is taken.
    #[test]
    fn the_new_cell_is_named_after_its_parent() {
        let mut state = two_selected_resistors();
        let parent = state.model.workspace.content.active_view.clone();
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        assert_eq!(
            state.design.create_hierarchy.cell_name,
            format!("{}_sub", parent.cell)
        );

        state.design.create_hierarchy.close();
        state
            .model
            .library_manager
            .get_library_mut(&parent.library)
            .expect("the parent's library")
            .add_cell(Cell::new(format!("{}_sub", parent.cell)));
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        assert_eq!(
            state.design.create_hierarchy.cell_name,
            format!("{}_sub2", parent.cell)
        );
    }

    /// Two resistors joined by a wire, with a third beside them: what a
    /// selection box drawn round the first two would take, wire and all.
    fn two_resistors_boxed_with_their_wire() -> (DesignTestHost, u64) {
        let mut state = DesignTestHost::default();
        let schematic = &mut state.model.schematic;
        let r1 = schematic.add_component(ComponentType::Resistor, Point::origin());
        let r2 = schematic.add_component(ComponentType::Resistor, Point::new(80, 0));
        schematic.add_component(ComponentType::Resistor, Point::new(160, 0));
        let inner = schematic
            .add_wire(vec![Point::new(20, 0), Point::new(60, 0)])
            .expect("inner wire");
        schematic
            .add_wire(vec![Point::new(100, 0), Point::new(140, 0)])
            .expect("outer wire");
        let selection = &mut schematic.session.editor.selection;
        selection.select_component(r1);
        selection.select_component(r2);
        selection.select_wire(inner);
        (state, inner)
    }

    /// A box drawn round a block takes its wires too, and Create hierarchy
    /// was greyed for it. The whole wires, junctions and labels the box takes
    /// are left to the plan; a piece of a wire or a bus is still refused, and
    /// a sheet move still carries instances only.
    #[test]
    fn create_hierarchy_takes_the_wires_a_box_takes_with_the_instances() {
        let (mut state, inner) = two_resistors_boxed_with_their_wire();
        assert!(state.model.create_hierarchy_available());
        assert!(!state.model.sheet_move_available());
        let label = state
            .model
            .schematic
            .add_net_label(Point::new(40, 0), "mid".to_owned());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_net_label(label);
        assert!(state.model.create_hierarchy_available());

        let mut with_piece = state.model.schematic.session.editor.selection.clone();
        with_piece.select_wire_segment(inner, 0);
        let mut with_bus = state.model.schematic.session.editor.selection.clone();
        let bus = state
            .model
            .schematic
            .add_bus(vec![Point::new(0, 80), Point::new(80, 80)], None)
            .expect("bus");
        with_bus.select_bus(bus);
        for refused in [with_piece, with_bus] {
            state.model.schematic.session.editor.selection = refused;
            assert!(!state.model.create_hierarchy_available());
        }

        let (mut state, _) = two_resistors_boxed_with_their_wire();
        let parent = state.model.workspace.content.active_view.clone();
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        assert!(state.design.create_hierarchy.open);
        state.design.create_hierarchy.descend = true;
        commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .expect("the boxed block becomes a cell");
        let resistors = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .filter(|component| component.kind == ComponentType::Resistor)
            .count();
        assert_eq!(resistors, 2, "both boxed resistors are in the new cell");
        let parent_parts = &state
            .model
            .workspace
            .content
            .schematic_buffers
            .get(&parent.key())
            .expect("parent buffer")
            .document()
            .components;
        let count = |kind| {
            parent_parts
                .iter()
                .filter(|component| component.kind == kind)
                .count()
        };
        assert_eq!(
            (
                parent_parts.len(),
                count(ComponentType::Resistor),
                count(ComponentType::CellInstance)
            ),
            (2, 1, 1),
            "the parent keeps the third resistor beside the new instance"
        );
    }

    /// A box round a block that also took a note or a drawn shape greyed
    /// Create hierarchy, with a reason that named neither. The note and the
    /// shape are the sheet's documentation: the block is made and they stay
    /// on the sheet beside the new instance. A probe, which would be left on
    /// a net the block takes away, is still refused.
    #[test]
    fn create_hierarchy_leaves_a_boxed_note_and_shape_on_the_sheet() {
        use rspice_design::schematic::design_note::{DesignNote, DesignNoteKind};
        use rspice_design::schematic::documentation_shape::{
            DocumentationShape, DocumentationShapeGeometry,
        };
        use rspice_design::schematic::probe::SchematicProbe;

        let (mut state, _) = two_resistors_boxed_with_their_wire();
        let document = state.model.schematic.document_mut_for_test();
        document.design_notes.push(
            DesignNote::new(
                90,
                Point::new(40, -40),
                DesignNoteKind::PlainText,
                "Divider",
            )
            .expect("note"),
        );
        document.documentation_shapes.push(
            DocumentationShape::new(
                91,
                DocumentationShapeGeometry::Rectangle {
                    first: Point::new(-40, -60),
                    opposite: Point::new(120, 30),
                },
            )
            .expect("shape"),
        );
        document.probes.push(
            SchematicProbe::new(92, Point::new(40, 0), "V(mid)", Some("V(mid)".to_owned()))
                .expect("probe"),
        );
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.select_design_note(90);
        selection.select_documentation_shape(91);
        let boxed = selection.clone();
        assert!(state.model.create_hierarchy_available());
        let mut with_probe = boxed.clone();
        with_probe.select_probe(92);
        state.model.schematic.session.editor.selection = with_probe;
        assert!(!state.model.create_hierarchy_available());
        state.model.schematic.session.editor.selection = boxed;

        let parent = state.model.workspace.content.active_view.clone();
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        assert!(state.design.create_hierarchy.open);
        commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .expect("the boxed block becomes a cell");
        let buffer = state
            .model
            .workspace
            .content
            .schematic_buffers
            .get(&parent.key())
            .expect("parent buffer");
        let document = buffer.document();
        assert_eq!(
            document
                .components
                .iter()
                .filter(|component| component.kind == ComponentType::CellInstance)
                .count(),
            1,
            "the block is made"
        );
        assert!(
            document.design_notes.iter().any(|note| note.id == 90),
            "the note stays on the sheet"
        );
        assert!(
            document
                .documentation_shapes
                .iter()
                .any(|shape| shape.id == 91),
            "the shape stays on the sheet"
        );
    }

    /// Create leaves the reader on the parent with the new instance in place,
    /// the cell in the library chosen, its ports named and directed as typed.
    #[test]
    fn create_stays_on_the_parent_with_the_ports_as_typed_in_the_chosen_library() {
        let (mut state, _) = two_resistors_boxed_with_their_wire();
        let parent = state.model.workspace.content.active_view.clone();
        state
            .model
            .library_manager
            .add_library(crate::state::Library::new("blocks"));
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        let dialog = &mut state.design.create_hierarchy;
        assert_eq!(dialog.library, parent.library, "the parent's library first");
        assert!(dialog.libraries.contains(&"blocks".to_owned()));
        assert!(!dialog.descend, "Create is the primary");
        dialog.library = "blocks".to_owned();
        let port = dialog.ports.first_mut().expect("a net crosses the box");
        port.name = "OUT".to_owned();
        port.direction = PortDirection::Out;
        let cell = dialog.cell_name.clone();

        let summary = commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .expect("the block becomes a cell");

        assert!(summary.contains(&format!("blocks/{cell}")), "{summary}");
        assert_eq!(state.model.workspace.content.active_view, parent);
        let binding = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find_map(|component| component.library_cell.clone())
            .expect("the new instance is on the parent in front");
        assert_eq!(
            (binding.library.as_str(), binding.cell.as_str()),
            ("blocks", cell.as_str())
        );
        let ports = state
            .model
            .workspace
            .content
            .schematic_buffers
            .get(&CellViewRef::new("blocks", &cell, "schematic").key())
            .expect("the child schematic")
            .document()
            .interface_ports();
        assert!(
            ports
                .iter()
                .any(|port| port.name == "OUT" && port.direction == PortDirection::Out),
            "{ports:?}"
        );
    }

    /// Choosing the Symbol view bound the new instance to the cell's symbol,
    /// and an instance bound to a symbol can never be descended into. The
    /// instance binds the schematic; the choice decides which view opens.
    #[test]
    fn create_hierarchy_binds_the_schematic_whichever_view_opens() {
        let (mut state, _) = two_resistors_boxed_with_their_wire();
        let parent = state.model.workspace.content.active_view.clone();
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        state.design.create_hierarchy.target_view = ViewType::Symbol;
        state.design.create_hierarchy.descend = true;
        let child = state.design.create_hierarchy.cell_name.clone();
        commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .expect("the block becomes a cell");

        assert_eq!(
            state.model.workspace.content.active_view,
            CellViewRef::new(&parent.library, &child, "symbol"),
            "the symbol opens, as chosen"
        );
        let binding = state
            .model
            .workspace
            .content
            .schematic_buffers
            .get(&parent.key())
            .expect("parent buffer")
            .document()
            .components
            .iter()
            .find_map(|component| component.library_cell.clone())
            .expect("the new instance");
        assert_eq!(
            (binding.cell.as_str(), binding.view.as_str()),
            (child.as_str(), "schematic")
        );
    }

    #[test]
    fn moved_warning_keeps_its_identity_under_a_cell_prefix() {
        let baseline = vec!["Net label 'sense' is not connected".to_owned()];
        let candidate =
            vec!["in cell work/sensor_frontend: Net label 'sense' is not connected".to_owned()];
        assert!(
            reject_new_diagnostics("netlist warning", "sensor_frontend", &baseline, &candidate)
                .is_ok()
        );
        assert_eq!(
            canonical_hierarchy_diagnostic(
                "in cell work/outer: in cell work/inner: retained warning"
            ),
            "retained warning"
        );
    }

    #[test]
    fn referenced_moved_instance_blocks_without_mutating_the_project() {
        let mut state = DesignTestHost::default();
        let selected = state
            .model
            .schematic
            .add_component(ComponentType::Resistor, Point::origin());
        let selected_name = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == selected)
            .expect("selected")
            .name
            .clone();
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(selected);
        let plan_id = state
            .model
            .sim_setup
            .analysis_plan
            .as_ref()
            .expect("active plan")
            .id();
        state
            .model
            .workspace
            .content
            .ensure_active_plan_data(plan_id)
            .saved_outputs
            .push(
                SavedOutput::new(
                    "branch_current",
                    format!("I({selected_name})"),
                    SavedOutputCompatibility::AllCompatibleAnalyses,
                )
                .expect("saved output"),
            );
        let before = crate::state::SchematicSnapshot::capture(state.model.schematic.document());

        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        assert!(state.design.create_hierarchy.open);
        let child = state.design.create_hierarchy.cell_name.clone();
        let error = commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .expect_err("reference must block");
        assert!(error.contains("saved output 'branch_current'"), "{error}");
        assert!(before.is_equal_document(state.model.schematic.document()));
        assert!(
            state
                .model
                .library_manager
                .get_library(&state.model.workspace.content.active_view.library)
                .and_then(|library| library.get_cell(&child))
                .is_none()
        );
    }

    /// V1 wired up and across to R1, R1 across and down to an upright C1,
    /// and the grounds under them, each wire one segment as the wire tool
    /// draws it. With `shared`, one ground on a rail serves V1 and C1.
    fn source_resistor_capacitor(shared: bool) -> (DesignTestHost, [u64; 3], Vec<u64>) {
        let mut state = DesignTestHost::default();
        let schematic = &mut state.model.schematic;
        let mut part = |kind, x, y, rotation| {
            schematic.session.editor.preview_rotation = rotation;
            schematic.add_component(kind, Point::new(x, y))
        };
        part(ComponentType::VoltageSource, 100, 200, Rotation::R0);
        let resistor = part(ComponentType::Resistor, 200, 100, Rotation::R0);
        let capacitor = part(ComponentType::Capacitor, 280, 200, Rotation::R90);
        let capacitor_ground = if shared {
            part(ComponentType::Ground, 190, 250, Rotation::R0)
        } else {
            part(ComponentType::Ground, 100, 250, Rotation::R0);
            part(ComponentType::Ground, 280, 250, Rotation::R0)
        };
        schematic.session.editor.preview_rotation = Rotation::R0;
        // A flip left over from placing parts, which the new block must not
        // take: it would put each faced pin on the side away from its net.
        schematic.session.editor.preview_mirror_h = true;
        let mut wires = vec![
            [(100, 180), (100, 100)],
            [(100, 100), (180, 100)],
            [(220, 100), (280, 100)],
            [(280, 100), (280, 180)],
            [(100, 220), (100, 240)],
            [(280, 220), (280, 240)],
        ];
        if shared {
            wires.push([(100, 240), (280, 240)]);
        }
        let wires = wires
            .into_iter()
            .map(|ends| {
                let points = ends.map(|(x, y)| Point::new(x, y)).to_vec();
                schematic.add_wire(points).expect("wire")
            })
            .collect();
        (state, [resistor, capacitor, capacitor_ground], wires)
    }

    /// Each card of `deck`, a two-terminal part or a MOSFET, with its
    /// subcircuits written out, by its own name, with its nodes numbered in
    /// the order they are first met and ground kept as ground: two decks that
    /// connect the same parts the same way read the same.
    fn connections(deck: &str) -> Vec<(String, Vec<String>)> {
        let mut subcircuits = std::collections::HashMap::<&str, (Vec<&str>, Vec<&str>)>::new();
        let mut top = Vec::new();
        let mut open = None;
        for line in deck.lines().map(str::trim) {
            let words = line.split_whitespace().collect::<Vec<_>>();
            match words.first().copied() {
                Some(".subckt") => {
                    open = Some(words[1]);
                    subcircuits.insert(words[1], (words[2..].to_vec(), Vec::new()));
                }
                Some(".ends") => open = None,
                Some(word) if !word.starts_with(['*', '.']) => match open {
                    Some(name) => subcircuits.get_mut(name).expect("open").1.push(line),
                    None => top.push(line),
                },
                _ => {}
            }
        }
        let mut cards = Vec::new();
        let mut pending = top
            .into_iter()
            .map(|line| (line, String::new(), std::collections::HashMap::new()))
            .collect::<Vec<_>>();
        while let Some((line, scope, ports)) = pending.pop() {
            let words = line.split_whitespace().collect::<Vec<_>>();
            let node = |name: &str| match ports.get(name) {
                Some(outer) => String::clone(outer),
                None if name == "0" => name.to_owned(),
                None => format!("{scope}{name}"),
            };
            if words[0].starts_with('X') {
                let (formals, body) = &subcircuits[words[words.len() - 1]];
                let actuals = &words[1..words.len() - 1];
                let ports = formals
                    .iter()
                    .zip(actuals)
                    .map(|(formal, actual)| ((*formal).to_owned(), node(actual)))
                    .collect::<std::collections::HashMap<_, _>>();
                let inner = format!("{scope}{}/", words[0]);
                pending.extend(
                    body.iter()
                        .map(|line| (*line, inner.clone(), ports.clone())),
                );
            } else {
                let terminals = if words[0].starts_with('M') { 4 } else { 2 };
                let nodes = words[1..=terminals].iter().map(|name| node(name));
                cards.push((words[0].to_owned(), nodes.collect::<Vec<_>>()));
            }
        }
        cards.sort();
        let mut numbered = std::collections::HashMap::new();
        for (_, nodes) in &mut cards {
            for node in nodes {
                if node != "0" {
                    let next = numbered.len();
                    *node = format!("n{}", numbered.entry(node.clone()).or_insert(next));
                }
            }
        }
        cards
    }

    /// Two sheets drawn over the same places. The first holds R1, R2 and R3
    /// wired in a row, with the net between R1 and R2 named "share". On the
    /// second, in front, R4 and R5 stand where R1 and R2 do with no wire
    /// between them, R5 is wired to R6, and R4's free pin is named "share".
    /// Returns the ids on the first sheet, R4 and R5, and the wire to R6.
    fn two_sheets_over_each_other() -> (DesignTestHost, Vec<u64>, [u64; 2], u64) {
        let mut state = DesignTestHost::default();
        let schematic = &mut state.model.schematic;
        let row = |schematic: &mut crate::state::SchematicState| {
            [0, 80, 160].map(|x| schematic.add_component(ComponentType::Resistor, Point::new(x, 0)))
        };
        let wire = |schematic: &mut crate::state::SchematicState, from, to| {
            let ends = vec![Point::new(from, 0), Point::new(to, 0)];
            // The other sheet's wires are at the same places.
            let id = schematic.document().wires.iter().map(|wire| wire.id).max();
            let id = 100 + id.unwrap_or_default();
            schematic
                .document_mut_for_test()
                .wires
                .push(rspice_design::schematic::wire::Wire::new(id, ends));
            id
        };
        let mut first = row(schematic).to_vec();
        first.push(wire(schematic, 20, 60));
        first.push(wire(schematic, 100, 140));
        first.push(schematic.add_net_label(Point::new(40, 0), "share".to_owned()));
        let [r4, r5, r6] = row(schematic);
        let to_r6 = wire(schematic, 100, 140);
        let named = schematic.add_net_label(Point::new(-20, 0), "share".to_owned());

        let key = state.model.workspace.content.active_view.key();
        let catalogs = &mut state.model.workspace.content.design_management;
        let main = catalogs
            .bootstrap_for_cell_view(&key, "Sheet 1", first.iter().copied())
            .expect("a catalog");
        let catalog = catalogs.sheet_catalog_mut(&key).expect("the catalog");
        let second = catalog
            .create_sheet(
                rspice_design_model::design_management::SheetDefinition {
                    name: "Sheet 2".to_owned(),
                },
                Some(main),
            )
            .expect("a second sheet");
        catalog
            .assign_objects(catalog.revision(), second, [r4, r5, r6, to_r6, named])
            .expect("assigned");
        catalog.set_active(second).expect("in front");
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.select_component(r4);
        selection.select_component(r5);
        (state, first, [r4, r5], to_r6)
    }

    /// The deck of the open drawing with its sheets laid apart.
    fn netlist(model: &Model) -> String {
        Model::hierarchy_netlist(
            &model.laid_apart(&model.schematic).expect("laid apart"),
            &model.workspace.content.schematic_buffers,
            &model.library_manager,
            &model.source_data(),
        )
        .netlist
    }

    /// The cut was worked out with the sheets lying over each other: a wire of
    /// the first sheet joined R4 and R5, was copied into the cell and was
    /// taken off its own sheet, and the net R4 shares with the first sheet by
    /// its name got no pin. Only the sheet in front is cut, the other keeps
    /// every object as it was, and the circuit netlists as it did.
    #[test]
    fn a_cell_is_cut_from_the_sheet_in_front_alone() {
        let (mut state, first, _, _) = two_sheets_over_each_other();
        let on_the_first = |model: &Model| {
            let mut sheet = model.schematic.document().clone();
            sheet.components.retain(|part| first.contains(&part.id));
            sheet.wires.retain(|wire| first.contains(&wire.id));
            sheet.net_labels.retain(|label| first.contains(&label.id));
            (sheet.components, sheet.wires, sheet.net_labels)
        };
        let (before, sheet) = (
            connections(&netlist(&state.model)),
            on_the_first(&state.model),
        );
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        let mut ports = (state.design.create_hierarchy.ports.iter())
            .map(|port| port.name.clone())
            .collect::<Vec<_>>();
        ports.sort();
        assert_eq!(ports, ["R5_n", "share"]);
        commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .expect("the two parts become a cell");
        assert_eq!(connections(&netlist(&state.model)), before);
        assert_eq!(on_the_first(&state.model), sheet);
    }

    /// The same two parts moved to a sheet of their own take nothing of the
    /// first sheet with them. An off-sheet connector on each sheet joins the
    /// one net they leave behind, so the circuit is as it was. On the first
    /// sheet they would lie on its parts, and are refused with nothing moved.
    #[test]
    fn a_move_to_another_sheet_is_worked_out_on_the_sheet_in_front_alone() {
        let (mut state, first, parts, to_r6) = two_sheets_over_each_other();
        let key = state.model.workspace.content.active_view.key();
        let catalogs = &mut state.model.workspace.content.design_management;
        let catalog = catalogs.sheet_catalog_mut(&key).expect("the catalog");
        let [main, second] = [0, 1].map(|index| catalog.sheets()[index].id());
        let third = catalog
            .create_sheet(
                rspice_design_model::design_management::SheetDefinition {
                    name: "Sheet 3".to_owned(),
                },
                Some(second),
            )
            .expect("a third sheet");
        catalog.set_active(second).expect("in front");
        let before = connections(&netlist(&state.model));
        let drawing = |model: &Model| {
            let drawn = model.schematic.document().clone();
            (drawn.components, drawn.wires, drawn.net_labels)
        };
        let drawn = drawing(&state.model);

        let refused = (state.model)
            .move_selection_to_sheet(main)
            .expect_err("the first sheet has parts in those places");
        assert_eq!(
            refused,
            "Nothing was moved to \u{201c}Sheet 1\u{201d}: pin + of R4 would meet what is drawn \
             there already and be joined to pin + of R1."
        );
        assert_eq!(drawing(&state.model), drawn);

        let moved = (state.model)
            .move_selection_to_sheet(third)
            .expect("the parts move");
        assert_eq!(moved.nets_connected, 1);
        assert_eq!(connections(&netlist(&state.model)), before);
        let catalog = state.model.active_sheet_catalog().expect("the catalog");
        let on = |id| catalog.sheet_for_object(id);
        assert!(first.iter().all(|id| on(*id) == Some(main)));
        assert!(parts.iter().all(|id| on(*id) == Some(third)));
        assert_eq!(on(to_r6), Some(second));
        let document = state.model.schematic.document();
        let mut joined = (document.net_labels.iter())
            .filter(|label| label.name == "R5_n")
            .map(|label| (on(label.id), label.kind.is_off_sheet()))
            .collect::<Vec<_>>();
        joined.sort_by_key(|(sheet, _)| *sheet != Some(second));
        assert_eq!(joined, [(Some(second), true), (Some(third), true)]);
    }

    /// Parts wired as any ordinary circuit is were refused as a cell: the
    /// ground wires the cell took stayed on the sheet touching nothing, and
    /// the check counted each as a new dangling wire. The whole circuit, the
    /// part of it behind V1, and that part where it shares V1's ground on a
    /// rail each become the cell, the sheet keeps no wire only the cell
    /// needs, no wire runs through the new block, no wire end on the sheet
    /// or in the cell is left touching nothing, and the circuit netlists as
    /// it did. The block's pin faces V1, which its wire comes from, and in
    /// the cell the port stands beside the pin of R1 it reaches.
    #[test]
    fn a_wired_circuit_with_its_grounds_becomes_a_cell() {
        for (shared, whole) in [(false, true), (false, false), (true, false)] {
            let (mut state, behind_source, wires) = source_resistor_capacitor(shared);
            let netlist = |model: &Model| {
                Model::hierarchy_netlist(
                    &model.schematic,
                    &model.workspace.content.schematic_buffers,
                    &model.library_manager,
                    &model.source_data(),
                )
                .netlist
            };
            let before = connections(&netlist(&state.model));
            let (parts, boxed_wires) = if whole {
                let every = state.model.schematic.document().components.iter();
                (every.map(|component| component.id).collect(), wires)
            } else {
                (behind_source.to_vec(), vec![wires[2], wires[3], wires[5]])
            };
            let selection = &mut state.model.schematic.session.editor.selection;
            for id in parts {
                selection.select_component(id);
            }
            for wire in boxed_wires {
                selection.select_wire(wire);
            }
            open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
            assert!(state.design.create_hierarchy.open);
            state.design.create_hierarchy.cell_name = "rc_filter".to_owned();
            let library = state.design.create_hierarchy.library.clone();
            commit_create_hierarchy(
                &mut state.design.create_hierarchy,
                &mut state.design.symbol,
                &mut state.model,
                &state.workbench,
            )
            .unwrap_or_else(|refusal| {
                panic!("refused (shared {shared}, whole {whole}): {refusal}")
            });
            assert!(
                state
                    .model
                    .library_manager
                    .get_library(&library)
                    .and_then(|library| library.get_cell("rc_filter"))
                    .is_some()
            );
            assert_eq!(connections(&netlist(&state.model)), before);
            let sheet = state.model.schematic.document();
            let left = |(ax, ay), (bx, by)| {
                let ends = [Point::new(ax, ay), Point::new(bx, by)];
                sheet
                    .wires
                    .iter()
                    .any(|wire| wire.points == ends || wire.points.iter().rev().eq(ends.iter()))
            };
            // A ground wire the sheet still needs for V1 stays whole.
            assert!(
                !left((220, 100), (280, 100))
                    && !left((280, 100), (280, 180))
                    && (shared || !left((280, 220), (280, 240))),
                "the sheet keeps no wire the cell took (shared {shared}, whole {whole})"
            );
            assert_eq!(whole, sheet.wires.is_empty());
            let (block, pins) = placed_block(&state.model);
            let across = |low: i32, high: i32, from: i32, to: i32| {
                from.min(to).max(low) < from.max(to).min(high)
            };
            for pair in sheet.wires.iter().flat_map(|wire| wire.points.windows(2)) {
                let (a, b) = (pair[0], pair[1]);
                let crosses = if a.y == b.y {
                    block.1 < a.y && a.y < block.3 && across(block.0, block.2, a.x, b.x)
                } else {
                    block.0 < a.x && a.x < block.2 && across(block.1, block.3, a.y, b.y)
                };
                assert!(!crosses, "a wire {a:?}-{b:?} runs through the new block");
            }
            let cell = CellViewRef::new(&library, "rc_filter", "schematic");
            let buffers = &state.model.workspace.content.schematic_buffers;
            let child = buffers.get(&cell.key()).expect("the new cell's schematic");
            if !whole {
                // X1's pin faces V1, and the wire from V1 meets it on that
                // side, never climbing over the block to the far one.
                let (_, side, pin) = pins
                    .iter()
                    .find(|(name, ..)| name == "R1_p")
                    .cloned()
                    .expect("the R1_p pin");
                let source = sheet
                    .components
                    .iter()
                    .find(|component| component.kind == ComponentType::VoltageSource)
                    .expect("V1");
                assert!(source.pos.x < block.0, "V1 stands left of the block");
                assert_eq!(side, SymbolPinSide::Left, "shared {shared}");
                let wired = wires_reached(sheet, pin);
                assert!(!wired.is_empty(), "a wire reaches the pin");
                assert!(
                    wired.iter().all(|point| point.x <= pin.x),
                    "the wire to the pin stays on V1's side: {wired:?} (shared {shared})"
                );
                // In the cell, the port stands left of R1, in line with the
                // pin it reaches, its flag reaching away from R1.
                let cell_sheet = child.document();
                let resistor = cell_sheet
                    .components
                    .iter()
                    .find(|component| component.name == "R1")
                    .expect("R1 in the cell");
                let port = cell_sheet
                    .components
                    .iter()
                    .find(|component| component.kind == ComponentType::Port)
                    .expect("the cell's port");
                let (reached, port_pin) = (pin_at(resistor, "+"), pin_at(port, "P"));
                assert_eq!(port_pin.y, reached.y, "the port is in line with R1's pin");
                assert!(port_pin.x < reached.x, "the port stands on R1's left");
                assert!(
                    port.pos.x < port_pin.x,
                    "the port's flag reaches away from R1"
                );
            }
            for (side, document) in [("sheet", sheet), ("cell", child.document())] {
                assert_eq!(
                    open_wire_ends(&state.model, document),
                    Vec::<Point>::new(),
                    "wire ends on the {side} touching nothing (shared {shared}, whole {whole})"
                );
            }
            let check = rspice_design::drc::run_check_with_hierarchy(
                child,
                &HierarchySource::from_workspace(state.model.library_manager.catalog(), buffers),
                state.model.design_check_config(&cell),
            );
            let dangling = check
                .violations()
                .iter()
                .filter(|finding| {
                    finding.violation_type == rspice_design::drc::DrcViolationType::DanglingWire
                })
                .map(|finding| finding.message.clone())
                .collect::<Vec<_>>();
            assert!(dangling.is_empty(), "the new cell: {dangling:?}");
        }
    }

    /// R1 alone, between V1 on its left and C1 on its right, becomes a block
    /// with a pin facing each, wired with no wire through the block, and a
    /// cell whose ports stand beside the pins of R1 they reach. Both pins
    /// stood on the block's right before. Where the wire from R1 to C1 is
    /// labelled, the cell keeps the labelled run and the port stands past
    /// its end, in line, where before it went to the drawing's corner.
    #[test]
    fn a_part_between_two_nets_becomes_a_block_facing_both() {
        for labelled in [false, true] {
            let (mut state, [resistor, ..], _) = source_resistor_capacitor(false);
            if labelled {
                state
                    .model
                    .schematic
                    .add_net_label(Point::new(240, 100), "out".to_owned());
            }
            let deck = |model: &Model| {
                Model::hierarchy_netlist(
                    &model.schematic,
                    &model.workspace.content.schematic_buffers,
                    &model.library_manager,
                    &model.source_data(),
                )
                .netlist
            };
            let before = connections(&deck(&state.model));
            state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_component(resistor);
            open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
            state.design.create_hierarchy.cell_name = "r_block".to_owned();
            let library = state.design.create_hierarchy.library.clone();
            commit_create_hierarchy(
                &mut state.design.create_hierarchy,
                &mut state.design.symbol,
                &mut state.model,
                &state.workbench,
            )
            .unwrap_or_else(|refusal| panic!("refused (labelled {labelled}): {refusal}"));
            assert_eq!(connections(&deck(&state.model)), before);

            let right = if labelled { "out" } else { "R1_n" };
            let sheet = state.model.schematic.document();
            let (block, pins) = placed_block(&state.model);
            let sides = pins
                .into_iter()
                .map(|(name, side, _)| (name, side))
                .collect::<Vec<_>>();
            assert_eq!(
                sides,
                [
                    ("R1_p".to_owned(), SymbolPinSide::Left),
                    (right.to_owned(), SymbolPinSide::Right),
                ]
            );
            for pair in sheet.wires.iter().flat_map(|wire| wire.points.windows(2)) {
                let (low, high) = (
                    Point::new(pair[0].x.min(pair[1].x), pair[0].y.min(pair[1].y)),
                    Point::new(pair[0].x.max(pair[1].x), pair[0].y.max(pair[1].y)),
                );
                let inside =
                    block.0 < high.x && low.x < block.2 && block.1 < high.y && low.y < block.3;
                assert!(!inside, "a wire {pair:?} runs through the new block");
            }

            let cell = CellViewRef::new(&library, "r_block", "schematic");
            let buffers = &state.model.workspace.content.schematic_buffers;
            let child = buffers.get(&cell.key()).expect("the new cell's schematic");
            let cell_sheet = child.document();
            let resistor = cell_sheet
                .components
                .iter()
                .find(|component| component.name == "R1")
                .expect("R1 in the cell");
            for (port_name, pin, outward) in [("R1_p", "+", -1), (right, "-", 1)] {
                let port = cell_sheet
                    .components
                    .iter()
                    .find(|component| {
                        component.kind == ComponentType::Port && component.value == port_name
                    })
                    .unwrap_or_else(|| panic!("the port {port_name}"));
                let (reached, port_pin) = (pin_at(resistor, pin), pin_at(port, "P"));
                assert_eq!(port_pin.y, reached.y, "{port_name} is in line with its pin");
                assert_eq!(
                    (port_pin.x - reached.x).signum(),
                    outward,
                    "{port_name} stands on its pin's side of R1"
                );
                assert_eq!(
                    (port.pos.x - port_pin.x).signum(),
                    outward,
                    "{port_name}'s flag reaches away from R1"
                );
            }
            if labelled {
                let label = cell_sheet
                    .net_labels
                    .iter()
                    .find(|label| label.name == "out")
                    .expect("the label in the cell");
                let port = cell_sheet
                    .components
                    .iter()
                    .find(|component| {
                        component.kind == ComponentType::Port && component.value == "out"
                    })
                    .expect("the out port");
                let port_pin = pin_at(port, "P");
                assert_eq!(
                    port_pin.y, label.pos.y,
                    "the port is in line with the labelled run"
                );
                assert!(
                    port_pin.x > label.pos.x,
                    "the port stands past the labelled run"
                );
            }
            for (side, document) in [("sheet", sheet), ("cell", cell_sheet)] {
                assert_eq!(
                    open_wire_ends(&state.model, document),
                    Vec::<Point>::new(),
                    "wire ends on the {side} touching nothing (labelled {labelled})"
                );
            }
        }
    }

    /// The new cell's symbol is the block placed on the sheet. X1's pin
    /// faces V1 on the sheet and in the cell's own symbol view, and going
    /// down into the cell and back up, which brings that symbol up to date
    /// with the cell's ports, moves no pin and no wire. Before, the symbol
    /// view stood the pin on the far side, the block was drawn from sides of
    /// its own, and the update on the way down rewrote the symbol to the far
    /// side and dragged the sheet's wire there.
    #[test]
    fn the_new_cells_symbol_is_the_block_placed_on_the_sheet() {
        let (mut state, behind_source, wires) = source_resistor_capacitor(false);
        let parent = state.model.workspace.content.active_view.clone();
        let selection = &mut state.model.schematic.session.editor.selection;
        for id in behind_source {
            selection.select_component(id);
        }
        for wire in [wires[2], wires[3], wires[5]] {
            selection.select_wire(wire);
        }
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        state.design.create_hierarchy.cell_name = "rc_filter".to_owned();
        let library = state.design.create_hierarchy.library.clone();
        commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .unwrap_or_else(|refusal| panic!("refused: {refusal}"));
        state.sync_active_schematic_to_workspace();
        let wire_points = |model: &Model| {
            model
                .schematic
                .document()
                .wires
                .iter()
                .map(|wire| wire.points.clone())
                .collect::<Vec<_>>()
        };
        let (_, placed) = placed_block(&state.model);
        let sheet_wires = wire_points(&state.model);
        assert_eq!(placed[0].0, "R1_p");
        assert_eq!(placed[0].1, SymbolPinSide::Left, "X1's pin faces V1");

        let instance = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.kind == ComponentType::CellInstance)
            .expect("the new instance")
            .name
            .clone();
        state.navigation().descend_into_instance(
            Some(instance),
            CellViewRef::new(&library, "rc_filter", "schematic"),
        );
        assert_eq!(
            state.model.workspace.content.active_view.cell, "rc_filter",
            "down in the cell"
        );
        state.sync_active_schematic_to_workspace();
        state.navigation().ascend_workspace_level();
        state.sync_active_schematic_to_workspace();
        assert_eq!(
            state.model.workspace.content.active_view, parent,
            "back up on the sheet"
        );
        assert_eq!(
            placed_block(&state.model).1,
            placed,
            "X1's pins stand where they stood"
        );
        assert_eq!(wire_points(&state.model), sheet_wires, "no wire moved");

        state.open_workspace_view(CellViewRef::new(&library, "rc_filter", "symbol"));
        let symbol = state
            .model
            .load_active_symbol_document()
            .expect("the cell's symbol");
        let sides = symbol
            .pins
            .iter()
            .map(|pin| (pin.name.as_str(), pin.side))
            .collect::<Vec<_>>();
        assert_eq!(
            sides,
            [("R1_p", SymbolPinSide::Left)],
            "the symbol view stands R1_p where X1 does"
        );
    }

    /// Where `component`'s pin `name` stands.
    fn pin_at(component: &crate::state::Component, name: &str) -> Point {
        component
            .terminal_positions()
            .into_iter()
            .find(|(pin, _)| *pin == name)
            .map(|(_, point)| point)
            .unwrap_or_else(|| panic!("{} has no pin {name}", component.name))
    }

    /// Every point of the wires in `document` joined to `start`.
    fn wires_reached(document: &SchematicDocument, start: Point) -> Vec<Point> {
        let on = |point: Point, pair: &[Point]| {
            let (a, b) = (pair[0], pair[1]);
            (a.x == b.x && point.x == a.x && a.y.min(b.y) <= point.y && point.y <= a.y.max(b.y))
                || (a.y == b.y
                    && point.y == a.y
                    && a.x.min(b.x) <= point.x
                    && point.x <= a.x.max(b.x))
        };
        let mut reached = vec![start];
        let mut taken = vec![false; document.wires.len()];
        while let Some(index) = document.wires.iter().enumerate().position(|(index, wire)| {
            !taken[index]
                && (reached
                    .iter()
                    .any(|point| wire.points.windows(2).any(|pair| on(*point, pair)))
                    || wire.points.iter().any(|end| {
                        document.wires.iter().enumerate().any(|(other, candidate)| {
                            taken[other] && candidate.points.windows(2).any(|pair| on(*end, pair))
                        })
                    }))
        }) {
            taken[index] = true;
            reached.extend(document.wires[index].points.iter().copied());
        }
        reached.split_off(1)
    }

    /// R1 alone in the RC Lowpass example becomes a block on the wire line
    /// R1 stood on, the wires it hung on cut back to the block's pins.
    /// Before, the block stood above with its wires climbing to it, and the
    /// wire from its output ran back along the kept wire to where R1 was cut,
    /// leaving a stub that ended on nothing. Where a part just below R1
    /// leaves the block no room on that line, it stands elsewhere and its
    /// wires still never run back along the kept ones. Either way no wire on
    /// the sheet runs back along another, no wire end touches nothing, and
    /// the netlist is unchanged.
    #[test]
    fn r1_alone_in_the_rc_lowpass_becomes_a_block_on_its_wire_line() {
        for blocked in [false, true] {
            r1_alone_in_the_rc_lowpass(blocked);
        }
    }

    fn r1_alone_in_the_rc_lowpass(blocked: bool) {
        let mut state = DesignTestHost::default();
        rspice_app_state::workbench::examples::load_example(
            "RC Lowpass Filter",
            &mut state.model.schematic,
        );
        if blocked {
            state
                .model
                .schematic
                .add_component(ComponentType::Resistor, Point::new(200, 120));
        }
        let deck = |model: &Model| {
            Model::hierarchy_netlist(
                &model.schematic,
                &model.workspace.content.schematic_buffers,
                &model.library_manager,
                &model.source_data(),
            )
            .netlist
        };
        let before = connections(&deck(&state.model));
        let resistor = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.name == "R1")
            .expect("the example's R1")
            .id;
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(resistor);
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        state.design.create_hierarchy.cell_name = "rc_filter".to_owned();
        commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .unwrap_or_else(|refusal| panic!("refused (blocked {blocked}): {refusal}"));
        assert_eq!(connections(&deck(&state.model)), before);

        let (_, pins) = placed_block(&state.model);
        let sides = pins
            .iter()
            .map(|(name, side, pin)| (name.as_str(), *side, pin.y == 100))
            .collect::<Vec<_>>();
        assert_eq!(
            sides,
            [
                ("R1_p", SymbolPinSide::Left, !blocked),
                ("out", SymbolPinSide::Right, !blocked)
            ],
            "the block's pins stand on the wire line R1 stood on where it has room"
        );
        let sheet = state.model.schematic.document();
        let segments = sheet
            .wires
            .iter()
            .flat_map(|wire| wire.points.windows(2).map(|pair| (pair[0], pair[1])))
            .collect::<Vec<_>>();
        for (index, a) in segments.iter().enumerate() {
            for b in &segments[index + 1..] {
                let shared = |a0: i32, a1: i32, b0: i32, b1: i32| {
                    a0.max(a1).min(b0.max(b1)) > a0.min(a1).max(b0.min(b1))
                };
                let along = (a.0.y == a.1.y
                    && b.0.y == b.1.y
                    && a.0.y == b.0.y
                    && shared(a.0.x, a.1.x, b.0.x, b.1.x))
                    || (a.0.x == a.1.x
                        && b.0.x == b.1.x
                        && a.0.x == b.0.x
                        && shared(a.0.y, a.1.y, b.0.y, b.1.y));
                assert!(
                    !along,
                    "a wire runs back along another: {a:?} and {b:?} (blocked {blocked})"
                );
            }
        }
        assert_eq!(
            open_wire_ends(&state.model, sheet),
            Vec::<Point>::new(),
            "wire ends on the sheet touching nothing (blocked {blocked})"
        );
    }

    /// A drawing for the tests of where a new block stands: its parts, its
    /// wires and its net labels.
    struct Drawing {
        parts: Vec<(ComponentType, i32, i32, Rotation)>,
        wires: Vec<Vec<(i32, i32)>>,
        labels: Vec<(i32, i32, &'static str)>,
    }

    impl Drawing {
        /// The drawing once the parts `taken` became a cell. The circuit
        /// netlists as it did, no wire ends touching nothing, and neither the
        /// block nor a wire of it covers a label.
        fn with_a_block_for(&self, taken: std::ops::Range<usize>) -> DesignTestHost {
            let mut state = DesignTestHost::default();
            let schematic = &mut state.model.schematic;
            let mut parts = Vec::new();
            for &(kind, x, y, rotation) in &self.parts {
                schematic.session.editor.preview_rotation = rotation;
                parts.push(schematic.add_component(kind, Point::new(x, y)));
            }
            schematic.session.editor.preview_rotation = Rotation::R0;
            for wire in &self.wires {
                let points = wire.iter().map(|(x, y)| Point::new(*x, *y)).collect();
                schematic.add_wire(points).expect("wire");
            }
            for &(x, y, name) in &self.labels {
                schematic.add_net_label(Point::new(x, y), name.to_owned());
            }
            for id in &parts[taken] {
                schematic.session.editor.selection.select_component(*id);
            }
            let before = connections(&netlist(&state.model));
            open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
            state.design.create_hierarchy.cell_name = "follower".to_owned();
            commit_create_hierarchy(
                &mut state.design.create_hierarchy,
                &mut state.design.symbol,
                &mut state.model,
                &state.workbench,
            )
            .unwrap_or_else(|refusal| panic!("refused: {refusal}"));
            assert_eq!(connections(&netlist(&state.model)), before);

            let sheet = state.model.schematic.document();
            let covered = crate::workbench::app::actions::workspace::design_checks::layout_findings(
                &state.model,
                &state.model.schematic_symbol_context(),
                &sheet.net_labels,
            );
            let covered = (covered.iter())
                .filter(|finding| sheet.net_labels.iter().any(|label| label.id == finding.id))
                .map(|finding| finding.message)
                .collect::<Vec<_>>();
            assert_eq!(covered, Vec::<&str>::new(), "{:?}", sheet.wires);
            let open = open_wire_ends(&state.model, sheet);
            assert_eq!(open, Vec::<Point>::new(), "{:?}", sheet.wires);
            state
        }
    }

    /// The middle of the new block on `model`'s sheet.
    fn block_middle(model: &Model) -> Point {
        let ((left, top, right, bottom), _) = placed_block(model);
        Point::new(left.midpoint(right), top.midpoint(bottom))
    }

    /// Two dividers and a load on one rail. The second divider, its sense
    /// resistor and its ground are parts 5 to 8.
    fn two_dividers() -> Drawing {
        use ComponentType::{Ground, Resistor, VoltageSource};
        use Rotation::{R0, R90};
        Drawing {
            parts: vec![
                (VoltageSource, 100, 100, R0),
                (Ground, 100, 150, R0),
                (Resistor, 200, 40, R90),
                (Resistor, 200, 120, R90),
                (Ground, 200, 170, R0),
                (Resistor, 300, 40, R90),
                (Resistor, 280, 80, R0),
                (Resistor, 300, 140, R90),
                (Ground, 300, 190, R0),
                (Resistor, 400, 110, R0),
                (Ground, 440, 160, R0),
            ],
            wires: vec![
                vec![(100, 80), (100, 0)],
                vec![(100, 0), (300, 0)],
                vec![(100, 120), (100, 140)],
                vec![(200, 0), (200, 20)],
                vec![(200, 60), (200, 100)],
                vec![(200, 140), (200, 160)],
                vec![(200, 80), (260, 80)],
                vec![(300, 0), (300, 20)],
                vec![(300, 60), (300, 120)],
                vec![(300, 160), (300, 180)],
                vec![(300, 110), (380, 110)],
                vec![(420, 110), (440, 110)],
                vec![(440, 110), (440, 150)],
            ],
            labels: vec![(230, 80, "drain")],
        }
    }

    /// A source follower, parts 5 to 7, between the stage that drives it and
    /// its load. The one place for its block is narrow: the label of its
    /// input above, a wire of the stage below and the load close on its right,
    /// where a wire comes to the load's pin from the side.
    fn follower() -> Drawing {
        use ComponentType::{Capacitor, Ground, Nmos, Resistor, VoltageSource};
        use Rotation::{R0, R90};
        Drawing {
            parts: vec![
                (VoltageSource, 380, 320, R0),
                (Resistor, 460, 280, R90),
                (Resistor, 460, 420, R90),
                (Capacitor, 530, 420, R90),
                (Ground, 460, 480, R0),
                (Nmos, 560, 300, R0),
                (Resistor, 580, 380, R90),
                (Ground, 580, 450, R0),
                (Resistor, 640, 350, R0),
                (Ground, 680, 450, R0),
                (Ground, 380, 370, R0),
            ],
            wires: vec![
                vec![(380, 300), (380, 260), (580, 260)],
                vec![(380, 340), (380, 360)],
                vec![(460, 300), (460, 400)],
                vec![(460, 390), (530, 390), (530, 400)],
                vec![(460, 440), (460, 470)],
                vec![(530, 440), (530, 450), (460, 450)],
                vec![(460, 300), (540, 300)],
                vec![(580, 300), (600, 300), (600, 350), (580, 350)],
                vec![(580, 340), (580, 360)],
                vec![(580, 400), (580, 440)],
                vec![(600, 350), (620, 350)],
                vec![(660, 350), (680, 350), (680, 440)],
            ],
            labels: vec![(400, 260, "vdd"), (500, 300, "stage1")],
        }
    }

    /// Parts and their ground, between a rail above, a labelled net on their
    /// left and a load on their right, become a block that stands where they
    /// stood. The stubs that led to them, and the label, sent the block off
    /// to a free corner before, with a wire of it back through the label.
    #[test]
    fn a_new_block_takes_the_place_of_the_parts_it_replaces() {
        for (drawing, taken, across, down) in [
            (two_dividers(), 5..9, 260..=310, 20..=200),
            (follower(), 5..8, 540..=590, 260..=460),
        ] {
            let state = drawing.with_a_block_for(taken);
            let middle = block_middle(&state.model);
            assert!(
                across.contains(&middle.x) && down.contains(&middle.y),
                "the block stands at {middle:?}, not where the parts stood: {:?}",
                placed_block(&state.model).1
            );
        }
    }

    /// Where two parts leave the block no room among those it replaces, it
    /// stands beside them, and the wires that led only to those parts go all
    /// the same. Before, such a block left the cut wires where they were.
    #[test]
    fn a_new_block_beside_the_parts_it_replaces_leaves_no_cut_wire() {
        let mut drawing = two_dividers();
        for y in [60, 160] {
            let part = (ComponentType::Resistor, 330, y, Rotation::R90);
            drawing.parts.push(part);
        }
        let state = drawing.with_a_block_for(5..9);
        let middle = block_middle(&state.model);
        assert!(
            !(260..=310).contains(&middle.x) || !(20..=200).contains(&middle.y),
            "the block stands at {middle:?}, over the two parts in its way"
        );
        // Where the pins of the parts stood, and the wire to the load left.
        let sheet = state.model.schematic.document();
        for (x, y) in [
            (300, 20),
            (300, 60),
            (260, 80),
            (300, 80),
            (300, 110),
            (300, 120),
            (300, 160),
            (300, 180),
        ] {
            let left = Point::new(x, y);
            assert!(
                !(sheet.wires.iter()).any(|wire| wire
                    .segments()
                    .any(|segment| { segment.is_orthogonal() && segment.contains_point(left) })),
                "a wire is left at {left:?}: {:?}",
                sheet.wires
            );
        }
    }

    /// A pin of the new block: its name, its side and where it stands.
    type PlacedPin = (String, SymbolPinSide, Point);

    /// The new block on `model`'s sheet as its cell's symbol stands it: its
    /// bounds, and each pin.
    fn placed_block(model: &Model) -> ((i32, i32, i32, i32), Vec<PlacedPin>) {
        let symbols = model.schematic_symbol_context();
        let instance = model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.kind == ComponentType::CellInstance)
            .expect("the new instance");
        let symbol = symbols
            .resolved_symbol(instance)
            .expect("the block draws its cell's symbol");
        let pins = symbol
            .connectable_pins()
            .zip(instance.terminal_positions_resolved(Some(symbol)))
            .map(|(pin, (_, point))| (pin.name.clone(), pin.side, point))
            .collect();
        (symbols.component_bounds_tuple(instance), pins)
    }

    /// Every wire end in `document` that touches no pin, no other wire, no
    /// bus tap and no net label, each pin where its symbol in `model`'s
    /// libraries puts it. A label at a wire's end names the net there, as a
    /// label on a stub does.
    fn open_wire_ends(model: &Model, document: &SchematicDocument) -> Vec<Point> {
        let on = |point: Point, a: Point, b: Point| {
            let between = |value: i32, one: i32, other: i32| {
                one.min(other) <= value && value <= one.max(other)
            };
            (a.x == b.x && point.x == a.x && between(point.y, a.y, b.y))
                || (a.y == b.y && point.y == a.y && between(point.x, a.x, b.x))
        };
        let resolver = SymbolResolver::new(
            model.library_manager.catalog(),
            &model.workspace.content.schematic_buffers,
        );
        let symbols = SchematicSymbolContext::new(document, None, &resolver, 0);
        let pins = document
            .components
            .iter()
            .flat_map(|component| symbols.terminal_points(component))
            .collect::<HashSet<_>>();
        let mut open = Vec::new();
        for (index, wire) in document.wires.iter().enumerate() {
            for end in [wire.points.first(), wire.points.last()]
                .into_iter()
                .flatten()
            {
                let on_wire = document.wires.iter().enumerate().any(|(other, candidate)| {
                    other != index
                        && candidate
                            .points
                            .windows(2)
                            .any(|pair| on(*end, pair[0], pair[1]))
                });
                let tapped = document
                    .bus_taps
                    .iter()
                    .any(|tap| tap.connection_point == *end);
                let labelled = document.net_labels.iter().any(|label| label.pos == *end);
                if !pins.contains(end) && !on_wire && !tapped && !labelled {
                    open.push(*end);
                }
            }
        }
        open
    }
}
