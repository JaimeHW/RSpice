//! One publication boundary for a component's or a net's name and the live references
//! carried with it, every test's own names among them. History owns
//! exact affected content, never retained runs.

use super::reference_preparation::{reference_from_key, validate_reference_document};
use super::setup_rename::{RenamedSetup, SetupRename};
use super::*;
use crate::product::SimulationPlanId;
use crate::state::Component;
use crate::state::workspace::{PreparedReferences, ReferenceEdit};
use rspice_design::references::DrawingRenames;
use rspice_design::schematic::find_replace::Replacement;

/// Only the drawing edits made in Simulate, by the Monte Carlo table and by
/// the rename of a variable, join the setup's history there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Design,
    Simulate,
}

#[derive(Debug, Clone)]
pub struct ComponentRenameRecord {
    origin: Origin,
    pub(super) description: String,
    document: CellViewRef,
    before: BTreeMap<String, KeptDrawing>,
    after: BTreeMap<String, KeptDrawing>,
    references: ReferenceChanges,
    /// The tests' names the rename carries: each test's analyses, run-set
    /// targets, initial conditions and node sets.
    setup: Option<SetupRename>,
}

pub(super) struct PreparedComponentRename {
    record: ComponentRenameRecord,
    references: PreparedReferences,
    setup: Option<RenamedSetup>,
}

/// What a new name reaches beyond the drawing it is given on, and beyond the
/// labels, ports and taps that say it there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenameReach {
    pub saved_outputs: usize,
    /// Fields of the tests: their analyses and run sets, the voltages a run
    /// starts from, and the safe operating area limits.
    pub test_fields: usize,
    pub probes: usize,
    /// The parts whose expressions read it, each with its cell where that is
    /// not the drawing in front.
    pub parts: Vec<String>,
    pub directives: usize,
}

impl Model {
    /// Make `edit`, which may give nets of the drawing in front another name,
    /// and carry each new name to what reads the net, as a part's is carried:
    /// every test's outputs and fields, the probes, and the expressions and
    /// directives on the sheets. It is one step of the project, which one Undo
    /// takes back. An edit that renames no net is a step of the drawing alone.
    pub fn edit_net_names(
        &mut self,
        description: &str,
        edit: &dyn Fn(&mut SchematicState) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let mut edited = self.schematic.clone();
        Ok(edit(&mut edited)? && self.take_edited(edited, description)?)
    }

    /// Make `edited`, a copy of the drawing in front with an edit made to it,
    /// the drawing. Where the edit gives nets or parts another name it is a
    /// step of the project that carries each new name to what reads it; else
    /// it is a step of the drawing alone.
    pub fn take_edited(
        &mut self,
        mut edited: SchematicState,
        description: &str,
    ) -> Result<bool, String> {
        let renames = self.renames_of(&self.schematic, &edited);
        if !renames.rename_a_net() && !renames.rename_a_part() {
            self.schematic = edited;
            return Ok(true);
        }
        edited.session.is_dirty = true;
        let document = self.workspace.content.active_schematic_reference();
        let key = document.key();
        self.publish_component_renames(
            document,
            BTreeMap::from([(key.clone(), self.schematic.clone())]),
            BTreeMap::from([(key, edited)]),
            description,
        )
    }

    /// What [`Self::edit_net_names`] would carry the new names of `edit` to.
    pub fn net_rename_reach(
        &self,
        edit: &dyn Fn(&mut SchematicState) -> Result<bool, String>,
    ) -> Result<RenameReach, String> {
        let Some((before, after)) = self.net_name_edit(edit)? else {
            return Ok(RenameReach::default());
        };
        let key = self.workspace.content.active_schematic_reference().key();
        let transaction = self.prepare_schematic_reference_transaction(
            BTreeMap::from([(key.clone(), before)]),
            BTreeMap::from([(key, after)]),
            ReferenceEdit::New,
        )?;
        self.reach_of(&transaction)
    }

