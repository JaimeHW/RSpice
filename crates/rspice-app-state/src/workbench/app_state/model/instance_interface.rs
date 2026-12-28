//! Bringing placed instances up to date with the interface their masters
//! present now, over the whole model.

use super::Model;
use super::net_change::RECONNECT;
use crate::state::{InterfaceRefusal, PortSpec, SchematicReplacementError};
use rspice_design::schematic::interface_repair::InterfaceRepairs;
use rspice_design::symbol_resolver::SymbolResolver;
use std::collections::BTreeSet;

impl Model {
    /// Re-bind the selected instance to the interface its master presents
    /// now, as one undo step. Returns what the status line says of it either
    /// way.
    pub fn update_selected_instance_interface(&mut self) -> Result<String, String> {
        if self.schematic.session.read_only {
            return Err(SchematicReplacementError::ReadOnly.to_string());
        }
        let libraries = &self.library_manager;
        let masters = &self.workspace.content.schematic_buffers;
        let selected = (self.schematic)
            .selected_master_interface(libraries, masters)
            .ok_or_else(|| SchematicReplacementError::SelectExactlyOneInstance.to_string())?;
        if !(self.schematic).selected_instance_interface_is_stale(libraries, masters) {
            return Err(SchematicReplacementError::NoChanges.to_string());
        }
        let mut update = self.update_interfaces(&[selected], "update instance interface");
        match (update.repaired.pop(), update.refused.pop()) {
            (Some(repaired), _) => Ok(repaired.summary()),
            (None, Some((name, why))) => Err(format!("{name} was left as it was: {why}")),
            (None, None) => Err(SchematicReplacementError::NoChanges.to_string()),
        }
    }

    /// Re-bind every stale instance of the open drawing to the interface its
    /// master presents now, as one undo step. An instance that cannot take
    /// it is left as it was, and the rest still land. Returns what is said of
    /// it either way, as an error where any instance was left as it was.
    pub fn update_all_instance_interfaces(&mut self) -> Result<String, String> {
        if self.schematic.session.read_only {
            return Err(SchematicReplacementError::ReadOnly.to_string());
        }
        let stale = self.schematic.stale_master_interfaces(
            &self.library_manager,
            &self.workspace.content.schematic_buffers,
        );
        if stale.is_empty() {
            return Err(
                "Every instance already presents its master's current interface.".to_owned(),
            );
        }
        let update = self.update_interfaces(&stale, "update all instance interfaces");
        let summary = update.summary();
        if update.refused.is_empty() {
            Ok(summary)
        } else {
            Err(summary)
        }
    }

    /// Re-bind each instance of `stale` to the interface beside it, each on
    /// its own sheet and against what the ones before it left.
    fn update_interfaces(
        &mut self,
        stale: &[(u64, Vec<PortSpec>)],
        description: &str,
    ) -> InterfaceRepairs {
        let key = self.workspace.content.active_schematic_reference().key();
        let sheets = self.sheet_membership(&key);
        let mut update = InterfaceRepairs::default();
        self.schematic.begin_operation(description);
        for (id, ports) in stale {
            let room = self.sheet_room(&key, sheets.sheet(*id));
            let resolver = SymbolResolver::new(
                self.library_manager.catalog(),
                &self.workspace.content.schematic_buffers,
            );
            let rebound =
                self.schematic
                    .update_instance_interface(*id, ports, (&sheets, room), &resolver);
            let refusal = match rebound {
                Ok(repaired) => {
                    update.repaired.push(repaired);
                    continue;
                }
                Err(refusal) => refusal,
            };
            let why = match refusal {
                InterfaceRefusal::Edit(error) => error.to_string(),
                InterfaceRefusal::Nets(change) => {
                    let symbols = self.symbol_context_of(self.schematic.document());
                    let reason =
                        self.net_change_reason(&symbols, &sheets, sheets.sheet(*id), change);
                    format!("{reason} wherever it stands. {RECONNECT}")
                }
            };
            let instance = (self.schematic.document().components.iter())
                .find(|component| component.id == *id)
                .map(|component| component.name.clone())
                .unwrap_or_default();
            update.refused.push((instance, why));
        }
        if update.repaired.is_empty() {
            self.schematic.cancel_operation();
        } else {
            let symbols = self.symbol_context_of(self.schematic.document());
            let on = stale.iter().map(|(id, _)| sheets.sheet(*id));
            for sheet in on.collect::<BTreeSet<_>>() {
                self.schematic.follow_net_labels_to_attachment(
                    |id| sheets.sheet(id) != sheet,
                    |part| symbols.resolved_symbol(part),
                );
            }
            self.schematic.end_operation();
            self.schematic.session.is_dirty = true;
        }
        update
    }
}

#[cfg(test)]
mod tests;
