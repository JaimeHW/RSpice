//! The canonical workspaces, and the model catalog a session starts from.
//!
//! Both are vocabulary every tier reads: the session persists the active
//! workspace, and the platform services, the workbench and each feature key
//! their work by it.

use serde::{Deserialize, Serialize};

use crate::state::model_library::ModelLibraryManager;

/// The eight canonical workspaces from the product contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Workspace {
    Project,
    #[default]
    Design,
    Simulate,
    /// The stimulus definitions this project owns. It reads beside the studio
    /// that consumes them.
    Stimulus,
    Results,
    Verify,
    Models,
    Netlist,
}

impl Workspace {
    pub const ALL: [Self; 8] = [
        Self::Project,
        Self::Design,
        Self::Simulate,
        Self::Stimulus,
        Self::Results,
        Self::Verify,
        Self::Models,
        Self::Netlist,
    ];

    /// Where the workspace stands on the rail, from 0: its place in
    /// [`Self::ALL`], which its keyboard chord is numbered by.
    pub const fn rail_index(self) -> usize {
        let mut index = 0;
        while index < Self::ALL.len() {
            if Self::ALL[index] as u8 == self as u8 {
                return index;
            }
            index += 1;
        }
        unreachable!()
    }

    pub const PHONE_PRIMARY: [Self; 4] =
        [Self::Design, Self::Simulate, Self::Results, Self::Verify];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Design => "Design",
            Self::Simulate => "Simulate",
            Self::Stimulus => "Stimulus Library",
            Self::Results => "Results",
            Self::Verify => "Verify",
            Self::Models => "Models",
            Self::Netlist => "Netlist",
        }
    }
}

/// The model catalog before any library is loaded. RSpice ships no model
/// library of its own: a device with no chosen model runs the standard SPICE
/// defaults, which are no catalog entry.
pub fn default_model_library_manager() -> ModelLibraryManager {
    ModelLibraryManager::new()
}
