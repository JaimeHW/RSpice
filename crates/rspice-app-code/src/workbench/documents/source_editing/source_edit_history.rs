//! The undo history of the edits a command makes to a source bundle.
//!
//! Format, Rename, Replace and Replace source from file rewrite documents
//! under the editor, in as many files as they reach, so the editor's own
//! history cannot answer for them. Each is one step here. An Undo or Redo the
//! editor has no step for takes the newest step of the bundle it shows.
//!
//! A rename of the module a view compiles moves the view's binding to the
//! new name in the same step, so the view never names a module its source
//! no longer declares, and Undo puts both back.

use crate::state::{CellViewRef, ProjectSourceId};
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::StandardCommand;
use crate::workbench::{MessageCatalog, MessageId};
use rspice_project::ProjectWorkspace;

/// Steps kept across every bundle. The oldest falls away first.
const RETAINED_STEPS: usize = 64;

#[derive(Debug, Clone)]
struct FileEdit {
    logical_path: String,
    before: String,
    after: String,
}

#[derive(Debug, Clone)]
struct SourceEditStep {
    bundle_id: ProjectSourceId,
    files: Vec<FileEdit>,
    binding: Option<ModuleBindingEdit>,
}

/// The module a view compiles, on each side of a step: the view's
/// `veriloga.module`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleBindingEdit {
    pub view: CellViewRef,
    pub before: Option<String>,
    pub after: String,
}

/// The view metadata key naming the module a Verilog-A view compiles.
const MODULE_KEY: &str = "veriloga.module";

#[derive(Debug, Clone, Default)]
pub struct SourceEditHistory {
    undo: Vec<SourceEditStep>,
    redo: Vec<SourceEditStep>,
}

impl SourceEditHistory {
    /// Write `replacements` to the bundle in one transaction, as one step.
    /// Returns how many files changed; none changes nothing here either.
    pub(super) fn replace(
        &mut self,
        content: &mut ProjectWorkspace,
        bundle_id: ProjectSourceId,
        replacements: Vec<(String, String)>,
        messages: MessageCatalog,
    ) -> Result<usize, String> {
        let bundle = content
            .project_sources
            .get_bundle(bundle_id)
            .ok_or_else(|| messages.text(MessageId::SourceRemoved))?;
        let files = replacements
            .iter()
            .filter_map(|(logical_path, after)| {
                let before = bundle.file_content(logical_path)?;
                (before != after).then(|| FileEdit {
                    logical_path: logical_path.clone(),
                    before: before.to_owned(),
                    after: after.clone(),
                })
            })
            .collect::<Vec<_>>();
        let changed = content
            .replace_project_source_bundle_files_transactionally(bundle_id, replacements)
            .map_err(|error| error.to_string())?;
        if changed > 0 {
            self.push(bundle_id, files);
        }
        Ok(changed)
    }

