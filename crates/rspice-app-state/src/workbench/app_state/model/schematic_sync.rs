//! The sync of the open schematic into the project: the drawing the editor
//! holds is written back to its cell view's buffer, its sheet catalog and its
//! generated symbol view. A frame runs it when anything it writes has moved,
//! and every operation that must read the project as the open schematic
//! edits it runs it, whichever feature asks.

use super::{Model, UnfollowedParts};
use crate::state::{
    CellViewRef, PortSpec, SchematicSnapshot, SchematicState, SheetMembership, SymbolChange,
    SymbolDocument, UndoSequence, View, ViewType, join_undo_step, master_interface_of,
};
use crate::workbench::app_state::design_history::{
    DesignManagementHistoryEntry, schematic_for_reference,
};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::symbol::edit::places_symbol;
use rspice_design::symbol::generated::{
    GENERATED_SYMBOL_VIEW, is_generated_symbol, pins_keeping_sides,
    store_generated_interface_symbol, store_generated_symbol,
};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;
use std::collections::BTreeMap;

type NamedPorts = Vec<(u64, String)>;

/// Failures of the per-frame drawing sync that the Console already holds.
///
/// The drawing is synced every frame, so a failure that stands is recorded
/// when it first appears or changes, not sixty times a second.
#[derive(Debug, Clone, Default)]
pub struct SyncFailures {
    pub(crate) sheet_membership: Option<String>,
    pub(crate) generated_symbol: Option<String>,
}

impl SyncFailures {
    /// Note `failure` in `slot`, answering whether it is new and so is to be
    /// recorded. `None` clears the slot, so the same failure returning later
    /// is recorded again.
    pub(crate) fn observe(slot: &mut Option<String>, failure: Option<&str>) -> bool {
        if slot.as_deref() == failure {
            return false;
        }
        *slot = failure.map(str::to_owned);
        failure.is_some()
    }
}

