//! One publication boundary for a component name and the live references
//! carried with it, the active test's own names among them. History owns
//! exact affected content, never retained runs.

use super::reference_preparation::{reference_from_key, validate_reference_document};
use super::setup_rename::{RenamedSetup, SetupRename};
use super::*;
use crate::state::workspace::PreparedReferences;
use crate::state::{
    AnnotationState, Component, RenumberPreview, RenumberRequest, SchematicObjectKey,
};

#[derive(Debug, Clone)]
pub struct ComponentRenameRecord {
    pub(super) description: String,
    document: CellViewRef,
    before: BTreeMap<String, SchematicSnapshot>,
    after: BTreeMap<String, SchematicSnapshot>,
    references: ReferenceChanges,
    annotation: Option<AnnotationChange>,
    /// The active test's names the rename carries: its analyses, run-set
    /// targets, initial conditions and node sets.
    setup: Option<SetupRename>,
}

#[derive(Debug, Clone)]
struct AnnotationChange {
    before: AnnotationState,
    after: AnnotationState,
    before_revision: ObjectRevision,
    after_revision: ObjectRevision,
}

/// What a published rename records in the annotation journal.
pub(super) enum RenameJournal<'a> {
    /// Manual renames, each keyed by its cell view: the instance, its old
    /// name and its new one.
    Manual(&'a [(String, u64, String, String)]),
    /// A renumbering, as it was worked out.
    Renumbering {
        preview: &'a RenumberPreview,
        request: &'a RenumberRequest,
    },
}

pub(super) struct PreparedComponentRename {
    record: ComponentRenameRecord,
    references: PreparedReferences,
    annotation: Option<DesignManagementCatalog>,
    setup: Option<RenamedSetup>,
}

