//! What a reader chooses when a source file changed on disk while an edit of
//! it is not saved yet: the file's text, or their own.
//!
//! The change is found when the files are read again, as the window takes the
//! focus back and before a compile, and when a save looks at each file it is
//! about to write.

use super::SourceEditingState;
use crate::state::ProjectSourceId;
use crate::workbench::MessageCatalog;
use crate::workbench::app_state::Model;

/// A save that waits for the reader to choose, of each source file changed
/// on disk while an edit of it is not saved yet, which text to keep.
#[derive(Debug, Clone)]
pub struct HeldSave {
    pub transaction: crate::product::TransactionId,
    /// The files not answered yet. The question is about the first.
    pub files: Vec<crate::state::workspace::ChangedSourceFile>,
    /// Whether the reader stopped the save instead.
    pub stopped: bool,
}

/// Take the file's text from disk in place of the unsaved edit, in every
/// cell whose source holds the file. One step, which Undo takes back as an
/// edit over the text just read.
pub fn reload_from_disk(
    model: &mut Model,
    code: &mut SourceEditingState,
    id: ProjectSourceId,
    logical_path: &str,
    messages: MessageCatalog,
) -> Result<(), String> {
    let text = |model: &Model| {
        model
            .workspace
            .content
            .project_sources
            .get_bundle(id)
            .and_then(|bundle| bundle.file_content(logical_path))
            .map(str::to_owned)
    };
    let before =
        text(model).ok_or_else(|| messages.text(crate::workbench::MessageId::SourceRemoved))?;
    let folder = model
        .workspace
        .content
        .project
        .data_root()
        .map(std::path::Path::to_path_buf);
    let changed = crate::state::workspace::reload_source_file(
        &mut model.workspace.content.project_sources,
        id,
        logical_path,
        folder.as_deref(),
    )?;
    if let Some(after) = text(model) {
        code.source_edit_history
            .record(id, logical_path, before, after);
    }
    for id in changed {
        super::veriloga::invalidate_veriloga_evidence_in(model, code, id);
    }
    Ok(())
}

/// Keep the unsaved text: Save writes it over the version of the file the
/// reader was told of, and a later change on disk asks again.
pub fn keep_mine(model: &mut Model, logical_path: &str) {
    model
        .workspace
        .content
        .project_sources
        .keep_text_over_disk(logical_path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        Cell, CellViewRef, ProjectSourceBundle, ProjectSourceOwner, View, ViewType,
    };
    use crate::workbench::framework::requests::StandardCommand;

    /// The text read from disk over an edit is one step: Undo brings the
    /// edit back, still to be saved, over the text just read.
    #[test]
    fn undo_brings_back_an_edit_the_text_on_disk_replaced() {
        let folder = std::env::temp_dir().join(format!(
            "rspice-reload-{}-{}",
            std::process::id(),
            ProjectSourceId::new()
        ));
        std::fs::create_dir_all(&folder).expect("the project's folder");
        let mut model = Model::session_start();
        model.workspace.content.project.path = Some(folder.join("amp.rspiceproj"));
        let mut code = SourceEditingState::default();
        let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
        let library = model.workspace.content.project.root_library.clone();
        let mut cell = Cell::new("amp");
        cell.add_view(View::new("veriloga", ViewType::VerilogA));
        model
            .library_manager
            .edit_library(&library)
            .expect("the project's library")
            .add_cell(cell);
        let mut bundle = ProjectSourceBundle::try_new(
            ProjectSourceOwner::cell_view(CellViewRef::new(&library, "amp", "veriloga")),
            "amp.va",
            "module amp; endmodule\n",
            [],
            [],
        )
        .expect("the source is made");
        crate::state::workspace::keep_bundle_in_file(&mut bundle, None, Some(&folder))
            .expect("the source is kept in a file");
        let (id, root) = (bundle.id(), bundle.root().logical_path().to_owned());
        let content = &mut model.workspace.content;
        content
            .insert_project_source_bundle(bundle)
            .expect("the source is held");
        let mine = "module amp; endmodule\n// mine\n";
        content
            .replace_project_source_bundle_file(id, &root, mine.to_owned())
            .expect("the edit is made");
        std::fs::write(folder.join("amp.va"), "// outside\n").expect("a change outside");
        let held = |model: &Model| {
            let bundle = model
                .workspace
                .content
                .project_sources
                .get_bundle(id)
                .expect("the source");
            (
                bundle.root().content().to_owned(),
                bundle.has_unsaved_disk_file(&root),
            )
        };

        reload_from_disk(&mut model, &mut code, id, &root, messages).expect("the file is read");
        assert_eq!(held(&model), ("// outside\n".to_owned(), false));
        let undone = code
            .source_edit_history
            .step_in(&mut model, id, StandardCommand::Undo, messages)
            .expect("the step is undone");
        assert!(undone);
        assert_eq!(held(&model), (mine.to_owned(), true));
        let _ = std::fs::remove_dir_all(folder);
    }
}
