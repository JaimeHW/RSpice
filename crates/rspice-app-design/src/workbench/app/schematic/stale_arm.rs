//! What a notice says when a tool started on a drawing stops because the
//! drawing changed under it: what changed, what was not done, and how to go
//! on.
//!
//! An open dialog says its own sentence about the same change, which asks
//! the reader to close and reopen it; a tool on the canvas has nothing open,
//! so it says these instead.

use rspice_schematic_editor::requests::EditorRequestSource;

use crate::workbench::app::{SchematicEditAuthority, schematic_editor_request_source};
use crate::workbench::app_state::Model;

/// What changed since a tool was started, as far as it stops the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArmChange {
    /// The drawing refuses edits now, so starting the tool again does not
    /// help.
    ReadOnly,
    /// The selection the tool would act on is not the one it started with.
    Selection,
    /// Anything else, as the words a notice's sentence opens with.
    Drawing(&'static str),
}

/// A tool as a notice names it when it stops.
pub(crate) struct ArmedTool {
    /// When the tool was started, after "after": "Move started".
    pub(crate) since: &'static str,
    /// What was not done, after "so": "nothing was moved".
    pub(crate) not_done: &'static str,
    /// How to go on, as a whole sentence.
    pub(crate) again: &'static str,
    /// How to go on when the selection changed, for a tool that acts on
    /// the selection; any other says [`Self::again`].
    pub(crate) again_on_selection: Option<&'static str>,
}

pub(crate) const MOVE: ArmedTool = ArmedTool {
    since: "Move started",
    not_done: "nothing was moved",
    again: "Start Move again.",
    again_on_selection: Some("Start Move again to move the new selection."),
};

pub(crate) const STRETCH: ArmedTool = ArmedTool {
    since: "Stretch started",
    not_done: "nothing was stretched",
    again: "Start Stretch again.",
    again_on_selection: Some("Start Stretch again to stretch the new selection."),
};

pub(crate) const CREATE_ARRAY: ArmedTool = ArmedTool {
    since: "Create array started",
    not_done: "no array was made",
    again: "Start Create array again.",
    again_on_selection: Some("Start Create array again to make an array of the new selection."),
};

pub(crate) const BUS_TAP: ArmedTool = ArmedTool {
    since: "Place bus tap started",
    not_done: "no tap was placed",
    again: "Start Place bus tap again.",
    again_on_selection: None,
};

pub(crate) const LIBRARY_CELL: ArmedTool = ArmedTool {
    since: "the cell was chosen",
    not_done: "it was not placed",
    again: "Choose the cell again.",
    again_on_selection: None,
};

pub(crate) const NOTE: ArmedTool = ArmedTool {
    since: "Place text or note started",
    not_done: "the note was not placed",
    again: "Start Place text or note again.",
    again_on_selection: None,
};

pub(crate) const SHAPE: ArmedTool = ArmedTool {
    since: "the shape was chosen",
    not_done: "it was not drawn",
    again: "Choose the shape again.",
    again_on_selection: None,
};

pub(crate) const PINS: ArmedTool = ArmedTool {
    since: "Create pins started",
    not_done: "the remaining pins were not placed",
    again: "Start Create pins again to place them.",
    again_on_selection: None,
};

pub(crate) const PASTE: ArmedTool = ArmedTool {
    since: "Paste started",
    not_done: "nothing was pasted",
    again: "Choose Paste again.",
    again_on_selection: None,
};

pub(crate) const DUPLICATE: ArmedTool = ArmedTool {
    since: "Duplicate started",
    not_done: "nothing was duplicated",
    again: "Choose Duplicate again.",
    again_on_selection: None,
};

impl ArmedTool {
    /// The notice's sentences for this tool stopped by `change`.
    pub(crate) fn notice(&self, change: ArmChange) -> String {
        let Self {
            since, not_done, ..
        } = self;
        match change {
            ArmChange::ReadOnly => {
                format!("The drawing became read-only after {since}, so {not_done}.")
            }
            ArmChange::Selection => format!(
                "The selection changed after {since}, so {not_done}. {}",
                self.again_on_selection.unwrap_or(self.again)
            ),
            ArmChange::Drawing(what) => {
                format!("{what} after {since}, so {not_done}. {}", self.again)
            }
        }
    }

    /// The notice's sentences for this tool, started under `authority`,
    /// stopped now: what changed since, or `refusal`, the tool's own
    /// sentence, when nothing it was started on changed.
    pub(crate) fn stopped(
        &self,
        authority: Option<&SchematicEditAuthority>,
        model: &Model,
        refusal: String,
    ) -> String {
        let change = match authority {
            Some(authority) => authority_change(authority, model),
            None => model
                .schematic_edit_read_only()
                .then_some(ArmChange::ReadOnly),
        };
        change.map_or(refusal, |change| self.notice(change))
    }

    /// The notice's sentences for this tool, started at `armed`, stopped
    /// with the pointer at `current`: the place it was started is not in
    /// front, or the drawing turned read-only.
    pub(crate) fn stopped_elsewhere(
        &self,
        armed: Option<&EditorRequestSource>,
        current: &EditorRequestSource,
        model: &Model,
    ) -> String {
        let change = match armed.and_then(|armed| place_change(armed, current)) {
            Some(what) => ArmChange::Drawing(what),
            None if model.schematic_edit_read_only() => ArmChange::ReadOnly,
            None => ArmChange::Drawing("The drawing changed"),
        };
        self.notice(change)
    }
}

/// What took a tool away from where it was started: another project,
/// drawing or sheet in front, or the drawing reloaded. `None` while the
/// pointer is on the drawing and sheet the tool was started on, whatever
/// was edited there since.
pub(crate) fn place_change(
    armed: &EditorRequestSource,
    current: &EditorRequestSource,
) -> Option<&'static str> {
    let sheet = |source: &EditorRequestSource| source.sheet.map(|(sheet, _)| sheet);
    if armed.project != current.project {
        Some("Another project was opened")
    } else if armed.document != current.document {
        Some("Another drawing was opened")
    } else if armed.occurrence != current.occurrence {
        Some("Another instance of this drawing was opened")
    } else if sheet(armed) != sheet(current) {
        Some("Another sheet was opened")
    } else if armed.design_epoch != current.design_epoch
        || armed.document_epoch != current.document_epoch
    {
        Some("The drawing was reloaded")
    } else {
        None
    }
}

/// What changed since a tool captured `authority`: the drawing in front,
/// the drawing turned read-only, its sheets, settings or content, or the
/// selection, the first that holds in that order. `None` when nothing did.
fn authority_change(authority: &SchematicEditAuthority, model: &Model) -> Option<ArmChange> {
    let current = schematic_editor_request_source(model);
    let armed = &authority.source;
    let document = model.schematic.document();
    let change = if let Some(change) = place_change(armed, &current) {
        change
    } else if authority.view_path != model.workspace.content.active_view.display_path() {
        "Another drawing was opened"
    } else if model.schematic_edit_read_only() {
        return Some(ArmChange::ReadOnly);
    } else if armed.sheet != current.sheet {
        "The drawing's sheets were changed"
    } else if authority.grid_size != document.grid_size
        || authority.document_policy != document.document_policy
    {
        "The drawing's grid or settings were changed"
    } else if armed.content_version != current.content_version
        || armed.topology_version != current.topology_version
        || !authority.snapshot.is_equal_document(document)
    {
        "The drawing was edited"
    } else if authority.selection != model.schematic.session.editor.selection {
        return Some(ArmChange::Selection);
    } else {
        return None;
    };
    Some(ArmChange::Drawing(change))
}
