//! Which library operations lead from the saved project to the open one, and
//! the way back over them.
//!
//! A cell has no identity but its name, so after a rename only the
//! operations taken since the save tell which cell the saved project knows
//! by another name. Revert to saved walks back over them: each cell the saved
//! project holds gets the name it has there, with the edits made in it since
//! and everything that names it, and the saved libraries then go under it.
//!
//! Only libraries and cells are walked back. A view belongs to its cell's
//! own documents, which revert one by one.

use super::{Model, WorkspacePruned};
use crate::product::ObjectRevision;
use crate::state::{Library, ProjectLibraryMutation};
use crate::workbench::app_state::design_history::reversal;

/// How an operation came to be the project's last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taken {
    /// The reader took it.
    Directly,
    /// Undo took it back.
    Undone,
    /// Redo took it again.
    Redone,
}

/// The library operations taken since the project was last saved, in order.
#[derive(Debug, Clone, Default)]
pub struct UnsavedLibraryOperations {
    /// Each with the project revision it made.
    operations: Vec<(ObjectRevision, Taken, ProjectLibraryMutation)>,
}

impl UnsavedLibraryOperations {
    /// The reader took `operation`, which made the project revision `made`.
    pub(crate) fn taken(&mut self, operation: ProjectLibraryMutation, made: ObjectRevision) {
        self.operations.push((made, Taken::Directly, operation));
    }

    /// Undo took `operation` back, or, `forward`, Redo took it again.
    pub(crate) fn crossed(
        &mut self,
        operation: ProjectLibraryMutation,
        forward: bool,
        made: ObjectRevision,
    ) {
        let taken = if forward {
            Taken::Redone
        } else {
            Taken::Undone
        };
        self.operations.push((made, taken, operation));
    }

    /// A save wrote the project as it was at the revision `saved`. What was
    /// taken while the file was being written is still not in it.
    pub fn saved_at(&mut self, saved: ObjectRevision) {
        self.operations.retain(|(made, ..)| *made > saved);
    }

    /// The open project's libraries are the saved ones, or another project's.
    pub fn clear(&mut self) {
        self.operations.clear();
    }

    /// What was done to the saved project's libraries, the newest first. An
    /// operation and the Undo that took it back are both left out: together
    /// they changed nothing, and the cells are the saved ones.
    fn newest_first(&self) -> Vec<ProjectLibraryMutation> {
        let mut left: Vec<&(ObjectRevision, Taken, ProjectLibraryMutation)> = Vec::new();
        for step in &self.operations {
            let takes_back_the_last = left.last().is_some_and(|last| {
                last.2 == step.2
                    && match step.1 {
                        Taken::Directly => false,
                        Taken::Undone => last.1 != Taken::Undone,
                        Taken::Redone => last.1 == Taken::Undone,
                    }
            });
            if takes_back_the_last {
                left.pop();
            } else {
                left.push(step);
            }
        }
        left.into_iter()
            .rev()
            .map(|(_, taken, operation)| match taken {
                Taken::Undone => reversal(operation),
                Taken::Directly | Taken::Redone => operation.clone(),
            })
            .collect()
    }
}

/// One step of the way back from the open project's names to the saved ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedNameStep {
    /// Take out the library, or its one `cell`, that stands under this name
    /// and is not the saved project's: it was made since, and the name may
    /// be one the next step gives back.
    Remove {
        library: String,
        cell: Option<String>,
    },
    /// Give a renamed library its name back.
    RenameLibrary { from: String, to: String },
    /// Give a renamed or moved cell its library and name back.
    ReturnCell {
        from: (String, String),
        to: (String, String),
    },
}

