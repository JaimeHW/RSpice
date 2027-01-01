//! Another version on its way in the browser, where each step waits for the
//! browser's storage.

use std::cell::RefCell;
use std::rc::Rc;

use rspice_app_cloud::workbench::saves::Taken;
use rspice_app_services::io::ProjectSnapshot;
use rspice_app_services::workbench::lifecycle::project_lifecycle::PersistenceBinding;
use rspice_app_state::product::TransactionId;

use super::InFront;

/// Another version on its way to the place of the open project.
pub(crate) struct CloudVersion {
    pub(in crate::workbench) transaction: TransactionId,
    pub(in crate::workbench) in_front: InFront,
    pub(in crate::workbench) step: Step,
}

pub(in crate::workbench) enum Step {
    /// The version is written and read.
    Comes(Slot<Result<(Taken, ProjectSnapshot), Undone>>),
    /// It did not open, and the version before comes back.
    GoesBack(Slot<Undone>),
}

/// The version before is back.
pub(in crate::workbench) struct Undone {
    pub(in crate::workbench) why: String,
    /// The open project's file, when it was written.
    pub(in crate::workbench) file: Option<PersistenceBinding>,
}

impl From<String> for Undone {
    fn from(why: String) -> Self {
        Self { why, file: None }
    }
}

/// What a step ends with, once it ends.
pub(in crate::workbench) type Slot<T> = Rc<RefCell<Option<T>>>;
