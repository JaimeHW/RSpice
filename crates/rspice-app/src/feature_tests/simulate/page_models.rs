//! The Models page's changes, through the real store.
//!
//! A change commits exactly the order, section, tick or removal it names and
//! the run's deck follows it; a refused one leaves the test and its revision
//! as they were.

use crate::feature_tests::engineer::Scratch;
use crate::workbench::RSpiceApp;
use rspice_app_simulate::workbench::surfaces::simulate::page_models::{
    ModelBindingAction, Step, apply_model_binding_action,
};

fn active_plan_revision(app: &RSpiceApp) -> rspice_app_state::product::ObjectRevision {
    app.state
        .model
        .sim_setup
        .analysis_plan
        .as_ref()
        .expect("test instance has an active plan")
        .revision()
}

fn add_sectioned_library(app: &mut RSpiceApp, source_name: &str, model: &str) -> String {
    app.state
        .model
        .model_library_manager
        .load_library_bytes(
            source_name,
            format!(
                ".lib TT\n.model {model} NMOS (LEVEL=1 KP=1e-3)\n.endl TT\n\
                 .lib FF\n.model {model} NMOS (LEVEL=1 KP=2e-3)\n.endl FF\n"
            )
            .into_bytes(),
            None,
        )
        .expect("sectioned test library is executable")
}

fn act(app: &mut RSpiceApp, action: ModelBindingAction) {
    apply_model_binding_action(&mut crate::workbench::features::cx(app), action);
}

/// A test instance listing two sectioned files, `first_nch`'s then
/// `second_nch`'s, both ticked.
fn two_files() -> (RSpiceApp, String, String) {
    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager =
        rspice_app_state::state::model_library::ModelLibraryManager::new();
    let first = add_sectioned_library(&mut app, "models-first.lib", "first_nch");
    let second = add_sectioned_library(&mut app, "models-second.lib", "second_nch");
    act(&mut app, ModelBindingAction::Attach(first.clone()));
    act(&mut app, ModelBindingAction::Attach(second.clone()));
    assert!(!app.state.model.analysis_lifecycle_status.is_refusal());
    (app, first, second)
}

/// The deck's model cards, lower-cased, as the run reads them.
fn deck(app: &RSpiceApp) -> String {
    app.state
        .model
        .run_reference_model_cards()
        .expect("the deck builds")
        .join("\n")
        .to_ascii_lowercase()
}

/// The models of `names` the deck reads, in the order it reads them.
fn deck_order<'a>(app: &RSpiceApp, names: &[&'a str]) -> Vec<&'a str> {
    let deck = deck(app);
    let mut found = names
        .iter()
        .filter_map(|name| deck.find(&format!(".model {name} ")).map(|at| (at, *name)))
        .collect::<Vec<_>>();
    found.sort_unstable();
    found.into_iter().map(|(_, name)| name).collect()
}

/// The card the deck reads for `model`.
fn card(app: &RSpiceApp, model: &str) -> String {
    let deck = deck(app);
    deck.lines()
        .find(|line| line.starts_with(&format!(".model {model} ")))
        .unwrap_or_else(|| panic!("the deck reads {model}: {deck}"))
        .to_owned()
}