/// Where Undo holds what a change of a cell's symbol does to a sheet that
/// places the cell.
#[derive(Debug, Clone, Copy)]
pub enum SheetSteps {
    /// In a step of the sheet's own.
    Own,
    /// In a step of the sheet's that joins the edit at this place in the
    /// undo order, so one Undo anywhere takes all of it back.
    Joined(UndoSequence),
    /// In the project's step now being made, which holds the sheet.
    Project,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many times this thread has copied the editor's drawing into the
    /// project, a gesture's runtime copy for another window included.
    pub static DRAWING_WRITES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What the drawing sync last left, by frame or by command: the stamps of
/// the editor's drawing, the workspace, the library catalog and the
/// libraries it references, and the editor's unsaved, read-only and file
/// marks, which a projection reads from the buffer. While all stand, the
/// buffer already holds the drawing, and its sheets, bindings and generated
/// symbol already follow it. Runtime only.
#[derive(Debug, Clone, Default)]
pub struct FrameSync(Option<FrameSyncKey>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameSyncKey {
    stamps: [u64; 4],
    dirty: bool,
    read_only: bool,
    current_file: Option<std::path::PathBuf>,
}

/// Whether a view of this type is edited as a schematic drawing.
fn is_schematic_like(view_type: ViewType) -> bool {
    matches!(view_type, ViewType::Schematic | ViewType::Testbench)
}

impl Model {
    /// [`Self::sync_active_schematic_to_workspace`] for a frame: nothing is
    /// written, and the drawing is not copied, while the drawing, the
    /// workspace and the libraries stand as the last sync left them and no
    /// annotation recovery waits, or while a gesture edits the drawing. The
    /// gesture's drawing is written once, when it ends; until then the
    /// buffer keeps the drawing as it stood before the gesture, which only
    /// another window would read, and another window's projection writes
    /// the gesture for itself.
    #[must_use]
    pub fn sync_active_schematic_for_frame(&mut self) -> Option<String> {
        if self.frame_sync_stands() {
            return None;
        }
        if self.schematic.has_pending_operation()
            && self
                .workspace
                .content
                .active_view_type()
                .is_some_and(is_schematic_like)
        {
            return None;
        }
        self.sync_active_schematic_to_workspace()
    }

    /// Mark the drawing in front unsaved or not, as the project reads it
    /// from where the drawing stands in its history: an undo back to where
    /// the save left it clears the mark its edit set. The editor's mark, its
    /// buffer's and its tab's move together. None is content, so a sync that
    /// stood for the drawing still stands, and the drawing is not written
    /// again for its mark.
    pub fn mark_active_drawing(&mut self, dirty: bool) {
        if !self
            .workspace
            .content
            .active_view_type()
            .is_some_and(is_schematic_like)
            || self.schematic.session.is_dirty == dirty
        {
            return;
        }
        let stood = self.frame_sync_stands();
        self.schematic.session.is_dirty = dirty;
        self.workspace.mark_active_drawing(dirty);
        if stood && let Some(key) = &mut self.frame_sync.0 {
            key.dirty = dirty;
        }
    }

    /// Remember what the sync just left, so that the frames after it pass it
    /// by until something it writes moves.
    fn record_frame_sync(&mut self) {
        let session = &self.schematic.session;
        self.frame_sync.0 = Some(FrameSyncKey {
            stamps: self.frame_sync_stamps(),
            dirty: session.is_dirty,
            read_only: session.read_only,
            current_file: session.current_file.clone(),
        });
    }

    fn frame_sync_stands(&self) -> bool {
        let session = &self.schematic.session;
        self.frame_sync.0.as_ref().is_some_and(|key| {
            key.stamps == self.frame_sync_stamps()
                && key.dirty == session.is_dirty
                && key.read_only == session.read_only
                && key.current_file == session.current_file
        })
    }

    fn frame_sync_stamps(&self) -> [u64; 4] {
        [
            self.schematic.content_stamp(),
            self.workspace.content.stamp(),
            self.library_manager.content_stamp(),
            self.library_manager.references_stamp(),
        ]
    }

    /// Write the open schematic back to the project.
    ///
    /// Answers the prompt the sync has for the reader, if it has one: a
    /// cross-sheet connection dropped with the objects it anchored to is
    /// stated on the status bar, which the caller owns. The frame after a
    /// sync does not write the drawing again unless something moved.
    #[must_use]
    pub fn sync_active_schematic_to_workspace(&mut self) -> Option<String> {
        let mut prompt = None;
        if self
            .workspace
            .content
            .active_view_type()
            .is_some_and(is_schematic_like)
        {
            let active = self.workspace.content.active_schematic_reference();
            if self.schematic.has_pending_operation() {
                // Window projection may retain a live gesture in a runtime
                // buffer; it must not publish symbols or sheet transactions.
                #[cfg(any(test, feature = "test-support"))]
                DRAWING_WRITES.with(|count| count.set(count.get() + 1));
                self.workspace
                    .insert_active_editor(active.key(), self.schematic.clone());
                return None;
            }
            prompt = self.reconcile_active_sheet_membership(&active);
            // Nothing may be written back to the workspace still claiming a
            // master's netlist identity after that master is gone — including
            // a placement an undo has just restored, which is otherwise the
            // one way a deleted cell comes back looking resolved.
            self.schematic
                .revalidate_instance_bindings(&self.library_manager);
            #[cfg(any(test, feature = "test-support"))]
            DRAWING_WRITES.with(|count| count.set(count.get() + 1));
            self.workspace.save_active_schematic(&self.schematic);
        }
        if self
            .workspace
            .content
            .active_view_type()
            .is_some_and(is_schematic_like)
        {
            prompt = prompt.or(self.sync_generated_symbol_view());
            self.sheets_in_step.clear();
        }
        self.record_frame_sync();
        prompt
    }

    /// Bring the active cell view's sheet catalog back into step with its
    /// drawing, and state in the project history anything the drawing cannot
    /// put back on its own.
    ///
    /// Membership travels through the schematic step that is being synced: an
    /// object an undo has just restored returns to the sheet it was drawn on.
    /// A cross-sheet port contract cannot travel that way — nothing in the
    /// drawing holds it — so losing one is a project transaction of its own,
    /// which restores both the contract and the anchors it names. Answers the
    /// prompt that says so.
    fn reconcile_active_sheet_membership(&mut self, active: &CellViewRef) -> Option<String> {
        #[cfg(test)]
        rspice_design_model::work_tally::record(|work| work.sheet_reconciliations += 1);
        let recorded = self.schematic.take_restored_sheet_assignments();
        // Only a cell view that already holds contracts can lose one, and only
        // that case needs the retained before-state. Every other document
        // synchronizes without copying its design authority.
        let before = self
            .workspace
            .content
            .design_management
            .sheet_catalog(&active.key())
            .is_some_and(|catalog| !catalog.cross_sheet_ports().is_empty())
            .then(|| {
                (
                    (*self.workspace.content.design_management).clone(),
                    self.workspace
                        .clone_schematic_editor(&active.key())
                        .unwrap_or_else(|| self.schematic.clone()),
                )
            });
        // Worked out on the project as it stands, and written only when it
        // changes: an idle frame leaves the project untouched.
        let assigned = self
            .workspace
            .content
            .stage_unowned_objects_for_active_sheet(active, &self.schematic, &recorded)
            .and_then(|staged| {
                staged
                    .map(|staged| self.workspace.content.publish_sheet_membership(staged))
                    .transpose()
            });
        // Recorded once while it stands, the way annotation recovery is: this
        // runs on every frame's sync.
        let failure = assigned
            .as_ref()
            .err()
            .map(|error| format!("Sheet membership could not be updated: {error}"));
        if SyncFailures::observe(
            &mut self.recorded_sync_failures.sheet_membership,
            failure.as_deref(),
        ) && let Some(failure) = failure
        {
            self.report_warning("Sheet not updated", failure);
        }
        let Ok(receipt) = assigned else {
            return None;
        };
        let assignments = self
            .workspace
            .content
            .design_management
            .sheet_catalog(&active.key())
            .map(|catalog| catalog.object_assignments().clone())
            .unwrap_or_default();
        self.schematic.set_live_sheet_assignments(assignments);
        // A dropped contract is a step of its own; anything else membership
        // published is bookkeeping no step records.
        let removed_ports = receipt.map_or(0, |receipt| receipt.removed_cross_sheet_ports);
        let (before, before_schematic) = before.filter(|_| removed_ports > 0)?;
        let after = (*self.workspace.content.design_management).clone();
        self.record_design_management_transaction(DesignManagementHistoryEntry {
            description: "drop cross-sheet connections whose anchors were deleted".to_owned(),
            owner: active.clone(),
            before,
            after,
            before_schematics: BTreeMap::from([(active.key(), before_schematic)]),
            after_schematics: BTreeMap::from([(active.key(), self.schematic.clone())]),
            references: Default::default(),
        });
        let subject = if removed_ports == 1 {
            "connection"
        } else {
            "connections"
        };
        Some(format!(
            "Undo restores {removed_ports} cross-sheet {subject} dropped with the objects they \
             anchor to."
        ))
    }

    /// Keep the active cell's generated "symbol" view in step with its
    /// schematic interface — created when ports exist and refreshed when they
    /// change. A refresh adds the pins of new ports and drops those of ports
    /// that went; every pin that stays keeps its side, so an unchanged
    /// interface rewrites nothing. A hand-authored symbol view (no
    /// `generated` marker) is never touched: the user owns it, and neither
    /// is anything in a read-only library.
    ///
    /// No view goes by itself. When the last port goes the symbol stays as it
    /// was drawn: its pins are then the ones the pin checks report as not in
    /// the schematic, and a port that comes back is drawn into it again.
    ///
    /// Answers the status line's notice when a port change leaves a
    /// hand-drawn symbol behind.
    fn sync_generated_symbol_view(&mut self) -> Option<String> {
        let reference = self.workspace.content.active_view.clone();
        if !reference.view.eq_ignore_ascii_case("schematic") {
            return None;
        }
        let library = self.library_manager.get_library(&reference.library)?;
        let cell = library.get_cell(&reference.cell)?;
        if library.read_only {
            return None;
        }
        let existing_symbol = cell.get_view(GENERATED_SYMBOL_VIEW).cloned();
        let ports = self.schematic.interface_ports();

        if ports.is_empty() {
            return None;
        }

        let key = reference.key();
        let mut notice = None;
        let symbol_error = match existing_symbol {
            Some(view) if is_generated_symbol(&view) => {
                let named = named_ports(self.schematic.document());
                let drawn_for = self.generated_symbol_ports.get(&key).cloned();
                match self.redraw_generated_symbol(&reference, &ports, named.clone()) {
                    Err(error) => Some(error),
                    Ok(redrawn) => {
                        if let Some((drawn, redrawn)) = redrawn {
                            let renames = drawn_for
                                .map(|drawn_for| renamed_ports(&drawn_for, &named))
                                .unwrap_or_default();
                            let symbol = CellViewRef::new(
                                &reference.library,
                                &reference.cell,
                                GENERATED_SYMBOL_VIEW,
                            );
                            // A port just added, removed or renamed here is
                            // one step with what it does to the sheets
                            // placing the cell; one an undo or redo of this
                            // sheet brought back is already theirs.
                            let history = self.schematic.history();
                            let steps = history
                                .undo_sequence()
                                .filter(|_| history.redo_sequence().is_none())
                                .map_or(SheetSteps::Own, SheetSteps::Joined);
                            self.carry_placed_instances(
                                &symbol,
                                Some(&drawn),
                                Some(&redrawn),
                                &renames,
                                steps,
                            );
                        }
                        None
                    }
                }
            }
            // A hand-drawn symbol is the author's: it is left alone, and a
            // port change it no longer matches is said.
            Some(view) => {
                notice = self.hand_drawn_symbol_notice(&key, &reference.cell, &view, &ports);
                None
            }
            None => {
                let named = named_ports(self.schematic.document());
                self.add_generated_symbol(&reference, &ports, named).err()
            }
        };
        if SyncFailures::observe(
            &mut self.recorded_sync_failures.generated_symbol,
            symbol_error.as_deref(),
        ) && let Some(error) = symbol_error
        {
            self.report_warning("Symbol not generated", error);
        }
        notice
    }

    /// Draw the generated symbol of `schematic`'s cell for the `ports` that
    /// drawing declares, `named` by the objects declaring them. Returns the
    /// symbol as it was and as it is, where it changed; a cell without a
    /// generated symbol, or in a read-only library, is left alone.
    pub(crate) fn redraw_generated_symbol(
        &mut self,
        schematic: &CellViewRef,
        ports: &[PortSpec],
        named: NamedPorts,
    ) -> Result<Option<(SymbolDocument, SymbolDocument)>, String> {
        let key = schematic.key();
        let view = self
            .library_manager
            .get_library(&schematic.library)
            .filter(|library| !library.read_only)
            .and_then(|library| library.get_cell(&schematic.cell))
            .and_then(|cell| cell.get_view(GENERATED_SYMBOL_VIEW))
            .filter(|view| is_generated_symbol(view));
        let Some(mut view) = view.cloned() else {
            return Ok(None);
        };
        let before = view.metadata.clone();
        let drawn = SymbolDocument::load_from_view(&view).ok();
        let pins = drawn
            .as_ref()
            .map(|drawn| pins_keeping_sides(ports, drawn))
            .unwrap_or_default();
        store_generated_interface_symbol(&mut view, ports, &pins, |_| None)
            .map_err(|error| format!("Generated symbol could not be refreshed: {error}"))?;
        if view.metadata == before {
            self.generated_symbol_ports.entry(key).or_insert(named);
            return Ok(None);
        }
        let redrawn = SymbolDocument::load_from_view(&view).ok();
        let Some(mut library) = self.library_manager.edit_library(&schematic.library) else {
            return Ok(None);
        };
        library.replace_view_metadata(&schematic.cell, GENERATED_SYMBOL_VIEW, view.metadata);
        self.generated_symbol_ports.insert(key, named);
        Ok(drawn.zip(redrawn))
    }

    /// The ports the schematic `reference` names declares, and the objects
    /// declaring them; `None` where it declares none.
    pub(crate) fn declared_ports(
        &self,
        reference: &CellViewRef,
    ) -> Option<(Vec<PortSpec>, NamedPorts)> {
        let drawing = schematic_for_reference(self, reference)?;
        let document = drawing.document();
        let ports = document.interface_ports();
        (!ports.is_empty()).then(|| (ports, named_ports(document)))
    }

    /// Give the cell of `schematic`, which has no symbol, the one generated
    /// from the `ports` that drawing declares, `named` by the objects
    /// declaring them.
    pub(super) fn add_generated_symbol(
        &mut self,
        schematic: &CellViewRef,
        ports: &[PortSpec],
        named: NamedPorts,
    ) -> Result<(), String> {
        let mut view = View::new(GENERATED_SYMBOL_VIEW, ViewType::Symbol);
        store_generated_symbol(&mut view, ports, |_| None)
            .map_err(|error| format!("Generated symbol could not be created: {error}"))?;
        if let Some(mut library) = self.library_manager.edit_library(&schematic.library) {
            library.add_view(&schematic.cell, view);
        }
        self.generated_symbol_ports.insert(schematic.key(), named);
        Ok(())
    }

    /// What the status line says when a port added, removed or renamed
    /// leaves the hand-drawn symbol beside the schematic behind: which ports
    /// it has no pin for and which of its pins no port names, and the step
    /// that brings it up to date. Nothing on the first sight of a drawing,
    /// which is not a change made to it, nor while the ports stand still.
    fn hand_drawn_symbol_notice(
        &mut self,
        key: &str,
        cell: &str,
        view: &View,
        ports: &[crate::state::PortSpec],
    ) -> Option<String> {
        let names = ports
            .iter()
            .map(|port| port.name.clone())
            .collect::<Vec<_>>();
        let before = self
            .hand_drawn_symbol_ports
            .insert(key.to_owned(), names.clone())?;
        if before == names {
            return None;
        }
        let symbol = SymbolDocument::load_from_view(view).ok()?;
        let has = |list: &[String], name: &str| list.iter().any(|n| n.eq_ignore_ascii_case(name));
        let pins = symbol
            .pins
            .iter()
            .map(|pin| pin.name.clone())
            .collect::<Vec<_>>();
        let unpinned = names
            .iter()
            .filter(|name| !has(&pins, name))
            .map(String::as_str)
            .collect::<Vec<_>>();
        let unported = pins
            .iter()
            .filter(|pin| !has(&names, pin))
            .map(String::as_str)
            .collect::<Vec<_>>();
        let mut behind = Vec::new();
        if !unpinned.is_empty() {
            behind.push(format!("has no pin for {}", unpinned.join(", ")));
        }
        match unported.as_slice() {
            [] => {}
            [pin] => behind.push(format!("its pin {pin} matches no port")),
            pins => behind.push(format!("its pins {} match no port", pins.join(", "))),
        }
        (!behind.is_empty()).then(|| {
            format!(
                "{cell}'s symbol is drawn by hand and {}: open the symbol and run Update pins \
                 from schematic.",
                behind.join(", and ")
            )
        })
    }

    /// Bring every placed instance of `symbol`'s cell to the symbol the cell
    /// draws now, `redrawn`, and the interface its master presents now: an
    /// instance draws its master's symbol, as a Virtuoso instance does. What
    /// is wired to a pin follows it from where `drawn` had it to where
    /// `redrawn` puts it, a terminal whose port was renamed takes the new
    /// name, a port the master gained is a new pin, unconnected, and a pin
    /// that went holds its wire nowhere: its terminal comes off each instance
    /// and the wire is left where it was, attached to nothing, for the checks
    /// to report. No instance is left needing a repair for a change the app
    /// made itself. `steps` says where Undo holds the change of each sheet,
    /// the drawing in front included. An instance whose wires cannot follow
    /// without joining two nets or parting one keeps them where they were,
    /// and is named in a warning.
    pub fn carry_placed_instances(
        &mut self,
        symbol: &CellViewRef,
        drawn: Option<&SymbolDocument>,
        redrawn: Option<&SymbolDocument>,
        renames: &BTreeMap<String, String>,
        steps: SheetSteps,
    ) {
        const STEP: &str = "update instances to the cell's pins";
        let renamed: BTreeMap<String, String> = renames
            .iter()
            .map(|(from, to)| (from.to_ascii_lowercase(), to.clone()))
            .collect();
        let interfaces = self.master_interfaces(symbol);
        let change = drawn.map(|stood| SymbolChange {
            symbol,
            stood,
            drawn: redrawn,
            renames,
        });
        let active = self.workspace.content.active_schematic_reference().key();
        let active_is_drawing = self
            .workspace
            .content
            .active_view_type()
            .is_some_and(is_schematic_like);
        let hold = |key: &str, document: &SchematicDocument| HeldDrawing {
            key: key.to_owned(),
            stood: SchematicSnapshot::capture(document),
            sheets: self.sheet_membership(key),
            symbols: self.symbol_context_of(document),
        };
        let in_front = (active_is_drawing && places_symbol(self.schematic.document(), symbol))
            .then(|| hold(&active, self.schematic.document()));
        let held = self
            .workspace
            .content
            .schematic_buffers
            .iter()
            .filter(|(key, design)| {
                **key != active
                    && !self.sheets_in_step.contains(*key)
                    && places_symbol(design.document(), symbol)
            })
            .map(|(key, design)| hold(key, design.document()))
            .collect::<Vec<_>>();
        let mut unfollowed = Vec::new();
        let mut follow = |schematic: &mut SchematicState, held: HeldDrawing| {
            let relabelled = schematic.rename_instance_terminals(symbol, &renamed) > 0;
            let rebound = schematic.rebind_instance_interfaces(symbol, &interfaces);
            let followed = change.and_then(|change| {
                schematic.follow_symbol_change(&held.stood, change, &held.sheets, &held.symbols)
            });
            if let Some(wiring) = &followed {
                let document = schematic.document();
                unfollowed.push(UnfollowedParts::of(&held.key, document, wiring));
            }
            if followed.is_some() || relabelled || rebound {
                match steps {
                    SheetSteps::Joined(edit) => join_undo_step(edit, || {
                        schematic.commit_undo_from(held.stood, STEP);
                    }),
                    SheetSteps::Own => {
                        schematic.commit_undo_from(held.stood, STEP);
                    }
                    SheetSteps::Project => {}
                }
            }
        };
        if let Some(held) = in_front {
            follow(&mut self.schematic, held);
        }
        for held in held {
            let mut held = Some(held);
            self.workspace
                .for_each_schematic_editor_mut(|buffer, schematic| {
                    if let Some(held) = held.take_if(|held| held.key == buffer) {
                        follow(schematic, held);
                    }
                });
        }
        self.report_unfollowed_wiring(&symbol.cell, &unfollowed);
    }

    /// The interface each master view of `symbol`'s cell presents now, by
    /// view name: what its placed instances are bound to.
    fn master_interfaces(&self, symbol: &CellViewRef) -> Vec<(String, Vec<PortSpec>)> {
        let Some(cell) = self
            .library_manager
            .get_library(&symbol.library)
            .and_then(|library| library.get_cell(&symbol.cell))
        else {
            return Vec::new();
        };
        cell.views_sorted()
            .into_iter()
            .filter_map(|view| {
                let reference = CellViewRef::new(&symbol.library, &symbol.cell, &view.name);
                master_interface_of(
                    &reference,
                    &self.library_manager,
                    &self.workspace.content.schematic_buffers,
                )
                .map(|ports| (view.name.clone(), ports))
            })
            .collect()
    }
}

/// One drawing that places the cell, as it was before the change.
struct HeldDrawing {
    key: String,
    stood: SchematicSnapshot,
    sheets: SheetMembership,
    symbols: SchematicSymbolContext,
}

/// The named ports of `document`, each by the object that declares it.
pub(super) fn named_ports(document: &SchematicDocument) -> NamedPorts {
    document
        .components
        .iter()
        .filter_map(|component| component.port_spec().map(|port| (component.id, port.name)))
        .collect()
}

/// The ports renamed between `drawn_for` and `named`, old name to new: the
/// same port object, under another name. A port added or deleted renames
/// nothing, so a wire on a port that went is never handed to one that came.
fn renamed_ports(drawn_for: &[(u64, String)], named: &[(u64, String)]) -> BTreeMap<String, String> {
    drawn_for
        .iter()
        .filter_map(|(id, old)| {
            named
                .iter()
                .find(|(other, new)| other == id && !new.eq_ignore_ascii_case(old))
                .map(|(_, new)| (old.clone(), new.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests;
