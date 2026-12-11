//! The name a saved result document goes by: its tab's, its report's, and
//! the one no other document of the project may share.

use egui::{Context, Id};
use rspice_ui_kit::widgets::{CommandForm, DialogChoice};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameDraft {
    /// The name the document has now.
    pub from: String,
    /// The name typed.
    pub title: String,
}

impl RenameDraft {
    /// A draft that starts from the document's name, ready to be typed over.
    #[must_use]
    pub fn new(title: &str) -> Self {
        Self {
            from: title.to_owned(),
            title: title.to_owned(),
        }
    }
}

/// The refusal of a name with no words.
pub const EMPTY_NAME: &str = "Type a name for the document.";

/// The form over `draft`; `failure` is why the name last asked for was
/// refused, said in the form while it stays open.
pub fn show(ctx: &Context, draft: &mut RenameDraft, failure: Option<&str>) -> DialogChoice {
    let field = Id::new("rspice.rename-result-document.name");
    let empty = draft.title.trim().is_empty();
    CommandForm::new("Rename document", "Rename")
        .describe("Give the saved result document a name no other document of the project has.")
        .first_field(field)
        .primary_on_enter(true)
        .primary_enabled(!empty)
        .status(if empty {
            Err(EMPTY_NAME)
        } else {
            failure.map_or(Ok(None), Err)
        })
        .show(ctx, |rows| {
            rows.value("Document", &draft.from);
            rows.text_sans("Name", field, &mut draft.title, "");
            None
        })
}