#[test]
fn model_binding_actions_commit_exact_order_corner_and_removal() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager =
        rspice_app_state::state::model_library::ModelLibraryManager::new();
    let first = add_sectioned_library(&mut app, "models-first.lib", "first_nch");
    let second = add_sectioned_library(&mut app, "models-second.lib", "second_nch");
    let initial_revision = active_plan_revision(&app);
    app.state.runs.preflight.report =
        Some(rspice_app_state::state::PreflightReport::retained_for_test(
            app.state.model.workspace.content.project.revision().get(),
        ));

    act(&mut app, ModelBindingAction::Attach(first.clone()));
    assert_eq!(
        app.state.model.sim_setup.model_bindings[0].library_name,
        first
    );
    assert_ne!(active_plan_revision(&app), initial_revision);
    assert!(app.state.runs.preflight.report.is_none());

    act(&mut app, ModelBindingAction::Attach(second.clone()));
    assert_eq!(
        app.state
            .model
            .sim_setup
            .model_bindings
            .iter()
            .map(|binding| binding.library_name.as_str())
            .collect::<Vec<_>>(),
        [first.as_str(), second.as_str()]
    );

    act(&mut app, ModelBindingAction::Move(vec![1], Step::Up));
    assert_eq!(
        app.state
            .model
            .sim_setup
            .model_bindings
            .iter()
            .map(|binding| binding.library_name.as_str())
            .collect::<Vec<_>>(),
        [second.as_str(), first.as_str()]
    );

    act(
        &mut app,
        ModelBindingAction::SetCorner {
            index: 0,
            corner: Some("FF".to_owned()),
        },
    );
    assert_eq!(
        app.state.model.sim_setup.model_bindings[0]
            .selected_corner
            .as_deref(),
        Some("FF")
    );

    act(&mut app, ModelBindingAction::Remove(vec![1]));
    assert_eq!(app.state.model.sim_setup.model_bindings.len(), 1);
    assert_eq!(
        app.state.model.sim_setup.model_bindings[0].library_name,
        second
    );
    assert!(!app.state.model.analysis_lifecycle_status.is_refusal());
}

#[test]
fn refused_model_binding_actions_preserve_plan_state_and_revision() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager =
        rspice_app_state::state::model_library::ModelLibraryManager::new();
    let library = add_sectioned_library(&mut app, "models-valid.lib", "valid_nch");
    act(&mut app, ModelBindingAction::Attach(library));
    let before_bindings = app.state.model.sim_setup.model_bindings.clone();
    let before_revision = active_plan_revision(&app);

    act(
        &mut app,
        ModelBindingAction::SetCorner {
            index: 0,
            corner: Some("NONEXISTENT".to_owned()),
        },
    );
    assert_eq!(app.state.model.sim_setup.model_bindings, before_bindings);
    assert_eq!(active_plan_revision(&app), before_revision);
    assert!(app.state.model.analysis_lifecycle_status.is_refusal());

    act(
        &mut app,
        ModelBindingAction::Attach("missing-library".to_owned()),
    );
    assert_eq!(app.state.model.sim_setup.model_bindings, before_bindings);
    assert_eq!(active_plan_revision(&app), before_revision);
    assert!(app.state.model.analysis_lifecycle_status.is_refusal());
}

/// An unticked file keeps its place on the list and leaves the deck; ticked
/// again, its cards come back.
#[test]
fn an_unticked_file_leaves_the_deck_and_comes_back_when_ticked() {
    let (mut app, _, _) = two_files();
    assert_eq!(
        deck_order(&app, &["first_nch", "second_nch"]),
        ["first_nch", "second_nch"]
    );

    act(&mut app, ModelBindingAction::SetEnabled(vec![0], false));
    assert_eq!(app.state.model.sim_setup.model_bindings.len(), 2);
    assert!(!app.state.model.sim_setup.model_bindings[0].enabled);
    assert_eq!(
        deck_order(&app, &["first_nch", "second_nch"]),
        ["second_nch"]
    );

    act(&mut app, ModelBindingAction::SetEnabled(vec![0], true));
    assert_eq!(
        deck_order(&app, &["first_nch", "second_nch"]),
        ["first_nch", "second_nch"]
    );
}

/// Several rows ticked or unticked together are one change, and one undo
/// takes it back.
#[test]
fn several_rows_unticked_together_are_one_undo_step() {
    let (mut app, _, _) = two_files();
    act(&mut app, ModelBindingAction::SetEnabled(vec![0, 1], false));
    assert!(
        app.state
            .model
            .sim_setup
            .model_bindings
            .iter()
            .all(|binding| !binding.enabled)
    );
    assert!(
        app.state
            .model
            .undo_simulation_setup()
            .is_some_and(|undone| undone.is_ok()),
        "the change is on the test's history"
    );
    assert!(
        app.state
            .model
            .sim_setup
            .model_bindings
            .iter()
            .all(|binding| binding.enabled),
        "one undo ticks both again"
    );
}

