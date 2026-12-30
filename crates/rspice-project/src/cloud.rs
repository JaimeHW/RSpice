//! Which project of the cloud a project file is.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The project of the cloud that a project file is, and whose it is. It stays
/// with the file it was made for: a copy of the file is another project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudBinding {
    /// RSpice makes it when the project is saved in the cloud for the first
    /// time.
    pub id: Uuid,
    /// The account it is saved in. For everybody else who signs in, the
    /// project is not in the cloud.
    pub account: Uuid,
}
