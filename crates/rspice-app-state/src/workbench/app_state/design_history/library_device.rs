//! Giving the project this build's text of a device of the RSpice library,
//! as a step of the one Undo.
//!
//! A project keeps one text of each device its drawings name. A step holds
//! the texts the project kept before and after; a change made to them since
//! refuses the step and says so.

use super::*;
use rspice_model_library::shipped::ProjectDevices;

/// One change to the text the project keeps of a library device.
#[derive(Debug, Clone)]
pub struct LibraryDeviceRecord {
    description: String,
    device: String,
    before: ProjectDevices,
    after: ProjectDevices,
}

impl LibraryDeviceRecord {
    /// About what the step holds in memory: the texts the project kept.
    pub(super) fn rest_bytes(&self) -> usize {
        held_bytes(self.before.kept()) + held_bytes(self.after.kept())
    }
}

impl Model {
    /// Give the project the text this build ships of the device `name` in
    /// place of the older one it keeps, for every part that names it, as one
    /// step of Undo. Refused when the project keeps no older text of it, or
    /// is read-only.
    pub fn update_library_device(&mut self, name: &str) -> Result<(), String> {
        if self.safe_mode.project_read_only() {
            return Err("The project is open read-only.".to_owned());
        }
        let before = self.model_library_manager.devices().clone();
        let Some(device) = before.kept_text(name).filter(|kept| kept.has_newer()) else {
            return Err(format!("The project already runs the newest {name}."));
        };
        let device = device.name.clone();
        let kept = (before.kept().iter())
            .filter(|kept| kept.name != device)
            .cloned();
        let after = ProjectDevices::keeping(kept)?;
        replace(self, &after);
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::LibraryDevice(Box::new(LibraryDeviceRecord {
                description: format!("Update {device}"),
                device,
                before,
                after,
            })),
        );
        Ok(())
    }
}

impl LibraryDeviceRecord {
    pub(super) fn description(&self) -> &str {
        &self.description
    }

    pub(super) fn after_design_matches(&self, state: &Model) -> bool {
        *state.model_library_manager.devices() == self.after
    }

    pub(super) fn before_design_matches(&self, state: &Model) -> bool {
        *state.model_library_manager.devices() == self.before
    }

    pub(super) fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "The update of {} cannot be {operation} without an open project.",
                self.device
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "The update of {} cannot be {operation} while the project is read-only.",
                self.device
            ));
        }
        Ok(())
    }

    pub(super) fn apply_before(&mut self, state: &mut Model) -> Result<(), String> {
        self.validate_mutation(state, "undone")?;
        if !self.after_design_matches(state) {
            return Err(self.changed_since("undone"));
        }
        replace(state, &self.before);
        Ok(())
    }

    pub(super) fn apply_after(&mut self, state: &mut Model) -> Result<(), String> {
        self.validate_mutation(state, "redone")?;
        if !self.before_design_matches(state) {
            return Err(self.changed_since("redone"));
        }
        replace(state, &self.after);
        Ok(())
    }

    fn changed_since(&self, operation: &str) -> String {
        format!(
            "The update of {} cannot be {operation} because the models the project keeps \
             changed since.",
            self.device
        )
    }
}

/// Keep `devices`, and have what was made from the texts before made again.
fn replace(state: &mut Model, devices: &ProjectDevices) {
    state.model_library_manager.set_devices(devices.clone());
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
}
