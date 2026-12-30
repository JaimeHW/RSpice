//! The design projection held through a canvas gesture.
//!
//! The Design rails read the configured design's projection of the open
//! drawing on every frame: the navigator's hierarchy, nets and objects, the
//! inspector's nets and the strip's occurrences. A gesture moves the drawing
//! on every frame, and each move would project the open cell view again.
//! Through a gesture they read the projection from before it began, and the
//! design is projected again once, at the drop.

use std::cell::RefCell;
use std::sync::Arc;

use super::{Model, SlotFacts};
use crate::product::ContentDigest;
use crate::state::workspace::{ConfigurationExecutionPlanError, DesignProjection};
use crate::state::{CellViewRef, ViewType};
use crate::workbench::app_state::diagnostic_store::digest_of;
use rspice_simulation_contract::design_configuration::{DesignConfiguration, PlanDesign};

/// The projection the rails last read, or why the design did not resolve,
/// with the open view and the stamps of everything but the drawing it was
/// read under; and, beside the project's own design, each design a test
/// simulates that was read under them. Runtime only: a copy of the model
/// reads its own.
#[derive(Debug, Default)]
pub struct HeldProjection {
    read: RefCell<Option<(HoldKey, HeldDesigns)>>,
    asked: Option<Asked>,
}

/// Which design was read: the project's own, or the cell and configuration
/// a test names.
type HeldDesign = Option<(Option<CellViewRef>, DesignConfiguration)>;

/// Each design read, with what it projects to.
type HeldDesigns = Vec<(HeldDesign, Projected)>;

/// Whether `held` is the design `asked` names.
fn holds(held: &HeldDesign, asked: Option<PlanDesign<'_>>) -> bool {
    match (held, asked) {
        (None, None) => true,
        (Some((cell, configuration)), Some(asked)) => {
            cell.as_ref() == asked.cell && *configuration == asked.configuration
        }
        _ => false,
    }
}

/// The last answer to whether the open drawing's design resolves, and what it
/// was read from: the key above with the open drawing's own stamp.
#[derive(Debug)]
struct Asked {
    at: HoldKey,
    drawing: u64,
    /// Why it does not, one sentence for each cause; none where it does.
    unresolved: Vec<String>,
}

type Projected = Result<Arc<DesignProjection>, ConfigurationExecutionPlanError>;

impl Clone for HeldProjection {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct HoldKey {
    view: String,
    /// The workspace, the library catalog and the libraries it references.
    stamps: [u64; 3],
}

impl Model {
    /// The configured design's projection of the open drawing, as the
    /// workspace answers it, except through a canvas gesture: then the one
    /// read before the gesture moved the drawing, while nothing but the
    /// drawing has moved since. A design that did not resolve before the
    /// gesture is not projected again until it ends either.
    pub fn design_projection_through_gesture(&self) -> Projected {
        self.projection_through_gesture(None)
    }

    /// The design the open test simulates, held through a canvas gesture as
    /// [`Self::design_projection_through_gesture`] holds the project's.
    pub fn plan_projection_through_gesture(&self) -> Projected {
        self.checked_design_through_gesture(&self.plan_root_reference())
    }

    /// The design a check of `subject` reads it in, held through a canvas
    /// gesture as [`Self::design_projection_through_gesture`] holds the
    /// project's: the design a test simulates it in, else the project's.
    pub(in crate::workbench::app_state) fn checked_design_through_gesture(
        &self,
        subject: &CellViewRef,
    ) -> Projected {
        self.projection_through_gesture(self.checked_design(subject))
    }

    /// The design a test simulates `subject` in, where that is not the
    /// design the project itself is read as.
    pub(in crate::workbench::app_state) fn checked_design(
        &self,
        subject: &CellViewRef,
    ) -> Option<PlanDesign<'_>> {
        self.design_simulating(subject)
            .filter(|design| !self.workspace.runs_the_projects_design(*design))
    }