/// Move up and Move down change the order the deck reads the files in.
#[test]
fn moving_a_file_changes_the_order_the_deck_reads_it() {
    let (mut app, _, _) = two_files();
    act(&mut app, ModelBindingAction::Move(vec![1], Step::Up));
    assert_eq!(
        deck_order(&app, &["first_nch", "second_nch"]),
        ["second_nch", "first_nch"]
    );
    act(&mut app, ModelBindingAction::Move(vec![0], Step::Down));
    assert_eq!(
        deck_order(&app, &["first_nch", "second_nch"]),
        ["first_nch", "second_nch"]
    );
}

/// The section a row picks is the one whose card the deck reads.
#[test]
fn a_section_picked_on_a_row_reaches_the_deck() {
    let (mut app, _, _) = two_files();
    act(
        &mut app,
        ModelBindingAction::SetCorner {
            index: 0,
            corner: Some("FF".to_owned()),
        },
    );
    assert!(
        card(&app, "first_nch").contains("kp=2e-3"),
        "{}",
        deck(&app)
    );
    act(
        &mut app,
        ModelBindingAction::SetCorner {
            index: 0,
            corner: Some("TT".to_owned()),
        },
    );
    assert!(
        card(&app, "first_nch").contains("kp=1e-3"),
        "{}",
        deck(&app)
    );
}

/// A file under the project's folder reads relative to it, with forward
/// slashes; a file anywhere else reads whole, as a reader writes it.
#[test]
fn a_file_under_the_projects_folder_reads_relative_to_it() {
    let file = Scratch::new("cmos180.lib", ".model nch180 NMOS (LEVEL=1 KP=1e-3)\n");
    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager =
        rspice_app_state::state::model_library::ModelLibraryManager::new();
    let library = app
        .state
        .model
        .model_library_manager
        .load_library_file(&file.0, None)
        .expect("the file reads");
    act(&mut app, ModelBindingAction::Attach(library));
    let models = std::fs::canonicalize(file.0.parent().expect("the file's folder"))
        .expect("the folder is there");
    let project = models.parent().expect("the folder above it").to_owned();
    let folder = models
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a named folder")
        .to_owned();

    app.state.model.workspace.content.project.path = Some(project.join("design.rspiceproj"));
    let binding = app.state.model.sim_setup.model_bindings[0].clone();
    assert_eq!(
        app.state.model.plan_model_file(&binding),
        format!("{folder}/cmos180.lib")
    );

    app.state.model.workspace.content.project.path =
        Some(models.join("elsewhere").join("design.rspiceproj"));
    let whole = app.state.model.plan_model_file(&binding);
    assert!(
        whole.ends_with("cmos180.lib") && whole.contains(&folder) && !whole.starts_with(r"\\?\"),
        "{whole}"
    );
}

/// A library the project holds with no file on disk reads by its name and
/// where it came from, never by the place the project keeps it.
#[test]
fn a_library_held_without_a_file_reads_by_its_name() {
    use std::collections::BTreeMap;

    use rspice_app_state::state::model_library::ProjectModelDefinition;

    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager =
        rspice_app_state::state::model_library::ModelLibraryManager::new();
    let imported = app
        .state
        .model
        .model_library_manager
        .load_library_bytes("io_cells.lib", b".model dio D (IS=1e-15)\n".to_vec(), None)
        .expect("the bytes are imported");
    let written = app
        .state
        .model
        .model_library_manager
        .create_project_model(
            "pad definitions",
            &ProjectModelDefinition {
                name: "dpad".to_owned(),
                spice_type: "D".to_owned(),
                description: "Pad diode".to_owned(),
                numeric_parameters: BTreeMap::from([("is".to_owned(), 1e-15)]),
                string_parameters: BTreeMap::new(),
            },
        )
        .expect("the definition is written")
        .library_name;
    act(&mut app, ModelBindingAction::Attach(imported.clone()));
    act(&mut app, ModelBindingAction::Attach(written.clone()));
    let bindings = app.state.model.sim_setup.model_bindings.clone();
    let read = |at: usize| {
        (
            app.state.model.plan_model_file(&bindings[at]),
            app.state
                .model
                .plan_model_origin(&bindings[at])
                .map(|origin| origin.words()),
        )
    };
    assert_eq!(read(0), (imported, Some("imported")));
    assert_eq!(read(1), (written, Some("written in Models")));
}