    /// Keep as one step that the text of the file at `logical_path` of the
    /// bundle went from `before` to `after`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn record(
        &mut self,
        bundle_id: ProjectSourceId,
        logical_path: &str,
        before: String,
        after: String,
    ) {
        if before != after {
            let file = FileEdit {
                logical_path: logical_path.to_owned(),
                before,
                after,
            };
            self.push(bundle_id, vec![file]);
        }
    }

    fn push(&mut self, bundle_id: ProjectSourceId, files: Vec<FileEdit>) {
        self.redo.retain(|step| step.bundle_id != bundle_id);
        self.undo.push(SourceEditStep {
            bundle_id,
            files,
            binding: None,
        });
        if self.undo.len() > RETAINED_STEPS {
            self.undo.remove(0);
        }
    }

    /// [`Self::replace`] with `binding` moved as part of the same step, when
    /// the replacement changed anything.
    pub(super) fn replace_and_bind(
        &mut self,
        model: &mut Model,
        bundle_id: ProjectSourceId,
        replacements: Vec<(String, String)>,
        binding: Option<ModuleBindingEdit>,
        messages: MessageCatalog,
    ) -> Result<usize, String> {
        let changed = self.replace(
            &mut model.workspace.content,
            bundle_id,
            replacements,
            messages,
        )?;
        if changed > 0
            && let Some(binding) = binding
        {
            bind_module(model, &binding.view, Some(&binding.after));
            if let Some(step) = self.undo.last_mut() {
                step.binding = Some(binding);
            }
        }
        Ok(changed)
    }

    /// [`Self::step`] over the model: a step that moved a view's binding
    /// moves it back, or again, when the view still binds what the step
    /// left it binding.
    pub(crate) fn step_in(
        &mut self,
        model: &mut Model,
        bundle_id: ProjectSourceId,
        command: StandardCommand,
        messages: MessageCatalog,
    ) -> Result<bool, String> {
        let undoing = command == StandardCommand::Undo;
        let from = if undoing { &self.undo } else { &self.redo };
        let binding = from
            .iter()
            .rfind(|step| step.bundle_id == bundle_id)
            .and_then(|step| step.binding.clone());
        let taken = self.step(&mut model.workspace.content, bundle_id, command, messages)?;
        if taken && let Some(binding) = binding {
            let (left, wanted) = if undoing {
                (Some(binding.after.as_str()), binding.before.as_deref())
            } else {
                (binding.before.as_deref(), Some(binding.after.as_str()))
            };
            if bound_module(model, &binding.view) == left {
                bind_module(model, &binding.view, wanted);
            }
        }
        Ok(taken)
    }

    /// Whether `bundle_id` has a step to undo, for `Undo`, or to redo.
    pub(crate) fn has_step(&self, bundle_id: ProjectSourceId, command: StandardCommand) -> bool {
        let steps = if command == StandardCommand::Undo {
            &self.undo
        } else {
            &self.redo
        };
        steps.iter().any(|step| step.bundle_id == bundle_id)
    }

    /// Undo or redo the newest step of `bundle_id`. Returns whether a step
    /// was taken. A file edited since the step refuses it, and the step
    /// stays: undoing that edit makes it possible again.
    pub(crate) fn step(
        &mut self,
        content: &mut ProjectWorkspace,
        bundle_id: ProjectSourceId,
        command: StandardCommand,
        messages: MessageCatalog,
    ) -> Result<bool, String> {
        let undoing = command == StandardCommand::Undo;
        let from = if undoing { &self.undo } else { &self.redo };
        let Some(index) = from.iter().rposition(|step| step.bundle_id == bundle_id) else {
            return Ok(false);
        };
        let bundle = content
            .project_sources
            .get_bundle(bundle_id)
            .ok_or_else(|| messages.text(MessageId::SourceRemoved))?;
        let step = &from[index];
        for file in &step.files {
            let expected = if undoing { &file.after } else { &file.before };
            if bundle.file_content(&file.logical_path) != Some(expected.as_str()) {
                return Err(messages.format(
                    MessageId::SourceEditStepRefused,
                    &[("file", &file.logical_path)],
                ));
            }
        }
        let replacements = step
            .files
            .iter()
            .map(|file| {
                let text = if undoing { &file.before } else { &file.after };
                (file.logical_path.clone(), text.clone())
            })
            .collect::<Vec<_>>();
        content
            .replace_project_source_bundle_files_transactionally(bundle_id, replacements)
            .map_err(|error| error.to_string())?;
        let (from, to) = if undoing {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let step = from.remove(index);
        to.push(step);
        Ok(true)
    }
}

/// The module `view` names in its own metadata.
pub(crate) fn bound_module<'a>(model: &'a Model, view: &CellViewRef) -> Option<&'a str> {
    model
        .library_manager
        .get_library(&view.library)?
        .get_cell(&view.cell)?
        .get_view(&view.view)?
        .metadata
        .get(MODULE_KEY)
        .map(String::as_str)
}

