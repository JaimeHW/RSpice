//! Replace instance: swap the selected instance's master for another one,
//! reading first which pins and authored values the new master carries.

use std::collections::HashSet;

use egui::Context;

use crate::state::{
    Component, ComponentType, Point, Rotation, SchematicReplacementAuthority,
    SchematicReplacementPreview, SchematicReplacementSourceSpec, SchematicReplacementTargetSpec,
    SchematicReplacementTerminal, SymbolResolver,
};
use crate::ui::widgets::{CommandForm, DialogChoice, SelectGroup, TableColumn};
use rspice_design::hierarchy::HierarchySource;
use rspice_simulation::netlist_gen::generate_netlist_hierarchical;

use crate::properties::PropertyEditorSchema;
use crate::properties::property_bridge::get_primary_property_name;
use crate::workbench::app::SchematicEditAuthority;
use crate::workbench::app::actions::workspace::sync_active_schematic;
use crate::workbench::app::schematic::instance_catalog::{
    InstanceCatalogEntry, instance_catalog, resolve_instance_catalog_entry,
};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

/// Isolated authority and draft for the Replace instance form. Current is a
/// resolved fact; the replacement master is the only choice, picked from
/// `candidates`. The selected component's stable identifier is retained so
/// the commit cannot drift to a later selection.
#[derive(Debug, Clone, Default)]
pub struct ReplaceInstanceDialogState {
    pub open: bool,
    pub source_component_id: u64,
    pub(crate) current: String,
    pub replacement: String,
    /// The masters the instance can be replaced with, the likeliest first.
    pub candidates: Vec<String>,
    /// The library each candidate comes from, the heading it is listed
    /// under.
    pub(crate) candidate_libraries: Vec<String>,
    /// What the reader typed to narrow the list.
    pub(crate) query: String,
    /// Replace every instance of the source's master on the drawing, not
    /// only the one selected.
    pub(crate) every_instance: bool,
    pub(crate) authority: Option<SchematicEditAuthority>,
    pub(crate) replacement_authority: Option<crate::state::SchematicReplacementAuthority>,
    pub(crate) initial_target_identity: String,
    pub(crate) initial_target_spec: Option<crate::state::SchematicReplacementTargetSpec>,
    pub(crate) initial_replacement: String,
    pub(crate) preview_error: Option<String>,
    pub(crate) dirty: bool,
}

pub struct ReplaceInstanceOpen {
    pub authority: SchematicEditAuthority,
    pub replacement_authority: crate::state::SchematicReplacementAuthority,
    pub source_component_id: u64,
    pub current: String,
    pub replacement: String,
    pub initial_target_identity: String,
    pub initial_target_spec: crate::state::SchematicReplacementTargetSpec,
    pub candidates: Vec<String>,
    pub candidate_libraries: Vec<String>,
}

impl ReplaceInstanceDialogState {
    pub fn open(&mut self, request: ReplaceInstanceOpen) {
        let initial_replacement = request.replacement.clone();
        *self = Self {
            open: true,
            source_component_id: request.source_component_id,
            current: request.current,
            replacement: request.replacement,
            candidates: request.candidates,
            candidate_libraries: request.candidate_libraries,
            query: String::new(),
            every_instance: false,
            authority: Some(request.authority),
            replacement_authority: Some(request.replacement_authority),
            initial_target_identity: request.initial_target_identity,
            initial_target_spec: Some(request.initial_target_spec),
            initial_replacement,
            preview_error: None,
            dirty: false,
        };
    }

    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn mark_edited(&mut self) {
        self.dirty = !self
            .replacement
            .trim()
            .eq_ignore_ascii_case(self.initial_replacement.trim());
        self.preview_error = None;
    }
}

const TITLE: &str = "Replace instance";
const PRIMARY: &str = "Replace";
/// The sentence assistive technology reads for the whole form.
const DESCRIPTION: &str = "Replace the selected instance's master, or every instance of it, keeping the pins and authored values the new master can carry.";
/// The mapping table's columns: what the current master has, which of the
/// two it is, and what the replacement makes of it.
const MAPPING_COLUMNS: [TableColumn<'static>; 3] = [
    TableColumn {
        header: "Name",
        mono: true,
    },
    TableColumn {
        header: "Kind",
        mono: false,
    },
    TableColumn {
        header: "Replacement",
        mono: false,
    },
];

