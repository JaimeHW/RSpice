//! The folder a run's results are written to.

use super::*;
use rspice_app_state::workbench::preferences::FolderListPreference;

/// A run writes its transients in the folder Preferences name. One that takes
/// no file refuses the run as it is prepared, by its name and the setting.
#[test]
fn a_run_writes_in_the_folder_preferences_name_and_is_refused_where_it_cannot() {
    const DECK: &str = "* one transient\nV1 in 0 SIN(0 1 1k)\nR1 in 0 1k\n.tran 10u 1m\n.end\n";
    let root = std::env::temp_dir().join(format!("rspice-run-folder-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("a scratch folder");
    let mut state = RunTestHost::default();
    let name = |state: &mut RunTestHost, folder: &std::path::Path| {
        state
            .model
            .preferences
            .set_folders(
                FolderListPreference::ResultsFolder,
                vec![folder.to_path_buf()],
            )
            .expect("a full path");
    };

    let folder = root.join("results");
    name(&mut state, &folder);
    let run = super::super::test_execution::run_manual_deck_in(&mut state, DECK);
    assert_eq!(run.analyses.len(), 1);
    let stores = std::fs::read_dir(&folder)
        .expect("the run made the folder")
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .count();
    assert_eq!(stores, 1, "the run's rows are in a store of this process");

    // A file stands where the folder would be.
    let taken = root.join("taken");
    std::fs::write(&taken, b"").expect("a file");
    name(&mut state, &taken);
    let deck = crate::simulation::ManualDeckCopy::new(root.join("one.cir"), DECK.to_owned());
    let refusal = super::super::prepared_run::FrozenDeckPreparation::freeze(&state, deck)
        .prepare(&rspice_core::NoAbort)
        .expect_err("nothing can be written there");
    let message = refusal.message();
    assert!(
        message.starts_with(&format!(
            "This run's results cannot be written to {}: ",
            taken.display()
        )) && message
            .ends_with("Choose another results folder in Preferences, on the Simulation page."),
        "{message}"
    );
    std::fs::remove_dir_all(&root).expect("the scratch folder goes");
}
