//! Which files a source rail offers.

use super::*;
use crate::workbench::app::dialogs::source_file_form::tests::two_files;

/// The Files rows of the open view's source, as the rail lists them before
/// the editor has read it.
fn rows(model: &Model) -> Vec<FileRow> {
    let bundle = active_bundle(model).expect("the open view's bundle");
    file_rows(
        bundle,
        None,
        None,
        MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
}

/// The logical path a row selects.
fn selects(row: &FileRow) -> Option<&str> {
    match &row.target {
        FileTarget::File(path) => Some(path),
        _ => None,
    }
}

/// The defect this rail exists for: `selected_file` had no UI writer, so
/// every file in a bundle except the root was unreachable. Assert the
/// bundle's whole file set is offered, and that choosing one is what
/// changes the selection.
#[test]
fn every_file_in_the_bundle_is_offered_and_selectable() {
    let mut harness = two_files();
    let rows = rows(&harness.model);
    assert!(
        rows.len() > 1,
        "the view's bundle carries its main file and the stage it includes"
    );

    let root = active_path(&harness.model, &harness.state.source_editing)
        .expect("bundle root is the default document");
    let target = rows
        .iter()
        .filter_map(selects)
        .find(|path| *path != root)
        .expect("a non-root file to select")
        .to_owned();

    select(&harness.model, &mut harness.state.source_editing, &target);

    assert_eq!(
        active_path(&harness.model, &harness.state.source_editing).as_deref(),
        Some(target.as_str())
    );
}

/// The build profile is Build settings' to edit: the rail lists the source
/// files and never the profile.
#[test]
fn the_build_profile_is_no_row() {
    let mut harness = two_files();
    let id = harness
        .model
        .workspace
        .active_source_bundle()
        .expect("the open view's bundle")
        .id();
    harness
        .model
        .workspace
        .content
        .add_project_source_bundle_build_profile_file(
            id,
            "gain.va",
            crate::state::ProjectSourceFile::try_new("settings.toml", "").expect("a valid file"),
        )
        .expect("the bundle takes a build profile");
    let rows = rows(&harness.model)
        .into_iter()
        .map(|row| row.name)
        .collect::<Vec<_>>();
    assert_eq!(rows, ["gain.va", "stage.va"]);
}