#[derive(Debug, Clone)]
struct ResolvedReplacement {
    identity: String,
    display: String,
    /// The library the master comes from, the heading it is listed under.
    library: String,
    target: SchematicReplacementTargetSpec,
    preview: SchematicReplacementPreview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ValidationCacheKey {
    source_component_id: u64,
    selected_component_id: Option<u64>,
    query: String,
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
    Invalid(String),
    Valid(Box<ResolvedReplacement>),
}

/// One line of the mapping table: a pin, or a parameter the instance sets,
/// and what the replacement makes of it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MappingLine {
    name: String,
    kind: &'static str,
    outcome: String,
}

/// What the reader confirms against: every pin and every authored value of
/// the current master with what becomes of it, and how many authored values
/// the replacement discards.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplacementEvidence {
    lines: Vec<MappingLine>,
    /// The values the reader set that the new part does not keep.
    lost_values: usize,
}

impl ReplacementEvidence {
    fn table(&self) -> Vec<Vec<String>> {
        self.lines
            .iter()
            .map(|line| {
                vec![
                    line.name.clone(),
                    line.kind.to_owned(),
                    line.outcome.clone(),
                ]
            })
            .collect()
    }
}

/// Project the reviewed preview into what the form shows.
///
/// The preview is the authority — the same value commit applies — so the
/// mapping on screen is the mapping that will be made rather than a second
/// reading of the two contracts. A replacement that does not resolve has no
/// mapping to show; the footer says why. A parameter the instance never set
/// loses nothing whichever master it lands on, so only authored ones are
/// listed. `main` is the instance's own main value ([`main_value`]), which no
/// replacement keeps.
fn replacement_evidence(
    validation: &ReplacementValidation,
    main: Option<String>,
) -> Option<ReplacementEvidence> {
    let ReplacementValidation::Valid(resolved) = validation else {
        return None;
    };
    let compatibility = &resolved.preview.compatibility;
    let pins = compatibility
        .terminal_mappings
        .iter()
        .map(|mapping| MappingLine {
            name: mapping.source.clone(),
            kind: "Pin",
            outcome: carried_outcome(&mapping.source, mapping.target.as_deref()).unwrap_or_else(
                || {
                    if mapping.connected {
                        "Not carried, wired".to_owned()
                    } else {
                        "Not carried".to_owned()
                    }
                },
            ),
        });
    let value = main.map(|name| MappingLine {
        name,
        kind: "Parameter",
        outcome: "Not kept".to_owned(),
    });
    let lost_values = resolved.preview.impact.dropped_parameters + usize::from(value.is_some());
    let parameters = compatibility
        .parameter_mappings
        .iter()
        .filter(|mapping| mapping.has_authored_value)
        .map(|mapping| MappingLine {
            name: mapping.source.clone(),
            kind: "Parameter",
            outcome: carried_outcome(&mapping.source, mapping.target.as_deref())
                .unwrap_or_else(|| "Not kept".to_owned()),
        });
    Some(ReplacementEvidence {
        lines: pins.chain(value).chain(parameters).collect(),
        lost_values,
    })
}

/// What the main value of `component` is called, when it has one. A cell's is
/// its name, which is not a value of its own.
fn main_value(registry: &PropertyEditorSchema, component: &Component) -> Option<String> {
    if component.kind == ComponentType::CellInstance || component.value.trim().is_empty() {
        return None;
    }
    let name = registry
        .get(component.kind)
        .and_then(|sheet| sheet.get(get_primary_property_name(component.kind)))
        .map_or("Value", |definition| definition.display_name.as_str());
    Some(name.to_owned())
}

/// "Carried", or "Carried as <name>" when the new master names it otherwise.
fn carried_outcome(source: &str, target: Option<&str>) -> Option<String> {
    let target = target?;
    Some(if target.eq_ignore_ascii_case(source) {
        "Carried".to_owned()
    } else {
        format!("Carried as {target}")
    })
}

