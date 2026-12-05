//! What the schematic bulk editor's filter selects, remembered with the
//! session. Device-local, never project data.

use serde::{Deserialize, Serialize};

/// Project extent inspected by the schematic bulk-edit workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SelectionBulkHierarchyScope {
    /// The cell view in front and every block placed below it, as KiCad's
    /// "current sheet and below" reaches the sheets under the one shown.
    #[default]
    CellAndBlocksBelow,
    CurrentSheet,
    CompleteProject,
}

impl SelectionBulkHierarchyScope {
    /// Narrowest first, as the list offers them.
    pub const ALL: [Self; 3] = [
        Self::CurrentSheet,
        Self::CellAndBlocksBelow,
        Self::CompleteProject,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::CellAndBlocksBelow => "This drawing and blocks below",
            Self::CurrentSheet => "This sheet",
            Self::CompleteProject => "Every drawing in the project",
        }
    }
}

/// The parts Bulk edit lists: device-local, kept for the session.
///
/// Unknown fields are ignored, so a session written before a field was
/// dropped still restores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectionBulkFilter {
    pub hierarchy_scope: SelectionBulkHierarchyScope,
    /// The kind of part, by its palette name; empty for any kind.
    pub kind: String,
    pub model_cell: String,
    pub current_property: String,
}

impl Default for SelectionBulkFilter {
    fn default() -> Self {
        Self {
            hierarchy_scope: SelectionBulkHierarchyScope::CellAndBlocksBelow,
            kind: String::new(),
            model_cell: String::new(),
            current_property: String::new(),
        }
    }
}

/// The last filter Bulk edit used, which it opens with next time. User and
/// session state, never project-owned design data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectionBulkFilterSession {
    pub active: SelectionBulkFilter,
}