    /// The drawing in front before and after `edit`, where that gives a net
    /// another name.
    fn net_name_edit(
        &self,
        edit: &dyn Fn(&mut SchematicState) -> Result<bool, String>,
    ) -> Result<Option<(SchematicState, SchematicState)>, String> {
        let before = self.schematic.clone();
        let mut after = before.clone();
        let renames = edit(&mut after)? && self.renames_of(&before, &after).rename_a_net();
        Ok(renames.then_some((before, after)))
    }

    /// What an edit of the drawing in front renames in it.
    pub(super) fn renames_of(
        &self,
        before: &SchematicState,
        after: &SchematicState,
    ) -> DrawingRenames {
        let sheets = self.active_sheet_catalog();
        DrawingRenames::between(before.document(), after.document(), sheets)
    }

    fn reach_of(&self, transaction: &SchematicReferenceTransaction) -> Result<RenameReach, String> {
        let setup = SetupRename::new(self, transaction.simulation_paths.clone())
            .map(|mut setup| setup.prepare(self, true, "rename"))
            .transpose()?
            .flatten();
        let mut reach = RenameReach {
            saved_outputs: transaction.references.output_count(),
            test_fields: setup.map_or(0, |setup| setup.fields),
            ..RenameReach::default()
        };
        for (key, before) in &transaction.before {
            let (before, after) = (before.document(), transaction.after[key].document());
            let parts = before.components.iter().zip(&after.components);
            let readers = parts
                .filter(|(before, after)| {
                    // A port says the name itself.
                    before.kind != crate::state::ComponentType::Port
                        && (before.value != after.value || before.params != after.params)
                })
                .map(|(before, _)| before.name.clone())
                .collect();
            let drawing = reference_from_key(key)?;
            reach
                .parts
                .extend(self.named_from_the_front(&drawing, readers));
            let notes = before.design_notes.iter().zip(&after.design_notes);
            reach.directives += notes.filter(|(before, after)| before != after).count();
            let probes = before.probes.iter().zip(&after.probes);
            reach.probes += probes.filter(|(before, after)| before != after).count();
        }
        Ok(reach)
    }

    pub fn rename_component_transaction(
        &mut self,
        expected: &Component,
        name: String,
    ) -> Result<bool, String> {
        let mut candidate = expected.clone();
        candidate.name = name;
        self.edit_component_transaction(expected, candidate, "rename component and references")
    }

    /// Commit a complete property candidate, carrying any renamed references
    /// in the same history entry: a part's name, and the net a port names.
    /// Value-only edits keep document-local history.
    pub fn edit_component_transaction(
        &mut self,
        expected: &Component,
        candidate: Component,
        description: &str,
    ) -> Result<bool, String> {
        let document = self.workspace.content.active_schematic_reference();
        let writable = self.project_open.is_open() && !document_read_only(self, &document);
        let prepared = self
            .schematic
            .prepare_component_transaction(expected, candidate.clone())?;
        if !prepared.changes_document() {
            return Ok(false);
        }
        if !writable {
            return Err(
                "Component editing requires an open, writable project and document.".to_owned(),
            );
        }
        if prepared.has_pending_operation() {
            return Err(
                "Finish or cancel the active schematic gesture before editing properties."
                    .to_owned(),
            );
        }
        let components = prepared.into_components();
        let names_a_net = expected.kind == crate::state::ComponentType::Port
            && candidate.value.trim() != expected.value.trim();
        if !names_a_net
            && (candidate.name == expected.name || expected.kind.spice_prefix().is_empty())
        {
            self.commit_components(components, description)?;
            return Ok(true);
        }
        let key = document.key();
        let before = self.schematic.clone();
        let mut after_schematic = before.clone();
        let moved = self
            .component_replacement(&key, before.document(), components)
            .apply(&mut after_schematic)
            .map_err(|change| self.redraw_refusal(change))?;
        after_schematic.session.is_dirty = true;
        let published = self.publish_component_renames(
            document,
            BTreeMap::from([(key.clone(), before)]),
            BTreeMap::from([(key, after_schematic)]),
            description,
        )?;
        self.remark_moved_parts(&moved);
        Ok(published)
    }