/// What the replacement costs, stated in the footer before Replace is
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
        matches!(self, Self::Valid(_))
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::Invalid(message) => Some(message),
            Self::Valid(_) => None,
        }
    }
}

pub fn replace_instance_available(registry: &PropertyEditorSchema, model: &Model) -> bool {
    if model.schematic_edit_read_only() {
        return false;
    }
    let Some(component_id) = model.schematic.session.editor.selection.single_component() else {
        return false;
    };
    let Some(source) = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .filter(|component| !matches!(component.kind, ComponentType::Ground | ComponentType::Port))
    else {
        return false;
    };
    instance_catalog(registry, model)
        .into_iter()
        .any(|entry| !entry.is_same_master(source))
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
    let replacement_authority = match replacement_authority(registry, model) {
        Ok(authority) => authority,
        Err(message) => {
            workbench.prompt(message);
            return;
        }
    };
    let ranked = ranked_replacements(registry, model, &replacement_authority);
    let resolved = match best_replacement(model, &replacement_authority, &ranked) {
        Ok(resolved) => resolved,
        // The row is greyed with the kind of refusal; the status line gives
        // the first candidate's own words.
        Err(Some(refusal)) => {
            workbench.prompt(refusal.message());
            return;
        }
        Err(None) => {
            workbench.prompt(NO_SUBSTITUTE);
            return;
        }
    };
    let current = current_display(replacement_authority.source_component());
    // The proposed master leads the picks; the rest follow in rank order.
    let (candidates, candidate_libraries) =
        std::iter::once((resolved.display.clone(), resolved.library.clone()))
            .chain(
                ranked
                    .into_iter()
                    .filter(|candidate| candidate.entry.display != resolved.display)
                    .map(|candidate| {
                        let library = catalog_library(&candidate.entry);
                        (candidate.entry.display, library)
                    }),
            )
            .unzip();
    dialog.open(ReplaceInstanceOpen {
        authority: SchematicEditAuthority::capture(model),
        replacement_authority: replacement_authority.clone(),
        source_component_id: replacement_authority.component_id(),
        current,
        replacement: resolved.display,
        initial_target_identity: resolved.identity,
        initial_target_spec: resolved.target,
        candidates,
        candidate_libraries,
    });
}

/// The heading a catalog entry is listed under: its library, or "Built-in"
/// for a primitive or a device that names none.
fn catalog_library(entry: &InstanceCatalogEntry) -> String {
    entry
        .template
        .library_cell
        .as_ref()
        .map_or_else(|| "Built-in".to_owned(), |binding| binding.library.clone())
}

