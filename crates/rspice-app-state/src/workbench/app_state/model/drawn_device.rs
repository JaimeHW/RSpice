//! Where the design draws a device a run names.

use rspice_vocabulary::hierarchy_path::ProbeTarget;

use super::Model;
use crate::state::InstancePath;

/// The part of the design a device of a run belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawnDevice {
    /// The occurrence that places the part.
    pub occurrence: InstancePath,
    pub component_id: u64,
    /// The part's name, where the device is inside the model the part uses
    /// and not the part itself.
    pub inside: Option<String>,
}

impl Model {
    /// The part that is the device the engine calls `device`, `x1.m1`, in
    /// the design the active test runs. The path is followed through the
    /// blocks the design draws; where it goes on into a model, which draws
    /// nothing, the part that uses the model stands for the device.
    pub fn drawn_device(&self, device: &str) -> Result<DrawnDevice, String> {
        let projection = self
            .plan_execution_projection()
            .map_err(|error| error.to_string())?;
        let root = self.plan_root_reference();
        let absent = || format!("{device} is not on the drawing of {}.", root.cell);
        let target = ProbeTarget::parse(device).map_err(|_| absent())?;
        let mut names = target.scope.segments().to_vec();
        names.push(target.leaf);
        // From the longest path the design draws up to the root.
        for depth in (0..names.len()).rev() {
            let mut scope = InstancePath::root();
            for name in &names[..depth] {
                scope = scope.child(name).map_err(|_| absent())?;
            }
            let (occurrence, cell_view) = if depth == 0 {
                (scope, root.clone())
            } else if let Some(block) = projection.plan().engine_occurrence(&scope) {
                (
                    block.instance_path().clone(),
                    block.resolved_reference().clone(),
                )
            } else {
                continue;
            };
            let key = cell_view.key();
            let Some((_, drawing)) = projection
                .schematic_buffers()
                .iter()
                .find(|(held, _)| held.eq_ignore_ascii_case(&key))
            else {
                continue;
            };
            let name = &names[depth];
            let part = drawing
                .document()
                .components
                .iter()
                .find(|component| {
                    component.name.eq_ignore_ascii_case(name)
                        || component.engine_element_name().eq_ignore_ascii_case(name)
                })
                .ok_or_else(|| format!("{} has no part {name}.", cell_view.cell))?;
            return Ok(DrawnDevice {
                occurrence,
                component_id: part.id,
                inside: (depth + 1 < names.len()).then(|| part.name.clone()),
            });
        }
        Err(absent())
    }
}