impl Model {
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
    /// in the same history entry. Value-only edits keep document-local history.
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
        if candidate.name == expected.name || expected.kind.spice_prefix().is_empty() {
            prepared.commit_local(description);
            self.schematic.session.is_dirty = true;
            return Ok(true);
        }
        let after_design = prepared.into_reference_candidate();
        let mut after_schematic = self.schematic.clone_with_design(after_design);
        after_schematic.session.is_dirty = true;
        let before = self.schematic.clone();
        let key = document.key();
        self.publish_component_renames(
            document,
            BTreeMap::from([(key.clone(), before)]),
            BTreeMap::from([(key.clone(), after_schematic)]),
            RenameJournal::Manual(&[(
                key,
                expected.id,
                expected.name.clone(),
                candidate.name.clone(),
            )]),
            description,
        )
    }

    /// Make the text changes a find and replace listed in `document` as one
    /// step. Instance renames among them go through the rename a manual
    /// Rename makes: the other instances, probes, saved outputs and
    /// configurations that name the instance follow it, in the same step.
    pub fn replace_text_carrying_references(
        &mut self,
        document: &CellViewRef,
        matches: &[rspice_design::schematic::find_replace::FindMatch],
    ) -> Result<usize, String> {
        self.replace_text_across_cell_views(&[(document.clone(), matches.to_vec())])
    }

    /// [`Self::replace_text_carrying_references`] over several cell views
    /// at once, as one project step: one Undo takes back a replacement that
    /// reached every cell view below the design, as it does one that stayed
    /// in the cell view in front.
    pub fn replace_text_across_cell_views(
        &mut self,
        edits: &[(
            CellViewRef,
            Vec<rspice_design::schematic::find_replace::FindMatch>,
        )],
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
        let mut renames = Vec::new();
        let mut changed = 0;
        for (reference, matches) in edits {
            let (key, source) = sources
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&reference.key()))
                .map(|(key, source)| (key.clone(), *source))
                .ok_or_else(|| format!("{} is no longer open.", reference.display_path()))?;
            validate_reference_document(self, &key, source)?;
            let (design, count) = source.design.replaced_text_reference_candidate(matches)?;
            changed += count;
            renames.extend(
                matches
                    .iter()
                    .filter(|found| {
                        found.field
                            == rspice_design::schematic::find_replace::FindField::InstanceName
                    })
                    .map(|found| {
                        (
                            key.clone(),
                            found.object_id,
                            found.before.clone(),
                            found.after.clone(),
                        )
                    }),
            );
            let mut edited = source.with_design(design);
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
        self.publish_component_renames(
            document,
            before,
            after,
            RenameJournal::Manual(&renames),
            "replace",
        )?;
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
        let active = self.workspace.content.active_schematic_reference();
        let sources = self.schematic_reference_sources();
        let mut before = BTreeMap::new();
        let mut after = BTreeMap::new();
        let mut changed = 0;
        for (reference, pairs) in edits {
            let (key, source) = sources
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&reference.key()))
                .map(|(key, source)| (key.clone(), *source))
                .ok_or_else(|| format!("{} is no longer open.", reference.display_path()))?;
            validate_reference_document(self, &key, source)?;
            let (design, count) = source.design.replaced_components_candidate(pairs.clone())?;
            if count == 0 {
                continue;
            }
            changed += count;
            let mut edited = source.with_design(design);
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
        self.publish_component_renames(
            document,
            before,
            after,
            RenameJournal::Manual(&[]),
            description,
        )?;
        Ok(changed)
    }

    /// Publish `after` over `before`, cell view by cell view, as one project
    /// step named for `document`, with every reference that names a renamed
    /// instance carried along and the renames recorded in the annotation
    /// journal as `journal` says.
    pub(super) fn publish_component_renames(
        &mut self,
        document: CellViewRef,
        before: BTreeMap<String, SchematicState>,
        after: BTreeMap<String, SchematicState>,
        journal: RenameJournal<'_>,
        description: &str,
    ) -> Result<bool, String> {
        let transaction = self.prepare_schematic_reference_transaction(before, after)?;
        let setup = SetupRename::new(self, transaction.simulation_paths);
        let renamed_setup = setup
            .as_ref()
            .map(|setup| setup.prepare(self, true, description))
            .transpose()?
            .flatten();
        let annotation_before = self.workspace.content.design_management.annotation();
        let mut annotation_after = annotation_before.clone();
        let mut annotated = false;
        match journal {
            RenameJournal::Manual(renames) => {
                for (key, id, old, new) in renames {
                    annotated |= annotation_after
                        .commit_manual_reference_edit(
                            SchematicObjectKey::new(key, *id).map_err(|error| error.to_string())?,
                            old,
                            new,
                        )
                        .map_err(|error| error.to_string())?
                        .is_some();
                }
            }
            RenameJournal::Renumbering { preview, request } => {
                annotation_after
                    .commit_renumbering(preview, request)
                    .map_err(|error| error.to_string())?;
                annotated = true;
            }
        }
        let annotation = if annotated {
            Some(AnnotationChange {
                before: annotation_before.clone(),
                after: annotation_after,
                before_revision: self.workspace.content.project.revision(),
                after_revision: self
                    .workspace
                    .content
                    .project
                    .revision()
                    .next()
                    .map_err(|error| error.to_string())?,
            })
        } else {
            None
        };
        let record = ComponentRenameRecord {
            description: description.to_owned(),
            document: document.clone(),
            before: capture_schematic_map(transaction.before),
            after: capture_schematic_map(transaction.after),
            references: transaction.references,
            annotation,
            setup,
        };
        let documents = record
            .after
            .keys()
            .map(|key| reference_from_key(key).map(DocumentCompensation::naming))
            .collect::<Result<Vec<_>, _>>()?;
        let prepared = PreparedComponentRename {
            references: transaction.prepared_references,
            annotation: record.prepare_annotation(self, true)?,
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
            && self.annotation.as_ref().is_none_or(|change| {
                state.workspace.content.design_management.annotation()
                    == if forward {
                        &change.before
                    } else {
                        &change.after
                    }
                    && state.workspace.content.project.revision()
                        == if forward {
                            change.before_revision
                        } else {
                            change.after_revision
                        }
            })
    }

    /// Availability checks inspect retained owners; command execution separately
    /// prepares the complete live dependency closure before navigation.
    fn validate_authority(
        &self,
        state: &Model,
        forward: bool,
    ) -> Result<Option<DesignManagementCatalog>, String> {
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
        self.prepare_annotation(state, forward)
    }

    pub(super) fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        self.validate_authority(state, operation != "undone")
            .map(|_| ())
    }

    pub(super) fn prepare(
        &self,
        state: &Model,
        forward: bool,
    ) -> Result<PreparedComponentRename, String> {
        let annotation = self.validate_authority(state, forward)?;
        let history = state.prepare_reference_history(&self.before, &self.after, forward)?;
        let detail = format!(
            "{} the {}.",
            if forward { "Redid" } else { "Undid" },
            self.description
        );
        let setup = self
            .setup
            .as_ref()
            .map(|setup| setup.prepare(state, forward, &detail))
            .transpose()?
            .flatten();
        let record = Self {
            description: self.description.clone(),
            document: self.document.clone(),
            before: history.before,
            after: history.after,
            references: history.changes,
            annotation: self.annotation.clone(),
            setup: self.setup.clone(),
        };
        Ok(PreparedComponentRename {
            annotation,
            references: history.references,
            setup,
            record,
        })
    }

    pub(super) fn reference_schematics(&self) -> &BTreeMap<String, SchematicSnapshot> {
        &self.after
    }

    fn prepare_annotation(
        &self,
        state: &Model,
        forward: bool,
    ) -> Result<Option<DesignManagementCatalog>, String> {
        self.annotation
            .as_ref()
            .map(|change| {
                let current: &DesignManagementCatalog = &state.workspace.content.design_management;
                let mut candidate = current.clone();
                *candidate.annotation_mut() = if forward {
                    &change.after
                } else {
                    &change.before
                }
                .clone();
                // Exercise the same catalog and revision validation as publication
                // before history navigation or any schematic/reference changes.
                let mut prepared = current.clone();
                prepared
                    .publish_reviewed_candidate(current.revision(), candidate)
                    .map_err(|error| error.to_string())?;
                state
                    .workspace
                    .content
                    .project
                    .revision()
                    .next()
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>(prepared)
            })
            .transpose()
    }

    pub(super) fn reanchor_annotation_revision(
        &mut self,
        previous: ObjectRevision,
        replacement: ObjectRevision,
    ) {
        if let Some(change) = &mut self.annotation {
            for revision in [&mut change.before_revision, &mut change.after_revision] {
                if *revision == previous {
                    *revision = replacement;
                }
            }
        }
    }
}

impl PreparedComponentRename {
    pub(super) fn publish(
        mut self,
        state: &mut Model,
        forward: bool,
    ) -> Result<ComponentRenameRecord, String> {
        if let Some(candidate) = self.annotation {
            state
                .workspace
                .content
                .replace_design_management(candidate)
                .map_err(|error| error.to_string())?;
        }
        let record = &mut self.record;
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
        if let Some(change) = &mut record.annotation {
            let restored = if forward {
                &mut change.after_revision
            } else {
                &mut change.before_revision
            };
            let revision = state.workspace.content.project.revision();
            state.reanchor_annotation_history_revision(*restored, revision);
            *restored = revision;
        }
        Ok(self.record)
    }
}
