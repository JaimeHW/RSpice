//! The hardcopy feature's session: Page Setup, Print and Export Active View.

/// What the hardcopy feature keeps open between frames.
#[derive(Debug, Clone, Default)]
pub struct HardcopyState {
    /// Unified Page Setup / Print / Export Active View transaction. Draft
    /// controls and preview state are runtime-only; committed setups live in
    /// `ProjectWorkspace::last_hardcopy_setups`.
    pub hardcopy: crate::workbench::app::HardcopyDialogState,
    /// The picture Copy as image has on its way to the clipboard.
    pub picture: crate::workbench::app::dialogs::hardcopy::clipboard::PictureCopy,
}
