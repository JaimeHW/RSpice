//! The Library Manager's dialogs the project feature draws in its
//! own context: what each opens over the feature's state and the model, and
//! what each commits through the model's library catalog.

pub mod cell_ops;
pub mod deletion;
pub mod library_files;
pub mod library_ops;
pub mod new_cell;
pub mod new_view;
pub mod properties;
pub mod rename_view;
pub mod transfer;

pub(super) use new_view::new_view_target;

/// What a delete review says beside its buttons when Undo takes it back.
const UNDOABLE: &str = "This can be undone with Undo.";

/// The row of a delete review that names the configurations whose bindings
/// name what it deletes.
const CONFIGURATIONS_BINDING: &str = "Configurations binding to it";

/// Those configurations as the row says them: how many, and which.
fn configurations_shown(names: &[String]) -> String {
    if names.is_empty() {
        "0".to_owned()
    } else {
        format!("{} ({})", names.len(), names.join(", "))
    }
}

/// How many open views a deletion closes, and how many hold unsaved work.
fn open_views_shown(open: usize, unsaved: usize) -> String {
    format!("{open} ({unsaved} with unsaved changes)")
}

/// What a refused delete review says beside its buttons, in words short
/// enough for the room a phone leaves there; its body states why, whole.
fn refused(object: &str) -> String {
    format!("The {object} cannot be deleted.")
}
