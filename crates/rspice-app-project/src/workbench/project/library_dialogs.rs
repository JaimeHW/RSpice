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

/// A row of a delete review that counts what the deletion touches: none where
/// it touches nothing.
fn touched(label: &'static str, count: usize) -> Option<(&'static str, String)> {
    (count > 0).then(|| (label, count.to_string()))
}

/// The row of those configurations: how many, and which.
fn configurations_row(names: &[String]) -> Option<(&'static str, String)> {
    let (label, count) = touched(CONFIGURATIONS_BINDING, names.len())?;
    Some((label, format!("{count} ({})", names.join(", "))))
}

/// The row of the open views a deletion closes: how many, and how many of
/// them hold unsaved work.
fn open_views_row(open: usize, unsaved: usize) -> Option<(&'static str, String)> {
    let (label, count) = touched("Open views", open)?;
    let shown = if unsaved > 0 {
        format!("{count} ({unsaved} with unsaved changes)")
    } else {
        count
    };
    Some((label, shown))
}

/// What a refused delete review says beside its buttons, in words short
/// enough for the room a phone leaves there; its body states why, whole.
fn refused(object: &str) -> String {
    format!("The {object} cannot be deleted.")
}