/// The candidates grouped by library, in the order each library first
/// appears in the ranking, each group in rank order: the indices into
/// `candidates` under each heading.
fn candidate_groups(libraries: &[String]) -> Vec<(&str, Vec<usize>)> {
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (index, library) in libraries.iter().enumerate() {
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
        let main = self
            .dialog
            .replacement_authority
            .as_ref()
            .and_then(|authority| main_value(self.registry, authority.source_component()));
        let evidence = replacement_evidence(&validation, main);
        let consequence = evidence
            .as_ref()
            .and_then(|evidence| lost_values_note(evidence.lost_values));
        let table = evidence.as_ref().map(ReplacementEvidence::table);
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
        let groups = candidate_groups(&dialog.candidate_libraries);
        let select_groups = groups
            .iter()
            .map(|(heading, members)| SelectGroup {
                heading,
                options: members
                    .iter()
                    .map(|index| (dialog.candidates[*index].clone(), ""))
                    .collect(),
            })
            .collect::<Vec<_>>();
        let mut picked = None;
        let choice = CommandForm::new(TITLE, PRIMARY)
            .wide()
            .describe(DESCRIPTION)
            .primary_enabled(validation.can_commit())
            .status(validation.error().map_or(Ok(None), Err))
            .consequence(consequence.as_deref())
            .show(ctx, |rows| {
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
                    &dialog.replacement,
                    &select_groups,
                    &mut dialog.query,
                );
                if let Some(table) = table.as_ref() {
                    rows.table(&MAPPING_COLUMNS, table);
                }
                None
            });
        let picked = picked.and_then(|(group, option)| groups.get(group)?.1.get(option).copied());
        if let Some(index) = picked {
            let dialog = &mut *self.dialog;
            if let Some(display) = dialog.candidates.get(index).cloned() {
                dialog.replacement = display;
                dialog.mark_edited();
            }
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
        let ReplacementValidation::Valid(resolved) = validation else {
            return;
        };
        let Some(authority) = self.dialog.replacement_authority.clone() else {
            return;
        };
        if self.dialog.every_instance {
            self.commit_every_instance(&authority, &resolved);
            return;
        }
        match self
            .model
            .schematic
            .replace_selected_instance(&authority, &resolved.target)
        {
            Ok(impact) => {
                sync_active_schematic(self.model, self.workbench);
                let replaced = self
                    .model
                    .schematic
                    .document()
                    .components
                    .iter()
                    .find(|component| component.id == impact.component_id)
                    .map_or_else(
                        || "the instance".to_owned(),
                        |component| component.name.clone(),
                    );
                self.workbench.prompt(format!(
                    "Replaced {replaced} with {}; {}",
                    resolved.display,
                    kept(impact.preserved_connections, impact.preserved_parameters),
                ));
                self.dialog.close();
            }
            Err(error) => {
                self.dialog.preview_error = Some(error.to_string());
            }
        }
    }

    /// Replace the source and every other instance of its master as one
    /// undo step, each validated as it stands now.
    fn commit_every_instance(
        &mut self,
        source: &SchematicReplacementAuthority,
        resolved: &ResolvedReplacement,
    ) {
        let master = master_name(source.source_component()).into_owned();
        let outcome =
            every_instance_authorities(self.registry, self.model, source).and_then(|authorities| {
                self.model
                    .schematic
                    .replace_instances(&authorities, &resolved.target)
                    .map_err(|error| error.to_string())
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
        return ReplacementValidation::Invalid(
            "The retained schematic authority is unavailable. Close and reopen Replace instance."
                .to_owned(),
        );
    };
    if let Err(error) = edit_authority.validate(model, TITLE) {
        return ReplacementValidation::Invalid(error);
    }
    let Some(authority) = draft.replacement_authority.as_ref() else {
        return ReplacementValidation::Invalid(
            "The retained replacement authority is unavailable. Close and reopen Replace instance."
                .to_owned(),
        );
    };
    if authority.component_id() != draft.source_component_id {
        return ReplacementValidation::Invalid(
            "The retained source-instance identity is inconsistent. Close and reopen Replace instance."
                .to_owned(),
        );
    }
    let validation = resolve_replacement(
        registry,
        model,
        authority,
        &draft.replacement,
        draft.every_instance,
    );
    if !draft.dirty
        && let ReplacementValidation::Valid(resolved) = &validation
    {
        let same_identity = resolved.identity == draft.initial_target_identity;
        let same_spec = draft
            .initial_target_spec
            .as_ref()
            .is_some_and(|initial| initial == &resolved.target);
        if !same_identity || !same_spec {
            return ReplacementValidation::Invalid(
                "The initially reviewed replacement master changed. Close and reopen Replace instance."
                    .to_owned(),
            );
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

fn resolve_replacement(
    registry: &PropertyEditorSchema,
    model: &Model,
    authority: &SchematicReplacementAuthority,
    authored: &str,
    every_instance: bool,
) -> ReplacementValidation {
    let catalog = instance_catalog(registry, model);
    let entry = match resolve_instance_catalog_entry(&catalog, authored) {
        Ok(entry) => entry,
        Err(error) => return ReplacementValidation::Invalid(error),
    };
    if entry.is_same_master(authority.source_component()) {
        return ReplacementValidation::Invalid(
            "Replacement must resolve to a different primitive or library/cell/view master."
                .to_owned(),
        );
    }
    let target = match entry.target_spec(model) {
        Ok(target) => target,
        Err(error) => return ReplacementValidation::Invalid(error),
    };
    let preview = match model
        .schematic
        .preview_instance_replacement(authority, &target)
    {
        Ok(preview) => preview,
        Err(error) => return ReplacementValidation::Invalid(error.to_string()),
    };
    let downstream = if every_instance {
        // Every instance is checked as the commit will make it: all of them
        // replaced together, each against what the ones before it left.
        match every_instance_authorities(registry, model, authority) {
            Ok(authorities) => validate_downstream_with(model, |candidate| {
                candidate.replace_instances(&authorities, &target).map(drop)
            }),
            Err(error) => return ReplacementValidation::Invalid(error),
        }
    } else {
        validate_downstream(model, authority, &target)
    };
    if let Err(refusal) = downstream {
        return ReplacementValidation::Invalid(refusal.message());
    }
    ReplacementValidation::Valid(Box::new(ResolvedReplacement {
        identity: entry.identity.clone(),
        display: entry.display.clone(),
        library: catalog_library(entry),
        target,
        preview,
    }))
}

fn replacement_authority(
    registry: &PropertyEditorSchema,
    model: &Model,
) -> Result<SchematicReplacementAuthority, String> {
    let component_id = model
        .schematic
        .session
        .editor
        .selection
        .single_component()
        .ok_or_else(|| "Select exactly one complete component instance to replace.".to_owned())?;
    let component = model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)
        .ok_or_else(|| "The selected component no longer exists.".to_owned())?;
    if matches!(component.kind, ComponentType::Ground | ComponentType::Port) {
        return Err("Ground and interface-port objects are not replaceable instances.".to_owned());
    }
    let source_spec = authored_source_spec(registry, model, component)?;
    model
        .schematic
        .replacement_authority_with_spec(source_spec)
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
    registry: &PropertyEditorSchema,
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
        instance_catalog(registry, model)
            .into_iter()
            .filter(|entry| entry.is_same_master(component))
            .flat_map(|entry| {
                entry
                    .parameters
                    .into_iter()
                    .map(|parameter| parameter.name().to_owned())
            }),
    );
    parameter_keys.sort_by_key(|name| name.to_ascii_lowercase());
    parameter_keys.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    Ok(spec
        .with_terminals(terminals)
        .with_parameter_keys(parameter_keys))
}

/// What the form says when no master can stand in for the instance.
const NO_SUBSTITUTE: &str =
    "No other ready master keeps every connection of the selected instance.";

/// One master that can stand in for the selected instance, with the
/// replacement it would make.
struct RankedReplacement {
    entry: InstanceCatalogEntry,
    target: SchematicReplacementTargetSpec,
    preview: SchematicReplacementPreview,
}

/// The first of `ranked` whose replacement also passes the downstream
/// checks: the form's opening choice. Without one, why the likeliest
/// candidate was refused, or nothing when no master previews at all.
fn best_replacement(
    model: &Model,
    authority: &SchematicReplacementAuthority,
    ranked: &[RankedReplacement],
) -> Result<ResolvedReplacement, Option<DownstreamRefusal>> {
    let mut first_refusal = None;
    for candidate in ranked {
        match validate_downstream(model, authority, &candidate.target) {
            Ok(()) => {
                return Ok(ResolvedReplacement {
                    identity: candidate.entry.identity.clone(),
                    display: candidate.entry.display.clone(),
                    library: catalog_library(&candidate.entry),
                    target: candidate.target.clone(),
                    preview: candidate.preview.clone(),
                });
            }
            Err(refusal) => {
                first_refusal.get_or_insert(refusal);
            }
        }
    }
    Err(first_refusal)
}

/// Why no other master can stand in for the selected instance, by kind:
/// what a greyed Replace instance row says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoReplacement {
    /// No other master keeps every connection.
    LosesConnections,
    /// Every master that fits leaves the hierarchy unresolved.
    BreaksHierarchy,
    /// Every master that fits makes the netlist fail.
    BreaksNetlist,
}

impl NoReplacement {
    /// The reason as a command's unavailable state completes it.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::LosesConnections => "no other master keeps every connection",
            Self::BreaksHierarchy => "every master that fits leaves the hierarchy unresolved",
            Self::BreaksNetlist => "every master that fits makes the netlist fail",
        }
    }

    /// The reason as a sentence of its own, for a menu row's tooltip.
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::LosesConnections => "No other master keeps every connection",
            Self::BreaksHierarchy => "Every master that fits leaves the hierarchy unresolved",
            Self::BreaksNetlist => "Every master that fits makes the netlist fail",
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
    /// its menu is open, and each answer previews every master and netlists
    /// the likeliest.
    static AVAILABILITY: std::cell::RefCell<Option<(AvailabilityKey, Option<NoReplacement>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Why Replace instance has nothing to offer the selected instance, when
/// [`replace_instance_available`] holds but no master passes the checks the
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
    let refusal = match replacement_authority(registry, model) {
        Err(_) => Some(NoReplacement::LosesConnections),
        Ok(authority) => {
            let ranked = ranked_replacements(registry, model, &authority);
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

/// Every other master the selected instance can be replaced with, the
/// likeliest first: same device prefix, same pin count, most pins and then
/// parameters carried, same library. These are the form's choices.
fn ranked_replacements(
    registry: &PropertyEditorSchema,
    model: &Model,
    authority: &SchematicReplacementAuthority,
) -> Vec<RankedReplacement> {
    let source = authority.source_component();
    let source_library = source
        .library_cell
        .as_ref()
        .map(|binding| binding.library.to_ascii_lowercase());
    let mut candidates = instance_catalog(registry, model)
        .into_iter()
        // A coupling has no pins, so it stands in for nothing.
        .filter(|entry| !entry.terminal_names.is_empty() && !entry.is_same_master(source))
        .filter_map(|entry| {
            let target = entry.target_spec(model).ok()?;
            let preview = model
                .schematic
                .preview_instance_replacement(authority, &target)
                .ok()?;
            let compatibility = &preview.compatibility;
            let same_library = source_library.as_ref().is_some_and(|source_library| {
                entry
                    .template
                    .library_cell
                    .as_ref()
                    .is_some_and(|binding| binding.library.eq_ignore_ascii_case(source_library))
            });
            let rank = (
                usize::from(entry.template.kind.spice_prefix() == source.kind.spice_prefix()),
                usize::from(
                    compatibility.source_terminal_count == compatibility.target_terminal_count,
                ),
                compatibility.mapped_terminal_count,
                compatibility.mapped_parameter_count,
                usize::from(same_library),
            );
            Some((rank, entry, target, preview))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.identity.cmp(&right.1.identity))
    });
    candidates
        .into_iter()
        .map(|(_, entry, target, preview)| RankedReplacement {
            entry,
            target,
            preview,
        })
        .collect()
}

fn validate_downstream(
    model: &Model,
    authority: &SchematicReplacementAuthority,
    target: &SchematicReplacementTargetSpec,
) -> Result<(), DownstreamRefusal> {
    validate_downstream_with(model, |candidate| {
        candidate
            .replace_selected_instance(authority, target)
            .map(drop)
    })
}

/// [`validate_downstream`] for the drawing `replace` makes of a copy of the
/// open one.
fn validate_downstream_with(
    model: &Model,
    replace: impl FnOnce(
        &mut crate::state::SchematicState,
    ) -> Result<(), crate::state::SchematicReplacementError>,
) -> Result<(), DownstreamRefusal> {
    let refused = |kind, message: String| DownstreamRefusal { kind, message };
    let mut candidate = model.schematic.clone();
    replace(&mut candidate)
        .map_err(|error| refused(NoReplacement::LosesConnections, error.to_string()))?;

    let baseline_hierarchy = model.workspace.resolve_hierarchy_with_active(
        &model.library_manager,
        &model.workspace.content.active_view,
        &model.schematic,
    );
    let candidate_hierarchy = model.workspace.resolve_hierarchy_with_active(
        &model.library_manager,
        &model.workspace.content.active_view,
        &candidate,
    );
    let baseline_failures = hierarchy_failures(&baseline_hierarchy);
    let new_failures = hierarchy_failures(&candidate_hierarchy)
        .difference(&baseline_failures)
        .cloned()
        .collect::<Vec<_>>();
    if !new_failures.is_empty() {
        return Err(refused(
            NoReplacement::BreaksHierarchy,
            format!(
                "Replacement introduces unresolved hierarchy: {}.",
                new_failures.join("; ")
            ),
        ));
    }

    let netlist = |schematic| {
        generate_candidate_netlist(model, schematic)
            .map_err(|message| refused(NoReplacement::BreaksNetlist, message))
    };
    let baseline_generation = netlist(&model.schematic)?;
    let candidate_generation = netlist(&candidate)?;
    let baseline_errors = baseline_generation
        .errors
        .into_iter()
        .map(|error| error.trim().to_owned())
        .collect::<HashSet<_>>();
    let new_errors = candidate_generation
        .errors
        .into_iter()
        .filter(|error| !baseline_errors.contains(error.trim()))
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    if !new_errors.is_empty() {
        return Err(refused(
            NoReplacement::BreaksNetlist,
            format!(
                "Replacement is not netlist-compatible: {}",
                new_errors.join(" ")
            ),
        ));
    }
    Ok(())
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
    registry: &PropertyEditorSchema,
    model: &Model,
    source: &SchematicReplacementAuthority,
) -> Result<Vec<SchematicReplacementAuthority>, String> {
    let mut authorities = vec![source.clone()];
    for other in other_instances(model, source.component_id()) {
        let authority = authored_source_spec(registry, model, other).and_then(|spec| {
            model
                .schematic
                .replacement_authority_for(other.id, spec)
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
    use crate::state::{Component, ComponentType};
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
        let authority = replacement_authority(&state.design.property_registry, &state.model)
            .expect("the follower can be reviewed");
        let refused = |kind| {
            matches!(
                state.model.schematic.preview_instance_replacement(
                    &authority,
                    &SchematicReplacementTargetSpec::primitive(kind)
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
        assert!(!replace_instance_available(
            &state.design.property_registry,
            &state.model
        ));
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
            let registry = &state.design.property_registry;
            let authority = replacement_authority(registry, &state.model).expect("a plain part");
            for candidate in ranked_replacements(registry, &state.model, &authority) {
                assert_ne!(candidate.entry.identity, "primitive/coupledinductor");
                if let Err(refusal) =
                    validate_downstream(&state.model, &authority, &candidate.target)
                {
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

    /// One instance of `work/blk`, whose two pins have names no other master
    /// carries, each wired.
    fn wired_unique_block() -> DesignTestHost {
        use crate::state::{Wire, WireConnection};

        let mut state = DesignTestHost::default();
        let binding = add_block(&mut state, "work", &["ZQX1", "ZQX2"]);
        let id = state
            .model
            .schematic
            .add_library_cell_component(Point::new(200, 200), binding);
        for (index, terminal) in ["ZQX1", "ZQX2"].into_iter().enumerate() {
            let wire = 900 + u64::try_from(index).unwrap_or(0);
            let y = 400 + i32::try_from(index).unwrap_or(0) * 40;
            let document = state.model.schematic.document_mut_for_test();
            document
                .wires
                .push(Wire::segment(wire, Point::new(0, y), Point::new(60, y)));
            document
                .connections
                .push(WireConnection::new(wire, 0, id, terminal));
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
        use crate::state::{Wire, WireConnection};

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
            document
                .connections
                .push(WireConnection::new(wire, 0, id, name));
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

    /// Asserts that every wire of the part `id` ends on the pin it is
    /// connected to, and answers the pins that have one.
    fn wired_pins(state: &DesignTestHost, id: u64) -> Vec<String> {
        let document = state.model.schematic.document();
        let part = (document.components.iter())
            .find(|part| part.id == id)
            .expect("the part stays");
        let pins = part.terminal_positions_resolved(None);
        let bound = part.library_cell.as_ref().map(|cell| &cell.terminal_order);
        (document.connections.iter())
            .filter(|connection| connection.component_id == id)
            .map(|connection| {
                let wire = (document.wires.iter())
                    .find(|wire| wire.id == connection.wire_id)
                    .expect("the wire stays");
                let (_, at) = pins
                    .iter()
                    .enumerate()
                    .find(|(index, (name, _))| {
                        *bound.map_or(name, |names| &names[*index]) == connection.terminal_name
                    })
                    .expect("the connection names a pin of the new part")
                    .1;
                assert_eq!(wire.points[connection.point_index], *at);
                connection.terminal_name.clone()
            })
            .collect()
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
        let mut state = wired_unique_block();
        assert!(
            replace_instance_available(&state.design.property_registry, &state.model),
            "other masters exist"
        );
        assert!(
            replacement_authority(&state.design.property_registry, &state.model).is_ok(),
            "the instance itself is a valid source"
        );
        assert_eq!(
            replace_instance_refusal(&state.design.property_registry, &state.model),
            Some(NoReplacement::LosesConnections)
        );
        assert_eq!(
            NoReplacement::LosesConnections.reason(),
            "no other master keeps every connection"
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
        let replacement = state.design.replace_instance.replacement.clone();
        assert_eq!(
            state.design.replace_instance.candidate_libraries.len(),
            state.design.replace_instance.candidates.len(),
            "every pick is listed under its library"
        );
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
        let replacement = state.design.replace_instance.replacement.clone();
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

        assert!(replace_instance_available(
            &state.design.property_registry,
            &state.model
        ));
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
    /// width, and is refused where a wired pin has no counterpart. The other
    /// converter has a different pin count and is still the opening choice.
    #[test]
    fn a_converter_is_offered_where_it_keeps_the_wired_pins() {
        use crate::state::{Wire, WireConnection};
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
                document
                    .connections
                    .push(WireConnection::new(900, 0, id, pin));
            }
            schematic.session.editor.selection.select_only_component(id);
            let registry = &state.design.property_registry;
            let authority =
                replacement_authority(registry, &state.model).expect("a replaceable part");
            let ranked = ranked_replacements(registry, &state.model, &authority);
            let opening = best_replacement(&state.model, &authority, &ranked)
                .ok()
                .map(|best| best.identity);
            let converters = ranked
                .into_iter()
                .map(|ranked| ranked.entry.identity)
                .filter(|identity| identity.starts_with("rspice.converter."))
                .collect::<Vec<_>>();
            (converters, opening)
        };
        let dac = || "rspice.converter.dac".to_owned();
        assert_eq!(offered(None), (vec![dac()], Some(dac())));
        assert_eq!(offered(Some("D9")), (vec![dac()], Some(dac())));
        assert!(offered(Some("IN")).0.is_empty(), "a DAC has no IN");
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
        assert!(replacement_evidence(&validation, None).is_none());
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

    /// The table names what is kept and what is not, and the footer counts
    /// the values that go: a parameter the new part does not have, and the
    /// main value the drawing shows, whether or not it is the one a new part
    /// starts with.
    #[test]
    fn a_value_the_new_part_does_not_keep_is_named_and_counted() {
        for value in ["5", "12"] {
            let mut state = placed_source("legacy_tail=3n");
            state.model.schematic.document_mut_for_test().components[0].value = value.to_owned();
            open_replace_instance_dialog(
                &mut state.design.replace_instance,
                &state.design.property_registry,
                &state.model,
                &mut state.workbench,
            );
            let validation = validate_draft(
                &state.design.replace_instance,
                &state.design.property_registry,
                &state.model,
            );
            assert!(validation.can_commit(), "the fixture can be replaced");
            let main = main_value(
                &state.design.property_registry,
                &state.model.schematic.document().components[0],
            );
            let evidence =
                replacement_evidence(&validation, main).expect("a replacement has a table");
            let outcome = |name: &str| {
                (evidence.lines.iter())
                    .find(|line| line.name == name)
                    .map(|line| (line.kind, line.outcome.as_str()))
            };
            assert_eq!(outcome("legacy_tail"), Some(("Parameter", "Not kept")));
            assert_eq!(outcome("DC voltage"), Some(("Parameter", "Not kept")));
            assert_eq!(evidence.lost_values, 2);
            assert_eq!(outcome("+"), Some(("Pin", "Carried")));
        }
        assert_eq!(lost_values_note(0), None);
        assert_eq!(lost_values_note(1).as_deref(), Some("1 value is not kept."));
        assert_eq!(
            lost_values_note(2).as_deref(),
            Some("2 values are not kept.")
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