    fn projection_through_gesture(&self, design: Option<PlanDesign<'_>>) -> Projected {
        let key = self.hold_key();
        if self.canvas_gesture_in_progress()
            && let Some((held_key, held)) = &*self.held_projection.read.borrow()
            && *held_key == key
            && let Some((_, projection)) = held.iter().find(|(held, _)| holds(held, design))
        {
            return projection.clone();
        }
        let view = &self.workspace.content.active_view;
        let projection = self.blame_unread_library(match design {
            Some(design) => self.workspace.plan_inspect_design_projection(
                design,
                &self.library_manager,
                view,
                &self.schematic,
            ),
            None => self.workspace.inspect_design_projection(
                &self.library_manager,
                view,
                &self.schematic,
            ),
        });
        let mut read = self.held_projection.read.borrow_mut();
        let held = match &mut *read {
            Some((held_key, held)) if *held_key == key => held,
            read => &mut read.insert((key, Vec::new())).1,
        };
        held.retain(|(held, _)| !holds(held, design));
        held.push((
            design.map(|design| (design.cell.cloned(), design.configuration)),
            projection.clone(),
        ));
        projection
    }

    fn hold_key(&self) -> HoldKey {
        HoldKey {
            view: self.workspace.content.active_view.key(),
            stamps: [
                self.workspace.content.stamp(),
                self.library_manager.content_stamp(),
                self.library_manager.references_stamp(),
            ],
        }
    }

    /// Keep Problems stating why the open drawing's design does not resolve,
    /// from the moment it does not until it does again. A design seen to
    /// resolve is not read again until it changes.
    pub fn refresh_design_resolution(&mut self, facts: SlotFacts) {
        if !self.project_open.is_open()
            || self.canvas_gesture_in_progress()
            || !matches!(
                self.workspace.content.active_view_type(),
                Some(ViewType::Schematic | ViewType::Testbench)
            )
        {
            return;
        }
        let (at, drawing) = (self.hold_key(), self.schematic.content_stamp());
        let still_resolves = self.held_projection.asked.as_ref().is_some_and(|asked| {
            asked.unresolved.is_empty() && asked.drawing == drawing && asked.at == at
        });
        let unresolved = if still_resolves {
            Vec::new()
        } else {
            self.design_projection_through_gesture()
                .err()
                .map_or_else(Vec::new, |error| error.causes())
        };
        self.held_projection.asked = Some(Asked {
            at,
            drawing,
            unresolved: unresolved.clone(),
        });
        self.publish_design_resolution(unresolved, facts);
    }

    /// What Problems' statement that the design does not resolve is about: the
    /// reason last read, and the project and libraries it was read from. The
    /// drawing itself is left out, since every edit to it is read at once and
    /// a gesture's moves are not read before the drop.
    pub(in crate::workbench::app_state) fn design_resolution_digest(
        &self,
    ) -> Result<ContentDigest, String> {
        let unresolved = self
            .held_projection
            .asked
            .as_ref()
            .map(|asked| asked.unresolved.as_slice());
        digest_of(&(
            self.workspace.content.project.id(),
            unresolved,
            self.hold_key().stamps,
        ))
    }

    /// An inspected projection admitted for execution, as a reader states
    /// it: one that does not resolve because it places a cell of a library
    /// this session could not read says that library is what is missing,
    /// not a view of the cell.
    pub(crate) fn blame_unread_library(&self, inspected: Projected) -> Projected {
        let inspected = inspected?;
        let error = match Arc::clone(&inspected).into_execution() {
            Ok(projection) => return Ok(projection),
            Err(error) => error,
        };
        let unread = self.unread_libraries();
        let blamed = inspected
            .hierarchy_resolution()
            .bindings
            .iter()
            .filter(|binding| !binding.status.is_resolved())
            .find_map(|binding| {
                let library = &binding.reference.library;
                unread.get(library).map(|unread| unread.sentence.clone())
            });
        Err(blamed.map_or(error, ConfigurationExecutionPlanError::LibraryUnavailable))
    }
}
