//! Where the next step of the project's history stands, as every frame asks.
//!
//! Undo is offered while the project is as its next step left it, and telling
//! that compares whole drawings, catalogs and model files. The comparison is
//! made once and its answer kept until something the step can read has moved:
//! every part of the project issues a new stamp on every edit. Taking the
//! step reads nothing kept here, it compares again.

use std::cell::RefCell;
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};

use super::{ProjectDesignBody, ProjectDesignRecord};
use crate::state::UndoSequence;
use crate::workbench::app_state::model::Model;

/// Where the next step each way stands, as last compared.
#[derive(Debug, Clone, Default)]
pub(super) struct Standings {
    undo: RefCell<Option<(StandingKey, Standing)>>,
    redo: RefCell<Option<(StandingKey, Standing)>>,
}

/// Where one step stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Standing {
    /// The project is as the step left it.
    pub(super) stands: bool,
    /// It is, and this is what else refuses the step.
    pub(super) refusal: Option<String>,
}

impl Standing {
    fn of(model: &Model, record: &ProjectDesignRecord, undo: bool) -> Self {
        let (stands, operation) = if undo {
            (record.after_design_matches(model), "undone")
        } else {
            (record.before_design_matches(model), "redone")
        };
        Self {
            stands,
            refusal: stands
                .then(|| record.validate_mutation(model, operation).err())
                .flatten(),
        }
    }

    pub(super) const fn available(&self) -> bool {
        self.stands && self.refusal.is_none()
    }
}

/// The step, and everything it can read, each part by its own stamp and what
/// has none by value.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StandingKey {
    step: UndoSequence,
    /// Everything the project holds but the parts below: the drawings not in
    /// front, the sheets, configurations, stimuli and tests' own data.
    content: u64,
    drawing: u64,
    /// The libraries' content, then the folders they are read from.
    libraries: (u64, u64),
    models: u64,
    tests: u64,
    project_open: bool,
    project_read_only: bool,
    /// Which drawings take no edit: the one in front, then the others.
    read_only: (bool, u64),
}

impl StandingKey {
    fn of(model: &Model, record: &ProjectDesignRecord) -> Self {
        let hasher = BuildHasherDefault::<DefaultHasher>::default();
        let sessions = model.workspace.session.schematic_sessions.iter();
        Self {
            step: record.header.sequence(),
            content: model.workspace.content.stamp(),
            drawing: model.schematic.content_stamp(),
            libraries: (
                model.library_manager.content_stamp(),
                model.library_manager.references_stamp(),
            ),
            models: model.model_library_manager.content_stamp(),
            tests: model.sim_setup.setup.content_stamp(),
            project_open: model.project_open.is_open(),
            project_read_only: model.safe_mode.project_read_only(),
            read_only: (
                model.schematic.session.read_only,
                sessions
                    .filter(|(_, session)| session.read_only)
                    .fold(0, |held, (key, _)| held ^ hasher.hash_one(key)),
            ),
        }
    }
}

impl Model {
    /// Where the project history's next step that way (Undo when `undo`, else
    /// Redo) stands; `None` where there is none.
    pub(super) fn project_step_standing(&self, undo: bool) -> Option<Standing> {
        let history = &self.project_design_history;
        let (steps, kept) = if undo {
            (&history.undo, &history.standings.undo)
        } else {
            (&history.redo, &history.standings.redo)
        };
        let record = steps.last()?;
        // One value of one view is compared as cheaply as the key, and who
        // else holds its cell carries no stamp.
        if matches!(record.body, ProjectDesignBody::CellParameters(_)) {
            return Some(Standing::of(self, record, undo));
        }
        let key = StandingKey::of(self, record);
        if let Some((held, standing)) = &*kept.borrow()
            && *held == key
        {
            #[cfg(any(test, feature = "test-support"))]
            assert_eq!(
                *standing,
                Standing::of(self, record, undo),
                "something \"{}\" reads changed without a new stamp",
                record.body.description()
            );
            return Some(standing.clone());
        }
        #[cfg(any(test, feature = "test-support"))]
        rspice_simulation_contract::cost_probe::record(
            rspice_simulation_contract::cost_probe::Derivation::ProjectStepStanding,
        );
        let standing = Standing::of(self, record, undo);
        *kept.borrow_mut() = Some((key, standing.clone()));
        Some(standing)
    }
}