    /// The names of `parts` of `drawing`, with their cell where that is not
    /// the drawing in front.
    fn named_from_the_front(&self, drawing: &CellViewRef, parts: Vec<String>) -> Vec<String> {
        let front = self.workspace.content.active_schematic_reference();
        if front.key().eq_ignore_ascii_case(&drawing.key()) {
            return parts;
        }
        let parts = parts.into_iter();
        parts
            .map(|part| format!("{part} in {}", drawing.cell))
            .collect()
    }

    /// Make prepared replacements in one or several cell views as one project
    /// step: one Undo takes back a replacement that reached every cell view
    /// below the design, as it does one that stayed in the cell view in
    /// front. Instance renames among them go through the rename a manual
    /// Rename makes: the other instances, probes, saved outputs and
    /// configurations that name the instance follow it, in the same step.
    pub fn replace_text_across_cell_views(
        &mut self,
        edits: &[(CellViewRef, Replacement)],
    ) -> Result<usize, String> {
        let Some((first, _)) = edits.first() else {
            return Ok(0);
        };
        let active = self.workspace.content.active_schematic_reference();
        let document = edits
            .iter()
            .map(|(document, _)| document)
            .find(|document| document.key().eq_ignore_ascii_case(&active.key()))
            .unwrap_or(first)
            .clone();
        let sources = self.schematic_reference_sources();
        let mut before = BTreeMap::new();
        let mut after = BTreeMap::new();
        let mut changed = 0;
        let mut moved = Vec::new();
        for (reference, replacement) in edits {
            let (key, source) = sources
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&reference.key()))
                .map(|(key, source)| (key.clone(), *source))
                .ok_or_else(|| format!("{} is no longer open.", reference.display_path()))?;
            validate_reference_document(self, &key, source)?;
            let (components, values) = replacement.with_values(&source.document().components);
            let mut edited = source.clone_editor();
            let gave_way = self
                .component_replacement(&key, source.document(), components)
                .apply(&mut edited)
                .map_err(|change| Self::redraw_refusal_in(&reference.display_path(), change))?;
            moved.extend(self.named_from_the_front(reference, gave_way));
            changed += values + edited.replace_names(replacement)?;
            edited.session.is_dirty = true;
            before.insert(key.clone(), source.clone_editor());
            after.insert(key, edited);
        }
        drop(sources);
        // The step is named for the cell view as the workspace spells it.
        let document = before
            .keys()
            .find(|key| key.eq_ignore_ascii_case(&document.key()))
            .map_or_else(|| Ok(document.clone()), |key| reference_from_key(key))?;
        self.publish_component_renames(document, before, after, "replace")?;
        self.remark_moved_parts(&moved);
        Ok(changed)
    }

    /// Replace instances in several cell views at once, each by its edited
    /// candidate, as one project step named for the cell view in front: one
    /// Undo takes back an edit that reached the blocks below as it does one
    /// that stayed in front. A candidate keeps its instance's name; a rename
    /// goes through [`Self::edit_component_transaction`]. Every cell view is
    /// checked before anything changes. Returns how many instances changed.
    pub fn replace_components_across_cell_views(
        &mut self,
        edits: &[(CellViewRef, Vec<(Component, Component)>)],
        description: &str,
    ) -> Result<usize, String> {
        self.replace_components_from(edits, description, Origin::Design)
    }

    /// The Monte Carlo table edits drawings, including when every chosen
    /// part is in the front cell. Keep one undo record reachable both from
    /// the table and from Design, without copying the drawings into setup.
    pub fn replace_part_tolerances(
        &mut self,
        edits: &[(CellViewRef, Vec<(Component, Component)>)],
    ) -> Result<usize, String> {
        self.replace_components_from(edits, "Edit part tolerances", Origin::Simulate)
    }

    /// Replace parts as an edit made in Simulate, which Undo takes back there
    /// too, as [`Self::replace_part_tolerances`] does.
    pub(super) fn replace_parts_from_simulate(
        &mut self,
        edits: &[(CellViewRef, Vec<(Component, Component)>)],
        description: &str,
    ) -> Result<usize, String> {
        self.replace_components_from(edits, description, Origin::Simulate)
    }

    /// Whether the project's next step is an edit of the drawings made in
    /// Simulate.
    pub fn next_project_step_is_from_simulate(&self, undo: bool) -> bool {
        let stack = if undo {
            &self.project_design_history.undo
        } else {
            &self.project_design_history.redo
        };
        stack.last().is_some_and(|record| {
            matches!(
                &record.body,
                ProjectDesignBody::ComponentRename(change) if change.origin == Origin::Simulate
            )
        })
    }

    fn replace_components_from(
        &mut self,
        edits: &[(CellViewRef, Vec<(Component, Component)>)],
        description: &str,
        origin: Origin,
    ) -> Result<usize, String> {
        let active = self.workspace.content.active_schematic_reference();
        let sources = self.schematic_reference_sources();
        let mut before = BTreeMap::new();
        let mut after = BTreeMap::new();
        let mut changed = 0;
        let mut moved = Vec::new();
        for (reference, pairs) in edits {
            let (key, source) = sources
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&reference.key()))
                .map(|(key, source)| (key.clone(), *source))
                .ok_or_else(|| format!("{} is no longer open.", reference.display_path()))?;
            validate_reference_document(self, &key, source)?;
            let (components, count) = source.design.replaced_components(pairs.clone())?;
            if count == 0 {
                continue;
            }
            changed += count;
            let mut edited = source.clone_editor();
            let gave_way = self
                .component_replacement(&key, source.document(), components)
                .apply(&mut edited)
                .map_err(|change| Self::redraw_refusal_in(&reference.display_path(), change))?;
            moved.extend(self.named_from_the_front(reference, gave_way));
            edited.session.is_dirty = true;
            before.insert(key.clone(), source.clone_editor());
            after.insert(key, edited);
        }
        drop(sources);
        if changed == 0 {
            return Ok(0);
        }
        let document = before
            .keys()
            .find(|key| key.eq_ignore_ascii_case(&active.key()))
            .or_else(|| before.keys().next())
            .map(|key| reference_from_key(key))
            .transpose()?
            .unwrap_or(active);
        self.publish_component_edits(document, before, after, description, origin)?;
        self.remark_moved_parts(&moved);
        Ok(changed)
    }

    /// Publish `after` over `before`, cell view by cell view, as one project
    /// step named for `document`, with every reference that names a renamed
    /// instance carried along.
    pub(super) fn publish_component_renames(
        &mut self,
        document: CellViewRef,
        before: BTreeMap<String, SchematicState>,
        after: BTreeMap<String, SchematicState>,
        description: &str,
    ) -> Result<bool, String> {
        self.publish_component_edits(document, before, after, description, Origin::Design)
    }

    fn publish_component_edits(
        &mut self,
        document: CellViewRef,
        before: BTreeMap<String, SchematicState>,
        after: BTreeMap<String, SchematicState>,
        description: &str,
        origin: Origin,
    ) -> Result<bool, String> {
        let transaction =
            self.prepare_schematic_reference_transaction(before, after, ReferenceEdit::New)?;
        let mut setup = SetupRename::new(self, transaction.simulation_paths);
        let renamed_setup = setup
            .as_mut()
            .map(|setup| setup.prepare(self, true, description))
            .transpose()?
            .flatten();
        let (before, after) = kept_records::keep_new_drawings(
            &self.project_design_history,
            transaction.before,
            transaction.after,
        );
        let record = ComponentRenameRecord {
            origin,
            description: description.to_owned(),
            document: document.clone(),
            before,
            after,
            references: transaction.references,
            setup,
        };
        let documents = record
            .after
            .keys()
            .map(|key| reference_from_key(key).map(DocumentCompensation::naming))
            .collect::<Result<Vec<_>, _>>()?;
        let prepared = PreparedComponentRename {
            references: transaction.prepared_references,
            setup: renamed_setup,
            record,
        };
        let record = prepared.publish(self, true)?;
        let active = self.workspace.content.active_schematic_reference().key();
        for key in record.after.keys() {
            if key.eq_ignore_ascii_case(&active) {
                self.schematic.clear_schematic_redo();
            } else {
                self.workspace
                    .content
                    .schematic_buffers
                    .get_mut(key)
                    .expect("guarded reference document")
                    .clear_redo();
            }
        }
        self.workspace.save_active_schematic(&self.schematic);
        self.push_project_record(
            RecordHeader::committed(documents, Some(document.clone()), Some(document)),
            ProjectDesignBody::ComponentRename(Box::new(record)),
        );
        Ok(true)
    }
}