/// Bind `view` to `module`, or to none.
fn bind_module(model: &mut Model, view: &CellViewRef, module: Option<&str>) {
    let Some(mut metadata) = model
        .library_manager
        .get_library(&view.library)
        .and_then(|library| library.get_cell(&view.cell))
        .and_then(|cell| cell.get_view(&view.view))
        .map(|found| found.metadata.clone())
    else {
        return;
    };
    match module {
        Some(module) => metadata.insert(MODULE_KEY.to_owned(), module.to_owned()),
        None => metadata.remove(MODULE_KEY),
    };
    {
        let Some(mut library) = model.library_manager.edit_library(&view.library) else {
            return;
        };
        library.replace_view_metadata(&view.cell, &view.view, metadata);
        library.mark_view_modified(&view.cell, &view.view);
    }
    model.workspace.content.project_metadata_dirty = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        CellViewRef, ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile,
        ProjectSourceOwner, ProjectSourceRegistry,
    };

    const ROOT: &str = "`include \"defs.vams\"\nmodule m; endmodule\n";
    const DEFS: &str = "// definitions\n";

    fn messages() -> MessageCatalog {
        MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates)
    }

    fn two_files() -> (ProjectWorkspace, ProjectSourceId) {
        let bundle = ProjectSourceBundle::try_new(
            ProjectSourceOwner::cell_view(CellViewRef::new("lib", "m", "veriloga")),
            "m.va",
            ROOT,
            [ProjectSourceFile::try_new("defs.vams", DEFS).unwrap()],
            [ProjectSourceDependency::try_new("m.va", "defs.vams").unwrap()],
        )
        .unwrap();
        let id = bundle.id();
        let mut workspace = ProjectWorkspace::default();
        workspace.project_sources = ProjectSourceRegistry::try_from_bundles([bundle]).unwrap();
        (workspace, id)
    }

    fn text(workspace: &ProjectWorkspace, id: ProjectSourceId, path: &str) -> String {
        workspace
            .project_sources
            .get_bundle(id)
            .unwrap()
            .file_content(path)
            .unwrap()
            .to_owned()
    }

    fn both() -> Vec<(String, String)> {
        vec![
            ("m.va".to_owned(), format!("{ROOT}// a\n")),
            ("defs.vams".to_owned(), format!("{DEFS}// b\n")),
        ]
    }

    #[test]
    fn an_edit_across_files_undoes_and_redoes_in_one_step() {
        let (mut workspace, id) = two_files();
        let mut history = SourceEditHistory::default();
        assert_eq!(
            history
                .replace(&mut workspace, id, both(), messages())
                .unwrap(),
            2
        );

        assert!(
            history
                .step(&mut workspace, id, StandardCommand::Undo, messages())
                .unwrap()
        );
        assert_eq!(text(&workspace, id, "m.va"), ROOT);
        assert_eq!(text(&workspace, id, "defs.vams"), DEFS);

        assert!(
            history
                .step(&mut workspace, id, StandardCommand::Redo, messages())
                .unwrap()
        );
        assert_eq!(text(&workspace, id, "defs.vams"), format!("{DEFS}// b\n"));
        assert!(
            !history
                .step(&mut workspace, id, StandardCommand::Redo, messages())
                .unwrap(),
            "nothing is left to redo"
        );
    }

    /// A file written since the step is not overwritten, and the step waits
    /// until that writing is taken back.
    #[test]
    fn a_step_over_a_file_edited_since_is_refused_and_kept() {
        let (mut workspace, id) = two_files();
        let mut history = SourceEditHistory::default();
        history
            .replace(&mut workspace, id, both(), messages())
            .unwrap();
        let renamed = text(&workspace, id, "defs.vams");
        workspace
            .replace_project_source_bundle_file(id, "defs.vams", "typed over\n".to_owned())
            .unwrap();

        let refused = history
            .step(&mut workspace, id, StandardCommand::Undo, messages())
            .unwrap_err();
        assert!(refused.contains("defs.vams"), "{refused}");
        assert_eq!(text(&workspace, id, "m.va"), format!("{ROOT}// a\n"));

        workspace
            .replace_project_source_bundle_file(id, "defs.vams", renamed)
            .unwrap();
        assert!(
            history
                .step(&mut workspace, id, StandardCommand::Undo, messages())
                .unwrap()
        );
        assert_eq!(text(&workspace, id, "m.va"), ROOT);
    }

    #[test]
    fn a_replacement_that_changes_nothing_is_no_step() {
        let (mut workspace, id) = two_files();
        let mut history = SourceEditHistory::default();
        let unchanged = vec![("m.va".to_owned(), ROOT.to_owned())];
        assert_eq!(
            history
                .replace(&mut workspace, id, unchanged, messages())
                .unwrap(),
            0
        );
        assert!(
            !history
                .step(&mut workspace, id, StandardCommand::Undo, messages())
                .unwrap()
        );
    }
}
