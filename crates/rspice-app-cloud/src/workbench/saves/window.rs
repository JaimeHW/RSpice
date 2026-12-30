//! The windows about projects in the cloud.

/// Which of the windows are open.
#[derive(Debug, Clone, Default)]
pub struct OpenWindows {
    pub save_to_cloud: bool,
    pub open_from_cloud: bool,
    pub versions: bool,
    /// What RSpice asks by itself about the project in front.
    pub question: bool,
}

/// What the windows keep while they are open.
#[derive(Default)]
pub(super) struct Windows {}
