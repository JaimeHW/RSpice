//! The project's model files, as the run finds them on disk: a ticked file
//! that is not there refuses the run in the words its row says, which are
//! the words every place that lists the file says; one the test has
//! unticked is said, and the run goes on without it. Either finding opens
//! its row.

use super::*;
use crate::feature_tests::engineer::Scratch;

/// A state whose project has one model file read from disk, ticked for the
/// test as `ticked` says, with the file then taken away. The file's library.
fn a_listed_file_taken_away(ticked: bool) -> (AppState, String) {
    let mut state = AppState::default();
    state.model.model_library_manager.clear();
    let file = Scratch::new(
        "gone.lib",
        ".lib TT\n.model gone_nch NMOS (LEVEL=1 KP=1e-3)\n.endl TT\n",
    );
    let library = state
        .model
        .model_library_manager
        .load_library_file(&file.0, None)
        .expect("the file reads");
    state.model.sim_setup.model_file_choices.push(
        rspice_app_state::state::model_library::ModelFileChoice {
            file: library.clone(),
            enabled: ticked,
            sections: Vec::new(),
        },
    );
    drop(file);
    (state, library)
}

/// A ticked file that is not there refuses the run, in the words its row
/// says, and the finding opens its row.
#[test]
fn a_missing_ticked_model_file_refuses_the_run_in_its_rows_words() {
    let (state, library) = a_listed_file_taken_away(true);
    let report = collect_report(&state);
    let refusal = report
        .blockers
        .iter()
        .find(|issue| issue.check == "Models" && issue.observed.contains("gone.lib"))
        .unwrap_or_else(|| panic!("the missing file refuses the run: {report:?}"));
    assert!(
        refusal
            .observed
            .ends_with(": Not found (gone.lib cannot be read)"),
        "{refusal:?}"
    );
    assert_eq!(
        refusal.remediation,
        PreflightRemediation::PlanModels {
            library: Some(library)
        }
    );
}

/// An unticked file that is not there is said, and the run goes on without
/// it.
#[test]
fn a_missing_unticked_model_file_only_warns() {
    let (state, library) = a_listed_file_taken_away(false);
    let report = collect_report(&state);
    assert!(
        !report
            .blockers
            .iter()
            .any(|issue| issue.observed.contains("gone.lib")),
        "an unticked file does not refuse the run: {:?}",
        report.blockers
    );
    let warning = report
        .advisories
        .iter()
        .find(|advisory| advisory.message.contains("gone.lib"))
        .unwrap_or_else(|| panic!("the missing file is said: {:?}", report.advisories));
    assert!(
        warning
            .message
            .contains("Not found (gone.lib cannot be read)"),
        "{warning:?}"
    );
    assert_eq!(
        warning.remediation,
        Some(PreflightRemediation::PlanModels {
            library: Some(library)
        })
    );
}