impl ComponentRenameRecord {
    pub(super) fn after_design_matches(&self, state: &Model) -> bool {
        self.matches(state, false)
    }
    pub(super) fn before_design_matches(&self, state: &Model) -> bool {
        self.matches(state, true)
    }

    fn matches(&self, state: &Model, forward: bool) -> bool {
        let expected = if forward { &self.before } else { &self.after };
        schematic_map_matches(state, expected)
            && self.references.matches(&state.workspace.content, forward)
    }

    /// Availability checks inspect retained owners; command execution separately
    /// prepares the complete live dependency closure before navigation.
    fn validate_authority(&self, state: &Model, forward: bool) -> Result<(), String> {
        if !state.project_open.is_open() || document_read_only(state, &self.document) {
            return Err(
                "Component rename requires an open, writable project and document.".to_owned(),
            );
        }
        if !self.matches(state, forward) {
            return Err(
                "Component rename cannot be applied because its document or references changed."
                    .to_owned(),
            );
        }
        for key in self.before.keys() {
            let reference = reference_from_key(key)?;
            let source = schematic_for_reference(state, &reference)
                .ok_or_else(|| format!("Reference document '{key}' is unavailable."))?;
            validate_reference_document(state, key, source)?;
        }
        self.references.prepare(&state.workspace.content, forward)?;
        Ok(())
    }

