//! Prepared complete-object edits applied through the live document owner.
use super::super::{
    array::{ArrayObjectIds, SchematicArrayError, SchematicArrayImpact, SchematicArrayPlan},
    array_edit::{ArrayEdit, ArraySelection},
    clipboard::ClipboardData,
    clipboard_edit::{ClipboardPaste, PastedObjects},
    component::{Component, LibraryCellInstance},
    deletion::{DeletionSelection, ObjectDeletion},
    find_replace::Replacement,
    interface_repair::ReboundInstance,
    replacement::{
        SchematicReplacementAuthority, SchematicReplacementError, SchematicReplacementImpact,
        SchematicReplacementTargetSpec,
    },
    replacement_edit::{InstanceReplacement, ReplacementContext},
    replacement_wires::nets_are_kept,
};
use super::{DocumentEdit, Schematic};
use crate::resolved_symbol::ResolvedCellSymbol;
use rspice_design_model::{Point, design_management::SheetId};
use std::collections::HashSet;

impl Schematic {
    /// Paste `clipboard` at `pos` as one undo step. `hidden` names the cell
    /// view's other sheets' objects: a pasted dot goes only where the open
    /// sheet's wires meet, while fresh reference names avoid every sheet's.
    pub fn paste_at(
        &mut self,
        clipboard: &ClipboardData,
        pos: Point,
        hidden: impl Fn(u64) -> bool,
    ) -> Result<Option<DocumentEdit<PastedObjects<'_>>>, String> {
        let state = self.name_current();
        let Some(paste) = ClipboardPaste::prepare(
            &mut self.document,
            &mut self.identity,
            clipboard,
            pos,
            hidden,
        )?
        else {
            return Ok(None);
        };
        self.history.begin(paste.document(), Some(state), "paste");
        let pasted = paste.commit();
        if pasted.has_content() {
            self.topology_version = self.topology_version.wrapping_add(pasted.topology_changes);
        }
        let closing = self.history.closing_state();
        let committed = self.history.end(pasted.document());
        if committed {
            self.content_version = self.content_version.wrapping_add(1);
        }
        if closing.is_some() {
            // The pasted objects hold the document, so the stamp they leave
            // cannot be read: the content stands unnamed.
            self.position = super::Position::UNNAMED;
        }
        Ok(Some(DocumentEdit {
            value: pasted,
            committed,
        }))
    }

    /// Make a prepared replacement of values and net names, as one undo step.
    /// Returns how many texts changed. One that renames instances goes
    /// through [`Self::replaced_text_reference_candidate`].
    pub fn replace_text(&mut self, replacement: &Replacement) -> DocumentEdit<usize> {
        let state = self.name_current();
        self.history.begin(&self.document, Some(state), "replace");
        let changed = replacement.apply_values_and_nets(&mut self.document);
        if replacement.renames_nets() {
            self.invalidate_topology();
        }
        DocumentEdit {
            value: changed,
            committed: self.end_operation(),
        }
    }

    pub fn delete_objects(
        &mut self,
        selection: DeletionSelection<'_, impl Iterator<Item = Point> + Clone>,
    ) -> Option<DocumentEdit<()>> {
        let state = self.name_current();
        let deletion = ObjectDeletion::prepare(&mut self.document, selection)?;
        self.history
            .begin(deletion.document(), Some(state), "delete selection");
        let removes_electrical_object = deletion.commit();
        if removes_electrical_object {
            self.invalidate_topology();
        }
        Some(DocumentEdit {
            value: (),
            committed: self.end_operation(),
        })
    }

    /// This schematic with `clipboard` pasted at `pos`, as a candidate
    /// another step publishes: a sheet duplicated with its drawing. Nothing
    /// goes on this schematic's own undo history. `hidden` names the
    /// objects the paste's dots must not join, as [`Self::paste_at`] takes
    /// it. `None` when the clipboard pastes nothing.
    pub fn pasted_candidate(
        &self,
        clipboard: &ClipboardData,
        pos: Point,
        hidden: impl Fn(u64) -> bool,
    ) -> Result<Option<Self>, String> {
        let mut candidate = self.clone();
        let Some(paste) = ClipboardPaste::prepare(
            &mut candidate.document,
            &mut candidate.identity,
            clipboard,
            pos,
            hidden,
        )?
        else {
            return Ok(None);
        };
        let pasted = paste.commit();
        if !pasted.has_content() {
            return Ok(None);
        }
        let topology_changes = pasted.topology_changes;
        candidate.topology_version = candidate.topology_version.wrapping_add(topology_changes);
        candidate.content_version = candidate.content_version.wrapping_add(1);
        Ok(Some(candidate))
    }

    /// This schematic without the complete objects `ids` names, and the
    /// markers that hang on them, as a candidate another step publishes: a
    /// sheet deleted with what it holds. Nothing goes on this schematic's own
    /// undo history. `None` when none of them is in the document.
    pub fn without_objects_candidate(&self, ids: &HashSet<u64>) -> Option<Self> {
        let junctions = self
            .document
            .junctions
            .iter()
            .filter(|junction| ids.contains(&junction.id))
            .map(|junction| junction.pos)
            .collect::<Vec<_>>();
        let mut candidate = self.clone();
        let deletion = ObjectDeletion::prepare(
            &mut candidate.document,
            DeletionSelection {
                components: ids,
                wires: ids,
                junctions: junctions.iter().copied(),
                net_labels: ids,
                buses: ids,
                bus_taps: ids,
                design_notes: ids,
                documentation_shapes: ids,
                probes: ids,
            },
        )?;
        deletion.commit();
        candidate.invalidate_topology();
        Some(candidate)
    }

    pub fn array_selection_resolved(
        &mut self,
        selection: ArraySelection<'_, impl Iterator<Item = Point> + Clone>,
        plan: &SchematicArrayPlan,
        terminal_points_for: impl FnMut(&Component) -> Vec<(String, Point)>,
        component_bounds_for: impl FnMut(&Component) -> (i32, i32, i32, i32),
    ) -> Result<DocumentEdit<(SchematicArrayImpact, ArrayObjectIds)>, SchematicArrayError> {
        let state = self.name_current();
        let array = ArrayEdit::prepare(
            &mut self.document,
            &mut self.identity,
            selection,
            plan,
            terminal_points_for,
            component_bounds_for,
        )?;
        let impact = array.impact();
        self.history
            .begin(array.document(), Some(state), "create array");
        let objects = array.commit();
        if impact.electrical {
            self.invalidate_topology();
        }
        Ok(DocumentEdit {
            value: (impact, objects),
            committed: self.end_operation(),
        })
    }

    /// Re-draws the parts `in_scope` accepts with what `swap` answers for
    /// them, as one undo step, and counts them.
    pub fn swap_part_symbols(
        &mut self,
        in_scope: impl Fn(u64) -> bool,
        swap: impl Fn(&Component) -> Option<Component>,
    ) -> DocumentEdit<usize> {
        let swapped = self
            .document
            .components
            .iter()
            .enumerate()
            .filter(|(_, component)| in_scope(component.id))
            .filter_map(|(index, component)| Some((index, swap(component)?)))
            .collect::<Vec<_>>();
        if swapped.is_empty() {
            return DocumentEdit {
                value: 0,
                committed: false,
            };
        }
        let count = swapped.len();
        let state = self.name_current();
        self.history
            .begin(&self.document, Some(state), "swap to RSpice symbols");
        for (index, component) in swapped {
            self.document.components[index] = component;
        }
        DocumentEdit {
            value: count,
            committed: self.end_operation(),
        }
    }

    /// [`Self::replace_instances`] for the one part `authority` names, which
    /// has to be the one selected.
    pub fn replace_instance(
        &mut self,
        selected_component: Option<u64>,
        authority: &SchematicReplacementAuthority,
        target: &SchematicReplacementTargetSpec,
        sheet: &dyn Fn(u64) -> Option<SheetId>,
        resolve: &dyn Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    ) -> Result<DocumentEdit<SchematicReplacementImpact>, SchematicReplacementError> {
        if selected_component != Some(authority.component_id()) {
            return Err(SchematicReplacementError::StaleAuthority);
        }
        let edit =
            self.replace_instances(&[(authority.clone(), target.clone())], sheet, resolve)?;
        Ok(DocumentEdit {
            value: edit.value[0],
            committed: edit.committed,
        })
    }

    /// Replace each instance of `parts` with the part given beside it, as one
    /// undo step. Each replacement is validated against what the ones before it
    /// left, exactly as one replacement is, and the first refusal leaves the
    /// drawing as it was: a set replaced in part would be one no review saw.
    /// One that changes what is connected to what, with each cell's symbol as
    /// `resolve` draws it, is refused as well.
    ///
    /// `sheet` says which sheet an object stands on. The sheets share their
    /// coordinates, so each part is replaced with the other sheets' objects
    /// out of reach.
    pub fn replace_instances(
        &mut self,
        parts: &[(
            SchematicReplacementAuthority,
            SchematicReplacementTargetSpec,
        )],
        sheet: &dyn Fn(u64) -> Option<SheetId>,
        resolve: &dyn Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    ) -> Result<DocumentEdit<Vec<SchematicReplacementImpact>>, SchematicReplacementError> {
        if parts.is_empty() {
            return Err(SchematicReplacementError::NoChanges);
        }
        let mut sheets = Vec::new();
        for (authority, _) in parts {
            let stands_on = sheet(authority.component_id());
            if !sheets.contains(&stands_on) {
                sheets.push(stands_on);
            }
        }
        let mut candidate = Self::from_document((*self.document).clone());
        let mut impacts = Vec::with_capacity(parts.len());
        let mut counters = Vec::new();
        for stands_on in sheets {
            let hidden = candidate.take_hidden_wire_topology(|id| sheet(id) != stands_on);
            let names_elsewhere = hidden.part_names();
            let before = candidate.document.clone();
            let mut replaced = Vec::new();
            for (index, (authority, target)) in parts.iter().enumerate() {
                if sheet(authority.component_id()) != stands_on {
                    continue;
                }
                let context = ReplacementContext {
                    selected_component: Some(authority.component_id()),
                    topology_version: self.topology_version,
                    names_elsewhere: &names_elsewhere,
                };
                let document = &mut candidate.document;
                let replacement =
                    InstanceReplacement::prepare(document, context, authority, target)?;
                impacts.push((index, replacement.impact()));
                replaced.push(replacement.moved_pins());
                counters.extend(replacement.reference_counter());
                replacement.commit();
            }
            if !nets_are_kept(&before, &candidate.document, &replaced, resolve) {
                let mut parts = parts.iter().map(|(authority, _)| authority);
                let first = parts.find(|part| sheet(part.component_id()) == stands_on);
                return Err(SchematicReplacementError::ChangesConnections {
                    reference: first
                        .map(|part| part.source_component().name.clone())
                        .unwrap_or_default(),
                });
            }
            hidden.restore(&mut candidate);
        }
        impacts.sort_by_key(|(index, _)| *index);
        let state = self.name_current();
        let step = if parts.len() == 1 {
            "replace instance"
        } else {
            "replace instances"
        };
        self.history.begin(&self.document, Some(state), step);
        *self.document = candidate.into_document();
        for (prefix, number) in counters {
            self.identity.record_component_number(prefix, number);
        }
        self.invalidate_topology();
        Ok(DocumentEdit {
            value: impacts.into_iter().map(|(_, impact)| impact).collect(),
            committed: self.end_operation(),
        })
    }

    /// Put `instance` in the place of the part with its id.
    pub fn put_instance(&mut self, instance: &Component) {
        let part = (self.document.components.iter_mut()).find(|part| part.id == instance.id);
        if let Some(part) = part {
            part.clone_from(instance);
        }
        self.invalidate_topology();
    }

    /// Drop the record of each wire end on a pin the rebound instance no
    /// longer has.
    pub fn drop_connections_to_lost_pins(&mut self, rebound: &ReboundInstance) {
        let kept = |name: &str| {
            let mut pins = rebound.pins.iter();
            pins.any(|(pin, _)| pin.eq_ignore_ascii_case(name))
        };
        self.document.connections.retain(|connection| {
            connection.component_id != rebound.instance.id || kept(&connection.terminal_name)
        });
    }
}
