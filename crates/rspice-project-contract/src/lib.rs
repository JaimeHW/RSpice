//! Project identity and metadata contracts shared by project and execution.

mod descriptor;

pub use descriptor::*;

mod libraries;
pub use libraries::{LibraryReference, ProjectLibraries};