    pub(super) fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        self.validate_authority(state, operation != "undone")
    }

    pub(super) fn prepare(
        &self,
        state: &Model,
        forward: bool,
    ) -> Result<PreparedComponentRename, String> {
        self.validate_authority(state, forward)?;
        let history = state.prepare_reference_history(&self.before, &self.after, forward)?;
        let detail = format!(
            "{} the {}.",
            if forward { "Redid" } else { "Undid" },
            self.description
        );
        let mut names = self.setup.clone();
        let setup = names
            .as_mut()
            .map(|setup| setup.prepare(state, forward, &detail))
            .transpose()?
            .flatten();
        let record = Self {
            origin: self.origin,
            description: self.description.clone(),
            document: self.document.clone(),
            before: history.before,
            after: history.after,
            references: history.changes,
            setup: names,
        };
        Ok(PreparedComponentRename {
            references: history.references,
            setup,
            record,
        })
    }

    pub(super) fn reference_schematics(&self) -> &BTreeMap<String, KeptDrawing> {
        &self.after
    }

    pub(super) fn drawings(&self) -> [&BTreeMap<String, KeptDrawing>; 2] {
        [&self.before, &self.after]
    }

    /// About what the step holds in memory beside its drawings.
    pub(super) fn rest_bytes(&self) -> usize {
        spelled_bytes(&self.references) + spelled_bytes(&self.setup)
    }

    /// Whether undoing or redoing the rename takes `test` back to the setup
    /// that `revision` first held.
    pub(super) fn leads_back_to(&self, test: SimulationPlanId, revision: ObjectRevision) -> bool {
        self.setup
            .as_ref()
            .is_some_and(|setup| setup.leads_back_to(test, revision))
    }
}

impl PreparedComponentRename {
    pub(super) fn publish(
        self,
        state: &mut Model,
        forward: bool,
    ) -> Result<ComponentRenameRecord, String> {
        let record = &self.record;
        apply_schematic_map(
            state,
            if forward {
                &record.after
            } else {
                &record.before
            },
            true,
        )?;
        self.references.publish(&mut state.workspace.content);
        if let Some(setup) = self.setup {
            setup.adopt(state);
        }
        state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
        state.netlist_artifacts.current_generation_input_digest = None;
        Ok(self.record)
    }
}