/// Append the steps back over `operation`.
fn steps_back(operation: ProjectLibraryMutation, steps: &mut Vec<SavedNameStep>) {
    use ProjectLibraryMutation as Operation;
    match operation {
        Operation::RenameLibrary {
            from_library,
            to_library,
        } => {
            steps.push(SavedNameStep::Remove {
                library: from_library.clone(),
                cell: None,
            });
            steps.push(SavedNameStep::RenameLibrary {
                from: to_library,
                to: from_library,
            });
        }
        Operation::RenameCell {
            library,
            from_cell,
            to_cell,
        } => return_cell((library.clone(), to_cell), (library, from_cell), steps),
        Operation::MoveCell {
            source_library,
            source_cell,
            target_library,
            target_cell,
        } => return_cell(
            (target_library, target_cell),
            (source_library, source_cell),
            steps,
        ),
        Operation::CreateLibrary { library }
        | Operation::DeleteLibrary { library }
        | Operation::CopyLibrary {
            target_library: library,
            ..
        } => steps.push(SavedNameStep::Remove {
            library,
            cell: None,
        }),
        Operation::CreateCell { library, cell }
        | Operation::DeleteCell { library, cell }
        | Operation::CopyCell {
            target_library: library,
            target_cell: cell,
            ..
        } => steps.push(SavedNameStep::Remove {
            library,
            cell: Some(cell),
        }),
        Operation::Batch { operations } => {
            for operation in operations.into_iter().rev() {
                steps_back(operation, steps);
            }
        }
        Operation::CreateView { .. }
        | Operation::CopyView { .. }
        | Operation::RenameView { .. }
        | Operation::DeleteView { .. }
        | Operation::EditProperties { .. } => {}
    }
}

/// Give the cell `from` the place `to`, which whatever took it since leaves.
fn return_cell(from: (String, String), to: (String, String), steps: &mut Vec<SavedNameStep>) {
    steps.push(SavedNameStep::Remove {
        library: to.0.clone(),
        cell: Some(to.1.clone()),
    });
    steps.push(SavedNameStep::ReturnCell { from, to });
}

impl Model {
    /// The steps that give every cell the saved project holds the name it
    /// has there, in the order they are taken.
    #[must_use]
    pub fn steps_to_saved_names(&self) -> Vec<SavedNameStep> {
        let mut steps = Vec::new();
        for operation in self.unsaved_library_operations.newest_first() {
            steps_back(operation, &mut steps);
        }
        steps
    }

    /// Take one step back to the saved names, and hand back what it leaves
    /// outside the model, which is carried out before the next one. A step
    /// whose cell or library has gone since has nothing to do.
    pub fn take_step_to_saved_names(
        &mut self,
        step: &SavedNameStep,
    ) -> Result<Option<WorkspacePruned>, String> {
        let pruned = match step {
            SavedNameStep::Remove {
                library,
                cell: Some(cell),
            } => {
                if !self.holds_cell(library, cell) {
                    return Ok(None);
                }
                let sources = self.release_cell_documents(library, cell)?;
                if let Some(mut edit) = self.library_manager.edit_library(library) {
                    edit.remove_cell(cell);
                }
                WorkspacePruned {
                    void_veriloga_evidence: sources,
                    ..self.prune_workspace_after_cell_deleted(library, cell)
                }
            }
            SavedNameStep::Remove {
                library,
                cell: None,
            } => {
                let Some(found) = self.library_manager.get_library(library) else {
                    return Ok(None);
                };
                let cells = found.cells.keys().cloned().collect::<Vec<_>>();
                let mut sources = Vec::new();
                for cell in &cells {
                    sources.extend(self.release_cell_documents(library, cell)?);
                }
                self.library_manager.remove_library(library);
                WorkspacePruned {
                    void_veriloga_evidence: sources,
                    ..self.prune_workspace_after_library_deleted(library)
                }
            }
            SavedNameStep::RenameLibrary { from, to } => {
                if self.library_manager.get_library(from).is_none() {
                    return Ok(None);
                }
                self.allow_changes(from);
                self.rename_library(from, to)?.1
            }
            SavedNameStep::ReturnCell { from, to } => {
                if !self.holds_cell(&from.0, &from.1) {
                    return Ok(None);
                }
                // The library it was moved out of may have been deleted.
                if self.library_manager.get_library(&to.0).is_none() {
                    self.library_manager.add_library(Library::new(&to.0));
                }
                self.allow_changes(&from.0);
                self.allow_changes(&to.0);
                if from.0 == to.0 {
                    self.rename_cell(&from.0, &from.1, &to.1)?.1
                } else {
                    self.move_cell(&from.0, &from.1, &to.0, &to.1)?.1
                }
            }
        };
        Ok(Some(pruned))
    }

    fn holds_cell(&self, library: &str, cell: &str) -> bool {
        self.library_manager
            .get_library(library)
            .is_some_and(|library| library.get_cell(cell).is_some())
    }

    /// Let `library` take the step. Whether it takes the reader's changes is
    /// one of its properties, which the saved project puts back.
    fn allow_changes(&mut self, library: &str) {
        if let Some(mut edit) = self.library_manager.edit_library(library) {
            edit.set_read_only(false);
        }
    }

    /// Take the sheets and the sources of `library`/`cell` out of the
    /// project, and say which sources went or changed owner.
    fn release_cell_documents(
        &mut self,
        library: &str,
        cell: &str,
    ) -> Result<Vec<crate::state::ProjectSourceId>, String> {
        let content = &mut self.workspace.content;
        content
            .design_management
            .remove_sheet_catalogs_for_cell(library, cell)
            .map_err(|error| error.to_string())?;
        Ok(content
            .project_sources
            .remove_cell_view_bundles(library, cell, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revision(number: u64) -> ObjectRevision {
        ObjectRevision::new(number).expect("a revision counts from one")
    }

    fn rename(from: &str, to: &str) -> ProjectLibraryMutation {
        ProjectLibraryMutation::RenameCell {
            library: "user".to_owned(),
            from_cell: from.to_owned(),
            to_cell: to.to_owned(),
        }
    }

    fn delete(cell: &str) -> ProjectLibraryMutation {
        ProjectLibraryMutation::DeleteCell {
            library: "user".to_owned(),
            cell: cell.to_owned(),
        }
    }

    fn create(cell: &str) -> ProjectLibraryMutation {
        ProjectLibraryMutation::CreateCell {
            library: "user".to_owned(),
            cell: cell.to_owned(),
        }
    }

    /// The way back runs from the newest operation to the oldest, and an
    /// operation with its Undo is no part of it.
    #[test]
    fn the_way_back_leaves_out_what_undo_took_back() {
        let mut unsaved = UnsavedLibraryOperations::default();
        unsaved.taken(rename("amp", "gain"), revision(2));
        unsaved.taken(delete("bias"), revision(3));
        unsaved.crossed(delete("bias"), false, revision(4));
        assert_eq!(unsaved.newest_first(), [rename("amp", "gain")]);

        unsaved.crossed(delete("bias"), true, revision(5));
        assert_eq!(
            unsaved.newest_first(),
            [delete("bias"), rename("amp", "gain")]
        );

        // A cell made anew under the deleted one's name is not that cell.
        unsaved.taken(create("bias"), revision(6));
        assert_eq!(
            unsaved.newest_first(),
            [create("bias"), delete("bias"), rename("amp", "gain")]
        );
    }

    /// A save takes in what was done before it was captured. What Undo takes
    /// back after it is a change to the saved project.
    #[test]
    fn an_undo_after_a_save_leads_back_to_the_saved_name() {
        let mut unsaved = UnsavedLibraryOperations::default();
        unsaved.taken(rename("amp", "gain"), revision(2));
        unsaved.taken(rename("gain", "stage"), revision(4));
        unsaved.saved_at(revision(3));
        assert_eq!(unsaved.newest_first(), [rename("gain", "stage")]);

        unsaved.crossed(rename("gain", "stage"), false, revision(5));
        assert!(unsaved.newest_first().is_empty());
        unsaved.crossed(rename("amp", "gain"), false, revision(6));
        assert_eq!(unsaved.newest_first(), [rename("gain", "amp")]);
    }
}
